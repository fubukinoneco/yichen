use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const LLM_WORKBENCH_OCR_PROTOCOL: &str = "yichen.llm-workbench.ocr.v1";
pub const LLM_WORKBENCH_OCR_CATALOG_OPERATION: &str = "llm.ocr.catalog";
pub const LLM_WORKBENCH_OCR_TASK_START_OPERATION: &str = "llm.ocr.task.start";
pub const LLM_WORKBENCH_OCR_TASK_STATUS_OPERATION: &str = "llm.ocr.task.status";
pub const LLM_WORKBENCH_OCR_TASK_LIST_OPERATION: &str = "llm.ocr.task.list";
pub const LLM_WORKBENCH_OCR_TASK_CANCEL_OPERATION: &str = "llm.ocr.task.cancel";
pub const LLM_WORKBENCH_OCR_TASK_RESULT_OPERATION: &str = "llm.ocr.task.result";
pub const LLM_WORKBENCH_OCR_POLICY_UPDATE_OPERATION: &str = "llm.ocr.policy.update";
pub const LLM_WORKBENCH_OCR_SETTINGS_GET_OPERATION: &str = "llm.ocr.settings.get";
pub const LLM_WORKBENCH_OCR_SETTINGS_UPDATE_OPERATION: &str = "llm.ocr.settings.update";
pub const LLM_WORKBENCH_OCR_LOCAL_CHANNEL_ID: &str = "workbench.local_ocr";
pub const LLM_WORKBENCH_PP_OCRV5_MOBILE_CPU_MODEL_ID: &str = "pp-ocrv5-mobile-cpu";
pub const LLM_WORKBENCH_DEEPSEEK_OCR_NVIDIA_GPU_MODEL_ID: &str = "deepseek-ocr-nvidia-gpu";

const MAX_OCR_MODELS: usize = 16;
const MAX_OCR_TASKS_PER_PAGE: usize = 100;
const MAX_OCR_PAGES: usize = 4_096;
const MAX_OCR_REGIONS_PER_PAGE: usize = 100_000;
const MAX_OCR_WARNINGS_PER_PAGE: usize = 128;
const MAX_OCR_TEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_OCR_RESULT_BYTES: usize = 3 * 1024 * 1024;
const MAX_OCR_TIMEOUT_MS: u64 = 30 * 60 * 1_000;
const MAX_OCR_INPUT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_OCR_OUTPUT_BYTES: u64 = MAX_OCR_RESULT_BYTES as u64;
const MIN_OCR_RSS_BYTES: u64 = 256 * 1024 * 1024;
const MAX_OCR_RSS_BYTES: u64 = 32 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchOcrModelKind {
    LightweightCpu,
    VisionModel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchOcrAvailability {
    Available,
    Degraded,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchOcrDevice {
    Cpu,
    Cuda,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchOcrTaskState {
    Queued,
    Running,
    Cancelling,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchOcrExecutionKind {
    #[default]
    LocalOcr,
    ChatForward,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrModelConfig {
    pub config_schema_version: u32,
    pub offline_only: bool,
    pub downloads_allowed: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub default_timeout_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_timeout_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_input_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_output_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub default_max_rss_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrExecutionPolicy {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub policy_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub timeout_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_input_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_output_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_rss_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrModelDescriptor {
    pub model_id: String,
    pub display_name: String,
    pub channel_id: String,
    pub model_kind: LlmWorkbenchOcrModelKind,
    pub availability: LlmWorkbenchOcrAvailability,
    pub device: LlmWorkbenchOcrDevice,
    pub engine_version: Option<String>,
    pub model_revision: Option<String>,
    pub model_digest_sha256: Option<String>,
    pub dependency_digest_sha256: Option<String>,
    pub license_spdx: String,
    pub supports_images: bool,
    pub supports_pdf: bool,
    pub reason_code: Option<String>,
    pub detail: String,
    pub config: LlmWorkbenchOcrModelConfig,
    pub policy: LlmWorkbenchOcrExecutionPolicy,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub checked_at_unix_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrCatalogRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub checked_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrCatalogSnapshot {
    pub protocol: String,
    pub models: Vec<LlmWorkbenchOcrModelDescriptor>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub checked_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrTaskStartRequest {
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    pub input_path: String,
    pub source_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_definition_fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrTaskReference {
    pub task_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrTaskListRequest {
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrTaskCancelRequest {
    pub task_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrPolicyUpdateRequest {
    pub model_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub timeout_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_input_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_output_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_rss_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrSettingsSnapshot {
    pub protocol: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrSettingsUpdateRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrFrozenExecution {
    pub engine_version: String,
    pub model_revision: Option<String>,
    pub model_digest_sha256: String,
    pub dependency_digest_sha256: String,
    pub policy: LlmWorkbenchOcrExecutionPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrFrozenChatRoute {
    pub channel_id: String,
    pub model_id: String,
    pub definition_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrTaskSnapshot {
    pub protocol: String,
    pub task_id: String,
    pub request_id: String,
    pub state: LlmWorkbenchOcrTaskState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub model_id: String,
    pub source_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_size_bytes: u64,
    #[serde(default)]
    pub execution_kind: LlmWorkbenchOcrExecutionKind,
    pub frozen_execution: Option<LlmWorkbenchOcrFrozenExecution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen_chat_route: Option<LlmWorkbenchOcrFrozenChatRoute>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub attempt_count: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub started_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub completed_at_unix_ms: Option<u64>,
    pub cancel_requested: bool,
    pub resources_released: bool,
    pub error_code: Option<String>,
    pub result_available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrTaskListSnapshot {
    pub protocol: String,
    pub tasks: Vec<LlmWorkbenchOcrTaskSnapshot>,
    pub total_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrPoint {
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrRegion {
    pub region_id: String,
    pub order: u32,
    pub polygon: Vec<LlmWorkbenchOcrPoint>,
    pub text: String,
    pub confidence: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrPage {
    pub page_index: u32,
    pub width: u32,
    pub height: u32,
    pub source_sha256: String,
    pub text: String,
    pub regions: Vec<LlmWorkbenchOcrRegion>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchOcrExecutionResult {
    pub request_id: String,
    pub source_sha256: String,
    pub model_id: String,
    #[serde(default)]
    pub execution_kind: LlmWorkbenchOcrExecutionKind,
    pub engine_version: String,
    pub model_revision: Option<String>,
    pub model_digest_sha256: Option<String>,
    pub dependency_digest_sha256: Option<String>,
    pub pages: Vec<LlmWorkbenchOcrPage>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub wall_time_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub peak_rss_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_limit_enforced: Option<bool>,
}

impl LlmWorkbenchOcrModelConfig {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.config_schema_version != 1
            || !self.offline_only
            || self.downloads_allowed
            || self.default_timeout_ms == 0
            || self.default_timeout_ms > self.max_timeout_ms
            || self.max_timeout_ms > MAX_OCR_TIMEOUT_MS
            || self.max_input_bytes == 0
            || self.max_input_bytes > MAX_OCR_INPUT_BYTES
            || self.max_output_bytes == 0
            || self.max_output_bytes > MAX_OCR_OUTPUT_BYTES
            || self.default_max_rss_bytes < MIN_OCR_RSS_BYTES
            || self.default_max_rss_bytes > MAX_OCR_RSS_BYTES
        {
            return Err(invalid(
                "llm_workbench_ocr_model_config",
                "must remain inside the offline controlled OCR envelope",
            ));
        }
        Ok(())
    }
}

impl LlmWorkbenchOcrExecutionPolicy {
    pub fn validate_for(
        &self,
        config: &LlmWorkbenchOcrModelConfig,
    ) -> Result<(), ContractValidationError> {
        if self.policy_revision == 0
            || self.timeout_ms == 0
            || self.timeout_ms > config.max_timeout_ms
            || self.max_input_bytes == 0
            || self.max_input_bytes > config.max_input_bytes
            || self.max_output_bytes == 0
            || self.max_output_bytes > config.max_output_bytes
            || self.max_rss_bytes < MIN_OCR_RSS_BYTES
            || self.max_rss_bytes > MAX_OCR_RSS_BYTES
        {
            return Err(invalid(
                "llm_workbench_ocr_execution_policy",
                "must remain inside the registered model envelope",
            ));
        }
        Ok(())
    }
}

impl LlmWorkbenchOcrModelDescriptor {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("model_id", &self.model_id)?;
        validate_identifier("channel_id", &self.channel_id)?;
        validate_text("display_name", &self.display_name, 256)?;
        validate_text("license_spdx", &self.license_spdx, 64)?;
        validate_text("detail", &self.detail, 4_096)?;
        validate_optional_text("engine_version", self.engine_version.as_deref(), 128)?;
        validate_optional_text("model_revision", self.model_revision.as_deref(), 256)?;
        validate_optional_sha256("model_digest_sha256", self.model_digest_sha256.as_deref())?;
        validate_optional_sha256(
            "dependency_digest_sha256",
            self.dependency_digest_sha256.as_deref(),
        )?;
        validate_optional_code("reason_code", self.reason_code.as_deref())?;
        let runnable = !matches!(self.availability, LlmWorkbenchOcrAvailability::Unavailable);
        if self.channel_id != LLM_WORKBENCH_OCR_LOCAL_CHANNEL_ID
            || !self.supports_images
            || self.checked_at_unix_ms == 0
            || matches!(self.availability, LlmWorkbenchOcrAvailability::Available)
                == self.reason_code.is_some()
            || (runnable
                && (self.engine_version.is_none()
                    || self.model_digest_sha256.is_none()
                    || self.dependency_digest_sha256.is_none()))
        {
            return Err(invalid(
                "llm_workbench_ocr_model",
                "contains an invalid channel, capability snapshot, or availability reason",
            ));
        }
        self.config.validate()?;
        self.policy.validate_for(&self.config)
    }
}

impl LlmWorkbenchOcrCatalogRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.checked_at_unix_ms == Some(0) {
            return Err(invalid("checked_at_unix_ms", "must be positive when set"));
        }
        Ok(())
    }
}

impl LlmWorkbenchOcrCatalogSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.protocol != LLM_WORKBENCH_OCR_PROTOCOL
            || self.models.len() != 2
            || self.models.len() > MAX_OCR_MODELS
            || self.checked_at_unix_ms == 0
        {
            return Err(invalid(
                "llm_workbench_ocr_catalog",
                "must contain the fixed v1 model registry",
            ));
        }
        let mut ids = BTreeSet::new();
        for model in &self.models {
            model.validate()?;
            if model.checked_at_unix_ms != self.checked_at_unix_ms
                || !ids.insert(model.model_id.clone())
            {
                return Err(invalid(
                    "llm_workbench_ocr_catalog",
                    "contains a duplicate model or inconsistent observation time",
                ));
            }
        }
        if !ids.contains(LLM_WORKBENCH_PP_OCRV5_MOBILE_CPU_MODEL_ID)
            || !ids.contains(LLM_WORKBENCH_DEEPSEEK_OCR_NVIDIA_GPU_MODEL_ID)
        {
            return Err(invalid(
                "llm_workbench_ocr_catalog",
                "must register both standard OCR models",
            ));
        }
        let Some(pp_ocr) = self
            .models
            .iter()
            .find(|model| model.model_id == LLM_WORKBENCH_PP_OCRV5_MOBILE_CPU_MODEL_ID)
        else {
            return Err(invalid(
                "llm_workbench_ocr_catalog",
                "must register both standard OCR models",
            ));
        };
        let Some(deepseek) = self
            .models
            .iter()
            .find(|model| model.model_id == LLM_WORKBENCH_DEEPSEEK_OCR_NVIDIA_GPU_MODEL_ID)
        else {
            return Err(invalid(
                "llm_workbench_ocr_catalog",
                "must register both standard OCR models",
            ));
        };
        if pp_ocr.model_kind != LlmWorkbenchOcrModelKind::LightweightCpu
            || pp_ocr.device != LlmWorkbenchOcrDevice::Cpu
            || deepseek.model_kind != LlmWorkbenchOcrModelKind::VisionModel
            || deepseek.device != LlmWorkbenchOcrDevice::Cuda
        {
            return Err(invalid(
                "llm_workbench_ocr_catalog",
                "standard OCR model identities must use their fixed kind and device",
            ));
        }
        Ok(())
    }
}

impl LlmWorkbenchOcrTaskStartRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("request_id", &self.request_id)?;
        if let Some(model_id) = &self.model_id {
            validate_identifier("model_id", model_id)?;
        }
        validate_sha256("source_sha256", &self.source_sha256)?;
        validate_optional_text("continuation_hint", self.continuation_hint.as_deref(), 160)?;
        if self
            .continuation_hint
            .as_ref()
            .is_some_and(|value| value.chars().count() > 40)
        {
            return Err(invalid(
                "continuation_hint",
                "must contain at most 40 Unicode characters",
            ));
        }
        if self.chat_channel_id.is_some() != self.chat_model_id.is_some()
            || (self.chat_channel_id.is_none() && self.chat_definition_fingerprint.is_some())
        {
            return Err(invalid(
                "chat_route",
                "must contain a complete explicit route or no route",
            ));
        }
        if let Some(channel_id) = &self.chat_channel_id {
            validate_identifier("chat_channel_id", channel_id)?;
        }
        if let Some(model_id) = &self.chat_model_id {
            validate_identifier("chat_model_id", model_id)?;
        }
        validate_optional_sha256(
            "chat_definition_fingerprint",
            self.chat_definition_fingerprint.as_deref(),
        )?;
        if self.input_path.is_empty()
            || self.input_path.len() > 32_768
            || self.input_path.bytes().any(|byte| byte == 0)
        {
            return Err(invalid("input_path", "must be a bounded local path"));
        }
        Ok(())
    }
}

impl LlmWorkbenchOcrTaskReference {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("task_id", &self.task_id)
    }
}

impl LlmWorkbenchOcrTaskListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.limit == 0 || self.limit as usize > MAX_OCR_TASKS_PER_PAGE {
            return Err(invalid("limit", "must be between 1 and 100"));
        }
        Ok(())
    }
}

impl LlmWorkbenchOcrTaskCancelRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("task_id", &self.task_id)?;
        if self.expected_revision == Some(0) {
            return Err(invalid("expected_revision", "must be positive when set"));
        }
        Ok(())
    }
}

impl LlmWorkbenchOcrPolicyUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("model_id", &self.model_id)?;
        if self.expected_revision == 0
            || self.timeout_ms == 0
            || self.timeout_ms > MAX_OCR_TIMEOUT_MS
            || self.max_input_bytes == 0
            || self.max_input_bytes > MAX_OCR_INPUT_BYTES
            || self.max_output_bytes == 0
            || self.max_output_bytes > MAX_OCR_OUTPUT_BYTES
            || self.max_rss_bytes < MIN_OCR_RSS_BYTES
            || self.max_rss_bytes > MAX_OCR_RSS_BYTES
        {
            return Err(invalid(
                "llm_workbench_ocr_policy_update_request",
                "contains an invalid revision or execution budget",
            ));
        }
        Ok(())
    }
}

impl LlmWorkbenchOcrFrozenExecution {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_text("engine_version", &self.engine_version, 128)?;
        validate_optional_text("model_revision", self.model_revision.as_deref(), 256)?;
        validate_sha256("model_digest_sha256", &self.model_digest_sha256)?;
        validate_sha256("dependency_digest_sha256", &self.dependency_digest_sha256)?;
        let config = LlmWorkbenchOcrModelConfig {
            config_schema_version: 1,
            offline_only: true,
            downloads_allowed: false,
            default_timeout_ms: self.policy.timeout_ms,
            max_timeout_ms: MAX_OCR_TIMEOUT_MS,
            max_input_bytes: MAX_OCR_INPUT_BYTES,
            max_output_bytes: MAX_OCR_OUTPUT_BYTES,
            default_max_rss_bytes: self.policy.max_rss_bytes,
        };
        self.policy.validate_for(&config)
    }
}

impl LlmWorkbenchOcrFrozenChatRoute {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("channel_id", &self.channel_id)?;
        validate_identifier("model_id", &self.model_id)?;
        validate_sha256("definition_fingerprint", &self.definition_fingerprint)
    }
}

impl LlmWorkbenchOcrSettingsSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.protocol != LLM_WORKBENCH_OCR_PROTOCOL || self.revision == 0 {
            return Err(invalid(
                "llm_workbench_ocr_settings",
                "contains an invalid protocol or revision",
            ));
        }
        Ok(())
    }
}

impl LlmWorkbenchOcrSettingsUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.expected_revision == 0 {
            return Err(invalid("expected_revision", "must be positive"));
        }
        Ok(())
    }
}

impl LlmWorkbenchOcrTaskSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.protocol != LLM_WORKBENCH_OCR_PROTOCOL {
            return Err(invalid("protocol", "must be the OCR protocol"));
        }
        validate_identifier("task_id", &self.task_id)?;
        validate_identifier("request_id", &self.request_id)?;
        validate_identifier("model_id", &self.model_id)?;
        validate_sha256("source_sha256", &self.source_sha256)?;
        validate_optional_code("error_code", self.error_code.as_deref())?;
        match self.execution_kind {
            LlmWorkbenchOcrExecutionKind::LocalOcr => {
                if let Some(frozen) = &self.frozen_execution {
                    frozen.validate()?;
                }
                if self.frozen_execution.is_none()
                    && matches!(
                        self.state,
                        LlmWorkbenchOcrTaskState::Running
                            | LlmWorkbenchOcrTaskState::Cancelling
                            | LlmWorkbenchOcrTaskState::Succeeded
                    )
                {
                    return Err(invalid(
                        "frozen_execution",
                        "active local OCR task requires a frozen local execution",
                    ));
                }
                if self.frozen_chat_route.is_some() {
                    return Err(invalid(
                        "frozen_chat_route",
                        "local OCR task cannot freeze a chat route",
                    ));
                }
            }
            LlmWorkbenchOcrExecutionKind::ChatForward => {
                if self.frozen_execution.is_some() {
                    return Err(invalid(
                        "frozen_execution",
                        "chat-forward OCR task cannot claim a local execution",
                    ));
                }
                let Some(route) = &self.frozen_chat_route else {
                    return Err(invalid(
                        "frozen_chat_route",
                        "chat-forward OCR task requires a frozen chat route",
                    ));
                };
                route.validate()?;
            }
        }
        let terminal = matches!(
            self.state,
            LlmWorkbenchOcrTaskState::Succeeded
                | LlmWorkbenchOcrTaskState::Failed
                | LlmWorkbenchOcrTaskState::Cancelled
        );
        if self.revision == 0
            || self.source_size_bytes == 0
            || self.source_size_bytes > MAX_OCR_INPUT_BYTES
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
            || terminal != self.completed_at_unix_ms.is_some()
            || self
                .completed_at_unix_ms
                .is_some_and(|value| value < self.created_at_unix_ms)
            || (matches!(self.state, LlmWorkbenchOcrTaskState::Queued)
                && self.started_at_unix_ms.is_some())
            || (matches!(
                self.state,
                LlmWorkbenchOcrTaskState::Running
                    | LlmWorkbenchOcrTaskState::Cancelling
                    | LlmWorkbenchOcrTaskState::Succeeded
            ) && self.started_at_unix_ms.is_none())
            || matches!(self.state, LlmWorkbenchOcrTaskState::Succeeded) != self.result_available
            || matches!(
                self.state,
                LlmWorkbenchOcrTaskState::Failed | LlmWorkbenchOcrTaskState::Cancelled
            ) != self.error_code.is_some()
            || matches!(
                self.state,
                LlmWorkbenchOcrTaskState::Cancelling | LlmWorkbenchOcrTaskState::Cancelled
            ) != self.cancel_requested
        {
            return Err(invalid(
                "llm_workbench_ocr_task_snapshot",
                "contains an invalid state, revision, timestamp, or result projection",
            ));
        }
        Ok(())
    }
}

impl LlmWorkbenchOcrTaskListSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.protocol != LLM_WORKBENCH_OCR_PROTOCOL
            || self.tasks.len() > MAX_OCR_TASKS_PER_PAGE
            || self.total_count < self.tasks.len() as u32
        {
            return Err(invalid(
                "llm_workbench_ocr_task_list",
                "contains an invalid protocol or bounded task page",
            ));
        }
        let mut ids = BTreeSet::new();
        for task in &self.tasks {
            task.validate()?;
            if !ids.insert(task.task_id.clone()) {
                return Err(invalid("task_id", "must be unique in a task page"));
            }
        }
        Ok(())
    }
}

impl LlmWorkbenchOcrExecutionResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("request_id", &self.request_id)?;
        validate_identifier("model_id", &self.model_id)?;
        validate_sha256("source_sha256", &self.source_sha256)?;
        validate_optional_sha256("model_digest_sha256", self.model_digest_sha256.as_deref())?;
        validate_optional_sha256(
            "dependency_digest_sha256",
            self.dependency_digest_sha256.as_deref(),
        )?;
        validate_text("engine_version", &self.engine_version, 128)?;
        validate_optional_text("model_revision", self.model_revision.as_deref(), 256)?;
        let local_digests = (
            self.model_digest_sha256.is_some(),
            self.dependency_digest_sha256.is_some(),
        );
        if (matches!(self.execution_kind, LlmWorkbenchOcrExecutionKind::LocalOcr)
            && local_digests != (true, true))
            || (matches!(
                self.execution_kind,
                LlmWorkbenchOcrExecutionKind::ChatForward
            ) && local_digests != (false, false))
        {
            return Err(invalid(
                "llm_workbench_ocr_execution_result",
                "execution kind and local model digests are inconsistent",
            ));
        }
        if self.pages.is_empty()
            || self.pages.len() > MAX_OCR_PAGES
            || self.wall_time_ms == 0
            || self.resource_limit_enforced == Some(false)
            || (matches!(self.execution_kind, LlmWorkbenchOcrExecutionKind::LocalOcr)
                && self.resource_limit_enforced != Some(true))
            || self
                .peak_rss_bytes
                .is_some_and(|value| value > MAX_OCR_RSS_BYTES)
            || serde_json::to_vec(self)
                .map(|encoded| encoded.len() > MAX_OCR_RESULT_BYTES)
                .unwrap_or(true)
        {
            return Err(invalid(
                "llm_workbench_ocr_execution_result",
                "contains invalid pages, timing, resource proof, or response size",
            ));
        }
        for (page_index, page) in self.pages.iter().enumerate() {
            if page.page_index as usize != page_index
                || page.width == 0
                || page.height == 0
                || page.source_sha256 != self.source_sha256
                || page.text.len() > MAX_OCR_TEXT_BYTES
                || page.regions.len() > MAX_OCR_REGIONS_PER_PAGE
                || page.warnings.len() > MAX_OCR_WARNINGS_PER_PAGE
            {
                return Err(invalid(
                    "llm_workbench_ocr_page",
                    "contains an invalid page fence or bounded collection",
                ));
            }
            for warning in &page.warnings {
                validate_code("warning", warning)?;
            }
            for (order, region) in page.regions.iter().enumerate() {
                validate_identifier("region_id", &region.region_id)?;
                if region.order as usize != order
                    || region.polygon.len() < 3
                    || region.polygon.len() > 64
                    || region.text.len() > MAX_OCR_TEXT_BYTES
                    || region
                        .confidence
                        .is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
                {
                    return Err(invalid(
                        "llm_workbench_ocr_region",
                        "contains an invalid order, polygon, text, or confidence",
                    ));
                }
            }
        }
        Ok(())
    }
}

fn validate_identifier(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':'))
    {
        return Err(invalid(field, "must be a bounded portable identifier"));
    }
    Ok(())
}

fn validate_code(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 128
        || value.split('.').any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
    {
        return Err(invalid(field, "must be a stable dotted code"));
    }
    Ok(())
}

fn validate_optional_code(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        validate_code(field, value)?;
    }
    Ok(())
}

fn validate_sha256(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(invalid(field, "must be lowercase SHA-256"));
    }
    Ok(())
}

fn validate_optional_sha256(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        validate_sha256(field, value)?;
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    max_bytes: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > max_bytes || value.bytes().any(|byte| byte == 0) {
        return Err(invalid(field, "must be non-empty bounded text"));
    }
    Ok(())
}

fn validate_optional_text(
    field: &'static str,
    value: Option<&str>,
    max_bytes: usize,
) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        validate_text(field, value, max_bytes)?;
    }
    Ok(())
}

fn invalid(field: &'static str, message: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> LlmWorkbenchOcrModelConfig {
        LlmWorkbenchOcrModelConfig {
            config_schema_version: 1,
            offline_only: true,
            downloads_allowed: false,
            default_timeout_ms: 120_000,
            max_timeout_ms: MAX_OCR_TIMEOUT_MS,
            max_input_bytes: MAX_OCR_INPUT_BYTES,
            max_output_bytes: MAX_OCR_OUTPUT_BYTES,
            default_max_rss_bytes: 4 * 1024 * 1024 * 1024,
        }
    }

    fn policy() -> LlmWorkbenchOcrExecutionPolicy {
        LlmWorkbenchOcrExecutionPolicy {
            policy_revision: 1,
            timeout_ms: 120_000,
            max_input_bytes: MAX_OCR_INPUT_BYTES,
            max_output_bytes: MAX_OCR_OUTPUT_BYTES,
            max_rss_bytes: 4 * 1024 * 1024 * 1024,
        }
    }

    fn descriptor(model_id: &str, checked_at_unix_ms: u64) -> LlmWorkbenchOcrModelDescriptor {
        let (model_kind, device) = if model_id == LLM_WORKBENCH_DEEPSEEK_OCR_NVIDIA_GPU_MODEL_ID {
            (
                LlmWorkbenchOcrModelKind::VisionModel,
                LlmWorkbenchOcrDevice::Cuda,
            )
        } else {
            (
                LlmWorkbenchOcrModelKind::LightweightCpu,
                LlmWorkbenchOcrDevice::Cpu,
            )
        };
        LlmWorkbenchOcrModelDescriptor {
            model_id: model_id.to_owned(),
            display_name: model_id.to_owned(),
            channel_id: LLM_WORKBENCH_OCR_LOCAL_CHANNEL_ID.to_owned(),
            model_kind,
            availability: LlmWorkbenchOcrAvailability::Unavailable,
            device,
            engine_version: None,
            model_revision: None,
            model_digest_sha256: None,
            dependency_digest_sha256: None,
            license_spdx: "Apache-2.0".to_owned(),
            supports_images: true,
            supports_pdf: false,
            reason_code: Some("llm.workbench.ocr.local_model_missing".to_owned()),
            detail: "Local model is not installed.".to_owned(),
            config: config(),
            policy: policy(),
            checked_at_unix_ms,
        }
    }

    #[test]
    fn catalog_is_safe_and_requires_both_fixed_models() {
        let snapshot = LlmWorkbenchOcrCatalogSnapshot {
            protocol: LLM_WORKBENCH_OCR_PROTOCOL.to_owned(),
            models: vec![
                descriptor(LLM_WORKBENCH_PP_OCRV5_MOBILE_CPU_MODEL_ID, 10),
                descriptor(LLM_WORKBENCH_DEEPSEEK_OCR_NVIDIA_GPU_MODEL_ID, 10),
            ],
            checked_at_unix_ms: 10,
        };
        snapshot.validate().expect("valid OCR catalog");

        let encoded = serde_json::to_string(&snapshot).expect("serialize catalog");
        assert!(!encoded.contains("MODEL_DIR"));
        assert!(!encoded.contains("model_path"));
        assert!(!encoded.contains("deepseek-ocr-cpu-experiment"));
        assert_eq!(
            serde_json::to_string(&LlmWorkbenchOcrDevice::Cuda).expect("serialize CUDA device"),
            "\"cuda\""
        );

        let mut cpu_deepseek = snapshot.clone();
        cpu_deepseek.models[1].device = LlmWorkbenchOcrDevice::Cpu;
        assert!(cpu_deepseek.validate().is_err());

        let mut missing_model = snapshot;
        missing_model.models.pop();
        assert!(missing_model.validate().is_err());
    }

    #[test]
    fn task_start_has_no_caller_controlled_execution_budget() {
        let request = LlmWorkbenchOcrTaskStartRequest {
            request_id: "ocr-request-1".to_owned(),
            model_id: Some(LLM_WORKBENCH_PP_OCRV5_MOBILE_CPU_MODEL_ID.to_owned()),
            input_path: "C:\\controlled\\page.png".to_owned(),
            source_sha256: "a".repeat(64),
            continuation_hint: Some("上一页结尾".to_owned()),
            chat_channel_id: None,
            chat_model_id: None,
            chat_definition_fingerprint: None,
        };
        request.validate().expect("valid OCR task request");
        let encoded = serde_json::to_value(&request).expect("serialize request");
        assert!(encoded.get("timeout_ms").is_none());
        assert!(encoded.get("config_sha256").is_none());

        let defaulted = LlmWorkbenchOcrTaskStartRequest {
            request_id: "ocr-request-2".to_owned(),
            model_id: None,
            input_path: "C:\\controlled\\page.png".to_owned(),
            source_sha256: "a".repeat(64),
            continuation_hint: None,
            chat_channel_id: None,
            chat_model_id: None,
            chat_definition_fingerprint: None,
        };
        defaulted
            .validate()
            .expect("defaulted OCR task request is valid");
        let encoded_defaulted =
            serde_json::to_value(&defaulted).expect("serialize defaulted request");
        assert!(encoded_defaulted.get("model_id").is_none());

        let oversized_hint = LlmWorkbenchOcrTaskStartRequest {
            continuation_hint: Some("界".repeat(41)),
            ..defaulted
        };
        assert!(oversized_hint.validate().is_err());
    }

    #[test]
    fn settings_are_revisioned_and_default_to_enabled() {
        let snapshot = LlmWorkbenchOcrSettingsSnapshot {
            protocol: LLM_WORKBENCH_OCR_PROTOCOL.to_owned(),
            revision: 1,
            enabled: true,
        };
        snapshot.validate().expect("valid OCR settings snapshot");
        LlmWorkbenchOcrSettingsUpdateRequest {
            expected_revision: snapshot.revision,
            enabled: false,
        }
        .validate()
        .expect("valid OCR settings update");
    }

    #[test]
    fn current_python_ocr_wire_preserves_typed_execution_evidence() {
        // Captured through the real Python sidecar task start/status/result
        // projection; physical OCR/model transports are offline fixtures.
        let wire: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/yichen_llm_workbench/fixtures/ocr_current_wire.json"
        ))
        .expect("Python OCR wire fixture");
        for kind in ["local_ocr", "chat_forward"] {
            let task: LlmWorkbenchOcrTaskSnapshot =
                serde_json::from_value(wire[kind]["task"].clone()).expect("Python task shape");
            task.validate().expect("Python task contract");
            let result: LlmWorkbenchOcrExecutionResult =
                serde_json::from_value(wire[kind]["result"].clone()).expect("Python result shape");
            result.validate().expect("Python result contract");
            assert_eq!(result.request_id, task.request_id);
            assert_eq!(result.source_sha256, task.source_sha256);
            assert_eq!(result.execution_kind, task.execution_kind);
            assert_eq!(result.model_id, task.model_id);
            assert_eq!(
                task.resources_released,
                wire[kind]["task"]["resources_released"]
                    .as_bool()
                    .expect("release fact")
            );
            assert!(wire[kind]["task"].get("config_sha256").is_none());
            assert!(wire[kind]["result"].get("config_sha256").is_none());
            assert!(wire[kind]["result"].get("output_sha256").is_none());
            if kind == "local_ocr" {
                assert_eq!(result.resource_limit_enforced, Some(true));
            } else {
                assert_eq!(result.resource_limit_enforced, None);
                assert!(
                    serde_json::to_value(&result)
                        .expect("serialize result")
                        .get("resource_limit_enforced")
                        .is_none()
                );
            }
            let mut unproved = result.clone();
            unproved.resource_limit_enforced = Some(false);
            assert!(unproved.validate().is_err());
        }
    }

    #[test]
    fn task_snapshot_preserves_terminal_lifecycle_invariants() {
        let mut snapshot = LlmWorkbenchOcrTaskSnapshot {
            protocol: LLM_WORKBENCH_OCR_PROTOCOL.to_owned(),
            task_id: "ocr-task-1".to_owned(),
            request_id: "ocr-request-1".to_owned(),
            state: LlmWorkbenchOcrTaskState::Queued,
            revision: 1,
            model_id: LLM_WORKBENCH_PP_OCRV5_MOBILE_CPU_MODEL_ID.to_owned(),
            source_sha256: "a".repeat(64),
            source_size_bytes: 10,
            execution_kind: LlmWorkbenchOcrExecutionKind::LocalOcr,
            frozen_execution: Some(LlmWorkbenchOcrFrozenExecution {
                engine_version: "fixture-1".to_owned(),
                model_revision: Some("revision-1".to_owned()),
                model_digest_sha256: "c".repeat(64),
                dependency_digest_sha256: "d".repeat(64),
                policy: policy(),
            }),
            frozen_chat_route: None,
            attempt_count: 0,
            created_at_unix_ms: 10,
            updated_at_unix_ms: 10,
            started_at_unix_ms: None,
            completed_at_unix_ms: None,
            cancel_requested: false,
            resources_released: true,
            error_code: None,
            result_available: false,
        };
        snapshot.validate().expect("valid queued task");

        let frozen_execution = snapshot.frozen_execution.take();
        snapshot
            .validate()
            .expect("queued local task may await its frozen execution");

        snapshot.state = LlmWorkbenchOcrTaskState::Running;
        snapshot.started_at_unix_ms = Some(11);
        snapshot.attempt_count = 1;
        assert!(snapshot.validate().is_err());

        snapshot.state = LlmWorkbenchOcrTaskState::Failed;
        snapshot.started_at_unix_ms = None;
        snapshot.completed_at_unix_ms = Some(12);
        snapshot.error_code = Some("llm.workbench.ocr.model_unavailable".to_owned());
        snapshot
            .validate()
            .expect("pre-execution failure does not fabricate an execution snapshot");

        snapshot.state = LlmWorkbenchOcrTaskState::Cancelled;
        snapshot.cancel_requested = true;
        snapshot.error_code = Some("llm.workbench.ocr.cancelled".to_owned());
        snapshot
            .validate()
            .expect("pre-execution cancellation does not fabricate an execution snapshot");

        snapshot.state = LlmWorkbenchOcrTaskState::Queued;
        snapshot.frozen_execution = frozen_execution;
        snapshot.attempt_count = 0;
        snapshot.completed_at_unix_ms = None;
        snapshot.cancel_requested = false;
        snapshot.error_code = None;
        snapshot.state = LlmWorkbenchOcrTaskState::Succeeded;
        snapshot.revision = 3;
        snapshot.attempt_count = 1;
        snapshot.updated_at_unix_ms = 20;
        snapshot.started_at_unix_ms = Some(11);
        snapshot.completed_at_unix_ms = Some(20);
        snapshot.result_available = true;
        snapshot.validate().expect("valid succeeded task");

        snapshot.result_available = false;
        assert!(snapshot.validate().is_err());
    }
}
