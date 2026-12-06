use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::validation::{validate_identifier, validate_namespace};
use crate::{ContractValidationError, LlmToolboxAssetBinding, LlmToolboxRoute};

pub const LLM_WORKBENCH_RUN_SCHEMA_VERSION: &str = "1.0";
pub const LLM_WORKBENCH_RUN_SUBMIT_OPERATION: &str = "llm.run.submit";
pub const LLM_WORKBENCH_RUN_GET_OPERATION: &str = "llm.run.get";
pub const LLM_WORKBENCH_RUN_LIST_OPERATION: &str = "llm.run.list";
pub const LLM_WORKBENCH_RUN_CANCEL_OPERATION: &str = "llm.run.cancel";
pub const LLM_WORKBENCH_RUN_MAX_TASKS: usize = 32;
pub const LLM_WORKBENCH_RUN_MAX_LIST_LIMIT: u16 = 50;
pub const LLM_WORKBENCH_RUN_MAX_EVENTS: usize = 100;
pub const LLM_WORKBENCH_RUN_MAX_SUBMIT_BYTES: usize = 2_097_152;
pub const LLM_WORKBENCH_RUN_MAX_CONTEXT_BYTES: usize = 1_048_576;
pub const LLM_WORKBENCH_RUN_MAX_PARAMETERS_BYTES: usize = 32_768;
pub const LLM_WORKBENCH_RUN_MAX_TOOL_PACKAGES: usize = 16;
pub const LLM_WORKBENCH_RUN_MAX_TOOL_BUDGET: u64 = 64;
pub const LLM_WORKBENCH_RUN_STAGE1_DIRECT_MAX_TOOL_BUDGET: u64 = 256;
pub const LLM_WORKBENCH_RUN_STAGE2_DIRECT_MAX_TOOL_BUDGET: u64 = 128;
pub const LLM_WORKBENCH_RUN_STAGE3_DIRECT_MAX_TOOL_BUDGET: u64 = 256;
pub const LLM_WORKBENCH_RUN_MAX_ATTEMPT_PROTOCOL_CORRECTIONS: u64 = 1_000_000;
const RESOURCE_STAGE1_DIRECT_CAPABILITY: &str = "resource_classification";
const RESOURCE_STAGE2_DIRECT_CAPABILITY: &str = "resource_classification";
const RESOURCE_STAGE3_DIRECT_CAPABILITY: &str = "resource_stage3_knowledge";
pub const RESOURCE_STAGE1_TOOL_PACKAGE_ID: &str = "resource_index.stage1";
pub const RESOURCE_STAGE1_TOOL_PACKAGE_VERSION: u32 = 5;
pub const RESOURCE_STAGE1_TOOL_PACKAGE_DIGEST: &str =
    "a5abc394dbcd04fb5b6cc324e8be7661f812f4b953a7a2b5e56ff1434a6945b0";
pub const RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V4_VERSION: u32 = 4;
pub const RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V4_DIGEST: &str =
    "94b2e92b67525b2d512711d2f276d1432350c8ff1579456b2f3dbd83882cb636";
pub const RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V3_VERSION: u32 = 3;
pub const RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V3_DIGEST: &str =
    "f6f52c81010524d1886905dc96cc3384a09f7ce274a74920e4f9a4d446b2a1e5";
pub const RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V2_VERSION: u32 = 2;
pub const RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V2_DIGEST: &str =
    "ec9df8ad6815d98b4615b6d0024cfc548f32284a48ca7ec55c1de281d3fd6506";
pub const RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V1_VERSION: u32 = 1;
pub const RESOURCE_STAGE1_TOOL_PACKAGE_LEGACY_V1_DIGEST: &str =
    "e7478392d20e42c0e1d333c2320469b14bf51390eb8b0ef7773418a9e2c5cfb6";
pub const RESOURCE_STAGE2_TOOL_PACKAGE_ID: &str = "resource_index.stage2";
pub const RESOURCE_STAGE2_TOOL_PACKAGE_VERSION: u32 = 6;
pub const RESOURCE_STAGE2_TOOL_PACKAGE_DIGEST: &str =
    "3632df142cc0ea7d810041378e08bae332882da722dd81141feed49155337177";
pub const RESOURCE_STAGE2_TOOL_PACKAGE_LEGACY_V5_VERSION: u32 = 5;
pub const RESOURCE_STAGE2_TOOL_PACKAGE_LEGACY_V5_DIGEST: &str =
    "f2efd8932a2a3899ccfeb504d73f679fcce7ad7e8278efa4458fe6365a3d3d38";
pub const RESOURCE_STAGE3_TOOL_PACKAGE_ID: &str = "resource_index.stage3";
pub const RESOURCE_STAGE3_TOOL_PACKAGE_VERSION: u32 = 3;
pub const RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST: &str =
    "772681cdb193cb27112686d40cbb4083197083b595ecf11922dfda856e2bb79f";
pub const RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_VERSION: u32 = 2;
pub const RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_DIGEST: &str =
    "7fa1e2128392337f7f8b63df0e3a616b00dafef7d61f514ee1a1cf939299a18c";
pub const RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION: u32 = 1;
pub const RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST: &str =
    "164b2a126c481412f09211da32428990b8f19ae8fb34512afb5855a435f37fb6";
const RESOURCE_STAGE3_TOOL_PACKAGE_VERSION_TEXT: &str = "3";
const RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_VERSION_TEXT: &str = "2";
const RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION_TEXT: &str = "1";

#[must_use]
pub fn resource_stage3_tool_package_digest_is_supported(package_digest: &str) -> bool {
    matches!(
        package_digest,
        RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST
            | RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_DIGEST
            | RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST
    )
}

#[must_use]
pub fn resource_stage3_tool_package_ref_is_supported(
    package_id: &str,
    package_version: u32,
    package_digest: &str,
) -> bool {
    package_id == RESOURCE_STAGE3_TOOL_PACKAGE_ID
        && matches!(
            (package_version, package_digest),
            (
                RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
                RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST
            ) | (
                RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_VERSION,
                RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_DIGEST
            ) | (
                RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION,
                RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST
            )
        )
}

#[must_use]
pub fn resource_stage3_tool_package_binding_is_supported(
    package_id: &str,
    package_version: &str,
    package_digest: &str,
) -> bool {
    package_id == RESOURCE_STAGE3_TOOL_PACKAGE_ID
        && matches!(
            (package_version, package_digest),
            (
                RESOURCE_STAGE3_TOOL_PACKAGE_VERSION_TEXT,
                RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST
            ) | (
                RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_VERSION_TEXT,
                RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_DIGEST
            ) | (
                RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION_TEXT,
                RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST
            )
        )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmWorkbenchToolExecutionAuthority {
    pub authority_id: String,
    pub expires_at_unix_ms: u64,
}

impl LlmWorkbenchToolExecutionAuthority {
    pub fn validate(&self, now_unix_ms: u64) -> Result<(), ContractValidationError> {
        validate_identifier("authority_id", &self.authority_id)?;
        if self.expires_at_unix_ms == 0 || now_unix_ms >= self.expires_at_unix_ms {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must be in the future",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchRunState {
    Planning,
    Running,
    Reviewing,
    Cancelling,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchRunExecutionProfile {
    #[default]
    Adaptive,
    SingleResponse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchRunTaskState {
    Blocked,
    Ready,
    Submitted,
    Succeeded,
    Failed,
    Cancelled,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchRunAttemptState {
    Submitting,
    Submitted,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchRunPhase {
    Planner,
    Worker,
    Reviewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchRunEventKind {
    Run,
    Attempt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchExecutionEventKind {
    Message,
    Reasoning,
    ToolCall,
    ToolResult,
    ContextCompaction,
    ProtocolCorrection,
    Terminal,
    TranscriptTruncated,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunUsage {
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub total_tokens: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub provider_calls: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchExecutionTranscriptEvent {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub sequence: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub at_unix_ms: u64,
    pub kind: LlmWorkbenchExecutionEventKind,
    pub phase: Option<LlmWorkbenchRunPhase>,
    pub task_id: Option<String>,
    pub attempt_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injected: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown> | null"))]
    pub payload: Option<serde_json::Value>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub original_size_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunTaskFile {
    pub file_id: String,
    pub name: String,
    #[serde(default = "default_media_type")]
    pub media_type: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunSubmitRequest {
    #[serde(default = "run_schema_version")]
    pub schema_version: String,
    pub run_id: String,
    pub goal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub execution_profile: Option<LlmWorkbenchRunExecutionProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
    pub context: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_files: Vec<LlmWorkbenchRunTaskFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asset_bindings: Vec<LlmToolboxAssetBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_capabilities: Vec<String>,
    #[serde(default = "empty_object")]
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub parameters: serde_json::Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_packages: Vec<LlmWorkbenchToolPackageRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchToolPackageRef {
    pub package_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub package_version: u32,
    pub package_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunReference {
    pub run_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunListRequest {
    #[serde(default = "default_run_list_limit")]
    pub limit: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunAttempt {
    pub attempt_id: String,
    pub state: LlmWorkbenchRunAttemptState,
    pub llm_task_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown> | null"))]
    pub error: Option<serde_json::Value>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub usage: Option<LlmWorkbenchRunUsage>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub tool_calls: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub protocol_corrections: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub compaction_count: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub deadline_at_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub execution_transcript: Option<Vec<LlmWorkbenchExecutionTranscriptEvent>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunTaskSnapshot {
    pub task_id: String,
    pub title: String,
    pub depends_on: Vec<String>,
    pub state: LlmWorkbenchRunTaskState,
    pub attempts: Vec<LlmWorkbenchRunAttempt>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown> | null"))]
    pub error: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunArtifact {
    pub run_artifact_id: String,
    pub artifact_id: String,
    pub source_phase: LlmWorkbenchRunPhase,
    pub source_task_id: Option<String>,
    pub name: String,
    pub media_type: String,
    pub content: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunOrigin {
    pub kind: String,
    pub source_id: String,
    pub display_label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunSnapshot {
    pub schema_version: String,
    pub run_id: String,
    pub agent_name: String,
    pub origin: LlmWorkbenchRunOrigin,
    pub state: LlmWorkbenchRunState,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub phase: Option<LlmWorkbenchRunPhase>,
    pub goal: String,
    pub planned_by_controller: bool,
    pub resolved_route: LlmToolboxRoute,
    pub cancel_requested: bool,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub active_deadline_at_unix_ms: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub tool_calls_used: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub protocol_corrections: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub usage: Option<LlmWorkbenchRunUsage>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub compaction_count: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub event_cursor: Option<u64>,
    pub planner_attempts: Vec<LlmWorkbenchRunAttempt>,
    pub tasks: Vec<LlmWorkbenchRunTaskSnapshot>,
    pub reviewer_attempts: Vec<LlmWorkbenchRunAttempt>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown> | null"))]
    pub final_output: Option<serde_json::Value>,
    pub artifacts: Vec<LlmWorkbenchRunArtifact>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown> | null"))]
    pub error: Option<serde_json::Value>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunSummaryRoute {
    pub channel_id: String,
    pub model_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunTaskCounts {
    pub blocked: u16,
    pub ready: u16,
    pub submitted: u16,
    pub succeeded: u16,
    pub failed: u16,
    pub cancelled: u16,
    pub skipped: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunActiveTask {
    pub task_id: String,
    pub title: String,
    pub state: LlmWorkbenchRunTaskState,
    pub attempt_count: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunSummary {
    pub run_id: String,
    pub agent_name: String,
    pub origin: LlmWorkbenchRunOrigin,
    pub state: LlmWorkbenchRunState,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub phase: Option<LlmWorkbenchRunPhase>,
    pub planned_by_controller: bool,
    pub resolved_route: LlmWorkbenchRunSummaryRoute,
    pub cancel_requested: bool,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub active_deadline_at_unix_ms: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub tool_calls_used: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub protocol_corrections: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub usage: Option<LlmWorkbenchRunUsage>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub compaction_count: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub event_cursor: Option<u64>,
    pub task_counts: LlmWorkbenchRunTaskCounts,
    pub active_tasks: Vec<LlmWorkbenchRunActiveTask>,
    pub final_output_preview: Option<String>,
    pub error_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunEvent {
    pub event_id: String,
    pub run_id: String,
    pub kind: LlmWorkbenchRunEventKind,
    pub phase: Option<LlmWorkbenchRunPhase>,
    pub task_id: Option<String>,
    pub state: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub at_unix_ms: u64,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRunListResult {
    pub schema_version: String,
    pub runs: Vec<LlmWorkbenchRunSummary>,
    pub events: Vec<LlmWorkbenchRunEvent>,
    pub next_cursor: Option<String>,
}

impl LlmWorkbenchToolPackageRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.package_id.is_empty()
            || self.package_id.len() > 128
            || !self
                .package_id
                .starts_with(|character: char| character.is_ascii_lowercase())
            || !self.package_id.chars().all(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || matches!(character, '.' | '_' | '-')
            })
        {
            return Err(ContractValidationError::new(
                "tool_package.package_id",
                "must be a lowercase logical package identifier",
            ));
        }
        if self.package_version == 0 {
            return Err(ContractValidationError::new(
                "tool_package.package_version",
                "must be positive",
            ));
        }
        if self.package_digest.len() != 64
            || !self
                .package_digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        {
            return Err(ContractValidationError::new(
                "tool_package.package_digest",
                "must be a lowercase SHA-256 digest",
            ));
        }
        Ok(())
    }
}

impl LlmWorkbenchRunSubmitRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.validate_with_tool_budget_limit(LLM_WORKBENCH_RUN_MAX_TOOL_BUDGET)
    }

    /// Validates the protected Stage 1 Direct submission path. Callers must
    /// also hold the matching private host context; the ordinary public
    /// request validator remains capped at the 64-call Workbench default.
    pub fn validate_stage1_direct(&self) -> Result<(), ContractValidationError> {
        if self.required_capabilities.len() != 1
            || self.required_capabilities[0] != RESOURCE_STAGE1_DIRECT_CAPABILITY
        {
            return Err(ContractValidationError::new(
                "required_capabilities",
                "trusted Stage 1 submission requires resource_classification only",
            ));
        }
        self.validate_with_tool_budget_limit(LLM_WORKBENCH_RUN_STAGE1_DIRECT_MAX_TOOL_BUDGET)
    }

    /// Validates the protected Stage 2 tool-package submission path. It must
    /// hold exactly the Stage 2 indexing capability and may use the 128-call
    /// budget reserved for the fixed resource tools.
    pub fn validate_stage2_direct(&self) -> Result<(), ContractValidationError> {
        if self.required_capabilities.len() != 1
            || self.required_capabilities[0] != RESOURCE_STAGE2_DIRECT_CAPABILITY
        {
            return Err(ContractValidationError::new(
                "required_capabilities",
                "trusted Stage 2 submission requires resource_classification only",
            ));
        }
        if self.tool_packages
            != [LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE2_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE2_TOOL_PACKAGE_VERSION,
                package_digest: RESOURCE_STAGE2_TOOL_PACKAGE_DIGEST.to_owned(),
            }]
        {
            return Err(ContractValidationError::new(
                "tool_packages",
                "trusted Stage 2 submission requires the exact installed package manifest",
            ));
        }
        self.validate_with_tool_budget_limit(LLM_WORKBENCH_RUN_STAGE2_DIRECT_MAX_TOOL_BUDGET)
    }

    /// Validates the protected Stage 3 knowledge-authoring submission path.
    /// Unlike ordinary submissions, this path requires the exact installed
    /// Stage 3 package manifest and its dedicated capability.
    pub fn validate_stage3_direct(&self) -> Result<(), ContractValidationError> {
        if self.required_capabilities.len() != 1
            || self.required_capabilities[0] != RESOURCE_STAGE3_DIRECT_CAPABILITY
        {
            return Err(ContractValidationError::new(
                "required_capabilities",
                "trusted Stage 3 submission requires resource_stage3_knowledge only",
            ));
        }
        if self.tool_packages
            != [LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
                package_digest: RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned(),
            }]
        {
            return Err(ContractValidationError::new(
                "tool_packages",
                "trusted Stage 3 submission requires the exact installed package manifest",
            ));
        }
        self.validate_with_tool_budget_limit(LLM_WORKBENCH_RUN_STAGE3_DIRECT_MAX_TOOL_BUDGET)
    }

    fn validate_with_tool_budget_limit(
        &self,
        maximum_tool_budget: u64,
    ) -> Result<(), ContractValidationError> {
        validate_schema(&self.schema_version)?;
        validate_run_id(&self.run_id)?;
        if self.goal.trim().is_empty() || self.goal.chars().count() > 32_768 {
            return Err(ContractValidationError::new(
                "goal",
                "must be non-empty and bounded",
            ));
        }
        if self.execution_profile == Some(LlmWorkbenchRunExecutionProfile::SingleResponse) {
            let tool_dependent_capability = self.required_capabilities.iter().any(|capability| {
                matches!(
                    capability.as_str(),
                    "resource_stage2_indexing"
                        | "resource_stage3_knowledge"
                        | "tool_calling"
                        | "web_search"
                )
            });
            let web_search_enabled = self
                .parameters
                .get("features")
                .and_then(serde_json::Value::as_object)
                .and_then(|features| features.get("web_search"))
                .and_then(serde_json::Value::as_bool)
                == Some(true);
            if !self.tool_packages.is_empty()
                || !self.task_files.is_empty()
                || tool_dependent_capability
                || self.parameters.get("tool_budget").is_some()
                || web_search_enabled
            {
                return Err(ContractValidationError::new(
                    "execution_profile",
                    "single_response cannot declare tool-dependent inputs",
                ));
            }
        }
        validate_json_limit(
            "context",
            self.context.as_ref(),
            LLM_WORKBENCH_RUN_MAX_CONTEXT_BYTES,
        )?;
        validate_json_limit(
            "parameters",
            Some(&self.parameters),
            LLM_WORKBENCH_RUN_MAX_PARAMETERS_BYTES,
        )?;
        validate_route_selection(
            &self.channel_id,
            &self.model_id,
            &self.definition_fingerprint,
        )?;
        validate_capabilities(&self.required_capabilities)?;
        validate_parameters(&self.parameters, maximum_tool_budget)?;
        validate_task_files(&self.task_files)?;
        if self.asset_bindings.len() > 16 {
            return Err(ContractValidationError::new(
                "asset_bindings",
                "exceeds the maximum asset binding count",
            ));
        }
        let mut asset_ids = BTreeSet::new();
        let mut handle_ids = BTreeSet::new();
        for binding in &self.asset_bindings {
            binding.validate()?;
            if !asset_ids.insert(binding.asset_id.as_str())
                || !handle_ids.insert(binding.handle.handle_id.as_str())
            {
                return Err(ContractValidationError::new(
                    "asset_bindings",
                    "contains a duplicated asset or handle identifier",
                ));
            }
        }
        if self.tool_packages.len() > LLM_WORKBENCH_RUN_MAX_TOOL_PACKAGES {
            return Err(ContractValidationError::new(
                "tool_packages",
                "exceeds the maximum package reference count",
            ));
        }
        let mut package_ids = BTreeSet::new();
        for package in &self.tool_packages {
            package.validate()?;
            if !package_ids.insert(package.package_id.as_str()) {
                return Err(ContractValidationError::new(
                    "tool_packages",
                    "contains a duplicated package reference",
                ));
            }
        }
        if sidecar_safe_json_size(self).is_none_or(|size| size > LLM_WORKBENCH_RUN_MAX_SUBMIT_BYTES)
        {
            return Err(ContractValidationError::new(
                "run_request",
                "exceeds the sidecar-safe encoded size limit",
            ));
        }
        Ok(())
    }
}

impl LlmWorkbenchRunReference {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_run_id(&self.run_id)
    }
}

impl LlmWorkbenchRunListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.limit == 0 || self.limit > LLM_WORKBENCH_RUN_MAX_LIST_LIMIT {
            return Err(ContractValidationError::new(
                "limit",
                "must be between 1 and 50",
            ));
        }
        if self.cursor.as_ref().is_some_and(|cursor| {
            cursor.is_empty()
                || cursor.len() > 256
                || !cursor.is_ascii()
                || cursor.chars().any(char::is_whitespace)
        }) {
            return Err(ContractValidationError::new("cursor", "is invalid"));
        }
        Ok(())
    }
}

impl LlmWorkbenchRunSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_schema(&self.schema_version)?;
        validate_run_id(&self.run_id)?;
        validate_agent_name(&self.agent_name)?;
        validate_run_origin(&self.origin)?;
        self.resolved_route.validate()?;
        validate_attempts(&self.planner_attempts, LlmWorkbenchRunPhase::Planner, None)?;
        validate_attempts(
            &self.reviewer_attempts,
            LlmWorkbenchRunPhase::Reviewer,
            None,
        )?;
        if self.tasks.len() > LLM_WORKBENCH_RUN_MAX_TASKS {
            return Err(ContractValidationError::new(
                "tasks",
                "exceeds the run task limit",
            ));
        }
        for task in &self.tasks {
            validate_task_id(&task.task_id)?;
            validate_attempts(
                &task.attempts,
                LlmWorkbenchRunPhase::Worker,
                Some(&task.task_id),
            )?;
            validate_error(task.error.as_ref())?;
        }
        validate_artifacts(&self.artifacts)?;
        validate_error(self.error.as_ref())?;
        validate_timestamps(
            self.created_at_unix_ms,
            self.updated_at_unix_ms,
            self.revision,
        )
    }
}

impl LlmWorkbenchRunListResult {
    pub fn validate(&self, requested_limit: u16) -> Result<(), ContractValidationError> {
        validate_schema(&self.schema_version)?;
        if requested_limit == 0
            || requested_limit > LLM_WORKBENCH_RUN_MAX_LIST_LIMIT
            || self.runs.len() > usize::from(requested_limit)
            || self.events.len() > LLM_WORKBENCH_RUN_MAX_EVENTS
        {
            return Err(ContractValidationError::new(
                "run_list",
                "exceeds the requested bounds",
            ));
        }
        let mut run_ids = BTreeSet::new();
        let mut previous: Option<(u64, &str)> = None;
        for run in &self.runs {
            validate_run_id(&run.run_id)?;
            validate_agent_name(&run.agent_name)?;
            validate_run_origin(&run.origin)?;
            validate_identifier("channel_id", &run.resolved_route.channel_id)?;
            validate_identifier("model_id", &run.resolved_route.model_id)?;
            validate_timestamps(run.created_at_unix_ms, run.updated_at_unix_ms, run.revision)?;
            if run.active_tasks.len() > LLM_WORKBENCH_RUN_MAX_TASKS
                || run
                    .final_output_preview
                    .as_ref()
                    .is_some_and(|value| value.chars().count() > 4096)
            {
                return Err(ContractValidationError::new(
                    "run_summary",
                    "is not bounded",
                ));
            }
            for task in &run.active_tasks {
                validate_task_id(&task.task_id)?;
                if task.title.is_empty()
                    || task.title.chars().count() > 160
                    || task.attempt_count > 3
                {
                    return Err(ContractValidationError::new(
                        "active_tasks",
                        "contains invalid task data",
                    ));
                }
            }
            validate_optional_code(run.error_code.as_deref())?;
            if !run_ids.insert(run.run_id.as_str()) {
                return Err(ContractValidationError::new("runs", "must be unique"));
            }
            let key = (run.updated_at_unix_ms, run.run_id.as_str());
            if previous.is_some_and(|previous| {
                previous.0 < key.0 || (previous.0 == key.0 && previous.1 >= key.1)
            }) {
                return Err(ContractValidationError::new(
                    "runs",
                    "must use stable newest-first order",
                ));
            }
            previous = Some(key);
        }
        let mut event_ids = BTreeSet::new();
        for event in &self.events {
            if event.event_id.is_empty()
                || event.event_id.len() > 320
                || !event.event_id.is_ascii()
                || event.event_id.chars().any(char::is_whitespace)
            {
                return Err(ContractValidationError::new("event_id", "is invalid"));
            }
            validate_run_id(&event.run_id)?;
            if !run_ids.contains(event.run_id.as_str())
                || !event_ids.insert(event.event_id.as_str())
            {
                return Err(ContractValidationError::new(
                    "events",
                    "must link uniquely to this page",
                ));
            }
            if event.at_unix_ms == 0 || event.state.is_empty() || event.state.len() > 32 {
                return Err(ContractValidationError::new(
                    "events",
                    "contains invalid event data",
                ));
            }
            validate_optional_code(event.error_code.as_deref())?;
        }
        if self
            .next_cursor
            .as_ref()
            .is_some_and(|cursor| cursor.is_empty() || cursor.len() > 256)
        {
            return Err(ContractValidationError::new("next_cursor", "is invalid"));
        }
        Ok(())
    }
}

fn validate_agent_name(value: &str) -> Result<(), ContractValidationError> {
    if value.trim() != value
        || value.is_empty()
        || value.chars().count() > 64
        || value.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            "agent_name",
            "must be a Workbench-generated bounded visible label",
        ));
    }
    Ok(())
}

fn validate_run_origin(origin: &LlmWorkbenchRunOrigin) -> Result<(), ContractValidationError> {
    if origin.kind.is_empty()
        || origin.kind.len() > 32
        || !origin
            .kind
            .starts_with(|character: char| character.is_ascii_lowercase())
        || !origin.kind.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        })
    {
        return Err(ContractValidationError::new("origin.kind", "is invalid"));
    }
    validate_identifier("origin.source_id", &origin.source_id)?;
    if origin.display_label.trim() != origin.display_label
        || origin.display_label.is_empty()
        || origin.display_label.chars().count() > 160
        || origin.display_label.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            "origin.display_label",
            "is invalid",
        ));
    }
    Ok(())
}

fn validate_task_files(files: &[LlmWorkbenchRunTaskFile]) -> Result<(), ContractValidationError> {
    if files.len() > 64 {
        return Err(ContractValidationError::new(
            "task_files",
            "exceeds the task file limit",
        ));
    }
    let mut file_ids = BTreeSet::new();
    let mut total_characters = 0usize;
    for file in files {
        validate_identifier("task_file.file_id", &file.file_id)?;
        if !file_ids.insert(file.file_id.as_str())
            || file.name.is_empty()
            || file.name.chars().count() > 256
            || file.media_type.is_empty()
            || file.media_type.chars().count() > 128
        {
            return Err(ContractValidationError::new(
                "task_files",
                "contains invalid metadata",
            ));
        }
        let characters = file.content.chars().count();
        total_characters = total_characters.saturating_add(characters);
        if characters > 1_048_576 || total_characters > 8_388_608 {
            return Err(ContractValidationError::new(
                "task_files",
                "contains too much text",
            ));
        }
    }
    Ok(())
}

fn validate_artifacts(
    artifacts: &[LlmWorkbenchRunArtifact],
) -> Result<(), ContractValidationError> {
    if artifacts.len() > 64 {
        return Err(ContractValidationError::new(
            "artifacts",
            "exceeds the artifact limit",
        ));
    }
    let mut ids = BTreeSet::new();
    let mut total_bytes = 0u64;
    for artifact in artifacts {
        validate_identifier("run_artifact_id", &artifact.run_artifact_id)?;
        validate_identifier("artifact_id", &artifact.artifact_id)?;
        if !ids.insert(artifact.run_artifact_id.as_str())
            || artifact.name.is_empty()
            || artifact.name.chars().count() > 256
            || artifact.media_type.is_empty()
            || artifact.media_type.chars().count() > 128
            || artifact.size_bytes != artifact.content.len() as u64
            || artifact.sha256.len() != 64
            || !artifact
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(ContractValidationError::new(
                "artifacts",
                "contains invalid artifact data",
            ));
        }
        if let Some(task_id) = &artifact.source_task_id {
            validate_task_id(task_id)?;
        }
        if matches!(artifact.source_phase, LlmWorkbenchRunPhase::Planner)
            || (matches!(artifact.source_phase, LlmWorkbenchRunPhase::Worker)
                != artifact.source_task_id.is_some())
        {
            return Err(ContractValidationError::new(
                "artifacts",
                "must identify the worker task and only the worker task",
            ));
        }
        total_bytes = total_bytes.saturating_add(artifact.size_bytes);
    }
    if total_bytes > 2_097_152 {
        return Err(ContractValidationError::new(
            "artifacts",
            "exceeds the artifact byte limit",
        ));
    }
    Ok(())
}

fn validate_parameters(
    parameters: &serde_json::Value,
    maximum_tool_budget: u64,
) -> Result<(), ContractValidationError> {
    let Some(parameters) = parameters.as_object() else {
        return Err(ContractValidationError::new(
            "parameters",
            "must be an object",
        ));
    };
    const FORBIDDEN: &[&str] = &[
        "agent_session_timeout_seconds",
        "allowed_tools",
        "continuation",
        "documents",
        "enabled_tools",
        "enable_search",
        "function_call",
        "functions",
        "input",
        "messages",
        "model",
        "prompt",
        "provider_turn_timeout_seconds",
        "query",
        "search_options",
        "stream",
        "tool_call_id",
        "tool_calls",
        "tool_choice",
        "tool_definitions",
        "tool_prompt",
        "tool_protocol",
        "tool_registry",
        "tools",
        "timeout_ms",
        "web_search_options",
    ];
    if FORBIDDEN.iter().any(|key| parameters.contains_key(*key)) {
        return Err(ContractValidationError::new(
            "parameters",
            "cannot carry tools or provider request controls",
        ));
    }
    if let Some(features) = parameters.get("features") {
        let Some(features) = features.as_object() else {
            return Err(ContractValidationError::new(
                "features",
                "must be an object",
            ));
        };
        if features.iter().any(|(key, value)| {
            !matches!(key.as_str(), "thinking" | "web_search") || !value.is_boolean()
        }) {
            return Err(ContractValidationError::new(
                "features",
                "contains an unsupported feature",
            ));
        }
    }
    if let Some(tool_budget) = parameters.get("tool_budget") {
        let valid = tool_budget
            .as_u64()
            .is_some_and(|value| (1..=maximum_tool_budget).contains(&value));
        if !valid {
            return Err(ContractValidationError::new(
                "tool_budget",
                "must be an integer within the authorized tool budget",
            ));
        }
    }
    if let Some(provider_options) = parameters.get("provider_options") {
        let Some(provider_options) = provider_options.as_object() else {
            return Err(ContractValidationError::new(
                "provider_options",
                "must be an object",
            ));
        };
        const RESERVED: &[&str] = &[
            "agent_session_timeout_seconds",
            "allowed_tools",
            "documents",
            "enabled_tools",
            "enable_search",
            "function_call",
            "functions",
            "input",
            "max_output_tokens",
            "max_tokens",
            "messages",
            "model",
            "prompt",
            "provider_turn_timeout_seconds",
            "query",
            "response_format",
            "search_options",
            "stream",
            "temperature",
            "timeout_ms",
            "tool_call_id",
            "tool_calls",
            "tool_choice",
            "tool_definitions",
            "tool_prompt",
            "tool_protocol",
            "tool_registry",
            "tools",
            "top_p",
            "web_search_options",
        ];
        if RESERVED
            .iter()
            .any(|key| provider_options.contains_key(*key))
        {
            return Err(ContractValidationError::new(
                "provider_options",
                "cannot override request controls",
            ));
        }
    }
    Ok(())
}

fn validate_route_selection(
    channel_id: &Option<String>,
    model_id: &Option<String>,
    fingerprint: &Option<String>,
) -> Result<(), ContractValidationError> {
    match (channel_id, model_id) {
        (None, None) if fingerprint.is_none() => Ok(()),
        (Some(channel), Some(model)) => {
            validate_identifier("channel_id", channel)?;
            validate_identifier("model_id", model)?;
            if fingerprint.as_ref().is_some_and(|value| {
                value.len() != 64
                    || !value
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            }) {
                return Err(ContractValidationError::new(
                    "definition_fingerprint",
                    "is invalid",
                ));
            }
            Ok(())
        }
        _ => Err(ContractValidationError::new(
            "route",
            "must be fully specified or omitted",
        )),
    }
}

fn validate_capabilities(values: &[String]) -> Result<(), ContractValidationError> {
    if values.len() > 8
        || values.windows(2).any(|pair| pair[0] >= pair[1])
        || values.iter().any(|value| {
            value.is_empty()
                || value.len() > 64
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
    {
        return Err(ContractValidationError::new(
            "required_capabilities",
            "must be sorted, unique, and bounded",
        ));
    }
    Ok(())
}

fn validate_attempts(
    attempts: &[LlmWorkbenchRunAttempt],
    expected_phase: LlmWorkbenchRunPhase,
    expected_task_id: Option<&str>,
) -> Result<(), ContractValidationError> {
    if attempts.len() > 3 {
        return Err(ContractValidationError::new(
            "attempts",
            "exceeds the stage attempt limit",
        ));
    }
    for attempt in attempts {
        validate_identifier("attempt_id", &attempt.attempt_id)?;
        if let Some(task_id) = &attempt.llm_task_id {
            validate_identifier("llm_task_id", task_id)?;
        }
        validate_timestamps(attempt.created_at_unix_ms, attempt.updated_at_unix_ms, 1)?;
        if attempt
            .tool_calls
            .is_some_and(|value| value > LLM_WORKBENCH_RUN_STAGE1_DIRECT_MAX_TOOL_BUDGET)
            || attempt
                .protocol_corrections
                .is_some_and(|value| value > LLM_WORKBENCH_RUN_MAX_ATTEMPT_PROTOCOL_CORRECTIONS)
            || attempt.compaction_count.is_some_and(|value| value > 128)
            || attempt.deadline_at_unix_ms == Some(0)
        {
            return Err(ContractValidationError::new(
                "attempt_observability",
                "contains invalid counters or deadline",
            ));
        }
        validate_error(attempt.error.as_ref())?;
        validate_execution_transcript(attempt, expected_phase, expected_task_id)?;
    }
    Ok(())
}

fn validate_execution_transcript(
    attempt: &LlmWorkbenchRunAttempt,
    expected_phase: LlmWorkbenchRunPhase,
    expected_task_id: Option<&str>,
) -> Result<(), ContractValidationError> {
    let execution_transcript = attempt.execution_transcript.as_deref().unwrap_or(&[]);
    if execution_transcript.len() > 128 {
        return Err(ContractValidationError::new(
            "execution_transcript",
            "exceeds the event limit",
        ));
    }
    if serde_json::to_vec(execution_transcript).map_or(true, |encoded| encoded.len() > 98_304) {
        return Err(ContractValidationError::new(
            "execution_transcript",
            "exceeds the encoded size limit",
        ));
    }
    for (index, event) in execution_transcript.iter().enumerate() {
        if event.sequence as usize != index + 1
            || event.at_unix_ms == 0
            || event.phase != Some(expected_phase)
            || event.task_id.as_deref() != expected_task_id
            || event.attempt_id != attempt.attempt_id
        {
            return Err(ContractValidationError::new(
                "execution_transcript",
                "contains an invalid event identity",
            ));
        }
        if serde_json::to_vec(event).map_or(true, |encoded| encoded.len() > 12_288) {
            return Err(ContractValidationError::new(
                "execution_transcript",
                "contains an oversized event",
            ));
        }
    }
    Ok(())
}

fn validate_error(error: Option<&serde_json::Value>) -> Result<(), ContractValidationError> {
    if let Some(error) = error {
        let Some(object) = error.as_object() else {
            return Err(ContractValidationError::new("error", "must be an object"));
        };
        let Some(code) = object.get("code").and_then(serde_json::Value::as_str) else {
            return Err(ContractValidationError::new("error.code", "is required"));
        };
        validate_namespace("error.code", code)?;
        validate_json_limit("error", Some(error), 16_384)?;
    }
    Ok(())
}

fn validate_optional_code(code: Option<&str>) -> Result<(), ContractValidationError> {
    match code {
        Some(code) => validate_namespace("error_code", code),
        None => Ok(()),
    }
}

fn validate_timestamps(
    created: u64,
    updated: u64,
    revision: u64,
) -> Result<(), ContractValidationError> {
    if created == 0 || updated < created || revision == 0 {
        return Err(ContractValidationError::new("timestamps", "are invalid"));
    }
    Ok(())
}

fn validate_json_limit(
    field: &'static str,
    value: Option<&serde_json::Value>,
    limit: usize,
) -> Result<(), ContractValidationError> {
    if value.is_some_and(|value| {
        serde_json::to_vec(value).map_or(true, |encoded| encoded.len() > limit)
    }) {
        return Err(ContractValidationError::new(
            field,
            "exceeds the encoded size limit",
        ));
    }
    Ok(())
}

fn sidecar_safe_json_size(value: &impl Serialize) -> Option<usize> {
    let encoded = serde_json::to_string(value).ok()?;
    Some(
        encoded
            .chars()
            .map(|character| {
                if character.is_ascii() {
                    1
                } else if u32::from(character) <= 0xffff {
                    6
                } else {
                    12
                }
            })
            .sum(),
    )
}

fn validate_schema(value: &str) -> Result<(), ContractValidationError> {
    if value != LLM_WORKBENCH_RUN_SCHEMA_VERSION {
        return Err(ContractValidationError::new(
            "schema_version",
            "must be 1.0",
        ));
    }
    Ok(())
}

fn validate_run_id(value: &str) -> Result<(), ContractValidationError> {
    if value.len() > 96 || !valid_workbench_id(value) {
        return Err(ContractValidationError::new("run_id", "is invalid"));
    }
    Ok(())
}

fn validate_task_id(value: &str) -> Result<(), ContractValidationError> {
    if value.len() > 64 || !valid_workbench_id(value) {
        return Err(ContractValidationError::new("task_id", "is invalid"));
    }
    Ok(())
}

fn valid_workbench_id(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

fn run_schema_version() -> String {
    LLM_WORKBENCH_RUN_SCHEMA_VERSION.to_owned()
}

fn empty_object() -> serde_json::Value {
    serde_json::json!({})
}

fn default_media_type() -> String {
    "text/plain".to_owned()
}

const fn default_run_list_limit() -> u16 {
    20
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> LlmWorkbenchRunSubmitRequest {
        LlmWorkbenchRunSubmitRequest {
            schema_version: LLM_WORKBENCH_RUN_SCHEMA_VERSION.to_owned(),
            run_id: "run-1".to_owned(),
            goal: "Produce the requested result".to_owned(),
            execution_profile: None,
            context: None,
            task_files: vec![],
            asset_bindings: vec![],
            channel_id: None,
            model_id: None,
            definition_fingerprint: None,
            required_capabilities: vec![],
            parameters: serde_json::json!({}),
            tool_packages: vec![],
        }
    }

    #[test]
    fn tool_execution_authority_is_fail_closed_at_expiry() {
        let authority = LlmWorkbenchToolExecutionAuthority {
            authority_id: "tool-authority-1".to_owned(),
            expires_at_unix_ms: 100,
        };
        assert!(authority.validate(99).is_ok());
        assert!(authority.validate(100).is_err());
        assert!(authority.validate(101).is_err());
    }

    #[test]
    fn automatic_run_accepts_a_goal_without_a_caller_graph() {
        assert!(request().validate().is_ok());
    }

    #[test]
    fn single_response_is_bounded_and_rejects_tool_dependent_inputs() {
        let mut candidate = request();
        candidate.execution_profile = Some(LlmWorkbenchRunExecutionProfile::SingleResponse);
        assert!(candidate.validate().is_ok());

        candidate.required_capabilities = vec!["vision_input".to_owned()];
        candidate.parameters = serde_json::json!({"features": {"thinking": true}});
        assert!(candidate.validate().is_ok());

        candidate.required_capabilities = vec!["web_search".to_owned()];
        assert!(candidate.validate().is_err());
        candidate.required_capabilities.clear();

        candidate.parameters = serde_json::json!({"features": {"web_search": true}});
        assert!(candidate.validate().is_err());
        candidate.parameters = serde_json::json!({"tool_budget": 1});
        assert!(candidate.validate().is_err());
        candidate.parameters = serde_json::json!({});

        candidate.task_files = vec![LlmWorkbenchRunTaskFile {
            file_id: "task-file-1".to_owned(),
            name: "context.txt".to_owned(),
            media_type: "text/plain".to_owned(),
            content: "context".to_owned(),
        }];
        assert!(candidate.validate().is_err());
        candidate.task_files.clear();

        candidate.tool_packages = vec![LlmWorkbenchToolPackageRef {
            package_id: "test.package".to_owned(),
            package_version: 1,
            package_digest: "a".repeat(64),
        }];
        assert!(candidate.validate().is_err());
    }

    #[test]
    fn public_submit_cannot_name_the_workbench_agent() {
        let mut encoded = serde_json::to_value(request()).expect("serializable request");
        encoded
            .as_object_mut()
            .expect("request object")
            .insert("display_name".to_owned(), serde_json::json!("外部命名"));
        assert!(serde_json::from_value::<LlmWorkbenchRunSubmitRequest>(encoded).is_err());
    }

    #[test]
    fn workbench_generated_name_and_trusted_origin_are_bounded() {
        assert!(validate_agent_name("资源索引智能体").is_ok());
        assert!(validate_agent_name("").is_err());
        assert!(validate_agent_name("\n").is_err());
        let origin = LlmWorkbenchRunOrigin {
            kind: "resource_stage".to_owned(),
            source_id: "resource_stage1".to_owned(),
            display_label: "资源管理器：第一阶段索引".to_owned(),
        };
        assert!(validate_run_origin(&origin).is_ok());
        assert!(
            validate_run_origin(&LlmWorkbenchRunOrigin {
                kind: "ResourceStage".to_owned(),
                ..origin
            })
            .is_err()
        );
    }

    #[test]
    fn caller_cannot_inject_tools_or_continuations() {
        for parameters in [
            serde_json::json!({"agent_session_timeout_seconds": 600}),
            serde_json::json!({"tools": []}),
            serde_json::json!({"allowed_tools": ["web_search"]}),
            serde_json::json!({"enabled_tools": ["web_search"]}),
            serde_json::json!({"tool_definitions": []}),
            serde_json::json!({"tool_prompt": "override"}),
            serde_json::json!({"tool_protocol": "override"}),
            serde_json::json!({"tool_registry": {}}),
            serde_json::json!({"continuation": {"parent_step_id": "x"}}),
            serde_json::json!({"provider_options": {"tool_choice": "auto"}}),
            serde_json::json!({"provider_options": {"tool_registry": {}}}),
            serde_json::json!({"enable_search": true}),
            serde_json::json!({"search_options": {}}),
            serde_json::json!({"web_search_options": {}}),
            serde_json::json!({"provider_options": {"enable_search": true}}),
            serde_json::json!({"provider_options": {"search_options": {}}}),
            serde_json::json!({"provider_options": {"web_search_options": {}}}),
            serde_json::json!({"provider_turn_timeout_seconds": 120}),
            serde_json::json!({"timeout_ms": 1_200_000}),
            serde_json::json!({"provider_options": {"agent_session_timeout_seconds": 600}}),
            serde_json::json!({"provider_options": {"provider_turn_timeout_seconds": 120}}),
            serde_json::json!({"provider_options": {"timeout_ms": 1_200_000}}),
            serde_json::json!({"tool_budget": true}),
            serde_json::json!({"tool_budget": 0}),
            serde_json::json!({"tool_budget": 65}),
        ] {
            let mut candidate = request();
            candidate.parameters = parameters;
            assert!(candidate.validate().is_err());
        }
        for tool_budget in 1..=64 {
            let mut candidate = request();
            candidate.parameters = serde_json::json!({"tool_budget": tool_budget});
            assert!(candidate.validate().is_ok());
        }
    }

    #[test]
    fn protected_stage1_direct_budget_is_256_and_public_budget_stays_at_64() {
        let mut candidate = request();
        candidate.required_capabilities = vec![RESOURCE_STAGE1_DIRECT_CAPABILITY.to_owned()];
        candidate.parameters = serde_json::json!({"tool_budget": 256});
        assert!(candidate.validate().is_err());
        assert!(candidate.validate_stage1_direct().is_ok());

        candidate.parameters = serde_json::json!({"tool_budget": 257});
        assert!(candidate.validate_stage1_direct().is_err());

        candidate.parameters = serde_json::json!({"tool_budget": 256});
        candidate.required_capabilities = vec!["tool_calling".to_owned()];
        assert!(candidate.validate_stage1_direct().is_err());
    }

    #[test]
    fn protected_stage2_direct_requires_the_exact_installed_package_and_budget() {
        let mut candidate = request();
        candidate.required_capabilities = vec![RESOURCE_STAGE2_DIRECT_CAPABILITY.to_owned()];
        candidate.parameters = serde_json::json!({"tool_budget": 128});
        candidate.tool_packages = vec![LlmWorkbenchToolPackageRef {
            package_id: RESOURCE_STAGE2_TOOL_PACKAGE_ID.to_owned(),
            package_version: RESOURCE_STAGE2_TOOL_PACKAGE_VERSION,
            package_digest: RESOURCE_STAGE2_TOOL_PACKAGE_DIGEST.to_owned(),
        }];
        assert!(candidate.validate().is_err());
        assert!(candidate.validate_stage2_direct().is_ok());

        candidate.parameters = serde_json::json!({"tool_budget": 129});
        assert!(candidate.validate_stage2_direct().is_err());
        candidate.parameters = serde_json::json!({"tool_budget": 128});
        candidate.tool_packages[0].package_digest = "f".repeat(64);
        assert!(candidate.validate_stage2_direct().is_err());
        candidate.tool_packages.clear();
        assert!(candidate.validate_stage2_direct().is_err());
    }

    #[test]
    fn protected_stage3_direct_requires_the_exact_installed_package() {
        let mut candidate = request();
        candidate.required_capabilities = vec![RESOURCE_STAGE3_DIRECT_CAPABILITY.to_owned()];
        candidate.parameters = serde_json::json!({"tool_budget": 256});
        candidate.tool_packages = vec![LlmWorkbenchToolPackageRef {
            package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
            package_version: RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
            package_digest: RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned(),
        }];
        assert!(candidate.validate().is_err());
        assert!(candidate.validate_stage3_direct().is_ok());

        candidate.tool_packages[0].package_digest = "f".repeat(64);
        assert!(candidate.validate_stage3_direct().is_err());
        candidate.tool_packages.clear();
        assert!(candidate.validate_stage3_direct().is_err());
    }

    #[test]
    fn stage3_package_support_distinguishes_new_submits_from_frozen_legacy_bindings() {
        assert!(resource_stage3_tool_package_ref_is_supported(
            RESOURCE_STAGE3_TOOL_PACKAGE_ID,
            RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
            RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST,
        ));
        assert!(resource_stage3_tool_package_ref_is_supported(
            RESOURCE_STAGE3_TOOL_PACKAGE_ID,
            RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_VERSION,
            RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_DIGEST,
        ));
        assert!(resource_stage3_tool_package_ref_is_supported(
            RESOURCE_STAGE3_TOOL_PACKAGE_ID,
            RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION,
            RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST,
        ));
        assert!(resource_stage3_tool_package_binding_is_supported(
            RESOURCE_STAGE3_TOOL_PACKAGE_ID,
            "2",
            RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_DIGEST,
        ));
        assert!(resource_stage3_tool_package_binding_is_supported(
            RESOURCE_STAGE3_TOOL_PACKAGE_ID,
            "1",
            RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST,
        ));
        assert!(!resource_stage3_tool_package_binding_is_supported(
            RESOURCE_STAGE3_TOOL_PACKAGE_ID,
            "01",
            RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST,
        ));
        assert!(resource_stage3_tool_package_digest_is_supported(
            RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V2_DIGEST,
        ));
        assert!(resource_stage3_tool_package_digest_is_supported(
            RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST,
        ));
        assert!(!resource_stage3_tool_package_ref_is_supported(
            RESOURCE_STAGE3_TOOL_PACKAGE_ID,
            RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
            RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST,
        ));

        let mut legacy_submit = request();
        legacy_submit.required_capabilities = vec![RESOURCE_STAGE3_DIRECT_CAPABILITY.to_owned()];
        legacy_submit.parameters = serde_json::json!({"tool_budget": 256});
        legacy_submit.tool_packages = vec![LlmWorkbenchToolPackageRef {
            package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
            package_version: RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION,
            package_digest: RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST.to_owned(),
        }];
        assert!(legacy_submit.validate_stage3_direct().is_err());
    }

    #[test]
    fn public_request_rejects_internal_graph_controls() {
        let encoded = serde_json::json!({
            "run_id": "run-1",
            "goal": "Do the work",
            "tasks": [],
            "max_concurrent": 8
        });
        assert!(serde_json::from_value::<LlmWorkbenchRunSubmitRequest>(encoded).is_err());
    }

    #[test]
    fn run_attempt_transcript_is_typed_and_legacy_attempts_remain_readable() {
        let legacy = serde_json::json!({
            "attempt_id": "worker-1",
            "state": "submitted",
            "llm_task_id": null,
            "created_at_unix_ms": 1,
            "updated_at_unix_ms": 2,
            "error": null
        });
        let legacy_attempt =
            serde_json::from_value::<LlmWorkbenchRunAttempt>(legacy).expect("legacy attempt");
        assert!(legacy_attempt.execution_transcript.is_none());
        assert!(legacy_attempt.usage.is_none());
        assert!(legacy_attempt.tool_calls.is_none());
        assert!(legacy_attempt.protocol_corrections.is_none());
        assert!(legacy_attempt.compaction_count.is_none());
        assert!(legacy_attempt.deadline_at_unix_ms.is_none());

        let current = serde_json::json!({
            "attempt_id": "worker-1",
            "state": "failed",
            "llm_task_id": "task-1",
            "created_at_unix_ms": 1,
            "updated_at_unix_ms": 2,
            "error": {"code": "llm.test_failed"},
            "protocol_corrections": 2,
            "execution_transcript": [{
                "sequence": 1,
                "at_unix_ms": 2,
                "kind": "terminal",
                "phase": "worker",
                "task_id": "task-1",
                "attempt_id": "worker-1",
                "status": "failed",
                "payload": {"error": {"code": "llm.test_failed"}},
                "truncated": false
            }]
        });
        let current_attempt =
            serde_json::from_value::<LlmWorkbenchRunAttempt>(current).expect("typed transcript");
        let execution_transcript = current_attempt
            .execution_transcript
            .expect("current transcript");
        assert_eq!(current_attempt.protocol_corrections, Some(2));
        assert_eq!(execution_transcript.len(), 1);
        assert_eq!(
            execution_transcript[0].kind,
            LlmWorkbenchExecutionEventKind::Terminal
        );
    }

    #[test]
    fn legacy_run_views_default_additive_observability_to_unknown() {
        let legacy_snapshot = serde_json::json!({
            "schema_version": "1.0",
            "run_id": "legacy-run",
            "agent_name": "legacy",
            "origin": {
                "kind": "workbench",
                "source_id": "legacy",
                "display_label": "Legacy"
            },
            "state": "running",
            "goal": "continue",
            "planned_by_controller": true,
            "resolved_route": {
                "channel_id": "legacy",
                "model_id": "legacy-model",
                "definition_fingerprint": "a".repeat(64)
            },
            "cancel_requested": false,
            "planner_attempts": [],
            "tasks": [],
            "reviewer_attempts": [],
            "final_output": null,
            "artifacts": [],
            "error": null,
            "created_at_unix_ms": 1,
            "updated_at_unix_ms": 2,
            "revision": 1
        });
        let snapshot = serde_json::from_value::<LlmWorkbenchRunSnapshot>(legacy_snapshot)
            .expect("legacy snapshot");
        assert!(snapshot.phase.is_none());
        assert!(snapshot.active_deadline_at_unix_ms.is_none());
        assert!(snapshot.tool_calls_used.is_none());
        assert!(snapshot.protocol_corrections.is_none());
        assert!(snapshot.usage.is_none());
        assert!(snapshot.compaction_count.is_none());
        assert!(snapshot.event_cursor.is_none());

        let legacy_summary = serde_json::json!({
            "run_id": "legacy-run",
            "agent_name": "legacy",
            "origin": {
                "kind": "workbench",
                "source_id": "legacy",
                "display_label": "Legacy"
            },
            "state": "running",
            "planned_by_controller": true,
            "resolved_route": {
                "channel_id": "legacy",
                "model_id": "legacy-model"
            },
            "cancel_requested": false,
            "task_counts": {
                "blocked": 0,
                "ready": 0,
                "submitted": 0,
                "succeeded": 0,
                "failed": 0,
                "cancelled": 0,
                "skipped": 0
            },
            "active_tasks": [],
            "final_output_preview": null,
            "error_code": null,
            "created_at_unix_ms": 1,
            "updated_at_unix_ms": 2,
            "revision": 1
        });
        let summary = serde_json::from_value::<LlmWorkbenchRunSummary>(legacy_summary)
            .expect("legacy summary");
        assert!(summary.phase.is_none());
        assert!(summary.active_deadline_at_unix_ms.is_none());
        assert!(summary.tool_calls_used.is_none());
        assert!(summary.protocol_corrections.is_none());
        assert!(summary.usage.is_none());
        assert!(summary.compaction_count.is_none());
        assert!(summary.event_cursor.is_none());
    }
}
