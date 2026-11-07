use std::collections::HashMap;
use std::sync::{Arc, Mutex, atomic::Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, WebviewWindow};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, LlmToolboxAssetBinding, LlmToolboxJobRef,
    TraceContext,
};
use yichen_standard_tools::LLM_WORKBENCH_PACKAGE_ID;

use crate::auth::DesktopIdentityState;
use crate::component_host::DesktopComponentState;
use crate::component_user_data::DesktopComponentUserDataState;
use crate::component_user_data::loan::{
    ComponentUserDataLoan, ComponentUserDataLoanResourceDeclaration, ComponentUserDataOwnerLoan,
};
use crate::ipc;
use crate::llm_workbench::{DesktopLlmWorkbenchRuntimeBridge, DesktopLlmWorkbenchState};
use crate::private_tool_runtime::{
    AuthorizedPrivateToolCaller, DesktopPrivateToolState, PrivateToolLoanRegistration,
    PrivateToolOwnerHandoffDeclaration, RuntimeResourceHoldings,
};
use crate::workbench_assets::{DesktopWorkbenchAssetState, ExpectedAssetMetadata};
use crate::workbench_gateway::AuthorizedWorkbenchCallerScope;

#[path = "remote_component_task_inputs.rs"]
mod remote_inputs;
pub(crate) use remote_inputs::{RemoteComponentTaskCallOutcome, remote_component_task_call};

#[path = "component_task_source_lifecycle.rs"]
mod task_source_lifecycle;

pub(crate) const COMPONENT_LLM_WORKBENCH_PACKAGE_ID: &str = LLM_WORKBENCH_PACKAGE_ID;
pub(crate) const COMPONENT_WORKBENCH_TASK_ADAPTER: &str = "workbench.component.v2";
pub(crate) const COMPONENT_LLM_WORKBENCH_TASK_SUBMIT_COMMAND: &str =
    "component.llm_workbench.task.submit";
pub(crate) const COMPONENT_LLM_WORKBENCH_TASK_GET_COMMAND: &str =
    "component.llm_workbench.task.get";
pub(crate) const COMPONENT_LLM_WORKBENCH_TASK_LIST_COMMAND: &str =
    "component.llm_workbench.task.list";
pub(crate) const COMPONENT_LLM_WORKBENCH_TASK_CANCEL_COMMAND: &str =
    "component.llm_workbench.task.cancel";
pub(crate) const COMPONENT_LLM_WORKBENCH_TERMINAL_REPORT_PULL_COMMAND: &str =
    "component.llm_workbench.task.terminal_report.pull";
pub(crate) const COMPONENT_LLM_WORKBENCH_TERMINAL_REPORT_ACK_COMMAND: &str =
    "component.llm_workbench.task.terminal_report.ack";
pub(crate) const COMPONENT_DELIVERED_IMAGE_COMMAND: &str =
    "component.llm_workbench.delivered_image.read";
pub(crate) const COMPONENT_DELIVERED_IMAGE_OPERATION: &str =
    "component.llm_workbench.delivered-image.read";
pub(crate) const COMPONENT_PRIVATE_TOOLS_PREPARE_COMMAND: &str =
    "component.llm_workbench.private_tools.prepare";
pub(crate) const COMPONENT_PRIVATE_TASK_SUBMIT_COMMAND: &str =
    "component.llm_workbench.private_tools.task_submit";

// Desktop command namespaces use underscores; private sidecar operations retain V2 wire names.
const TERMINAL_REPORT_PULL_OPERATION: &str = "component.llm_workbench.task.terminal-report.pull";
const TERMINAL_REPORT_ACK_OPERATION: &str = "component.llm_workbench.task.terminal-report.ack";
const ADMISSION_STATUS_OPERATION: &str = "component.llm_workbench.task.admission-status";

const COMPONENT_LLM_WORKBENCH_CONTRACT_VERSION: u16 = 2;
const COMPONENT_TASK_PORT_REF: &str = "port:llm-workbench-component-v2";
const TERMINAL_RECONCILE_POLL_MS: u64 = 5_000;
const TERMINAL_RECONCILE_MAX_BACKOFF_MS: u64 = 60_000;
const COMPONENT_LLM_WORKBENCH_WORKER_UNAVAILABLE: &str =
    "component.llm_workbench.runtime_worker_unavailable";

const TASK_GET_SLICE: &str = "llm.task.get";
const TASK_LIST_SLICE: &str = "llm.task.list";
const TASK_CANCEL_SLICE: &str = "llm.task.cancel";
const TERMINAL_REPORT_PULL_SLICE: &str = "llm.task.terminal_report.pull";
const TERMINAL_REPORT_ACK_SLICE: &str = "llm.task.terminal_report.ack";

#[derive(Clone, Debug, PartialEq, Eq)]
struct ComponentTaskAssetLease {
    owner: AuthorizedWorkbenchCallerScope,
    job: LlmToolboxJobRef,
    remote: Option<Arc<remote_inputs::RemoteTaskInputMetadata>>,
}

#[derive(Clone, Default)]
pub(crate) struct DesktopComponentLlmWorkbenchState {
    leases: Arc<Mutex<HashMap<String, Arc<ComponentTaskAssetLease>>>>,
    task_sources: task_source_lifecycle::ComponentTaskSources,
}

impl DesktopComponentLlmWorkbenchState {
    fn register(
        &self,
        execution_ref: &str,
        lease: ComponentTaskAssetLease,
    ) -> Result<(), &'static str> {
        let mut leases = self
            .leases
            .lock()
            .map_err(|_| "component.llm_workbench_state_unavailable")?;
        if let Some(existing) = leases.get(execution_ref) {
            return if existing.as_ref() == &lease {
                Ok(())
            } else {
                Err("component.llm_workbench_state_conflict")
            };
        }
        leases.insert(execution_ref.to_owned(), Arc::new(lease));
        Ok(())
    }

    fn release(
        &self,
        execution_ref: &str,
        assets: &DesktopWorkbenchAssetState,
    ) -> Result<(), &'static str> {
        let lease = self
            .leases
            .lock()
            .map_err(|_| "component.llm_workbench_state_unavailable")?
            .get(execution_ref)
            .cloned();
        let Some(lease) = lease else {
            return Ok(());
        };
        if lease.remote.is_some() {
            return self.release_remote_terminal(execution_ref, lease, assets);
        }
        assets.release_job_inputs(&lease.owner, &lease.job)?;
        let mut leases = self
            .leases
            .lock()
            .map_err(|_| "component.llm_workbench_state_unavailable")?;
        if leases
            .get(execution_ref)
            .is_some_and(|current| Arc::ptr_eq(current, &lease))
        {
            leases.remove(execution_ref);
        }
        Ok(())
    }

    pub(crate) fn resolve_input(
        &self,
        execution_ref: &str,
        assets: &DesktopWorkbenchAssetState,
        public_ref: &str,
        expected: ExpectedAssetMetadata<'_>,
    ) -> Result<serde_json::Value, &'static str> {
        let lease = self
            .leases
            .lock()
            .map_err(|_| "component.llm_workbench_state_unavailable")?
            .get(execution_ref)
            .cloned()
            .ok_or("llm.workbench.component_input_not_bound")?;
        assets.resolve_component_task_input(&lease.owner, &lease.job, public_ref, expected)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentTaskCommand<T> {
    contract_version: u16,
    component_id: String,
    instance_id: String,
    request: T,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentTaskSubmitRequest {
    #[serde(default)]
    task_type_id: Option<String>,
    caller_idempotency_key: String,
    #[serde(default)]
    external_task_ref: Option<String>,
    goal: String,
    acceptance_contract: serde_json::Value,
    #[serde(default = "empty_object")]
    context: serde_json::Value,
    #[serde(default)]
    asset_bindings: Vec<LlmToolboxAssetBinding>,
    #[serde(default = "empty_object")]
    business_input: serde_json::Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentPrivateToolsPrepareCommand {
    contract_version: u16,
    component_id: String,
    instance_id: String,
    #[serde(default)]
    task_type_id: Option<String>,
    caller_idempotency_key: String,
    declaration: serde_json::Value,
    #[serde(default)]
    resources: Vec<ComponentUserDataLoanResourceDeclaration>,
    #[serde(default)]
    owner_resources: Vec<ComponentUserDataLoanResourceDeclaration>,
    #[serde(default)]
    owner_handoff: Option<PrivateToolOwnerHandoffDeclaration>,
    #[serde(default)]
    module_ref: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentPrivateTaskSubmitCommand {
    contract_version: u16,
    component_id: String,
    instance_id: String,
    loan_id: String,
    request: ComponentTaskSubmitRequest,
}

struct PrivateComponentTaskInputs {
    app: AppHandle,
    tools: DesktopPrivateToolState,
    scope: crate::auth::AuthenticatedInterconnectScope,
    loan_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentTaskGetRequest {
    execution_ref: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentTaskListRequest {
    #[serde(default)]
    lifecycle_states: Vec<String>,
    #[serde(default)]
    terminal_dispositions: Vec<String>,
    #[serde(default = "default_task_list_limit")]
    limit: u64,
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentTaskCancelRequest {
    caller_idempotency_key: String,
    execution_ref: String,
    reason: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentTerminalReportPullRequest {
    #[serde(default)]
    execution_ref: Option<String>,
    #[serde(default = "default_terminal_report_limit")]
    limit: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentTerminalReportAckRequest {
    caller_idempotency_key: String,
    report_ref: String,
    disposition: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentDeliveredImageRequest {
    execution_ref: String,
    artifact_ref: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteComponentAdmissionStatusRequest {
    caller_idempotency_key: String,
}

/// Reuses the original component DTOs, without caller/owner fields or a generic
/// operation selector. Member media inputs need their own authorized adapter;
/// they cannot fall back to the owner's local asset picker or input leases.
pub(crate) fn remote_component_task_payload(
    scope: &crate::remote_component_task_scope::PreparedRemoteComponentTaskScope,
    operation: crate::remote_component_task_scope::RemoteComponentTaskOperation,
    args: serde_json::Value,
) -> Result<serde_json::Value, &'static str> {
    use crate::remote_component_task_scope::{
        REMOTE_COMPONENT_TASK_PORT_REF, RemoteComponentTaskOperation as Operation,
    };
    let invalid = |_| "llm.workbench.request_invalid";
    let mut task = match operation {
        Operation::Submit => {
            let request: ComponentTaskSubmitRequest =
                serde_json::from_value(args).map_err(invalid)?;
            if request
                .task_type_id
                .as_ref()
                .is_some_and(|type_id| type_id != &scope.producer_binding().type_id)
            {
                return Err("component.task_type_unknown");
            }
            if !request.asset_bindings.is_empty() {
                return Err("component.remote_task_assets_unavailable");
            }
            serde_json::json!({
                "caller_idempotency_key": request.caller_idempotency_key,
                "external_task_ref": request.external_task_ref, "task_port_ref": REMOTE_COMPONENT_TASK_PORT_REF,
                "goal": request.goal, "acceptance_contract": request.acceptance_contract,
                "context": request.context, "asset_bindings": [], "business_input": request.business_input,
            })
        }
        Operation::Get => {
            let request: ComponentTaskGetRequest = serde_json::from_value(args).map_err(invalid)?;
            serde_json::json!({ "execution_ref": request.execution_ref })
        }
        Operation::List => {
            let request: ComponentTaskListRequest =
                serde_json::from_value(args).map_err(invalid)?;
            if request.limit == 0 {
                return Err("llm.workbench.request_invalid");
            }
            serde_json::json!({ "lifecycle_states": request.lifecycle_states,
                "terminal_dispositions": request.terminal_dispositions,
                "limit": request.limit.min(25), "cursor": request.cursor })
        }
        Operation::Cancel => {
            let request: ComponentTaskCancelRequest =
                serde_json::from_value(args).map_err(invalid)?;
            serde_json::json!({ "caller_idempotency_key": request.caller_idempotency_key,
                "execution_ref": request.execution_ref, "reason": request.reason })
        }
        Operation::ReportPull => {
            let request: ComponentTerminalReportPullRequest =
                serde_json::from_value(args).map_err(invalid)?;
            serde_json::json!({ "execution_ref": request.execution_ref, "limit": request.limit })
        }
        Operation::ReportAck => {
            let request: ComponentTerminalReportAckRequest =
                serde_json::from_value(args).map_err(invalid)?;
            serde_json::json!({ "caller_idempotency_key": request.caller_idempotency_key,
                "report_ref": request.report_ref, "disposition": request.disposition, "reason": request.reason })
        }
        Operation::AdmissionStatus => {
            let request: RemoteComponentAdmissionStatusRequest =
                serde_json::from_value(args).map_err(invalid)?;
            serde_json::json!({ "caller_idempotency_key": request.caller_idempotency_key,
                "task_port_ref": REMOTE_COMPONENT_TASK_PORT_REF })
        }
    };
    task["schema_version"] = serde_json::json!("2.0");
    task["operation"] = serde_json::json!(operation.standard_operation());
    Ok(task)
}

#[tauri::command]
pub(crate) async fn component_llm_workbench_task_submit(
    app: AppHandle,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTaskSubmitRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let assets = app.state::<DesktopWorkbenchAssetState>();
        let component_workbench = app.state::<DesktopComponentLlmWorkbenchState>();
        component_llm_workbench_task_submit_blocking(
            &identity,
            &components,
            &workbench,
            &assets,
            &component_workbench,
            request,
        )
    })
    .await
    .map_err(|_| COMPONENT_LLM_WORKBENCH_WORKER_UNAVAILABLE)?
}

#[tauri::command]
pub(crate) async fn component_llm_workbench_private_tools_prepare(
    app: AppHandle,
    window: WebviewWindow,
    request: CommandEnvelope<ComponentPrivateToolsPrepareCommand>,
) -> Result<CommandResponseEnvelope<PrivateToolLoanRegistration>, &'static str> {
    validate_private_envelope(
        &request,
        COMPONENT_PRIVATE_TOOLS_PREPARE_COMMAND,
        request.payload.contract_version,
        window.label(),
    )?;
    crate::private_tool_runtime::require_worker_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let tools = app.state::<DesktopPrivateToolState>();
        let user_data = app.state::<DesktopComponentUserDataState>();
        let scope = identity.authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        let native = &scope.native;
        let response_trace = child_trace(&request.trace)?;
        let producer_binding = components.with_authorized_standard_task_scope(
            &request.payload.component_id, &request.payload.instance_id,
            &native.owner_person_id, &native.native_principal_id, &native.personal_workspace_id,
            request.payload.task_type_id.as_deref(), Ok)?;
        let session = workbench.runtime_bridge().capture_native_session(&scope, &response_trace)
            .map_err(|error| if error.code == "llm.workbench.identity_changed" {
                "llm.workbench.identity_changed"
            } else { "llm.workbench.runtime_unavailable" })?;
        tools.retire_observed_sessions();
        let caller = AuthorizedPrivateToolCaller::component_with_binding(&scope,
            &request.payload.component_id, &request.payload.instance_id, producer_binding.clone())?
            .with_workbench_session(&scope, session.clone())?;
        let prepared = workbench.prepare_component_private_tools(&native.owner_person_id,
            &request.payload.component_id, &request.payload.instance_id,
            response_trace.clone(), request.payload.declaration.clone(), producer_binding, &session)?;
        let full_declaration = serde_json::json!({"declaration": request.payload.declaration,
            "resources": request.payload.resources, "owner_resources": request.payload.owner_resources,
            "owner_handoff": request.payload.owner_handoff, "module_ref": request.payload.module_ref});
        let worker_module = request.payload.module_ref.as_deref().map(|module_ref| {
            match components.installed_private_worker_profile(&native.owner_person_id,
                &native.personal_workspace_id, &request.payload.instance_id,
                module_ref, prepared.bindings())? {
                Some(profile) => Ok(profile),
                None => app.state::<crate::private_tool_worker_assets::DesktopPrivateToolWorkerAssets>()
                    .module_profile(&request.payload.component_id, module_ref, prepared.bindings()),
            }
        }).transpose()?;
        let instance_source = components.capture_instance_source(&native.owner_person_id,
            &native.personal_workspace_id, &request.payload.instance_id)?;
        // Resource declarations are data until the original Active/manifest
        // owner captures a native capability. No identity/component lock spans
        // sidecar preparation or later protocol waits.
        identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
        let result = tools.register_prepared_for_request_with_resources(caller, &request.command_id,
            COMPONENT_TASK_PORT_REF, &request.payload.caller_idempotency_key,
            full_declaration, prepared, |loan_id| {
                let mut holdings = RuntimeResourceHoldings::default();
                holdings.worker_module = worker_module;
                if let Some(handoff) = &request.payload.owner_handoff { handoff.validate()?; }
                if request.payload.owner_resources.is_empty() != request.payload.owner_handoff.is_none() {
                    return Err("llm.workbench.private_tool.invalid_request");
                }
                holdings.owner_handoff = request.payload.owner_handoff.clone();
                if !request.payload.resources.is_empty() {
                    holdings.execution = Some(ComponentUserDataLoan::capture(&user_data, &components,
                        &scope, &request.payload.component_id, &request.payload.instance_id, loan_id,
                        request.payload.resources.clone())?);
                }
                if !request.payload.owner_resources.is_empty() {
                    holdings.owner = Some(ComponentUserDataOwnerLoan::capture(&user_data, &components,
                        &scope, &request.payload.component_id, &request.payload.instance_id, loan_id,
                        request.payload.owner_resources.clone())?);
                    for feature in [TASK_GET_SLICE, TERMINAL_REPORT_PULL_SLICE, TERMINAL_REPORT_ACK_SLICE] {
                        holdings.owner_task_scopes.insert(feature.to_owned(),
                            components.capture_standard_tool_scope_for_loan(
                                &request.payload.component_id, &request.payload.instance_id,
                                &native.owner_person_id, &native.personal_workspace_id,
                                COMPONENT_LLM_WORKBENCH_PACKAGE_ID, &[feature])?);
                    }
                }
                identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
                session.require_current()?;
                if let Some(source) = &instance_source {
                    let task = source.admit_task(&scope, &session, loan_id)?;
                    if holdings.owner_handoff.is_some() {
                        match task.admit_handoff(loan_id) {
                            Ok(handoff) => holdings.handoff_source = Some(handoff),
                            // No synthetic business settlement: a failed
                            // capture keeps the durable source responsibility.
                            Err(error) => return Err(error),
                        }
                    }
                    holdings.task_source = Some(task);
                }
                Ok(holdings)
            })?;
        session.require_current()?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }).await.map_err(|_| COMPONENT_LLM_WORKBENCH_WORKER_UNAVAILABLE)?
}

#[tauri::command]
pub(crate) async fn component_llm_workbench_private_task_submit(
    app: AppHandle,
    window: WebviewWindow,
    request: CommandEnvelope<ComponentPrivateTaskSubmitCommand>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    validate_private_envelope(
        &request,
        COMPONENT_PRIVATE_TASK_SUBMIT_COMMAND,
        request.payload.contract_version,
        window.label(),
    )?;
    crate::private_tool_runtime::require_worker_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let assets = app.state::<DesktopWorkbenchAssetState>();
        let component_workbench = app.state::<DesktopComponentLlmWorkbenchState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        let private = PrivateComponentTaskInputs {
            app: app.clone(),
            tools: app.state::<DesktopPrivateToolState>().inner().clone(),
            scope,
            loan_id: request.payload.loan_id,
        };
        let original = CommandEnvelope {
            protocol_version: request.protocol_version,
            trace: request.trace,
            command_id: request.command_id,
            command: request.command,
            idempotency: request.idempotency,
            payload: ComponentTaskCommand {
                contract_version: COMPONENT_LLM_WORKBENCH_CONTRACT_VERSION,
                component_id: request.payload.component_id,
                instance_id: request.payload.instance_id,
                request: request.payload.request,
            },
        };
        component_llm_workbench_task_submit_with_private_blocking(
            &identity,
            &components,
            &workbench,
            &assets,
            &component_workbench,
            original,
            Some(private),
        )
    })
    .await
    .map_err(|_| COMPONENT_LLM_WORKBENCH_WORKER_UNAVAILABLE)?
}

fn validate_private_envelope<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
    version: u16,
    window_label: &str,
) -> Result<(), &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command || version != 1 {
        return Err("llm.workbench.private_tool.invalid_request");
    }
    if window_label != "main" {
        return Err("llm.workbench.private_tool.owner_window_required");
    }
    Ok(())
}

fn component_llm_workbench_task_submit_blocking(
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    workbench: &DesktopLlmWorkbenchState,
    assets: &DesktopWorkbenchAssetState,
    component_workbench: &DesktopComponentLlmWorkbenchState,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTaskSubmitRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    component_llm_workbench_task_submit_with_private_blocking(
        identity,
        components,
        workbench,
        assets,
        component_workbench,
        request,
        None,
    )
}

fn component_llm_workbench_task_submit_with_private_blocking(
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    workbench: &DesktopLlmWorkbenchState,
    assets: &DesktopWorkbenchAssetState,
    component_workbench: &DesktopComponentLlmWorkbenchState,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTaskSubmitRequest>>,
    private: Option<PrivateComponentTaskInputs>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    validate_request(
        &request,
        if private.is_some() {
            COMPONENT_PRIVATE_TASK_SUBMIT_COMMAND
        } else {
            COMPONENT_LLM_WORKBENCH_TASK_SUBMIT_COMMAND
        },
    )?;
    if let Some(private) = &private {
        identity.with_current_interconnect_scope(&private.scope, |_| Ok(()))?;
    }
    let native = match &private {
        Some(private) => private.scope.native.clone(),
        None => identity
            .authenticated_native_identity_context()?
            .ok_or("identity.authentication_required")?,
    };
    let person_id = native.owner_person_id;
    let workspace_id = native.personal_workspace_id;
    let response_trace = child_trace(&request.trace)?;
    let component_id = request.payload.component_id.clone();
    let instance_id = request.payload.instance_id.clone();
    if private.is_none() {
        if let Some(result) = component_workbench.task_sources.try_submit(
            identity,
            components,
            workbench,
            assets,
            component_workbench,
            &request.payload,
            &response_trace,
        )? {
            return success_response(response_trace, request.command_id, result);
        }
    }
    let submit = |producer_binding: Option<yichen_contracts::StandardTaskProducerBinding>| {
        let scope =
            AuthorizedWorkbenchCallerScope::component(&person_id, &component_id, &instance_id)?;
        let asset_job = component_asset_job(&request.payload.request.caller_idempotency_key);
        let bindings = &request.payload.request.asset_bindings;
        let standard_assets = resolve_component_assets(assets, &scope, &asset_job, bindings)?;
        let payload = serde_json::json!({
            "schema_version": "2.0",
            "operation": "llm.task.submit",
            "caller_idempotency_key": request.payload.request.caller_idempotency_key,
            "external_task_ref": request.payload.request.external_task_ref,
            "task_port_ref": COMPONENT_TASK_PORT_REF,
            "goal": request.payload.request.goal,
            "acceptance_contract": request.payload.request.acceptance_contract,
            "context": request.payload.request.context,
            "asset_bindings": standard_assets,
            "business_input": request.payload.request.business_input,
        });
        let submission = if let Some(private) = &private {
            identity.with_current_interconnect_scope(&private.scope, |_| Ok(()))?;
            let caller = AuthorizedPrivateToolCaller::component_with_binding(
                &private.scope,
                &component_id,
                &instance_id,
                producer_binding.clone(),
            )?;
            let submission_scope = components.capture_standard_tool_scope_for_loan(
                &component_id,
                &instance_id,
                &person_id,
                &workspace_id,
                COMPONENT_LLM_WORKBENCH_PACKAGE_ID,
                &["llm.task.submit"],
            )?;
            workbench.component_task_request_with_private_tools(
                &private.app,
                &private.tools,
                components,
                &submission_scope,
                &private.scope,
                &caller,
                &private.loan_id,
                &person_id,
                &component_id,
                &instance_id,
                response_trace.clone(),
                payload,
                producer_binding,
            )
        } else {
            workbench.component_task_request_with_binding(
                &person_id,
                &component_id,
                &instance_id,
                COMPONENT_LLM_WORKBENCH_TASK_SUBMIT_COMMAND,
                response_trace.clone(),
                payload,
                producer_binding,
            )
        };
        let response = match submission {
            Ok(response) => response,
            Err(error) => {
                if !bindings.is_empty() {
                    reconcile_uncertain_component_admission(
                        component_workbench,
                        workbench,
                        assets,
                        &scope,
                        &asset_job,
                        &request.payload.request.caller_idempotency_key,
                        &response_trace,
                    );
                }
                return Err(error);
            }
        };
        if bindings.is_empty() {
            return Ok(response);
        }
        if response
            .get("admitted")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
        {
            if submit_proves_known_rejection(
                &response,
                &request.payload.request.caller_idempotency_key,
            ) {
                assets.release_job_inputs(&scope, &asset_job)?;
                return Ok(response);
            }
            reconcile_uncertain_component_admission(
                component_workbench,
                workbench,
                assets,
                &scope,
                &asset_job,
                &request.payload.request.caller_idempotency_key,
                &response_trace,
            );
            return Err("llm.workbench.response_invalid");
        }
        let Some(execution_ref) = response
            .get("execution_ref")
            .and_then(serde_json::Value::as_str)
        else {
            reconcile_uncertain_component_admission(
                component_workbench,
                workbench,
                assets,
                &scope,
                &asset_job,
                &request.payload.request.caller_idempotency_key,
                &response_trace,
            );
            return Err("llm.workbench.response_invalid");
        };
        retain_component_task_assets(
            component_workbench,
            workbench,
            assets,
            &scope,
            &asset_job,
            execution_ref,
            &response_trace,
        )?;
        Ok(response)
    };
    let result = if private.is_some() {
        // A private tool can call back before Task submit returns. Never keep
        // the component read lock while that callback or the manager waits.
        let producer_binding = components.with_authorized_standard_task_scope(
            &component_id,
            &instance_id,
            &person_id,
            &native.native_principal_id,
            &workspace_id,
            request.payload.request.task_type_id.as_deref(),
            Ok,
        )?;
        submit(producer_binding)?
    } else {
        components.with_authorized_standard_task_scope(
            &component_id,
            &instance_id,
            &person_id,
            &native.native_principal_id,
            &workspace_id,
            request.payload.request.task_type_id.as_deref(),
            submit,
        )?
    };
    success_response(response_trace, request.command_id, result)
}

#[tauri::command]
pub(crate) async fn component_llm_workbench_task_get(
    app: AppHandle,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTaskGetRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let assets = app.state::<DesktopWorkbenchAssetState>();
        let component_workbench = app.state::<DesktopComponentLlmWorkbenchState>();
        component_llm_workbench_task_get_blocking(
            &identity,
            &components,
            &workbench,
            &assets,
            &component_workbench,
            request,
        )
    })
    .await
    .map_err(|_| COMPONENT_LLM_WORKBENCH_WORKER_UNAVAILABLE)?
}

fn component_llm_workbench_task_get_blocking(
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    workbench: &DesktopLlmWorkbenchState,
    assets: &DesktopWorkbenchAssetState,
    component_workbench: &DesktopComponentLlmWorkbenchState,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTaskGetRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    validate_request(&request, COMPONENT_LLM_WORKBENCH_TASK_GET_COMMAND)?;
    let person_id = authenticated_person_id(identity)?;
    let response_trace = child_trace(&request.trace)?;
    let result = authorized_call(
        identity,
        components,
        workbench,
        component_workbench,
        &person_id,
        &request.payload.component_id,
        &request.payload.instance_id,
        TASK_GET_SLICE,
        COMPONENT_LLM_WORKBENCH_TASK_GET_COMMAND,
        response_trace.clone(),
        serde_json::json!({
            "schema_version": "2.0",
            "operation": "llm.task.get",
            "execution_ref": request.payload.request.execution_ref,
        }),
    )?;
    release_terminal_assets(component_workbench, assets, &result);
    success_response(response_trace, request.command_id, result)
}

#[tauri::command]
pub(crate) async fn component_llm_workbench_task_list(
    app: AppHandle,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTaskListRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let assets = app.state::<DesktopWorkbenchAssetState>();
        let component_workbench = app.state::<DesktopComponentLlmWorkbenchState>();
        component_llm_workbench_task_list_blocking(
            &identity,
            &components,
            &workbench,
            &assets,
            &component_workbench,
            request,
        )
    })
    .await
    .map_err(|_| COMPONENT_LLM_WORKBENCH_WORKER_UNAVAILABLE)?
}

fn component_llm_workbench_task_list_blocking(
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    workbench: &DesktopLlmWorkbenchState,
    assets: &DesktopWorkbenchAssetState,
    component_workbench: &DesktopComponentLlmWorkbenchState,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTaskListRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    validate_request(&request, COMPONENT_LLM_WORKBENCH_TASK_LIST_COMMAND)?;
    let person_id = authenticated_person_id(identity)?;
    let response_trace = child_trace(&request.trace)?;
    let result = authorized_call(
        identity,
        components,
        workbench,
        component_workbench,
        &person_id,
        &request.payload.component_id,
        &request.payload.instance_id,
        TASK_LIST_SLICE,
        COMPONENT_LLM_WORKBENCH_TASK_LIST_COMMAND,
        response_trace.clone(),
        serde_json::json!({
            "schema_version": "2.0",
            "operation": "llm.task.list",
            "lifecycle_states": request.payload.request.lifecycle_states,
            "terminal_dispositions": request.payload.request.terminal_dispositions,
            "limit": request.payload.request.limit,
            "cursor": request.payload.request.cursor,
        }),
    )?;
    release_terminal_assets(component_workbench, assets, &result);
    success_response(response_trace, request.command_id, result)
}

#[tauri::command]
pub(crate) async fn component_llm_workbench_task_cancel(
    app: AppHandle,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTaskCancelRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let assets = app.state::<DesktopWorkbenchAssetState>();
        let component_workbench = app.state::<DesktopComponentLlmWorkbenchState>();
        component_llm_workbench_task_cancel_blocking(
            &identity,
            &components,
            &workbench,
            &assets,
            &component_workbench,
            request,
        )
    })
    .await
    .map_err(|_| COMPONENT_LLM_WORKBENCH_WORKER_UNAVAILABLE)?
}

fn component_llm_workbench_task_cancel_blocking(
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    workbench: &DesktopLlmWorkbenchState,
    assets: &DesktopWorkbenchAssetState,
    component_workbench: &DesktopComponentLlmWorkbenchState,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTaskCancelRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    validate_request(&request, COMPONENT_LLM_WORKBENCH_TASK_CANCEL_COMMAND)?;
    let person_id = authenticated_person_id(identity)?;
    let response_trace = child_trace(&request.trace)?;
    let result = authorized_call(
        identity,
        components,
        workbench,
        component_workbench,
        &person_id,
        &request.payload.component_id,
        &request.payload.instance_id,
        TASK_CANCEL_SLICE,
        COMPONENT_LLM_WORKBENCH_TASK_CANCEL_COMMAND,
        response_trace.clone(),
        serde_json::json!({
            "schema_version": "2.0",
            "operation": "llm.task.cancel",
            "caller_idempotency_key": request.payload.request.caller_idempotency_key,
            "execution_ref": request.payload.request.execution_ref,
            "reason": request.payload.request.reason,
        }),
    )?;
    release_terminal_assets(component_workbench, assets, &result);
    success_response(response_trace, request.command_id, result)
}

#[tauri::command]
pub(crate) async fn component_llm_workbench_terminal_report_pull(
    app: AppHandle,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTerminalReportPullRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let assets = app.state::<DesktopWorkbenchAssetState>();
        let component_workbench = app.state::<DesktopComponentLlmWorkbenchState>();
        let observation_scope = identity.authenticated_interconnect_scope().ok().flatten();
        let component_id = request.payload.component_id.clone();
        let instance_id = request.payload.instance_id.clone();
        let task = terminal_report_pull_task(&request.payload.request);
        let result = component_llm_workbench_terminal_report_pull_blocking(
            &identity,
            &components,
            &workbench,
            &assets,
            &component_workbench,
            request,
        );
        if let (Some(scope), Ok(response)) = (observation_scope, &result) {
            if identity
                .with_current_interconnect_scope(&scope, |_| Ok(()))
                .is_ok()
            {
                if let yichen_contracts::CommandOutcome::Succeeded { data } = &response.outcome {
                    app.state::<DesktopPrivateToolState>()
                        .observe_component_task_result(
                            &scope,
                            &component_id,
                            &instance_id,
                            &task,
                            data,
                        );
                }
            }
        }
        result
    })
    .await
    .map_err(|_| COMPONENT_LLM_WORKBENCH_WORKER_UNAVAILABLE)?
}

fn component_llm_workbench_terminal_report_pull_blocking(
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    workbench: &DesktopLlmWorkbenchState,
    assets: &DesktopWorkbenchAssetState,
    component_workbench: &DesktopComponentLlmWorkbenchState,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTerminalReportPullRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    validate_request(
        &request,
        COMPONENT_LLM_WORKBENCH_TERMINAL_REPORT_PULL_COMMAND,
    )?;
    let person_id = authenticated_person_id(identity)?;
    let response_trace = child_trace(&request.trace)?;
    let result = authorized_call(
        identity,
        components,
        workbench,
        component_workbench,
        &person_id,
        &request.payload.component_id,
        &request.payload.instance_id,
        TERMINAL_REPORT_PULL_SLICE,
        TERMINAL_REPORT_PULL_OPERATION,
        response_trace.clone(),
        terminal_report_pull_task(&request.payload.request),
    )?;
    release_terminal_assets(component_workbench, assets, &result);
    success_response(response_trace, request.command_id, result)
}

#[tauri::command]
pub(crate) async fn component_llm_workbench_terminal_report_ack(
    app: AppHandle,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTerminalReportAckRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let component_workbench = app.state::<DesktopComponentLlmWorkbenchState>();
        let observation_scope = identity.authenticated_interconnect_scope().ok().flatten();
        let component_id = request.payload.component_id.clone();
        let instance_id = request.payload.instance_id.clone();
        let task = serde_json::json!({"schema_version":"2.0","operation":"llm.task.terminal-report.ack",
            "caller_idempotency_key":request.payload.request.caller_idempotency_key,
            "report_ref":request.payload.request.report_ref,"disposition":request.payload.request.disposition,
            "reason":request.payload.request.reason});
        let result = component_llm_workbench_terminal_report_ack_blocking(
            &identity,
            &components,
            &workbench,
            &component_workbench,
            request,
        );
        if let (Some(scope), Ok(response)) = (observation_scope, &result) {
            if identity.with_current_interconnect_scope(&scope, |_| Ok(())).is_ok() {
                if let yichen_contracts::CommandOutcome::Succeeded { data } = &response.outcome {
                    app.state::<DesktopPrivateToolState>().observe_component_task_result(
                        &scope, &component_id, &instance_id, &task, data);
                }
            }
        }
        result
    })
    .await
    .map_err(|_| COMPONENT_LLM_WORKBENCH_WORKER_UNAVAILABLE)?
}

fn component_llm_workbench_terminal_report_ack_blocking(
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    workbench: &DesktopLlmWorkbenchState,
    component_workbench: &DesktopComponentLlmWorkbenchState,
    request: CommandEnvelope<ComponentTaskCommand<ComponentTerminalReportAckRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    validate_request(
        &request,
        COMPONENT_LLM_WORKBENCH_TERMINAL_REPORT_ACK_COMMAND,
    )?;
    let person_id = authenticated_person_id(identity)?;
    let response_trace = child_trace(&request.trace)?;
    let result = authorized_call(
        identity,
        components,
        workbench,
        component_workbench,
        &person_id,
        &request.payload.component_id,
        &request.payload.instance_id,
        TERMINAL_REPORT_ACK_SLICE,
        TERMINAL_REPORT_ACK_OPERATION,
        response_trace.clone(),
        serde_json::json!({
            "schema_version": "2.0",
            "operation": "llm.task.terminal-report.ack",
            "caller_idempotency_key": request.payload.request.caller_idempotency_key,
            "report_ref": request.payload.request.report_ref,
            "disposition": request.payload.request.disposition,
            "reason": request.payload.request.reason,
        }),
    )?;
    success_response(response_trace, request.command_id, result)
}

#[tauri::command]
pub(crate) async fn component_llm_workbench_delivered_image_read(
    app: AppHandle,
    window: WebviewWindow,
    request: CommandEnvelope<ComponentTaskCommand<ComponentDeliveredImageRequest>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    validate_request(&request, COMPONENT_DELIVERED_IMAGE_COMMAND)?;
    if window.label() != "main" {
        return Err("component_image.local_host_required");
    }
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let private = app.state::<DesktopPrivateToolState>();
        let component_workbench = app.state::<DesktopComponentLlmWorkbenchState>();
        let trace = child_trace(&request.trace)?;
        let task = serde_json::json!({"operation": COMPONENT_DELIVERED_IMAGE_OPERATION,
            "execution_ref": request.payload.request.execution_ref,
            "artifact_ref": request.payload.request.artifact_ref});
        let result = if let Some(result) = private.try_read_component_delivered_image(
            &identity, &components, &workbench, window.label(),
            &request.payload.component_id, &request.payload.instance_id, &trace, &task,
        )? {
            result
        } else {
            component_workbench.task_sources.try_call(&identity, &components, &workbench,
                &request.payload.component_id, &request.payload.instance_id,
                TERMINAL_REPORT_PULL_SLICE, COMPONENT_DELIVERED_IMAGE_OPERATION,
                &trace, &task)?.ok_or("component_image.original_task_unavailable")?
        };
        success_response(trace, request.command_id, result)
    }).await.map_err(|_| COMPONENT_LLM_WORKBENCH_WORKER_UNAVAILABLE)?
}

#[allow(clippy::too_many_arguments)]
fn authorized_call(
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    workbench: &DesktopLlmWorkbenchState,
    component_workbench: &DesktopComponentLlmWorkbenchState,
    person_id: &str,
    component_id: &str,
    instance_id: &str,
    feature_slice: &str,
    operation: &str,
    trace: TraceContext,
    task: serde_json::Value,
) -> Result<serde_json::Value, &'static str> {
    if let Some(result) = component_workbench.task_sources.try_call(
        identity,
        components,
        workbench,
        component_id,
        instance_id,
        feature_slice,
        operation,
        &trace,
        &task,
    )? {
        return Ok(result);
    }
    components.with_authorized_standard_tool_scope(
        component_id,
        instance_id,
        person_id,
        COMPONENT_LLM_WORKBENCH_PACKAGE_ID,
        &[feature_slice],
        || {
            workbench.component_task_request(
                person_id,
                component_id,
                instance_id,
                operation,
                trace,
                task,
            )
        },
    )
}

fn resolve_component_assets(
    assets: &DesktopWorkbenchAssetState,
    owner: &AuthorizedWorkbenchCallerScope,
    job: &LlmToolboxJobRef,
    bindings: &[LlmToolboxAssetBinding],
) -> Result<Vec<StandardAssetBinding>, &'static str> {
    assets.resolve_run_asset_bindings(owner, job, bindings)?;
    Ok(component_asset_metadata(bindings))
}

fn component_asset_metadata(bindings: &[LlmToolboxAssetBinding]) -> Vec<StandardAssetBinding> {
    bindings
        .iter()
        .map(|binding| StandardAssetBinding {
            asset_ref: format!("asset:{}", binding.handle.handle_id),
            sha256: binding.handle.sha256.clone(),
            media_type: binding.handle.mime_type.clone(),
            size_bytes: binding.handle.size_bytes,
        })
        .collect()
}

#[derive(Serialize)]
struct StandardAssetBinding {
    asset_ref: String,
    sha256: String,
    media_type: String,
    size_bytes: u64,
}

fn component_asset_job(caller_idempotency_key: &str) -> LlmToolboxJobRef {
    let mut digest = Sha256::new();
    digest.update(b"yichen.component.workbench-task-assets.v2\0");
    digest.update(caller_idempotency_key.as_bytes());
    LlmToolboxJobRef {
        job_id: format!("component-task-{}", hex::encode(digest.finalize())),
        step_id: "task-inputs".to_owned(),
    }
}

fn submit_proves_known_rejection(response: &serde_json::Value, expected_key: &str) -> bool {
    submit_proves_known_rejection_for_port(response, expected_key, COMPONENT_TASK_PORT_REF)
}

fn submit_proves_known_rejection_for_port(
    response: &serde_json::Value,
    expected_key: &str,
    expected_port: &str,
) -> bool {
    response
        .get("schema_version")
        .and_then(serde_json::Value::as_str)
        == Some("2.0")
        && response
            .get("operation")
            .and_then(serde_json::Value::as_str)
            == Some("llm.task.submit.result")
        && response
            .get("caller_idempotency_key")
            .and_then(serde_json::Value::as_str)
            == Some(expected_key)
        && response
            .get("task_port_ref")
            .and_then(serde_json::Value::as_str)
            == Some(expected_port)
        && response
            .get("admitted")
            .and_then(serde_json::Value::as_bool)
            == Some(false)
        && response
            .get("disposition")
            .and_then(serde_json::Value::as_str)
            == Some("agent_name_pool_exhausted")
        && response
            .get("retryable")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        && response
            .get("retry_after_unix_ms")
            .and_then(serde_json::Value::as_u64)
            .is_some()
        && ["execution_ref", "lifecycle_state", "display"]
            .iter()
            .all(|field| response.get(field) == Some(&serde_json::Value::Null))
        && response
            .pointer("/error/code")
            .and_then(serde_json::Value::as_str)
            == Some("agent_name_pool_exhausted")
}

fn admission_proves_no_worker(status: &serde_json::Value, expected_key: &str) -> bool {
    admission_proves_no_worker_for_port(status, expected_key, COMPONENT_TASK_PORT_REF)
}

fn admission_proves_no_worker_for_port(
    status: &serde_json::Value,
    expected_key: &str,
    expected_port: &str,
) -> bool {
    status
        .get("schema_version")
        .and_then(serde_json::Value::as_str)
        == Some("2.0")
        && status.get("operation").and_then(serde_json::Value::as_str)
            == Some("llm.task.admission-status.result")
        && status
            .get("caller_idempotency_key")
            .and_then(serde_json::Value::as_str)
            == Some(expected_key)
        && status
            .get("task_port_ref")
            .and_then(serde_json::Value::as_str)
            == Some(expected_port)
        && status
            .get("execution_ref")
            .and_then(serde_json::Value::as_str)
            .is_some_and(valid_original_task_ref)
        && status.get("state").and_then(serde_json::Value::as_str) == Some("unavailable")
        && status
            .get("dispatch_phase")
            .and_then(serde_json::Value::as_str)
            == Some("not_attempted")
        && status
            .get("worker_submitted")
            .and_then(serde_json::Value::as_bool)
            == Some(false)
}

fn valid_original_task_ref(value: &str) -> bool {
    value.strip_prefix("task:").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn reconcile_uncertain_component_admission(
    state: &DesktopComponentLlmWorkbenchState,
    workbench: &DesktopLlmWorkbenchState,
    assets: &DesktopWorkbenchAssetState,
    owner: &AuthorizedWorkbenchCallerScope,
    job: &LlmToolboxJobRef,
    caller_key: &str,
    trace: &TraceContext,
) {
    let status = workbench.component_task_request(
        owner.actor_id(),
        owner.caller_id(),
        owner.instance_scope(),
        ADMISSION_STATUS_OPERATION,
        trace.clone(),
        serde_json::json!({
            "schema_version": "2.0", "operation": "llm.task.admission-status",
            "task_port_ref": COMPONENT_TASK_PORT_REF, "caller_idempotency_key": caller_key,
        }),
    );
    let Ok(status) = status else {
        return;
    };
    if admission_proves_no_worker(&status, caller_key) {
        let _ = assets.release_job_inputs(owner, job);
    } else if status
        .get("caller_idempotency_key")
        .and_then(serde_json::Value::as_str)
        == Some(caller_key)
        && status
            .get("task_port_ref")
            .and_then(serde_json::Value::as_str)
            == Some(COMPONENT_TASK_PORT_REF)
    {
        if let Some(execution_ref) = status
            .get("execution_ref")
            .and_then(serde_json::Value::as_str)
        {
            let _ = retain_component_task_assets(
                state,
                workbench,
                assets,
                owner,
                job,
                execution_ref,
                trace,
            );
        }
    }
}

fn retain_component_task_assets(
    state: &DesktopComponentLlmWorkbenchState,
    workbench: &DesktopLlmWorkbenchState,
    assets: &DesktopWorkbenchAssetState,
    owner: &AuthorizedWorkbenchCallerScope,
    job: &LlmToolboxJobRef,
    execution_ref: &str,
    trace: &TraceContext,
) -> Result<(), &'static str> {
    if !valid_original_task_ref(execution_ref) {
        return Err("llm.workbench.response_invalid");
    }
    state.register(
        execution_ref,
        ComponentTaskAssetLease {
            owner: owner.clone(),
            job: job.clone(),
            remote: None,
        },
    )?;
    start_terminal_reconciler(
        state.clone(),
        workbench.runtime_bridge(),
        assets.clone(),
        owner.clone(),
        job.clone(),
        execution_ref.to_owned(),
        trace.clone(),
        None,
    )
}

fn start_terminal_reconciler(
    state: DesktopComponentLlmWorkbenchState,
    runtime: DesktopLlmWorkbenchRuntimeBridge,
    assets: DesktopWorkbenchAssetState,
    owner: AuthorizedWorkbenchCallerScope,
    job: LlmToolboxJobRef,
    execution_ref: String,
    trace: TraceContext,
    remote_scope: Option<crate::remote_component_task_scope::PreparedRemoteComponentTaskScope>,
) -> Result<(), &'static str> {
    let Some(stop) = assets.begin_terminal_reconciliation(&owner, &job)? else {
        return Ok(());
    };
    std::mem::drop(tauri::async_runtime::spawn(async move {
        let mut delay_ms = TERMINAL_RECONCILE_POLL_MS;
        loop {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            if stop.load(Ordering::Acquire) {
                break;
            }
            let poll_runtime = runtime.clone();
            let person_id = owner.actor_id().to_owned();
            let component_id = owner.caller_id().to_owned();
            let instance_id = owner.instance_scope().to_owned();
            let poll_execution_ref = execution_ref.clone();
            let poll_trace = trace.clone();
            let poll_remote = remote_scope.clone();
            let observation = tauri::async_runtime::spawn_blocking(move || {
                if let Some(scope) = poll_remote {
                    return poll_runtime.remote_component_task_status_request(
                        &scope,
                        poll_trace,
                        &poll_execution_ref,
                    );
                }
                poll_runtime.component_task_status_request(
                    &person_id,
                    &component_id,
                    &instance_id,
                    COMPONENT_LLM_WORKBENCH_TASK_GET_COMMAND,
                    poll_trace,
                    serde_json::json!({
                        "schema_version": "2.0",
                        "operation": "llm.task.get",
                        "execution_ref": poll_execution_ref,
                    }),
                )
            })
            .await;
            let result = match observation {
                Ok(result) => result,
                Err(_) => {
                    delay_ms = next_reconcile_backoff(delay_ms);
                    continue;
                }
            };
            let terminal = result.as_ref().is_ok_and(task_get_is_terminal);
            if terminal {
                match state.release(&execution_ref, &assets) {
                    Ok(()) => break,
                    Err(_) => delay_ms = next_reconcile_backoff(delay_ms),
                }
            } else if result.is_ok() {
                delay_ms = TERMINAL_RECONCILE_POLL_MS;
            } else {
                delay_ms = next_reconcile_backoff(delay_ms);
            }
        }
        assets.finish_terminal_reconciliation(&owner, &job, &stop);
    }));
    Ok(())
}

fn task_get_is_terminal(value: &serde_json::Value) -> bool {
    value
        .get("task")
        .and_then(|task| task.get("lifecycle_state"))
        .and_then(serde_json::Value::as_str)
        == Some("terminal")
}

fn release_terminal_assets(
    state: &DesktopComponentLlmWorkbenchState,
    assets: &DesktopWorkbenchAssetState,
    response: &serde_json::Value,
) {
    for execution_ref in terminal_execution_refs(response) {
        let _ = state.release(execution_ref, assets);
    }
}

fn terminal_execution_refs(response: &serde_json::Value) -> Vec<&str> {
    let operation = response
        .get("operation")
        .and_then(serde_json::Value::as_str);
    let mut refs = Vec::new();
    match operation {
        Some("llm.task.get.result") if task_get_is_terminal(response) => {
            if let Some(execution_ref) = response
                .get("execution_ref")
                .and_then(serde_json::Value::as_str)
            {
                refs.push(execution_ref);
            }
        }
        Some("llm.task.list.result") => {
            if let Some(tasks) = response.get("tasks").and_then(serde_json::Value::as_array) {
                refs.extend(tasks.iter().filter_map(|task| {
                    (task
                        .get("lifecycle_state")
                        .and_then(serde_json::Value::as_str)
                        == Some("terminal"))
                    .then(|| {
                        task.get("execution_ref")
                            .and_then(serde_json::Value::as_str)
                    })
                    .flatten()
                }));
            }
        }
        Some("llm.task.cancel.result") => {
            let terminal = response
                .get("lifecycle_state")
                .and_then(serde_json::Value::as_str)
                == Some("terminal");
            if terminal
                && let Some(execution_ref) = response
                    .get("execution_ref")
                    .and_then(serde_json::Value::as_str)
            {
                refs.push(execution_ref);
            }
        }
        Some("llm.task.terminal-report.pull.result") => {
            if let Some(reports) = response
                .get("reports")
                .and_then(serde_json::Value::as_array)
            {
                refs.extend(reports.iter().filter_map(|report| {
                    report
                        .get("execution_ref")
                        .and_then(serde_json::Value::as_str)
                }));
            }
        }
        _ => {}
    }
    refs
}

fn next_reconcile_backoff(current_ms: u64) -> u64 {
    current_ms.saturating_mul(2).clamp(
        TERMINAL_RECONCILE_POLL_MS,
        TERMINAL_RECONCILE_MAX_BACKOFF_MS,
    )
}

fn empty_object() -> serde_json::Value {
    serde_json::json!({})
}

fn default_task_list_limit() -> u64 {
    50
}

fn default_terminal_report_limit() -> u64 {
    50
}

fn terminal_report_pull_task(request: &ComponentTerminalReportPullRequest) -> serde_json::Value {
    serde_json::json!({
        "schema_version": "2.0",
        "operation": "llm.task.terminal-report.pull",
        "execution_ref": request.execution_ref,
        "limit": request.limit,
    })
}

fn child_trace(trace: &TraceContext) -> Result<TraceContext, &'static str> {
    trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn validate_request<T>(
    request: &CommandEnvelope<ComponentTaskCommand<T>>,
    expected_command: &str,
) -> Result<(), &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    if request.payload.contract_version != COMPONENT_LLM_WORKBENCH_CONTRACT_VERSION {
        return Err("component.llm_workbench_contract_unsupported");
    }
    Ok(())
}

fn authenticated_person_id(identity: &DesktopIdentityState) -> Result<String, &'static str> {
    identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")
}

fn success_response(
    response_trace: TraceContext,
    command_id: String,
    result: serde_json::Value,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    CommandResponseEnvelope::succeeded(response_trace, command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_image_request_has_no_path_url_owner_or_operation_selector() {
        let value = serde_json::json!({"execution_ref":format!("task:{}", "a".repeat(64)),
            "artifact_ref":format!("artifact:{}", "b".repeat(64))});
        assert!(serde_json::from_value::<ComponentDeliveredImageRequest>(value.clone()).is_ok());
        for field in ["path", "url", "owner", "workspace_id", "operation", "loan_id"] {
            let mut forged = value.clone();
            forged[field] = serde_json::json!("not-authority");
            assert!(serde_json::from_value::<ComponentDeliveredImageRequest>(forged).is_err());
        }
    }

    #[test]
    fn private_docking_wrappers_keep_the_original_submit_dto_and_native_main_boundary() {
        let task = serde_json::json!({"caller_idempotency_key": "caller-submit-1",
            "goal": "Use caller tools", "acceptance_contract": {"summary": "Keep caller ownership"}});
        let original: ComponentTaskSubmitRequest =
            serde_json::from_value(task.clone()).expect("old DTO");
        assert_eq!(original.caller_idempotency_key, "caller-submit-1");
        let mut forged = task.clone();
        forged["tool_loan"] = serde_json::json!({"loan_id": "loan-a"});
        assert!(serde_json::from_value::<ComponentTaskSubmitRequest>(forged).is_err());
        let command: ComponentPrivateTaskSubmitCommand = serde_json::from_value(serde_json::json!({
            "contract_version": 1, "component_id": "component.test", "instance_id": "instance-a",
            "loan_id": "loan-a", "request": task,
        })).expect("private outer wrapper only");
        let envelope = CommandEnvelope::new(
            crate::ipc::fresh_trace().expect("trace"),
            "private-submit-1",
            COMPONENT_PRIVATE_TASK_SUBMIT_COMMAND,
            command,
        )
        .expect("private envelope");
        assert!(
            validate_private_envelope(&envelope, COMPONENT_PRIVATE_TASK_SUBMIT_COMMAND, 1, "main")
                .is_ok()
        );
        assert!(
            validate_private_envelope(
                &envelope,
                COMPONENT_PRIVATE_TASK_SUBMIT_COMMAND,
                1,
                "component"
            )
            .is_err()
        );
        assert!(
            validate_private_envelope(&envelope, COMPONENT_PRIVATE_TASK_SUBMIT_COMMAND, 2, "main")
                .is_err()
        );
        assert!(
            validate_private_envelope(
                &envelope,
                COMPONENT_PRIVATE_TOOLS_PREPARE_COMMAND,
                1,
                "main"
            )
            .is_err()
        );
    }

    #[test]
    fn component_task_commands_validate_at_the_desktop_envelope_boundary() {
        for command in [
            COMPONENT_LLM_WORKBENCH_TASK_SUBMIT_COMMAND,
            COMPONENT_LLM_WORKBENCH_TASK_GET_COMMAND,
            COMPONENT_LLM_WORKBENCH_TASK_LIST_COMMAND,
            COMPONENT_LLM_WORKBENCH_TASK_CANCEL_COMMAND,
            COMPONENT_LLM_WORKBENCH_TERMINAL_REPORT_PULL_COMMAND,
            COMPONENT_LLM_WORKBENCH_TERMINAL_REPORT_ACK_COMMAND,
        ] {
            let trace = TraceContext::root("1".repeat(32), "2".repeat(16)).expect("trace");
            let request = CommandEnvelope::new(
                trace,
                "command-test",
                command,
                ComponentTaskCommand {
                    contract_version: COMPONENT_LLM_WORKBENCH_CONTRACT_VERSION,
                    component_id: "yichen.inspiration_generator".to_owned(),
                    instance_id: "instance-test".to_owned(),
                    request: (),
                },
            )
            .expect("public command must satisfy the shared namespace grammar");
            assert_eq!(validate_request(&request, command), Ok(()));
        }
        assert_eq!(
            TERMINAL_REPORT_PULL_OPERATION,
            "component.llm_workbench.task.terminal-report.pull"
        );
        assert_eq!(
            TERMINAL_REPORT_ACK_OPERATION,
            "component.llm_workbench.task.terminal-report.ack"
        );
    }

    #[test]
    fn asset_job_is_stable_without_exposing_the_caller_key() {
        let first = component_asset_job("note-task-42");
        let second = component_asset_job("note-task-42");
        assert_eq!(first, second);
        assert!(!first.job_id.contains("note-task-42"));
    }

    #[test]
    fn terminal_detection_covers_success_failure_block_and_cancel() {
        for disposition in ["completed", "failed", "blocked", "cancelled"] {
            let response = serde_json::json!({
                "operation": "llm.task.get.result",
                "disposition": "final",
                "execution_ref": "task:abc",
                "task": {
                    "lifecycle_state": "terminal",
                    "terminal_disposition": disposition,
                },
            });
            assert!(task_get_is_terminal(&response));
        }
    }

    #[test]
    fn every_terminal_observation_can_release_without_report_ack() {
        let execution_ref = "task:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let cases = [
            serde_json::json!({
                "operation": "llm.task.get.result",
                "execution_ref": execution_ref,
                "disposition": "final",
                "task": { "lifecycle_state": "terminal" },
            }),
            serde_json::json!({
                "operation": "llm.task.list.result",
                "tasks": [{
                    "execution_ref": execution_ref,
                    "lifecycle_state": "terminal",
                }],
            }),
            serde_json::json!({
                "operation": "llm.task.cancel.result",
                "execution_ref": execution_ref,
                "disposition": "already_terminal",
                "lifecycle_state": "terminal",
            }),
            serde_json::json!({
                "operation": "llm.task.terminal-report.pull.result",
                "reports": [{ "execution_ref": execution_ref }],
            }),
        ];
        for response in &cases {
            assert_eq!(terminal_execution_refs(response), vec![execution_ref]);
        }
    }

    #[test]
    fn missing_task_and_unknown_admission_are_not_terminal_asset_release_evidence() {
        for operation in ["llm.task.get.result", "llm.task.cancel.result"] {
            let response = serde_json::json!({ "operation": operation,
                "execution_ref": "task:original", "disposition": "not_found", "task": null });
            assert!(!task_get_is_terminal(&response));
            assert!(terminal_execution_refs(&response).is_empty());
        }
        for state in ["not_found", "historical", "unknown", "current"] {
            assert!(!admission_proves_no_worker(
                &serde_json::json!({
                    "schema_version": "2.0", "operation": "llm.task.admission-status.result",
                    "caller_idempotency_key": "original", "task_port_ref": COMPONENT_TASK_PORT_REF,
                    "execution_ref": format!("task:{}", "a".repeat(64)),
                    "state": state, "worker_submitted": false,
                    "dispatch_phase": "not_attempted",
                }),
                "original"
            ));
        }
        for worker_submitted in [serde_json::Value::Null, serde_json::json!(true)] {
            assert!(!admission_proves_no_worker(
                &serde_json::json!({
                    "schema_version": "2.0", "operation": "llm.task.admission-status.result",
                    "caller_idempotency_key": "original", "task_port_ref": COMPONENT_TASK_PORT_REF,
                    "execution_ref": format!("task:{}", "a".repeat(64)),
                    "state": "unavailable", "worker_submitted": worker_submitted,
                    "dispatch_phase": "not_attempted",
                }),
                "original"
            ));
        }
        assert!(admission_proves_no_worker(
            &serde_json::json!({
                "schema_version": "2.0", "operation": "llm.task.admission-status.result",
                "caller_idempotency_key": "original", "task_port_ref": COMPONENT_TASK_PORT_REF,
                "execution_ref": format!("task:{}", "a".repeat(64)),
                "state": "unavailable", "worker_submitted": false,
                "dispatch_phase": "not_attempted",
            }),
            "original"
        ));
        assert!(!admission_proves_no_worker(
            &serde_json::json!({
                "schema_version": "2.0", "operation": "llm.task.admission-status.result",
                "caller_idempotency_key": "original", "task_port_ref": COMPONENT_TASK_PORT_REF,
                "execution_ref": format!("task:{}", "a".repeat(64)),
                "state": "unavailable", "worker_submitted": false, "dispatch_phase": "attempted",
            }),
            "original"
        ));
        assert!(!admission_proves_no_worker(
            &serde_json::json!({
                "schema_version": "2.0", "operation": "llm.task.admission-status.result",
                "caller_idempotency_key": "other", "task_port_ref": COMPONENT_TASK_PORT_REF,
                "execution_ref": format!("task:{}", "a".repeat(64)),
                "state": "unavailable", "worker_submitted": false, "dispatch_phase": "not_attempted",
            }),
            "original"
        ));
    }

    #[test]
    fn malformed_submit_success_is_not_a_known_rejection_or_asset_release_proof() {
        let rejection = serde_json::json!({
            "schema_version": "2.0", "operation": "llm.task.submit.result",
            "caller_idempotency_key": "original", "task_port_ref": COMPONENT_TASK_PORT_REF,
            "disposition": "agent_name_pool_exhausted", "admitted": false, "retryable": true,
            "retry_after_unix_ms": 123, "execution_ref": null, "lifecycle_state": null,
            "display": null, "error": { "code": "agent_name_pool_exhausted" },
        });
        assert!(submit_proves_known_rejection(&rejection, "original"));
        assert!(!submit_proves_known_rejection(&rejection, "other"));
        for field in [
            "schema_version",
            "operation",
            "admitted",
            "execution_ref",
            "disposition",
        ] {
            let mut malformed = rejection.clone();
            malformed.as_object_mut().expect("object").remove(field);
            assert!(!submit_proves_known_rejection(&malformed, "original"));
        }
        for (field, value) in [
            ("execution_ref", serde_json::json!("task:accepted")),
            ("disposition", serde_json::json!("unknown")),
            ("admitted", serde_json::json!(true)),
        ] {
            let mut unknown = rejection.clone();
            unknown[field] = value;
            assert!(!submit_proves_known_rejection(&unknown, "original"));
        }
    }

    #[test]
    fn component_submit_rejects_untrusted_task_file_metadata() {
        let value = serde_json::json!({
            "caller_idempotency_key": "submit-1",
            "goal": "Complete the task.",
            "acceptance_contract": {
                "summary": "Done",
                "criteria": ["Done"],
            },
            "task_files": [{
                "file_ref": "forged:file",
                "sha256": "0".repeat(64),
                "media_type": "text/plain",
                "size_bytes": 1,
                "display_name": "forged.txt",
            }],
        });
        assert!(serde_json::from_value::<ComponentTaskSubmitRequest>(value).is_err());
    }

    #[test]
    fn terminal_report_pull_injects_the_requested_execution_filter() {
        let execution_ref = "task:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let request =
            serde_json::from_value::<ComponentTerminalReportPullRequest>(serde_json::json!({
                "execution_ref": execution_ref,
                "limit": 1,
            }))
            .expect("component terminal report request");
        assert_eq!(
            terminal_report_pull_task(&request),
            serde_json::json!({
                "schema_version": "2.0",
                "operation": "llm.task.terminal-report.pull",
                "execution_ref": execution_ref,
                "limit": 1,
            })
        );
    }
}
