use serde::{Deserialize, Serialize};

use super::BROWSER_SERVICE_CAPTURE_OPERATION;
use super::artifacts::{BrowserServiceArtifactKind, BrowserServiceArtifactReceipt};
use super::geometry::{BrowserServicePixelSize, BrowserServiceVisualState};
use super::identity::{BrowserServiceElementRef, BrowserServiceLeaseRef, BrowserServicePageRef};
use super::lifecycle::BrowserServiceDisposition;
use super::page::BrowserServicePageSnapshot;
use super::port::{
    BrowserServiceCommandPayload, BrowserServiceCommandResult, BrowserServiceRequestContext,
    BrowserServiceResultContext,
};
use crate::ContractValidationError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum BrowserServiceCaptureArea {
    Viewport,
    FullPage,
    Element { element: BrowserServiceElementRef },
}

impl BrowserServiceCaptureArea {
    fn validate_for(&self, page: &BrowserServicePageRef) -> Result<(), ContractValidationError> {
        match self {
            Self::Viewport | Self::FullPage => Ok(()),
            Self::Element { element } => {
                element.validate()?;
                if &element.page != page {
                    return Err(ContractValidationError::new(
                        "area.element",
                        "must belong to the requested page",
                    ));
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceCaptureRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub page: BrowserServicePageRef,
    pub area: BrowserServiceCaptureArea,
}

impl BrowserServiceCommandPayload for BrowserServiceCaptureRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_CAPTURE_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.page.validate()?;
        self.area.validate_for(&self.page)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceCaptureResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<BrowserServicePageSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual_state: Option<BrowserServiceVisualState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_size: Option<BrowserServicePixelSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<BrowserServiceArtifactReceipt>,
}

impl BrowserServiceCommandResult<BrowserServiceCaptureRequest> for BrowserServiceCaptureResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceCaptureRequest,
    ) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        match (
            self.context.disposition,
            self.page.as_ref(),
            self.visual_state.as_ref(),
            self.image_size.as_ref(),
            self.artifact.as_ref(),
        ) {
            (
                BrowserServiceDisposition::Succeeded,
                Some(page),
                Some(visual),
                Some(image_size),
                Some(artifact),
            ) => {
                page.validate()?;
                visual.validate()?;
                image_size.validate()?;
                if page.page != request.page || !page.ready {
                    return Err(ContractValidationError::new(
                        "page",
                        "must be the ready requested page",
                    ));
                }
                artifact.validate_for(
                    BrowserServiceArtifactKind::Capture,
                    &page.page,
                    page.document_generation,
                    &request.context.caller.correlation_ref,
                )?;
                if artifact.provenance.final_url != page.current_url {
                    return Err(ContractValidationError::new(
                        "artifact.provenance.final_url",
                        "must match the captured page",
                    ));
                }
                if self.context.artifact_refs.as_slice()
                    != std::slice::from_ref(&artifact.artifact_ref)
                {
                    return Err(ContractValidationError::new(
                        "artifact_refs",
                        "must bind the canonical capture artifact",
                    ));
                }
                Ok(())
            }
            (BrowserServiceDisposition::Succeeded, _, _, _, _) => {
                Err(ContractValidationError::new(
                    "capture",
                    "page, visual state, image size, and artifact are required for success",
                ))
            }
            (_, None, None, None, None) if self.context.artifact_refs.is_empty() => Ok(()),
            _ => Err(ContractValidationError::new(
                "capture",
                "must be absent for a non-success outcome",
            )),
        }
    }
}
