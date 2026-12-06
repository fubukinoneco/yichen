use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validation::{validate_identifier, validate_namespace};
use crate::{ContractValidationError, REMOTE_CONTROL_MAX_FRAME_BYTES};

pub const REMOTE_COMPONENT_TOOL_SUPPORT_MAX_ITEMS: usize = 512;

/// Readiness from the original registry and actually bound adapters, not a grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct RemoteComponentStandardToolSupport {
    pub contract_version: u16,
    pub component_id: String,
    pub ready: bool,
    pub supported_tool_ids: Vec<String>,
    pub missing_feature_slices: Vec<String>,
}

impl RemoteComponentStandardToolSupport {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.contract_version != 1 {
            return Err(invalid("contract_version"));
        }
        validate_namespace("component_id", &self.component_id)?;
        ordered(&self.supported_tool_ids, "supported_tool_ids")?;
        ordered(&self.missing_feature_slices, "missing_feature_slices")?;
        for tool_id in &self.supported_tool_ids {
            validate_namespace("supported_tool_ids", tool_id)?;
        }
        for feature in &self.missing_feature_slices {
            let (package, slice) = feature.split_once(':').ok_or_else(|| invalid("missing_feature_slices"))?;
            validate_namespace("missing_feature_slices", package)?;
            validate_namespace("missing_feature_slices", slice)?;
        }
        Ok(())
    }
}

/// The action remains a finite original capability, outside this payload.
/// Its request is parsed again by that action's original strict task DTO.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct RemoteComponentTaskRequest {
    pub contract_version: u16,
    pub component_id: String,
    pub instance_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub request: Value,
}

impl RemoteComponentTaskRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.contract_version != 2 {
            return Err(invalid("contract_version"));
        }
        validate_namespace("component_id", &self.component_id)?;
        validate_identifier("instance_id", &self.instance_id)?;
        if self.instance_id.chars().any(char::is_control) || !self.request.is_object()
            || serde_json::to_vec(self).map_err(|_| invalid("request"))?.len() > REMOTE_CONTROL_MAX_FRAME_BYTES
        {
            return Err(invalid("request"));
        }
        Ok(())
    }
}

fn ordered(values: &[String], field: &'static str) -> Result<(), ContractValidationError> {
    if values.len() > REMOTE_COMPONENT_TOOL_SUPPORT_MAX_ITEMS
        || values.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(invalid(field));
    }
    Ok(())
}

fn invalid(field: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, "contains invalid component tool projection facts")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_component_support_is_bounded_ordered_and_never_carries_authority() {
        let mut support = RemoteComponentStandardToolSupport {
            contract_version: 1, component_id: "yichen.reader".into(), ready: false,
            supported_tool_ids: vec!["component.data.read".into()],
            missing_feature_slices: vec!["yichen.tools.annotation_store:annotation.cas".into()],
        };
        support.validate().unwrap();
        let mut encoded = serde_json::to_value(&support).unwrap();
        encoded["owner_person_id"] = Value::String("claimed-owner".into());
        assert!(serde_json::from_value::<RemoteComponentStandardToolSupport>(encoded).is_err());
        support.supported_tool_ids.push(support.supported_tool_ids[0].clone());
        assert!(support.validate().is_err());
        support.supported_tool_ids.clear();
        support.missing_feature_slices[0] = "yichen.tools.annotation_store:annotation.cas:invoke".into();
        assert!(support.validate().is_err());
    }

    #[test]
    fn remote_component_task_wrapper_is_finite_and_rejects_caller_scope_fields() {
        let task = RemoteComponentTaskRequest {
            contract_version: 2, component_id: "yichen.inspiration_generator".into(),
            instance_id: "original-instance".into(), request: serde_json::json!({"limit":25}),
        };
        task.validate().unwrap();
        let mut encoded = serde_json::to_value(&task).unwrap();
        encoded["member_id"] = Value::String("claimed-member".into());
        assert!(serde_json::from_value::<RemoteComponentTaskRequest>(encoded).is_err());
        let mut invalid = task;
        invalid.request = Value::Null;
        assert!(invalid.validate().is_err());
        invalid.request = serde_json::json!({"bytes":"x".repeat(REMOTE_CONTROL_MAX_FRAME_BYTES)});
        assert!(invalid.validate().is_err());
    }
}
