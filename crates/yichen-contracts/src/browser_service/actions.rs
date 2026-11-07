use serde::{Deserialize, Serialize};

use super::geometry::{
    BrowserServiceViewport, BrowserServiceVisualAnchor, validate_scroll_delta,
    validate_zoom_percent,
};
use super::identity::{BrowserServiceElementRef, BrowserServiceLeaseRef, BrowserServicePageRef};
use super::lifecycle::BrowserServiceDisposition;
use super::page::{BrowserServicePageLoadState, BrowserServicePageSnapshot};
use super::port::{
    BrowserServiceCommandPayload, BrowserServiceCommandResult, BrowserServiceRequestContext,
    BrowserServiceResultContext,
};
use super::validation::{validate_bounded_visible_text, validate_positive_u32};
use super::{
    BROWSER_SERVICE_ACT_OPERATION, BROWSER_SERVICE_FIND_OPERATION, BROWSER_SERVICE_WAIT_OPERATION,
};
use crate::ContractValidationError;

const MAX_WAIT_MS: u32 = 120_000;
const MAX_FIND_MATCHES: u16 = 128;
const MAX_FIND_TEXT_BYTES: usize = 4_096;
const MAX_INPUT_TEXT_BYTES: usize = 16_384;
const MAX_SELECT_VALUE_BYTES: usize = 2_048;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum BrowserServiceWaitCondition {
    PageReady,
    NetworkQuiet,
    DocumentChanged,
    TextPresent { text: String },
    ElementVisible { element: BrowserServiceElementRef },
}

impl BrowserServiceWaitCondition {
    fn validate_for(&self, page: &BrowserServicePageRef) -> Result<(), ContractValidationError> {
        match self {
            Self::PageReady | Self::NetworkQuiet | Self::DocumentChanged => Ok(()),
            Self::TextPresent { text } => {
                validate_bounded_visible_text("condition.text", text, MAX_FIND_TEXT_BYTES, false)
            }
            Self::ElementVisible { element } => {
                element.validate()?;
                if &element.page != page {
                    return Err(ContractValidationError::new(
                        "condition.element",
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
pub struct BrowserServiceWaitRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub page: BrowserServicePageRef,
    pub condition: BrowserServiceWaitCondition,
    pub timeout_ms: u32,
}

impl BrowserServiceCommandPayload for BrowserServiceWaitRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_WAIT_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = false;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.page.validate()?;
        self.condition.validate_for(&self.page)?;
        validate_positive_u32("timeout_ms", self.timeout_ms, MAX_WAIT_MS)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceWaitResult {
    pub context: BrowserServiceResultContext,
    pub condition_met: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<BrowserServicePageSnapshot>,
}

impl BrowserServiceCommandResult<BrowserServiceWaitRequest> for BrowserServiceWaitResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceWaitRequest,
    ) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        ensure_no_artifacts(&self.context)?;
        match (
            self.context.disposition,
            self.condition_met,
            self.page.as_ref(),
        ) {
            (BrowserServiceDisposition::Succeeded, true, Some(page)) => {
                page.validate()?;
                if page.page != request.page || !page.ready {
                    return Err(ContractValidationError::new(
                        "page",
                        "must be the ready requested page",
                    ));
                }
                Ok(())
            }
            (BrowserServiceDisposition::Succeeded, _, _) => Err(ContractValidationError::new(
                "condition_met",
                "must be true with a page for success",
            )),
            (_, false, None) => Ok(()),
            _ => Err(ContractValidationError::new(
                "condition_met",
                "must be false without a page for a non-success outcome",
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceFindQuery {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic_role: Option<String>,
    pub exact: bool,
}

impl BrowserServiceFindQuery {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_bounded_visible_text("query.text", &self.text, MAX_FIND_TEXT_BYTES, false)?;
        if let Some(role) = &self.semantic_role {
            validate_token("query.semantic_role", role)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceFindRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub page: BrowserServicePageRef,
    pub query: BrowserServiceFindQuery,
    pub maximum_matches: u16,
}

impl BrowserServiceCommandPayload for BrowserServiceFindRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_FIND_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = false;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.page.validate()?;
        self.query.validate()?;
        if self.maximum_matches == 0 || self.maximum_matches > MAX_FIND_MATCHES {
            return Err(ContractValidationError::new(
                "maximum_matches",
                "must be within the supported range",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceFindResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<BrowserServicePageSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<BrowserServiceElementRef>,
}

impl BrowserServiceCommandResult<BrowserServiceFindRequest> for BrowserServiceFindResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceFindRequest,
    ) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        ensure_no_artifacts(&self.context)?;
        match (self.context.disposition, self.page.as_ref()) {
            (BrowserServiceDisposition::Succeeded, Some(page)) => {
                page.validate()?;
                if page.page != request.page || !page.ready {
                    return Err(ContractValidationError::new(
                        "page",
                        "must be the ready requested page",
                    ));
                }
                if self.matches.len() > request.maximum_matches as usize {
                    return Err(ContractValidationError::new(
                        "matches",
                        "exceeds the requested maximum",
                    ));
                }
                for element in &self.matches {
                    element.validate_for(&request.page, page.document_generation)?;
                }
                Ok(())
            }
            (BrowserServiceDisposition::Succeeded, None) => Err(ContractValidationError::new(
                "page",
                "is required for success",
            )),
            (_, None) if self.matches.is_empty() => Ok(()),
            _ => Err(ContractValidationError::new(
                "matches",
                "must be empty without a successful page",
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServiceKey {
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum BrowserServiceAction {
    Click {
        element: BrowserServiceElementRef,
    },
    Type {
        element: BrowserServiceElementRef,
        text: String,
        replace_existing: bool,
    },
    /// Screenshot-local fallback for pages whose semantic element projection
    /// is insufficient. This is not a global desktop coordinate and does not
    /// claim trusted-user-input (`isTrusted`) or anti-bot bypass semantics.
    ClickPoint {
        anchor: BrowserServiceVisualAnchor,
        x_px: u32,
        y_px: u32,
    },
    /// Focuses the screenshot-local point and enters bounded text. The host
    /// must verify the canonical capture before dispatching any input.
    TypeAtPoint {
        anchor: BrowserServiceVisualAnchor,
        x_px: u32,
        y_px: u32,
        text: String,
        replace_existing: bool,
    },
    Select {
        element: BrowserServiceElementRef,
        value: String,
    },
    Scroll {
        delta_x_px: i32,
        delta_y_px: i32,
    },
    Press {
        key: BrowserServiceKey,
    },
    SetZoom {
        zoom_percent: u16,
    },
    SetViewport {
        viewport: BrowserServiceViewport,
    },
}

impl BrowserServiceAction {
    fn validate_for(&self, page: &BrowserServicePageRef) -> Result<(), ContractValidationError> {
        match self {
            Self::Click { element } => validate_element_page(element, page),
            Self::Type { element, text, .. } => {
                validate_element_page(element, page)?;
                validate_bounded_visible_text("action.text", text, MAX_INPUT_TEXT_BYTES, true)
            }
            Self::ClickPoint { anchor, x_px, y_px } => {
                anchor.validate_for(page)?;
                anchor.validate_point(*x_px, *y_px)
            }
            Self::TypeAtPoint {
                anchor,
                x_px,
                y_px,
                text,
                ..
            } => {
                anchor.validate_for(page)?;
                anchor.validate_point(*x_px, *y_px)?;
                validate_bounded_visible_text("action.text", text, MAX_INPUT_TEXT_BYTES, true)
            }
            Self::Select { element, value } => {
                validate_element_page(element, page)?;
                validate_bounded_visible_text("action.value", value, MAX_SELECT_VALUE_BYTES, false)
            }
            Self::Scroll {
                delta_x_px,
                delta_y_px,
            } => {
                if *delta_x_px == 0 && *delta_y_px == 0 {
                    return Err(ContractValidationError::new(
                        "action.scroll",
                        "must move at least one axis",
                    ));
                }
                validate_scroll_delta("action.delta_x_px", *delta_x_px)?;
                validate_scroll_delta("action.delta_y_px", *delta_y_px)
            }
            Self::Press { .. } => Ok(()),
            Self::SetZoom { zoom_percent } => validate_zoom_percent(*zoom_percent),
            Self::SetViewport { viewport } => viewport.validate(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceActRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub page: BrowserServicePageRef,
    pub action: BrowserServiceAction,
}

impl BrowserServiceCommandPayload for BrowserServiceActRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_ACT_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.page.validate()?;
        self.action.validate_for(&self.page)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceActResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<BrowserServicePageSnapshot>,
}

impl BrowserServiceCommandResult<BrowserServiceActRequest> for BrowserServiceActResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceActRequest,
    ) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        ensure_no_artifacts(&self.context)?;
        match (self.context.disposition, self.page.as_ref()) {
            (BrowserServiceDisposition::Succeeded, Some(page)) => {
                page.validate()?;
                if page.page != request.page
                    || matches!(
                        page.load_state,
                        BrowserServicePageLoadState::Closing | BrowserServicePageLoadState::Closed
                    )
                {
                    return Err(ContractValidationError::new(
                        "page",
                        "must be the live requested page",
                    ));
                }
                Ok(())
            }
            (BrowserServiceDisposition::Succeeded, None) => Err(ContractValidationError::new(
                "page",
                "is required for success",
            )),
            (_, None) => Ok(()),
            _ => Err(ContractValidationError::new(
                "page",
                "must be absent for a non-success outcome",
            )),
        }
    }
}

fn validate_element_page(
    element: &BrowserServiceElementRef,
    page: &BrowserServicePageRef,
) -> Result<(), ContractValidationError> {
    element.validate()?;
    if &element.page != page {
        return Err(ContractValidationError::new(
            "action.element",
            "must belong to the requested page",
        ));
    }
    Ok(())
}

fn validate_token(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
    {
        return Err(ContractValidationError::new(
            field,
            "must be a bounded lowercase token",
        ));
    }
    Ok(())
}

fn ensure_no_artifacts(
    context: &BrowserServiceResultContext,
) -> Result<(), ContractValidationError> {
    if !context.artifact_refs.is_empty() {
        return Err(ContractValidationError::new(
            "artifact_refs",
            "must be empty for this result",
        ));
    }
    Ok(())
}
