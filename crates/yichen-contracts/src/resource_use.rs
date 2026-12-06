use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, validation::validate_identifier};

pub const RESOURCE_USE_CONTRACT_VERSION: u16 = 2;
pub const RESOURCE_USE_IDEMPOTENCY_KEY_MAX_BYTES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceUseTarget {
    Local {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        resource_id: u64,
        item_id: Option<String>,
    },
    External {
        module_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        module_resource_id: u64,
    },
}

impl ResourceUseTarget {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Local {
                resource_id,
                item_id,
            } => {
                if *resource_id == 0 {
                    return Err(ContractValidationError::new(
                        "resource_id",
                        "must be positive",
                    ));
                }
                if let Some(item_id) = item_id {
                    validate_identifier("item_id", item_id)?;
                }
            }
            Self::External {
                module_id,
                module_resource_id,
            } => {
                validate_identifier("module_id", module_id)?;
                if *module_resource_id == 0 {
                    return Err(ContractValidationError::new(
                        "module_resource_id",
                        "must be positive",
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceUseInstancePolicy {
    #[default]
    ReuseOrCreate,
    AlwaysCreate,
    Existing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceUsePrepareRequest {
    pub target: ResourceUseTarget,
    pub idempotency_key: String,
    #[serde(default)]
    pub instance_policy: ResourceUseInstancePolicy,
    #[serde(default)]
    pub requested_instance_id: Option<String>,
}

impl ResourceUsePrepareRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.target.validate()?;
        if self.idempotency_key.is_empty()
            || self.idempotency_key.len() > RESOURCE_USE_IDEMPOTENCY_KEY_MAX_BYTES
            || !self
                .idempotency_key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
        {
            return Err(ContractValidationError::new(
                "idempotency_key",
                "is invalid",
            ));
        }
        match (&self.instance_policy, &self.requested_instance_id) {
            (ResourceUseInstancePolicy::Existing, Some(instance_id)) => {
                validate_identifier("requested_instance_id", instance_id)?;
            }
            (ResourceUseInstancePolicy::Existing, None) => {
                return Err(ContractValidationError::new(
                    "requested_instance_id",
                    "is required for existing policy",
                ));
            }
            (_, Some(_)) => {
                return Err(ContractValidationError::new(
                    "requested_instance_id",
                    "is only allowed for existing policy",
                ));
            }
            (_, None) => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceUseRoute {
    Component,
    Module,
    Browser,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceUsePhase {
    Prepared,
    Committing,
    Opening,
    Queued,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceUseModuleSource {
    OriginalFile {
        read_reference_id: String,
        write_reference_id: Option<String>,
        display_name: String,
        mime_type: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        size_bytes: u64,
        original_extension: Option<String>,
    },
    Media {
        media_kind: crate::MediaSourceKind,
        display_name: String,
        mime_type: String,
        queue: Vec<ResourceUseMediaQueueEntry>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ResourceUseMediaQueueEntry {
    pub target: ResourceUseTarget,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ResourceUseModuleMediaOpenRequest {
    pub use_id: String,
    pub ticket_id: String,
    pub instance_id: String,
    pub expected_person_id: String,
    pub expected_workspace_id: String,
}

impl ResourceUseModuleMediaOpenRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        for (field, value) in [
            ("use_id", &self.use_id),
            ("ticket_id", &self.ticket_id),
            ("instance_id", &self.instance_id),
            ("expected_person_id", &self.expected_person_id),
            ("expected_workspace_id", &self.expected_workspace_id),
        ] {
            validate_identifier(field, value)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ResourceUseModuleMediaOpenResult {
    pub source: crate::MediaSourceOpenResult,
    pub lyrics_lrc: Option<String>,
    pub lyrics_tlrc: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub danmaku_cid: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceUseModuleOpenTicket {
    pub use_id: String,
    pub ticket_id: String,
    pub module_id: String,
    pub source_id: String,
    pub instance_policy: ResourceUseInstancePolicy,
    pub requested_instance_id: Option<String>,
    pub source: ResourceUseModuleSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceUseModuleReferenceReleaseRequest {
    pub use_id: String,
    pub ticket_id: String,
    pub session_id: Option<String>,
}

impl ResourceUseModuleReferenceReleaseRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("use_id", &self.use_id)?;
        validate_identifier("ticket_id", &self.ticket_id)?;
        if let Some(session_id) = &self.session_id {
            validate_identifier("session_id", session_id)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceUseModuleReferenceReleaseResult {
    pub released: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceUseModuleReferenceOwnership {
    Transferred,
    Unused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "status", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceUseModuleOpenResult {
    Opened {
        instance_id: String,
        session_id: String,
        capabilities: Vec<String>,
        reference_ownership: ResourceUseModuleReferenceOwnership,
    },
    Failed {
        error_code: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceUseModuleOpenResultRequest {
    pub use_id: String,
    pub ticket_id: String,
    pub result: ResourceUseModuleOpenResult,
}

impl ResourceUseModuleOpenResultRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("use_id", &self.use_id)?;
        validate_identifier("ticket_id", &self.ticket_id)?;
        match &self.result {
            ResourceUseModuleOpenResult::Opened {
                instance_id,
                session_id,
                capabilities,
                ..
            } => {
                validate_identifier("instance_id", instance_id)?;
                validate_identifier("session_id", session_id)?;
                if capabilities.len() > 64 {
                    return Err(ContractValidationError::new(
                        "capabilities",
                        "too many capabilities",
                    ));
                }
                for capability in capabilities {
                    validate_identifier("capabilities", capability)?;
                }
            }
            ResourceUseModuleOpenResult::Failed { error_code } => {
                validate_identifier("error_code", error_code)?;
            }
        }
        Ok(())
    }
}

impl ResourceUsePhase {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceUseSnapshot {
    pub contract_version: u16,
    pub use_id: String,
    pub target: ResourceUseTarget,
    pub pipeline_id: String,
    pub route: ResourceUseRoute,
    pub capabilities: Vec<String>,
    pub phase: ResourceUsePhase,
    pub component_id: Option<String>,
    pub tool_id: Option<String>,
    pub instance_id: Option<String>,
    pub created_instance: bool,
    pub browser_instance_id: Option<String>,
    pub component_command_id: Option<String>,
    #[serde(default)]
    pub module_id: Option<String>,
    #[serde(default)]
    pub module_open_ticket: Option<ResourceUseModuleOpenTicket>,
    #[serde(default)]
    pub module_open_result: Option<ResourceUseModuleOpenResult>,
    pub error_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceUseIdRequest {
    pub use_id: String,
}

impl ResourceUseIdRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("use_id", &self.use_id)
    }
}

pub type ResourceUsePrepareResult = ResourceUseSnapshot;
pub type ResourceUseCommitResult = ResourceUseSnapshot;
pub type ResourceUseStatusRequest = ResourceUseIdRequest;
pub type ResourceUseStatusResult = ResourceUseSnapshot;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceUseCancelResult {
    pub cancelled: bool,
    pub snapshot: ResourceUseSnapshot,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_policy_requires_instance() {
        let request = ResourceUsePrepareRequest {
            target: ResourceUseTarget::Local {
                resource_id: 1,
                item_id: None,
            },
            idempotency_key: "open:1".to_owned(),
            instance_policy: ResourceUseInstancePolicy::Existing,
            requested_instance_id: None,
        };
        assert!(request.validate().is_err());
    }
}
