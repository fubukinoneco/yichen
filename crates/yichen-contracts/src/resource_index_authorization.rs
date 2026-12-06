use serde::{Deserialize, Serialize};

use crate::{
    ConfirmationBinding, ConfirmationRisk, ContractValidationError, ResourceExplorerListRequest,
};

pub const RESOURCE_INDEX_AUTHORIZATION_MAX_ITEMS: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexAuthorizationMode {
    UserConfirmedBatch,
    LlmDelegatedBatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexAuthorizationStatus {
    Authorized,
    Consuming,
    Completed,
    Cancelled,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexAuthorizationPlanRequest {
    pub resource_ids: Vec<u64>,
    pub select_all_query: Option<ResourceExplorerListRequest>,
    pub mode: ResourceIndexAuthorizationMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexAuthorizationPlan {
    pub binding: ConfirmationBinding,
    pub risk: ConfirmationRisk,
    pub mode: ResourceIndexAuthorizationMode,
    pub resource_ids: Vec<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexAuthorizationConfirmRequest {
    pub binding: ConfirmationBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexAuthorizationBatch {
    pub batch_id: String,
    pub workspace_id: String,
    pub mode: ResourceIndexAuthorizationMode,
    pub status: ResourceIndexAuthorizationStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

impl ResourceIndexAuthorizationPlanRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let explicit = !self.resource_ids.is_empty();
        let select_all = self.select_all_query.is_some();
        if explicit == select_all
            || self.resource_ids.len() > RESOURCE_INDEX_AUTHORIZATION_MAX_ITEMS
            || self.resource_ids.contains(&0)
            || self.resource_ids.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(ContractValidationError::new(
                "resource_index_selection",
                "must contain sorted explicit IDs or one select-all query",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexAuthorizationPlan {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.binding.validate()?;
        if self.binding.target_type != "resource.index_authorization"
            || self.binding.target_id != self.binding.plan_id
            || self.binding.expected_revision != Some(1)
            || self.risk != ConfirmationRisk::Consequential
            || self.resource_ids.is_empty()
            || self.resource_ids.len() > RESOURCE_INDEX_AUTHORIZATION_MAX_ITEMS
            || self.resource_ids.windows(2).any(|pair| pair[0] >= pair[1])
            || self.expires_at_unix_ms == 0
        {
            return Err(ContractValidationError::new(
                "resource_index_authorization_plan",
                "must bind one bounded immutable consequential batch",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexAuthorizationConfirmRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.binding.validate()?;
        if self.binding.target_type != "resource.index_authorization"
            || self.binding.target_id != self.binding.plan_id
            || self.binding.expected_revision != Some(1)
        {
            return Err(ContractValidationError::new(
                "binding",
                "must identify one immutable index authorization plan",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexAuthorizationBatch {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.batch_id.is_empty()
            || self.batch_id.len() > 128
            || self.workspace_id.is_empty()
            || self.workspace_id.len() > 128
            || self.resource_count == 0
            || self.created_at_unix_ms == 0
            || self.expires_at_unix_ms <= self.created_at_unix_ms
            || self.revision == 0
        {
            return Err(ContractValidationError::new(
                "resource_index_authorization_batch",
                "contains invalid bounded batch state",
            ));
        }
        Ok(())
    }
}
