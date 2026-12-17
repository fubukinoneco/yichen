//! YiChen gateway tools that expose the LLM workbench standard ports to Beichen.
//!
//! The workbench sidecar remains the only executor. Beichen exposes one V2
//! complete-task submission facade and a local-ID cancellation facade, plus
//! the host file-asset ingress and registry quick commands
//! (`yichen.capability_registry.module_commands`).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    ConfirmationRisk, ErrorEnvelope, ErrorSeverity, Retryability, TraceContext,
    YichenToolCallStatus, YichenToolConfirmationPolicy, YichenToolDefinition,
    YichenToolExecutionLimits, YichenToolExecutionMode, YichenToolIdentityKind, YichenToolPackage,
    YichenToolSideEffect, YichenToolWorkspaceScope,
};
use yichen_standard_tools::{LLM_WORKBENCH_PACKAGE_ID, SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID};
use yichen_tool_executor::{
    YichenToolExecutionContext, YichenToolHandler, YichenToolHandlerOutcome,
};

use crate::ai_avatar_control::AiAvatarControlState;
use crate::beichen_workbench_delivery::{DeliveryStore, PreparedSubmission};
use crate::capability_registry::CapabilityRegistryPromptProjection;
use crate::ipc_caller::is_main_renderer;
use crate::llm_workbench::{BeichenTaskCallerScope, DesktopLlmWorkbenchRuntimeBridge};
use crate::workbench_assets::DesktopWorkbenchAssetState;
use crate::workbench_gateway::{AuthorizedWorkbenchCallerScope, ScopedLlmWorkbenchPort};

const READ: YichenToolSideEffect = YichenToolSideEffect::Read;
const WRITE: YichenToolSideEffect = YichenToolSideEffect::Write;

pub const WORKBENCH_TOOL_PACKAGE_ID: &str = LLM_WORKBENCH_PACKAGE_ID;
pub const WORKBENCH_PROVIDER_MODULE: &str = "module.llm_workbench";
pub const CAPABILITY_REGISTRY_TOOL_PACKAGE_ID: &str = "yichen.capability_registry";
pub const CAPABILITY_REGISTRY_PROVIDER_MODULE: &str = "module.capability_registry";

pub(crate) const TASK_SUBMIT_TOOL_ID: &str = "yichen.workbench.task_submit";
pub(crate) const TASK_CANCEL_TOOL_ID: &str = "yichen.workbench.task_cancel";
const MODULE_COMMANDS_TOOL_ID: &str = "yichen.capability_registry.module_commands";
const CURRENT_CAPABILITIES_TOOL_ID: &str = "yichen.capability_registry.current";

const WORKBENCH_TIMEOUT_MS: u32 = 300_000;
const WORKBENCH_RESULT_BYTES: u32 = 1_048_576;
pub(crate) const BEICHEN_TASK_PORT_REF: &str = "port:llm-workbench-beichen-v2";
pub(crate) const BEICHEN_TASK_INSTANCE_ID: &str = "beichen-primary";

pub(crate) fn delegated_task_cancel_request(execution_ref: &str, call_id: &str, reason: &str) -> Value {
    json!({
        "schema_version": "2.0",
        "operation": "llm.task.cancel",
        "caller_idempotency_key": format!("beichen-cancel-{call_id}"),
        "execution_ref": execution_ref,
        "reason": reason,
    })
}

#[derive(Clone)]
pub struct WorkbenchToolService {
    runtime: DesktopLlmWorkbenchRuntimeBridge,
    assets: DesktopWorkbenchAssetState,
    registry_prompt: Arc<Mutex<Option<CapabilityRegistryPromptProjection>>>,
    avatar_control: Arc<Mutex<Option<(Arc<Mutex<Option<AppHandle>>>, AiAvatarControlState)>>>,
    delivery_store_path: Arc<Mutex<Option<PathBuf>>>,
}

impl WorkbenchToolService {
    pub fn new(
        runtime: DesktopLlmWorkbenchRuntimeBridge,
        assets: DesktopWorkbenchAssetState,
    ) -> Self {
        Self {
            runtime,
            assets,
            registry_prompt: Arc::new(Mutex::new(None)),
            avatar_control: Arc::new(Mutex::new(None)),
            delivery_store_path: Arc::new(Mutex::new(None)),
        }
    }

    pub(crate) fn set_delivery_store(&self, path: PathBuf) -> Result<(), &'static str> {
        let mut current = self
            .delivery_store_path
            .lock()
            .map_err(|_| "beichen.workbench.delivery_storage_unavailable")?;
        *current = Some(path);
        Ok(())
    }

    pub fn set_registry_prompt(
        &self,
        projection: CapabilityRegistryPromptProjection,
    ) -> Result<(), &'static str> {
        *self
            .registry_prompt
            .lock()
            .map_err(|_| "yichen.workbench_state_unavailable")? = Some(projection);
        Ok(())
    }

    pub fn clear_registry_prompt(&self) -> Result<(), &'static str> {
        *self
            .registry_prompt
            .lock()
            .map_err(|_| "yichen.workbench_state_unavailable")? = None;
        Ok(())
    }

    pub(crate) fn set_ai_avatar_control(
        &self,
        app: Arc<Mutex<Option<AppHandle>>>,
        state: AiAvatarControlState,
    ) -> Result<(), &'static str> {
        *self
            .avatar_control
            .lock()
            .map_err(|_| "ai_avatar.control.unavailable")? = Some((app, state));
        Ok(())
    }

    fn avatar_projection(&self, context: &YichenToolExecutionContext) -> Value {
        let binding = self
            .avatar_control
            .lock()
            .ok()
            .and_then(|binding| binding.clone());
        binding
            .and_then(|(app, state)| {
                let app = app.lock().ok()?.clone()?;
                // The projection depends on the renderer, not just its native window.
                app.get_webview("main").filter(is_main_renderer)?;
                let native = app
                    .state::<crate::auth::DesktopIdentityState>()
                    .authenticated_native_identity_context()
                    .ok()
                    .flatten()?;
                if native.owner_person_id != context.actor_id
                    || native.personal_workspace_id != context.workspace_id
                {
                    return None;
                }
                state
                    .projection(&context.actor_id, &context.workspace_id)
                    .ok()
            })
            .unwrap_or(Value::Null)
    }
}

pub fn workbench_tool_package() -> YichenToolPackage {
    let mut tools = vec![
        definition(
            WORKBENCH_TOOL_PACKAGE_ID,
            WORKBENCH_PROVIDER_MODULE,
            TASK_SUBMIT_TOOL_ID,
            "Delegate complete task",
            "Submit one complete goal and acceptance contract to the autonomous LLM Workbench. The Workbench owns planning, agents, tools, review and terminal state.",
            json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["goal", "acceptance_contract"],
            "properties": {
                "goal": {"type": "string", "minLength": 1, "maxLength": 65536},
                "acceptance_contract": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["summary", "criteria"],
                    "properties": {
                        "summary": {"type": "string", "minLength": 1, "maxLength": 8192},
                        "criteria": {"type": "array", "minItems": 1, "maxItems": 256, "items": {"type": "string", "minLength": 1}},
                        "forbidden_outcomes": {"type": "array", "maxItems": 256, "items": {"type": "string", "minLength": 1}},
                        "output_schema_ref": {"type": ["string", "null"], "maxLength": 192}
                    }
                },
                "context": {"type": "object"},
                "task_file_refs": {"type": "array", "maxItems": 16, "items": {"type": "string", "minLength": 1, "maxLength": 512}},
                "asset_refs": {"type": "array", "maxItems": 16, "items": {"type": "string", "minLength": 1, "maxLength": 512}},
                "business_input": {"type": "object"},
                "short_name": {"type": ["string", "null"], "minLength": 1, "maxLength": 10},
                "related_to_hint": {"type": "string", "maxLength": 512, "description": "仅用于提示任务相关对象，不作为路由或授权"},
                "feedback_prompt": {"type": "string", "maxLength": 2048, "description": "用于给自己记录如何处理任务反馈的备注，不授予额外权限。注明是否需要通过主动消息路由通知、通知谁以及目标渠道。用户已要求或你已承诺完成后汇报时，必须记下：收到反馈后先核对结果，再调用 beichen.outbound.list_routes 查询当前已授权路由，并调用 beichen.outbound.send_text 发送；若工具未展开，先发现并读取工具定义。备注本身不会自动发送消息，回调中只输出回复文字也不会送达用户；以发送工具返回状态为准，queued 仅表示已入队，不得声称已送达。"}
            }
            }),
            WRITE,
        ),
        definition(
            WORKBENCH_TOOL_PACKAGE_ID,
            WORKBENCH_PROVIDER_MODULE,
            TASK_CANCEL_TOOL_ID,
            "Cancel delegated task",
            "Request cancellation by the Beichen local task ID. Completion is reported only by the later terminal report.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["local_task_id", "reason"],
                "properties": {
                    "local_task_id": {"type": "string", "pattern": "^batk_[0-9a-f]{32}$"},
                    "reason": {"type": "string", "minLength": 1, "maxLength": 2048}
                }
            }),
            WRITE,
        ),
    ];
    tools.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    YichenToolPackage {
        package_id: WORKBENCH_TOOL_PACKAGE_ID.to_owned(),
        version: "2.0.0".to_owned(),
        display_name: "LLM 工作台标准端口".to_owned(),
        summary: "一次提交完整任务；工作台自主执行，北辰只接收可信终态。".to_owned(),
        manual_ref: "manual.llm_workbench".to_owned(),
        provider_module: WORKBENCH_PROVIDER_MODULE.to_owned(),
        tools,
    }
}

fn module_command_details(module_id: &str, commands: Vec<String>) -> Value {
    let mut result = json!({"module_id": module_id, "commands": commands});
    if module_id == "system.llm_workbench" {
        // Reuse the registered definitions so expansion cannot drift from admission schemas.
        result["tools"] = json!(workbench_tool_package().tools);
        result["invocation"] = json!({
            "describe": {"tool_name": "yichen_describe_tool", "arguments": {"tool_id": TASK_SUBMIT_TOOL_ID}},
            "submit": {
                "tool_name": "yichen_invoke_tool",
                "arguments": {"call": {"tool_id": TASK_SUBMIT_TOOL_ID, "arguments": {
                    "goal": "完整目标",
                    "acceptance_contract": {"summary": "验收摘要", "criteria": ["验收条件"]}
                }}}
            },
            "instructions": [
                "已有当前身份/工作区的有效 typed 调用授权时，按本轮 yichen_invoke_tool 参数直接调用，不重复描述；未披露的目标先描述取得有效授权。本展开不授予其他工具调用权限。",
                "task_submit 的正式包装先登记北辰本地任务，再发送工作台；无需另外创建北辰任务。",
                "提交完整目标与验收条件，可附上下文、受管文件/资产引用及业务输入；模型、渠道和内部执行标识由工作台管理。",
                "取消前描述 task_cancel，并使用提交返回的 local_task_id 和 reason；取消请求不等于真实终态，终态异步交付。"
            ]
        });
    }
    result
}

pub fn capability_registry_tool_package() -> YichenToolPackage {
    YichenToolPackage {
        package_id: CAPABILITY_REGISTRY_TOOL_PACKAGE_ID.to_owned(),
        version: "0.1.0".to_owned(),
        display_name: "能力注册表".to_owned(),
        summary: "查询能力注册表中某个模块的全量指令。".to_owned(),
        manual_ref: "manual.capability_registry".to_owned(),
        provider_module: CAPABILITY_REGISTRY_PROVIDER_MODULE.to_owned(),
        tools: vec![
            definition(
                CAPABILITY_REGISTRY_TOOL_PACKAGE_ID,
                CAPABILITY_REGISTRY_PROVIDER_MODULE,
                CURRENT_CAPABILITIES_TOOL_ID,
                "Current authorized capabilities",
                "Ask the YiChen framework for the current authorized capability directory and progressive-disclosure entry points.",
                json!({"type": "object", "additionalProperties": false}),
                READ,
            ),
            definition(
                CAPABILITY_REGISTRY_TOOL_PACKAGE_ID,
                CAPABILITY_REGISTRY_PROVIDER_MODULE,
                MODULE_COMMANDS_TOOL_ID,
                "Module full commands",
                "Return authorized module commands; LLM Workbench expansion includes its current submit/cancel tool definitions and formal gateway invocation instructions. Expansion does not grant permission to invoke another tool.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["module_id"],
                    "properties": {"module_id": {"type": "string", "minLength": 1, "maxLength": 128}}
                }),
                READ,
            ),
        ],
    }
}

fn definition(
    package_id: &'static str,
    provider_module: &'static str,
    tool_id: &'static str,
    display_name: &'static str,
    summary: &'static str,
    input_schema: Value,
    side_effect: YichenToolSideEffect,
) -> YichenToolDefinition {
    YichenToolDefinition {
        tool_id: tool_id.to_owned(),
        package_id: package_id.to_owned(),
        version: "0.1.0".to_owned(),
        display_name: display_name.to_owned(),
        summary: summary.to_owned(),
        input_schema,
        output_schema: json!({"type": "object"}),
        execution_mode: YichenToolExecutionMode::Immediate,
        side_effect,
        risk: match side_effect {
            YichenToolSideEffect::None | YichenToolSideEffect::Read => ConfirmationRisk::Routine,
            _ => ConfirmationRisk::Consequential,
        },
        confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
        workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
        identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
        required_permissions: Vec::new(),
        execution_limits: Some(YichenToolExecutionLimits {
            timeout_ms: WORKBENCH_TIMEOUT_MS,
            max_result_bytes: WORKBENCH_RESULT_BYTES,
            max_concurrency: 4,
        }),
        manual_ref: format!("manual.{package_id}"),
        provider_module: provider_module.to_owned(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolOperation {
    TaskSubmit,
    TaskCancel,
    PrepareAssetReference,
    ModuleCommands,
    CurrentCapabilities,
}

struct WorkbenchToolHandler {
    service: WorkbenchToolService,
    operation: ToolOperation,
}

impl YichenToolHandler for WorkbenchToolHandler {
    fn execute(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> YichenToolHandlerOutcome {
        let result = match self.operation {
            ToolOperation::TaskSubmit => self.service.task_submit(context, arguments),
            ToolOperation::TaskCancel => self.service.task_cancel(context, arguments),
            ToolOperation::PrepareAssetReference => {
                self.service.prepare_asset_reference(context, arguments)
            }
            ToolOperation::ModuleCommands => self.service.module_commands(context, arguments),
            ToolOperation::CurrentCapabilities => self.service.current_capabilities(context),
        };
        match result {
            Ok(output) => YichenToolHandlerOutcome::Succeeded(output),
            Err(error) => YichenToolHandlerOutcome::Failed {
                status: YichenToolCallStatus::Failed,
                error: *error,
            },
        }
    }
}

impl WorkbenchToolService {
    fn trace(
        &self,
        context: &YichenToolExecutionContext,
    ) -> Result<TraceContext, Box<ErrorEnvelope>> {
        TraceContext::root(context.trace_id.clone(), format!("{:016x}", 1)).map_err(|_| {
            tool_error(
                context,
                "yichen.workbench.trace_invalid",
                Retryability::Never,
            )
        })
    }

    fn scoped_port(
        &self,
        context: &YichenToolExecutionContext,
    ) -> Result<ScopedLlmWorkbenchPort, Box<ErrorEnvelope>> {
        let scope = AuthorizedWorkbenchCallerScope::module_instance(
            &context.actor_id,
            context.caller_principal.module_id(),
            &context.workspace_id,
            context.caller_principal.instance_id(),
        )
        .map_err(|code| tool_error(context, code, Retryability::Never))?;
        Ok(ScopedLlmWorkbenchPort::new(
            self.runtime.clone(),
            scope,
            self.assets.clone(),
        ))
    }

    pub(crate) fn beichen_task_request(
        &self,
        person_id: &str,
        workspace_id: &str,
        operation: &str,
        trace: &TraceContext,
        task: Value,
        deadline: Instant,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        let sidecar_operation = match operation {
            "llm.task.submit" => "beichen.llm_workbench.task.submit",
            "llm.task.get" => "beichen.llm_workbench.task.get",
            "llm.task.list" => "beichen.llm_workbench.task.list",
            "llm.task.cancel" => "beichen.llm_workbench.task.cancel",
            "llm.task.terminal-report.pull" => "beichen.llm_workbench.task.terminal-report.pull",
            "llm.task.terminal-report.ack" => "beichen.llm_workbench.task.terminal-report.ack",
            _ => {
                return Err(workbench_port_error(
                    trace,
                    "llm.workbench.request_invalid",
                    Retryability::Never,
                ));
            }
        };
        let terminal_binding = if operation == "llm.task.terminal-report.ack" {
            let report_ref = task
                .get("report_ref")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    workbench_port_error(
                        trace,
                        "llm.workbench.request_invalid",
                        Retryability::Never,
                    )
                })?;
            let path = self
                .delivery_store_path
                .lock()
                .map_err(|_| {
                    workbench_port_error(
                        trace,
                        "beichen.workbench.delivery_storage_unavailable",
                        Retryability::Automatic,
                    )
                })?
                .clone()
                .ok_or_else(|| {
                    workbench_port_error(
                        trace,
                        "beichen.workbench.delivery_storage_unavailable",
                        Retryability::Automatic,
                    )
                })?;
            let store = DeliveryStore::open(&path)
                .map_err(|code| workbench_port_error(trace, code, Retryability::Automatic))?;
            let binding = store
                .binding_for_report(person_id, workspace_id, report_ref)
                .map_err(|code| workbench_port_error(trace, code, Retryability::Automatic))?;
            let runtime_instance_ref = store
                .get_prepared_submission(person_id, workspace_id, &binding.local_task_id)
                .map_err(|code| workbench_port_error(trace, code, Retryability::Automatic))?
                .and_then(|prepared| prepared.runtime_instance_ref)
                .ok_or_else(|| {
                    workbench_port_error(
                        trace,
                        "llm.workbench.task_interrupted_by_restart",
                        Retryability::Never,
                    )
                })?;
            Some((binding, runtime_instance_ref))
        } else {
            None
        };
        let response = self.runtime.beichen_task_request(
            BeichenTaskCallerScope::new(person_id, workspace_id, BEICHEN_TASK_INSTANCE_ID),
            sidecar_operation,
            trace,
            task,
            deadline,
            terminal_binding
                .as_ref()
                .map(|(_, runtime_instance_ref)| runtime_instance_ref.as_str()),
            None,
            None,
        )?;
        if let Some((binding, _)) = terminal_binding.filter(|_| {
            response
                .get("acknowledged")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        }) {
            let owner = beichen_asset_owner(person_id, workspace_id)
                .map_err(|code| workbench_port_error(trace, code, Retryability::Never))?;
            self.assets
                .release_beichen_task_inputs(&owner, &binding.request.call_id)
                .map_err(|code| workbench_port_error(trace, code, Retryability::Automatic))?;
        }
        Ok(response)
    }

    pub(crate) fn task_runtime_instance_ref(
        &self,
        person_id: &str,
        trace: &TraceContext,
    ) -> Result<String, Box<ErrorEnvelope>> {
        self.runtime.task_runtime_instance_ref(person_id, trace)
    }

    pub(crate) fn submit_prepared_task(
        &self,
        person_id: &str,
        workspace_id: &str,
        trace: &TraceContext,
        prepared: &PreparedSubmission,
        deadline: Instant,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        // Legacy unbound submissions are old work, not new work for this process.
        let instance = prepared.runtime_instance_ref.as_deref().ok_or_else(|| {
            workbench_port_error(
                trace,
                "llm.workbench.task_interrupted_by_restart",
                Retryability::Never,
            )
        })?;
        self.runtime.beichen_task_request(
            BeichenTaskCallerScope::new(person_id, workspace_id, BEICHEN_TASK_INSTANCE_ID),
            "beichen.llm_workbench.task.submit",
            trace,
            prepared.task.clone(),
            deadline,
            Some(instance),
            prepared.sequence_skill_scope(person_id, workspace_id),
            None,
        )
    }

    pub(crate) fn read_beichen_target(
        &self,
        person_id: &str,
        workspace_id: &str,
        target_ref: &str,
    ) -> Result<(), &'static str> {
        self.assets.validate_beichen_file_target(
            person_id,
            workspace_id,
            target_ref,
            yichen_contracts::FileReferenceCapability::Read,
        )
    }

    pub(crate) fn release_beichen_submission_inputs(
        &self,
        person_id: &str,
        workspace_id: &str,
        local_task_id: &str,
    ) -> Result<(), &'static str> {
        let delivery_path = self
            .delivery_store_path
            .lock()
            .map_err(|_| "beichen.workbench.delivery_storage_unavailable")?
            .clone()
            .ok_or("beichen.workbench.delivery_storage_unavailable")?;
        let (binding, _) = DeliveryStore::open(&delivery_path)?.get_binding_execution(
            person_id,
            workspace_id,
            local_task_id,
        )?;
        let owner = beichen_asset_owner(person_id, workspace_id)?;
        self.assets
            .release_beichen_task_inputs(&owner, &binding.request.call_id)
    }

    fn task_submit(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct TaskSubmitArguments {
            goal: String,
            acceptance_contract: Value,
            #[serde(default = "empty_json_object")]
            context: Value,
            #[serde(default)]
            task_file_refs: Vec<String>,
            #[serde(default)]
            asset_refs: Vec<String>,
            #[serde(default = "empty_json_object")]
            business_input: Value,
            #[serde(default)]
            short_name: Option<String>,
            #[serde(default)]
            related_to_hint: String,
            #[serde(default)]
            feedback_prompt: String,
        }

        let parsed: TaskSubmitArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| {
                tool_error(
                    context,
                    "yichen.workbench.arguments_invalid",
                    Retryability::Never,
                )
            })?;
        if parsed.short_name.as_ref().is_some_and(|value| {
            !(1..=10).contains(&value.chars().count()) || value.chars().any(char::is_control)
        }) || parsed.related_to_hint.chars().count() > 512
            || parsed.feedback_prompt.chars().count() > 2048
            || parsed.task_file_refs.len() + parsed.asset_refs.len() > 16
        {
            return Err(tool_error(
                context,
                "yichen.workbench.arguments_invalid",
                Retryability::Never,
            ));
        }
        let local_task_id =
            crate::beichen_workbench_delivery::local_task_id_for_call(&context.call_id)
                .map_err(|code| tool_error(context, code, Retryability::Never))?;
        let delivery_path = self
            .delivery_store_path
            .lock()
            .map_err(|_| {
                tool_error(
                    context,
                    "beichen.workbench.delivery_storage_unavailable",
                    Retryability::Automatic,
                )
            })?
            .clone()
            .ok_or_else(|| {
                tool_error(
                    context,
                    "beichen.workbench.delivery_storage_unavailable",
                    Retryability::Automatic,
                )
            })?;
        let mut store = DeliveryStore::open(&delivery_path)
            .map_err(|code| tool_error(context, code, Retryability::Automatic))?;
        let (binding, _) = store
            .get_binding_execution(&context.actor_id, &context.workspace_id, &local_task_id)
            .map_err(|code| tool_error(context, code, Retryability::Never))?;
        if binding.request.task_summary != parsed.goal
            || binding.request.display_name != parsed.short_name
            || binding.request.business_target_ref.as_deref()
                != parsed
                    .business_input
                    .get("target_ref")
                    .and_then(Value::as_str)
        {
            return Err(tool_error(
                context,
                "beichen.workbench.binding_conflict",
                Retryability::Never,
            ));
        }
        if let Some(target_ref) = binding.request.business_target_ref.as_deref() {
            self.assets
                .validate_beichen_file_target(
                    &context.actor_id,
                    &context.workspace_id,
                    target_ref,
                    yichen_contracts::FileReferenceCapability::Write,
                )
                .map_err(|code| tool_error(context, code, Retryability::Never))?;
        }
        let owner = beichen_asset_owner(&context.actor_id, &context.workspace_id)
            .map_err(|code| tool_error(context, code, Retryability::Never))?;
        let sequence_skill_identity = if context.caller_principal.module_id() == "module.beichen.local" {
            self.runtime.prepared_beichen_task_skill_identity(&context.actor_id, &context.workspace_id)
        } else {
            None
        };
        let trace = self.trace(context)?;
        let business_request = json!({
            "goal": parsed.goal,
            "acceptance_contract": parsed.acceptance_contract,
            "context": parsed.context,
            "task_file_refs": parsed.task_file_refs,
            "asset_refs": parsed.asset_refs,
            "business_input": parsed.business_input,
            "short_name": parsed.short_name,
        });
        let prepared = if let Some(existing) = store
            .get_prepared_submission(&context.actor_id, &context.workspace_id, &local_task_id)
            .map_err(|code| tool_error(context, code, Retryability::Automatic))?
        {
            if existing.business_request != business_request {
                return Err(tool_error(
                    context,
                    "beichen.workbench.binding_conflict",
                    Retryability::Never,
                ));
            }
            existing
        } else {
            let task_file_refs = business_request
                .get("task_file_refs")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    tool_error(
                        context,
                        "yichen.workbench.arguments_invalid",
                        Retryability::Never,
                    )
                })?;
            let asset_refs = business_request
                .get("asset_refs")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    tool_error(
                        context,
                        "yichen.workbench.arguments_invalid",
                        Retryability::Never,
                    )
                })?;
            let mut inputs = Vec::with_capacity(task_file_refs.len() + asset_refs.len());
            for (index, item) in task_file_refs.iter().enumerate() {
                let item_ref = item.as_str().ok_or_else(|| {
                    tool_error(
                        context,
                        "yichen.workbench.arguments_invalid",
                        Retryability::Never,
                    )
                })?;
                let public_ref = format!(
                    "file:beichen-{}-{:02}",
                    context.call_id.trim_start_matches("call_"),
                    index + 1
                );
                inputs.push(
                    self.assets
                        .prepare_beichen_task_input(
                            &owner,
                            &context.call_id,
                            &public_ref,
                            "task_file",
                            &format!("task-file-{:02}", index + 1),
                            item_ref,
                        )
                        .map_err(|code| tool_error(context, code, Retryability::Never))?,
                );
            }
            for (index, item) in asset_refs.iter().enumerate() {
                let item_ref = item.as_str().ok_or_else(|| {
                    tool_error(
                        context,
                        "yichen.workbench.arguments_invalid",
                        Retryability::Never,
                    )
                })?;
                let public_ref = format!(
                    "asset:beichen-{}-{:02}",
                    context.call_id.trim_start_matches("call_"),
                    index + 1
                );
                inputs.push(
                    self.assets
                        .prepare_beichen_task_input(
                            &owner,
                            &context.call_id,
                            &public_ref,
                            "asset",
                            &format!("asset-{:02}", index + 1),
                            item_ref,
                        )
                        .map_err(|code| tool_error(context, code, Retryability::Never))?,
                );
            }
            let task_files = inputs
                .iter()
                .filter(|input| input.kind == "task_file")
                .map(|input| {
                    json!({
                        "file_ref": input.public_ref,
                        "sha256": input.sha256,
                        "media_type": input.media_type,
                        "size_bytes": input.size_bytes,
                        "display_name": input.display_name,
                    })
                })
                .collect::<Vec<_>>();
            let asset_bindings = inputs
                .iter()
                .filter(|input| input.kind != "task_file")
                .map(|input| {
                    json!({
                        "asset_ref": input.public_ref,
                        "sha256": input.sha256,
                        "media_type": input.media_type,
                        "size_bytes": input.size_bytes,
                    })
                })
                .collect::<Vec<_>>();
            let prepared = PreparedSubmission {
                runtime_instance_ref: Some(
                    self.task_runtime_instance_ref(&context.actor_id, &trace)?,
                ),
                sequence_skill_identity,
                business_request: business_request.clone(),
                task: json!({
                    "schema_version": "2.0",
                    "operation": "llm.task.submit",
                    "caller_idempotency_key": binding.caller_idempotency_key,
                    "external_task_ref": binding.external_task_ref,
                    "task_port_ref": BEICHEN_TASK_PORT_REF,
                    "goal": business_request.get("goal").cloned().unwrap_or(Value::Null),
                    "acceptance_contract": business_request.get("acceptance_contract").cloned().unwrap_or(Value::Null),
                    "context": business_request.get("context").cloned().unwrap_or(Value::Null),
                    "task_files": task_files,
                    "asset_bindings": asset_bindings,
                    "business_input": business_request.get("business_input").cloned().unwrap_or(Value::Null),
                }),
                inputs,
            };
            store
                .save_prepared_submission(
                    &context.actor_id,
                    &context.workspace_id,
                    &local_task_id,
                    &prepared,
                )
                .map_err(|code| tool_error(context, code, Retryability::Automatic))?
        };
        let deadline = tool_deadline(context)?;
        let response = match self.submit_prepared_task(
            &context.actor_id,
            &context.workspace_id,
            &trace,
            &prepared,
            deadline,
        ) {
            Ok(response) => response,
            Err(error) if error.retryability == Retryability::Automatic => {
                return Ok(project_pending_task_submit_response(
                    &local_task_id,
                    binding.request.display_name.as_deref(),
                    &error.code,
                ));
            }
            Err(error) => {
                store
                    .reject_submission(&binding, &error.code)
                    .map_err(|code| tool_error(context, code, Retryability::Automatic))?;
                return Err(error);
            }
        };
        store
            .record_admission(
                &context.actor_id,
                &context.workspace_id,
                &local_task_id,
                prepared.runtime_instance_ref.as_deref(),
                &response,
            )
            .map_err(|code| tool_error(context, code, Retryability::Never))?;
        Ok(project_task_submit_response(
            &response,
            &local_task_id,
            binding.request.display_name.as_deref(),
        ))
    }

    fn task_cancel(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct TaskCancelArguments {
            local_task_id: String,
            reason: String,
        }
        let parsed: TaskCancelArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| {
                tool_error(
                    context,
                    "yichen.workbench.arguments_invalid",
                    Retryability::Never,
                )
            })?;
        if parsed.reason.trim().is_empty() || parsed.reason.len() > 2_048 {
            return Err(tool_error(
                context,
                "yichen.workbench.arguments_invalid",
                Retryability::Never,
            ));
        }
        let delivery_path = self
            .delivery_store_path
            .lock()
            .map_err(|_| {
                tool_error(
                    context,
                    "beichen.workbench.delivery_storage_unavailable",
                    Retryability::Automatic,
                )
            })?
            .clone()
            .ok_or_else(|| {
                tool_error(
                    context,
                    "beichen.workbench.delivery_storage_unavailable",
                    Retryability::Automatic,
                )
            })?;
        let store = DeliveryStore::open(&delivery_path)
            .map_err(|code| tool_error(context, code, Retryability::Automatic))?;
        let (binding, execution_ref) = store
            .get_binding_execution(
                &context.actor_id,
                &context.workspace_id,
                &parsed.local_task_id,
            )
            .map_err(|code| tool_error(context, code, Retryability::Never))?;
        let execution_ref = execution_ref.ok_or_else(|| {
            tool_error(
                context,
                "beichen.workbench.task_not_admitted",
                Retryability::AfterCondition,
            )
        })?;
        let trace = self.trace(context)?;
        let response = self.beichen_task_request(
            &context.actor_id,
            &context.workspace_id,
            "llm.task.cancel",
            &trace,
            delegated_task_cancel_request(&execution_ref, &binding.request.call_id, &parsed.reason),
            tool_deadline(context)?,
        )?;
        Ok(json!({
            "local_task_id": parsed.local_task_id,
            "disposition": response.get("disposition").cloned().unwrap_or(Value::Null),
            "lifecycle_state": response.get("lifecycle_state").cloned().unwrap_or(Value::Null),
            "retryable": response.get("retryable").cloned().unwrap_or(Value::Bool(false)),
            "error": response.get("error").cloned().unwrap_or(Value::Null),
        }))
    }

    fn prepare_asset_reference(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct PrepareAssetReferenceArguments {
            asset_id: String,
            item_ref: String,
        }

        let request: PrepareAssetReferenceArguments = serde_json::from_value(arguments.clone())
            .map_err(|_| {
                tool_error(
                    context,
                    "yichen.system_file_picker.arguments_invalid",
                    Retryability::Never,
                )
            })?;
        let binding = self
            .scoped_port(context)?
            .prepare_input_asset(&request.asset_id, &request.item_ref)
            .map_err(|code| tool_error(context, code, Retryability::Never))?;
        serde_json::to_value(binding).map_err(|_| {
            tool_error(
                context,
                "yichen.system_file_picker.response_invalid",
                Retryability::Never,
            )
        })
    }

    fn module_commands(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct ModuleCommandsArguments {
            module_id: String,
        }
        let parsed: ModuleCommandsArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| {
                tool_error(
                    context,
                    "yichen.capability_registry.module_commands_invalid",
                    Retryability::Never,
                )
            })?;
        let projection = self
            .registry_prompt
            .lock()
            .map_err(|_| {
                tool_error(
                    context,
                    "yichen.capability_registry_unavailable",
                    Retryability::Never,
                )
            })?
            .clone()
            .ok_or_else(|| {
                tool_error(
                    context,
                    "yichen.capability_registry_unavailable",
                    Retryability::Never,
                )
            })?;
        let commands = projection
            .module_commands(&context.actor_id, &context.workspace_id, &parsed.module_id)
            .map_err(|code| tool_error(context, code, Retryability::Never))?;
        let mut result = module_command_details(&parsed.module_id, commands);
        result["ai_avatar_control"] = self.avatar_projection(context);
        Ok(result)
    }

    fn current_capabilities(
        &self,
        context: &YichenToolExecutionContext,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        let projection = self
            .registry_prompt
            .lock()
            .map_err(|_| {
                tool_error(
                    context,
                    "yichen.capability_registry_unavailable",
                    Retryability::Never,
                )
            })?
            .clone()
            .ok_or_else(|| {
                tool_error(
                    context,
                    "yichen.capability_registry_unavailable",
                    Retryability::Never,
                )
            })?;
        let snapshot = projection
            .scoped(&context.actor_id, &context.workspace_id)
            .map_err(|code| tool_error(context, code, Retryability::Never))?;
        let mut result = serde_json::to_value(snapshot).map_err(|_| {
            tool_error(
                context,
                "yichen.capability_registry_unavailable",
                Retryability::Never,
            )
        })?;
        result["ai_avatar_control"] = self.avatar_projection(context);
        Ok(result)
    }
}

fn empty_json_object() -> Value {
    json!({})
}

fn project_task_submit_response(
    response: &Value,
    local_task_id: &str,
    display_name: Option<&str>,
) -> Value {
    json!({
        "operation": "llm.task.submit.result",
        "local_task_id": local_task_id,
        "disposition": response.get("disposition").cloned().unwrap_or(Value::Null),
        "admitted": response.get("admitted").cloned().unwrap_or(Value::Bool(false)),
        "retryable": response.get("retryable").cloned().unwrap_or(Value::Bool(false)),
        "retry_after_unix_ms": response.get("retry_after_unix_ms").cloned().unwrap_or(Value::Null),
        "lifecycle_state": response.get("lifecycle_state").cloned().unwrap_or(Value::Null),
        "display": display_name,
        "error": response.get("error").cloned().unwrap_or(Value::Null),
    })
}

fn project_pending_task_submit_response(
    local_task_id: &str,
    display_name: Option<&str>,
    error_code: &str,
) -> Value {
    json!({
        "operation": "llm.task.submit.result",
        "local_task_id": local_task_id,
        "disposition": "submission_pending",
        "admitted": Value::Null,
        "retryable": true,
        "retry_after_unix_ms": Value::Null,
        "lifecycle_state": Value::Null,
        "display": display_name,
        "error": {
            "code": error_code,
            "message": "Submission outcome is unknown; the host is recovering it with the original task key. Do not submit a duplicate."
        },
    })
}

fn beichen_asset_owner(
    person_id: &str,
    workspace_id: &str,
) -> Result<AuthorizedWorkbenchCallerScope, &'static str> {
    AuthorizedWorkbenchCallerScope::module_instance(
        person_id,
        WORKBENCH_PROVIDER_MODULE,
        workspace_id,
        BEICHEN_TASK_INSTANCE_ID,
    )
}

fn tool_deadline(context: &YichenToolExecutionContext) -> Result<Instant, Box<ErrorEnvelope>> {
    let now_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .ok_or_else(|| {
            tool_error(
                context,
                "yichen.workbench.request_timed_out",
                Retryability::Automatic,
            )
        })?;
    let remaining_ms = context
        .deadline_unix_ms
        .saturating_sub(now_unix_ms)
        .min(u64::from(WORKBENCH_TIMEOUT_MS));
    if remaining_ms == 0 {
        return Err(tool_error(
            context,
            "yichen.workbench.request_timed_out",
            Retryability::Automatic,
        ));
    }
    Instant::now()
        .checked_add(Duration::from_millis(remaining_ms))
        .ok_or_else(|| {
            tool_error(
                context,
                "yichen.workbench.request_timed_out",
                Retryability::Automatic,
            )
        })
}

pub fn tool_handlers(
    service: WorkbenchToolService,
) -> Vec<(&'static str, Box<dyn YichenToolHandler>)> {
    [
        ToolOperation::TaskSubmit,
        ToolOperation::TaskCancel,
        ToolOperation::PrepareAssetReference,
        ToolOperation::ModuleCommands,
        ToolOperation::CurrentCapabilities,
    ]
    .into_iter()
    .map(|operation| {
        let tool_id = match operation {
            ToolOperation::TaskSubmit => TASK_SUBMIT_TOOL_ID,
            ToolOperation::TaskCancel => TASK_CANCEL_TOOL_ID,
            ToolOperation::PrepareAssetReference => SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID,
            ToolOperation::ModuleCommands => MODULE_COMMANDS_TOOL_ID,
            ToolOperation::CurrentCapabilities => CURRENT_CAPABILITIES_TOOL_ID,
        };
        (
            tool_id,
            Box::new(WorkbenchToolHandler {
                service: service.clone(),
                operation,
            }) as Box<dyn YichenToolHandler>,
        )
    })
    .collect()
}

fn tool_error(
    context: &YichenToolExecutionContext,
    code: &str,
    retryability: Retryability,
) -> Box<ErrorEnvelope> {
    Box::new(
        ErrorEnvelope::new(
            code,
            yichen_contracts::ErrorCategory::DependencyUnavailable,
            format!("error.{code}"),
            retryability,
            ErrorSeverity::Error,
            context.trace_id.clone(),
        )
        .expect("valid workbench tool error"),
    )
}

fn workbench_port_error(
    trace: &TraceContext,
    code: &str,
    retryability: Retryability,
) -> Box<ErrorEnvelope> {
    Box::new(
        ErrorEnvelope::new(
            code,
            yichen_contracts::ErrorCategory::DependencyUnavailable,
            format!("error.{code}"),
            retryability,
            ErrorSeverity::Error,
            trace.trace_id.clone(),
        )
        .expect("valid workbench port error"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_file_reference_handler_produces_a_canonical_submit_binding() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        use yichen_contracts::{
            LLM_TOOLBOX_RESOLVED_ASSET_BINDINGS_KEY, LlmToolboxAssetBinding, LlmToolboxJobRef,
            LlmToolboxOperation, LlmToolboxSubmitRequest,
        };
        use yichen_files::{ControlledFileRegistry, FileAccessScope};
        use yichen_runtime::DataRootLayout;

        let root = std::env::temp_dir().join(format!(
            "yichen-module-asset-handler-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(&root).expect("root");
        let executable = root.join("yichen.exe");
        fs::write(&executable, b"test").expect("executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.join("data"))).expect("layout");
        let files = Arc::new(ControlledFileRegistry::default());
        let source = root.join("selected.png");
        fs::write(&source, b"image").expect("source");
        let file_scope = FileAccessScope::new("person-1".to_owned(), None).expect("file scope");
        let reference = files
            .register_user_selection(file_scope, &source, 1, u64::MAX)
            .expect("managed reference");
        let assets =
            DesktopWorkbenchAssetState::new(layout.clone(), Arc::clone(&files)).expect("assets");
        let runtime = crate::llm_workbench::DesktopLlmWorkbenchState::new(layout).runtime_bridge();
        let handler = WorkbenchToolHandler {
            service: WorkbenchToolService::new(runtime, assets.clone()),
            operation: ToolOperation::PrepareAssetReference,
        };
        let context = YichenToolExecutionContext {
            actor_id: "person-1".to_owned(),
            workspace_id: "workspace-1".to_owned(),
            caller_principal: yichen_tool_registry::YichenToolCallerPrincipal::module(
                "module.workbench_test",
                "workspace-1",
            )
            .expect("test caller principal"),
            call_id: "2".repeat(32),
            trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
            deadline_unix_ms: u64::MAX,
        };
        let output = match handler.execute(
            &context,
            &json!({"asset_id": "input-1", "item_ref": reference.reference_id}),
        ) {
            YichenToolHandlerOutcome::Succeeded(output) => output,
            other => panic!("unexpected handler result: {other:?}"),
        };
        let binding: LlmToolboxAssetBinding =
            serde_json::from_value(output).expect("canonical binding");
        let request = LlmToolboxSubmitRequest {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
            channel_id: None,
            model_id: None,
            definition_fingerprint: None,
            operation: LlmToolboxOperation::Chat,
            required_capabilities: Vec::new(),
            input: json!({
                "messages": [{
                    "role": "user",
                    "content": [{"type": "asset_ref", "asset_id": "input-1"}]
                }],
                "asset_bindings": [binding]
            }),
            parameters: json!({}),
        };
        let owner = AuthorizedWorkbenchCallerScope::module_instance(
            &context.actor_id,
            context.caller_principal.module_id(),
            &context.workspace_id,
            context.caller_principal.instance_id(),
        )
        .expect("owner");
        let internal_job = LlmToolboxJobRef {
            job_id: "internal-job-1".to_owned(),
            step_id: "internal-step-1".to_owned(),
        };
        let prepared = assets
            .resolve_submit_request(&owner, &internal_job, &request)
            .expect("canonical submit preparation");
        assert!(
            prepared
                .request
                .input
                .get(LLM_TOOLBOX_RESOLVED_ASSET_BINDINGS_KEY)
                .is_some(),
            "the handler binding resolves into the private sidecar manifest"
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn beichen_package_exposes_only_the_complete_task_facade() {
        let beichen = workbench_tool_package();
        assert_eq!(beichen.tools.len(), 2);
        let submit = beichen
            .tools
            .iter()
            .find(|tool| tool.tool_id == TASK_SUBMIT_TOOL_ID)
            .expect("submit facade");
        assert!(
            beichen
                .tools
                .iter()
                .any(|tool| tool.tool_id == TASK_CANCEL_TOOL_ID)
        );
        let schema = submit.input_schema.to_string();
        for forbidden in [
            "caller_idempotency_key",
            "external_task_ref",
            "execution_ref",
            "task_port_ref",
            "channel_id",
            "model_id",
            "budget",
            "child",
        ] {
            assert!(!schema.contains(forbidden));
        }
        assert_eq!(
            submit
                .input_schema
                .pointer("/properties/task_file_refs/items/type"),
            Some(&json!("string"))
        );
        let cancel = beichen
            .tools
            .iter()
            .find(|tool| tool.tool_id == TASK_CANCEL_TOOL_ID)
            .expect("cancel facade");
        assert_eq!(
            cancel
                .input_schema
                .pointer("/properties/local_task_id/pattern"),
            Some(&json!("^batk_[0-9a-f]{32}$"))
        );
    }

    #[test]
    fn task_submit_schema_requires_one_complete_acceptance_contract() {
        let package = workbench_tool_package();
        let submit = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == TASK_SUBMIT_TOOL_ID)
            .expect("task submit tool");
        assert_eq!(
            submit.input_schema.pointer("/properties/goal/maxLength"),
            Some(&json!(65536))
        );
        assert_eq!(
            submit.input_schema.get("required"),
            Some(&json!(["goal", "acceptance_contract"]))
        );
        assert_eq!(
            submit
                .input_schema
                .pointer("/properties/related_to_hint/maxLength"),
            Some(&json!(512))
        );
        assert_eq!(
            submit
                .input_schema
                .pointer("/properties/feedback_prompt/maxLength"),
            Some(&json!(2048))
        );
        let feedback_description = submit
            .input_schema
            .pointer("/properties/feedback_prompt/description")
            .and_then(Value::as_str)
            .expect("feedback note description");
        assert!(feedback_description.contains("是否需要通过主动消息路由通知"));
        assert!(feedback_description.contains("通知谁以及目标渠道"));
        assert!(feedback_description.contains("不会自动发送消息"));
        assert!(feedback_description.contains("beichen.outbound.list_routes"));
        assert!(feedback_description.contains("beichen.outbound.send_text"));
        assert!(feedback_description.contains("只输出回复文字也不会送达用户"));
        assert!(feedback_description.contains("queued 仅表示已入队"));
    }

    #[test]
    fn task_submit_projection_hides_workbench_internals_and_uses_local_display() {
        let projected = project_task_submit_response(
            &json!({
                "operation": "llm.task.submit.result",
                "execution_ref": "execution-secret",
                "caller_idempotency_key": "key-secret",
                "external_task_ref": "external-secret",
                "task_port_ref": "port-secret",
                "disposition": "admitted",
                "admitted": true,
                "lifecycle_state": "admitted",
                "display": {"agent_name": "internal-main"},
            }),
            &format!("batk_{}", "a".repeat(32)),
            Some("本地短名"),
        );
        assert_eq!(projected.get("display"), Some(&json!("本地短名")));
        assert_eq!(
            projected.get("operation"),
            Some(&json!("llm.task.submit.result"))
        );
        let serialized = projected.to_string();
        for hidden in [
            "execution-secret",
            "key-secret",
            "external-secret",
            "port-secret",
            "internal-main",
        ] {
            assert!(!serialized.contains(hidden));
        }
    }

    #[test]
    fn unknown_submit_projects_a_pending_receipt_without_claiming_admission() {
        let projected = project_pending_task_submit_response(
            &format!("batk_{}", "b".repeat(32)),
            Some("本地任务"),
            "llm.workbench.request_timed_out",
        );
        assert_eq!(
            projected.get("disposition"),
            Some(&json!("submission_pending"))
        );
        assert_eq!(projected.get("admitted"), Some(&Value::Null));
        assert_eq!(projected.get("retryable"), Some(&json!(true)));
        assert_eq!(
            projected.pointer("/error/code"),
            Some(&json!("llm.workbench.request_timed_out"))
        );
    }

    #[test]
    fn capability_registry_has_one_no_argument_refresh_entry() {
        let package = capability_registry_tool_package();
        let current = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == CURRENT_CAPABILITIES_TOOL_ID)
            .expect("current capabilities tool");
        assert_eq!(
            current.input_schema,
            json!({"type":"object","additionalProperties":false})
        );
    }

    #[test]
    fn workbench_expansion_uses_registered_schemas_and_formal_gateway() {
        let details =
            module_command_details("system.llm_workbench", vec!["quick command".to_owned()]);
        assert_eq!(details["tools"], json!(workbench_tool_package().tools));
        assert_eq!(
            details.pointer("/invocation/describe/arguments/tool_id"),
            Some(&json!(TASK_SUBMIT_TOOL_ID))
        );
        assert_eq!(
            details.pointer("/invocation/submit/tool_name"),
            Some(&json!("yichen_invoke_tool"))
        );
        assert_eq!(
            details.pointer("/invocation/submit/arguments/call/tool_id"),
            Some(&json!(TASK_SUBMIT_TOOL_ID))
        );
        let instructions = details["invocation"]["instructions"][0]
            .as_str()
            .expect("workbench invocation has an authorization instruction");
        assert!(instructions.contains("不重复描述"));
        assert!(instructions.contains("未披露的目标先描述"));
        let arguments = details
            .pointer("/invocation/submit/arguments/call/arguments")
            .expect("read the task-submit invocation arguments from the test detail");
        assert_eq!(
            arguments["acceptance_contract"]["criteria"]
                .as_array()
                .expect("task-submit criteria are encoded as an array")
                .len(),
            1
        );
        assert!(
            module_command_details("system.ai_avatar", Vec::new())
                .get("tools")
                .is_none()
        );
    }
}
