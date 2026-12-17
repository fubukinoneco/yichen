//! Native composition state for task-scoped, caller-owned tool loans.
//!
//! Preparation and admission stay in the original Workbench host. This module
//! accepts prepared metadata only from that host, and never grants a path from
//! renderer JSON or treats an event delivery as an executed tool result.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, State, Webview};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope, StandardTaskProducerBinding};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::component_host::ComponentToolLoanScope;
use crate::component_source_snapshot::{
    ComponentTaskSourceBinding, ComponentTaskSourceHandoffBinding,
};
use crate::component_user_data::loan::{
    ComponentUserDataLoan, ComponentUserDataLoanOperation, ComponentUserDataOwnerLoan,
    ComponentUserDataResourceProjection,
};
use crate::ipc;
use crate::ipc_caller::is_main_renderer;
use crate::llm_workbench::NativeWorkbenchSession;
use crate::private_tool_host::{
    AuthorizedExecution, GenericTransportRequest, NativeCallerScope, NativeResultAuthority,
    NativeRootBinding, PrivateToolBinding, PrivateToolCall, PrivateToolCallerKind,
    PrivateToolDeclaration, PrivateToolHost, PrivateToolLoan, PrivateToolLoanPhase,
    PrivateToolLoanStatus, PrivateToolOperation, PrivateToolResourceAccessKind,
    PrivateToolResourceLease, PrivateToolResultReceipt, PrivateToolResultSubmission,
};
use crate::private_tool_measurements::{
    PrivateToolDomainOutcome, PrivateToolIoKind, PrivateToolIoOutcome,
    PrivateToolMeasurementBoundary, PrivateToolMeasurements,
};
use crate::private_tool_worker_assets::TrustedPrivateToolWorkerModule;

const INVALID: &str = "llm.workbench.private_tool.invalid_request";
const UNAVAILABLE: &str = "llm.workbench.private_tool.unavailable";
const SCOPE_MISMATCH: &str = "llm.workbench.private_tool.scope_mismatch";
const SUBMISSION_CONFLICT: &str = "llm.workbench.private_tool.submission_conflict";
pub(crate) const REJECTED_BEFORE_ADOPTION: &str =
    "llm.workbench.private_tool.rejected_before_adoption";
pub(crate) const HOST_ROUTE_PREFIX: &str = "llm-workbench-private-tools:";
pub(crate) const HOST_OPERATION: &str = "llm.workbench.private_tools.call";
pub(crate) const LOAN_CHANGED_EVENT: &str = "yichen://private-tool-loan-state-changed";

#[path = "private_tool_runtime/owner.rs"]
pub(crate) mod owner;
pub(crate) use owner::PrivateToolOwnerHandoffDeclaration;
#[path = "private_tool_runtime/source_lifecycle.rs"]
mod source_lifecycle;
pub(crate) use source_lifecycle::NativePrivateToolUnusedReturnProof;
#[path = "private_tool_readonly_input.rs"]
pub(crate) mod readonly_input;
pub(crate) use crate::private_tool_host::task_draft;
use readonly_input::{
    CapturedReadonlyInput, NativeReadonlyInputOperation, NativeReadonlyInputResourceProjection,
};

const STATUS_COMMAND: &str = "llm.workbench.private_tools.status";
const CLAIM_COMMAND: &str = "llm.workbench.private_tools.claim";
const RESULT_COMMAND: &str = "llm.workbench.private_tools.result";
const RELEASE_UNUSED_COMMAND: &str = "llm.workbench.private_tools.release_unused";
const PREPARE_RECOVER_COMMAND: &str = "llm.workbench.private_tools.prepare_recover";
const RESOURCE_COMMAND: &str = "llm.workbench.private_tools.resource";
const MEASUREMENT_COMMAND: &str = "llm.workbench.private_tools.measurement";
const WORKER_MODULE_COMMAND: &str = "llm.workbench.private_tools.worker_module";
const MODULE_READONLY_EXECUTION_COMMAND: &str =
    "llm.workbench.private_tools.module_readonly_execution";

#[derive(Clone, Debug, PartialEq, Eq)]
struct CapturedOwner {
    epoch: String,
    person_id: String,
    workspace_id: String,
    principal_id: String,
    device_id: String,
}

impl From<&AuthenticatedInterconnectScope> for CapturedOwner {
    fn from(scope: &AuthenticatedInterconnectScope) -> Self {
        Self {
            epoch: scope.epoch.clone(),
            person_id: scope.native.owner_person_id.clone(),
            workspace_id: scope.native.personal_workspace_id.clone(),
            principal_id: scope.native.native_principal_id.clone(),
            device_id: scope.native.device_id.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrivateToolOwnerHandoffAccessKind {
    Read,
    Write,
    Gc,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OwnerTerminalReportIdentity {
    execution_ref: String,
    report_ref: String,
    report_sha256: String,
    final_record_sha256: String,
}

#[derive(Default)]
struct OwnerHandoffLifecycle {
    report: Option<OwnerTerminalReportIdentity>,
    active_resource_leases: usize,
    closing: bool,
    fully_released: bool,
    consumption: Option<owner::OwnerConsumptionReceipt>,
    acknowledgement_request: Option<Value>,
    acknowledgement_response: Option<Value>,
    finished: Option<Value>,
    write_generation: u64,
    writes: HashMap<String, owner::OwnerWriteFact>,
    gc_confirmation: Option<owner::OwnerStoreConfirmation>,
    committed_chunks: HashMap<String, std::collections::HashSet<String>>,
    finalization: Option<owner::PrivateToolOwnerFinalizationProof>,
}

struct OwnerHandoffState {
    loan_id: String,
    caller: NativeCallerScope,
    owner: CapturedOwner,
    session: Option<NativeWorkbenchSession>,
    lifecycle: Mutex<OwnerHandoffLifecycle>,
    peers: Weak<Mutex<HashMap<String, Arc<RuntimeLoan>>>>,
}

/// Issued only from the native original-caller/report observation path.
/// Never deserialize a report, acceptance flag or permission from a renderer
/// into this authority; actual auth/Destroy checks remain at the owner store.
#[derive(Clone)]
pub(crate) struct PrivateToolOwnerHandoffProof {
    state: Weak<OwnerHandoffState>,
    report: OwnerTerminalReportIdentity,
    kind: PrivateToolOwnerHandoffAccessKind,
    gc: Option<owner::OwnerGcTarget>,
}

impl PrivateToolOwnerHandoffProof {
    pub(crate) fn require_current_session(&self) -> Result<(), &'static str> {
        self.state
            .upgrade()
            .ok_or(UNAVAILABLE)?
            .session
            .as_ref()
            .map_or(Ok(()), NativeWorkbenchSession::require_current)
    }
    pub(crate) fn matches(&self, loan_id: &str, caller: &NativeCallerScope) -> bool {
        self.state
            .upgrade()
            .is_some_and(|state| state.loan_id == loan_id && &state.caller == caller)
    }

    pub(crate) fn kind(&self) -> PrivateToolOwnerHandoffAccessKind {
        self.kind
    }

    pub(crate) fn matches_gc(&self, resource_ref: &str, relative_path: &str) -> bool {
        self.kind == PrivateToolOwnerHandoffAccessKind::Gc
            && self.gc.as_ref().is_some_and(|gc| {
                gc.resource_ref == resource_ref && gc.relative_path == relative_path
            })
    }

    pub(crate) fn matches_gc_head_pair(
        &self,
        actual_head_pair_sha256: &[Option<String>; 2],
    ) -> bool {
        self.kind == PrivateToolOwnerHandoffAccessKind::Gc
            && self
                .gc
                .as_ref()
                .is_some_and(|gc| &gc.head_pair_sha256 == actual_head_pair_sha256)
    }

    pub(crate) fn with_access<T>(
        &self,
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let state = self.state.upgrade().ok_or(UNAVAILABLE)?;
        self.require_current_session()?;
        if let Some(gc) = &self.gc {
            owner::validate_gc_peers(&state, gc)?;
        }
        {
            let mut lifecycle = state.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
            if lifecycle.closing
                || lifecycle.fully_released
                || lifecycle.report.as_ref() != Some(&self.report)
            {
                return Err("llm.workbench.private_tool.owner_handoff_not_active");
            }
            if let Some(gc) = &self.gc {
                owner::validate_gc_target(&lifecycle, gc)?;
            }
            lifecycle.active_resource_leases = lifecycle
                .active_resource_leases
                .checked_add(1)
                .ok_or(UNAVAILABLE)?;
        }
        let _lease = OwnerHandoffResourceLease { state };
        operation()
    }
}

struct OwnerHandoffResourceLease {
    state: Arc<OwnerHandoffState>,
}

impl Drop for OwnerHandoffResourceLease {
    fn drop(&mut self) {
        if let Ok(mut lifecycle) = self.state.lifecycle.lock() {
            lifecycle.active_resource_leases = lifecycle.active_resource_leases.saturating_sub(1);
        }
    }
}

/// Construct only after the original component/module host grant succeeds.
/// A component ID, task type or directory in a request body is not that grant.
#[derive(Clone)]
pub(crate) struct AuthorizedPrivateToolCaller {
    owner: CapturedOwner,
    caller: NativeCallerScope,
    producer_binding: Option<StandardTaskProducerBinding>,
    session: Option<NativeWorkbenchSession>,
}

impl AuthorizedPrivateToolCaller {
    pub(crate) fn native_scope(&self) -> &NativeCallerScope {
        &self.caller
    }

    pub(crate) fn with_workbench_session(
        mut self,
        scope: &AuthenticatedInterconnectScope,
        session: NativeWorkbenchSession,
    ) -> Result<Self, &'static str> {
        if self.owner != CapturedOwner::from(scope) || !session.matches_owner(scope) {
            return Err(SCOPE_MISMATCH);
        }
        session.require_current()?;
        self.session = Some(session);
        Ok(self)
    }
    pub(crate) fn component(
        scope: &AuthenticatedInterconnectScope,
        component_id: &str,
        instance_id: &str,
    ) -> Result<Self, &'static str> {
        Self::from_host_grant(
            scope,
            PrivateToolCallerKind::Component,
            component_id,
            instance_id,
        )
    }

    pub(crate) fn component_with_binding(
        scope: &AuthenticatedInterconnectScope,
        component_id: &str,
        instance_id: &str,
        producer_binding: Option<StandardTaskProducerBinding>,
    ) -> Result<Self, &'static str> {
        if let Some(binding) = &producer_binding {
            binding.validate().map_err(|_| SCOPE_MISMATCH)?;
            if binding.principal_id != scope.native.native_principal_id
                || binding.workspace_id != scope.native.personal_workspace_id
                || binding.source_id != scope.native.personal_workspace_id
                || binding.component_id != component_id
                || binding.instance_id != instance_id
            {
                return Err(SCOPE_MISMATCH);
            }
        }
        let mut caller = Self::component(scope, component_id, instance_id)?;
        caller.producer_binding = producer_binding;
        Ok(caller)
    }

    /// Host-only adapter. This does not create or authorize a public module port.
    pub(crate) fn module(
        scope: &AuthenticatedInterconnectScope,
        module_id: &str,
        instance_id: &str,
    ) -> Result<Self, &'static str> {
        Self::from_host_grant(scope, PrivateToolCallerKind::Module, module_id, instance_id)
    }

    pub(crate) fn beichen(scope: &AuthenticatedInterconnectScope) -> Result<Self, &'static str> {
        Self::from_host_grant(
            scope, PrivateToolCallerKind::Beichen, "beichen", crate::workbench_tools::BEICHEN_TASK_INSTANCE_ID,
        )
    }

    fn from_host_grant(
        scope: &AuthenticatedInterconnectScope,
        kind: PrivateToolCallerKind,
        caller_id: &str,
        instance_id: &str,
    ) -> Result<Self, &'static str> {
        Ok(Self {
            owner: scope.into(),
            caller: NativeCallerScope::new(
                &scope.native.owner_person_id,
                &scope.native.personal_workspace_id,
                kind,
                caller_id,
                instance_id,
            )?,
            producer_binding: None,
            session: None,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreparedPackagesResponse {
    schema_version: String,
    declaration_sha256: String,
    packages: Vec<Value>,
    bindings: Vec<PrivateToolBinding>,
}

/// No Deserialize implementation: only a successful trusted preparation reply
/// may produce this value. Package/profile validation remains in its existing
/// Python owner, rather than a second Rust implementation of those algorithms.
pub(crate) struct PreparedPrivateToolPackages(PreparedPackagesResponse);

impl PreparedPrivateToolPackages {
    pub(crate) fn bindings(&self) -> &[PrivateToolBinding] {
        &self.0.bindings
    }
    pub(crate) fn from_sidecar_response(value: Value) -> Result<Self, &'static str> {
        let response: PreparedPackagesResponse =
            serde_json::from_value(value).map_err(|_| INVALID)?;
        if response.schema_version != "1.0"
            || response.packages.is_empty()
            || response.packages.len() > 16
            || response.packages.iter().any(|package| !package.is_object())
            || response.bindings.is_empty()
            || response.bindings.len() > 1024
        {
            return Err(INVALID);
        }
        Ok(Self(response))
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct PrivateToolLoanRegistration {
    pub(crate) loan_id: String,
    pub(crate) caller: NativeCallerScope,
    pub(crate) declaration: PrivateToolDeclaration,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) captured_owner_resources: Vec<ComponentUserDataResourceProjection>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) captured_readonly_inputs: Vec<NativeReadonlyInputResourceProjection>,
}

/// Native projection of the original prepare permission and still-live loan.
/// It is not a call proof, execution lease, or permission to reconstruct either.
#[derive(Serialize)]
pub(crate) struct ModuleReadonlyExecutionCapture {
    registration: PrivateToolLoanRegistration,
    worker_module: TrustedPrivateToolWorkerModule,
}

struct RuntimeLoan {
    handle: PrivateToolLoan,
    owner: CapturedOwner,
    session: Option<NativeWorkbenchSession>,
    _session_wakeup: Option<yichen_managed_sidecar::ManagedSidecarRuntimeSubscription>,
    caller: NativeCallerScope,
    producer_binding: Option<StandardTaskProducerBinding>,
    declaration: PrivateToolDeclaration,
    packages: Mutex<Option<Vec<Value>>>,
    original_request_id: Mutex<Option<String>>,
    dispatch_state: AtomicU8,
    handoff: Arc<OwnerHandoffState>,
    resources: Arc<Mutex<RuntimeResourceHoldings>>,
    execution_leases: Mutex<HashMap<String, RuntimeExecutionLease>>,
    submitted_task: Mutex<Option<owner::SubmittedTaskIdentity>>,
}

struct RuntimeExecutionLease {
    _lease: PrivateToolResourceLease,
    call: Value,
}

#[derive(Default)]
pub(crate) struct RuntimeResourceHoldings {
    pub(crate) execution: Option<ComponentUserDataLoan>,
    pub(crate) owner: Option<ComponentUserDataOwnerLoan>,
    pub(crate) owner_task_scopes: HashMap<String, ComponentToolLoanScope>,
    pub(crate) owner_handoff: Option<PrivateToolOwnerHandoffDeclaration>,
    pub(crate) worker_module: Option<TrustedPrivateToolWorkerModule>,
    pub(crate) readonly_inputs: HashMap<String, CapturedReadonlyInput>,
    pub(crate) task_draft: Option<task_draft::NativeTaskDraftGrant>,
    pub(crate) task_source: Option<Arc<ComponentTaskSourceBinding>>,
    pub(crate) handoff_source: Option<Arc<ComponentTaskSourceHandoffBinding>>,
}

struct PreparationReceipt {
    caller: AuthorizedPrivateToolCaller,
    task_port_ref: String,
    caller_idempotency_key: String,
    declaration: Value,
    prepared_sha256: String,
    registration: Option<PrivateToolLoanRegistration>,
    failure: Option<&'static str>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ModuleLoanObservation {
    pub(crate) phase: PrivateToolLoanPhase,
    pub(crate) root_observed: bool,
    pub(crate) attempt_count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) delivered_attachments: Vec<task_draft::TaskDraftDeliveredImage>,
}

#[derive(Clone, Default)]
pub(crate) struct DesktopPrivateToolState {
    broker: PrivateToolHost,
    loans: Arc<Mutex<HashMap<String, Arc<RuntimeLoan>>>>,
    preparations: Arc<Mutex<HashMap<String, Vec<PreparationReceipt>>>>,
    measurements: PrivateToolMeasurements,
    native_event_target: Arc<Mutex<Weak<Mutex<Option<AppHandle>>>>>,
}

impl DesktopPrivateToolState {
    fn component_worker_module(
        &self,
        owner: &CapturedOwner,
        window_label: &str,
        loan_id: &str,
    ) -> Result<Value, &'static str> {
        self.authority(owner, window_label, loan_id)?;
        let loan = self.loan(loan_id)?;
        let (_, component_id, _) = loan.caller.component_route()?;
        let resources = loan.resources.lock().map_err(|_| UNAVAILABLE)?;
        let worker = resources
            .worker_module
            .as_ref()
            .ok_or("llm.workbench.private_tool.worker_module_unavailable")?;
        worker.require_component_owner(component_id)?;
        serde_json::to_value(worker).map_err(|_| UNAVAILABLE)
    }

    pub(crate) fn capture_module_readonly_execution(
        &self,
        identity: &DesktopIdentityState,
        window_label: &str,
        loan_id: &str,
    ) -> Result<ModuleReadonlyExecutionCapture, &'static str> {
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        let owner = CapturedOwner::from(&scope);
        let _authority = self.authority(&owner, window_label, loan_id)?;
        let loan = self.loan(loan_id)?;
        let (_, module_id, _) = loan.caller.module_route()?;
        let require_live = || {
            identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
            let status = self.broker.status(&loan.caller, loan_id)?;
            if !matches!(
                status.phase,
                PrivateToolLoanPhase::Borrowed
                    | PrivateToolLoanPhase::AdmissionPending
                    | PrivateToolLoanPhase::Active
            ) {
                return Err("llm.workbench.module_worker_unavailable");
            }
            loan.session
                .as_ref()
                .ok_or(SCOPE_MISMATCH)?
                .require_current()
        };
        require_live()?;
        let (inputs, worker_module) = {
            let resources = loan.resources.lock().map_err(|_| UNAVAILABLE)?;
            if resources.readonly_inputs.is_empty() {
                return Err("llm.workbench.module_worker_unavailable");
            }
            (
                resources.readonly_inputs.clone(),
                resources
                    .worker_module
                    .clone()
                    .ok_or("llm.workbench.module_worker_unavailable")?,
            )
        };
        worker_module.require_module_readonly_owner(module_id)?;
        for binding in &loan.declaration.bindings {
            worker_module.boundary_for(binding)?;
        }
        let authorize_inputs = || -> Result<(), &'static str> {
            for (resource_ref, input) in &inputs {
                input.authorize_capture(
                    identity,
                    resource_ref,
                    loan_id,
                    &loan.caller,
                    loan.session.as_ref(),
                    &loan.declaration.bindings,
                )?;
            }
            Ok(())
        };
        authorize_inputs()?;
        let mut captured_readonly_inputs: Vec<_> = inputs
            .values()
            .map(CapturedReadonlyInput::projection)
            .collect();
        captured_readonly_inputs
            .sort_by(|left, right| left.resource_ref().cmp(right.resource_ref()));
        let registration = PrivateToolLoanRegistration {
            loan_id: loan_id.to_owned(),
            caller: loan.caller.clone(),
            declaration: loan.declaration.clone(),
            captured_owner_resources: Vec::new(),
            captured_readonly_inputs,
        };
        authorize_inputs()?;
        require_live()?;
        Ok(ModuleReadonlyExecutionCapture {
            registration,
            worker_module,
        })
    }

    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn bind_native_event_target(
        &self,
        target: &Arc<Mutex<Option<AppHandle>>>,
    ) -> Result<(), &'static str> {
        *self.native_event_target.lock().map_err(|_| UNAVAILABLE)? = Arc::downgrade(target);
        Ok(())
    }

    pub(crate) fn register_prepared(
        &self,
        caller: AuthorizedPrivateToolCaller,
        task_port_ref: &str,
        caller_idempotency_key: &str,
        prepared: PreparedPrivateToolPackages,
        release: impl Fn() -> Result<(), String> + Send + Sync + 'static,
    ) -> Result<PrivateToolLoanRegistration, &'static str> {
        self.register_prepared_with_resources(
            caller,
            task_port_ref,
            caller_idempotency_key,
            prepared,
            release,
            |_| Ok(RuntimeResourceHoldings::default()),
        )
    }

    fn register_prepared_with_resources(
        &self,
        caller: AuthorizedPrivateToolCaller,
        task_port_ref: &str,
        caller_idempotency_key: &str,
        prepared: PreparedPrivateToolPackages,
        release: impl Fn() -> Result<(), String> + Send + Sync + 'static,
        capture: impl FnOnce(&str) -> Result<RuntimeResourceHoldings, &'static str>,
    ) -> Result<PrivateToolLoanRegistration, &'static str> {
        if let Some(session) = &caller.session {
            session.require_current()?;
        }
        let declaration = PrivateToolDeclaration {
            task_port_ref: task_port_ref.to_owned(),
            caller_idempotency_key: caller_idempotency_key.to_owned(),
            declaration_sha256: prepared.0.declaration_sha256,
            bindings: prepared.0.bindings,
        };
        let resources = Arc::new(Mutex::new(RuntimeResourceHoldings::default()));
        let cleanup_resources = Arc::clone(&resources);
        let handle = self.broker.borrow_with_session(
            caller.caller.clone(),
            declaration.clone(),
            caller.session.clone(),
            move || {
                let execution = {
                    let mut resources = cleanup_resources
                        .lock()
                        .map_err(|_| UNAVAILABLE.to_owned())?;
                    resources.readonly_inputs.clear();
                    resources.execution.clone()
                };
                if let Some(execution) = execution {
                    execution.retire_execution().map_err(str::to_owned)?;
                }
                release()
            },
        )?;
        let mut captured = match capture(handle.loan_id()) {
            Ok(captured) => captured,
            Err(error) => {
                let _ = self.broker.release_unadmitted(&handle);
                return Err(error);
            }
        };
        let readonly_binding = (|| {
            if !captured.readonly_inputs.is_empty()
                && (captured.execution.is_some()
                    || captured.owner.is_some()
                    || !captured.owner_task_scopes.is_empty()
                    || captured.owner_handoff.is_some()
                    || captured.task_source.is_some()
                    || captured.handoff_source.is_some())
            {
                return Err(SCOPE_MISMATCH);
            }
            for (resource_ref, input) in &captured.readonly_inputs {
                input.require_registration(
                    resource_ref,
                    handle.loan_id(),
                    &caller.caller,
                    caller.session.as_ref(),
                    &declaration.bindings,
                )?;
            }
            if let Some(worker) = &captured.worker_module {
                if captured.readonly_inputs.is_empty() {
                    let (_, component_id, _) = caller.caller.component_route()?;
                    worker.require_component_owner(component_id)?;
                } else {
                    let (_, module_id, _) = caller.caller.module_route()?;
                    worker.require_module_readonly_owner(module_id)?;
                }
                for binding in &declaration.bindings {
                    worker.boundary_for(binding)?;
                }
            }
            Ok(())
        })();
        if let Err(error) = readonly_binding {
            let _ = self.broker.release_unadmitted(&handle);
            return Err(error);
        }
        if let Err(error) = self.broker.bind_task_draft(&handle, captured.task_draft.take()) {
            let _ = self.broker.release_unadmitted(&handle);
            return Err(error);
        }
        let captured_owner_resources = captured
            .owner
            .as_ref()
            .map(|owner| owner.resource_projection(handle.loan_id(), &caller.caller))
            .transpose()?
            .unwrap_or_default();
        let mut captured_readonly_inputs: Vec<_> = captured
            .readonly_inputs
            .values()
            .map(CapturedReadonlyInput::projection)
            .collect();
        captured_readonly_inputs
            .sort_by(|left, right| left.resource_ref().cmp(right.resource_ref()));
        *resources.lock().map_err(|_| UNAVAILABLE)? = captured;
        let registration = PrivateToolLoanRegistration {
            loan_id: handle.loan_id().to_owned(),
            caller: caller.caller.clone(),
            declaration: declaration.clone(),
            captured_owner_resources,
            captured_readonly_inputs,
        };
        let handoff = Arc::new(OwnerHandoffState {
            loan_id: registration.loan_id.clone(),
            caller: caller.caller.clone(),
            owner: caller.owner.clone(),
            session: caller.session.clone(),
            lifecycle: Mutex::new(OwnerHandoffLifecycle::default()),
            peers: Arc::downgrade(&self.loans),
        });
        let event_target = self
            .native_event_target
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .clone();
        let event_loan_id = registration.loan_id.clone();
        let session_wakeup = caller.session.as_ref().map(|session| {
            session.subscribe_invalidation(move || {
                let app = event_target
                    .upgrade()
                    .and_then(|target| target.lock().ok().and_then(|target| target.clone()));
                if let Some(app) = app {
                    let _ = app.emit_to(
                        "main",
                        LOAN_CHANGED_EVENT,
                        json!({"loan_id": event_loan_id}),
                    );
                }
            })
        });
        self.loans.lock().map_err(|_| UNAVAILABLE)?.insert(
            registration.loan_id.clone(),
            Arc::new(RuntimeLoan {
                handle,
                owner: caller.owner,
                session: caller.session,
                _session_wakeup: session_wakeup,
                caller: caller.caller,
                producer_binding: caller.producer_binding,
                declaration,
                packages: Mutex::new(Some(prepared.0.packages)),
                original_request_id: Mutex::new(None),
                dispatch_state: AtomicU8::new(0),
                handoff,
                resources,
                execution_leases: Mutex::new(HashMap::new()),
                submitted_task: Mutex::new(None),
            }),
        );
        Ok(registration)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_prepared_for_request(
        &self,
        caller: AuthorizedPrivateToolCaller,
        original_command_id: &str,
        task_port_ref: &str,
        caller_idempotency_key: &str,
        declaration: Value,
        prepared: PreparedPrivateToolPackages,
    ) -> Result<PrivateToolLoanRegistration, &'static str> {
        self.register_prepared_for_request_with_resources(
            caller,
            original_command_id,
            task_port_ref,
            caller_idempotency_key,
            declaration,
            prepared,
            |_| Ok(RuntimeResourceHoldings::default()),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_prepared_for_request_with_resources(
        &self,
        caller: AuthorizedPrivateToolCaller,
        original_command_id: &str,
        task_port_ref: &str,
        caller_idempotency_key: &str,
        declaration: Value,
        prepared: PreparedPrivateToolPackages,
        capture: impl FnOnce(&str) -> Result<RuntimeResourceHoldings, &'static str>,
    ) -> Result<PrivateToolLoanRegistration, &'static str> {
        {
            let mut receipts = self.preparations.lock().map_err(|_| UNAVAILABLE)?;
            let siblings = receipts.entry(original_command_id.to_owned()).or_default();
            if let Some(existing) = siblings.iter().find(|receipt| {
                receipt.caller.owner == caller.owner && receipt.caller.caller == caller.caller
            }) {
                if existing.caller.producer_binding != caller.producer_binding
                    || existing.task_port_ref != task_port_ref
                    || existing.caller_idempotency_key != caller_idempotency_key
                    || existing.declaration != declaration
                    || existing.prepared_sha256 != prepared.0.declaration_sha256
                {
                    return Err(SUBMISSION_CONFLICT);
                }
                return if let Some(registration) = &existing.registration {
                    if let Some(session) = &existing.caller.session {
                        session.require_current()?;
                    }
                    let loan = self.loan(&registration.loan_id)?;
                    self.require_never_submitted_preparation(&loan)?;
                    Ok(registration.clone())
                } else {
                    Err(existing
                        .failure
                        .unwrap_or("llm.workbench.private_tool.preparation_pending"))
                };
            }
            siblings.push(PreparationReceipt {
                caller: caller.clone(),
                task_port_ref: task_port_ref.to_owned(),
                caller_idempotency_key: caller_idempotency_key.to_owned(),
                declaration,
                prepared_sha256: prepared.0.declaration_sha256.clone(),
                registration: None,
                failure: None,
            });
        }
        // The reservation seals retries, without holding the receipt table
        // across host grants/authentication or any caller-owned cleanup.
        let result = self.register_prepared_with_resources(
            caller.clone(),
            task_port_ref,
            caller_idempotency_key,
            prepared,
            || Ok(()),
            capture,
        );
        let mut receipts = self.preparations.lock().map_err(|_| UNAVAILABLE)?;
        let receipt = receipts
            .get_mut(original_command_id)
            .and_then(|siblings| {
                siblings.iter_mut().find(|receipt| {
                    receipt.caller.owner == caller.owner && receipt.caller.caller == caller.caller
                })
            })
            .ok_or(UNAVAILABLE)?;
        match &result {
            Ok(registration) => receipt.registration = Some(registration.clone()),
            Err(error) => receipt.failure = Some(*error),
        }
        result
    }

    fn recover_preparation(
        &self,
        owner: &CapturedOwner,
        window_label: &str,
        component_id: &str,
        instance_id: &str,
        original_command_id: &str,
    ) -> Result<Value, &'static str> {
        if window_label != "main" {
            return Err("llm.workbench.private_tool.owner_window_required");
        }
        let caller = NativeCallerScope::new(
            &owner.person_id,
            &owner.workspace_id,
            PrivateToolCallerKind::Component,
            component_id,
            instance_id,
        )?;
        let receipts = self.preparations.lock().map_err(|_| UNAVAILABLE)?;
        let existing = receipts.get(original_command_id).and_then(|siblings| {
            siblings
                .iter()
                .find(|receipt| receipt.caller.owner == *owner && receipt.caller.caller == caller)
        });
        if let Some(receipt) = existing {
            if let Some(session) = &receipt.caller.session {
                session.require_current()?;
            }
            if let Some(registration) = &receipt.registration {
                let loan = self.loan(&registration.loan_id)?;
                self.require_never_submitted_preparation(&loan)?;
            }
        }
        Ok(
            match existing.and_then(|receipt| receipt.registration.as_ref()) {
                Some(registration) => json!({"state": "prepared", "registration": registration}),
                // Absence is not proof that an asynchronous prepare cannot finish
                // later. It does not authorize re-sending or reconstructing grants.
                None => json!({"state": "absent"}),
            },
        )
    }

    fn require_never_submitted_preparation(&self, loan: &RuntimeLoan) -> Result<(), &'static str> {
        if let Some(session) = &loan.session {
            session.require_current()?;
        }
        let request = loan.original_request_id.lock().map_err(|_| UNAVAILABLE)?;
        let status = self.broker.status(&loan.caller, loan.handle.loan_id())?;
        if request.is_some()
            || status.root.is_some()
            || !matches!(
                status.phase,
                crate::private_tool_host::PrivateToolLoanPhase::Borrowed
                    | crate::private_tool_host::PrivateToolLoanPhase::Released
            )
        {
            return Err("llm.workbench.private_tool.prepare_already_submitted");
        }
        Ok(())
    }

    /// Reserve a loan for exactly one native-generated original submission.
    /// Repeating a Task uses a new loan; a duplicate cannot retire its sibling.
    pub(crate) fn begin_submission(
        &self,
        caller: &AuthorizedPrivateToolCaller,
        loan_id: &str,
        original_request_id: &str,
        task_port_ref: &str,
        caller_idempotency_key: &str,
    ) -> Result<PrivateToolSubmission, &'static str> {
        let loan = self.loan(loan_id)?;
        if let Some(session) = &loan.session {
            session.require_current()?;
        }
        if loan.owner != caller.owner
            || loan.caller != caller.caller
            || loan.producer_binding != caller.producer_binding
            || original_request_id.is_empty()
            || original_request_id.len() > 192
            || loan.declaration.task_port_ref != task_port_ref
            || loan.declaration.caller_idempotency_key != caller_idempotency_key
        {
            return Err(SCOPE_MISMATCH);
        }
        let mut request_id = loan.original_request_id.lock().map_err(|_| UNAVAILABLE)?;
        if request_id.is_some() {
            return Err(SUBMISSION_CONFLICT);
        }
        self.broker.begin_submission(&loan.handle)?;
        *request_id = Some(original_request_id.to_owned());
        drop(request_id);
        Ok(PrivateToolSubmission {
            state: self.clone(),
            loan,
        })
    }

    pub(crate) fn require_submission_session(
        &self,
        caller: &AuthorizedPrivateToolCaller,
        loan_id: &str,
        current_runtime_instance_ref: &str,
    ) -> Result<(), &'static str> {
        let loan = self.loan(loan_id)?;
        if loan.owner != caller.owner
            || loan.caller != caller.caller
            || loan.producer_binding != caller.producer_binding
        {
            return Err(SCOPE_MISMATCH);
        }
        let session = loan
            .session
            .as_ref()
            .ok_or("llm.workbench.private_tool.session_not_captured")?;
        session.require_current()?;
        if session.runtime_instance_ref() != current_runtime_instance_ref {
            return Err("llm.workbench.task_interrupted_by_restart");
        }
        Ok(())
    }

    pub(crate) fn require_native_draft_registration(
        &self,
        caller: &AuthorizedPrivateToolCaller,
        registration: &PrivateToolLoanRegistration,
        runtime_instance_ref: &str,
        caller_key: &str,
        external_task_ref: Option<&str>,
    ) -> Result<(), &'static str> {
        self.require_submission_session(caller, &registration.loan_id, runtime_instance_ref)?;
        let loan = self.loan(&registration.loan_id)?;
        if registration.caller != loan.caller || registration.declaration != loan.declaration
            || caller_key != loan.declaration.caller_idempotency_key
            || loan.declaration.bindings.iter().any(|binding| binding.host_operation != task_draft::NATIVE_TASK_DRAFT_OPERATION)
        {
            return Err(SCOPE_MISMATCH);
        }
        self.require_never_submitted_preparation(&loan)?;
        if self.broker.status(&loan.caller, &registration.loan_id)?.phase
            != crate::private_tool_host::PrivateToolLoanPhase::Borrowed
        {
            return Err(SCOPE_MISMATCH);
        }
        self.broker.require_task_draft_external_ref(&loan.handle, external_task_ref)
    }

    /// Physical evidence only. Unlike the renderer status operation this never
    /// reconciles, retires, releases, or invokes a handler.
    pub(crate) fn observe_original_module_loan(
        &self,
        caller: &AuthorizedPrivateToolCaller,
        registration: &PrivateToolLoanRegistration,
        execution_ref: &str,
        external_task_ref: &str,
    ) -> Result<ModuleLoanObservation, &'static str> {
        caller.caller.module_route()?;
        if registration.caller != caller.caller {
            return Err(SCOPE_MISMATCH);
        }
        let session = caller.session.as_ref().ok_or(SCOPE_MISMATCH)?;
        session.require_current()?;
        self.require_submission_session(caller, &registration.loan_id, session.runtime_instance_ref())?;
        let status = self.broker.status(&caller.caller, &registration.loan_id)?;
        let loan = self.loan(&registration.loan_id)?;
        if status.declaration_sha256 != registration.declaration.declaration_sha256
            || status.root.as_ref().is_some_and(|root|
                root.public_execution_ref != execution_ref || root.external_task_ref.as_deref() != Some(external_task_ref))
        {
            return Err(SCOPE_MISMATCH);
        }
        let delivered_attachments = if status.root.is_some() {
            self.broker.delivered_task_draft_images(&loan.handle)?
        } else {
            Vec::new()
        };
        session.require_current()?;
        Ok(ModuleLoanObservation {
            phase: status.phase, root_observed: status.root.is_some(), attempt_count: status.attempts.len(),
            delivered_attachments,
        })
    }

    fn observe_interrupted_session(&self, loan: &Arc<RuntimeLoan>) -> Result<bool, &'static str> {
        let Some(session) = &loan.session else {
            return Ok(false);
        };
        let Some(proof) = session.interruption_proof() else {
            session.require_current()?;
            return Ok(false);
        };
        self.broker.interrupt_session(&loan.handle, &proof)?;
        // These are logical handler holds, not the already accepted native I/O
        // leases. Real operations keep their own broker/capability leases.
        loan.execution_leases
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .clear();
        loan.handoff
            .lifecycle
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .closing = true;
        Ok(true)
    }

    fn retire_interrupted_after_io(&self, loan: &Arc<RuntimeLoan>) -> Result<(), &'static str> {
        if !self.observe_interrupted_session(loan)? {
            return Ok(());
        }
        let interrupted = loan
            .session
            .as_ref()
            .and_then(NativeWorkbenchSession::interruption_proof)
            .ok_or(SCOPE_MISMATCH)?;
        let (task_source, handoff_source) = {
            let holdings = loan.resources.lock().map_err(|_| UNAVAILABLE)?;
            (
                holdings.task_source.clone(),
                holdings.handoff_source.clone(),
            )
        };
        if let Some(source) = &task_source {
            source.retire_interrupted(&interrupted)?;
        } else if let Some(source) = &handoff_source {
            source.retire_interrupted(&interrupted)?;
        }
        if self.broker.has_active_resource_operations(&loan.handle)?
            || loan
                .handoff
                .lifecycle
                .lock()
                .map_err(|_| UNAVAILABLE)?
                .active_resource_leases
                != 0
        {
            return Err("llm.workbench.private_tool.resource_operations_pending");
        }
        let (execution, owner) = {
            let holdings = loan.resources.lock().map_err(|_| UNAVAILABLE)?;
            (holdings.execution.clone(), holdings.owner.clone())
        };
        if let Some(execution) = execution {
            execution.retire_execution()?;
            execution.release()?;
        }
        if let Some(owner) = owner {
            owner.release()?;
        }
        {
            let mut holdings = loan.resources.lock().map_err(|_| UNAVAILABLE)?;
            holdings.execution = None;
            holdings.owner = None;
            holdings.owner_task_scopes.clear();
        }
        let proof = loan
            .session
            .as_ref()
            .and_then(NativeWorkbenchSession::ended_proof)
            .ok_or("llm.workbench.private_tool.physical_end_unconfirmed")?;
        self.broker.retire_ended_session(&loan.handle, &proof)?;
        *loan.resources.lock().map_err(|_| UNAVAILABLE)? = RuntimeResourceHoldings::default();
        *loan.packages.lock().map_err(|_| UNAVAILABLE)? = None;
        self.measurements.forget_loan(loan.handle.loan_id())?;
        // An interrupted task is not a successful owner handoff. Never mint
        // finished/FullyReleased business evidence or delete caller files here.
        Ok(())
    }

    pub(crate) fn retire_observed_sessions(&self) {
        let loans: Vec<_> = self
            .loans
            .lock()
            .map(|loans| loans.values().cloned().collect())
            .unwrap_or_default();
        for loan in loans {
            if loan
                .session
                .as_ref()
                .is_some_and(|session| session.interruption_proof().is_some())
            {
                // A safe point outside manager/auth/resource locks. Busy
                // original I/O keeps its responsibility, not a new task slot.
                let _ = self.retire_interrupted_after_io(&loan);
            }
        }
    }

    pub(crate) fn release_unsubmitted(
        &self,
        caller: &AuthorizedPrivateToolCaller,
        loan_id: &str,
    ) -> Result<(), &'static str> {
        let loan = self.loan(loan_id)?;
        if loan.owner != caller.owner
            || loan.caller != caller.caller
            || loan.producer_binding != caller.producer_binding
        {
            return Err(SCOPE_MISMATCH);
        }
        self.broker.release_unadmitted(&loan.handle)?;
        *loan.packages.lock().map_err(|_| UNAVAILABLE)? = None;
        self.release_unadmitted_resources(&loan)?;
        self.return_unused_source_pins(&loan)
    }

    fn loan(&self, loan_id: &str) -> Result<Arc<RuntimeLoan>, &'static str> {
        self.loans
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .get(loan_id)
            .cloned()
            .ok_or(SCOPE_MISMATCH)
    }

    fn authority(
        &self,
        owner: &CapturedOwner,
        window_label: &str,
        loan_id: &str,
    ) -> Result<NativeResultAuthority, &'static str> {
        let loan = self.loan(loan_id)?;
        if &loan.owner != owner {
            return Err(SCOPE_MISMATCH);
        }
        let authority =
            NativeResultAuthority::from_authenticated_window(loan.caller.clone(), window_label)?;
        if self.observe_interrupted_session(&loan)? {
            return Err("llm.workbench.task_interrupted_by_restart");
        }
        Ok(authority)
    }

    fn status(
        &self,
        owner: &CapturedOwner,
        window_label: &str,
        loan_id: &str,
    ) -> Result<PrivateToolLoanStatus, &'static str> {
        let _authority = self.authority(owner, window_label, loan_id)?;
        let loan = self.loan(loan_id)?;
        self.broker.status(&loan.caller, loan_id)
    }

    fn claim(
        &self,
        owner: &CapturedOwner,
        window_label: &str,
        call: &Value,
    ) -> Result<Value, &'static str> {
        let loan_id = call
            .get("loan_id")
            .and_then(Value::as_str)
            .ok_or(INVALID)?
            .to_owned();
        let authority = self.authority(owner, window_label, &loan_id)?;
        let receipt = self.broker.claim_call(&authority, call)?;
        serde_json::to_value(receipt).map_err(|_| UNAVAILABLE)
    }

    fn result(
        &self,
        owner: &CapturedOwner,
        window_label: &str,
        submission: PrivateToolResultSubmission,
    ) -> Result<PrivateToolResultReceipt, &'static str> {
        let authority = self.authority(owner, window_label, &submission.loan_id)?;
        let loan = self.loan(&submission.loan_id)?;
        let request_id = submission.request_id.clone();
        let receipt = self.broker.submit_result(&authority, submission)?;
        // A real executor completion has reached the original native receipt
        // journal. Its lease, unlike the business owner holder, can now leave.
        let mut leases = loan.execution_leases.lock().map_err(|_| UNAVAILABLE)?;
        if let Some(original) = leases.get(&request_id)
            && self.measurements.completion_io_settled(&original.call)?
        {
            leases.remove(&request_id);
        }
        Ok(receipt)
    }

    fn release_unused_from_window(
        &self,
        owner: &CapturedOwner,
        window_label: &str,
        loan_id: &str,
    ) -> Result<(), &'static str> {
        let _authority = self.authority(owner, window_label, loan_id)?;
        let loan = self.loan(loan_id)?;
        self.broker.release_unadmitted(&loan.handle)?;
        *loan.packages.lock().map_err(|_| UNAVAILABLE)? = None;
        self.release_unadmitted_resources(&loan)?;
        self.return_unused_source_pins(&loan)
    }

    fn release_unadmitted_resources(&self, loan: &Arc<RuntimeLoan>) -> Result<(), &'static str> {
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
        let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
        if lifecycle.active_resource_leases != 0 {
            return Err("llm.workbench.private_tool.owner_operations_pending");
        }
        lifecycle.closing = true;
        lifecycle.fully_released = true;
        {
            let mut resources = loan.resources.lock().map_err(|_| UNAVAILABLE)?;
            resources.execution = None;
            resources.owner = None;
            resources.owner_task_scopes.clear();
            resources.readonly_inputs.clear();
            if resources.task_source.is_none() && resources.handoff_source.is_none() {
                *resources = RuntimeResourceHoldings::default();
            }
        }
        self.measurements.forget_loan(loan.handle.loan_id())?;
        Ok(())
    }

    fn measurement(
        &self,
        owner: &CapturedOwner,
        window_label: &str,
        request: PrivateToolMeasurementOperation,
    ) -> Result<Value, &'static str> {
        let call = request.call();
        let loan_id = call
            .get("loan_id")
            .and_then(Value::as_str)
            .ok_or(INVALID)?
            .to_owned();
        let authority = self.authority(owner, window_label, &loan_id)?;
        match request {
            PrivateToolMeasurementOperation::Begin { call } => {
                self.broker.claim_call(&authority, &call)?;
                let loan = self.loan(&loan_id)?;
                let boundary = {
                    let resources = loan.resources.lock().map_err(|_| UNAVAILABLE)?;
                    if !resources.readonly_inputs.is_empty() && resources.worker_module.is_none() {
                        return Err("llm.workbench.module_worker_unavailable");
                    }
                    if let Some(module) = &resources.worker_module {
                        if resources.readonly_inputs.is_empty() {
                            let (_, component_id, _) = loan.caller.component_route()?;
                            module.require_component_owner(component_id)?;
                        } else {
                            let (_, module_id, _) = loan.caller.module_route()?;
                            module.require_module_readonly_owner(module_id)?;
                        }
                        let request: GenericTransportRequest =
                            serde_json::from_value(call.get("request").cloned().ok_or(INVALID)?)
                                .map_err(|_| INVALID)?;
                        let binding = loan
                            .declaration
                            .bindings
                            .iter()
                            .find(|binding| binding.matches(&request))
                            .ok_or(SCOPE_MISMATCH)?;
                        module.boundary_for(binding)?
                    } else {
                        PrivateToolMeasurementBoundary::UnobservedExtensions
                    }
                };
                let access_kind = if matches!(
                    boundary,
                    PrivateToolMeasurementBoundary::ReviewedLocalReadonlyInputV1 { .. }
                ) {
                    PrivateToolResourceAccessKind::ReadonlyExecute
                } else {
                    PrivateToolResourceAccessKind::Write
                };
                let response =
                    self.measurements
                        .begin(&self.broker, &authority, &call, boundary)?;
                if response.get("state").and_then(Value::as_str) != Some("completed") {
                    let loan = self.loan(&loan_id)?;
                    let request_id = call
                        .get("request_id")
                        .and_then(Value::as_str)
                        .ok_or(INVALID)?;
                    let mut leases = loan.execution_leases.lock().map_err(|_| UNAVAILABLE)?;
                    if !leases.contains_key(request_id) {
                        let proof = self.broker.authorize_resource_access(
                            &authority,
                            &call,
                            access_kind,
                        )?;
                        leases.insert(
                            request_id.to_owned(),
                            RuntimeExecutionLease {
                                _lease: self.broker.acquire_resource_access(&proof)?,
                                call: call.clone(),
                            },
                        );
                    }
                }
                Ok(response)
            }
            PrivateToolMeasurementOperation::Complete { call, outcome } => serde_json::to_value(
                self.measurements
                    .complete(&self.broker, &authority, &call, outcome)?,
            )
            .map_err(|_| UNAVAILABLE),
            PrivateToolMeasurementOperation::Reconcile { call } => serde_json::to_value(
                self.measurements
                    .reconcile(&self.broker, &authority, &call)?,
            )
            .map_err(|_| UNAVAILABLE),
        }
    }

    fn resource(
        &self,
        identity: &DesktopIdentityState,
        components: &crate::component_host::DesktopComponentState,
        owner: &CapturedOwner,
        window_label: &str,
        request: &PrivateToolResourceRequest,
    ) -> Result<Value, &'static str> {
        match request {
            PrivateToolResourceRequest::Component(request) => {
                self.component_resource(identity, components, owner, window_label, request)
            }
            PrivateToolResourceRequest::ReadonlyInput(request) => {
                self.readonly_input_resource(identity, owner, window_label, request)
            }
        }
    }

    fn readonly_input_resource(
        &self,
        identity: &DesktopIdentityState,
        owner: &CapturedOwner,
        window_label: &str,
        request: &PrivateToolReadonlyInputResourceRequest,
    ) -> Result<Value, &'static str> {
        let loan_id = request
            .call
            .get("loan_id")
            .and_then(Value::as_str)
            .ok_or(INVALID)?;
        let authority = self.authority(owner, window_label, loan_id)?;
        let loan = self.loan(loan_id)?;
        let transport: GenericTransportRequest =
            serde_json::from_value(request.call.get("request").cloned().ok_or(INVALID)?)
                .map_err(|_| INVALID)?;
        if transport.operation != PrivateToolOperation::Execute {
            return Err(INVALID);
        }
        let binding = loan
            .declaration
            .bindings
            .iter()
            .find(|binding| binding.matches(&transport))
            .ok_or(SCOPE_MISMATCH)?;
        let input = loan
            .resources
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .readonly_inputs
            .get(&request.resource_ref)
            .cloned()
            .ok_or("llm.workbench.private_tool.resource_not_borrowed")?;
        input.execute(
            identity,
            &self.broker,
            &self.measurements,
            &authority,
            loan_id,
            &loan.caller,
            loan.session.as_ref(),
            &request.call,
            binding,
            &request.readonly_input,
        )
    }

    fn component_resource(
        &self,
        identity: &DesktopIdentityState,
        components: &crate::component_host::DesktopComponentState,
        owner: &CapturedOwner,
        window_label: &str,
        request: &ComponentPrivateToolResourceRequest,
    ) -> Result<Value, &'static str> {
        let loan_id = request
            .call
            .get("loan_id")
            .and_then(Value::as_str)
            .ok_or(INVALID)?;
        let authority = self.authority(owner, window_label, loan_id)?;
        let loan = self.loan(loan_id)?;
        let resource = loan
            .resources
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .execution
            .clone()
            .ok_or("llm.workbench.private_tool.resource_not_borrowed")?;
        if request.operation == ComponentUserDataLoanOperation::Delete
            || (request.operation == ComponentUserDataLoanOperation::AtomicReplace)
                != request.bytes.is_some()
            || request
                .bytes
                .as_ref()
                .is_some_and(|bytes| bytes.len() > 240 * 1024)
        {
            return Err(INVALID);
        }
        let access = resource.authorize_private_call(
            &self.broker,
            &authority,
            &request.call,
            request.operation,
            &request.resource_ref,
            &request.relative_path,
        )?;
        let kind = match request.operation {
            ComponentUserDataLoanOperation::Read => PrivateToolIoKind::Read,
            ComponentUserDataLoanOperation::List => PrivateToolIoKind::List,
            ComponentUserDataLoanOperation::AtomicReplace => PrivateToolIoKind::AtomicReplace,
            ComponentUserDataLoanOperation::Delete => return Err(INVALID),
        };
        let token = self.measurements.begin_io(
            &request.call,
            kind,
            &request.resource_ref,
            &request.relative_path,
            request.bytes.as_ref().map_or(0, |bytes| bytes.len() as u64),
        )?;
        let result = match request.operation {
            ComponentUserDataLoanOperation::Read => resource
                .read(identity, components, &access)
                .and_then(|result| {
                    self.measurements.finish_io(
                        token.clone(),
                        PrivateToolIoOutcome::Read {
                            bytes: result.bytes.as_ref().map_or(0, |bytes| bytes.len() as u64),
                        },
                    )?;
                    serde_json::to_value(result).map_err(|_| UNAVAILABLE)
                }),
            ComponentUserDataLoanOperation::List => resource
                .list(identity, components, &access)
                .and_then(|result| {
                    let value = serde_json::to_value(result).map_err(|_| UNAVAILABLE)?;
                    self.measurements.finish_io(
                        token.clone(),
                        PrivateToolIoOutcome::Listed {
                            encoded_bytes: serde_json::to_vec(&value)
                                .map_err(|_| UNAVAILABLE)?
                                .len() as u64,
                        },
                    )?;
                    Ok(value)
                }),
            ComponentUserDataLoanOperation::AtomicReplace => {
                let bytes = request.bytes.as_deref().ok_or(INVALID)?;
                resource
                    .atomic_replace(identity, components, &access, bytes)
                    .and_then(|result| {
                        self.measurements.finish_io(
                            token.clone(),
                            PrivateToolIoOutcome::Committed {
                                bytes: bytes.len() as u64,
                            },
                        )?;
                        serde_json::to_value(result).map_err(|_| UNAVAILABLE)
                    })
            }
            ComponentUserDataLoanOperation::Delete => return Err(INVALID),
        };
        if result.is_err() {
            // A generic filesystem failure is not proof that a mutation never
            // entered a possible-effect path. Keep that liability observable.
            let outcome = if request.operation == ComponentUserDataLoanOperation::AtomicReplace {
                PrivateToolIoOutcome::OutcomeUnknown
            } else {
                PrivateToolIoOutcome::NoEffect
            };
            let _ = self.measurements.finish_io(token, outcome);
        }
        result
    }

    fn reconcile_retirement_after_io(
        &self,
        workbench: &crate::llm_workbench::DesktopLlmWorkbenchState,
        loan_id: &str,
    ) -> Result<(), &'static str> {
        let loan = self.loan(loan_id)?;
        if loan
            .session
            .as_ref()
            .is_some_and(|session| session.interruption_proof().is_some())
        {
            return self.retire_interrupted_after_io(&loan);
        }
        if !self.broker.resource_retirement_pending(&loan.handle) {
            return self.release_acknowledged_source(&loan);
        }
        let status = self.broker.status(&loan.caller, loan_id)?;
        let root = status.root.ok_or(SCOPE_MISMATCH)?;
        workbench.reconcile_component_private_tool_retirement(
            &loan.owner.person_id,
            &loan.caller,
            loan.producer_binding.clone(),
            loan_id,
            &root.public_execution_ref,
            loan.session.as_ref(),
        )?;
        self.release_acknowledged_source(&loan)
    }
}

/// A native-owned handle, never reconstructed from callback payload loan IDs.
#[derive(Clone)]
pub(crate) struct PrivateToolSubmission {
    state: DesktopPrivateToolState,
    loan: Arc<RuntimeLoan>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RootWire {
    root_execution_id: String,
    public_execution_ref: String,
    external_task_ref: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
enum HostCall {
    #[serde(rename = "attempt")]
    Attempt {
        loan_id: String,
        root: RootWire,
        request: GenericTransportRequest,
    },
    #[serde(rename = "vision_input_receipts")]
    VisionInputReceipts {
        loan_id: String,
        root: RootWire,
        execution_id: String,
        receipts: Vec<task_draft::TaskDraftVisionInputReceipt>,
    },
    #[serde(rename = "release")]
    Release {
        loan_id: String,
        reason: ReleaseWire,
        root: Option<RootWire>,
    },
    #[serde(rename = "cancelled")]
    Cancelled {
        loan_id: String,
        root: RootWire,
        root_cancelled: bool,
        execution_ids: Vec<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SequenceMonitoringRead {
    kind: String,
    loan_id: String,
    root: RootWire,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReleaseWire {
    Unadmitted,
    Retired,
}

impl PrivateToolSubmission {
    pub(crate) fn loan_id(&self) -> &str {
        self.loan.handle.loan_id()
    }

    pub(crate) fn mark_dispatch_started(&self) -> Result<(), &'static str> {
        match self
            .loan
            .dispatch_state
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) | Err(1) => Ok(()),
            _ => Err(SUBMISSION_CONFLICT),
        }
    }

    pub(crate) fn abort_before_dispatch(&self) -> Result<(), &'static str> {
        match self
            .loan
            .dispatch_state
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) | Err(2) => {}
            _ => return Err(SUBMISSION_CONFLICT),
        }
        self.state.broker.reject_unadmitted(&self.loan.handle)?;
        self.state.release_unadmitted_resources(&self.loan)?;
        self.forget_packages()
    }

    pub(crate) fn is_released(&self) -> bool {
        self.state
            .broker
            .status(&self.loan.caller, self.loan.handle.loan_id())
            .is_ok_and(|status| {
                status.phase == crate::private_tool_host::PrivateToolLoanPhase::Released
            })
    }

    pub(crate) fn parent_request_id(&self) -> String {
        format!("{HOST_ROUTE_PREFIX}{}", self.loan.handle.loan_id())
    }

    pub(crate) fn tool_loan(&self) -> Result<Value, &'static str> {
        let packages = self.loan.packages.lock().map_err(|_| UNAVAILABLE)?;
        let packages = packages
            .as_ref()
            .ok_or("llm.workbench.private_tool.released")?;
        let mut payload = json!({
            "schema_version": "1.0",
            "loan_id": self.loan.handle.loan_id(),
            "declaration_sha256": self.loan.declaration.declaration_sha256,
            "packages": packages,
        });
        let bindings = self.state.broker.task_draft_image_delivery_bindings(&self.loan.handle)?;
        if !bindings.is_empty() {
            payload["image_delivery_bindings"] = json!(bindings);
        }
        Ok(payload)
    }

    /// Native owner-route opt-in only, before root adoption. Inputs must be the
    /// original installed binding and the independently accepted installed
    /// Sequence resource digest, not renderer claims or a package-hash fallback.
    /// This does not perform installation, resolve a target, or grant a caller.
    pub(crate) fn bind_installed_native_sequence_mcp(
        &self,
        installed_original_binding: &crate::private_tool_host::PrivateToolBinding,
        accepted_sequence_resource_sha256: &str,
    ) -> Result<(), &'static str> {
        self.loan.session.as_ref().ok_or(UNAVAILABLE)?.require_current()?;
        self.state.broker.bind_installed_native_sequence_mcp(
            &self.loan.handle,
            &self.loan.caller,
            installed_original_binding,
            accepted_sequence_resource_sha256,
        )
    }

    pub(crate) fn sequence_mcp_binding(&self) -> Result<&crate::private_tool_host::PrivateToolBinding, &'static str> {
        let mut candidates = self.loan.declaration.bindings.iter()
            .filter(|binding| binding.host_operation == "sequence.mcp.execute");
        let found = candidates.next().ok_or(SCOPE_MISMATCH)?;
        if candidates.next().is_some() {
            return Err(SCOPE_MISMATCH);
        }
        Ok(found)
    }

    /// The manager calls this only on its trusted sidecar channel. The closure
    /// must not reenter that manager or unregister its own callback route.
    pub(crate) fn host_call(
        &self,
        parent_request_id: &str,
        operation: &str,
        payload: Value,
        emit: impl FnOnce(&PrivateToolCall) -> Result<(), String>,
    ) -> Result<Value, &'static str> {
        self.host_call_with_attempt_dispatch(parent_request_id, operation, payload, |execution, request| {
            self.state.broker.invoke(&self.loan.handle, execution, request, emit)
        })
    }

    /// Same authenticated original route and lifecycle handling as host_call.
    /// The native callback must not reenter the manager or unregister its route.
    /// Only the frozen exact binding can receive the non-serializable attempt.
    pub(crate) fn host_call_with_native_sequence_mcp(
        &self,
        parent_request_id: &str,
        operation: &str,
        payload: Value,
        emit: impl FnOnce(&PrivateToolCall) -> Result<(), String>,
        execute: impl FnOnce(crate::private_tool_host::NativeSequenceMcpAttempt) -> Result<(), String>,
    ) -> Result<Value, &'static str> {
        self.host_call_with_attempt_dispatch(parent_request_id, operation, payload, |execution, request| {
            self.state.broker.invoke_with_native_sequence_mcp(
                &self.loan.handle, execution, request, emit, execute,
            )
        })
    }

    /// Readonly projection on the original adopted loan's supervised route.
    pub(crate) fn check_sequence_monitoring_read(
        &self, parent_request_id: &str, operation: &str, payload: Value,
    ) -> Result<(), &'static str> {
        if parent_request_id != self.parent_request_id() || operation != HOST_OPERATION {
            return Err(SCOPE_MISMATCH);
        }
        let call: SequenceMonitoringRead = serde_json::from_value(payload).map_err(|_| INVALID)?;
        if call.kind != "sequence_monitoring" {
            return Err(INVALID);
        }
        self.require_loan(&call.loan_id)?;
        self.loan.session.as_ref().ok_or(SCOPE_MISMATCH)?.require_current()?;
        let root = self.root_binding(call.root)?;
        self.state.broker.bind_root(&self.loan.handle, root.clone())?;
        let status = self.state.broker.status(&self.loan.caller, self.loan.handle.loan_id())?;
        if status.phase != PrivateToolLoanPhase::Active || status.root.as_ref() != Some(&root) {
            return Err(SCOPE_MISMATCH);
        }
        Ok(())
    }

    fn host_call_with_attempt_dispatch(
        &self,
        parent_request_id: &str,
        operation: &str,
        payload: Value,
        invoke: impl FnOnce(
            &AuthorizedExecution,
            crate::private_tool_host::GenericTransportRequest,
        ) -> Result<Value, &'static str>,
    ) -> Result<Value, &'static str> {
        if parent_request_id != self.parent_request_id() || operation != HOST_OPERATION {
            return Err(SCOPE_MISMATCH);
        }
        self.mark_dispatch_started()?;
        let call: HostCall = serde_json::from_value(payload).map_err(|_| INVALID)?;
        match call {
            HostCall::Attempt {
                loan_id,
                root,
                request,
            } => {
                self.require_loan(&loan_id)?;
                if let Some(session) = &self.loan.session {
                    session.require_current()?;
                }
                let root = self.root_binding(root)?;
                self.state
                    .broker
                    .bind_root(&self.loan.handle, root.clone())?;
                let execution = AuthorizedExecution::new(
                    root,
                    &request.execution_id,
                    request.generation,
                    request.current_owner_epoch.clone(),
                )?;
                invoke(&execution, request)
            }
            HostCall::VisionInputReceipts { loan_id, root, execution_id, receipts } => {
                self.require_loan(&loan_id)?;
                self.state.broker.record_task_draft_vision_inputs(
                    &self.loan.handle, &self.root_binding(root)?, &execution_id, receipts,
                )?;
                Ok(json!({"accepted": true, "loan_id": self.loan.handle.loan_id()}))
            }
            HostCall::Release {
                loan_id,
                reason,
                root,
            } => {
                self.require_loan(&loan_id)?;
                match (reason, root) {
                    (ReleaseWire::Unadmitted, None) => {
                        self.state.broker.reject_unadmitted(&self.loan.handle)?;
                        self.state.release_unadmitted_resources(&self.loan)?;
                    }
                    (ReleaseWire::Retired, Some(root)) => {
                        let root = self.root_binding(root)?;
                        // A task may retire without invoking a private tool.
                        // Once bound, let the broker verify retries of the exact
                        // retirement, including a lost release acknowledgement.
                        let status = self
                            .state
                            .broker
                            .status(&self.loan.caller, self.loan.handle.loan_id())?;
                        if status.root.is_none() {
                            self.state
                                .broker
                                .bind_root(&self.loan.handle, root.clone())?;
                        }
                        self.state.broker.retire_root(&self.loan.handle, &root)?;
                    }
                    _ => return Err(INVALID),
                }
                self.forget_packages()?;
                Ok(json!({"released": true, "loan_id": self.loan.handle.loan_id()}))
            }
            HostCall::Cancelled {
                loan_id,
                root,
                root_cancelled,
                execution_ids,
            } => {
                self.require_loan(&loan_id)?;
                let root = self.root_binding(root)?;
                let status = self
                    .state
                    .broker
                    .status(&self.loan.caller, self.loan.handle.loan_id())?;
                if status.root.is_none() {
                    self.state
                        .broker
                        .bind_root(&self.loan.handle, root.clone())?;
                }
                if root_cancelled {
                    if execution_ids.is_empty()
                        || execution_ids.len() > 4096
                        || !execution_ids.contains(&root.root_execution_id)
                    {
                        return Err(INVALID);
                    }
                    self.state
                        .broker
                        .mark_root_cancelled(&self.loan.handle, &root)?;
                } else {
                    self.state.broker.mark_executions_cancelled(
                        &self.loan.handle,
                        &root,
                        &execution_ids,
                    )?;
                }
                Ok(json!({"cancelled": true, "loan_id": self.loan.handle.loan_id()}))
            }
        }
    }

    pub(crate) fn host_sequence_skill(
        &self, parent_request_id: &str, operation: &str, payload: Value, selector: &Value,
        dispatch: impl FnOnce(&str, Value) -> Result<Value, &'static str>,
    ) -> Result<Value, &'static str> {
        if parent_request_id != self.parent_request_id() || operation != HOST_OPERATION {
            return Err(SCOPE_MISMATCH);
        }
        let mut data = payload.as_object().cloned().ok_or(INVALID)?;
        let kind = data.remove("kind").and_then(|value| value.as_str().map(str::to_owned)).ok_or(INVALID)?;
        let kind = kind.strip_prefix("sequence_skill_").ok_or(INVALID)?;
        if !matches!(kind, "check" | "activate" | "read" | "terminal")
            || data.get("pin") != Some(selector) {
            return Err(SCOPE_MISMATCH);
        }
        let loan_id = data.remove("loan_id").and_then(|value| value.as_str().map(str::to_owned)).ok_or(INVALID)?;
        self.require_loan(&loan_id)?;
        let wire: RootWire = serde_json::from_value(data.remove("root").ok_or(INVALID)?).map_err(|_| INVALID)?;
        let root = self.root_binding(wire)?;
        let execution_id = data.remove("execution_id").and_then(|value| value.as_str().map(str::to_owned)).ok_or(INVALID)?;
        let is_child = execution_id.strip_prefix("child-").is_some_and(|value| value.len() == 32
            && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        if !is_child && (kind != "check" || execution_id != root.root_execution_id) {
            return Err(SCOPE_MISMATCH);
        }
        if kind != "check" && data.get("child_execution_id") != Some(&json!(execution_id)) {
            return Err(SCOPE_MISMATCH);
        }
        if kind == "check" && execution_id == root.root_execution_id {
            // The trusted first callback can precede the root submit reply.
            self.state.broker.bind_root(&self.loan.handle, root.clone())?;
        }
        self.state.broker.require_skill_loan(&self.loan.handle, &root, &execution_id, kind == "terminal")?;
        let reply = dispatch(kind, Value::Object(data))?;
        self.state.broker.require_skill_loan(&self.loan.handle, &root, &execution_id, kind == "terminal")?;
        Ok(reply)
    }

    /// Accept only the original manager request's exact positive failure code.
    /// Generic errors, timeout, disconnection and cancellation retain the loan.
    pub(crate) fn rejected_before_adoption(
        &self,
        original_request_id: &str,
        failure_code: &str,
    ) -> Result<(), &'static str> {
        if failure_code != REJECTED_BEFORE_ADOPTION
            || self
                .loan
                .original_request_id
                .lock()
                .map_err(|_| UNAVAILABLE)?
                .as_deref()
                != Some(original_request_id)
        {
            return Err(SCOPE_MISMATCH);
        }
        self.state.broker.reject_unadmitted(&self.loan.handle)?;
        self.state.release_unadmitted_resources(&self.loan)?;
        self.forget_packages()
    }

    fn require_loan(&self, loan_id: &str) -> Result<(), &'static str> {
        if loan_id != self.loan.handle.loan_id() {
            return Err(SCOPE_MISMATCH);
        }
        Ok(())
    }

    fn root_binding(&self, root: RootWire) -> Result<NativeRootBinding, &'static str> {
        let parent_request_id = self
            .loan
            .original_request_id
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .clone()
            .ok_or(SUBMISSION_CONFLICT)?;
        Ok(NativeRootBinding {
            parent_request_id,
            root_execution_id: root.root_execution_id,
            public_execution_ref: root.public_execution_ref,
            external_task_ref: root.external_task_ref,
        })
    }

    fn forget_packages(&self) -> Result<(), &'static str> {
        *self.loan.packages.lock().map_err(|_| UNAVAILABLE)? = None;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolLoanRequest {
    contract_version: u16,
    loan_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolClaimRequest {
    contract_version: u16,
    call: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolResultRequest {
    contract_version: u16,
    submission: PrivateToolResultSubmission,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolPrepareRecoverRequest {
    contract_version: u16,
    component_id: String,
    instance_id: String,
    prepare_command_id: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum PrivateToolResourceRequest {
    Component(ComponentPrivateToolResourceRequest),
    ReadonlyInput(PrivateToolReadonlyInputResourceRequest),
}

impl PrivateToolResourceRequest {
    fn contract_version(&self) -> u16 {
        match self {
            Self::Component(request) => request.contract_version,
            Self::ReadonlyInput(request) => request.contract_version,
        }
    }

    fn call(&self) -> &Value {
        match self {
            Self::Component(request) => &request.call,
            Self::ReadonlyInput(request) => &request.call,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentPrivateToolResourceRequest {
    contract_version: u16,
    call: Value,
    operation: ComponentUserDataLoanOperation,
    resource_ref: String,
    relative_path: String,
    #[serde(default)]
    bytes: Option<Vec<u8>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolReadonlyInputResourceRequest {
    contract_version: u16,
    call: Value,
    resource_ref: String,
    readonly_input: NativeReadonlyInputOperation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolMeasurementRequest {
    contract_version: u16,
    request: PrivateToolMeasurementOperation,
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum PrivateToolMeasurementOperation {
    Begin {
        call: Value,
    },
    Complete {
        call: Value,
        outcome: PrivateToolDomainOutcome,
    },
    Reconcile {
        call: Value,
    },
}

impl PrivateToolMeasurementOperation {
    fn call(&self) -> &Value {
        match self {
            Self::Begin { call } | Self::Complete { call, .. } | Self::Reconcile { call } => call,
        }
    }
}

#[tauri::command]
pub(crate) async fn private_tool_host_status(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<PrivateToolLoanRequest>,
) -> Result<CommandResponseEnvelope<PrivateToolLoanStatus>, &'static str> {
    validate_request(&request, STATUS_COMMAND, request.payload.contract_version)?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let state = app.state::<DesktopPrivateToolState>();
        let loan_id = request.payload.loan_id.clone();
        let result = owner_call(&caller, &identity, request, |owner, label, payload| {
            state.status(owner, label, &payload.loan_id)
        });
        if result.as_ref().err() == Some(&"llm.workbench.task_interrupted_by_restart") {
            if let Ok(loan) = state.loan(&loan_id) {
                let _ = state.retire_interrupted_after_io(&loan);
            }
        } else if result.is_ok() {
            if let Ok(loan) = state.loan(&loan_id) {
                let _ = state.release_acknowledged_source(&loan);
            }
        }
        result
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[tauri::command]
pub(crate) fn private_tool_host_claim(
    caller: Webview,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopPrivateToolState>,
    request: CommandEnvelope<PrivateToolClaimRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    validate_request(&request, CLAIM_COMMAND, request.payload.contract_version)?;
    owner_call(&caller, &identity, request, |owner, label, payload| {
        state.claim(owner, label, &payload.call)
    })
}

#[tauri::command]
pub(crate) async fn private_tool_host_result(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<PrivateToolResultRequest>,
) -> Result<CommandResponseEnvelope<PrivateToolResultReceipt>, &'static str> {
    validate_request(&request, RESULT_COMMAND, request.payload.contract_version)?;
    if !is_main_renderer(&caller) {
        return Err("llm.workbench.private_tool.owner_window_required");
    }
    let label = caller.label().to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let state = app.state::<DesktopPrivateToolState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        let owner = CapturedOwner::from(&scope);
        let loan_id = request.payload.submission.loan_id.clone();
        let result = identity.with_current_interconnect_scope(&scope, |_| {
            state.result(&owner, &label, request.payload.submission)
        });
        // The original result, including Unknown liability, was recorded before
        // the real execution lease left. Cleanup now runs outside every guard.
        let _ = state.reconcile_retirement_after_io(
            &app.state::<crate::llm_workbench::DesktopLlmWorkbenchState>(),
            &loan_id,
        );
        let result = result?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[tauri::command]
pub(crate) fn private_tool_host_measurement(
    caller: Webview,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopPrivateToolState>,
    request: CommandEnvelope<PrivateToolMeasurementRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    validate_request(
        &request,
        MEASUREMENT_COMMAND,
        request.payload.contract_version,
    )?;
    require_worker_window(&caller)?;
    owner_call(&caller, &identity, request, |owner, label, payload| {
        state.measurement(owner, label, payload.request)
    })
}

#[tauri::command]
pub(crate) fn private_tool_host_module_readonly_execution(
    caller: Webview,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopPrivateToolState>,
    request: CommandEnvelope<PrivateToolLoanRequest>,
) -> Result<CommandResponseEnvelope<ModuleReadonlyExecutionCapture>, &'static str> {
    validate_request(
        &request,
        MODULE_READONLY_EXECUTION_COMMAND,
        request.payload.contract_version,
    )?;
    require_worker_window(&caller)?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    // owner_call holds a non-reentrant identity guard; this original-owner
    // capture must recheck identity itself, just like the resource I/O path.
    let capture = state.capture_module_readonly_execution(
        &identity,
        caller.label(),
        &request.payload.loan_id,
    )?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, capture)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn private_tool_host_worker_module(
    caller: Webview,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopPrivateToolState>,
    request: CommandEnvelope<PrivateToolLoanRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    validate_request(
        &request,
        WORKER_MODULE_COMMAND,
        request.payload.contract_version,
    )?;
    require_worker_window(&caller)?;
    owner_call(&caller, &identity, request, |owner, label, payload| {
        state.component_worker_module(owner, label, &payload.loan_id)
    })
}

pub(crate) fn require_worker_window<R: tauri::Runtime>(
    caller: &Webview<R>,
) -> Result<(), &'static str> {
    if !is_main_renderer(caller) {
        return Err("llm.workbench.private_tool.owner_window_required");
    }
    let url = caller
        .url()
        .map_err(|_| "llm.workbench.private_tool.worker_app_origin_required")?;
    if !worker_app_origin(&url) {
        return Err("llm.workbench.private_tool.worker_app_origin_required");
    }
    Ok(())
}

fn worker_app_origin(url: &tauri::Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return false;
    }
    #[cfg(windows)]
    {
        url.scheme() == "http" && url.host_str() == Some("tauri.localhost")
    }
    #[cfg(not(windows))]
    {
        url.scheme() == "tauri" && url.host_str() == Some("localhost")
    }
}

#[tauri::command]
pub(crate) async fn private_tool_host_resource(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<PrivateToolResourceRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    validate_request(
        &request,
        RESOURCE_COMMAND,
        request.payload.contract_version(),
    )?;
    require_worker_window(&caller)?;
    if !is_main_renderer(&caller) {
        return Err("llm.workbench.private_tool.owner_window_required");
    }
    let label = caller.label().to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<crate::component_host::DesktopComponentState>();
        let state = app.state::<DesktopPrivateToolState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        let owner = CapturedOwner::from(&scope);
        identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
        let result = state.resource(&identity, &components, &owner, &label, &request.payload);
        // File/capability/broker leases are gone before touching the protocol
        // manager. A failed maintenance ACK preserves the original pending fact.
        if let Some(loan_id) = request
            .payload
            .call()
            .get("loan_id")
            .and_then(Value::as_str)
        {
            let _ = state.reconcile_retirement_after_io(
                &app.state::<crate::llm_workbench::DesktopLlmWorkbenchState>(),
                loan_id,
            );
        }
        let result = result?;
        identity
            .with_current_interconnect_scope(&scope, |_| Ok(()))
            .map_err(|_| "llm.workbench.private_tool.outcome_unknown")?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[tauri::command]
pub(crate) async fn private_tool_host_release_unused(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<PrivateToolLoanRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    validate_request(
        &request,
        RELEASE_UNUSED_COMMAND,
        request.payload.contract_version,
    )?;
    if !is_main_renderer(&caller) {
        return Err("llm.workbench.private_tool.owner_window_required");
    }
    let label = caller.label().to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let state = app.state::<DesktopPrivateToolState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        let owner = CapturedOwner::from(&scope);
        identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
        // A future directory cleanup can perform bounded I/O. Never hold the
        // identity session guard while waiting for that caller-owned release.
        state.release_unused_from_window(&owner, &label, &request.payload.loan_id)?;
        let _ = app.emit_to(
            "main",
            LOAN_CHANGED_EVENT,
            json!({"loan_id": request.payload.loan_id}),
        );
        identity
            .with_current_interconnect_scope(&scope, |_| Ok(()))
            .map_err(|_| "llm.workbench.private_tool.outcome_unknown")?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        CommandResponseEnvelope::succeeded(
            trace,
            request.command_id,
            json!({"released": true, "loan_id": request.payload.loan_id}),
        )
        .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[tauri::command]
pub(crate) fn private_tool_host_prepare_recover(
    caller: Webview,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopPrivateToolState>,
    request: CommandEnvelope<PrivateToolPrepareRecoverRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    validate_request(
        &request,
        PREPARE_RECOVER_COMMAND,
        request.payload.contract_version,
    )?;
    owner_call(&caller, &identity, request, |owner, label, payload| {
        state.recover_preparation(
            owner,
            label,
            &payload.component_id,
            &payload.instance_id,
            &payload.prepare_command_id,
        )
    })
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
    contract_version: u16,
) -> Result<(), &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command || contract_version != 1 {
        return Err(INVALID);
    }
    Ok(())
}

fn owner_call<T, R>(
    caller: &Webview,
    identity: &DesktopIdentityState,
    request: CommandEnvelope<T>,
    action: impl FnOnce(&CapturedOwner, &str, T) -> Result<R, &'static str>,
) -> Result<CommandResponseEnvelope<R>, &'static str> {
    if !is_main_renderer(caller) {
        return Err("llm.workbench.private_tool.owner_window_required");
    }
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let owner = CapturedOwner::from(&scope);
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    // These three operations only inspect or settle bounded in-memory state.
    // No model wait, file operation or host cleanup occurs under this guard.
    let result = identity.with_current_interconnect_scope(&scope, |_| {
        action(&owner, caller.label(), request.payload)
    })?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[cfg(test)]
#[path = "private_tool_runtime/tests.rs"]
mod tests;
