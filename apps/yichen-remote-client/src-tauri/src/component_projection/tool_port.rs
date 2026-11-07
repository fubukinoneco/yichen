use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU8, Ordering},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LlmToolboxAssetBinding, RemoteComponentStandardToolSupport, RemoteComponentTaskRequest, UnifiedTransferIdentity,
    WorkspaceRemoteCapabilityInvokeRequest, YichenToolDefinition, YichenToolPackage,
};
use yichen_interconnect::client::ClientError;
use yichen_standard_tools as tools;

use super::PortLease;
use crate::state::NativeWork;

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[path = "media_port.rs"]
mod media;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(super) use media::execute_media;

const MAX_OPERATION_INTENTS: usize = 8;

#[derive(Default)]
pub(super) struct ToolPortState {
    // Only unresolved wire intents for this original port and operation ID.
    // Accepted jobs and persistent results remain owned by the Host modules.
    intents: Mutex<BTreeMap<String, Arc<ToolIntent>>>,
}

struct ToolIntent {
    method: String,
    args: Value,
    invocation: OnceLock<WorkspaceRemoteCapabilityInvokeRequest>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    userdata: Mutex<Option<crate::component_userdata_bulk::UserDataToolIntent>>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    media: Mutex<Option<crate::native_files::media_port::CapturedFileMedia>>,
    inflight: AtomicBool,
    uncertain: AtomicBool,
    terminal_error: AtomicU8,
}

struct ToolOperation<'a> {
    owner: &'a ToolPortState,
    request_id: String,
    intent: Arc<ToolIntent>,
}

impl ToolPortState {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    fn begin_userdata(&self, call_id: &str, method: &str, args: &Value,
        create: impl FnOnce() -> Result<crate::component_userdata_bulk::UserDataToolIntent, ClientError>)
        -> Result<ToolOperation<'_>, ClientError> {
        let mut intents = self.intents.try_lock().map_err(|_| "remote.control_busy")?;
        let intent = if let Some(intent) = intents.get(call_id) {
            if intent.method != method || intent.args != *args { return Err("remote.idempotency_conflict".into()); }
            Arc::clone(intent)
        } else {
            // Verified terminal replies may be retired to admit a new call.
            // Uncertain, staged or held-result calls cannot be evicted.
            if intents.len() >= MAX_OPERATION_INTENTS {
                retire_complete_userdata(&mut intents);
            }
            if intents.len() >= MAX_OPERATION_INTENTS { return Err("remote.control_busy".into()); }
            let intent = Arc::new(ToolIntent { method: method.to_owned(), args: args.clone(),
                invocation: OnceLock::new(), userdata: Mutex::new(Some(create()?)),
                media: Mutex::new(None),
                inflight: AtomicBool::new(false), uncertain: AtomicBool::new(false), terminal_error: AtomicU8::new(0) });
            intents.insert(call_id.to_owned(), Arc::clone(&intent));
            intent
        };
        Self::userdata_operation(self, call_id, intent)
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    fn existing_userdata(&self, call_id: &str) -> Result<ToolOperation<'_>, ClientError> {
        let intents = self.intents.try_lock().map_err(|_| "remote.control_busy")?;
        let intent = intents.get(call_id).ok_or("component.user_data_intent_unavailable")?;
        if !matches!(intent.method.as_str(), "userDataBulkReplace" | "userDataBulkRead" | "userDataBulkList") {
            return Err("component.user_data_intent_unavailable".into());
        }
        Self::userdata_operation(self, call_id, Arc::clone(intent))
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    fn userdata_operation<'a>(&'a self, call_id: &str, intent: Arc<ToolIntent>) -> Result<ToolOperation<'a>, ClientError> {
        if intent.inflight.swap(true, Ordering::AcqRel) { return Err("component.port_request_pending".into()); }
        Ok(ToolOperation { owner: self, request_id: call_id.to_owned(), intent })
    }

    fn begin(
        &self,
        request_id: &str,
        method: &str,
        args: &Value,
        prepare: impl FnOnce() -> Result<WorkspaceRemoteCapabilityInvokeRequest, ClientError>,
    ) -> Result<ToolOperation<'_>, ClientError> {
        let mut intents = self.intents.try_lock().map_err(|_| "remote.control_busy")?;
        let intent = if let Some(intent) = intents.get(request_id) {
            if intent.method != method || intent.args != *args {
                return Err("remote.idempotency_conflict".into());
            }
            if let Some(error) = terminal_error(intent.terminal_error.load(Ordering::Acquire)) {
                return Err(error.into());
            }
            Arc::clone(intent)
        } else {
            if intents.len() >= MAX_OPERATION_INTENTS { retire_complete_userdata(&mut intents); }
            if intents.len() >= MAX_OPERATION_INTENTS {
                return Err("remote.control_busy".into());
            }
            let intent = Arc::new(ToolIntent {
                method: method.to_owned(), args: args.clone(), invocation: OnceLock::from(prepare()?),
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                userdata: Mutex::new(None),
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                media: Mutex::new(None),
                inflight: AtomicBool::new(false), uncertain: AtomicBool::new(false),
                terminal_error: AtomicU8::new(0),
            });
            intents.insert(request_id.to_owned(), Arc::clone(&intent));
            intent
        };
        if intent.inflight.swap(true, Ordering::AcqRel) {
            return Err("component.port_request_pending".into());
        }
        Ok(ToolOperation { owner: self, request_id: request_id.to_owned(), intent })
    }
}

fn retire_complete_userdata(intents: &mut BTreeMap<String, Arc<ToolIntent>>) {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    intents.retain(|_, intent| intent.inflight.load(Ordering::Acquire)
        || intent.userdata.try_lock().map_or(true, |attachment|
            attachment.as_ref().is_none_or(|userdata| !userdata.is_complete())));
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let _ = intents;
}

impl ToolOperation<'_> {
    fn finish(&self, result: &Result<Value, ClientError>) {
        if result.as_ref().is_err_and(|error| unresolved(error.code())) {
            self.intent.uncertain.store(true, Ordering::Release);
            let code = match result.as_ref().unwrap_err().code() {
                "remote.component_operation_pending" | "remote.operation_pending" => 0,
                "remote.mutation_effect_uncertain" => 2,
                "remote.idempotency_expired" => 3,
                _ => 1,
            };
            self.intent.terminal_error.store(code, Ordering::Release);
            return;
        }
        // A failed retry cannot prove that the preceding uncertain effect did
        // not happen. Only a verified success retires that original intent.
        if result.is_err() && self.intent.uncertain.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut intents) = self.owner.intents.lock()
            && intents.get(&self.request_id).is_some_and(|intent| Arc::ptr_eq(intent, &self.intent))
        {
            intents.remove(&self.request_id);
        }
    }
}

impl Drop for ToolOperation<'_> {
    fn drop(&mut self) {
        self.intent.inflight.store(false, Ordering::Release);
    }
}

fn unresolved(code: &str) -> bool {
    matches!(code,
        "remote.mutation_outcome_unknown" | "remote.mutation_effect_uncertain"
        | "remote.component_operation_pending" | "remote.operation_pending" | "remote.request_timeout"
        | "remote.capability_response_invalid" | "remote.idempotency_expired")
}

fn terminal_error(code: u8) -> Option<&'static str> {
    match code {
        1 => Some("remote.mutation_outcome_unknown"),
        2 => Some("remote.mutation_effect_uncertain"),
        3 => Some("remote.idempotency_expired"),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum ToolMethod {
    Support, UserDataDelete,
    AnnotationList, AnnotationUpsert, AnnotationDelete,
    TaskSubmit, TaskGet, TaskList, TaskCancel, ReportPull, ReportAck, AdmissionStatus,
}

impl ToolMethod {
    fn parse(method: &str) -> Option<Self> {
        Some(match method {
            "toolSupport" => Self::Support,
            "userDataDelete" => Self::UserDataDelete,
            "annotationList" => Self::AnnotationList,
            "annotationUpsert" => Self::AnnotationUpsert,
            "annotationDelete" => Self::AnnotationDelete,
            "taskSubmit" => Self::TaskSubmit,
            "taskGet" => Self::TaskGet,
            "taskList" => Self::TaskList,
            "taskCancel" => Self::TaskCancel,
            "taskTerminalReportPull" => Self::ReportPull,
            "taskTerminalReportAck" => Self::ReportAck,
            "taskAdmissionStatus" => Self::AdmissionStatus,
            _ => return None,
        })
    }

    fn action(self) -> &'static str {
        match self {
            Self::Support => "component.standard_tool_support",
            Self::UserDataDelete => "component.user_data_delete",
            Self::AnnotationList => "component.annotation_list",
            Self::AnnotationUpsert => "component.annotation_upsert",
            Self::AnnotationDelete => "component.annotation_delete",
            Self::TaskSubmit => "component.llm_workbench.task.submit",
            Self::TaskGet => "component.llm_workbench.task.get",
            Self::TaskList => "component.llm_workbench.task.list",
            Self::TaskCancel => "component.llm_workbench.task.cancel",
            Self::ReportPull => "component.llm_workbench.task.terminal_report.pull",
            Self::ReportAck => "component.llm_workbench.task.terminal_report.ack",
            Self::AdmissionStatus => "component.llm_workbench.task.admission_status",
        }
    }

    fn tool_id(self) -> Option<&'static str> {
        Some(match self {
            Self::Support | Self::AdmissionStatus => return None,
            Self::UserDataDelete => tools::COMPONENT_USER_DATA_DELETE_TOOL_ID,
            Self::AnnotationList => tools::ANNOTATION_STORE_LIST_TOOL_ID,
            Self::AnnotationUpsert => tools::ANNOTATION_STORE_UPSERT_TOOL_ID,
            Self::AnnotationDelete => tools::ANNOTATION_STORE_DELETE_TOOL_ID,
            Self::TaskSubmit => tools::LLM_WORKBENCH_TASK_SUBMIT_TOOL_ID,
            Self::TaskGet => tools::LLM_WORKBENCH_TASK_GET_TOOL_ID,
            Self::TaskList => tools::LLM_WORKBENCH_TASK_LIST_TOOL_ID,
            Self::TaskCancel => tools::LLM_WORKBENCH_TASK_CANCEL_TOOL_ID,
            Self::ReportPull => tools::LLM_WORKBENCH_TASK_TERMINAL_REPORT_PULL_TOOL_ID,
            Self::ReportAck => tools::LLM_WORKBENCH_TASK_TERMINAL_REPORT_ACK_TOOL_ID,
        })
    }

    fn mutation(self) -> bool {
        matches!(self, Self::UserDataDelete | Self::AnnotationUpsert
            | Self::AnnotationDelete | Self::TaskSubmit | Self::TaskCancel | Self::ReportAck)
    }
}

pub(super) fn is_tool_method(method: &str) -> bool {
    ToolMethod::parse(method).is_some() || is_userdata_bulk_method(method)
}

pub(super) fn is_userdata_bulk_method(method: &str) -> bool {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    { matches!(method, "userDataReplaceBegin" | "userDataReplaceChunk" | "userDataReplaceSeal"
        | "userDataReplaceSealed" | "userDataBulkRead" | "userDataBulkList"
        | "userDataResultRead" | "userDataResultRelease") }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    { let _ = method; false }
}

/// Fixed local byte methods. The original intent table owns every attachment;
/// call_id is correlation within this captured port, never native authority.
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(super) fn execute_userdata_bulk(port: &Arc<PortLease>, _request_id: &str, method: &str,
    args: &Value, work: &mut Option<NativeWork>, config: crate::native_files::NativeFileConfig)
    -> Result<Value, ClientError> {
    use crate::component_userdata_bulk::{UserDataBulkKind, UserDataToolIntent};
    if !port.is_current() { return Err("remote.request_context_changed".into()); }
    match method {
        "userDataReplaceBegin" => {
            let input: UserDataStageBegin = decode(args)?;
            validate_call_id(&input.call_id)?;
            let original = json!({"relative_path":input.relative_path,"size_bytes":input.size_bytes});
            let operation = port.tool_state.begin_userdata(&input.call_id, "userDataBulkReplace", &original, ||
                UserDataToolIntent::new_replace(port, &input.call_id, &input.relative_path, input.size_bytes))?;
            let attachment = operation.intent.userdata.try_lock().map_err(|_| "remote.control_busy")?;
            attachment.as_ref().ok_or("component.user_data_intent_unavailable")?.begin_reply()
        }
        "userDataBulkRead" | "userDataBulkList" => {
            let input: UserDataBulkPath = decode(args)?;
            validate_call_id(&input.call_id)?;
            let kind = if method == "userDataBulkRead" { UserDataBulkKind::Read } else { UserDataBulkKind::List };
            let original = json!({"relative_path":input.relative_path});
            let operation = port.tool_state.begin_userdata(&input.call_id, method, &original, ||
                UserDataToolIntent::new_download(port, &input.call_id, &input.relative_path, kind))?;
            let mut attachment = operation.intent.userdata.try_lock().map_err(|_| "remote.control_busy")?;
            attachment.as_mut().ok_or("component.user_data_intent_unavailable")?.download(work, config)
        }
        "userDataReplaceChunk" => {
            let input: UserDataStageChunk = decode(args)?;
            validate_call_id(&input.call_id)?;
            let operation = port.tool_state.existing_userdata(&input.call_id)?;
            let mut attachment = operation.intent.userdata.try_lock().map_err(|_| "remote.control_busy")?;
            attachment.as_mut().ok_or("component.user_data_intent_unavailable")?
                .append(&input.stage_ref, input.offset, &input.bytes)
        }
        "userDataReplaceSeal" => {
            let input: UserDataStageSeal = decode(args)?;
            validate_call_id(&input.call_id)?;
            let operation = port.tool_state.existing_userdata(&input.call_id)?;
            let mut attachment = operation.intent.userdata.try_lock().map_err(|_| "remote.control_busy")?;
            attachment.as_mut().ok_or("component.user_data_intent_unavailable")?.seal(&input.stage_ref)
        }
        "userDataReplaceSealed" => {
            let input: UserDataStageApply = decode(args)?;
            validate_call_id(&input.call_id)?;
            let operation = port.tool_state.existing_userdata(&input.call_id)?;
            let mut attachment = operation.intent.userdata.try_lock().map_err(|_| "remote.control_busy")?;
            attachment.as_mut().ok_or("component.user_data_intent_unavailable")?
                .replace(&input.stage_ref, &input.prepared_fingerprint, work, |captured, call, reference, completion| {
                    finalize_userdata_replace(captured, &operation.intent, call, reference, completion)
                })
        }
        "userDataResultRead" => {
            let input: UserDataResultRead = decode(args)?;
            validate_call_id(&input.call_id)?;
            let operation = port.tool_state.existing_userdata(&input.call_id)?;
            let attachment = operation.intent.userdata.try_lock().map_err(|_| "remote.control_busy")?;
            attachment.as_ref().ok_or("component.user_data_intent_unavailable")?
                .read_result(&input.result_ref, input.offset, input.max_bytes, config, work)
        }
        "userDataResultRelease" => {
            let input: UserDataResultRelease = decode(args)?;
            validate_call_id(&input.call_id)?;
            yichen_contracts::validate_transfer_sha256(&input.result_ref)
                .map_err(|_| "component.port_request_invalid")?;
            let operation = match port.tool_state.existing_userdata(&input.call_id) {
                Ok(operation) => operation,
                // A repeated local release is a no-op, never a fresh receive.
                Err(error) if error.code() == "component.user_data_intent_unavailable" => return Ok(Value::Null),
                Err(error) => return Err(error),
            };
            let mut attachment = operation.intent.userdata.try_lock().map_err(|_| "remote.control_busy")?;
            attachment.as_mut().ok_or("component.user_data_intent_unavailable")?.release_result(&input.result_ref, config, work)?;
            Ok(Value::Null)
        }
        _ => Err("component.tool_unsupported".into()),
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn finalize_userdata_replace(port: &Arc<PortLease>, intent: &ToolIntent,
    call: &crate::component_userdata_bulk::CapturedUserDataCall,
    reference: &crate::component_userdata_bulk::UserDataStageReference,
    completion: &crate::native_files::NativeUploadCompletion) -> Result<Value, ClientError> {
    use yichen_contracts::{ComponentUserDataAtomicReplaceReferenceRequest, TransferActor};
    call.check_after_dispatch()?;
    let (_, scope, session) = port.native_file_context();
    if completion.descriptor.identity.source_id != scope.workspace_id
        || completion.descriptor.identity.idempotency_key != call.operation_id()
        || completion.receipt.identity != completion.descriptor.identity
        || completion.receipt.size_bytes != u64::from(reference.size_bytes)
        || completion.receipt.sha256 != reference.sha256
        || !matches!(&completion.receipt.actor, TransferActor::ServerMember { member_id, device_id }
            if session.member_id.as_ref() == Some(member_id) && device_id == &session.device_id) {
        return Err("remote.mutation_effect_uncertain".into());
    }
    let prepared_fingerprint = completion.userdata_prepared_fingerprint.as_ref()
        .ok_or("remote.mutation_effect_uncertain")?;
    let request = ComponentUserDataAtomicReplaceReferenceRequest { contract_version: 1,
        component_id: call.component_id().to_owned(), instance_id: call.instance_id().to_owned(),
        relative_path: call.relative_path().to_owned(), transfer_identity: completion.descriptor.identity.clone(),
        prepared_fingerprint: prepared_fingerprint.clone() };
    request.validate().map_err(|_| "remote.mutation_effect_uncertain")?;
    let value = serde_json::to_value(request).map_err(|_| "remote.mutation_effect_uncertain")?;
    if intent.invocation.get().is_none() {
        let invocation = port.route.prepare("component.user_data_atomic_replace_reference", Some(value.clone()))?;
        intent.invocation.set(invocation).map_err(|_| "remote.idempotency_conflict")?;
    }
    let invocation = intent.invocation.get().expect("prepared once under original intent inflight guard");
    if invocation.arguments.get("request") != Some(&value) { return Err("remote.idempotency_conflict".into()); }
    let result = port.route.invoke_prepared::<Value>(invocation).and_then(|value| {
        call.check_after_dispatch().map_err(|_| "remote.mutation_effect_uncertain")?;
        if value != json!({"applied":true}) { return Err("remote.mutation_effect_uncertain".into()); }
        Ok(value)
    });
    if result.as_ref().is_err_and(|error| unresolved(error.code())) {
        intent.uncertain.store(true, Ordering::Release);
    }
    result
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn validate_call_id(call_id: &str) -> Result<(), ClientError> {
    if call_id.is_empty() || call_id.len() > 96
        || !call_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')) {
        return Err("component.port_request_invalid".into());
    }
    Ok(())
}

pub(super) fn execute_tool(
    port: &Arc<PortLease>,
    request_id: &str,
    method: &str,
    args: &Value,
    _work: &mut Option<NativeWork>,
) -> Result<Value, ClientError> {
    if !port.is_current() { return Err("remote.request_context_changed".into()); }
    let operation = ToolMethod::parse(method).ok_or("component.tool_unsupported")?;
    let request = wire_request(operation, args, &port.instance.component_id, &port.instance.instance_id)?;
    if !operation.mutation() {
        let invocation = port.route.prepare(operation.action(), Some(request))?;
        let result = port.route.invoke_prepared::<Value>(&invocation)?;
        if !port.is_current() { return Err("remote.request_context_changed".into()); }
        return validate_response(operation, args, &port.instance.component_id, result);
    }
    let intent = port.tool_state.begin(request_id, method, args, || {
        port.route.prepare(operation.action(), Some(request))
    })?;
    let result = port.route.invoke_prepared::<Value>(intent.intent.invocation.get().expect("legacy tool prepared at reservation"))
        .and_then(|value| {
            if !port.is_current() { return Err("remote.mutation_effect_uncertain".into()); }
            validate_response(operation, args, &port.instance.component_id, value)
                .map_err(|_| "remote.mutation_effect_uncertain".into())
        });
    intent.finish(&result);
    result
}

/// Only the canonical upload completion closure calls this fixed adapter.
/// It is not a renderer method, and its identity is not a caller grant.
pub(super) fn finalize_component_asset(
    port: &Arc<PortLease>,
    identity: &UnifiedTransferIdentity,
    asset_id: &str,
    expected_sha256: &str,
    expected_size: u64,
) -> Result<LlmToolboxAssetBinding, ClientError> {
    port.check_captured_source()?;
    identity.validate().map_err(|_| "transfer.invalid_request")?;
    if identity.source_id != port.native_file_context().1.workspace_id {
        return Err("remote.request_context_changed".into());
    }
    let schema = &definition(tools::SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID)?
        .input_schema["properties"]["asset_id"];
    if !jsonschema::is_valid(schema, &json!(asset_id)) {
        return Err("component.port_request_invalid".into());
    }
    let request = json!({"contract_version":1,"instance_id":port.instance.instance_id,
        "asset_id":asset_id,"transfer_identity":identity});
    // Same original transfer and requested asset, not same bytes or file name.
    let operation_id = format!("asset_{:x}", Sha256::digest(
        serde_json::to_vec(&(identity, asset_id)).map_err(|_| "transfer.invalid_request")?));
    let intent = port.tool_state.begin(&operation_id, "assetFinalize", &request, || {
        port.route.prepare("component.file_picker.prepare_asset_reference", Some(request.clone()))
    })?;
    let result = port.route.invoke_prepared::<Value>(intent.intent.invocation.get().expect("asset finalize prepared at reservation")).and_then(|value| {
        port.check_captured_source().map_err(|_| "remote.mutation_effect_uncertain")?;
        validate_finalized_binding(&value, asset_id, expected_sha256, expected_size)?;
        Ok(value)
    });
    intent.finish(&result);
    serde_json::from_value(result?).map_err(|_| "remote.capability_response_invalid".into())
}

fn validate_finalized_binding(value: &Value, asset_id: &str, expected_sha256: &str, expected_size: u64) -> Result<(), ClientError> {
    let binding: LlmToolboxAssetBinding = serde_json::from_value(value.clone())
        .map_err(|_| "remote.mutation_effect_uncertain")?;
    binding.validate().map_err(|_| "remote.mutation_effect_uncertain")?;
    if binding.asset_id != asset_id || binding.handle.sha256 != expected_sha256
        || binding.handle.size_bytes != expected_size
    { return Err("remote.mutation_effect_uncertain".into()); }
    Ok(())
}

fn wire_request(
    operation: ToolMethod,
    args: &Value,
    component: &str,
    instance: &str,
) -> Result<Value, ClientError> {
    match operation {
        ToolMethod::Support => {
            decode::<Empty>(args)?;
            Ok(json!({"instance_id":instance}))
        }
        ToolMethod::UserDataDelete => {
            let path: UserDataPath = decode(args)?;
            let schema_input = json!({"component_id":component,"instance_id":instance,"relative_path":path.relative_path});
            validate_input(operation, &schema_input)?;
            let mut request = schema_input;
            request["contract_version"] = json!(1);
            Ok(request)
        }
        ToolMethod::AnnotationList | ToolMethod::AnnotationUpsert | ToolMethod::AnnotationDelete => {
            let input: AnnotationArguments = decode(args)?;
            input.object.validate(component)?;
            let mut schema_input = input.input.clone();
            let object = schema_input.as_object_mut().ok_or("component.port_request_invalid")?;
            if object.contains_key("component_id") || object.contains_key("instance_id") {
                return Err("component.port_request_invalid".into());
            }
            object.insert("component_id".into(), json!(component));
            object.insert("instance_id".into(), json!(instance));
            validate_input(operation, &schema_input)?;
            Ok(json!({"contract_version":1,"component_id":component,"instance_id":instance,
                "object":input.object,"input":input.input}))
        }
        ToolMethod::AdmissionStatus => {
            let input: AdmissionStatusArguments = decode(args)?;
            let schema = &definition(tools::LLM_WORKBENCH_TASK_SUBMIT_TOOL_ID)?
                .input_schema["properties"]["caller_idempotency_key"];
            if !jsonschema::is_valid(schema, &json!(input.caller_idempotency_key)) {
                return Err("component.port_request_invalid".into());
            }
            task_request(args, component, instance)
        }
        _ => {
            validate_input(operation, args)?;
            task_request(args, component, instance)
        }
    }
}

fn task_request(args: &Value, component: &str, instance: &str) -> Result<Value, ClientError> {
    let request = RemoteComponentTaskRequest {
        contract_version: 2, component_id: component.to_owned(), instance_id: instance.to_owned(), request: args.clone(),
    };
    request.validate().map_err(|_| "component.port_request_invalid")?;
    serde_json::to_value(request).map_err(|_| "component.port_request_invalid".into())
}

fn validate_input(operation: ToolMethod, input: &Value) -> Result<(), ClientError> {
    let definition = definition(operation.tool_id().ok_or("component.tool_unsupported")?)?;
    if !jsonschema::is_valid(&definition.input_schema, input) {
        return Err("component.port_request_invalid".into());
    }
    Ok(())
}

fn definition(tool_id: &str) -> Result<&'static YichenToolDefinition, ClientError> {
    // Cache the original registered definitions, never a second catalog or schema.
    static PACKAGES: OnceLock<Vec<YichenToolPackage>> = OnceLock::new();
    PACKAGES.get_or_init(tools::standard_tool_packages).iter().flat_map(|package| &package.tools)
        .find(|definition| definition.tool_id == tool_id).ok_or_else(|| "component.tool_unsupported".into())
}

fn validate_response(operation: ToolMethod, args: &Value, component: &str, value: Value) -> Result<Value, ClientError> {
    if serde_json::to_vec(&value).map_err(|_| "remote.capability_response_invalid")?.len() > super::port::MAX_MESSAGE_BYTES {
        return Err("remote.capability_response_invalid".into());
    }
    if let Some(tool_id) = operation.tool_id() {
        if !jsonschema::is_valid(&definition(tool_id)?.output_schema, &value) {
            return Err("remote.capability_response_invalid".into());
        }
    }
    match operation {
        ToolMethod::Support => {
            let support: RemoteComponentStandardToolSupport = serde_json::from_value(value.clone())
                .map_err(|_| "remote.capability_response_invalid")?;
            support.validate().map_err(|_| "remote.capability_response_invalid")?;
            if support.component_id != component { return Err("remote.capability_response_binding_invalid".into()); }
        }
        ToolMethod::TaskSubmit | ToolMethod::TaskGet | ToolMethod::TaskList | ToolMethod::TaskCancel
        | ToolMethod::ReportPull | ToolMethod::ReportAck | ToolMethod::AdmissionStatus => {
            let expected = match operation {
                ToolMethod::TaskSubmit => "llm.task.submit.result",
                ToolMethod::TaskGet => "llm.task.get.result",
                ToolMethod::TaskList => "llm.task.list.result",
                ToolMethod::TaskCancel => "llm.task.cancel.result",
                ToolMethod::ReportPull => "llm.task.terminal-report.pull.result",
                ToolMethod::ReportAck => "llm.task.terminal-report.ack.result",
                _ => "llm.task.admission-status.result",
            };
            if value.get("schema_version").and_then(Value::as_str) != Some("2.0")
                || value.get("operation").and_then(Value::as_str) != Some(expected)
                || ["caller_idempotency_key", "execution_ref", "report_ref"].iter().any(|key| {
                    args.get(*key).is_some_and(|expected| value.get(*key) != Some(expected))
                        && !matches!(operation, ToolMethod::ReportPull)
                })
            { return Err("remote.capability_response_binding_invalid".into()); }
        }
        _ => {}
    }
    Ok(value)
}

fn decode<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, ClientError> {
    serde_json::from_value(value.clone()).map_err(|_| "component.port_request_invalid".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDataPath { relative_path: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDataBulkPath { call_id: String, relative_path: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDataStageBegin { call_id: String, relative_path: String, size_bytes: u32 }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDataStageChunk { call_id: String, stage_ref: String, offset: u32, bytes: Vec<u8> }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDataStageSeal { call_id: String, stage_ref: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDataStageApply { call_id: String, stage_ref: String, prepared_fingerprint: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDataResultRead { call_id: String, result_ref: String, offset: u32, max_bytes: u32 }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDataResultRelease { call_id: String, result_ref: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnnotationArguments { object: AnnotationObject, input: Value }
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnnotationObject { kind: AnnotationObjectKind, sha256: String }
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AnnotationObjectKind { ReaderDocumentSha256, VideoContentSha256 }
impl AnnotationObject {
    fn validate(&self, component: &str) -> Result<(), ClientError> {
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || !matches!((component, &self.kind),
                ("yichen.reader", AnnotationObjectKind::ReaderDocumentSha256)
                | ("yichen.video_player", AnnotationObjectKind::VideoContentSha256))
        { return Err("component.member_annotation_object_invalid".into()); }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdmissionStatusArguments { caller_idempotency_key: String }

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::RemoteRequestEffect;

    fn invocation(key: &str) -> WorkspaceRemoteCapabilityInvokeRequest {
        WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: "captured-workspace".into(), content_id: "yichen.reader".into(),
            action: "component.user_data_atomic_replace".into(), effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some(key.into()), arguments: json!({"client_session_id":"captured-nonce","mutation_sequence":1}),
        }
    }

    #[test]
    fn finite_payloads_inject_only_captured_instance_and_reuse_original_schemas() {
        let request = wire_request(ToolMethod::UserDataDelete, &json!({"relative_path":"notes.json"}), "yichen.reader", "captured-instance").unwrap();
        assert_eq!(request, json!({"contract_version":1,"component_id":"yichen.reader","instance_id":"captured-instance","relative_path":"notes.json"}));
        for args in [json!({"relative_path":"notes.json","instance_id":"owner-normal"}),
            json!({"relative_path":"notes.json","member_id":"owner"}), json!({"relative_path":"C:\\owner"})] {
            assert!(wire_request(ToolMethod::UserDataDelete, &args, "yichen.reader", "captured-instance").is_err());
        }
        assert!(!is_tool_method("invoke"));
        assert!(!is_tool_method("ownerFileRead"));
        for old_raw in ["userDataRead", "userDataList", "userDataAtomicReplace"] {
            assert!(!is_tool_method(old_raw));
        }
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        for finite in ["userDataBulkRead", "userDataBulkList", "userDataReplaceSealed"] {
            assert!(is_userdata_bulk_method(finite));
        }
        assert!(wire_request(ToolMethod::TaskGet, &json!({"execution_ref":format!("task:{}", "a".repeat(64)),"caller":"owner"}), "yichen.reader", "captured-instance").is_err());
    }

    #[test]
    fn annotation_objects_are_real_component_specific_hashes_and_input_is_closed() {
        let args = json!({"object":{"kind":"reader_document_sha256","sha256":"a".repeat(64)},
            "input":{"cursor":null,"limit":50,"include_deleted":false}});
        assert!(wire_request(ToolMethod::AnnotationList, &args, "yichen.reader", "captured-instance").is_ok());
        assert!(wire_request(ToolMethod::AnnotationList, &args, "yichen.video_player", "captured-instance").is_err());
        let mut invalid = args;
        invalid["input"]["actor"] = json!("owner");
        assert!(wire_request(ToolMethod::AnnotationList, &invalid, "yichen.reader", "captured-instance").is_err());
    }

    #[test]
    fn only_same_unresolved_operation_reuses_wire_key_and_distinct_operations_do_not_merge() {
        let state = ToolPortState::default();
        let args = json!({"relative_path":"notes.json","bytes":[1]});
        let operation = state.begin("r1", "userDataAtomicReplace", &args, || Ok(invocation("original-key"))).unwrap();
        assert!(state.begin("r1", "userDataAtomicReplace", &args, || unreachable!()).is_err());
        operation.finish(&Err("remote.component_operation_pending".into()));
        drop(operation);
        let retry = state.begin("r1", "userDataAtomicReplace", &args, || unreachable!()).unwrap();
        assert_eq!(retry.intent.invocation.get().unwrap().idempotency_key.as_deref(), Some("original-key"));
        let independent = state.begin("r2", "userDataAtomicReplace", &args, || Ok(invocation("independent-key"))).unwrap();
        assert_eq!(independent.intent.invocation.get().unwrap().idempotency_key.as_deref(), Some("independent-key"));
        retry.finish(&Ok(json!({"applied":true})));
        drop(retry);
        independent.finish(&Ok(json!({"applied":true})));
        drop(independent);
        assert!(state.intents.lock().unwrap().is_empty());
        let next = state.begin("r1", "userDataAtomicReplace", &args, || Ok(invocation("new-terminal-key"))).unwrap();
        assert_eq!(next.intent.invocation.get().unwrap().idempotency_key.as_deref(), Some("new-terminal-key"));
    }

    #[test]
    fn unresolved_slots_are_bounded_and_cannot_retarget_original_body() {
        let state = ToolPortState::default();
        for index in 0..MAX_OPERATION_INTENTS {
            let operation = state.begin(&format!("r{index}"), "userDataDelete", &json!({"relative_path":"notes.json"}), || Ok(invocation("original-key"))).unwrap();
            operation.finish(&Err("remote.component_operation_pending".into()));
        }
        assert!(state.begin("overflow", "userDataDelete", &json!({"relative_path":"notes.json"}), || unreachable!()).is_err());
        assert!(state.begin("r0", "userDataDelete", &json!({"relative_path":"other.json"}), || unreachable!()).is_err());
    }

    #[test]
    fn finalized_asset_metadata_must_match_real_completion_before_original_intent_can_retire() {
        let digest = "a".repeat(64);
        let binding = json!({"asset_id":"asset-1","handle":{"handle_id":"held-asset",
            "kind":"file","mime_type":"application/octet-stream","display_name":"synthetic.bin",
            "size_bytes":1,"sha256":digest,"expires_at_unix_ms":10}});
        assert!(validate_finalized_binding(&binding, "asset-1", &digest, 1).is_ok());
        for (asset, hash, size) in [("asset-2", digest.as_str(), 1), ("asset-1", "wrong", 1), ("asset-1", digest.as_str(), 2)] {
            let rejected = validate_finalized_binding(&binding, asset, hash, size);
            assert_eq!(rejected.unwrap_err().code(), "remote.mutation_effect_uncertain");
        }
        let state = ToolPortState::default();
        let operation = state.begin("original-upload", "assetFinalize", &binding, || Ok(invocation("original-finalize-key"))).unwrap();
        operation.finish(&Err("remote.mutation_effect_uncertain".into()));
        drop(operation);
        let result = state.begin("original-upload", "assetFinalize", &binding, || unreachable!());
        assert!(result.is_err_and(|error| error.code() == "remote.mutation_effect_uncertain"));
        assert_eq!(state.intents.lock().unwrap()["original-upload"].invocation.get().unwrap().idempotency_key.as_deref(), Some("original-finalize-key"));
    }
}
