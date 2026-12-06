use serde::{Deserialize, Serialize};

use super::artifacts::{BrowserServiceArtifactKind, BrowserServiceArtifactReceipt};
use super::identity::{BrowserServiceGeneration, BrowserServicePageRef};
use super::validation::validate_positive_u32;
use crate::ContractValidationError;

const MAX_VIEWPORT_EDGE_PX: u32 = 16_384;
const MAX_CAPTURE_EDGE_PX: u32 = 32_768;
const MAX_DEVICE_SCALE_MILLI: u32 = 8_000;
const MIN_ZOOM_PERCENT: u16 = 25;
const MAX_ZOOM_PERCENT: u16 = 500;
const MAX_SCROLL_OFFSET_PX: i32 = 10_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceViewport {
    /// Width of the rendered page viewport in CSS pixels.
    pub width_px: u32,
    /// Height of the rendered page viewport in CSS pixels.
    pub height_px: u32,
}

impl BrowserServiceViewport {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_positive_u32("viewport.width_px", self.width_px, MAX_VIEWPORT_EDGE_PX)?;
        validate_positive_u32("viewport.height_px", self.height_px, MAX_VIEWPORT_EDGE_PX)
    }
}

/// Pixel dimensions of a captured image. These are image-local dimensions,
/// never desktop or operating-system screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServicePixelSize {
    pub width_px: u32,
    pub height_px: u32,
}

impl BrowserServicePixelSize {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_positive_u32("image_size.width_px", self.width_px, MAX_CAPTURE_EDGE_PX)?;
        validate_positive_u32("image_size.height_px", self.height_px, MAX_CAPTURE_EDGE_PX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceVisualState {
    pub viewport: BrowserServiceViewport,
    pub device_scale_milli: u32,
    pub zoom_percent: u16,
    pub scroll_x_px: i32,
    pub scroll_y_px: i32,
}

impl BrowserServiceVisualState {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.viewport.validate()?;
        validate_positive_u32(
            "device_scale_milli",
            self.device_scale_milli,
            MAX_DEVICE_SCALE_MILLI,
        )?;
        validate_zoom_percent(self.zoom_percent)?;
        validate_scroll_offset("scroll_x_px", self.scroll_x_px)?;
        validate_scroll_offset("scroll_y_px", self.scroll_y_px)
    }
}

/// Immutable evidence required to interpret an image-local action point.
///
/// The host must resolve `capture` from its canonical artifact store and also
/// verify its digest, actual image dimensions, page generation, and visual
/// state before sending input. This DTO deliberately contains no native
/// window handle or global screen coordinate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceVisualAnchor {
    pub capture: BrowserServiceArtifactReceipt,
    pub page: BrowserServicePageRef,
    pub document_generation: BrowserServiceGeneration,
    pub visual_state: BrowserServiceVisualState,
    pub image_size: BrowserServicePixelSize,
}

impl BrowserServiceVisualAnchor {
    pub fn validate_for(
        &self,
        page: &BrowserServicePageRef,
    ) -> Result<(), ContractValidationError> {
        self.capture.validate()?;
        self.page.validate()?;
        self.document_generation.validate()?;
        self.visual_state.validate()?;
        self.image_size.validate()?;
        if self.capture.kind != BrowserServiceArtifactKind::Capture
            || &self.page != page
            || self.capture.provenance.page != self.page
            || self.capture.provenance.document_generation != self.document_generation
        {
            return Err(ContractValidationError::new(
                "action.anchor",
                "must bind a capture from the exact requested page and document generation",
            ));
        }
        Ok(())
    }

    pub fn validate_point(&self, x_px: u32, y_px: u32) -> Result<(), ContractValidationError> {
        if x_px >= self.image_size.width_px || y_px >= self.image_size.height_px {
            return Err(ContractValidationError::new(
                "action.point",
                "must be inside the captured image bounds",
            ));
        }
        Ok(())
    }
}

pub(super) fn validate_zoom_percent(value: u16) -> Result<(), ContractValidationError> {
    if !(MIN_ZOOM_PERCENT..=MAX_ZOOM_PERCENT).contains(&value) {
        return Err(ContractValidationError::new(
            "zoom_percent",
            "must be within the supported range",
        ));
    }
    Ok(())
}

pub(super) fn validate_scroll_delta(
    field: &'static str,
    value: i32,
) -> Result<(), ContractValidationError> {
    if value.unsigned_abs() > 100_000 {
        return Err(ContractValidationError::new(
            field,
            "must be within the supported delta range",
        ));
    }
    Ok(())
}

fn validate_scroll_offset(field: &'static str, value: i32) -> Result<(), ContractValidationError> {
    if value.unsigned_abs() > MAX_SCROLL_OFFSET_PX as u32 {
        return Err(ContractValidationError::new(
            field,
            "must be within the supported offset range",
        ));
    }
    Ok(())
}
