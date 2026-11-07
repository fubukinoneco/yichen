use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validation::{validate_identifier, validate_namespace};
use crate::{ContractValidationError, IdempotencyContext, RemoteRequestEffect};

pub const WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION: &str = "workspace.capability.invoke";
pub const WORKSPACE_REMOTE_CAPABILITY_MAX_ARGUMENT_BYTES: usize = 64 * 1024;
// Leave enough room for the response envelope under the 192 KiB remote payload limit while
// allowing one maximum-size forum post (including its resource quote metadata) to be returned.
pub const WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES: usize = 176 * 1024;
pub const WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION: &str = "workspace.resource.invoke";
/// Dedicated resource requests carry one bounded base64url chunk plus routing metadata.
pub const WORKSPACE_REMOTE_RESOURCE_MAX_ARGUMENT_BYTES: usize = 96 * 1024;
/// A 64 KiB binary range expands to roughly 86 KiB as base64url.
pub const WORKSPACE_REMOTE_RESOURCE_MAX_RESULT_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LocalServerWorkspacePageRequest {}

impl LocalServerWorkspacePageRequest {
    pub const fn validate(&self) -> Result<(), ContractValidationError> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceRemoteCapabilityInvokeRequest {
    pub workspace_id: String,
    pub content_id: String,
    pub action: String,
    pub effect: RemoteRequestEffect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub arguments: Value,
}

impl WorkspaceRemoteCapabilityInvokeRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("content_id", &self.content_id)?;
        validate_namespace("action", &self.action)?;
        if self.effect == RemoteRequestEffect::Mutation && self.idempotency_key.is_none() {
            return Err(ContractValidationError::new(
                "idempotency_key",
                "is required for mutation requests",
            ));
        }
        if let Some(key) = &self.idempotency_key {
            IdempotencyContext::new(
                key.clone(),
                "1".repeat(64),
                WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION.to_owned(),
            )?;
        }
        if !self.arguments.is_object() {
            return Err(ContractValidationError::new(
                "arguments",
                "must be a JSON object",
            ));
        }
        validate_serialized_bound(
            "arguments",
            &self.arguments,
            WORKSPACE_REMOTE_CAPABILITY_MAX_ARGUMENT_BYTES,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceRemoteCapabilityInvokeResult {
    pub content_id: String,
    pub action: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub data: Value,
}

impl WorkspaceRemoteCapabilityInvokeResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("content_id", &self.content_id)?;
        validate_namespace("action", &self.action)?;
        validate_serialized_bound(
            "data",
            &self.data,
            WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceRemoteResourceRequest {
    pub workspace_id: String,
    pub content_id: String,
    pub operation: String,
    pub effect: RemoteRequestEffect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub arguments: Value,
}

impl WorkspaceRemoteResourceRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("content_id", &self.content_id)?;
        validate_namespace("operation", &self.operation)?;
        if self.effect == RemoteRequestEffect::Mutation && self.idempotency_key.is_none() {
            return Err(ContractValidationError::new(
                "idempotency_key",
                "is required for resource mutations",
            ));
        }
        if self.effect == RemoteRequestEffect::ReadOnly && self.idempotency_key.is_some() {
            return Err(ContractValidationError::new(
                "idempotency_key",
                "is not valid for resource reads",
            ));
        }
        if let Some(key) = &self.idempotency_key {
            IdempotencyContext::new(
                key.clone(),
                "1".repeat(64),
                WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION.to_owned(),
            )?;
        }
        if !self.arguments.is_object() {
            return Err(ContractValidationError::new(
                "arguments",
                "must be a JSON object",
            ));
        }
        validate_serialized_bound(
            "arguments",
            &self.arguments,
            WORKSPACE_REMOTE_RESOURCE_MAX_ARGUMENT_BYTES,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceRemoteResourceResult {
    pub content_id: String,
    pub operation: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub data: Value,
}

impl WorkspaceRemoteResourceResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("content_id", &self.content_id)?;
        validate_namespace("operation", &self.operation)?;
        validate_serialized_bound(
            "data",
            &self.data,
            WORKSPACE_REMOTE_RESOURCE_MAX_RESULT_BYTES,
        )
    }
}

fn validate_serialized_bound(
    field: &'static str,
    value: &Value,
    max_bytes: usize,
) -> Result<(), ContractValidationError> {
    let size = serde_json::to_vec(value)
        .map_err(|_| ContractValidationError::new(field, "must be serializable"))?
        .len();
    if size > max_bytes {
        return Err(ContractValidationError::new(
            field,
            "exceeds the remote capability byte limit",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn request() -> WorkspaceRemoteCapabilityInvokeRequest {
        WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: "1".repeat(32),
            content_id: "server.forum".to_owned(),
            action: "forum.boards_list".to_owned(),
            effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None,
            arguments: json!({}),
        }
    }

    #[test]
    fn invocation_is_content_scoped_and_bounded() {
        request().validate().expect("valid request");
        let mut oversized = request();
        oversized.arguments = json!({
            "body": "x".repeat(WORKSPACE_REMOTE_CAPABILITY_MAX_ARGUMENT_BYTES)
        });
        assert!(oversized.validate().is_err());
    }

    #[test]
    fn invocation_rejects_unstructured_arguments_and_unsafe_actions() {
        let mut invalid = request();
        invalid.arguments = json!([]);
        assert!(invalid.validate().is_err());
        invalid.arguments = json!({});
        invalid.action = "FORUM".to_owned();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn invocation_rejects_client_supplied_actor_identity() {
        let forged = json!({
            "workspace_id": "1".repeat(32),
            "content_id": "server.forum",
            "action": "forum.boards_list",
            "effect": "read_only",
            "arguments": {},
            "actor_person_id": "2".repeat(64),
            "actor_device_id": "3".repeat(32),
            "member_id": "4".repeat(32)
        });
        assert!(serde_json::from_value::<WorkspaceRemoteCapabilityInvokeRequest>(forged).is_err());
    }

    #[test]
    fn resource_transport_is_separate_bounded_and_idempotent() {
        let mutation = WorkspaceRemoteResourceRequest {
            workspace_id: "1".repeat(32),
            content_id: "server.pixel_room".to_owned(),
            operation: "pixel_room.asset.upload.chunk".to_owned(),
            effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some("2".repeat(32)),
            arguments: json!({"chunk_base64": "eA"}),
        };
        mutation.validate().expect("valid resource mutation");

        let mut read = mutation.clone();
        read.operation = "pixel_room.asset.read_range".to_owned();
        read.effect = RemoteRequestEffect::ReadOnly;
        assert!(read.validate().is_err());
        read.idempotency_key = None;
        read.validate().expect("valid resource read");

        let mut oversized = mutation;
        oversized.arguments = json!({
            "chunk_base64": "x".repeat(WORKSPACE_REMOTE_RESOURCE_MAX_ARGUMENT_BYTES)
        });
        assert!(oversized.validate().is_err());
    }
}
