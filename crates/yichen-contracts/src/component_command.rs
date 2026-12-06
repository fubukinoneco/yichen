use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ContractValidationError;
use crate::validation::{validate_identifier, validate_namespace};

pub const COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION: u16 = 1;
pub const COMPONENT_INSTANCE_COMMAND_MAX_BYTES: usize = 32 * 1024;
pub const COMPONENT_INSTANCE_COMMAND_MAX_PENDING: usize = 32;
pub const COMPONENT_INSTANCE_COMMAND_EVENT: &str = "component:instance-command";
pub const COMPONENT_INSTANCE_COMMAND_PULL_COMMAND: &str = "component.instance_command_pull";
pub const COMPONENT_INSTANCE_COMMAND_ACK_COMMAND: &str = "component.instance_command_ack";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceCommand {
    pub contract_version: u16,
    pub command_id: String,
    pub component_id: String,
    pub tool_id: String,
    pub instance_id: String,
    /// Runtime revision checked exactly when the broker admitted this command.
    /// It is provenance, not a delivery lease; later status revisions do not
    /// invalidate an admitted command.
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub command: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceCommandPullRequest {
    pub contract_version: u16,
    pub instance_id: String,
    pub limit: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceCommandPullResult {
    pub commands: Vec<ComponentInstanceCommand>,
    pub remaining: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceCommandAckRequest {
    pub contract_version: u16,
    pub instance_id: String,
    pub command_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceCommandAckResult {
    pub acknowledged_command_id: String,
    pub remaining: u16,
}

impl ComponentInstanceCommand {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_opaque_id("command_id", &self.command_id)?;
        validate_namespace("component_id", &self.component_id)?;
        validate_namespace("tool_id", &self.tool_id)?;
        if !self
            .tool_id
            .starts_with(&format!("{}.content.", self.component_id))
        {
            return Err(ContractValidationError::new(
                "tool_id",
                "must belong to the component content namespace",
            ));
        }
        validate_opaque_id("instance_id", &self.instance_id)?;
        validate_revision(self.expected_revision)?;
        if !self.command.is_object() {
            return Err(ContractValidationError::new(
                "command",
                "must be a structured object",
            ));
        }
        let size = serde_json::to_vec(&self.command)
            .map_err(|_| ContractValidationError::new("command", "is not serializable"))?
            .len();
        if size == 0 || size > COMPONENT_INSTANCE_COMMAND_MAX_BYTES {
            return Err(ContractValidationError::new(
                "command",
                "is outside the bounded command size",
            ));
        }
        Ok(())
    }
}

impl ComponentInstanceCommandPullRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_opaque_id("instance_id", &self.instance_id)?;
        if self.limit == 0 || usize::from(self.limit) > COMPONENT_INSTANCE_COMMAND_MAX_PENDING {
            return Err(ContractValidationError::new(
                "limit",
                "must be within the per-instance command capacity",
            ));
        }
        Ok(())
    }
}

impl ComponentInstanceCommandPullResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.commands.len() > COMPONENT_INSTANCE_COMMAND_MAX_PENDING
            || usize::from(self.remaining) > COMPONENT_INSTANCE_COMMAND_MAX_PENDING
        {
            return Err(ContractValidationError::new(
                "commands",
                "exceeds the per-instance command capacity",
            ));
        }
        let mut ids = BTreeSet::new();
        for command in &self.commands {
            command.validate()?;
            if !ids.insert(command.command_id.as_str()) {
                return Err(ContractValidationError::new(
                    "commands",
                    "must contain unique command ids",
                ));
            }
        }
        Ok(())
    }
}

impl ComponentInstanceCommandAckRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_opaque_id("instance_id", &self.instance_id)?;
        validate_opaque_id("command_id", &self.command_id)
    }
}

impl ComponentInstanceCommandAckResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("acknowledged_command_id", &self.acknowledged_command_id)?;
        if usize::from(self.remaining) > COMPONENT_INSTANCE_COMMAND_MAX_PENDING {
            return Err(ContractValidationError::new(
                "remaining",
                "exceeds the per-instance command capacity",
            ));
        }
        Ok(())
    }
}

fn validate_contract_version(value: u16) -> Result<(), ContractValidationError> {
    if value != COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION {
        return Err(ContractValidationError::new(
            "contract_version",
            "is unsupported",
        ));
    }
    Ok(())
}

fn validate_revision(value: u64) -> Result<(), ContractValidationError> {
    if value == 0 {
        return Err(ContractValidationError::new(
            "expected_revision",
            "must be greater than zero",
        ));
    }
    Ok(())
}

fn validate_opaque_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    validate_identifier(field, value)?;
    if value == "."
        || value == ".."
        || value.contains(['/', '\\'])
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b':'))
    {
        return Err(ContractValidationError::new(
            field,
            "must be an opaque identifier and not a path",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn instance_commands_record_a_valid_admission_revision_and_bounded_payload() {
        let mut command = ComponentInstanceCommand {
            contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
            command_id: "command-01".into(),
            component_id: "yichen.sample".into(),
            tool_id: "yichen.sample.content.command".into(),
            instance_id: "instance-01".into(),
            expected_revision: 4,
            command: json!({"kind": "play", "offset_seconds": 3}),
        };
        command.validate().expect("valid command");
        command.expected_revision = 0;
        assert_eq!(
            command.validate().expect_err("zero revision").field(),
            "expected_revision"
        );
        command.expected_revision = 4;
        command.command = json!("play");
        assert_eq!(
            command
                .validate()
                .expect_err("unstructured command")
                .field(),
            "command"
        );
    }
}
