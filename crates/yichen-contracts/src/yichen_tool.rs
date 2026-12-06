use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validation::{validate_identifier, validate_namespace};
use crate::{
    ConfirmationBinding, ConfirmationRisk, ContractValidationError, ErrorEnvelope,
    IdempotencyContext,
};

pub const YICHEN_TOOL_SCHEMA_MAX_BYTES: usize = 65_536;
pub const YICHEN_TOOL_ARGUMENTS_MAX_BYTES: usize = 49_152;
pub const YICHEN_TOOL_RESULT_MAX_BYTES: u32 = 1_048_576;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenToolExecutionMode {
    FrontendOnly,
    Immediate,
    Task,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenToolSideEffect {
    None,
    Read,
    Write,
    FileMutation,
    External,
    Administrative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenToolConfirmationPolicy {
    NotRequired,
    BeforeExecution,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenToolWorkspaceScope {
    Personal,
    Server,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenToolIdentityKind {
    FormalDevice,
    Temporary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolExecutionLimits {
    pub timeout_ms: u32,
    pub max_result_bytes: u32,
    pub max_concurrency: u16,
}

impl YichenToolExecutionLimits {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if !(100..=300_000).contains(&self.timeout_ms) {
            return Err(ContractValidationError::new(
                "execution_limits.timeout_ms",
                "must be between 100 and 300000",
            ));
        }
        if self.max_result_bytes == 0 || self.max_result_bytes > YICHEN_TOOL_RESULT_MAX_BYTES {
            return Err(ContractValidationError::new(
                "execution_limits.max_result_bytes",
                "must be within the tool result limit",
            ));
        }
        if !(1..=64).contains(&self.max_concurrency) {
            return Err(ContractValidationError::new(
                "execution_limits.max_concurrency",
                "must be between 1 and 64",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolDefinition {
    pub tool_id: String,
    pub package_id: String,
    pub version: String,
    pub display_name: String,
    pub summary: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub input_schema: Value,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub output_schema: Value,
    pub execution_mode: YichenToolExecutionMode,
    pub side_effect: YichenToolSideEffect,
    pub risk: ConfirmationRisk,
    pub confirmation_policy: YichenToolConfirmationPolicy,
    pub workspace_scopes: Vec<YichenToolWorkspaceScope>,
    pub identity_kinds: Vec<YichenToolIdentityKind>,
    pub required_permissions: Vec<String>,
    pub execution_limits: Option<YichenToolExecutionLimits>,
    pub manual_ref: String,
    pub provider_module: String,
}

impl YichenToolDefinition {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("tool_id", &self.tool_id)?;
        validate_namespace("package_id", &self.package_id)?;
        if !self.tool_id.starts_with(&format!("{}.", self.package_id)) {
            return Err(ContractValidationError::new(
                "tool_id",
                "must be namespaced below package_id",
            ));
        }
        validate_semver("version", &self.version)?;
        validate_text("display_name", &self.display_name, 1, 128)?;
        validate_text("summary", &self.summary, 1, 512)?;
        validate_object_schema("input_schema", &self.input_schema)?;
        validate_object_schema("output_schema", &self.output_schema)?;
        validate_namespace("manual_ref", &self.manual_ref)?;
        validate_namespace("provider_module", &self.provider_module)?;
        validate_sorted_unique("workspace_scopes", &self.workspace_scopes)?;
        validate_sorted_unique("identity_kinds", &self.identity_kinds)?;
        if self.workspace_scopes.is_empty() || self.identity_kinds.is_empty() {
            return Err(ContractValidationError::new(
                "tool_scope",
                "workspace and identity scopes must not be empty",
            ));
        }
        validate_namespace_list("required_permissions", &self.required_permissions)?;

        match self.execution_mode {
            YichenToolExecutionMode::FrontendOnly => {
                if self.execution_limits.is_some()
                    || self.side_effect != YichenToolSideEffect::None
                    || self.risk != ConfirmationRisk::Routine
                    || self.confirmation_policy != YichenToolConfirmationPolicy::NotRequired
                {
                    return Err(ContractValidationError::new(
                        "execution_mode",
                        "frontend-only tools cannot declare backend execution effects",
                    ));
                }
            }
            YichenToolExecutionMode::Immediate | YichenToolExecutionMode::Task => self
                .execution_limits
                .as_ref()
                .ok_or_else(|| {
                    ContractValidationError::new(
                        "execution_limits",
                        "backend tools require execution limits",
                    )
                })?
                .validate()?,
        }
        if matches!(
            self.side_effect,
            YichenToolSideEffect::Write
                | YichenToolSideEffect::FileMutation
                | YichenToolSideEffect::External
                | YichenToolSideEffect::Administrative
        ) && self.risk == ConfirmationRisk::Routine
        {
            return Err(ContractValidationError::new(
                "risk",
                "side-effecting tools cannot use routine risk",
            ));
        }
        if self.risk == ConfirmationRisk::Destructive
            && self.confirmation_policy != YichenToolConfirmationPolicy::BeforeExecution
        {
            return Err(ContractValidationError::new(
                "confirmation_policy",
                "destructive tools require confirmation",
            ));
        }
        if self.risk == ConfirmationRisk::Routine
            && self.confirmation_policy != YichenToolConfirmationPolicy::NotRequired
        {
            return Err(ContractValidationError::new(
                "confirmation_policy",
                "routine tools cannot require confirmation",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolPackage {
    pub package_id: String,
    pub version: String,
    pub display_name: String,
    pub summary: String,
    pub manual_ref: String,
    pub provider_module: String,
    pub tools: Vec<YichenToolDefinition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolSummary {
    pub tool_id: String,
    pub package_id: String,
    pub version: String,
    pub display_name: String,
    pub summary: String,
    pub execution_mode: YichenToolExecutionMode,
    pub side_effect: YichenToolSideEffect,
    pub risk: ConfirmationRisk,
    pub confirmation_policy: YichenToolConfirmationPolicy,
}

impl YichenToolSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("tool_id", &self.tool_id)?;
        validate_namespace("package_id", &self.package_id)?;
        if !self.tool_id.starts_with(&format!("{}.", self.package_id)) {
            return Err(ContractValidationError::new(
                "tool_id",
                "must be namespaced below package_id",
            ));
        }
        validate_semver("version", &self.version)?;
        validate_text("display_name", &self.display_name, 1, 128)?;
        validate_text("summary", &self.summary, 1, 512)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolPackageSummary {
    pub package_id: String,
    pub version: String,
    pub display_name: String,
    pub summary: String,
    pub tool_ids: Vec<String>,
}

impl YichenToolPackageSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("package_id", &self.package_id)?;
        validate_semver("version", &self.version)?;
        validate_text("display_name", &self.display_name, 1, 128)?;
        validate_text("summary", &self.summary, 1, 512)?;
        validate_namespace_list("tool_ids", &self.tool_ids)?;
        if self.tool_ids.is_empty()
            || self
                .tool_ids
                .iter()
                .any(|tool_id| !tool_id.starts_with(&format!("{}.", self.package_id)))
        {
            return Err(ContractValidationError::new(
                "tool_ids",
                "must contain package tools",
            ));
        }
        Ok(())
    }
}

impl YichenToolPackage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("package_id", &self.package_id)?;
        validate_semver("version", &self.version)?;
        validate_text("display_name", &self.display_name, 1, 128)?;
        validate_text("summary", &self.summary, 1, 512)?;
        validate_namespace("manual_ref", &self.manual_ref)?;
        validate_namespace("provider_module", &self.provider_module)?;
        if self.tools.is_empty() {
            return Err(ContractValidationError::new("tools", "must not be empty"));
        }
        let ids = self
            .tools
            .iter()
            .map(|tool| tool.tool_id.as_str())
            .collect::<Vec<_>>();
        if ids.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(ContractValidationError::new(
                "tools",
                "must use unique tool_id order",
            ));
        }
        for tool in &self.tools {
            tool.validate()?;
            if tool.package_id != self.package_id || tool.provider_module != self.provider_module {
                return Err(ContractValidationError::new(
                    "tools",
                    "must belong to the package and provider",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolCatalogBinding {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub catalog_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolCatalogSnapshot {
    pub catalog: YichenToolCatalogBinding,
    pub packages: Vec<YichenToolPackageSummary>,
    pub tools: Vec<YichenToolSummary>,
}

impl YichenToolCatalogSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.catalog.validate()?;
        let package_ids = self
            .packages
            .iter()
            .map(|package| package.package_id.as_str())
            .collect::<Vec<_>>();
        if package_ids.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(ContractValidationError::new(
                "packages",
                "must use unique package_id order",
            ));
        }
        let tool_ids = self
            .tools
            .iter()
            .map(|tool| tool.tool_id.as_str())
            .collect::<Vec<_>>();
        if tool_ids.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(ContractValidationError::new(
                "tools",
                "must use unique tool_id order",
            ));
        }
        for package in &self.packages {
            package.validate()?;
        }
        for tool in &self.tools {
            tool.validate()?;
        }
        for package in &self.packages {
            let projected = self
                .tools
                .iter()
                .filter(|tool| tool.package_id == package.package_id)
                .map(|tool| tool.tool_id.as_str())
                .collect::<Vec<_>>();
            let declared = package
                .tool_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            if projected != declared {
                return Err(ContractValidationError::new(
                    "packages",
                    "must exactly index projected tools",
                ));
            }
        }
        if self.tools.iter().any(|tool| {
            self.packages
                .iter()
                .all(|package| package.package_id != tool.package_id)
        }) {
            return Err(ContractValidationError::new(
                "tools",
                "must belong to a projected package",
            ));
        }
        Ok(())
    }
}

impl YichenToolCatalogBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("catalog_hash", &self.catalog_hash, 64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolDisclosureBinding {
    pub disclosure_id: String,
    pub tool_id: String,
    pub definition_hash: String,
    pub catalog: YichenToolCatalogBinding,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub issued_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolDisclosure {
    pub receipt: YichenToolDisclosureBinding,
    pub definition: YichenToolDefinition,
}

impl YichenToolDisclosure {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.receipt.validate()?;
        self.definition.validate()?;
        if self.receipt.tool_id != self.definition.tool_id {
            return Err(ContractValidationError::new(
                "disclosure",
                "receipt must bind the disclosed definition",
            ));
        }
        Ok(())
    }
}

impl YichenToolDisclosureBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("disclosure_id", &self.disclosure_id)?;
        validate_namespace("tool_id", &self.tool_id)?;
        validate_lower_hex("definition_hash", &self.definition_hash, 64)?;
        self.catalog.validate()?;
        if self.expires_at_unix_ms <= self.issued_at_unix_ms {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must be later than issued_at_unix_ms",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenToolCallOrigin {
    UserInterface,
    BeichenGateway,
    SystemJob,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolCallScope {
    pub actor_id: String,
    pub workspace_id: String,
}

impl YichenToolCallScope {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("actor_id", &self.actor_id)?;
        validate_identifier("workspace_id", &self.workspace_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolCallRequest {
    pub call_id: String,
    pub tool_id: String,
    pub origin: YichenToolCallOrigin,
    pub scope: YichenToolCallScope,
    pub catalog: YichenToolCatalogBinding,
    pub disclosure: Option<YichenToolDisclosureBinding>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub arguments: Value,
    pub idempotency: Option<IdempotencyContext>,
    pub approved_confirmation: Option<ConfirmationBinding>,
}

impl YichenToolCallRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("call_id", &self.call_id)?;
        validate_namespace("tool_id", &self.tool_id)?;
        self.scope.validate()?;
        self.catalog.validate()?;
        validate_json_object(
            "arguments",
            &self.arguments,
            YICHEN_TOOL_ARGUMENTS_MAX_BYTES,
        )?;
        if let Some(idempotency) = &self.idempotency {
            idempotency.validate()?;
        }
        if let Some(confirmation) = &self.approved_confirmation {
            confirmation.validate()?;
            if confirmation.target_type != "yichen.tool_call"
                || confirmation.target_id != self.call_id
            {
                return Err(ContractValidationError::new(
                    "approved_confirmation",
                    "must bind this tool call",
                ));
            }
        }
        match (&self.origin, &self.disclosure) {
            (YichenToolCallOrigin::BeichenGateway, Some(disclosure)) => {
                disclosure.validate()?;
                if disclosure.tool_id != self.tool_id || disclosure.catalog != self.catalog {
                    return Err(ContractValidationError::new(
                        "disclosure",
                        "must bind this tool and catalog",
                    ));
                }
            }
            (YichenToolCallOrigin::BeichenGateway, None) => {
                return Err(ContractValidationError::new(
                    "disclosure",
                    "is required for Beichen gateway calls",
                ));
            }
            (_, Some(_)) => {
                return Err(ContractValidationError::new(
                    "disclosure",
                    "is only valid for Beichen gateway calls",
                ));
            }
            (_, None) => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolConfirmationRequest {
    pub risk: ConfirmationRisk,
    pub title: String,
    pub summary: String,
    pub details: Vec<String>,
    pub binding: ConfirmationBinding,
}

impl YichenToolConfirmationRequest {
    pub fn validate_for_call(&self, call_id: &str) -> Result<(), ContractValidationError> {
        if self.risk == ConfirmationRisk::Routine {
            return Err(ContractValidationError::new(
                "risk",
                "routine operations do not require confirmation",
            ));
        }
        validate_text("title", &self.title, 1, 128)?;
        validate_text("summary", &self.summary, 1, 512)?;
        if self.details.len() > 16 {
            return Err(ContractValidationError::new(
                "details",
                "contains too many entries",
            ));
        }
        for detail in &self.details {
            validate_text("details", detail, 1, 512)?;
        }
        self.binding.validate()?;
        if self.binding.target_type != "yichen.tool_call" || self.binding.target_id != call_id {
            return Err(ContractValidationError::new(
                "binding",
                "must bind this tool call",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenToolCallStatus {
    Succeeded,
    TaskAccepted,
    ConfirmationRequired,
    Denied,
    Failed,
    Cancelled,
    TimedOut,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolCallResult {
    pub call_id: String,
    pub tool_id: String,
    pub status: YichenToolCallStatus,
    #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
    pub output: Option<Value>,
    pub task_id: Option<String>,
    pub confirmation: Option<YichenToolConfirmationRequest>,
    pub error: Option<ErrorEnvelope>,
    pub result_bytes: Option<u32>,
}

impl YichenToolCallResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("call_id", &self.call_id)?;
        validate_namespace("tool_id", &self.tool_id)?;
        if let Some(task_id) = &self.task_id {
            validate_identifier("task_id", task_id)?;
        }
        if let Some(error) = &self.error {
            error.validate()?;
        }
        if self
            .result_bytes
            .is_some_and(|size| size > YICHEN_TOOL_RESULT_MAX_BYTES)
        {
            return Err(ContractValidationError::new(
                "result_bytes",
                "exceeds the tool result limit",
            ));
        }
        match self.status {
            YichenToolCallStatus::Succeeded
                if self.task_id.is_none()
                    && self.confirmation.is_none()
                    && self.error.is_none() =>
            {
                match (&self.output, self.result_bytes) {
                    (Some(output), Some(result_bytes)) => {
                        let actual = validate_json_size(
                            "output",
                            output,
                            YICHEN_TOOL_RESULT_MAX_BYTES as usize,
                        )?;
                        if u32::try_from(actual).ok() != Some(result_bytes) {
                            return Err(ContractValidationError::new(
                                "result_bytes",
                                "must equal the serialized output size",
                            ));
                        }
                    }
                    (None, None) => {}
                    _ => {
                        return Err(ContractValidationError::new(
                            "result_bytes",
                            "must be present exactly when output is present",
                        ));
                    }
                }
            }
            YichenToolCallStatus::TaskAccepted
                if self.output.is_none()
                    && self.task_id.is_some()
                    && self.confirmation.is_none()
                    && self.error.is_none()
                    && self.result_bytes.is_none() => {}
            YichenToolCallStatus::ConfirmationRequired
                if self.output.is_none()
                    && self.task_id.is_none()
                    && self.confirmation.is_some()
                    && self.error.is_none()
                    && self.result_bytes.is_none() =>
            {
                self.confirmation
                    .as_ref()
                    .expect("guarded confirmation")
                    .validate_for_call(&self.call_id)?;
            }
            YichenToolCallStatus::Denied
            | YichenToolCallStatus::Failed
            | YichenToolCallStatus::Cancelled
            | YichenToolCallStatus::TimedOut
            | YichenToolCallStatus::Uncertain
                if self.output.is_none()
                    && self.task_id.is_none()
                    && self.confirmation.is_none()
                    && self.error.is_some()
                    && self.result_bytes.is_none() => {}
            _ => {
                return Err(ContractValidationError::new(
                    "tool_result",
                    "contains fields inconsistent with status",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenToolAuditOutcome {
    Denied,
    ConfirmationRequired,
    ExecutionStarted,
    Succeeded,
    TaskAccepted,
    Failed,
    Cancelled,
    TimedOut,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolAuditRecord {
    pub audit_id: String,
    pub call_id: String,
    pub tool_id: String,
    pub actor_id: String,
    pub workspace_id: String,
    pub origin: YichenToolCallOrigin,
    pub outcome: YichenToolAuditOutcome,
    pub risk: ConfirmationRisk,
    pub catalog: YichenToolCatalogBinding,
    pub confirmation_plan_id: Option<String>,
    pub error_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub occurred_at_unix_ms: u64,
}

impl YichenToolAuditRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("audit_id", &self.audit_id)?;
        validate_identifier("call_id", &self.call_id)?;
        validate_namespace("tool_id", &self.tool_id)?;
        validate_identifier("actor_id", &self.actor_id)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        self.catalog.validate()?;
        if let Some(plan_id) = &self.confirmation_plan_id {
            validate_identifier("confirmation_plan_id", plan_id)?;
        }
        if let Some(error_code) = &self.error_code {
            validate_namespace("error_code", error_code)?;
        }
        let needs_error = matches!(
            self.outcome,
            YichenToolAuditOutcome::Denied
                | YichenToolAuditOutcome::Failed
                | YichenToolAuditOutcome::Cancelled
                | YichenToolAuditOutcome::TimedOut
                | YichenToolAuditOutcome::Uncertain
        );
        if needs_error != self.error_code.is_some() {
            return Err(ContractValidationError::new(
                "error_code",
                "must match the audit outcome",
            ));
        }
        if self.outcome == YichenToolAuditOutcome::ConfirmationRequired
            && self.confirmation_plan_id.is_none()
        {
            return Err(ContractValidationError::new(
                "confirmation_plan_id",
                "is required for confirmation audit records",
            ));
        }
        Ok(())
    }
}

fn validate_object_schema(
    field: &'static str,
    value: &Value,
) -> Result<(), ContractValidationError> {
    validate_json_object(field, value, YICHEN_TOOL_SCHEMA_MAX_BYTES)?;
    if value.get("type").and_then(Value::as_str) != Some("object") {
        return Err(ContractValidationError::new(
            field,
            "must declare an object schema",
        ));
    }
    Ok(())
}

fn validate_json_object(
    field: &'static str,
    value: &Value,
    max_bytes: usize,
) -> Result<(), ContractValidationError> {
    if !value.is_object() {
        return Err(ContractValidationError::new(field, "must be an object"));
    }
    validate_json_size(field, value, max_bytes).map(|_| ())
}

fn validate_json_size(
    field: &'static str,
    value: &Value,
    max_bytes: usize,
) -> Result<usize, ContractValidationError> {
    let size = serde_json::to_vec(value)
        .map_err(|_| ContractValidationError::new(field, "must be valid JSON"))?
        .len();
    if size > max_bytes {
        return Err(ContractValidationError::new(field, "is too large"));
    }
    Ok(size)
}

fn validate_text(
    field: &'static str,
    value: &str,
    minimum: usize,
    maximum: usize,
) -> Result<(), ContractValidationError> {
    let length = value.chars().count();
    if value.trim() != value || !(minimum..=maximum).contains(&length) {
        return Err(ContractValidationError::new(
            field,
            "has invalid whitespace or length",
        ));
    }
    Ok(())
}

fn validate_semver(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    let parts = value.split('.').collect::<Vec<_>>();
    if parts.len() != 3
        || parts.iter().any(|part| {
            part.is_empty()
                || (part.len() > 1 && part.starts_with('0'))
                || part.parse::<u32>().is_err()
        })
    {
        return Err(ContractValidationError::new(
            field,
            "must use major.minor.patch numeric form",
        ));
    }
    Ok(())
}

fn validate_lower_hex(
    field: &'static str,
    value: &str,
    length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != length
        || value
            .bytes()
            .any(|byte| !byte.is_ascii_hexdigit() || byte.is_ascii_uppercase())
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ContractValidationError::new(
            field,
            "must be nonzero lowercase hexadecimal",
        ));
    }
    Ok(())
}

fn validate_sorted_unique<T: Ord>(
    field: &'static str,
    values: &[T],
) -> Result<(), ContractValidationError> {
    if values.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(ContractValidationError::new(
            field,
            "must be sorted and unique",
        ));
    }
    Ok(())
}

fn validate_namespace_list(
    field: &'static str,
    values: &[String],
) -> Result<(), ContractValidationError> {
    let unique = values.iter().collect::<BTreeSet<_>>();
    if unique.len() != values.len() || values.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(ContractValidationError::new(
            field,
            "must be sorted and unique",
        ));
    }
    for value in values {
        validate_namespace(field, value)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{ErrorCategory, ErrorSeverity, Retryability};

    fn schema() -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    fn backend_tool() -> YichenToolDefinition {
        YichenToolDefinition {
            tool_id: "yichen.resource.read".to_owned(),
            package_id: "yichen.resource".to_owned(),
            version: "0.1.0".to_owned(),
            display_name: "Read resource".to_owned(),
            summary: "Read committed resource metadata.".to_owned(),
            input_schema: schema(),
            output_schema: schema(),
            execution_mode: YichenToolExecutionMode::Immediate,
            side_effect: YichenToolSideEffect::Read,
            risk: ConfirmationRisk::Routine,
            confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
            workspace_scopes: vec![
                YichenToolWorkspaceScope::Personal,
                YichenToolWorkspaceScope::Server,
            ],
            identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
            required_permissions: vec!["resource.view".to_owned()],
            execution_limits: Some(YichenToolExecutionLimits {
                timeout_ms: 5_000,
                max_result_bytes: 65_536,
                max_concurrency: 4,
            }),
            manual_ref: "manual.resource_read".to_owned(),
            provider_module: "module.resource".to_owned(),
        }
    }

    fn catalog() -> YichenToolCatalogBinding {
        YichenToolCatalogBinding {
            generation: 1,
            catalog_hash: "a".repeat(64),
        }
    }

    #[test]
    fn package_and_tools_are_prompt_independent_and_strictly_namespaced() {
        let tool = backend_tool();
        let package = YichenToolPackage {
            package_id: tool.package_id.clone(),
            version: "0.1.0".to_owned(),
            display_name: "Resource tools".to_owned(),
            summary: "Deterministic resource operations.".to_owned(),
            manual_ref: "manual.resource".to_owned(),
            provider_module: tool.provider_module.clone(),
            tools: vec![tool],
        };
        assert!(package.validate().is_ok());
        let serialized = serde_json::to_value(package).expect("serialize package");
        assert!(serialized.get("prompt").is_none());
        assert!(serialized.get("llm_name").is_none());
    }

    #[test]
    fn frontend_tools_cannot_smuggle_backend_effects() {
        let mut tool = backend_tool();
        tool.execution_mode = YichenToolExecutionMode::FrontendOnly;
        assert!(tool.validate().is_err());

        tool.side_effect = YichenToolSideEffect::None;
        tool.execution_limits = None;
        assert!(tool.validate().is_ok());
    }

    #[test]
    fn destructive_tools_always_require_confirmation() {
        let mut tool = backend_tool();
        tool.side_effect = YichenToolSideEffect::FileMutation;
        tool.risk = ConfirmationRisk::Destructive;
        assert!(tool.validate().is_err());
        tool.confirmation_policy = YichenToolConfirmationPolicy::BeforeExecution;
        assert!(tool.validate().is_ok());

        tool.side_effect = YichenToolSideEffect::Read;
        tool.risk = ConfirmationRisk::Routine;
        assert!(tool.validate().is_err());
    }

    #[test]
    fn beichen_calls_require_a_matching_disclosure_receipt() {
        let mut request = YichenToolCallRequest {
            call_id: "call-01".to_owned(),
            tool_id: "yichen.resource.read".to_owned(),
            origin: YichenToolCallOrigin::BeichenGateway,
            scope: YichenToolCallScope {
                actor_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
            },
            catalog: catalog(),
            disclosure: None,
            arguments: json!({}),
            idempotency: None,
            approved_confirmation: None,
        };
        assert!(request.validate().is_err());
        request.disclosure = Some(YichenToolDisclosureBinding {
            disclosure_id: "disclosure-01".to_owned(),
            tool_id: request.tool_id.clone(),
            definition_hash: "b".repeat(64),
            catalog: request.catalog.clone(),
            issued_at_unix_ms: 100,
            expires_at_unix_ms: 200,
        });
        assert!(request.validate().is_ok());
    }

    #[test]
    fn result_status_controls_every_optional_payload() {
        let succeeded = YichenToolCallResult {
            call_id: "call-01".to_owned(),
            tool_id: "yichen.resource.read".to_owned(),
            status: YichenToolCallStatus::Succeeded,
            output: Some(json!({"resource_id": 1})),
            task_id: None,
            confirmation: None,
            error: None,
            result_bytes: Some(
                u32::try_from(
                    serde_json::to_vec(&json!({"resource_id": 1}))
                        .expect("serialize fixture")
                        .len(),
                )
                .expect("fixture size fits u32"),
            ),
        };
        assert!(succeeded.validate().is_ok());

        let error = ErrorEnvelope::new(
            "tool.execution_failed",
            ErrorCategory::Internal,
            "error.tool.execution_failed",
            Retryability::Never,
            ErrorSeverity::Error,
            "0123456789abcdef0123456789abcdef",
        )
        .expect("error");
        let failed = YichenToolCallResult {
            status: YichenToolCallStatus::Failed,
            output: None,
            error: Some(error),
            result_bytes: None,
            ..succeeded
        };
        assert!(failed.validate().is_ok());
    }
}
