use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, FILE_READ_MAX_BYTES};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourcePreviewRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub max_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceOpenLocalLocationRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceOpenLocalLocationResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub opened: bool,
}

impl ResourcePreviewRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 || self.max_bytes == 0 || self.max_bytes > FILE_READ_MAX_BYTES {
            return Err(ContractValidationError::new(
                "resource_preview",
                "requires a resource and bounded preview size",
            ));
        }
        Ok(())
    }
}

impl ResourceOpenLocalLocationRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 {
            return Err(ContractValidationError::new(
                "resource_id",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceOpenLocalLocationResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 || !self.opened {
            return Err(ContractValidationError::new(
                "resource_open_result",
                "must report one successfully opened local resource",
            ));
        }
        Ok(())
    }
}
