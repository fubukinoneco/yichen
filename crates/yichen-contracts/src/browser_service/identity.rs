use serde::{Deserialize, Serialize};

use super::validation::{validate_generation, validate_path_safe_reference, validate_unix_ms};
use crate::ContractValidationError;

macro_rules! opaque_reference {
    ($name:ident, $field:literal) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
        #[cfg_attr(feature = "typescript", ts(export))]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, ContractValidationError> {
                let value = value.into();
                validate_path_safe_reference($field, &value)?;
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn validate(&self) -> Result<(), ContractValidationError> {
                validate_path_safe_reference($field, &self.0)
            }
        }
    };
}

opaque_reference!(BrowserServiceLeaseId, "lease_ref");
opaque_reference!(BrowserServicePageId, "page_ref");
opaque_reference!(BrowserServiceElementId, "element_ref");
opaque_reference!(BrowserServiceReceiptRef, "receipt_ref");
opaque_reference!(BrowserServiceArtifactRef, "artifact_ref");
opaque_reference!(BrowserServiceRecipeRef, "recipe_ref");
opaque_reference!(BrowserServiceRecipeCheckpointRef, "recipe_checkpoint_ref");
opaque_reference!(
    BrowserServiceOperationCorrelationRef,
    "operation_correlation_ref"
);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(transparent)]
pub struct BrowserServiceContentDigest(String);

impl BrowserServiceContentDigest {
    pub fn new(value: impl Into<String>) -> Result<Self, ContractValidationError> {
        let value = value.into();
        validate_content_digest(&value)?;
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_content_digest(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(transparent)]
pub struct BrowserServiceGeneration(#[cfg_attr(feature = "typescript", ts(type = "number"))] u64);

impl BrowserServiceGeneration {
    pub fn new(value: u64) -> Result<Self, ContractValidationError> {
        validate_generation("generation", value)?;
        Ok(Self(value))
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub fn validate(self) -> Result<(), ContractValidationError> {
        validate_generation("generation", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceCallerAuthorityRef {
    pub authority_namespace: String,
    pub subject_ref: String,
    pub correlation_ref: BrowserServiceOperationCorrelationRef,
    pub generation: BrowserServiceGeneration,
}

impl BrowserServiceCallerAuthorityRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        crate::validation::validate_namespace("authority_namespace", &self.authority_namespace)?;
        validate_path_safe_reference("subject_ref", &self.subject_ref)?;
        self.correlation_ref.validate()?;
        self.generation.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceLeaseRef {
    pub lease_ref: BrowserServiceLeaseId,
    pub generation: BrowserServiceGeneration,
}

impl BrowserServiceLeaseRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.lease_ref.validate()?;
        self.generation.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServicePageRef {
    pub page_ref: BrowserServicePageId,
    pub generation: BrowserServiceGeneration,
}

impl BrowserServicePageRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.page_ref.validate()?;
        self.generation.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceElementRef {
    pub element_ref: BrowserServiceElementId,
    pub page: BrowserServicePageRef,
    pub document_generation: BrowserServiceGeneration,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl BrowserServiceElementRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.element_ref.validate()?;
        self.page.validate()?;
        self.document_generation.validate()?;
        validate_unix_ms("element.expires_at_unix_ms", self.expires_at_unix_ms)
    }

    pub fn validate_for(
        &self,
        page: &BrowserServicePageRef,
        document_generation: BrowserServiceGeneration,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if &self.page != page || self.document_generation != document_generation {
            return Err(ContractValidationError::new(
                "element",
                "does not match the exact page and document generation",
            ));
        }
        Ok(())
    }
}

fn validate_content_digest(value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(ContractValidationError::new(
            "content_digest",
            "must be a lowercase SHA-256 digest",
        ));
    }
    Ok(())
}
