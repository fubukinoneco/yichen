use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ContractValidationError;

pub const XINGSHI_NODE_ARGUMENTS_MAX_BYTES: usize = 262_144;
pub const XINGSHI_NODE_RESULT_MAX_BYTES: usize = 1_048_576;
pub const XINGSHI_NODE_EXECUTION_OPERATION: &str = "xingshi.node.execute";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum XingshiNodeExecutionStatus {
    Succeeded,
    Blocked,
    ConfirmationRequired,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiNodeExecutionRequest {
    pub graph_id: String,
    pub node_id: String,
    pub capability_id: String,
    pub task_id: String,
    pub actor_id: String,
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiNodeExecutionResult {
    pub status: XingshiNodeExecutionStatus,
    pub code: String,
    pub graph_id: String,
    pub node_id: String,
    pub capability_id: String,
    pub run_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown> | null"))]
    pub output: Option<Value>,
}

impl XingshiNodeExecutionRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        identifier("graph_id", &self.graph_id, 128)?;
        identifier("node_id", &self.node_id, 128)?;
        identifier("capability_id", &self.capability_id, 128)?;
        identifier("task_id", &self.task_id, 128)?;
        identifier("actor_id", &self.actor_id, 256)?;
        identifier("workspace_id", &self.workspace_id, 256)?;
        if !self.arguments.is_object()
            || serde_json::to_vec(&self.arguments)
                .map_err(|_| ContractValidationError::new("arguments", "invalid_json"))?
                .len()
                > XINGSHI_NODE_ARGUMENTS_MAX_BYTES
        {
            return Err(ContractValidationError::new(
                "arguments",
                "invalid_or_too_large",
            ));
        }
        Ok(())
    }
}

impl XingshiNodeExecutionResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        identifier("code", &self.code, 128)?;
        identifier("graph_id", &self.graph_id, 128)?;
        identifier("node_id", &self.node_id, 128)?;
        identifier("capability_id", &self.capability_id, 128)?;
        if let Some(run_id) = &self.run_id {
            identifier("run_id", run_id, 128)?;
        }
        if let Some(output) = &self.output {
            if self.status != XingshiNodeExecutionStatus::Succeeded
                || !output.is_object()
                || serde_json::to_vec(output)
                    .map_err(|_| ContractValidationError::new("output", "invalid_json"))?
                    .len()
                    > XINGSHI_NODE_RESULT_MAX_BYTES
            {
                return Err(ContractValidationError::new(
                    "output",
                    "invalid_or_too_large",
                ));
            }
        }
        if self.status == XingshiNodeExecutionStatus::Succeeded
            && (self.code != "xingshi.node_succeeded"
                || self.run_id.is_none()
                || self.output.is_none())
        {
            return Err(ContractValidationError::new(
                "status",
                "invalid_success_shape",
            ));
        }
        if self.status != XingshiNodeExecutionStatus::Succeeded && self.output.is_some() {
            return Err(ContractValidationError::new(
                "status",
                "non_success_has_output",
            ));
        }
        Ok(())
    }
}

fn identifier(field: &'static str, value: &str, max: usize) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > max
        || !value.is_ascii()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':'))
    {
        return Err(ContractValidationError::new(field, "invalid_identifier"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn request() -> XingshiNodeExecutionRequest {
        XingshiNodeExecutionRequest {
            graph_id: "xpub_0123456789abcdef0123456789abcdef".to_owned(),
            node_id: "resource_index_search".to_owned(),
            capability_id: "search.web".to_owned(),
            task_id: "job-01".to_owned(),
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            arguments: json!({"query": "example"}),
        }
    }

    #[test]
    fn execution_request_is_bounded_and_object_only() {
        request().validate().expect("valid request");
        let mut invalid = request();
        invalid.arguments = json!(["not", "an", "object"]);
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn blocked_result_cannot_claim_output() {
        let blocked = XingshiNodeExecutionResult {
            status: XingshiNodeExecutionStatus::Blocked,
            code: "xingshi.node_capability_unbound".to_owned(),
            graph_id: request().graph_id,
            node_id: request().node_id,
            capability_id: request().capability_id,
            run_id: None,
            output: Some(json!({"fake": true})),
        };
        assert!(blocked.validate().is_err());
    }
}
