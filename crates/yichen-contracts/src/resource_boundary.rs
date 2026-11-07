use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{
    ConfirmationBinding, ConfirmationRisk, ContractValidationError, ResourceBoundaryEntryKind,
    ResourceBoundaryKind,
};

pub const RESOURCE_BOUNDARY_MAX_ITEMS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceBoundaryPreviewRequest {
    pub source_reference_ids: Vec<String>,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceBoundaryPreviewItem {
    pub source_reference_id: String,
    pub display_name: String,
    pub kind: ResourceBoundaryEntryKind,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub size_bytes: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub modified_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceBoundaryPreview {
    pub binding: ConfirmationBinding,
    pub risk: ConfirmationRisk,
    pub display_name: String,
    pub boundary_kind: ResourceBoundaryKind,
    pub items: Vec<ResourceBoundaryPreviewItem>,
    pub requires_containerization: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceBoundaryConfirmRequest {
    pub binding: ConfirmationBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ConfirmedResourceBoundary {
    pub preview_id: String,
    pub display_name: String,
    pub boundary_kind: ResourceBoundaryKind,
    pub source_reference_ids: Vec<String>,
    pub requires_containerization: bool,
}

impl ResourceBoundaryPreviewRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_source_ids(&self.source_reference_ids)?;
        validate_text("display_name", &self.display_name, 255)
    }
}

impl ResourceBoundaryPreviewItem {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("source_reference_id", &self.source_reference_id)?;
        validate_text("display_name", &self.display_name, 255)?;
        if self.modified_at_unix_ms == 0
            || (self.kind == ResourceBoundaryEntryKind::File) != self.size_bytes.is_some()
        {
            return Err(ContractValidationError::new(
                "preview_item",
                "contains inconsistent deterministic file facts",
            ));
        }
        Ok(())
    }
}

impl ResourceBoundaryPreview {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.binding.validate()?;
        validate_text("display_name", &self.display_name, 255)?;
        if self.binding.target_type != "resource.boundary"
            || self.binding.target_id != self.binding.plan_id
            || self.binding.expected_revision != Some(1)
            || self.expires_at_unix_ms == 0
            || self.items.is_empty()
            || self.items.len() > RESOURCE_BOUNDARY_MAX_ITEMS
            || self
                .items
                .windows(2)
                .any(|pair| pair[0].source_reference_id >= pair[1].source_reference_id)
        {
            return Err(ContractValidationError::new(
                "resource_boundary_preview",
                "contains an invalid immutable confirmation plan",
            ));
        }
        for item in &self.items {
            item.validate()?;
        }
        let expected_kind = if self.items.len() > 1 {
            ResourceBoundaryKind::MultipleEntries
        } else {
            match self.items[0].kind {
                ResourceBoundaryEntryKind::File => ResourceBoundaryKind::SingleFile,
                ResourceBoundaryEntryKind::Directory => ResourceBoundaryKind::Directory,
                ResourceBoundaryEntryKind::Virtual => ResourceBoundaryKind::Virtual,
            }
        };
        if self.boundary_kind != expected_kind
            || self.requires_containerization != (self.items.len() > 1)
            || self.risk
                != if self.requires_containerization {
                    ConfirmationRisk::Consequential
                } else {
                    ConfirmationRisk::Routine
                }
        {
            return Err(ContractValidationError::new(
                "resource_boundary_preview",
                "does not match the selected object boundary",
            ));
        }
        Ok(())
    }
}

impl ResourceBoundaryConfirmRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.binding.validate()?;
        if self.binding.target_type != "resource.boundary"
            || self.binding.target_id != self.binding.plan_id
            || self.binding.expected_revision != Some(1)
        {
            return Err(ContractValidationError::new(
                "binding",
                "must identify one immutable resource boundary preview",
            ));
        }
        Ok(())
    }
}

impl ConfirmedResourceBoundary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("preview_id", &self.preview_id)?;
        validate_text("display_name", &self.display_name, 255)?;
        validate_source_ids(&self.source_reference_ids)?;
        if self.requires_containerization != (self.source_reference_ids.len() > 1) {
            return Err(ContractValidationError::new(
                "requires_containerization",
                "must match the confirmed source count",
            ));
        }
        Ok(())
    }
}

fn validate_source_ids(values: &[String]) -> Result<(), ContractValidationError> {
    if values.is_empty()
        || values.len() > RESOURCE_BOUNDARY_MAX_ITEMS
        || values.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(ContractValidationError::new(
            "source_reference_ids",
            "must be a bounded sorted unique list",
        ));
    }
    for value in values {
        validate_identifier("source_reference_id", value)?;
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > maximum || value.contains('\0') {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded non-blank text",
        ));
    }
    Ok(())
}
