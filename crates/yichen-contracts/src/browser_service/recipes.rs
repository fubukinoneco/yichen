use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::BROWSER_SERVICE_EXTRACT_OPERATION;
use super::artifacts::{BrowserServiceArtifactKind, BrowserServiceArtifactReceipt};
use super::identity::{
    BrowserServiceGeneration, BrowserServiceLeaseRef, BrowserServicePageRef,
    BrowserServiceRecipeCheckpointRef, BrowserServiceRecipeRef,
};
use super::lifecycle::BrowserServiceDisposition;
use super::page::BrowserServicePageSnapshot;
use super::port::{
    BrowserServiceCommandPayload, BrowserServiceCommandResult, BrowserServiceRequestContext,
    BrowserServiceResultContext,
};
use super::validation::{MAX_BROWSER_SERVICE_JS_SAFE_INTEGER, validate_bounded_visible_text};
use crate::ContractValidationError;

const MAX_RECIPE_PARAMETERS: usize = 32;
const MAX_RECIPE_PARAMETER_TEXT_BYTES: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum BrowserServiceRecipeParameterValue {
    Text(String),
    Integer(#[cfg_attr(feature = "typescript", ts(type = "number"))] i64),
    Boolean(bool),
}

impl BrowserServiceRecipeParameterValue {
    fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Text(value) => validate_bounded_visible_text(
                "parameters.value",
                value,
                MAX_RECIPE_PARAMETER_TEXT_BYTES,
                true,
            ),
            Self::Integer(value) if value.unsigned_abs() <= MAX_BROWSER_SERVICE_JS_SAFE_INTEGER => {
                Ok(())
            }
            Self::Integer(_) => Err(ContractValidationError::new(
                "parameters.value",
                "must be an IEEE-754 safe integer",
            )),
            Self::Boolean(_) => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServiceRecipeTermination {
    Completed,
    EndConditionReached,
    PageLimitReached,
    RecordLimitReached,
    Cancelled,
    TimedOut,
    Failed,
    OutcomeUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceRecipeCheckpoint {
    pub checkpoint_ref: BrowserServiceRecipeCheckpointRef,
    pub recipe_ref: BrowserServiceRecipeRef,
    pub page: BrowserServicePageRef,
    pub document_generation: BrowserServiceGeneration,
    pub pages_processed: u32,
    pub records_emitted: u32,
    pub completed_steps: u32,
    pub termination: BrowserServiceRecipeTermination,
}

impl BrowserServiceRecipeCheckpoint {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.checkpoint_ref.validate()?;
        self.recipe_ref.validate()?;
        self.page.validate()?;
        self.document_generation.validate()?;
        if self.pages_processed == 0 {
            return Err(ContractValidationError::new(
                "checkpoint.pages_processed",
                "must be positive",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceExtractRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub page: BrowserServicePageRef,
    pub recipe_ref: BrowserServiceRecipeRef,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, BrowserServiceRecipeParameterValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_from: Option<BrowserServiceRecipeCheckpointRef>,
}

impl BrowserServiceCommandPayload for BrowserServiceExtractRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_EXTRACT_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.page.validate()?;
        self.recipe_ref.validate()?;
        if self.parameters.len() > MAX_RECIPE_PARAMETERS {
            return Err(ContractValidationError::new(
                "parameters",
                "has too many entries",
            ));
        }
        for (name, value) in &self.parameters {
            validate_parameter_name(name)?;
            value.validate()?;
        }
        if let Some(checkpoint_ref) = &self.resume_from {
            checkpoint_ref.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceExtractResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<BrowserServicePageSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<BrowserServiceArtifactReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<BrowserServiceRecipeCheckpoint>,
}

impl BrowserServiceCommandResult<BrowserServiceExtractRequest> for BrowserServiceExtractResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceExtractRequest,
    ) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        match (
            self.page.as_ref(),
            self.artifact.as_ref(),
            self.checkpoint.as_ref(),
        ) {
            (Some(page), artifact, Some(checkpoint)) => {
                validate_recipe_evidence(&self.context, request, page, artifact, checkpoint)
            }
            (None, None, None)
                if self.context.disposition != BrowserServiceDisposition::Succeeded
                    && self.context.artifact_refs.is_empty() =>
            {
                Ok(())
            }
            _ => Err(ContractValidationError::new(
                "extraction",
                "success and recoverable outcomes require coherent recipe evidence",
            )),
        }
    }
}

fn validate_recipe_evidence(
    context: &BrowserServiceResultContext,
    request: &BrowserServiceExtractRequest,
    page: &BrowserServicePageSnapshot,
    artifact: Option<&BrowserServiceArtifactReceipt>,
    checkpoint: &BrowserServiceRecipeCheckpoint,
) -> Result<(), ContractValidationError> {
    page.validate()?;
    checkpoint.validate()?;
    if page.page != request.page
        || checkpoint.page != page.page
        || checkpoint.document_generation != page.document_generation
        || checkpoint.recipe_ref != request.recipe_ref
    {
        return Err(ContractValidationError::new(
            "checkpoint",
            "must match the requested recipe and resulting page generation",
        ));
    }
    let expected_termination = match context.disposition {
        BrowserServiceDisposition::Succeeded => None,
        BrowserServiceDisposition::Cancelled => Some(BrowserServiceRecipeTermination::Cancelled),
        BrowserServiceDisposition::TimedOut => Some(BrowserServiceRecipeTermination::TimedOut),
        BrowserServiceDisposition::OutcomeUnknown => {
            Some(BrowserServiceRecipeTermination::OutcomeUnknown)
        }
        BrowserServiceDisposition::Failed => Some(BrowserServiceRecipeTermination::Failed),
        _ => {
            return Err(ContractValidationError::new(
                "extraction",
                "recipe evidence is not valid for this disposition",
            ));
        }
    };
    if expected_termination.is_some_and(|expected| checkpoint.termination != expected)
        || (context.disposition == BrowserServiceDisposition::Succeeded
            && matches!(
                checkpoint.termination,
                BrowserServiceRecipeTermination::Cancelled
                    | BrowserServiceRecipeTermination::TimedOut
                    | BrowserServiceRecipeTermination::Failed
                    | BrowserServiceRecipeTermination::OutcomeUnknown
            ))
    {
        return Err(ContractValidationError::new(
            "checkpoint.termination",
            "must agree with the result disposition",
        ));
    }
    match artifact {
        Some(artifact) => {
            artifact.validate_for(
                BrowserServiceArtifactKind::Extraction,
                &page.page,
                page.document_generation,
                &request.context.caller.correlation_ref,
            )?;
            if artifact.provenance.final_url != page.current_url
                || context.artifact_refs.as_slice() != std::slice::from_ref(&artifact.artifact_ref)
            {
                return Err(ContractValidationError::new(
                    "artifact",
                    "must be the canonical extraction artifact for the resulting page",
                ));
            }
            Ok(())
        }
        None if context.disposition != BrowserServiceDisposition::Succeeded
            && context.artifact_refs.is_empty() =>
        {
            Ok(())
        }
        None => Err(ContractValidationError::new(
            "artifact",
            "is required for a successful extraction",
        )),
    }
}

fn validate_parameter_name(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
    {
        return Err(ContractValidationError::new(
            "parameters.name",
            "must be a bounded lowercase token",
        ));
    }
    Ok(())
}
