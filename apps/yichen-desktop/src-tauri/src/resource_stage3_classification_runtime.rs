use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::State;
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, LLM_WORKBENCH_RUN_SCHEMA_VERSION,
    LlmWorkbenchRunExecutionProfile, LlmWorkbenchRunReference, LlmWorkbenchRunState,
    LlmWorkbenchRunSubmitRequest, RESOURCE_STAGE3_CLASSIFICATION_CANVAS_OPERATION,
    RESOURCE_STAGE3_CLASSIFICATION_DELETE_OPERATION,
    RESOURCE_STAGE3_CLASSIFICATION_DESIGN_START_OPERATION,
    RESOURCE_STAGE3_CLASSIFICATION_DESIGN_STATUS_OPERATION,
    RESOURCE_STAGE3_CLASSIFICATION_LIST_OPERATION, ResourceStage3ClassificationDeleteRequest,
    ResourceStage3ClassificationDeleteResult, ResourceStage3ClassificationDesignStartRequest,
    ResourceStage3ClassificationDesignStatus, ResourceStage3SliceClassificationCanvas,
    ResourceStage3SliceClassificationCatalog, ResourceStage3SliceClassificationDefinition,
    ResourceStage3SlicePipelineEdge, ResourceStage3SlicePipelineNode, ResourceStage3SliceToolKind,
    Retryability, TraceContext,
};
use yichen_resource::stage3::{
    Stage3ClassificationDesignRunSnapshot, Stage3ClassificationDesignService,
    Stage3ClassificationDesignSubmission, Stage3ClassificationDesignWorkbenchPort,
    Stage3ClassificationRegistry, Stage3ClassificationRegistryError,
    Stage3ClassificationRegistryErrorKind, Stage3ClassificationWorkbenchError,
};

use crate::auth::DesktopIdentityState;
use crate::ipc;
use crate::llm_workbench::{DesktopLlmWorkbenchRuntimeBridge, DesktopLlmWorkbenchState};
use crate::resource_manager::{
    authentication_required, failed, identity_unavailable, runtime_unavailable, validate_request,
};
use crate::resource_stage3_knowledge_runtime::{WorkbenchJsonShape, parse_unique_workbench_json};

const CLASSIFICATION_ORIGIN_ID: &str = "resource_stage3_classification";

#[derive(Clone)]
pub struct DesktopResourceStage3ClassificationState {
    managed_root: Arc<PathBuf>,
    operation: Arc<Mutex<()>>,
}

impl DesktopResourceStage3ClassificationState {
    #[must_use]
    pub fn new(resource_manager_root: PathBuf) -> Self {
        Self {
            managed_root: Arc::new(resource_manager_root.join("stage3-classification-owners")),
            operation: Arc::new(Mutex::new(())),
        }
    }

    pub(crate) fn registry(&self, owner_id: &str) -> Stage3ClassificationRegistry {
        let owner_key = hex::encode(Sha256::digest(owner_id.as_bytes()));
        Stage3ClassificationRegistry::new(self.managed_root.join(owner_key))
    }

    pub(crate) fn active_slice_classification_ids_for_admission(
        &self,
        owner_id: &str,
    ) -> Result<BTreeSet<String>, &'static str> {
        let _operation = match self.operation.try_lock() {
            Ok(operation) => operation,
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err("resource.database_index.admission_busy");
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err("resource.stage3.classification_storage_failed");
            }
        };
        self.registry(owner_id)
            .list()
            .map_err(|error| error.code())
            .map(|catalog| {
                catalog
                    .definitions
                    .into_iter()
                    .map(|definition| definition.classification_id)
                    .collect()
            })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stage3ClassificationCanvasRequest {
    pub classification_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stage3ClassificationDesignStatusRequest {
    pub request_id: String,
}

#[derive(Debug)]
enum ClassificationRuntimeError {
    Registry(Stage3ClassificationRegistryError),
    Unavailable,
}

impl From<Stage3ClassificationRegistryError> for ClassificationRuntimeError {
    fn from(error: Stage3ClassificationRegistryError) -> Self {
        Self::Registry(error)
    }
}

struct DesktopStage3ClassificationWorkbench {
    owner_id: String,
    runtime: DesktopLlmWorkbenchRuntimeBridge,
}

impl DesktopStage3ClassificationWorkbench {
    fn new(owner_id: String, runtime: DesktopLlmWorkbenchRuntimeBridge) -> Self {
        Self { owner_id, runtime }
    }
}

impl Stage3ClassificationDesignWorkbenchPort for DesktopStage3ClassificationWorkbench {
    fn submit(
        &mut self,
        request: Stage3ClassificationDesignSubmission,
    ) -> Result<(), Stage3ClassificationWorkbenchError> {
        let trace = ipc::fresh_trace().map_err(|code| workbench_error(code, true))?;
        let allowed_tools = request
            .allowed_tools
            .iter()
            .map(|tool| match tool {
                ResourceStage3SliceToolKind::NarrativeHierarchy => "narrative_hierarchy",
                ResourceStage3SliceToolKind::ArgumentOutline => "argument_outline",
                ResourceStage3SliceToolKind::InstructionalUnits => "instructional_units",
            })
            .collect::<Vec<_>>()
            .join(", ");
        let goal = format!(
            "{} Return one JSON object containing only tool_kind, nodes, and edges. tool_kind must be one of: {allowed_tools}. Return exactly five nodes, one for each kind: source_text, llm_pattern_recognition, deterministic_slice_tool, llm_semantic_metadata, slice_output. Every node must include node_id, kind, label, instruction, and tool_kind. For source_text and slice_output, instruction and tool_kind are both the exact string \"暂无\". For each LLM node, instruction is a concrete non-empty instruction and tool_kind is \"暂无\". For deterministic_slice_tool, instruction is \"暂无\" and tool_kind equals the top-level tool_kind. Use \"暂无\" only for these inapplicable members; never use null, string \"null\", an empty string, or omit a member. edges contain only from_node_id and to_node_id and form one acyclic source-to-output path. Do not return classification identity, display name, purpose, or essential; the host owns them.",
            request.prompt,
        );
        let run_request = LlmWorkbenchRunSubmitRequest {
            schema_version: LLM_WORKBENCH_RUN_SCHEMA_VERSION.to_owned(),
            run_id: request.workbench_run_id.clone(),
            goal,
            execution_profile: Some(LlmWorkbenchRunExecutionProfile::SingleResponse),
            context: None,
            task_files: Vec::new(),
            asset_bindings: Vec::new(),
            channel_id: None,
            model_id: None,
            definition_fingerprint: None,
            required_capabilities: Vec::new(),
            parameters: json!({
                "max_output_tokens": 4_096,
                "features": {"thinking": false},
            }),
            tool_packages: Vec::new(),
        };
        let snapshot = self
            .runtime
            .submit_run_for_actor_with_origin(
                &self.owner_id,
                &trace,
                &run_request,
                &json!({
                    "kind": "resource",
                    "source_id": CLASSIFICATION_ORIGIN_ID,
                    "display_label": "Stage 3 classification design",
                }),
            )
            .map_err(|error| {
                workbench_error(
                    &error.code,
                    matches!(
                        error.retryability,
                        Retryability::Automatic | Retryability::AfterCondition
                    ),
                )
            })?;
        if snapshot.run_id != request.workbench_run_id {
            return Err(workbench_error(
                "resource.stage3.classification_workbench_run_mismatch",
                false,
            ));
        }
        Ok(())
    }

    fn status(
        &mut self,
        workbench_run_id: &str,
    ) -> Result<Stage3ClassificationDesignRunSnapshot, Stage3ClassificationWorkbenchError> {
        let trace = ipc::fresh_trace().map_err(|code| workbench_error(code, true))?;
        let snapshot = self
            .runtime
            .get_run_for_actor(
                &self.owner_id,
                &trace,
                &LlmWorkbenchRunReference {
                    run_id: workbench_run_id.to_owned(),
                },
            )
            .map_err(|error| {
                workbench_error(
                    &error.code,
                    matches!(
                        error.retryability,
                        Retryability::Automatic | Retryability::AfterCondition
                    ),
                )
            })?;
        Ok(match snapshot.state {
            LlmWorkbenchRunState::Planning => Stage3ClassificationDesignRunSnapshot::Queued,
            LlmWorkbenchRunState::Running
            | LlmWorkbenchRunState::Reviewing
            | LlmWorkbenchRunState::Cancelling => Stage3ClassificationDesignRunSnapshot::Running,
            LlmWorkbenchRunState::Succeeded => {
                match parse_classification_definition(snapshot.final_output.as_ref()) {
                    Ok(definition) => Stage3ClassificationDesignRunSnapshot::Succeeded(definition),
                    Err(()) => Stage3ClassificationDesignRunSnapshot::Failed {
                        code: "resource.stage3.classification_candidate_invalid".to_owned(),
                        message: "Workbench returned invalid classification JSON.".to_owned(),
                        retryable: false,
                    },
                }
            }
            LlmWorkbenchRunState::Failed => Stage3ClassificationDesignRunSnapshot::Failed {
                code: "resource.stage3.classification_workbench_failed".to_owned(),
                message: "Workbench classification design failed.".to_owned(),
                retryable: false,
            },
            LlmWorkbenchRunState::Cancelled => Stage3ClassificationDesignRunSnapshot::Failed {
                code: "resource.stage3.classification_workbench_cancelled".to_owned(),
                message: "Workbench classification design was cancelled.".to_owned(),
                retryable: false,
            },
        })
    }
}

#[tauri::command]
pub async fn resource_manager_stage3_classification_list(
    identity: State<'_, DesktopIdentityState>,
    runtime: State<'_, DesktopResourceStage3ClassificationState>,
    request: CommandEnvelope<serde_json::Value>,
) -> Result<CommandResponseEnvelope<ResourceStage3SliceClassificationCatalog>, &'static str> {
    let trace = validate_request(&request, RESOURCE_STAGE3_CLASSIFICATION_LIST_OPERATION)?;
    if request
        .payload
        .as_object()
        .is_none_or(|payload| !payload.is_empty())
    {
        return failed(
            trace,
            request.command_id,
            "resource.stage3.classification_request_invalid",
            ErrorCategory::Validation,
            Retryability::Never,
        );
    }
    let owner_id = match authenticated_owner(&identity) {
        Ok(owner_id) => owner_id,
        Err(OwnerError::Required) => return authentication_required(trace, request.command_id),
        Err(OwnerError::Unavailable) => return identity_unavailable(trace, request.command_id),
    };
    let command_id = request.command_id;
    let runtime = runtime.inner().clone();
    complete_registry_command(trace, command_id, move || {
        with_registry(&runtime, &owner_id, |registry| registry.list())
    })
    .await
}

#[tauri::command]
pub async fn resource_manager_stage3_classification_canvas(
    identity: State<'_, DesktopIdentityState>,
    runtime: State<'_, DesktopResourceStage3ClassificationState>,
    request: CommandEnvelope<Stage3ClassificationCanvasRequest>,
) -> Result<CommandResponseEnvelope<ResourceStage3SliceClassificationCanvas>, &'static str> {
    let trace = validate_request(&request, RESOURCE_STAGE3_CLASSIFICATION_CANVAS_OPERATION)?;
    let owner_id = match authenticated_owner(&identity) {
        Ok(owner_id) => owner_id,
        Err(OwnerError::Required) => return authentication_required(trace, request.command_id),
        Err(OwnerError::Unavailable) => return identity_unavailable(trace, request.command_id),
    };
    let command_id = request.command_id;
    let classification_id = request.payload.classification_id;
    let runtime = runtime.inner().clone();
    complete_registry_command(trace, command_id, move || {
        with_registry(&runtime, &owner_id, |registry| {
            registry.canvas(&classification_id)
        })
    })
    .await
}

#[tauri::command]
pub async fn resource_manager_stage3_classification_design_start(
    identity: State<'_, DesktopIdentityState>,
    llm_workbench: State<'_, DesktopLlmWorkbenchState>,
    runtime: State<'_, DesktopResourceStage3ClassificationState>,
    request: CommandEnvelope<ResourceStage3ClassificationDesignStartRequest>,
) -> Result<CommandResponseEnvelope<ResourceStage3ClassificationDesignStatus>, &'static str> {
    let trace = validate_request(
        &request,
        RESOURCE_STAGE3_CLASSIFICATION_DESIGN_START_OPERATION,
    )?;
    let owner_id = match authenticated_owner(&identity) {
        Ok(owner_id) => owner_id,
        Err(OwnerError::Required) => return authentication_required(trace, request.command_id),
        Err(OwnerError::Unavailable) => return identity_unavailable(trace, request.command_id),
    };
    let command_id = request.command_id;
    let design_request = request.payload;
    let workbench = llm_workbench.runtime_bridge();
    let runtime = runtime.inner().clone();
    complete_registry_command(trace, command_id, move || {
        with_registry(&runtime, &owner_id, |registry| {
            Stage3ClassificationDesignService::new(
                registry,
                DesktopStage3ClassificationWorkbench::new(owner_id.clone(), workbench),
            )
            .start(design_request)
        })
    })
    .await
}

#[tauri::command]
pub async fn resource_manager_stage3_classification_design_status(
    identity: State<'_, DesktopIdentityState>,
    llm_workbench: State<'_, DesktopLlmWorkbenchState>,
    runtime: State<'_, DesktopResourceStage3ClassificationState>,
    request: CommandEnvelope<Stage3ClassificationDesignStatusRequest>,
) -> Result<CommandResponseEnvelope<ResourceStage3ClassificationDesignStatus>, &'static str> {
    let trace = validate_request(
        &request,
        RESOURCE_STAGE3_CLASSIFICATION_DESIGN_STATUS_OPERATION,
    )?;
    let owner_id = match authenticated_owner(&identity) {
        Ok(owner_id) => owner_id,
        Err(OwnerError::Required) => return authentication_required(trace, request.command_id),
        Err(OwnerError::Unavailable) => return identity_unavailable(trace, request.command_id),
    };
    let now_unix_ms = match ipc::unix_time_ms() {
        Ok(value) => value.max(1),
        Err(_) => return runtime_unavailable(trace, request.command_id),
    };
    let command_id = request.command_id;
    let request_id = request.payload.request_id;
    let workbench = llm_workbench.runtime_bridge();
    let runtime = runtime.inner().clone();
    complete_registry_command(trace, command_id, move || {
        with_registry(&runtime, &owner_id, |registry| {
            Stage3ClassificationDesignService::new(
                registry,
                DesktopStage3ClassificationWorkbench::new(owner_id.clone(), workbench),
            )
            .status(&request_id, now_unix_ms)
        })
    })
    .await
}

#[tauri::command]
pub async fn resource_manager_stage3_classification_delete(
    identity: State<'_, DesktopIdentityState>,
    runtime: State<'_, DesktopResourceStage3ClassificationState>,
    request: CommandEnvelope<ResourceStage3ClassificationDeleteRequest>,
) -> Result<CommandResponseEnvelope<ResourceStage3ClassificationDeleteResult>, &'static str> {
    let trace = validate_request(&request, RESOURCE_STAGE3_CLASSIFICATION_DELETE_OPERATION)?;
    let owner_id = match authenticated_owner(&identity) {
        Ok(owner_id) => owner_id,
        Err(OwnerError::Required) => return authentication_required(trace, request.command_id),
        Err(OwnerError::Unavailable) => return identity_unavailable(trace, request.command_id),
    };
    let command_id = request.command_id;
    let classification_id = request.payload.classification_id;
    let runtime = runtime.inner().clone();
    complete_registry_command(trace, command_id, move || {
        with_registry(&runtime, &owner_id, |registry| {
            registry.delete(&classification_id)
        })
    })
    .await
}

fn with_registry<T>(
    runtime: &DesktopResourceStage3ClassificationState,
    owner_id: &str,
    action: impl FnOnce(Stage3ClassificationRegistry) -> Result<T, Stage3ClassificationRegistryError>,
) -> Result<T, ClassificationRuntimeError> {
    let _operation = runtime
        .operation
        .lock()
        .map_err(|_| ClassificationRuntimeError::Unavailable)?;
    action(runtime.registry(owner_id)).map_err(Into::into)
}

async fn complete_registry_command<T: Send + 'static>(
    trace: TraceContext,
    command_id: String,
    operation: impl FnOnce() -> Result<T, ClassificationRuntimeError> + Send + 'static,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    match tauri::async_runtime::spawn_blocking(operation).await {
        Ok(Ok(result)) => CommandResponseEnvelope::succeeded(trace, command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Ok(Err(ClassificationRuntimeError::Registry(error))) => {
            classification_registry_failure(trace, command_id, error)
        }
        Ok(Err(ClassificationRuntimeError::Unavailable)) | Err(_) => {
            runtime_unavailable(trace, command_id)
        }
    }
}

fn classification_registry_failure<T>(
    trace: TraceContext,
    command_id: String,
    error: Stage3ClassificationRegistryError,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let (category, retryability) = match error.kind() {
        Stage3ClassificationRegistryErrorKind::InvalidInput => {
            (ErrorCategory::Validation, Retryability::Never)
        }
        Stage3ClassificationRegistryErrorKind::NotFound => {
            (ErrorCategory::NotFound, Retryability::Manual)
        }
        Stage3ClassificationRegistryErrorKind::Conflict => {
            (ErrorCategory::Conflict, Retryability::AfterCondition)
        }
        Stage3ClassificationRegistryErrorKind::Storage => (
            ErrorCategory::DependencyUnavailable,
            Retryability::AfterCondition,
        ),
    };
    failed(trace, command_id, error.code(), category, retryability)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage3ClassificationModelOutput {
    tool_kind: ResourceStage3SliceToolKind,
    nodes: Vec<ResourceStage3SlicePipelineNode>,
    edges: Vec<ResourceStage3SlicePipelineEdge>,
}

fn parse_classification_definition(
    final_output: Option<&serde_json::Value>,
) -> Result<ResourceStage3SliceClassificationDefinition, ()> {
    let text = final_output
        .and_then(|value| value.get("data"))
        .and_then(|value| value.get("text"))
        .and_then(serde_json::Value::as_str)
        .ok_or(())?;
    let mut value = parse_unique_workbench_json::<Value>(text, WorkbenchJsonShape::Object)?;
    lower_classification_missing_sentinels(&mut value)?;
    let output: Stage3ClassificationModelOutput = serde_json::from_value(value).map_err(|_| ())?;
    Ok(ResourceStage3SliceClassificationDefinition {
        classification_id: "model.placeholder".to_owned(),
        display_name: "Host owned".to_owned(),
        purpose: "Host owned".to_owned(),
        essential: false,
        tool_kind: output.tool_kind,
        nodes: output.nodes,
        edges: output.edges,
    })
}

fn lower_classification_missing_sentinels(value: &mut Value) -> Result<(), ()> {
    let nodes = value
        .get_mut("nodes")
        .and_then(Value::as_array_mut)
        .ok_or(())?;
    for node in nodes {
        let node = node.as_object_mut().ok_or(())?;
        for member in ["instruction", "tool_kind"] {
            let value = node.get_mut(member).ok_or(())?;
            if value.as_str() == Some("暂无") {
                *value = Value::Null;
            } else if value.is_null()
                || value
                    .as_str()
                    .is_some_and(|value| value.trim().is_empty() || value == "null")
            {
                return Err(());
            }
        }
    }
    Ok(())
}

fn workbench_error(message: &str, retryable: bool) -> Stage3ClassificationWorkbenchError {
    Stage3ClassificationWorkbenchError {
        message: message.to_owned(),
        retryable,
    }
}

enum OwnerError {
    Required,
    Unavailable,
}

fn authenticated_owner(identity: &DesktopIdentityState) -> Result<String, OwnerError> {
    match identity.authenticated_person_id() {
        Ok(Some(owner_id)) => Ok(owner_id),
        Ok(None) => Err(OwnerError::Required),
        Err(_) => Err(OwnerError::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_parser_accepts_one_fenced_object_and_lowers_exact_sentinels() {
        let text = r#"```json
        {
          "tool_kind":"argument_outline",
          "nodes":[
            {"node_id":"source","kind":"source_text","label":"Source","instruction":"暂无","tool_kind":"暂无"},
            {"node_id":"pattern","kind":"llm_pattern_recognition","label":"Pattern","instruction":"Find demonstrated headings.","tool_kind":"暂无"},
            {"node_id":"slice","kind":"deterministic_slice_tool","label":"Slice","instruction":"暂无","tool_kind":"argument_outline"},
            {"node_id":"metadata","kind":"llm_semantic_metadata","label":"Metadata","instruction":"Summarize each slice.","tool_kind":"暂无"},
            {"node_id":"output","kind":"slice_output","label":"Output","instruction":"暂无","tool_kind":"暂无"}
          ],
          "edges":[
            {"from_node_id":"source","to_node_id":"pattern"},
            {"from_node_id":"pattern","to_node_id":"slice"},
            {"from_node_id":"slice","to_node_id":"metadata"},
            {"from_node_id":"metadata","to_node_id":"output"}
          ]
        }
        ```"#;
        let output = json!({"data": {"text": text}});
        let parsed = parse_classification_definition(Some(&output)).expect("fenced result");
        assert_eq!(
            parsed.tool_kind,
            ResourceStage3SliceToolKind::ArgumentOutline
        );
        assert!(parsed.nodes[0].instruction.is_none());
        assert!(parsed.nodes[0].tool_kind.is_none());
        assert_eq!(parsed.classification_id, "model.placeholder");
    }

    #[test]
    fn classification_parser_rejects_ambiguous_or_missing_optional_encoding() {
        for instruction in [r#""null""#, r#"""#, "null"] {
            let text = format!(
                r#"{{"tool_kind":"argument_outline","nodes":[{{"node_id":"source","kind":"source_text","label":"Source","instruction":{instruction},"tool_kind":"暂无"}}],"edges":[]}}"#
            );
            let output = json!({"data": {"text": text}});
            assert!(parse_classification_definition(Some(&output)).is_err());
        }
    }
}
