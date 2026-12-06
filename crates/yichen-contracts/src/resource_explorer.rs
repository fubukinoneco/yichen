use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{CollectionQueryRequest, CollectionViewDefinition, ContractValidationError};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceExplorerListRequest {
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub folder_id: Option<u64>,
    pub include_all_folders: bool,
    pub query: CollectionQueryRequest,
}

impl ResourceExplorerListRequest {
    pub fn validate_with(
        &self,
        definition: &CollectionViewDefinition,
    ) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        self.query.validate_with(definition)?;
        if self.folder_id == Some(0)
            || (self.folder_id.is_some() && self.include_all_folders)
            || self.query.parent_id.is_some()
        {
            return Err(ContractValidationError::new(
                "resource_explorer_scope",
                "must select all resources, one folder, or the unfiled root",
            ));
        }
        Ok(())
    }
}
