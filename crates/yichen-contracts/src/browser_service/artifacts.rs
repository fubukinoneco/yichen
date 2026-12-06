use serde::{Deserialize, Serialize};

use super::identity::{
    BrowserServiceArtifactRef, BrowserServiceContentDigest, BrowserServiceGeneration,
    BrowserServiceOperationCorrelationRef, BrowserServicePageRef,
};
use super::page::BrowserServiceHttpUrl;
use super::validation::validate_unix_ms;
use crate::ContractValidationError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServiceArtifactKind {
    Observation,
    Extraction,
    Capture,
    DomSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceArtifactProvenance {
    pub operation: BrowserServiceOperationCorrelationRef,
    pub page: BrowserServicePageRef,
    pub document_generation: BrowserServiceGeneration,
    pub final_url: BrowserServiceHttpUrl,
    pub document_digest: BrowserServiceContentDigest,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub produced_at_unix_ms: u64,
}

impl BrowserServiceArtifactProvenance {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.operation.validate()?;
        self.page.validate()?;
        self.document_generation.validate()?;
        self.final_url.validate()?;
        self.document_digest.validate()?;
        validate_unix_ms("provenance.produced_at_unix_ms", self.produced_at_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceArtifactReceipt {
    pub artifact_ref: BrowserServiceArtifactRef,
    pub kind: BrowserServiceArtifactKind,
    pub content_digest: BrowserServiceContentDigest,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    pub provenance: BrowserServiceArtifactProvenance,
}

impl BrowserServiceArtifactReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.artifact_ref.validate()?;
        self.content_digest.validate()?;
        if self.byte_length == 0
            || self.byte_length > super::validation::MAX_BROWSER_SERVICE_JS_SAFE_INTEGER
        {
            return Err(ContractValidationError::new(
                "artifact.byte_length",
                "must be a positive IEEE-754 safe integer",
            ));
        }
        self.provenance.validate()
    }

    pub fn validate_for(
        &self,
        kind: BrowserServiceArtifactKind,
        page: &BrowserServicePageRef,
        document_generation: BrowserServiceGeneration,
        operation: &BrowserServiceOperationCorrelationRef,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if self.kind != kind
            || &self.provenance.page != page
            || self.provenance.document_generation != document_generation
            || &self.provenance.operation != operation
        {
            return Err(ContractValidationError::new(
                "artifact",
                "does not match the requested operation, kind, page, and document generation",
            ));
        }
        Ok(())
    }
}
