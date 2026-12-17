//! Native-only leases for caller-owned tools. This module does not admit or run AI tasks.
//!
//! The composition root must construct caller/execution authorities from authenticated
//! native state and the trusted sidecar route, never from renderer business JSON.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod sequence_mcp;
pub(crate) use sequence_mcp::NativeSequenceMcpAttempt;
pub(crate) mod task_draft;

pub(crate) const PRIVATE_TOOL_CALL_EVENT: &str = "yichen://private-tool-call";

const INVALID: &str = "llm.workbench.private_tool.invalid_request";
const UNAVAILABLE: &str = "llm.workbench.private_tool.unavailable";
const SCOPE_MISMATCH: &str = "llm.workbench.private_tool.scope_mismatch";
const LIFECYCLE: &str = "llm.workbench.private_tool.invalid_lifecycle";
const RELEASED: &str = "llm.workbench.private_tool.released";
const UNKNOWN: &str = "llm.workbench.private_tool.outcome_unknown";
const CONFLICT: &str = "llm.workbench.private_tool.attempt_conflict";

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PrivateToolCallerKind {
    Component,
    Module,
    Beichen,
    WorkbenchUser,
}

/// No Deserialize implementation: these values must come from host authorization.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(crate) struct NativeCallerScope {
    owner_person_id: String,
    workspace_id: String,
    caller_kind: PrivateToolCallerKind,
    caller_id: String,
    instance_id: String,
}

impl NativeCallerScope {
    pub(crate) fn module_route(&self) -> Result<(&str, &str, &str), &'static str> {
        if self.caller_kind != PrivateToolCallerKind::Module {
            return Err(SCOPE_MISMATCH);
        }
        Ok((&self.owner_person_id, &self.caller_id, &self.instance_id))
    }

    pub(crate) fn component_route(&self) -> Result<(&str, &str, &str), &'static str> {
        if self.caller_kind != PrivateToolCallerKind::Component {
            return Err(SCOPE_MISMATCH);
        }
        Ok((&self.owner_person_id, &self.caller_id, &self.instance_id))
    }

    pub(crate) fn new(
        owner_person_id: &str,
        workspace_id: &str,
        caller_kind: PrivateToolCallerKind,
        caller_id: &str,
        instance_id: &str,
    ) -> Result<Self, &'static str> {
        if ![owner_person_id, workspace_id, caller_id, instance_id]
            .iter()
            .all(|value| valid_scope(value))
        {
            return Err(INVALID);
        }
        Ok(Self {
            owner_person_id: owner_person_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            caller_kind,
            caller_id: caller_id.to_owned(),
            instance_id: instance_id.to_owned(),
        })
    }
}

/// Rebuild on every result IPC from the current native identity, authorization,
/// and actual WebviewWindow label. A claimed scope in the IPC body is not proof.
pub(crate) struct NativeResultAuthority {
    caller: NativeCallerScope,
}

impl NativeResultAuthority {
    pub(crate) fn from_authenticated_window(
        caller: NativeCallerScope,
        window_label: &str,
    ) -> Result<Self, &'static str> {
        if window_label != "main" {
            return Err("llm.workbench.private_tool.owner_window_required");
        }
        if caller.caller_kind == PrivateToolCallerKind::Beichen {
            return Err(SCOPE_MISMATCH);
        }
        Ok(Self { caller })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrivateToolResourceAccessKind {
    Read,
    ReadonlyExecute,
    Write,
}

/// Native-only authority for the exact cached call. It is neither a renderer
/// DTO nor a durable permission, and is rechecked when an operation begins.
#[derive(Clone)]
pub(crate) struct PrivateToolResourceAccessProof {
    host: Weak<(Mutex<HostState>, Condvar)>,
    loan_id: String,
    caller: NativeCallerScope,
    root: NativeRootBinding,
    identity: AttemptIdentity,
    request_id: String,
    authority_token: String,
    request_sha256: String,
    kind: PrivateToolResourceAccessKind,
}

impl PrivateToolResourceAccessProof {
    pub(crate) fn matches(&self, loan_id: &str, caller: &NativeCallerScope) -> bool {
        self.loan_id == loan_id && &self.caller == caller
    }

    pub(crate) fn kind(&self) -> PrivateToolResourceAccessKind {
        self.kind
    }

    pub(crate) fn matches_binding(&self, binding: &PrivateToolBinding) -> bool {
        self.identity.package_id == binding.package_id
            && self.identity.package_version == binding.package_version
            && self.identity.package_digest == binding.package_digest
            && self.identity.handler_ref == binding.handler_ref
            && self.identity.host_operation == binding.host_operation
    }
}

pub(crate) struct PrivateToolResourceLease {
    host: Arc<(Mutex<HostState>, Condvar)>,
    loan_id: String,
    lease_token: Arc<str>,
}

impl Drop for PrivateToolResourceLease {
    fn drop(&mut self) {
        if let Ok(mut state) = self.host.0.lock()
            && let Some(loan) = state.loans.get_mut(&self.loan_id)
            && loan.handle.lease_token == self.lease_token
        {
            loan.active_resource_leases = loan.active_resource_leases.saturating_sub(1);
            self.host.1.notify_all();
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(crate) struct NativeRootBinding {
    pub(crate) parent_request_id: String,
    pub(crate) root_execution_id: String,
    pub(crate) public_execution_ref: String,
    pub(crate) external_task_ref: Option<String>,
}

impl NativeRootBinding {
    fn validate(&self) -> Result<(), &'static str> {
        if ![
            &self.parent_request_id,
            &self.root_execution_id,
            &self.public_execution_ref,
        ]
        .iter()
        .all(|value| valid_scope(value))
            || self
                .external_task_ref
                .as_ref()
                .is_some_and(|value| !valid_scope(value))
        {
            return Err(INVALID);
        }
        Ok(())
    }
}

/// The native route owner supplies the kernel-derived root/child relationship.
/// Merely echoing execution_id or a root ID from browser JSON is not sufficient.
pub(crate) struct AuthorizedExecution {
    root: NativeRootBinding,
    execution_id: String,
    generation: u64,
    current_owner_epoch: Option<String>,
}

impl AuthorizedExecution {
    pub(crate) fn new(
        root: NativeRootBinding,
        execution_id: &str,
        generation: u64,
        current_owner_epoch: Option<String>,
    ) -> Result<Self, &'static str> {
        root.validate()?;
        if !valid_ref(execution_id)
            || generation == 0
            || current_owner_epoch
                .as_ref()
                .is_some_and(|epoch| epoch.is_empty() || epoch.chars().count() > 192)
        {
            return Err(INVALID);
        }
        Ok(Self {
            root,
            execution_id: execution_id.to_owned(),
            generation,
            current_owner_epoch,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolBinding {
    pub(crate) package_id: String,
    pub(crate) package_version: u64,
    pub(crate) package_digest: String,
    pub(crate) handler_ref: String,
    pub(crate) host_operation: String,
    pub(crate) max_result_bytes: u64,
}

impl PrivateToolBinding {
    fn validate(&self) -> bool {
        valid_ref(&self.package_id)
            && self.package_version > 0
            && valid_digest(&self.package_digest)
            && valid_ref(&self.handler_ref)
            && valid_ref(&self.host_operation)
            && self.max_result_bytes > 0
            && usize::try_from(self.max_result_bytes).is_ok()
    }

    pub(crate) fn matches(&self, request: &GenericTransportRequest) -> bool {
        self.package_id == request.package_id
            && self.package_version == request.package_version
            && self.package_digest == request.package_digest
            && self.handler_ref == request.handler_ref
            && self.host_operation == request.host_operation
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolDeclaration {
    pub(crate) task_port_ref: String,
    pub(crate) caller_idempotency_key: String,
    pub(crate) declaration_sha256: String,
    pub(crate) bindings: Vec<PrivateToolBinding>,
}

impl PrivateToolDeclaration {
    fn validate(&self) -> Result<(), &'static str> {
        let mut bindings = HashSet::new();
        if !valid_task_port_ref(&self.task_port_ref)
            || self.caller_idempotency_key.is_empty()
            || self.caller_idempotency_key.len() > 200
            || !self
                .caller_idempotency_key
                .bytes()
                .all(|byte| (33..=126).contains(&byte))
            || !valid_digest(&self.declaration_sha256)
            || self.bindings.is_empty()
            || !self.bindings.iter().all(|binding| {
                binding.validate()
                    && bindings.insert((
                        &binding.package_id,
                        binding.package_version,
                        &binding.package_digest,
                        &binding.handler_ref,
                        &binding.host_operation,
                    ))
            })
        {
            return Err(INVALID);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PrivateToolOperation {
    Query,
    Execute,
    Reconcile,
}

/// Exact existing GenericPackageTransportRequest v1 shape. Python validates its
/// canonical digest before transport; retain that digest without re-encoding it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct GenericTransportRequest {
    pub(crate) schema_version: String,
    pub(crate) operation: PrivateToolOperation,
    pub(crate) package_id: String,
    pub(crate) package_version: u64,
    pub(crate) package_digest: String,
    pub(crate) handler_ref: String,
    pub(crate) host_operation: String,
    pub(crate) attempt_ref: String,
    pub(crate) idempotency_key: String,
    pub(crate) effect_receipt_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) current_owner_epoch: Option<String>,
    pub(crate) arguments: Value,
    pub(crate) execution_id: String,
    pub(crate) generation: u64,
    pub(crate) step_id: String,
    pub(crate) controller_request_sha256: String,
    pub(crate) timeout_ms: u64,
    pub(crate) request_sha256: String,
}

impl GenericTransportRequest {
    fn validate(&self) -> Result<(), &'static str> {
        let execute = self.operation == PrivateToolOperation::Execute;
        let valid_authority = match &self.current_owner_epoch {
            Some(epoch) => {
                !epoch.is_empty()
                    && epoch.chars().count() <= 192
                    && self.effect_receipt_ref.is_none()
            }
            None => execute == self.effect_receipt_ref.is_some(),
        };
        if self.schema_version != "1.0"
            || ![
                &self.package_id,
                &self.handler_ref,
                &self.host_operation,
                &self.attempt_ref,
                &self.execution_id,
                &self.step_id,
            ]
            .iter()
            .all(|value| valid_ref(value))
            || self.package_version == 0
            || self.generation == 0
            || !valid_idempotency_key(&self.idempotency_key)
            || !valid_digest(&self.package_digest)
            || !valid_digest(&self.controller_request_sha256)
            || !valid_digest(&self.request_sha256)
            || !(1..=3_600_000).contains(&self.timeout_ms)
            || !valid_authority
            || self
                .effect_receipt_ref
                .as_ref()
                .is_some_and(|value| !valid_ref(value))
            || self
                .arguments
                .as_object()
                .is_none_or(|arguments| !execute && !arguments.is_empty())
        {
            return Err(INVALID);
        }
        Ok(())
    }

    fn identity(&self) -> AttemptIdentity {
        AttemptIdentity {
            package_id: self.package_id.clone(),
            package_version: self.package_version,
            package_digest: self.package_digest.clone(),
            handler_ref: self.handler_ref.clone(),
            host_operation: self.host_operation.clone(),
            execution_id: self.execution_id.clone(),
            generation: self.generation,
            step_id: self.step_id.clone(),
            attempt_ref: self.attempt_ref.clone(),
            idempotency_key: self.idempotency_key.clone(),
            current_owner_epoch: self.current_owner_epoch.clone(),
            controller_request_sha256: self.controller_request_sha256.clone(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct PrivateToolLoan {
    loan_id: String,
    lease_token: Arc<str>,
}

impl PrivateToolLoan {
    pub(crate) fn loan_id(&self) -> &str {
        &self.loan_id
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct PrivateToolCall {
    pub(crate) loan_id: String,
    pub(crate) request_id: String,
    pub(crate) authority_token: String,
    pub(crate) caller: NativeCallerScope,
    pub(crate) declaration: PrivateToolDeclaration,
    pub(crate) root: NativeRootBinding,
    pub(crate) request: GenericTransportRequest,
}

/// This is an explicit business-result message, not the emit/instance ACK.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolResultSubmission {
    pub(crate) loan_id: String,
    pub(crate) request_id: String,
    pub(crate) authority_token: String,
    pub(crate) execution_id: String,
    pub(crate) generation: u64,
    pub(crate) attempt_ref: String,
    pub(crate) controller_request_sha256: String,
    pub(crate) request_sha256: String,
    pub(crate) result: Value,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct PrivateToolResultReceipt {
    pub(crate) recorded: bool,
    pub(crate) duplicate: bool,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct PrivateToolCallClaimReceipt {
    pub(crate) authorized: bool,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PrivateToolLoanPhase {
    Borrowed,
    AdmissionPending,
    Active,
    Cancelled,
    Releasing,
    ReleaseFailed,
    Released,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PrivateToolAttemptPhase {
    Pending,
    OutcomeUnknown,
    Completed,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
struct AttemptIdentity {
    package_id: String,
    package_version: u64,
    package_digest: String,
    handler_ref: String,
    host_operation: String,
    execution_id: String,
    generation: u64,
    step_id: String,
    attempt_ref: String,
    idempotency_key: String,
    current_owner_epoch: Option<String>,
    controller_request_sha256: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct PrivateToolAttemptStatus {
    identity: AttemptIdentity,
    request_id: String,
    request_sha256: String,
    phase: PrivateToolAttemptPhase,
}

#[derive(Debug, Serialize)]
pub(crate) struct PrivateToolLoanStatus {
    pub(crate) loan_id: String,
    pub(crate) declaration_sha256: String,
    pub(crate) phase: PrivateToolLoanPhase,
    pub(crate) root: Option<NativeRootBinding>,
    pub(crate) attempts: Vec<PrivateToolAttemptStatus>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReleaseReason {
    NeverSubmitted,
    ProvenUnadmitted,
    RootRetirement,
    NativeSessionEnded,
}

type ReleasePort = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;
type AttemptKey = (String, String);

struct PendingCall {
    call: PrivateToolCall,
    identity: AttemptIdentity,
    phase: PrivateToolAttemptPhase,
    dispatching: bool,
    max_result_bytes: u64,
    result: Option<Value>,
    result_evidence: Option<ResultEvidence>,
    sequence_mcp: Option<sequence_mcp::SequenceMcpAdmission>,
    native_task_draft: bool,
    inline_image: Option<task_draft::TaskDraftImageFingerprint>,
}

// These are the original measurements.py framework dimensions, not provider
// telemetry. Inspecting their evidence does not calculate or settle a budget.
const FRAMEWORK_MEASUREMENT_DIMENSIONS: [&str; 16] = [
    "wall_time_ms",
    "active_time_ms",
    "tool_cost_units",
    "search_queries",
    "page_reads",
    "site_rate_units",
    "model_retries",
    "tool_retries",
    "protocol_corrections",
    "main_lease_ms",
    "child_lease_ms",
    "artifact_bytes",
    "model_projection_bytes",
    "ui_projection_bytes",
    "step_working_set_bytes",
    "database_write_bytes",
];
const PROVIDER_OBSERVATION_DIMENSIONS: [&str; 5] = [
    "input_tokens",
    "output_tokens",
    "context_resident_tokens",
    "total_tokens",
    "model_cost_microunits",
];

enum ResultEvidence {
    ImmutableJson,
    Host(HostResultEvidence),
}

struct HostResultEvidence {
    business_known: bool,
    business_fields: Value,
    framework_usage: BTreeMap<&'static str, Option<u64>>,
    measurement_owner: Option<String>,
    provenance_authorities: HashSet<(String, String)>,
}

impl ResultEvidence {
    fn read(value: &Value, request: &GenericTransportRequest) -> Result<Self, &'static str> {
        let common_receipt = value.get("outcome_known").is_some()
            || value.get("cumulative_usage").is_some()
            || value.get("status").and_then(Value::as_str) == Some("outcome_unknown");
        if !common_receipt {
            return Ok(Self::ImmutableJson);
        }
        Ok(Self::Host(HostResultEvidence::read(value, request)?))
    }

    fn resolved(&self) -> bool {
        match self {
            Self::ImmutableJson => true,
            Self::Host(receipt) => {
                receipt.business_known && receipt.framework_usage.values().all(Option::is_some)
            }
        }
    }

    fn permits_refinement(&self, next: &Self) -> bool {
        let (Self::Host(previous), Self::Host(next)) = (self, next) else {
            return false;
        };
        if self.resolved()
            || (previous.business_known && !next.business_known)
            || (previous.business_known == next.business_known
                && previous.business_fields != next.business_fields)
            || previous.provenance_authorities != next.provenance_authorities
            || matches!(
                (&previous.measurement_owner, &next.measurement_owner),
                (Some(old), Some(new)) if old != new
            )
        {
            return false;
        }
        let mut progressed = !previous.business_known && next.business_known;
        for (dimension, old) in &previous.framework_usage {
            match (old, next.framework_usage[dimension]) {
                (Some(old), Some(new)) if new >= *old => progressed |= new > *old,
                (None, Some(_)) => progressed = true,
                (None, None) => {}
                _ => return false,
            }
        }
        progressed
    }
}

impl HostResultEvidence {
    fn read(value: &Value, request: &GenericTransportRequest) -> Result<Self, &'static str> {
        let object = value.as_object().ok_or(INVALID)?;
        for field in [
            "attempt_ref",
            "result_ref",
            "status",
            "disposition",
            "executed",
            "effect",
            "outcome_known",
            "retryable",
            "result",
            "cumulative_usage",
            "measurement_provenance",
            "error",
            "completed_at_unix_ms",
        ] {
            if !object.contains_key(field) {
                return Err(INVALID);
            }
        }
        if value.get("attempt_ref").and_then(Value::as_str) != Some(&request.attempt_ref)
            || !["result_ref", "disposition"]
                .iter()
                .all(|field| receipt_string(value.get(*field)).is_ok())
            || !["executed", "effect"]
                .iter()
                .all(|field| value[*field].is_null() || value[*field].is_boolean())
            || !value["retryable"].is_boolean()
            || value["completed_at_unix_ms"].as_u64().is_none()
            || !(value["error"].is_null() || value["error"].is_object())
            || value
                .get("canonical_artifact_commits")
                .is_some_and(|commits| commits.as_array().is_none_or(|commits| !commits.is_empty()))
        {
            return Err(INVALID);
        }
        let status = value["status"].as_str().ok_or(INVALID)?;
        if !matches!(
            status,
            "succeeded" | "failed" | "cancelled" | "outcome_unknown"
        ) {
            return Err(INVALID);
        }
        let business_known = value["outcome_known"].as_bool().ok_or(INVALID)?;
        let responsibility = optional_receipt_string(value.get("responsibility_receipt_ref"))?;
        let receipt = optional_receipt_string(value.get("receipt_ref"))?;
        let measurement_owner =
            optional_receipt_string(value.get("measurement_responsibility_receipt_ref"))?;
        let usage = value["cumulative_usage"].as_object().ok_or(INVALID)?;
        let mut framework_usage = BTreeMap::new();
        for dimension in FRAMEWORK_MEASUREMENT_DIMENSIONS {
            framework_usage.insert(
                dimension,
                read_measurement(usage.get(dimension).ok_or(INVALID)?, false)?,
            );
        }
        for dimension in PROVIDER_OBSERVATION_DIMENSIONS {
            if let Some(measurement) = usage.get(dimension) {
                read_measurement(measurement, true)?;
            }
        }
        let measurement_unknown = framework_usage.values().any(Option::is_none);
        if measurement_unknown != measurement_owner.is_some()
            || if business_known {
                status == "outcome_unknown" || responsibility.is_some()
            } else {
                status != "outcome_unknown"
                    || !value["executed"].is_null()
                    || !value["effect"].is_null()
                    || responsibility.is_none()
                    || receipt != responsibility
                    || measurement_owner != responsibility
            }
        {
            return Err(INVALID);
        }
        let provenance = value["measurement_provenance"].as_array().ok_or(INVALID)?;
        if !(1..=16).contains(&provenance.len()) {
            return Err(INVALID);
        }
        let mut provenance_authorities = HashSet::new();
        for item in provenance {
            if item.get("attempt_ref").and_then(Value::as_str) != Some(&request.attempt_ref)
                || item.get("generation").and_then(Value::as_u64) != Some(request.generation)
                || item.get("cumulative").and_then(Value::as_bool) != Some(true)
            {
                return Err(INVALID);
            }
            provenance_authorities.insert((
                receipt_string(item.get("authority_ref"))?.to_owned(),
                receipt_string(item.get("source_kind"))?.to_owned(),
            ));
        }
        let mut business_fields = object.clone();
        for field in [
            "cumulative_usage",
            "measurement_provenance",
            "measurement_responsibility_receipt_ref",
            "completed_at_unix_ms",
        ] {
            business_fields.remove(field);
        }
        Ok(Self {
            business_known,
            business_fields: Value::Object(business_fields),
            framework_usage,
            measurement_owner,
            provenance_authorities,
        })
    }
}

fn read_measurement(
    value: &Value,
    provider_observation: bool,
) -> Result<Option<u64>, &'static str> {
    let object = value.as_object().ok_or(INVALID)?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "state" | "value"))
    {
        return Err(INVALID);
    }
    match value.get("state").and_then(Value::as_str) {
        Some("known") => value
            .get("value")
            .and_then(Value::as_u64)
            .map(Some)
            .ok_or(INVALID),
        Some("unknown") => {
            if value.get("value").is_some_and(|value| !value.is_null()) {
                return Err(INVALID);
            }
            Ok(None)
        }
        Some("unreported") if provider_observation => {
            if value.get("value").is_some_and(|value| !value.is_null()) {
                return Err(INVALID);
            }
            Ok(None)
        }
        _ => Err(INVALID),
    }
}

fn receipt_string(value: Option<&Value>) -> Result<&str, &'static str> {
    value
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.chars().count() <= 192)
        .ok_or(INVALID)
}

fn optional_receipt_string(value: Option<&Value>) -> Result<Option<String>, &'static str> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => Ok(Some(receipt_string(Some(value))?.to_owned())),
    }
}

struct LoanState {
    handle: PrivateToolLoan,
    caller: NativeCallerScope,
    declaration: PrivateToolDeclaration,
    root: Option<NativeRootBinding>,
    phase: PrivateToolLoanPhase,
    release_reason: Option<ReleaseReason>,
    release: Option<ReleasePort>,
    attempts: BTreeMap<AttemptKey, PendingCall>,
    sequence_mcp_binding: Option<sequence_mcp::FrozenSequenceMcpBinding>,
    task_draft: Option<Arc<task_draft::NativeTaskDraftGrant>>,
    task_draft_images: task_draft::TaskDraftImages,
    active_resource_leases: usize,
    resource_retirement_pending: bool,
    cancelled_executions: HashSet<String>,
    session: Option<crate::llm_workbench::NativeWorkbenchSession>,
    session_subscription: Option<yichen_managed_sidecar::ManagedSidecarRuntimeSubscription>,
}

#[derive(Default)]
struct HostState {
    loans: HashMap<String, LoanState>,
}

#[derive(Clone, Default)]
pub(crate) struct PrivateToolHost {
    inner: Arc<(Mutex<HostState>, Condvar)>,
}

impl PrivateToolHost {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Each materialization gets its own loan, including idempotent submission
    /// duplicates. Releasing an unadopted duplicate cannot revoke the adopted one.
    pub(crate) fn borrow(
        &self,
        caller: NativeCallerScope,
        declaration: PrivateToolDeclaration,
        release: impl Fn() -> Result<(), String> + Send + Sync + 'static,
    ) -> Result<PrivateToolLoan, &'static str> {
        self.borrow_with_session(caller, declaration, None, release)
    }

    pub(crate) fn borrow_with_session(
        &self,
        caller: NativeCallerScope,
        declaration: PrivateToolDeclaration,
        session: Option<crate::llm_workbench::NativeWorkbenchSession>,
        release: impl Fn() -> Result<(), String> + Send + Sync + 'static,
    ) -> Result<PrivateToolLoan, &'static str> {
        declaration.validate()?;
        if let Some(session) = &session {
            session.require_current()?;
        }
        let weak = Arc::downgrade(&self.inner);
        let session_subscription = session.as_ref().map(|session| {
            session.subscribe_invalidation(move || {
                if let Some(host) = weak.upgrade() {
                    host.1.notify_all();
                }
            })
        });
        let handle = PrivateToolLoan {
            loan_id: random_token()?,
            lease_token: random_token()?.into(),
        };
        let mut state = self.lock()?;
        state.loans.retain(|_, borrowed| {
            borrowed.phase != PrivateToolLoanPhase::Released
                || Arc::strong_count(&borrowed.handle.lease_token) > 1
        });
        if state.loans.contains_key(&handle.loan_id) {
            return Err(UNAVAILABLE);
        }
        state.loans.insert(
            handle.loan_id.clone(),
            LoanState {
                handle: handle.clone(),
                caller,
                declaration,
                root: None,
                phase: PrivateToolLoanPhase::Borrowed,
                release_reason: None,
                release: Some(Arc::new(release)),
                attempts: BTreeMap::new(),
                sequence_mcp_binding: None,
                task_draft: None,
                task_draft_images: task_draft::TaskDraftImages::default(),
                active_resource_leases: 0,
                resource_retirement_pending: false,
                cancelled_executions: HashSet::new(),
                session,
                session_subscription,
            },
        );
        Ok(handle)
    }

    /// Call before sending the original Task submission, not after its reply.
    /// An uncertain submission retains the lease until a native lifecycle proof.
    pub(crate) fn begin_submission(&self, loan: &PrivateToolLoan) -> Result<(), &'static str> {
        let mut state = self.lock()?;
        let borrowed = lookup_loan_mut(&mut state, loan)?;
        require_current_session(borrowed)?;
        task_draft::require_captured(borrowed)?;
        match borrowed.phase {
            PrivateToolLoanPhase::Borrowed => {
                borrowed.phase = PrivateToolLoanPhase::AdmissionPending;
                Ok(())
            }
            PrivateToolLoanPhase::AdmissionPending => Ok(()),
            _ => Err(LIFECYCLE),
        }
    }

    /// Native trusted adoption may arrive before the submit response.
    pub(crate) fn bind_root(
        &self,
        loan: &PrivateToolLoan,
        root: NativeRootBinding,
    ) -> Result<(), &'static str> {
        root.validate()?;
        let mut state = self.lock()?;
        let borrowed = lookup_loan_mut(&mut state, loan)?;
        task_draft::require_external_task_ref(borrowed, root.external_task_ref.as_deref())?;
        if let Some(existing) = &borrowed.root {
            if existing != &root {
                return Err(SCOPE_MISMATCH);
            }
            return match borrowed.phase {
                PrivateToolLoanPhase::Active | PrivateToolLoanPhase::Cancelled => Ok(()),
                _ => Err(LIFECYCLE),
            };
        }
        if borrowed.phase != PrivateToolLoanPhase::AdmissionPending {
            return Err(LIFECYCLE);
        }
        borrowed.root = Some(root);
        borrowed.phase = PrivateToolLoanPhase::Active;
        Ok(())
    }

    pub(crate) fn require_skill_loan(
        &self, handle: &PrivateToolLoan, root: &NativeRootBinding, execution_id: &str, settling: bool,
    ) -> Result<(), &'static str> {
        let mut state = self.lock()?;
        let loan = lookup_loan_mut(&mut state, handle)?;
        require_current_session(loan)?;
        require_root(loan, root)?;
        if !matches!(loan.phase, PrivateToolLoanPhase::Active | PrivateToolLoanPhase::Cancelled)
            || (!settling && (loan.phase != PrivateToolLoanPhase::Active
                || loan.cancelled_executions.contains(execution_id)))
        {
            return Err(LIFECYCLE);
        }
        Ok(())
    }

    /// Emit only transports a request. Its ACK cannot produce a business result.
    /// Query/reconcile never dispatch or replay a possibly executed operation.
    pub(crate) fn invoke(
        &self,
        loan: &PrivateToolLoan,
        execution: &AuthorizedExecution,
        request: GenericTransportRequest,
        emit: impl FnOnce(&PrivateToolCall) -> Result<(), String>,
    ) -> Result<Value, &'static str> {
        self.invoke_with_dispatch(loan, execution, request, false, |call, _| emit(call))
    }

    /// Native opt-in for the frozen exact binding only. Other bindings retain
    /// their original renderer dispatch. Neither path treats an ACK as a result.
    pub(crate) fn invoke_with_native_sequence_mcp(
        &self,
        loan: &PrivateToolLoan,
        execution: &AuthorizedExecution,
        request: GenericTransportRequest,
        emit: impl FnOnce(&PrivateToolCall) -> Result<(), String>,
        execute: impl FnOnce(NativeSequenceMcpAttempt) -> Result<(), String>,
    ) -> Result<Value, &'static str> {
        self.invoke_with_dispatch(loan, execution, request, true, |call, attempt| {
            match attempt {
                Some(attempt) => execute(attempt),
                None => emit(call),
            }
        })
    }

    fn invoke_with_dispatch(
        &self,
        loan: &PrivateToolLoan,
        execution: &AuthorizedExecution,
        request: GenericTransportRequest,
        native_sequence_mcp_adapter: bool,
        emit: impl FnOnce(&PrivateToolCall, Option<NativeSequenceMcpAttempt>) -> Result<(), String>,
    ) -> Result<Value, &'static str> {
        request.validate()?;
        if execution.execution_id != request.execution_id
            || execution.generation != request.generation
            || execution.current_owner_epoch != request.current_owner_epoch
        {
            return Err(SCOPE_MISMATCH);
        }
        let expires = Instant::now()
            .checked_add(Duration::from_millis(request.timeout_ms))
            .ok_or(INVALID)?;
        let key = (request.execution_id.clone(), request.attempt_ref.clone());
        let mut state = self.lock()?;
        let borrowed = lookup_loan_mut(&mut state, loan)?;
        require_current_session(borrowed)?;
        require_root(borrowed, &execution.root)?;
        if !matches!(
            borrowed.phase,
            PrivateToolLoanPhase::Active | PrivateToolLoanPhase::Cancelled
        ) {
            return Err(RELEASED);
        }
        let max_result_bytes = borrowed
            .declaration
            .bindings
            .iter()
            .find(|binding| binding.matches(&request))
            .map(|binding| binding.max_result_bytes)
            .ok_or(SCOPE_MISMATCH)?;
        if let Some(existing) = borrowed.attempts.get(&key) {
            if existing.identity != request.identity()
                || (request.operation == PrivateToolOperation::Execute
                    && existing.call.request != request)
            {
                return Err(CONFLICT);
            }
            if existing.result.is_some() {
                return completed(existing, &key, &borrowed.task_draft_images);
            }
            if request.operation != PrivateToolOperation::Execute {
                return Err(UNKNOWN);
            }
            return self.wait(state, loan, &key, expires);
        }
        if request.operation != PrivateToolOperation::Execute {
            return Ok(json!({"state": "absent"}));
        }
        if borrowed.phase == PrivateToolLoanPhase::Cancelled {
            return Err("llm.workbench.private_tool.root_cancelled");
        }
        if borrowed
            .cancelled_executions
            .contains(&request.execution_id)
        {
            return Err("llm.workbench.private_tool.execution_cancelled");
        }
        let call = PrivateToolCall {
            loan_id: loan.loan_id.clone(),
            request_id: random_token()?,
            authority_token: random_token()?,
            caller: borrowed.caller.clone(),
            declaration: borrowed.declaration.clone(),
            root: execution.root.clone(),
            request,
        };
        if borrowed
            .attempts
            .values()
            .any(|pending| pending.call.request_id == call.request_id)
        {
            return Err(UNAVAILABLE);
        }
        // This location is reached only for a new, admitted Execute. Existing
        // attempts, queries and reconciliation return above without minting.
        let native_draft = task_draft::prepare_admission(borrowed, &call)?;
        let sequence_mcp = sequence_mcp::prepare_admission(
            borrowed,
            &call,
            expires,
            native_sequence_mcp_adapter,
        )?;
        let native_binding = sequence_mcp
            .as_ref()
            .map(|admission| admission.binding.clone());
        borrowed.attempts.insert(
            key.clone(),
            PendingCall {
                identity: call.request.identity(),
                call: call.clone(),
                phase: PrivateToolAttemptPhase::Pending,
                dispatching: true,
                max_result_bytes,
                result: None,
                result_evidence: None,
                sequence_mcp,
                native_task_draft: native_draft.is_some(),
                inline_image: None,
            },
        );
        drop(state);
        // Construct the RAII handle only after releasing the broker mutex:
        // dropping it, including during callback unwinding, takes that mutex.
        let native_attempt = native_binding.map(|binding| {
            NativeSequenceMcpAttempt::from_admission(
                self.clone(),
                loan.clone(),
                call.clone(),
                binding,
            )
        });
        // Never hold the broker mutex across a renderer callback or host cleanup.
        let emitted = catch_unwind(AssertUnwindSafe(|| match native_draft {
            Some(grant) => task_draft::dispatch(self, loan, &call, &key, grant, expires)
                .map_err(str::to_owned),
            None => emit(&call, native_attempt),
        }))
            .ok()
            .is_some_and(|result| result.is_ok());
        let mut state = self.lock()?;
        let borrowed = lookup_loan_mut(&mut state, loan)?;
        let pending = borrowed.attempts.get_mut(&key).ok_or(UNKNOWN)?;
        pending.dispatching = false;
        self.inner.1.notify_all();
        if !emitted {
            if pending.result.is_some() {
                return completed(pending, &key, &borrowed.task_draft_images);
            }
            pending.phase = PrivateToolAttemptPhase::OutcomeUnknown;
            self.inner.1.notify_all();
            return Err(UNKNOWN);
        }
        self.wait(state, loan, &key, expires)
    }

    /// Read-only native verification of the complete emitted call. This proves
    /// authenticity, not permission to replay Execute; status/dedup still apply.
    pub(crate) fn claim_call(
        &self,
        authority: &NativeResultAuthority,
        call: &Value,
    ) -> Result<PrivateToolCallClaimReceipt, &'static str> {
        let state = self.lock()?;
        claimed_call(&state, authority, call)?;
        Ok(PrivateToolCallClaimReceipt { authorized: true })
    }

    pub(crate) fn authorize_resource_access(
        &self,
        authority: &NativeResultAuthority,
        call: &Value,
        kind: PrivateToolResourceAccessKind,
    ) -> Result<PrivateToolResourceAccessProof, &'static str> {
        let state = self.lock()?;
        let (loan, pending) = claimed_call(&state, authority, call)?;
        if !matches!(
            loan.phase,
            PrivateToolLoanPhase::Active | PrivateToolLoanPhase::Cancelled
        ) {
            return Err(RELEASED);
        }
        if kind != PrivateToolResourceAccessKind::Read
            && (loan.phase != PrivateToolLoanPhase::Active
                || pending.phase != PrivateToolAttemptPhase::Pending
                || loan
                    .cancelled_executions
                    .contains(&pending.identity.execution_id))
        {
            return Err(resource_not_pending(kind));
        }
        Ok(PrivateToolResourceAccessProof {
            host: Arc::downgrade(&self.inner),
            loan_id: loan.handle.loan_id.clone(),
            caller: loan.caller.clone(),
            root: pending.call.root.clone(),
            identity: pending.identity.clone(),
            request_id: pending.call.request_id.clone(),
            authority_token: pending.call.authority_token.clone(),
            request_sha256: pending.call.request.request_sha256.clone(),
            kind,
        })
    }

    /// Recheck just before bounded native I/O. The per-loan lease protects an
    /// already accepted operation, without holding the global broker mutex
    /// across filesystem work or allowing retirement to discard its authority.
    pub(crate) fn with_resource_access<T>(
        &self,
        proof: &PrivateToolResourceAccessProof,
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let _lease = self.acquire_resource_access(proof)?;
        operation()
    }

    pub(crate) fn acquire_resource_access(
        &self,
        proof: &PrivateToolResourceAccessProof,
    ) -> Result<PrivateToolResourceLease, &'static str> {
        if !Weak::ptr_eq(&proof.host, &Arc::downgrade(&self.inner)) {
            return Err(SCOPE_MISMATCH);
        }
        let lease = {
            let mut state = self.lock()?;
            let loan = state.loans.get_mut(&proof.loan_id).ok_or(SCOPE_MISMATCH)?;
            validate_resource_proof(loan, proof)?;
            loan.active_resource_leases = loan
                .active_resource_leases
                .checked_add(1)
                .ok_or(UNAVAILABLE)?;
            PrivateToolResourceLease {
                host: Arc::clone(&self.inner),
                loan_id: loan.handle.loan_id.clone(),
                lease_token: Arc::clone(&loan.handle.lease_token),
            }
        };
        Ok(lease)
    }

    pub(crate) fn validate_resource_access(
        &self,
        proof: &PrivateToolResourceAccessProof,
    ) -> Result<(), &'static str> {
        if !Weak::ptr_eq(&proof.host, &Arc::downgrade(&self.inner)) {
            return Err(SCOPE_MISMATCH);
        }
        let state = self.lock()?;
        validate_resource_proof(
            state.loans.get(&proof.loan_id).ok_or(SCOPE_MISMATCH)?,
            proof,
        )
    }

    pub(crate) fn has_active_resource_operations(
        &self,
        loan: &PrivateToolLoan,
    ) -> Result<bool, &'static str> {
        let state = self.lock()?;
        let borrowed = state.loans.get(&loan.loan_id).ok_or(SCOPE_MISMATCH)?;
        if borrowed.handle.lease_token != loan.lease_token {
            return Err(SCOPE_MISMATCH);
        }
        Ok(borrowed.active_resource_leases != 0)
    }

    /// Preserve the full JSON receipt. Only an unresolved common HostResult may
    /// monotonically acquire evidence under the original exact authority.
    pub(crate) fn submit_result(
        &self,
        authority: &NativeResultAuthority,
        submission: PrivateToolResultSubmission,
    ) -> Result<PrivateToolResultReceipt, &'static str> {
        let mut state = self.lock()?;
        let borrowed = state
            .loans
            .get_mut(&submission.loan_id)
            .ok_or(SCOPE_MISMATCH)?;
        if borrowed.caller != authority.caller {
            return Err(SCOPE_MISMATCH);
        }
        require_current_session(borrowed)?;
        if !accepts_original_receipt(borrowed) {
            return Err(RELEASED);
        }
        let pending = borrowed
            .attempts
            .get_mut(&(
                submission.execution_id.clone(),
                submission.attempt_ref.clone(),
            ))
            .ok_or(SCOPE_MISMATCH)?;
        if pending.sequence_mcp.is_some() || pending.native_task_draft {
            return Err(SCOPE_MISMATCH);
        }
        self.record_pending_result(pending, submission)
    }

    /// Shared settlement, not an authority constructor. Both callers must first
    /// validate their own genuine original result authority under this lock.
    fn record_pending_result(
        &self,
        pending: &mut PendingCall,
        submission: PrivateToolResultSubmission,
    ) -> Result<PrivateToolResultReceipt, &'static str> {
        let request = &pending.call.request;
        if pending.call.loan_id != submission.loan_id
            || request.execution_id != submission.execution_id
            || request.attempt_ref != submission.attempt_ref
            || pending.call.request_id != submission.request_id
            || pending.call.authority_token != submission.authority_token
            || request.generation != submission.generation
            || request.controller_request_sha256 != submission.controller_request_sha256
            || request.request_sha256 != submission.request_sha256
        {
            return Err(SCOPE_MISMATCH);
        }
        let duplicate = pending.result.as_ref() == Some(&submission.result);
        let evidence = if duplicate {
            None
        } else {
            Some(ResultEvidence::read(&submission.result, request)?)
        };
        // GenericToolPackageHost bounds the canonical business value, not the
        // common receipt's measurement/provenance envelope. IPC framing is separate.
        let bounded_result = if matches!(
            evidence.as_ref().or(pending.result_evidence.as_ref()),
            Some(ResultEvidence::Host(_))
        ) {
            submission.result.get("result").ok_or(INVALID)?
        } else {
            &submission.result
        };
        let result_bytes = serde_json::to_vec(bounded_result).map_err(|_| INVALID)?;
        if u64::try_from(result_bytes.len()).map_err(|_| INVALID)? > pending.max_result_bytes {
            return Err("llm.workbench.private_tool.result_too_large");
        }
        if !duplicate {
            let evidence = evidence.ok_or(INVALID)?;
            if pending.result.is_some()
                && !pending
                    .result_evidence
                    .as_ref()
                    .is_some_and(|previous| previous.permits_refinement(&evidence))
            {
                return Err(CONFLICT);
            }
            pending.phase = if evidence.resolved() {
                PrivateToolAttemptPhase::Completed
            } else {
                PrivateToolAttemptPhase::OutcomeUnknown
            };
            pending.result = Some(submission.result);
            pending.result_evidence = Some(evidence);
        }
        self.inner.1.notify_all();
        Ok(PrivateToolResultReceipt {
            recorded: true,
            duplicate,
        })
    }

    /// Only an observed native root cancellation stops new calls. It neither
    /// revokes the loan nor discards an unconfirmed write or its eventual result.
    pub(crate) fn mark_root_cancelled(
        &self,
        loan: &PrivateToolLoan,
        root: &NativeRootBinding,
    ) -> Result<(), &'static str> {
        let mut state = self.lock()?;
        let borrowed = lookup_loan_mut(&mut state, loan)?;
        require_root(borrowed, root)?;
        if borrowed.phase == PrivateToolLoanPhase::Released
            || borrowed.phase == PrivateToolLoanPhase::ReleaseFailed
                && borrowed.release_reason == Some(ReleaseReason::RootRetirement)
        {
            return Ok(());
        }
        if !matches!(
            borrowed.phase,
            PrivateToolLoanPhase::Active | PrivateToolLoanPhase::Cancelled
        ) {
            return Err(LIFECYCLE);
        }
        borrowed.phase = PrivateToolLoanPhase::Cancelled;
        for pending in borrowed.attempts.values_mut() {
            if pending.result.is_none() {
                pending.phase = PrivateToolAttemptPhase::OutcomeUnknown;
            }
        }
        self.inner.1.notify_all();
        Ok(())
    }

    pub(crate) fn mark_executions_cancelled(
        &self,
        loan: &PrivateToolLoan,
        root: &NativeRootBinding,
        execution_ids: &[String],
    ) -> Result<(), &'static str> {
        if execution_ids.is_empty()
            || execution_ids.len() > 4096
            || execution_ids
                .iter()
                .any(|id| !valid_scope(id) || id == &root.root_execution_id)
        {
            return Err(INVALID);
        }
        let mut state = self.lock()?;
        let borrowed = lookup_loan_mut(&mut state, loan)?;
        require_root(borrowed, root)?;
        if borrowed.phase == PrivateToolLoanPhase::Released
            || borrowed.phase == PrivateToolLoanPhase::ReleaseFailed
                && borrowed.release_reason == Some(ReleaseReason::RootRetirement)
        {
            return Ok(());
        }
        if !matches!(
            borrowed.phase,
            PrivateToolLoanPhase::Active | PrivateToolLoanPhase::Cancelled
        ) {
            return Err(LIFECYCLE);
        }
        borrowed
            .cancelled_executions
            .extend(execution_ids.iter().cloned());
        for pending in borrowed.attempts.values_mut() {
            if borrowed
                .cancelled_executions
                .contains(&pending.identity.execution_id)
                && pending.result.is_none()
            {
                pending.phase = PrivateToolAttemptPhase::OutcomeUnknown;
            }
        }
        self.inner.1.notify_all();
        Ok(())
    }

    pub(crate) fn status(
        &self,
        caller: &NativeCallerScope,
        loan_id: &str,
    ) -> Result<PrivateToolLoanStatus, &'static str> {
        let state = self.lock()?;
        let borrowed = state.loans.get(loan_id).ok_or(SCOPE_MISMATCH)?;
        if &borrowed.caller != caller {
            return Err(SCOPE_MISMATCH);
        }
        Ok(PrivateToolLoanStatus {
            loan_id: loan_id.to_owned(),
            declaration_sha256: borrowed.declaration.declaration_sha256.clone(),
            phase: borrowed.phase,
            root: borrowed.root.clone(),
            attempts: borrowed
                .attempts
                .values()
                .map(|pending| PrivateToolAttemptStatus {
                    identity: pending.identity.clone(),
                    request_id: pending.call.request_id.clone(),
                    request_sha256: pending.call.request.request_sha256.clone(),
                    phase: pending.phase,
                })
                .collect(),
        })
    }

    pub(crate) fn resource_retirement_pending(&self, loan: &PrivateToolLoan) -> bool {
        self.lock().is_ok_and(|mut state| {
            lookup_loan_mut(&mut state, loan).is_ok_and(|loan| loan.resource_retirement_pending)
        })
    }

    /// For a loan that has never crossed the original submission boundary.
    pub(crate) fn release_unadmitted(&self, loan: &PrivateToolLoan) -> Result<(), &'static str> {
        self.release(loan, None, ReleaseReason::NeverSubmitted)
    }

    /// The native composition root may call this only after Workbench positively
    /// proves it did not adopt the submission. A timeout/error is not that proof.
    pub(crate) fn reject_unadmitted(&self, loan: &PrivateToolLoan) -> Result<(), &'static str> {
        self.release(loan, None, ReleaseReason::ProvenUnadmitted)
    }

    /// ONLY the original Workbench root-retirement notification may enter here.
    /// Task cancel, view close, user release, and submit/get timeouts may not.
    pub(crate) fn retire_root(
        &self,
        loan: &PrivateToolLoan,
        retired_root: &NativeRootBinding,
    ) -> Result<(), &'static str> {
        self.release(loan, Some(retired_root), ReleaseReason::RootRetirement)
    }

    pub(crate) fn interrupt_session(
        &self,
        loan: &PrivateToolLoan,
        proof: &crate::llm_workbench::NativeWorkbenchInterruptionProof,
    ) -> Result<(), &'static str> {
        let mut state = self.lock()?;
        let borrowed = lookup_loan_mut(&mut state, loan)?;
        let session = borrowed.session.as_ref().ok_or(SCOPE_MISMATCH)?;
        if !proof.matches(
            &borrowed.caller.owner_person_id,
            &borrowed.caller.workspace_id,
            session.runtime_instance_ref(),
        ) {
            return Err(SCOPE_MISMATCH);
        }
        if !matches!(
            borrowed.phase,
            PrivateToolLoanPhase::Released
                | PrivateToolLoanPhase::Releasing
                | PrivateToolLoanPhase::ReleaseFailed
        ) {
            borrowed.phase = PrivateToolLoanPhase::Cancelled;
        }
        borrowed.resource_retirement_pending = true;
        self.inner.1.notify_all();
        Ok(())
    }

    pub(crate) fn retire_ended_session(
        &self,
        loan: &PrivateToolLoan,
        proof: &crate::llm_workbench::NativeWorkbenchEndedProof,
    ) -> Result<(), &'static str> {
        let reason = {
            let state = self.lock()?;
            let borrowed = state.loans.get(&loan.loan_id).ok_or(SCOPE_MISMATCH)?;
            if borrowed.handle.lease_token != loan.lease_token {
                return Err(SCOPE_MISMATCH);
            }
            let session = borrowed.session.as_ref().ok_or(SCOPE_MISMATCH)?;
            if !proof.matches(
                &borrowed.caller.owner_person_id,
                &borrowed.caller.workspace_id,
                session.runtime_instance_ref(),
            ) {
                return Err(SCOPE_MISMATCH);
            }
            if borrowed.phase == PrivateToolLoanPhase::Released {
                return Ok(());
            }
            borrowed
                .release_reason
                .unwrap_or(ReleaseReason::NativeSessionEnded)
        };
        self.release(loan, None, reason)
    }

    fn release(
        &self,
        loan: &PrivateToolLoan,
        root: Option<&NativeRootBinding>,
        reason: ReleaseReason,
    ) -> Result<(), &'static str> {
        let release = {
            let mut state = self.lock()?;
            let borrowed = lookup_loan_mut(&mut state, loan)?;
            if let Some(root) = root {
                require_root(borrowed, root)?;
            }
            if let Some(existing) = borrowed.release_reason {
                if existing != reason {
                    return Err(LIFECYCLE);
                }
                match borrowed.phase {
                    PrivateToolLoanPhase::Released => return Ok(()),
                    PrivateToolLoanPhase::Releasing => {
                        return Err("llm.workbench.private_tool.release_in_progress");
                    }
                    PrivateToolLoanPhase::ReleaseFailed => {}
                    _ => return Err(LIFECYCLE),
                }
            } else if !matches!(
                (reason, borrowed.phase),
                (
                    ReleaseReason::NeverSubmitted,
                    PrivateToolLoanPhase::Borrowed
                ) | (
                    ReleaseReason::ProvenUnadmitted,
                    PrivateToolLoanPhase::AdmissionPending
                ) | (ReleaseReason::RootRetirement, PrivateToolLoanPhase::Active)
                    | (
                        ReleaseReason::RootRetirement,
                        PrivateToolLoanPhase::Cancelled
                    )
                    | (
                        ReleaseReason::NativeSessionEnded,
                        PrivateToolLoanPhase::Borrowed
                    )
                    | (
                        ReleaseReason::NativeSessionEnded,
                        PrivateToolLoanPhase::AdmissionPending
                    )
                    | (
                        ReleaseReason::NativeSessionEnded,
                        PrivateToolLoanPhase::Active
                    )
                    | (
                        ReleaseReason::NativeSessionEnded,
                        PrivateToolLoanPhase::Cancelled
                    )
            ) {
                return Err(LIFECYCLE);
            }
            borrowed.release_reason = Some(reason);
            if borrowed.active_resource_leases > 0 {
                // A manager callback must not wait for filesystem work. Seal
                // new leases now; the original exact retirement is reconciled
                // after the already accepted native operation leaves its lease.
                borrowed.resource_retirement_pending = true;
                borrowed.phase = PrivateToolLoanPhase::ReleaseFailed;
                self.inner.1.notify_all();
                return Err("llm.workbench.private_tool.resource_operations_pending");
            }
            borrowed.resource_retirement_pending = false;
            if borrowed
                .attempts
                .values()
                .any(|pending| pending.dispatching)
            {
                borrowed.phase = PrivateToolLoanPhase::ReleaseFailed;
                self.inner.1.notify_all();
                return Err("llm.workbench.private_tool.release_unconfirmed");
            }
            borrowed.phase = PrivateToolLoanPhase::Releasing;
            self.inner.1.notify_all();
            Arc::clone(borrowed.release.as_ref().ok_or(LIFECYCLE)?)
        };
        let released = catch_unwind(AssertUnwindSafe(|| release()))
            .ok()
            .is_some_and(|result| result.is_ok());
        let mut state = self.lock()?;
        let borrowed = lookup_loan_mut(&mut state, loan)?;
        let retired_draft = if released {
            borrowed.phase = PrivateToolLoanPhase::Released;
            // Caller files were never owned or touched here. Only an authorized
            // final lifecycle event permits discarding in-memory borrowed data.
            borrowed.attempts.clear();
            borrowed.task_draft_images.clear_pending();
            borrowed.declaration.bindings.clear();
            borrowed.release = None;
            borrowed.session_subscription = None;
            borrowed.cancelled_executions.clear();
            borrowed.task_draft.take()
        } else {
            borrowed.phase = PrivateToolLoanPhase::ReleaseFailed;
            None
        };
        self.inner.1.notify_all();
        drop(state);
        drop(retired_draft);
        if released {
            Ok(())
        } else {
            Err("llm.workbench.private_tool.release_unconfirmed")
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, HostState>, &'static str> {
        self.inner.0.lock().map_err(|_| UNAVAILABLE)
    }

    fn wait(
        &self,
        mut state: MutexGuard<'_, HostState>,
        loan: &PrivateToolLoan,
        key: &AttemptKey,
        expires: Instant,
    ) -> Result<Value, &'static str> {
        loop {
            let borrowed = lookup_loan_mut(&mut state, loan)?;
            require_current_session(borrowed)?;
            let pending = borrowed.attempts.get_mut(key).ok_or(UNKNOWN)?;
            if pending.result.is_some() {
                return completed(pending, key, &borrowed.task_draft_images);
            }
            let remaining = expires.saturating_duration_since(Instant::now());
            if remaining.is_zero()
                || borrowed.phase != PrivateToolLoanPhase::Active
                || pending.phase == PrivateToolAttemptPhase::OutcomeUnknown
            {
                pending.phase = PrivateToolAttemptPhase::OutcomeUnknown;
                return Err(UNKNOWN);
            }
            (state, _) = self
                .inner
                .1
                .wait_timeout(state, remaining)
                .map_err(|_| UNAVAILABLE)?;
        }
    }
}

fn lookup_loan_mut<'a>(
    state: &'a mut HostState,
    handle: &PrivateToolLoan,
) -> Result<&'a mut LoanState, &'static str> {
    let loan = state.loans.get_mut(&handle.loan_id).ok_or(SCOPE_MISMATCH)?;
    if loan.handle.lease_token != handle.lease_token {
        return Err(SCOPE_MISMATCH);
    }
    Ok(loan)
}

fn claimed_call<'a>(
    state: &'a HostState,
    authority: &NativeResultAuthority,
    call: &Value,
) -> Result<(&'a LoanState, &'a PendingCall), &'static str> {
    let loan_id = call
        .get("loan_id")
        .and_then(Value::as_str)
        .ok_or(SCOPE_MISMATCH)?;
    let request = call.get("request").ok_or(SCOPE_MISMATCH)?;
    let execution = request
        .get("execution_id")
        .and_then(Value::as_str)
        .ok_or(SCOPE_MISMATCH)?;
    let attempt = request
        .get("attempt_ref")
        .and_then(Value::as_str)
        .ok_or(SCOPE_MISMATCH)?;
    let loan = state.loans.get(loan_id).ok_or(SCOPE_MISMATCH)?;
    if loan.caller != authority.caller {
        return Err(SCOPE_MISMATCH);
    }
    require_current_session(loan)?;
    if !accepts_original_receipt(loan) {
        return Err(RELEASED);
    }
    let pending = loan
        .attempts
        .get(&(execution.to_owned(), attempt.to_owned()))
        .ok_or(SCOPE_MISMATCH)?;
    if pending.sequence_mcp.is_some() || pending.native_task_draft {
        return Err(SCOPE_MISMATCH);
    }
    if !same_claim_json(
        &serde_json::to_value(&pending.call).map_err(|_| UNAVAILABLE)?,
        call,
    ) {
        return Err(SCOPE_MISMATCH);
    }
    Ok((loan, pending))
}

fn accepts_original_receipt(loan: &LoanState) -> bool {
    matches!(
        loan.phase,
        PrivateToolLoanPhase::Active | PrivateToolLoanPhase::Cancelled
    ) || loan.phase == PrivateToolLoanPhase::ReleaseFailed
        && loan.release_reason == Some(ReleaseReason::RootRetirement)
}

fn validate_resource_proof(
    loan: &LoanState,
    proof: &PrivateToolResourceAccessProof,
) -> Result<(), &'static str> {
    if loan.caller != proof.caller || loan.root.as_ref() != Some(&proof.root) {
        return Err(SCOPE_MISMATCH);
    }
    require_current_session(loan)?;
    if !matches!(
        loan.phase,
        PrivateToolLoanPhase::Active | PrivateToolLoanPhase::Cancelled
    ) {
        return Err(RELEASED);
    }
    let pending = loan
        .attempts
        .get(&(
            proof.identity.execution_id.clone(),
            proof.identity.attempt_ref.clone(),
        ))
        .ok_or(SCOPE_MISMATCH)?;
    if pending.identity != proof.identity
        || pending.call.request_id != proof.request_id
        || pending.call.authority_token != proof.authority_token
        || pending.call.request.request_sha256 != proof.request_sha256
    {
        return Err(SCOPE_MISMATCH);
    }
    if proof.kind != PrivateToolResourceAccessKind::Read
        && (loan.phase != PrivateToolLoanPhase::Active
            || pending.phase != PrivateToolAttemptPhase::Pending
            || loan
                .cancelled_executions
                .contains(&pending.identity.execution_id))
    {
        return Err(resource_not_pending(proof.kind));
    }
    Ok(())
}

fn resource_not_pending(kind: PrivateToolResourceAccessKind) -> &'static str {
    if kind == PrivateToolResourceAccessKind::ReadonlyExecute {
        "llm.workbench.private_tool.resource_read_not_pending"
    } else {
        "llm.workbench.private_tool.resource_write_not_pending"
    }
}

fn require_root(loan: &LoanState, root: &NativeRootBinding) -> Result<(), &'static str> {
    if loan.root.as_ref() != Some(root) {
        return Err(SCOPE_MISMATCH);
    }
    Ok(())
}

fn require_current_session(loan: &LoanState) -> Result<(), &'static str> {
    loan.session.as_ref().map_or(
        Ok(()),
        crate::llm_workbench::NativeWorkbenchSession::require_current,
    )
}

fn completed(
    pending: &PendingCall,
    key: &AttemptKey,
    images: &task_draft::TaskDraftImages,
) -> Result<Value, &'static str> {
    let result = pending.result.as_ref().ok_or(UNKNOWN)?;
    images.completed_payload(key, result, pending.inline_image.as_ref())
}

fn same_claim_json(expected: &Value, received: &Value) -> bool {
    match (expected, received) {
        (Value::Number(expected), Value::Number(received)) => {
            // JS serializes 3.0 as 3. Accept exact same values only where its
            // integer representation is safe; never use approximate tolerance.
            const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
            match (expected.as_f64(), received.as_f64()) {
                (Some(expected), Some(received)) => {
                    expected.abs() <= MAX_SAFE_INTEGER
                        && received.abs() <= MAX_SAFE_INTEGER
                        && expected == received
                }
                _ => false,
            }
        }
        (Value::Object(expected), Value::Object(received)) => {
            expected.len() == received.len()
                && expected.iter().all(|(key, expected)| {
                    received
                        .get(key)
                        .is_some_and(|received| same_claim_json(expected, received))
                })
        }
        (Value::Array(expected), Value::Array(received)) => {
            expected.len() == received.len()
                && expected
                    .iter()
                    .zip(received)
                    .all(|(expected, received)| same_claim_json(expected, received))
        }
        _ => expected == received,
    }
}

fn random_token() -> Result<String, &'static str> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| UNAVAILABLE)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn valid_scope(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

fn valid_ref(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 192
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:@-".contains(&byte))
}

fn valid_idempotency_key(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= 200
}

fn valid_task_port_ref(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 192
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:@/-".contains(&byte))
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
#[path = "private_tool_host/tests.rs"]
mod tests;
