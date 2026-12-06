use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::validation::{validate_identifier, validate_namespace};
use crate::{ContractValidationError, ErrorEnvelope};

pub const LLM_TOOLBOX_SUBMIT_OPERATION: &str = "llm.submit";
pub const LLM_TOOLBOX_RESOLVE_ROUTE_OPERATION: &str = "llm.resolve_route";
pub const LLM_TOOLBOX_ROUTE_CATALOG_OPERATION: &str = "llm.route_catalog";
pub const LLM_TOOLBOX_POLL_OPERATION: &str = "llm.poll";
pub const LLM_TOOLBOX_CANCEL_OPERATION: &str = "llm.cancel";
pub const LLM_TOOLBOX_RELEASE_SESSION_OPERATION: &str = "llm.research_session.release";
pub const LLM_TOOLBOX_MAX_REQUEST_BYTES: usize = 262_144;
pub const LLM_TOOLBOX_MAX_RESULT_BYTES: usize = 1_048_576;
pub const LLM_TOOLBOX_MAX_ROUTE_CATALOG_ENTRIES: usize = 4_096;
pub const LLM_TOOLBOX_MAX_ASSET_BINDINGS: usize = 16;
pub const LLM_TOOLBOX_MAX_IMAGE_ASSET_BYTES: u64 = 20 * 1_048_576;
pub const LLM_TOOLBOX_MAX_FILE_ASSET_BYTES: u64 = 64 * 1_048_576;
pub const LLM_TOOLBOX_MAX_AUDIO_ASSET_BYTES: u64 = 128 * 1_048_576;
pub const LLM_TOOLBOX_MAX_VIDEO_ASSET_BYTES: u64 = 512 * 1_048_576;
pub const LLM_TOOLBOX_MAX_TOTAL_INPUT_ASSET_BYTES: u64 = 512 * 1_048_576;
pub const LLM_TOOLBOX_MAX_OUTPUT_ARTIFACTS: usize = 8;
pub const LLM_TOOLBOX_MAX_TOTAL_OUTPUT_ARTIFACT_BYTES: u64 = 1_024 * 1_048_576;
pub const LLM_TOOLBOX_RESOLVED_ASSET_BINDINGS_KEY: &str = "_resolved_asset_bindings";
pub const LLM_TOOLBOX_RESOLVED_ARTIFACTS_KEY: &str = "_resolved_artifacts";
pub const LLM_TOOLBOX_CAPABILITY_AUDIO_INPUT: &str = "audio_input";
pub const LLM_TOOLBOX_CAPABILITY_FILE_INPUT: &str = "file_input";
pub const LLM_TOOLBOX_CAPABILITY_VIDEO_INPUT: &str = "video_input";
pub const LLM_TOOLBOX_CAPABILITY_VISION_INPUT: &str = "vision_input";
const LLM_TOOLBOX_WORKBENCH_SCHEDULING_KEYS: &[&str] = &[
    "agent_session_timeout_seconds",
    "completed_job_ttl_seconds",
    "default_tool_call_limit",
    "generation_read_timeout_seconds",
    "max_active_jobs",
    "max_attempts",
    "max_concurrent",
    "max_protocol_corrections",
    "max_result_bytes",
    "max_retries",
    "planner_max_attempts",
    "provider_turn_timeout_seconds",
    "queue_capacity",
    "request_timeout_seconds",
    "retries",
    "reviewer_max_attempts",
    "timeout_ms",
    "worker_max_attempts",
    "worker_threads",
];
pub const LLM_TOOLBOX_CONTROLLED_CAPABILITIES: &[&str] = &[
    LLM_TOOLBOX_CAPABILITY_AUDIO_INPUT,
    "cpu",
    LLM_TOOLBOX_CAPABILITY_FILE_INPUT,
    "local",
    "reasoning",
    "resource_classification",
    "resource_stage2_indexing",
    "resource_stage3_knowledge",
    "streaming",
    "structured_output",
    "tool_calling",
    LLM_TOOLBOX_CAPABILITY_VIDEO_INPUT,
    LLM_TOOLBOX_CAPABILITY_VISION_INPUT,
    "web_search",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmToolboxOperation {
    Chat,
    Embedding,
    Rerank,
    ImageGeneration,
    VideoGeneration,
    SpeechToText,
    TextToSpeech,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxRoute {
    pub channel_id: String,
    pub model_id: String,
    pub definition_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxRouteRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_fingerprint: Option<String>,
    pub operation: LlmToolboxOperation,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxSubmitRequest {
    pub job_id: String,
    pub step_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_fingerprint: Option<String>,
    pub operation: LlmToolboxOperation,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_capabilities: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub input: serde_json::Value,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxRouteCatalogRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxRouteCatalogEntry {
    pub channel_id: String,
    pub model_id: String,
    pub operation: LlmToolboxOperation,
    pub definition_fingerprint: String,
    pub capabilities: Vec<String>,
    pub enabled: bool,
    pub invocable: bool,
    pub unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxRouteCatalogSnapshot {
    pub schema_version: String,
    pub catalog_version: String,
    pub default_chat_route: Option<LlmToolboxRoute>,
    pub routes: Vec<LlmToolboxRouteCatalogEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxJobRef {
    pub job_id: String,
    pub step_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxReleaseSessionRequest {
    pub job_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxReleaseSessionResult {
    pub job_id: String,
    pub released: bool,
    pub released_snapshots: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxSubmission {
    pub job_id: String,
    pub step_id: String,
    pub llm_task_id: String,
    pub resolved_route: LlmToolboxRoute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmToolboxPollState {
    Pending,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxPollResult {
    pub job_id: String,
    pub step_id: String,
    pub state: LlmToolboxPollState,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown> | null"))]
    pub output: Option<serde_json::Value>,
    pub error: Option<ErrorEnvelope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_interrupted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources_released: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancellation_diagnostic: Option<String>,
}

impl LlmToolboxSubmitRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_job_ref(&self.job_id, &self.step_id)?;
        validate_optional_route(
            &self.channel_id,
            &self.model_id,
            &self.definition_fingerprint,
        )?;
        validate_required_capabilities(&self.required_capabilities)?;
        if self.channel_id.is_none() && self.operation != LlmToolboxOperation::Chat {
            return Err(ContractValidationError::new(
                "llm_toolbox_route",
                "only chat requests may use the default route",
            ));
        }
        if !self.input.is_object() || !self.parameters.is_object() {
            return Err(ContractValidationError::new(
                "llm_toolbox_request",
                "input and parameters must be objects",
            ));
        }
        validate_external_tool_boundary(&self.input, &self.parameters, self.operation)?;
        let bytes = serde_json::to_vec(self)
            .map_err(|_| ContractValidationError::new("llm_toolbox_request", "must serialize"))?;
        if bytes.len() > LLM_TOOLBOX_MAX_REQUEST_BYTES {
            return Err(ContractValidationError::new(
                "llm_toolbox_request",
                "exceeds the private request limit",
            ));
        }
        Ok(())
    }

    /// Validates a request at the public module-to-Workbench submission edge.
    ///
    /// `validate` remains able to decode historical durable requests. Those
    /// records may contain obsolete caller timeout fields, but they cannot be
    /// submitted through a production adapter because every submission edge
    /// must use this stricter validation.
    pub fn validate_external(&self) -> Result<(), ContractValidationError> {
        self.validate()?;
        validate_external_scheduling_controls(&self.parameters)?;
        validate_external_media_parts(&self.input, self.operation)
    }

    /// Returns caller requirements plus capabilities inferred from host-issued
    /// asset kinds. Callers do not need to understand Workbench route policy.
    pub fn effective_required_capabilities(&self) -> Result<Vec<String>, ContractValidationError> {
        validate_required_capabilities(&self.required_capabilities)?;
        let input = self.input.as_object().ok_or_else(|| {
            ContractValidationError::new("llm_toolbox_request.input", "must be an object")
        })?;
        let inferred = validate_input_assets(input, self.operation)?;
        Ok(self
            .required_capabilities
            .iter()
            .cloned()
            .chain(inferred)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect())
    }

    /// Removes scheduling controls written by pre-Workbench-ownership durable
    /// request records. Callers must use this only after loading trusted legacy
    /// state; public submission adapters must reject these fields instead.
    pub fn migrate_legacy_external_scheduling_controls(&mut self) -> bool {
        let Some(parameters) = self.parameters.as_object_mut() else {
            return false;
        };
        let mut changed = false;
        for key in LLM_TOOLBOX_WORKBENCH_SCHEDULING_KEYS {
            changed |= parameters.remove(*key).is_some();
        }
        if let Some(provider_options) = parameters
            .get_mut("provider_options")
            .and_then(serde_json::Value::as_object_mut)
        {
            for key in LLM_TOOLBOX_WORKBENCH_SCHEDULING_KEYS {
                changed |= provider_options.remove(*key).is_some();
            }
        }
        changed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmToolboxAssetKind {
    Image,
    Audio,
    Video,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxAssetHandle {
    pub handle_id: String,
    pub kind: LlmToolboxAssetKind,
    pub mime_type: String,
    pub display_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
    pub sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxAssetBinding {
    pub asset_id: String,
    pub handle: LlmToolboxAssetHandle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxAssetReferencePart {
    #[cfg_attr(feature = "typescript", ts(type = "\"asset_ref\""))]
    pub r#type: String,
    pub asset_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmToolboxOutputArtifact {
    pub asset_id: String,
    pub handle_id: String,
    pub kind: LlmToolboxAssetKind,
    pub mime_type: String,
    pub display_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
    pub sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_url: Option<String>,
}

fn validate_external_scheduling_controls(
    parameters: &serde_json::Value,
) -> Result<(), ContractValidationError> {
    let parameters_object = parameters.as_object().expect("validated object");
    if LLM_TOOLBOX_WORKBENCH_SCHEDULING_KEYS
        .iter()
        .any(|key| parameters_object.contains_key(*key))
        || parameters_object
            .get("provider_options")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|provider_options| {
                LLM_TOOLBOX_WORKBENCH_SCHEDULING_KEYS
                    .iter()
                    .any(|key| provider_options.contains_key(*key))
            })
    {
        return Err(ContractValidationError::new(
            "llm_toolbox_request.scheduling",
            "callers cannot submit workbench scheduling controls",
        ));
    }
    Ok(())
}

fn validate_external_media_parts(
    input: &serde_json::Value,
    operation: LlmToolboxOperation,
) -> Result<(), ContractValidationError> {
    if operation != LlmToolboxOperation::Chat {
        return Ok(());
    }
    let input = input.as_object().expect("validated object");
    let messages = input
        .get("messages")
        .and_then(serde_json::Value::as_array)
        .expect("validated chat messages");
    for message in messages {
        let Some(parts) = message.get("content").and_then(serde_json::Value::as_array) else {
            continue;
        };
        for part in parts {
            let Some(part) = part.as_object() else {
                return Err(ContractValidationError::new(
                    "llm_toolbox_request.messages",
                    "chat content parts must be canonical objects",
                ));
            };
            match part.get("type").and_then(serde_json::Value::as_str) {
                Some("text")
                    if part.len() == 2 && part.get("text").is_some_and(|v| v.is_string()) => {}
                Some("asset_ref") => {}
                _ => {
                    return Err(ContractValidationError::new(
                        "llm_toolbox_request.messages",
                        "public media input must use host-issued asset_ref bindings",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_external_tool_boundary(
    input: &serde_json::Value,
    parameters: &serde_json::Value,
    operation: LlmToolboxOperation,
) -> Result<(), ContractValidationError> {
    const TOOL_KEYS: &[&str] = &[
        "allowed_tools",
        "enabled_tools",
        "function_call",
        "functions",
        "tool_call_id",
        "tool_calls",
        "tool_choice",
        "tool_definitions",
        "tool_prompt",
        "tool_protocol",
        "tool_registry",
        "tools",
    ];
    const PROVIDER_REQUEST_KEYS: &[&str] = &[
        "documents",
        "enable_search",
        "input",
        "messages",
        "model",
        "prompt",
        "query",
        "search_options",
        "stream",
        "web_search_options",
    ];
    const PROVIDER_OPTION_ONLY_KEYS: &[&str] = &[
        "max_output_tokens",
        "max_tokens",
        "response_format",
        "temperature",
        "top_p",
    ];
    let input_object = input.as_object().expect("validated object");
    let parameters_object = parameters.as_object().expect("validated object");
    validate_input_assets(input_object, operation)?;
    if TOOL_KEYS
        .iter()
        .any(|key| input_object.contains_key(*key) || parameters_object.contains_key(*key))
        || PROVIDER_REQUEST_KEYS
            .iter()
            .any(|key| parameters_object.contains_key(*key))
    {
        return Err(ContractValidationError::new(
            "llm_toolbox_request.tools",
            "callers cannot submit tools or provider request controls",
        ));
    }
    if let Some(provider_options) = parameters_object.get("provider_options") {
        let Some(provider_options) = provider_options.as_object() else {
            return Err(ContractValidationError::new(
                "llm_toolbox_request.provider_options",
                "must be an object",
            ));
        };
        if TOOL_KEYS
            .iter()
            .chain(PROVIDER_REQUEST_KEYS)
            .chain(PROVIDER_OPTION_ONLY_KEYS)
            .any(|key| provider_options.contains_key(*key))
        {
            return Err(ContractValidationError::new(
                "llm_toolbox_request.provider_options",
                "cannot override tools or provider request controls",
            ));
        }
    }
    if let Some(features) = parameters_object.get("features") {
        let Some(features) = features.as_object() else {
            return Err(ContractValidationError::new(
                "llm_toolbox_request.features",
                "must be an object",
            ));
        };
        if features.iter().any(|(key, value)| {
            !matches!(key.as_str(), "thinking" | "web_search") || !value.is_boolean()
        }) {
            return Err(ContractValidationError::new(
                "llm_toolbox_request.features",
                "must contain supported boolean workbench features",
            ));
        }
    }
    if let Some(tool_budget) = parameters_object.get("tool_budget") {
        let valid = tool_budget
            .as_u64()
            .is_some_and(|value| (1..=8).contains(&value));
        if !valid {
            return Err(ContractValidationError::new(
                "llm_toolbox_request.tool_budget",
                "must be an integer from 1 through 8",
            ));
        }
    }
    if let Some(continuation) = parameters_object.get("continuation") {
        let Some(continuation) = continuation.as_object() else {
            return Err(ContractValidationError::new(
                "llm_toolbox_request.continuation",
                "must contain one parent_step_id",
            ));
        };
        if continuation.len() != 1 {
            return Err(ContractValidationError::new(
                "llm_toolbox_request.continuation",
                "must contain one parent_step_id",
            ));
        }
        let Some(parent_step_id) = continuation
            .get("parent_step_id")
            .and_then(serde_json::Value::as_str)
        else {
            return Err(ContractValidationError::new(
                "llm_toolbox_request.continuation",
                "must contain one parent_step_id",
            ));
        };
        validate_identifier("parent_step_id", parent_step_id)?;
    }
    if operation == LlmToolboxOperation::Chat {
        let Some(messages) = input_object
            .get("messages")
            .and_then(serde_json::Value::as_array)
        else {
            return Err(ContractValidationError::new(
                "llm_toolbox_request.messages",
                "chat messages must be an array",
            ));
        };
        for message in messages {
            let Some(message) = message.as_object() else {
                return Err(ContractValidationError::new(
                    "llm_toolbox_request.messages",
                    "messages must be objects",
                ));
            };
            if !matches!(
                message.get("role").and_then(serde_json::Value::as_str),
                Some("system" | "user" | "assistant")
            ) || TOOL_KEYS.iter().any(|key| message.contains_key(*key))
                || message.contains_key("name")
            {
                return Err(ContractValidationError::new(
                    "llm_toolbox_request.messages",
                    "external messages cannot carry tool state",
                ));
            }
            if message
                .get("content")
                .is_some_and(contains_workbench_control_marker)
            {
                return Err(ContractValidationError::new(
                    "llm_toolbox_request.messages",
                    "external messages cannot contain workbench control markers",
                ));
            }
        }
    }
    Ok(())
}

fn validate_input_assets(
    input: &serde_json::Map<String, serde_json::Value>,
    operation: LlmToolboxOperation,
) -> Result<BTreeSet<String>, ContractValidationError> {
    if input.contains_key(LLM_TOOLBOX_RESOLVED_ASSET_BINDINGS_KEY) {
        return Err(ContractValidationError::new(
            "llm_toolbox_request.resolved_assets",
            "callers cannot submit host-resolved asset paths",
        ));
    }
    let bindings = match input.get("asset_bindings") {
        None => Vec::new(),
        Some(value) => serde_json::from_value::<Vec<LlmToolboxAssetBinding>>(value.clone())
            .map_err(|_| {
                ContractValidationError::new(
                    "llm_toolbox_request.asset_bindings",
                    "must contain canonical host-issued asset bindings",
                )
            })?,
    };
    if bindings.len() > LLM_TOOLBOX_MAX_ASSET_BINDINGS {
        return Err(ContractValidationError::new(
            "llm_toolbox_request.asset_bindings",
            "exceeds the input asset count limit",
        ));
    }
    let mut by_id = BTreeMap::new();
    let mut handle_ids = BTreeSet::new();
    let mut total_bytes = 0_u64;
    for binding in &bindings {
        binding.validate()?;
        if by_id.insert(binding.asset_id.as_str(), binding).is_some()
            || !handle_ids.insert(binding.handle.handle_id.as_str())
        {
            return Err(ContractValidationError::new(
                "llm_toolbox_request.asset_bindings",
                "asset and handle identifiers must be unique",
            ));
        }
        total_bytes = total_bytes.saturating_add(binding.handle.size_bytes);
    }
    if total_bytes > LLM_TOOLBOX_MAX_TOTAL_INPUT_ASSET_BYTES {
        return Err(ContractValidationError::new(
            "llm_toolbox_request.asset_bindings",
            "exceeds the total input asset byte limit",
        ));
    }

    let mut referenced = BTreeSet::new();
    match operation {
        LlmToolboxOperation::Chat => {
            let Some(messages) = input.get("messages").and_then(serde_json::Value::as_array) else {
                return Err(ContractValidationError::new(
                    "llm_toolbox_request.messages",
                    "chat messages must be an array",
                ));
            };
            for message in messages {
                let Some(message) = message.as_object() else {
                    continue;
                };
                let role = message.get("role").and_then(serde_json::Value::as_str);
                let Some(parts) = message.get("content").and_then(serde_json::Value::as_array)
                else {
                    continue;
                };
                for part in parts {
                    let Some(part_object) = part.as_object() else {
                        continue;
                    };
                    if part_object.get("type").and_then(serde_json::Value::as_str)
                        != Some("asset_ref")
                    {
                        continue;
                    }
                    if role != Some("user") || part_object.len() != 2 {
                        return Err(ContractValidationError::new(
                            "llm_toolbox_request.asset_ref",
                            "asset references are allowed only in user messages",
                        ));
                    }
                    let reference =
                        serde_json::from_value::<LlmToolboxAssetReferencePart>(part.clone())
                            .map_err(|_| {
                                ContractValidationError::new(
                                    "llm_toolbox_request.asset_ref",
                                    "must contain one canonical asset reference",
                                )
                            })?;
                    reference.validate()?;
                    referenced.insert(reference.asset_id);
                }
            }
        }
        LlmToolboxOperation::SpeechToText => {
            let Some(asset_id) = input.get("asset_id").and_then(serde_json::Value::as_str) else {
                return Err(ContractValidationError::new(
                    "llm_toolbox_request.asset_id",
                    "speech_to_text requires one input asset",
                ));
            };
            validate_identifier("asset_id", asset_id)?;
            referenced.insert(asset_id.to_owned());
        }
        LlmToolboxOperation::ImageGeneration | LlmToolboxOperation::VideoGeneration => {
            if input
                .get("prompt")
                .and_then(serde_json::Value::as_str)
                .is_none_or(|value| value.trim().is_empty())
            {
                return Err(ContractValidationError::new(
                    "llm_toolbox_request.prompt",
                    "media generation requires a non-empty prompt",
                ));
            }
            if let Some(asset_ids) = input.get("asset_ids") {
                let Some(asset_ids) = asset_ids.as_array() else {
                    return Err(ContractValidationError::new(
                        "llm_toolbox_request.asset_ids",
                        "must be an array of asset identifiers",
                    ));
                };
                for asset_id in asset_ids {
                    let Some(asset_id) = asset_id.as_str() else {
                        return Err(ContractValidationError::new(
                            "llm_toolbox_request.asset_ids",
                            "must contain asset identifiers",
                        ));
                    };
                    validate_identifier("asset_id", asset_id)?;
                    if !referenced.insert(asset_id.to_owned()) {
                        return Err(ContractValidationError::new(
                            "llm_toolbox_request.asset_ids",
                            "must be unique",
                        ));
                    }
                }
            }
        }
        LlmToolboxOperation::TextToSpeech => {
            if input
                .get("text")
                .and_then(serde_json::Value::as_str)
                .is_none_or(|value| value.trim().is_empty())
            {
                return Err(ContractValidationError::new(
                    "llm_toolbox_request.text",
                    "text_to_speech requires non-empty text",
                ));
            }
        }
        LlmToolboxOperation::Embedding | LlmToolboxOperation::Rerank => {}
    }

    if referenced.len() != by_id.len()
        || referenced
            .iter()
            .any(|asset_id| !by_id.contains_key(asset_id.as_str()))
    {
        return Err(ContractValidationError::new(
            "llm_toolbox_request.asset_bindings",
            "every binding must be referenced exactly within the request input",
        ));
    }
    let mut inferred_capabilities = BTreeSet::new();
    for binding in bindings {
        inferred_capabilities.insert(binding.handle.kind.required_capability().to_owned());
        if operation == LlmToolboxOperation::SpeechToText
            && !matches!(
                binding.handle.kind,
                LlmToolboxAssetKind::Audio | LlmToolboxAssetKind::Video
            )
        {
            return Err(ContractValidationError::new(
                "llm_toolbox_request.asset_bindings",
                "speech_to_text requires an audio or video asset",
            ));
        }
    }
    Ok(inferred_capabilities)
}

impl LlmToolboxAssetKind {
    const fn max_input_bytes(self) -> u64 {
        match self {
            Self::Image => LLM_TOOLBOX_MAX_IMAGE_ASSET_BYTES,
            Self::Audio => LLM_TOOLBOX_MAX_AUDIO_ASSET_BYTES,
            Self::Video => LLM_TOOLBOX_MAX_VIDEO_ASSET_BYTES,
            Self::File => LLM_TOOLBOX_MAX_FILE_ASSET_BYTES,
        }
    }

    const fn required_capability(self) -> &'static str {
        match self {
            Self::Image => LLM_TOOLBOX_CAPABILITY_VISION_INPUT,
            Self::Audio => LLM_TOOLBOX_CAPABILITY_AUDIO_INPUT,
            Self::Video => LLM_TOOLBOX_CAPABILITY_VIDEO_INPUT,
            Self::File => LLM_TOOLBOX_CAPABILITY_FILE_INPUT,
        }
    }
}

impl LlmToolboxAssetHandle {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("handle_id", &self.handle_id)?;
        validate_asset_metadata(
            self.kind,
            &self.mime_type,
            &self.display_name,
            self.size_bytes,
            &self.sha256,
        )?;
        if self.expires_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must identify a finite host-issued lease",
            ));
        }
        Ok(())
    }
}

impl LlmToolboxAssetBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("asset_id", &self.asset_id)?;
        self.handle.validate()
    }
}

impl LlmToolboxAssetReferencePart {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.r#type != "asset_ref" {
            return Err(ContractValidationError::new(
                "asset_ref.type",
                "must be asset_ref",
            ));
        }
        validate_identifier("asset_id", &self.asset_id)
    }
}

impl LlmToolboxOutputArtifact {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("asset_id", &self.asset_id)?;
        validate_identifier("handle_id", &self.handle_id)?;
        validate_asset_metadata(
            self.kind,
            &self.mime_type,
            &self.display_name,
            self.size_bytes,
            &self.sha256,
        )?;
        if self.expires_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must identify a finite host-issued lease",
            ));
        }
        if self.access_url.as_ref().is_some_and(|url| {
            url.len() > 1_024
                || url
                    .chars()
                    .any(|character| character.is_whitespace() || character.is_control())
                || !(url.starts_with("http://yichen-asset.localhost/")
                    || url.starts_with("yichen-asset://localhost/"))
        }) {
            return Err(ContractValidationError::new(
                "access_url",
                "must use the managed Workbench asset protocol",
            ));
        }
        Ok(())
    }
}

fn validate_asset_metadata(
    kind: LlmToolboxAssetKind,
    mime_type: &str,
    display_name: &str,
    size_bytes: u64,
    sha256: &str,
) -> Result<(), ContractValidationError> {
    let mime_shape_valid = mime_type.len() <= 127
        && mime_type.is_ascii()
        && mime_type.split_once('/').is_some_and(|(major, minor)| {
            !major.is_empty()
                && !minor.is_empty()
                && !mime_type
                    .chars()
                    .any(|character| character.is_whitespace() || character.is_control())
        });
    let kind_matches = match kind {
        LlmToolboxAssetKind::Image => mime_type.starts_with("image/"),
        LlmToolboxAssetKind::Audio => mime_type.starts_with("audio/"),
        LlmToolboxAssetKind::Video => mime_type.starts_with("video/"),
        LlmToolboxAssetKind::File => {
            !mime_type.starts_with("image/")
                && !mime_type.starts_with("audio/")
                && !mime_type.starts_with("video/")
        }
    };
    if !mime_shape_valid || !kind_matches {
        return Err(ContractValidationError::new(
            "mime_type",
            "must be a canonical MIME type matching the asset kind",
        ));
    }
    if display_name.is_empty()
        || display_name.len() > 256
        || display_name != display_name.trim()
        || display_name
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\'))
    {
        return Err(ContractValidationError::new(
            "display_name",
            "must be a bounded file name without path components",
        ));
    }
    if size_bytes == 0 || size_bytes > kind.max_input_bytes() {
        return Err(ContractValidationError::new(
            "size_bytes",
            "must be within the asset kind byte limit",
        ));
    }
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ContractValidationError::new(
            "sha256",
            "must be 64 lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

fn contains_workbench_control_marker(value: &serde_json::Value) -> bool {
    const MARKERS: &[&str] = &[
        "WORKBENCH_PROTOCOL_CORRECTION",
        "WORKBENCH_TOOL_RESULT",
        "yichen-workbench-fixed-tools.v2",
        "yichen-workbench-dynamic-tools.v3",
    ];
    if let Some(text) = value.as_str() {
        return MARKERS.iter().any(|marker| text.contains(marker));
    }
    value.as_array().is_some_and(|parts| {
        parts.iter().any(|part| {
            part.get("text")
                .is_some_and(contains_workbench_control_marker)
        })
    })
}

impl LlmToolboxReleaseSessionRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("job_id", &self.job_id)
    }
}

impl LlmToolboxReleaseSessionResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("job_id", &self.job_id)?;
        if !self.released {
            return Err(ContractValidationError::new(
                "llm_toolbox_release_session.released",
                "a successful release receipt must be terminal",
            ));
        }
        Ok(())
    }
}

impl LlmToolboxRouteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_optional_route(
            &self.channel_id,
            &self.model_id,
            &self.definition_fingerprint,
        )?;
        validate_required_capabilities(&self.required_capabilities)?;
        if self.channel_id.is_none() && self.operation != LlmToolboxOperation::Chat {
            return Err(ContractValidationError::new(
                "llm_toolbox_route",
                "only chat requests may use the default route",
            ));
        }
        Ok(())
    }
}

impl LlmToolboxRoute {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("channel_id", &self.channel_id)?;
        validate_identifier("model_id", &self.model_id)?;
        validate_definition_fingerprint(&self.definition_fingerprint)
    }
}

impl LlmToolboxRouteCatalogRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        Ok(())
    }
}

impl LlmToolboxRouteCatalogEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("channel_id", &self.channel_id)?;
        validate_identifier("model_id", &self.model_id)?;
        validate_definition_fingerprint(&self.definition_fingerprint)?;
        validate_catalog_capabilities(&self.capabilities)?;
        match (&self.unavailable_reason, self.invocable) {
            (None, true) => {}
            (Some(reason), false) => validate_namespace("unavailable_reason", reason)?,
            _ => {
                return Err(ContractValidationError::new(
                    "llm_toolbox_route_catalog_entry",
                    "invocable and unavailable_reason must be consistent",
                ));
            }
        }
        if !self.enabled && self.invocable {
            return Err(ContractValidationError::new(
                "llm_toolbox_route_catalog_entry",
                "a disabled route cannot be invocable",
            ));
        }
        Ok(())
    }
}

impl LlmToolboxRouteCatalogSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != "1.0" {
            return Err(ContractValidationError::new(
                "llm_toolbox_route_catalog.schema_version",
                "must be 1.0",
            ));
        }
        validate_definition_fingerprint(&self.catalog_version)?;
        if self.routes.len() > LLM_TOOLBOX_MAX_ROUTE_CATALOG_ENTRIES {
            return Err(ContractValidationError::new(
                "llm_toolbox_route_catalog.routes",
                "exceeds the route catalog entry limit",
            ));
        }
        let mut previous: Option<(&str, &str, &str)> = None;
        for route in &self.routes {
            route.validate()?;
            let key = (
                route.channel_id.as_str(),
                route.model_id.as_str(),
                operation_name(route.operation),
            );
            if previous.is_some_and(|previous| previous >= key) {
                return Err(ContractValidationError::new(
                    "llm_toolbox_route_catalog.routes",
                    "must be sorted and unique",
                ));
            }
            previous = Some(key);
        }
        if let Some(default_route) = &self.default_chat_route {
            default_route.validate()?;
            if !self.routes.iter().any(|route| {
                route.channel_id == default_route.channel_id
                    && route.model_id == default_route.model_id
                    && route.operation == LlmToolboxOperation::Chat
                    && route.definition_fingerprint == default_route.definition_fingerprint
            }) {
                return Err(ContractValidationError::new(
                    "llm_toolbox_route_catalog.default_chat_route",
                    "must identify a route in this snapshot",
                ));
            }
        }
        if serde_json::to_vec(self).map_or(true, |bytes| bytes.len() > LLM_TOOLBOX_MAX_RESULT_BYTES)
        {
            return Err(ContractValidationError::new(
                "llm_toolbox_route_catalog",
                "exceeds the private result limit",
            ));
        }
        Ok(())
    }
}

fn validate_optional_route(
    channel_id: &Option<String>,
    model_id: &Option<String>,
    definition_fingerprint: &Option<String>,
) -> Result<(), ContractValidationError> {
    match (channel_id, model_id) {
        (Some(channel_id), Some(model_id)) => {
            validate_identifier("channel_id", channel_id)?;
            validate_identifier("model_id", model_id)?;
            if let Some(fingerprint) = definition_fingerprint {
                validate_definition_fingerprint(fingerprint)?;
            }
            Ok(())
        }
        (None, None) if definition_fingerprint.is_none() => Ok(()),
        _ => Err(ContractValidationError::new(
            "llm_toolbox_route",
            "channel_id and model_id must be supplied together",
        )),
    }
}

fn validate_definition_fingerprint(value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ContractValidationError::new(
            "definition_fingerprint",
            "must be 64 lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

fn validate_required_capabilities(values: &[String]) -> Result<(), ContractValidationError> {
    if values.len() > LLM_TOOLBOX_CONTROLLED_CAPABILITIES.len() {
        return Err(ContractValidationError::new(
            "required_capabilities",
            "exceeds the capability limit",
        ));
    }
    validate_sorted_capability_ids(values, false)
}

fn validate_catalog_capabilities(values: &[String]) -> Result<(), ContractValidationError> {
    validate_sorted_capability_ids(values, true)
}

fn validate_sorted_capability_ids(
    values: &[String],
    require_controlled: bool,
) -> Result<(), ContractValidationError> {
    let mut previous: Option<&str> = None;
    for value in values {
        if value.is_empty()
            || value.len() > 64
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            || previous.is_some_and(|previous| previous >= value.as_str())
            || (require_controlled
                && !LLM_TOOLBOX_CONTROLLED_CAPABILITIES.contains(&value.as_str()))
        {
            return Err(ContractValidationError::new(
                "capabilities",
                "must be sorted, unique controlled capability identifiers",
            ));
        }
        previous = Some(value);
    }
    Ok(())
}

const fn operation_name(operation: LlmToolboxOperation) -> &'static str {
    match operation {
        LlmToolboxOperation::Chat => "chat",
        LlmToolboxOperation::Embedding => "embedding",
        LlmToolboxOperation::Rerank => "rerank",
        LlmToolboxOperation::ImageGeneration => "image_generation",
        LlmToolboxOperation::VideoGeneration => "video_generation",
        LlmToolboxOperation::SpeechToText => "speech_to_text",
        LlmToolboxOperation::TextToSpeech => "text_to_speech",
    }
}

impl LlmToolboxJobRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_job_ref(&self.job_id, &self.step_id)
    }
}

impl LlmToolboxSubmission {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_job_ref(&self.job_id, &self.step_id)?;
        validate_identifier("llm_task_id", &self.llm_task_id)?;
        self.resolved_route.validate()
    }
}

impl LlmToolboxPollResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_job_ref(&self.job_id, &self.step_id)?;
        if let Some(output) = &self.output {
            if !output.is_object()
                || serde_json::to_vec(output)
                    .map_or(true, |bytes| bytes.len() > LLM_TOOLBOX_MAX_RESULT_BYTES)
            {
                return Err(ContractValidationError::new(
                    "llm_toolbox_result.output",
                    "must be a bounded object",
                ));
            }
            validate_output_artifacts(output.as_object().expect("validated object"))?;
        }
        if let Some(error) = &self.error {
            error.validate()?;
        }
        if self.cancellation_diagnostic.as_ref().is_some_and(|code| {
            code.is_empty()
                || code.len() > 128
                || !code.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'.' | b'_' | b'-')
                })
        }) {
            return Err(ContractValidationError::new(
                "llm_toolbox_result.cancellation_diagnostic",
                "must be a bounded stable code",
            ));
        }
        if self.provider_interrupted.is_some() != self.resources_released.is_some() {
            return Err(ContractValidationError::new(
                "llm_toolbox_result.cancellation",
                "provider interruption and resource release results must be reported together",
            ));
        }
        if self.cancellation_diagnostic.is_some() && self.provider_interrupted.is_none() {
            return Err(ContractValidationError::new(
                "llm_toolbox_result.cancellation",
                "a cancellation diagnostic requires the provider cleanup receipt",
            ));
        }
        let consistent = match self.state {
            LlmToolboxPollState::Pending | LlmToolboxPollState::Cancelled => {
                self.output.is_none() && self.error.is_none()
            }
            LlmToolboxPollState::Succeeded => self.output.is_some() && self.error.is_none(),
            LlmToolboxPollState::Failed => self.output.is_none() && self.error.is_some(),
        };
        if !consistent {
            return Err(ContractValidationError::new(
                "llm_toolbox_result",
                "state does not match output or error",
            ));
        }
        Ok(())
    }
}

fn validate_output_artifacts(
    output: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), ContractValidationError> {
    if output.contains_key(LLM_TOOLBOX_RESOLVED_ARTIFACTS_KEY) {
        return Err(ContractValidationError::new(
            "llm_toolbox_result.resolved_artifacts",
            "private artifact paths cannot cross the public poll boundary",
        ));
    }
    let Some(value) = output.get("artifacts") else {
        return Ok(());
    };
    let artifacts = serde_json::from_value::<Vec<LlmToolboxOutputArtifact>>(value.clone())
        .map_err(|_| {
            ContractValidationError::new(
                "llm_toolbox_result.artifacts",
                "must contain canonical host-issued output artifacts",
            )
        })?;
    if artifacts.len() > LLM_TOOLBOX_MAX_OUTPUT_ARTIFACTS {
        return Err(ContractValidationError::new(
            "llm_toolbox_result.artifacts",
            "exceeds the output artifact count limit",
        ));
    }
    let mut asset_ids = BTreeSet::new();
    let mut handle_ids = BTreeSet::new();
    let mut total_bytes = 0_u64;
    for artifact in artifacts {
        artifact.validate()?;
        if !asset_ids.insert(artifact.asset_id) || !handle_ids.insert(artifact.handle_id) {
            return Err(ContractValidationError::new(
                "llm_toolbox_result.artifacts",
                "asset and handle identifiers must be unique",
            ));
        }
        total_bytes = total_bytes.saturating_add(artifact.size_bytes);
    }
    if total_bytes > LLM_TOOLBOX_MAX_TOTAL_OUTPUT_ARTIFACT_BYTES {
        return Err(ContractValidationError::new(
            "llm_toolbox_result.artifacts",
            "exceeds the total output artifact byte limit",
        ));
    }
    Ok(())
}

fn validate_job_ref(job_id: &str, step_id: &str) -> Result<(), ContractValidationError> {
    validate_identifier("job_id", job_id)?;
    validate_identifier("step_id", step_id)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn request(channel_id: Option<&str>, model_id: Option<&str>) -> LlmToolboxSubmitRequest {
        LlmToolboxSubmitRequest {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
            channel_id: channel_id.map(str::to_owned),
            model_id: model_id.map(str::to_owned),
            definition_fingerprint: None,
            operation: LlmToolboxOperation::Chat,
            required_capabilities: Vec::new(),
            input: json!({"messages": [{"role": "user", "content": "hello"}]}),
            parameters: json!({}),
        }
    }

    #[test]
    fn submit_route_is_either_explicit_or_fully_unspecified() {
        assert!(request(None, None).validate().is_ok());
        assert!(
            request(Some("openai"), Some("chat-model"))
                .validate()
                .is_ok()
        );
        assert!(request(Some("openai"), None).validate().is_err());
        assert!(request(None, Some("chat-model")).validate().is_err());
    }

    #[test]
    fn unspecified_route_is_omitted_from_the_wire_request() {
        let value = serde_json::to_value(request(None, None)).expect("serialize request");
        assert!(value.get("channel_id").is_none());
        assert!(value.get("model_id").is_none());
        assert!(value.get("required_capabilities").is_none());
    }

    #[test]
    fn older_wire_requests_default_to_no_required_capabilities() {
        let value = json!({
            "job_id": "job-1",
            "step_id": "step-1",
            "operation": "chat",
            "input": {"messages": [{"role": "user", "content": "hello"}]},
            "parameters": {}
        });
        let request: LlmToolboxSubmitRequest =
            serde_json::from_value(value).expect("deserialize legacy request");
        assert!(request.required_capabilities.is_empty());
    }

    #[test]
    fn route_resolution_accepts_default_or_explicit_intent_only() {
        let mut request = LlmToolboxRouteRequest {
            channel_id: None,
            model_id: None,
            definition_fingerprint: None,
            operation: LlmToolboxOperation::Chat,
            required_capabilities: Vec::new(),
        };
        assert!(request.validate().is_ok());
        request.channel_id = Some("openai".to_owned());
        assert!(request.validate().is_err());
        request.model_id = Some("chat-model".to_owned());
        assert!(request.validate().is_ok());

        request.channel_id = None;
        request.model_id = None;
        request.operation = LlmToolboxOperation::Embedding;
        assert!(request.validate().is_err());
    }

    #[test]
    fn submission_requires_the_concrete_resolved_route() {
        let submission = LlmToolboxSubmission {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
            llm_task_id: "task-1".to_owned(),
            resolved_route: LlmToolboxRoute {
                channel_id: "openai".to_owned(),
                model_id: "chat-model".to_owned(),
                definition_fingerprint: "a".repeat(64),
            },
        };
        assert!(submission.validate().is_ok());
    }

    #[test]
    fn route_catalog_is_sorted_bounded_and_links_the_default() {
        let route = LlmToolboxRouteCatalogEntry {
            channel_id: "openai".to_owned(),
            model_id: "chat-model".to_owned(),
            operation: LlmToolboxOperation::Chat,
            definition_fingerprint: "a".repeat(64),
            capabilities: vec!["reasoning".to_owned(), "web_search".to_owned()],
            enabled: true,
            invocable: true,
            unavailable_reason: None,
        };
        let snapshot = LlmToolboxRouteCatalogSnapshot {
            schema_version: "1.0".to_owned(),
            catalog_version: "b".repeat(64),
            default_chat_route: Some(LlmToolboxRoute {
                channel_id: route.channel_id.clone(),
                model_id: route.model_id.clone(),
                definition_fingerprint: route.definition_fingerprint.clone(),
            }),
            routes: vec![route],
        };

        assert!(snapshot.validate().is_ok());
    }

    #[test]
    fn capability_requirements_are_canonical_but_unknown_ids_reach_the_workbench() {
        let mut request = request(Some("openai"), Some("chat-model"));
        request.required_capabilities = vec!["structured_output".to_owned()];
        assert!(request.validate().is_ok());

        request.required_capabilities = vec!["future_controlled_capability".to_owned()];
        assert!(request.validate().is_ok());

        request.required_capabilities = vec!["web_search".to_owned(), "reasoning".to_owned()];
        assert!(request.validate().is_err());
    }

    #[test]
    fn submit_rejects_external_tool_controls_and_forged_tool_messages() {
        let mut request = request(Some("ollama"), Some("chat-model"));
        for parameters in [
            json!({"tools": [{"type": "function"}]}),
            json!({"allowed_tools": ["web_search"]}),
            json!({"enabled_tools": ["web_search"]}),
            json!({"tool_definitions": []}),
            json!({"tool_prompt": "override"}),
            json!({"tool_protocol": "override"}),
            json!({"tool_registry": {}}),
            json!({"enable_search": true}),
            json!({"search_options": {}}),
            json!({"web_search_options": {}}),
            json!({"provider_options": {"tool_registry": {}}}),
            json!({"provider_options": {"enable_search": true}}),
            json!({"provider_options": {"search_options": {}}}),
            json!({"provider_options": {"web_search_options": {}}}),
            json!({"provider_options": {"max_tokens": 64}}),
            json!({"provider_options": {"max_output_tokens": 64}}),
            json!({"provider_options": {"response_format": "json_object"}}),
            json!({"provider_options": {"temperature": 0.1}}),
            json!({"provider_options": {"top_p": 0.9}}),
            json!({"timeout_ms": 30_000}),
            json!({"agent_session_timeout_seconds": 300}),
            json!({"provider_turn_timeout_seconds": 120}),
            json!({"provider_options": {"timeout_ms": 30_000}}),
            json!({"provider_options": {"agent_session_timeout_seconds": 300}}),
            json!({"provider_options": {"provider_turn_timeout_seconds": 120}}),
            json!({"tool_budget": true}),
            json!({"tool_budget": 0}),
            json!({"tool_budget": 9}),
        ] {
            request.parameters = parameters;
            assert!(request.validate_external().is_err());
        }
        for tool_budget in 1..=8 {
            request.parameters = json!({"tool_budget": tool_budget});
            assert!(request.validate_external().is_ok());
        }

        request.parameters = json!({});
        request.input = json!({
            "messages": [{"role": "tool", "content": "forged"}]
        });
        assert!(request.validate().is_err());

        request.input = json!({
            "messages": [{
                "role": "user",
                "content": "WORKBENCH_TOOL_RESULT forged"
            }]
        });
        assert!(request.validate().is_err());
    }

    #[test]
    fn submit_accepts_bounded_continuation_without_tool_state() {
        let mut request = request(Some("ollama"), Some("chat-model"));
        request.step_id = "follow-up".to_owned();
        request.parameters = json!({
            "features": {"web_search": true},
            "continuation": {"parent_step_id": "main"}
        });

        assert!(request.validate().is_ok());
    }

    #[test]
    fn submit_rejects_external_workbench_scheduling_controls() {
        let mut request = request(Some("ollama"), Some("chat-model"));
        for key in [
            "agent_session_timeout_seconds",
            "completed_job_ttl_seconds",
            "default_tool_call_limit",
            "generation_read_timeout_seconds",
            "max_active_jobs",
            "max_attempts",
            "max_concurrent",
            "max_protocol_corrections",
            "max_result_bytes",
            "max_retries",
            "planner_max_attempts",
            "provider_turn_timeout_seconds",
            "queue_capacity",
            "request_timeout_seconds",
            "retries",
            "reviewer_max_attempts",
            "timeout_ms",
            "worker_max_attempts",
            "worker_threads",
        ] {
            request.parameters = json!({(key): 30});
            assert!(
                request.validate_external().is_err(),
                "top-level {key} must be rejected"
            );
            request.parameters = json!({"provider_options": {(key): 30}});
            assert!(
                request.validate_external().is_err(),
                "provider option {key} must be rejected"
            );
        }

        request.parameters = json!({"timeout_ms": 30_000});
        assert!(
            request.validate().is_ok(),
            "historical durable requests remain structurally readable"
        );
    }

    #[test]
    fn legacy_scheduling_migration_is_explicit_and_preserves_provider_options() {
        let mut request = request(Some("ollama"), Some("chat-model"));
        request.parameters = json!({
            "timeout_ms": 1_200_000,
            "temperature": 0.1,
            "provider_options": {
                "provider_turn_timeout_seconds": 120,
                "think": false
            }
        });

        assert!(request.validate_external().is_err());
        assert!(request.migrate_legacy_external_scheduling_controls());
        assert!(request.validate_external().is_ok());
        assert_eq!(request.parameters["temperature"], json!(0.1));
        assert_eq!(
            request.parameters["provider_options"],
            json!({"think": false})
        );
        assert!(!request.migrate_legacy_external_scheduling_controls());
    }

    #[test]
    fn submit_validates_route_neutral_thinking_feature() {
        let mut request = request(Some("ollama"), Some("chat-model"));
        request.parameters = json!({
            "features": {"web_search": true, "thinking": false}
        });
        assert!(request.validate().is_ok());

        request.parameters = json!({"features": {"thinking": "false"}});
        assert!(request.validate().is_err());
        request.parameters = json!({"features": {"unknown": false}});
        assert!(request.validate().is_err());
    }

    #[test]
    fn release_session_contract_is_job_scoped_and_terminal() {
        let request = LlmToolboxReleaseSessionRequest {
            job_id: "resource-research-1".to_owned(),
        };
        assert!(request.validate().is_ok());
        let result = LlmToolboxReleaseSessionResult {
            job_id: request.job_id,
            released: true,
            released_snapshots: 2,
        };
        assert!(result.validate().is_ok());
    }

    #[test]
    fn poll_accepts_cancellation_progress_and_terminal_release_receipts() {
        let mut result = LlmToolboxPollResult {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
            state: LlmToolboxPollState::Pending,
            output: None,
            error: None,
            provider_interrupted: Some(false),
            resources_released: Some(false),
            cancellation_diagnostic: Some("llm.provider_abort_in_progress".to_owned()),
        };
        assert!(result.validate().is_ok());

        result.state = LlmToolboxPollState::Cancelled;
        result.provider_interrupted = Some(true);
        result.resources_released = Some(true);
        result.cancellation_diagnostic = Some("llm.ollama_abort_and_unload_completed".to_owned());
        assert!(result.validate().is_ok());
    }

    #[test]
    fn poll_rejects_partial_release_receipts_and_accepts_terminal_cleanup_receipts() {
        let mut result = LlmToolboxPollResult {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
            state: LlmToolboxPollState::Pending,
            output: None,
            error: None,
            provider_interrupted: Some(true),
            resources_released: None,
            cancellation_diagnostic: Some("llm.provider_abort_completed".to_owned()),
        };
        assert!(result.validate().is_err());

        result.state = LlmToolboxPollState::Succeeded;
        result.output = Some(json!({"text": "done"}));
        result.provider_interrupted = Some(true);
        result.resources_released = Some(true);
        result.cancellation_diagnostic = Some("llm.ollama_abort_and_unload_completed".to_owned());
        assert!(
            result.validate().is_ok(),
            "a terminal result remains authoritative while reporting provider cleanup"
        );

        result.state = LlmToolboxPollState::Cancelled;
        result.output = None;
        result.cancellation_diagnostic = Some("Not A Stable Code".to_owned());
        assert!(result.validate().is_err());
    }

    #[test]
    fn poll_accepts_failed_terminal_cleanup_receipt() {
        let result = LlmToolboxPollResult {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
            state: LlmToolboxPollState::Failed,
            output: None,
            error: Some(
                ErrorEnvelope::new(
                    "llm.provider_failed",
                    crate::ErrorCategory::DependencyUnavailable,
                    "error.llm.provider_failed",
                    crate::Retryability::Automatic,
                    crate::ErrorSeverity::Error,
                    "0123456789abcdef0123456789abcdef",
                )
                .expect("valid provider failure"),
            ),
            provider_interrupted: Some(true),
            resources_released: Some(true),
            cancellation_diagnostic: Some("llm.provider_abort_and_unload_completed".to_owned()),
        };

        assert!(
            result.validate().is_ok(),
            "a failed terminal result remains authoritative while reporting provider cleanup"
        );
    }

    #[test]
    fn poll_rejects_cancellation_diagnostic_without_cleanup_receipt() {
        let result = LlmToolboxPollResult {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
            state: LlmToolboxPollState::Pending,
            output: None,
            error: None,
            provider_interrupted: None,
            resources_released: None,
            cancellation_diagnostic: Some("llm.provider_abort_completed".to_owned()),
        };

        assert!(result.validate().is_err());
    }

    #[test]
    fn public_poll_contract_rejects_internal_execution_transcript() {
        let public = json!({
            "job_id": "job-1",
            "step_id": "step-1",
            "state": "succeeded",
            "output": {"data": {"text": "done"}},
            "error": null
        });
        assert!(serde_json::from_value::<LlmToolboxPollResult>(public).is_ok());

        let leaked = json!({
            "job_id": "job-1",
            "step_id": "step-1",
            "state": "succeeded",
            "output": {"data": {"text": "done"}},
            "error": null,
            "execution_transcript": [{"kind": "provider_request"}]
        });
        assert!(serde_json::from_value::<LlmToolboxPollResult>(leaked).is_err());
    }

    fn asset_binding(
        asset_id: &str,
        handle_id: &str,
        kind: LlmToolboxAssetKind,
        mime_type: &str,
    ) -> serde_json::Value {
        json!({
            "asset_id": asset_id,
            "handle": {
                "handle_id": handle_id,
                "kind": kind,
                "mime_type": mime_type,
                "display_name": format!("{asset_id}.bin"),
                "size_bytes": 32,
                "sha256": "a".repeat(64),
                "expires_at_unix_ms": 1_800_000_000_000_u64
            }
        })
    }

    #[test]
    fn submit_accepts_host_issued_assets_and_requires_inferred_capabilities() {
        let mut request = request(Some("openai"), Some("vision-model"));
        request.input = json!({
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "compare these"},
                    {"type": "asset_ref", "asset_id": "image-1"},
                    {"type": "asset_ref", "asset_id": "document-1"}
                ]
            }],
            "asset_bindings": [
                asset_binding("image-1", "handle-image-1", LlmToolboxAssetKind::Image, "image/png"),
                asset_binding("document-1", "handle-document-1", LlmToolboxAssetKind::File, "application/pdf")
            ]
        });
        assert!(request.validate_external().is_ok());
        assert_eq!(
            request
                .effective_required_capabilities()
                .expect("valid request capabilities"),
            vec!["file_input".to_owned(), "vision_input".to_owned()]
        );

        request.required_capabilities = vec!["web_search".to_owned()];
        assert_eq!(
            request
                .effective_required_capabilities()
                .expect("valid request capabilities"),
            vec![
                "file_input".to_owned(),
                "vision_input".to_owned(),
                "web_search".to_owned()
            ]
        );
    }

    #[test]
    fn external_submit_rejects_inline_or_remote_media_parts() {
        let mut request = request(Some("openai"), Some("vision-model"));
        for image_url in [
            "data:image/png;base64,iVBORw0KGgo=",
            "https://example.invalid/untrusted.png",
        ] {
            request.input = json!({
                "messages": [{
                    "role": "user",
                    "content": [{"type": "image_url", "image_url": image_url}]
                }]
            });
            assert!(request.validate_external().is_err());
        }
    }

    #[test]
    fn submit_rejects_orphan_forged_and_wrong_kind_assets() {
        let mut request = request(Some("openai"), Some("vision-model"));
        request.required_capabilities = vec!["vision_input".to_owned()];
        request.input = json!({
            "messages": [{"role": "user", "content": "no reference"}],
            "asset_bindings": [
                asset_binding("image-1", "handle-image-1", LlmToolboxAssetKind::Image, "image/png")
            ]
        });
        assert!(request.validate_external().is_err());

        request.input = json!({
            "messages": [{"role": "user", "content": [
                {"type": "asset_ref", "asset_id": "image-1"}
            ]}],
            "asset_bindings": [
                asset_binding("image-1", "handle-image-1", LlmToolboxAssetKind::Image, "image/png")
            ],
            "_resolved_asset_bindings": []
        });
        assert!(request.validate_external().is_err());

        request.operation = LlmToolboxOperation::SpeechToText;
        request.required_capabilities = vec!["vision_input".to_owned()];
        request.input = json!({
            "asset_id": "image-1",
            "asset_bindings": [
                asset_binding("image-1", "handle-image-1", LlmToolboxAssetKind::Image, "image/png")
            ]
        });
        assert!(request.validate_external().is_err());
    }

    #[test]
    fn generation_inputs_and_public_output_artifacts_are_backward_compatible() {
        let mut request = request(Some("openai"), Some("image-model"));
        request.operation = LlmToolboxOperation::ImageGeneration;
        request.input = json!({"prompt": "a precise technical illustration"});
        assert!(request.validate_external().is_ok());

        let mut result = LlmToolboxPollResult {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
            state: LlmToolboxPollState::Succeeded,
            output: Some(json!({
                "data": {"provider_response_id": "response-1"},
                "artifacts": [{
                    "asset_id": "image-1",
                    "handle_id": "handle-image-1",
                    "kind": "image",
                    "mime_type": "image/png",
                    "display_name": "generated.png",
                    "size_bytes": 32,
                    "sha256": "b".repeat(64),
                    "expires_at_unix_ms": 1_800_000_000_000_u64,
                    "access_url": "yichen-asset://localhost/handle-image-1"
                }],
                "usage": {}
            })),
            error: None,
            provider_interrupted: None,
            resources_released: None,
            cancellation_diagnostic: None,
        };
        assert!(result.validate().is_ok());

        result.output = Some(json!({
            "artifacts": [],
            "_resolved_artifacts": [{"sandbox_path": "C:/forged.png"}]
        }));
        assert!(result.validate().is_err());
    }
}
