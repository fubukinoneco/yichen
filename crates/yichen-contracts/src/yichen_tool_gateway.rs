use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validation::{validate_identifier, validate_namespace};
use crate::{
    ContractValidationError, IdempotencyContext, TaskEnvelope, YichenToolCatalogBinding,
    YichenToolConfirmationRequest, YichenToolDisclosureBinding, YichenToolPackageSummary,
    YichenToolSummary,
};

pub const YICHEN_TOOL_GATEWAY_SEARCH_OPERATION: &str = "yichen.tools.search";
pub const YICHEN_TOOL_GATEWAY_DESCRIBE_OPERATION: &str = "yichen.tools.describe";
pub const YICHEN_TOOL_GATEWAY_PREPARE_OPERATION: &str = "yichen.tools.prepare";
pub const YICHEN_TOOL_GATEWAY_INVOKE_OPERATION: &str = "yichen.tools.invoke";
pub const YICHEN_TOOL_GATEWAY_TASK_OPERATION: &str = "yichen.tasks.get";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolGatewaySearchRequest {
    pub query: Option<String>,
    pub package_id: Option<String>,
    pub limit: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub cursor: Option<u32>,
}

impl YichenToolGatewaySearchRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(query) = &self.query
            && (query.trim().is_empty() || query.len() > 256)
        {
            return Err(ContractValidationError::new(
                "query",
                "must contain between 1 and 256 bytes when present",
            ));
        }
        if let Some(package_id) = &self.package_id {
            validate_namespace("package_id", package_id)?;
        }
        if !(1..=100).contains(&self.limit) {
            return Err(ContractValidationError::new(
                "limit",
                "must be between 1 and 100",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolGatewaySearchResult {
    pub catalog: YichenToolCatalogBinding,
    pub packages: Vec<YichenToolPackageSummary>,
    pub tools: Vec<YichenToolSummary>,
    pub total: u32,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub next_cursor: Option<u32>,
}

impl YichenToolGatewaySearchResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.catalog.validate()?;
        let mut package_ids = HashSet::new();
        for package in &self.packages {
            package.validate()?;
            if !package_ids.insert(package.package_id.as_str()) {
                return Err(ContractValidationError::new(
                    "packages",
                    "must use unique package ids",
                ));
            }
        }
        let mut tool_ids = HashSet::new();
        for tool in &self.tools {
            tool.validate()?;
            if !tool_ids.insert(tool.tool_id.as_str()) {
                return Err(ContractValidationError::new(
                    "tools",
                    "must use unique tool ids",
                ));
            }
            if !package_ids.contains(tool.package_id.as_str()) {
                return Err(ContractValidationError::new(
                    "tools",
                    "must belong to a projected package",
                ));
            }
        }
        for package in &self.packages {
            let mut projected = self
                .tools
                .iter()
                .filter(|tool| tool.package_id == package.package_id)
                .map(|tool| tool.tool_id.as_str())
                .collect::<Vec<_>>();
            projected.sort_unstable();
            let declared = package
                .tool_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            if projected != declared {
                return Err(ContractValidationError::new(
                    "packages",
                    "must exactly index the returned tools",
                ));
            }
        }
        let returned = u32::try_from(self.tools.len()).map_err(|_| {
            ContractValidationError::new("tools", "returned tool count is too large")
        })?;
        if self.total < returned {
            return Err(ContractValidationError::new(
                "total",
                "must not be smaller than the returned tool count",
            ));
        }
        match (self.truncated, self.next_cursor) {
            (false, None) => Ok(()),
            (true, Some(cursor)) if cursor > 0 && cursor < self.total => Ok(()),
            (false, Some(_)) => Err(ContractValidationError::new(
                "next_cursor",
                "must be absent when the result is not truncated",
            )),
            (true, _) => Err(ContractValidationError::new(
                "next_cursor",
                "must identify a remaining page when the result is truncated",
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolGatewayDescribeRequest {
    pub catalog: YichenToolCatalogBinding,
    pub tool_id: String,
}

impl YichenToolGatewayDescribeRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.catalog.validate()?;
        validate_namespace("tool_id", &self.tool_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolGatewayPrepareRequest {
    pub invocation_id: String,
    pub tool_id: String,
    pub catalog: YichenToolCatalogBinding,
    pub disclosure: YichenToolDisclosureBinding,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub arguments: Value,
    pub idempotency: Option<IdempotencyContext>,
}

impl YichenToolGatewayPrepareRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("invocation_id", &self.invocation_id)?;
        validate_namespace("tool_id", &self.tool_id)?;
        self.catalog.validate()?;
        self.disclosure.validate()?;
        if self.disclosure.tool_id != self.tool_id || self.disclosure.catalog != self.catalog {
            return Err(ContractValidationError::new(
                "disclosure",
                "must bind the requested tool and catalog",
            ));
        }
        if !self.arguments.is_object() {
            return Err(ContractValidationError::new(
                "arguments",
                "must be a JSON object",
            ));
        }
        if let Some(idempotency) = &self.idempotency {
            idempotency.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenToolPreparationStatus {
    Ready,
    ConfirmationRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolGatewayPreparation {
    pub preparation_id: String,
    pub status: YichenToolPreparationStatus,
    pub confirmation: Option<YichenToolConfirmationRequest>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl YichenToolGatewayPreparation {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("preparation_id", &self.preparation_id)?;
        match self.status {
            YichenToolPreparationStatus::Ready if self.confirmation.is_some() => Err(
                ContractValidationError::new("confirmation", "ready preparation cannot include it"),
            ),
            YichenToolPreparationStatus::ConfirmationRequired if self.confirmation.is_none() => {
                Err(ContractValidationError::new(
                    "confirmation",
                    "confirmation-required preparation must include it",
                ))
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolGatewayInvokeRequest {
    pub preparation_id: String,
    pub user_confirmed: bool,
}

impl YichenToolGatewayInvokeRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("preparation_id", &self.preparation_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolGatewayTaskRequest {
    pub task_id: String,
}

impl YichenToolGatewayTaskRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("task_id", &self.task_id)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct YichenToolGatewayTaskResult {
    #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
    pub task: Option<TaskEnvelope<Value>>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::YichenToolGatewaySearchRequest;

    #[test]
    fn legacy_search_request_without_cursor_remains_wire_compatible() {
        let request: YichenToolGatewaySearchRequest = serde_json::from_value(json!({
            "query": "workbench",
            "package_id": null,
            "limit": 20
        }))
        .expect("legacy search request");
        assert_eq!(request.cursor, None);
        assert_eq!(
            serde_json::to_value(request).expect("serialize request"),
            json!({
                "query": "workbench",
                "package_id": null,
                "limit": 20
            })
        );
    }
}
