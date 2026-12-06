use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::validation::{validate_identifier, validate_namespace};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ConfirmationRisk {
    Routine,
    Consequential,
    Destructive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ConfirmationBinding {
    pub plan_id: String,
    pub plan_version: u16,
    pub target_type: String,
    pub target_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expected_revision: Option<u64>,
}

impl ConfirmationBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("plan_id", &self.plan_id)?;
        if self.plan_version == 0 {
            return Err(ContractValidationError::new(
                "plan_version",
                "must be greater than zero",
            ));
        }
        validate_namespace("target_type", &self.target_type)?;
        validate_identifier("target_id", &self.target_id)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_binding_requires_plan_target_and_version() {
        let binding = ConfirmationBinding {
            plan_id: "plan-01".to_owned(),
            plan_version: 1,
            target_type: "desktop.application".to_owned(),
            target_id: "yichen-desktop".to_owned(),
            expected_revision: None,
        };
        assert!(binding.validate().is_ok());

        let invalid = ConfirmationBinding {
            plan_version: 0,
            ..binding
        };
        assert!(invalid.validate().is_err());
    }
}
