use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use url::Url;

use super::artifacts::{BrowserServiceArtifactKind, BrowserServiceArtifactReceipt};
use super::identity::{
    BrowserServiceElementRef, BrowserServiceGeneration, BrowserServiceLeaseRef,
    BrowserServicePageRef,
};
use super::lifecycle::BrowserServiceAccessSnapshot;
use super::port::{
    BrowserServiceCommandPayload, BrowserServiceCommandResult, BrowserServiceRequestContext,
    BrowserServiceResultContext,
};
use super::validation::{validate_bounded_visible_text, validate_unix_ms};
use super::{
    BROWSER_SERVICE_CLOSE_OPERATION, BROWSER_SERVICE_DOM_SOURCE_FRAGMENT_OPERATION,
    BROWSER_SERVICE_NAVIGATE_OPERATION, BROWSER_SERVICE_OBSERVE_OPERATION,
    BROWSER_SERVICE_OPEN_OPERATION, BROWSER_SERVICE_REFRESH_OPERATION,
};
use crate::ContractValidationError;

const MAX_HTTP_URL_BYTES: usize = 8_192;
const MAX_PAGE_TITLE_BYTES: usize = 1_024;
const MAX_OBSERVATION_SUMMARY_BYTES: usize = 8_192;
const MAX_SEMANTIC_NODES: usize = 128;
const MAX_NODE_TEXT_BYTES: usize = 1_024;
const MAX_NODE_STATES: usize = 32;
const MAX_OBSERVATION_INLINE_BYTES: usize = 65_536;
pub const MAX_BROWSER_SERVICE_DOM_SOURCE_BYTES: u32 = 65_536;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(transparent)]
pub struct BrowserServiceHttpUrl(String);

impl BrowserServiceHttpUrl {
    pub fn new(value: impl Into<String>) -> Result<Self, ContractValidationError> {
        let value = value.into();
        validate_http_url(&value)?;
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_http_url(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServiceObservationKind {
    VisibleText,
    SemanticOutline,
    DocumentOutline,
    Combined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServiceObservationSourceKind {
    BrowserPage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServiceAuthenticationState {
    Authenticated,
    Anonymous,
    UserActionRequired,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServicePageLoadState {
    Created,
    Navigating,
    DocumentReady,
    Ready,
    Failed,
    Closing,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceOpenRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub destination: BrowserServiceHttpUrl,
}

impl BrowserServiceCommandPayload for BrowserServiceOpenRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_OPEN_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.destination.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceNavigateRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub page: BrowserServicePageRef,
    pub destination: BrowserServiceHttpUrl,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceRefreshRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub page: BrowserServicePageRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceCloseRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub page: BrowserServicePageRef,
}

impl BrowserServiceCommandPayload for BrowserServiceCloseRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_CLOSE_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.page.validate()
    }
}

/// Reads a bounded slice of the host-sanitized current DOM serialization.
///
/// This operation does not return the original HTTP response body. The host
/// removes executable script content, form secrets, and other private values
/// before committing the canonical `DomSource` artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceDomSourceFragmentRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub page: BrowserServicePageRef,
    pub offset_bytes: u32,
    pub max_bytes: u32,
}

impl BrowserServiceCommandPayload for BrowserServiceDomSourceFragmentRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_DOM_SOURCE_FRAGMENT_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.page.validate()?;
        if self.max_bytes == 0
            || self.max_bytes > MAX_BROWSER_SERVICE_DOM_SOURCE_BYTES
            || self
                .offset_bytes
                .checked_add(self.max_bytes)
                .is_none_or(|end| end > MAX_BROWSER_SERVICE_DOM_SOURCE_BYTES)
        {
            return Err(ContractValidationError::new(
                "source_fragment",
                "offset and maximum must select a positive slice within 64 KiB",
            ));
        }
        Ok(())
    }
}

impl BrowserServiceCommandPayload for BrowserServiceRefreshRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_REFRESH_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.page.validate()
    }
}

impl BrowserServiceCommandPayload for BrowserServiceNavigateRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_NAVIGATE_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.page.validate()?;
        self.destination.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceObserveRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub page: BrowserServicePageRef,
    pub observation: BrowserServiceObservationKind,
}

impl BrowserServiceCommandPayload for BrowserServiceObserveRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_OBSERVE_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.page.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServicePageSnapshot {
    pub page: BrowserServicePageRef,
    pub document_generation: BrowserServiceGeneration,
    pub current_url: BrowserServiceHttpUrl,
    pub title: String,
    pub load_state: BrowserServicePageLoadState,
    pub ready: bool,
    pub access: BrowserServiceAccessSnapshot,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceCloseResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<BrowserServicePageSnapshot>,
}

impl BrowserServiceCommandResult<BrowserServiceCloseRequest> for BrowserServiceCloseResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceCloseRequest,
    ) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        if !self.context.artifact_refs.is_empty() {
            return Err(ContractValidationError::new(
                "artifact_refs",
                "must be empty for a close result",
            ));
        }
        match (self.context.disposition, self.page.as_ref()) {
            (super::BrowserServiceDisposition::Succeeded, Some(page)) => {
                page.validate()?;
                if page.page != request.page
                    || page.load_state != BrowserServicePageLoadState::Closed
                    || page.ready
                {
                    return Err(ContractValidationError::new(
                        "page",
                        "must be the closed requested page",
                    ));
                }
                Ok(())
            }
            (super::BrowserServiceDisposition::Succeeded, None) => Err(
                ContractValidationError::new("page", "is required for a successful close"),
            ),
            (_, None) => Ok(()),
            _ => Err(ContractValidationError::new(
                "page",
                "must be absent for a non-success close outcome",
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceDomSourceFragmentResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<BrowserServicePageSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<BrowserServiceArtifactReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fragment: Option<String>,
    pub offset_bytes: u32,
    pub returned_bytes: u32,
    pub total_bytes: u32,
    pub complete: bool,
}

impl BrowserServiceCommandResult<BrowserServiceDomSourceFragmentRequest>
    for BrowserServiceDomSourceFragmentResult
{
    fn validate_for_request(
        &self,
        request: &BrowserServiceDomSourceFragmentRequest,
    ) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        match (
            self.context.disposition,
            self.page.as_ref(),
            self.artifact.as_ref(),
            self.fragment.as_ref(),
        ) {
            (
                super::BrowserServiceDisposition::Succeeded,
                Some(page),
                Some(artifact),
                Some(fragment),
            ) => {
                if self.offset_bytes != request.offset_bytes {
                    return Err(ContractValidationError::new(
                        "offset_bytes",
                        "must match the requested source offset",
                    ));
                }
                page.validate()?;
                if page.page != request.page || !page.ready {
                    return Err(ContractValidationError::new(
                        "page",
                        "must be the ready requested page",
                    ));
                }
                artifact.validate_for(
                    BrowserServiceArtifactKind::DomSource,
                    &page.page,
                    page.document_generation,
                    &request.context.caller.correlation_ref,
                )?;
                if artifact.provenance.final_url != page.current_url
                    || artifact.byte_length != u64::from(self.total_bytes)
                    || self.total_bytes == 0
                    || self.total_bytes > MAX_BROWSER_SERVICE_DOM_SOURCE_BYTES
                    || self.returned_bytes != fragment.len() as u32
                    || self.returned_bytes > request.max_bytes
                {
                    return Err(ContractValidationError::new(
                        "source_fragment",
                        "must match the canonical bounded DOM source artifact",
                    ));
                }
                let end = self
                    .offset_bytes
                    .checked_add(self.returned_bytes)
                    .ok_or_else(|| {
                        ContractValidationError::new(
                            "source_fragment",
                            "byte range must not overflow",
                        )
                    })?;
                if end > self.total_bytes || self.complete != (end == self.total_bytes) {
                    return Err(ContractValidationError::new(
                        "complete",
                        "must agree with the returned byte range",
                    ));
                }
                if self.context.artifact_refs.as_slice()
                    != std::slice::from_ref(&artifact.artifact_ref)
                {
                    return Err(ContractValidationError::new(
                        "artifact_refs",
                        "must bind the canonical DOM source artifact",
                    ));
                }
                Ok(())
            }
            (super::BrowserServiceDisposition::Succeeded, _, _, _) => {
                Err(ContractValidationError::new(
                    "source_fragment",
                    "page, artifact, and fragment are required for success",
                ))
            }
            (_, None, None, None)
                if self.offset_bytes == 0
                    && self.returned_bytes == 0
                    && self.total_bytes == 0
                    && !self.complete
                    && self.context.artifact_refs.is_empty() =>
            {
                Ok(())
            }
            _ => Err(ContractValidationError::new(
                "source_fragment",
                "must be empty for a non-success outcome",
            )),
        }
    }
}

impl BrowserServicePageSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.page.validate()?;
        self.document_generation.validate()?;
        self.current_url.validate()?;
        validate_bounded_visible_text("title", &self.title, MAX_PAGE_TITLE_BYTES, true)?;
        if self.ready != (self.load_state == BrowserServicePageLoadState::Ready) {
            return Err(ContractValidationError::new(
                "ready",
                "must agree with the page load state",
            ));
        }
        validate_unix_ms("updated_at_unix_ms", self.updated_at_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceSemanticNodeProjection {
    pub role: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<BrowserServiceElementRef>,
}

impl BrowserServiceSemanticNodeProjection {
    fn validate_for(
        &self,
        page: &BrowserServicePageRef,
        document_generation: BrowserServiceGeneration,
    ) -> Result<(), ContractValidationError> {
        validate_projection_token("node.role", &self.role)?;
        validate_bounded_visible_text("node.label", &self.label, MAX_NODE_TEXT_BYTES, true)?;
        if let Some(value) = &self.value {
            validate_bounded_visible_text("node.value", value, MAX_NODE_TEXT_BYTES, true)?;
        }
        if self.states.len() > MAX_NODE_STATES {
            return Err(ContractValidationError::new(
                "node.states",
                "has too many entries",
            ));
        }
        let mut states = BTreeSet::new();
        for state in &self.states {
            validate_projection_token("node.state", state)?;
            if !states.insert(state) {
                return Err(ContractValidationError::new(
                    "node.states",
                    "contains duplicates",
                ));
            }
        }
        if let Some(element) = &self.element {
            element.validate_for(page, document_generation)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceObservationSnapshot {
    pub source_kind: BrowserServiceObservationSourceKind,
    pub observation_kind: BrowserServiceObservationKind,
    pub artifact: BrowserServiceArtifactReceipt,
    pub summary: String,
    pub nodes: Vec<BrowserServiceSemanticNodeProjection>,
}

impl BrowserServiceObservationSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.artifact.validate()?;
        if self.artifact.kind != BrowserServiceArtifactKind::Observation {
            return Err(ContractValidationError::new(
                "artifact.kind",
                "must identify an observation artifact",
            ));
        }
        validate_bounded_visible_text(
            "summary",
            &self.summary,
            MAX_OBSERVATION_SUMMARY_BYTES,
            true,
        )?;
        if self.nodes.len() > MAX_SEMANTIC_NODES {
            return Err(ContractValidationError::new(
                "nodes",
                "has too many entries",
            ));
        }
        for node in &self.nodes {
            node.validate_for(
                &self.artifact.provenance.page,
                self.artifact.provenance.document_generation,
            )?;
        }
        if observation_inline_bytes(&self.summary, &self.nodes) > MAX_OBSERVATION_INLINE_BYTES {
            return Err(ContractValidationError::new(
                "observation",
                "inline projection exceeds the aggregate byte limit",
            ));
        }
        Ok(())
    }

    /// Validates DTO-level request binding only. The formal host must also
    /// resolve the canonical artifact and verify its digest, page/document,
    /// operation correlation, and durable commit before returning the result.
    pub fn validate_for_request(
        &self,
        request: &BrowserServiceObserveRequest,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if self.artifact.provenance.page != request.page
            || self.artifact.provenance.operation != request.context.caller.correlation_ref
            || self.observation_kind != request.observation
        {
            return Err(ContractValidationError::new(
                "observation",
                "must match the exact requested page and observation kind",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceOpenResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<BrowserServicePageSnapshot>,
}

impl BrowserServiceOpenResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_page_result(&self.context, self.page.as_ref())
    }
}

impl BrowserServiceCommandResult<BrowserServiceOpenRequest> for BrowserServiceOpenResult {
    fn validate_for_request(
        &self,
        _request: &BrowserServiceOpenRequest,
    ) -> Result<(), ContractValidationError> {
        self.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceNavigateResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<BrowserServicePageSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceRefreshResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<BrowserServicePageSnapshot>,
}

impl BrowserServiceRefreshResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_page_result(&self.context, self.page.as_ref())
    }
}

impl BrowserServiceCommandResult<BrowserServiceRefreshRequest> for BrowserServiceRefreshResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceRefreshRequest,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if self
            .page
            .as_ref()
            .is_some_and(|snapshot| snapshot.page != request.page)
        {
            return Err(ContractValidationError::new(
                "page",
                "must match the BrowserService refresh request",
            ));
        }
        Ok(())
    }
}

impl BrowserServiceNavigateResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_page_result(&self.context, self.page.as_ref())
    }
}

impl BrowserServiceCommandResult<BrowserServiceNavigateRequest> for BrowserServiceNavigateResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceNavigateRequest,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if self
            .page
            .as_ref()
            .is_some_and(|snapshot| snapshot.page != request.page)
        {
            return Err(ContractValidationError::new(
                "page",
                "must match the BrowserService navigate request",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceObserveResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation: Option<BrowserServiceObservationSnapshot>,
}

impl BrowserServiceObserveResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        match (self.context.disposition, self.observation.as_ref()) {
            (super::BrowserServiceDisposition::Succeeded, Some(observation)) => {
                observation.validate()?;
                if self.context.artifact_refs.as_slice()
                    != std::slice::from_ref(&observation.artifact.artifact_ref)
                {
                    return Err(ContractValidationError::new(
                        "artifact_refs",
                        "must bind the canonical observation artifact",
                    ));
                }
                Ok(())
            }
            (super::BrowserServiceDisposition::Succeeded, None) => Err(
                ContractValidationError::new("observation", "is required for success"),
            ),
            (_, None) if self.context.artifact_refs.is_empty() => Ok(()),
            _ => Err(ContractValidationError::new(
                "observation",
                "must be absent for a non-success outcome",
            )),
        }
    }
}

impl BrowserServiceCommandResult<BrowserServiceObserveRequest> for BrowserServiceObserveResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceObserveRequest,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if let Some(observation) = &self.observation {
            observation.validate_for_request(request)?;
        }
        Ok(())
    }
}

pub(super) fn validate_page_result(
    context: &BrowserServiceResultContext,
    page: Option<&BrowserServicePageSnapshot>,
) -> Result<(), ContractValidationError> {
    context.validate()?;
    if !context.artifact_refs.is_empty() {
        return Err(ContractValidationError::new(
            "artifact_refs",
            "must be empty for a page result",
        ));
    }
    match (context.disposition, page) {
        (super::BrowserServiceDisposition::Succeeded, Some(page)) => {
            page.validate()?;
            if !page.ready {
                return Err(ContractValidationError::new(
                    "page.load_state",
                    "must be ready for a successful page result",
                ));
            }
            Ok(())
        }
        (super::BrowserServiceDisposition::Succeeded, None) => Err(ContractValidationError::new(
            "page",
            "is required for success",
        )),
        (_, None) => Ok(()),
        (_, Some(_)) => Err(ContractValidationError::new(
            "page",
            "must be absent for a non-success outcome",
        )),
    }
}

fn validate_http_url(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > MAX_HTTP_URL_BYTES
        || !value.is_ascii()
        || value
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(ContractValidationError::new(
            "destination",
            "must be bounded visible ASCII",
        ));
    }
    let parsed = Url::parse(value)
        .map_err(|_| ContractValidationError::new("destination", "must be a valid URL"))?;
    let authority = value
        .split_once("://")
        .map(|(_, suffix)| suffix)
        .and_then(|suffix| suffix.split(['/', '?', '#']).next())
        .unwrap_or_default();
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || authority.contains('@')
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(ContractValidationError::new(
            "destination",
            "must be an HTTP URL without credentials",
        ));
    }
    // This proves URL syntax only. The host remains responsible for network
    // policy across resolution, redirects, and address rebinding. Query and
    // fragment data must be redacted from logs and receipt projections.
    Ok(())
}

fn observation_inline_bytes(
    summary: &str,
    nodes: &[BrowserServiceSemanticNodeProjection],
) -> usize {
    let mut total = summary.len();
    for node in nodes {
        total = total.saturating_add(node.role.len());
        total = total.saturating_add(node.label.len());
        total = total.saturating_add(node.value.as_ref().map_or(0, String::len));
        for state in &node.states {
            total = total.saturating_add(state.len());
        }
    }
    total
}

fn validate_projection_token(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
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
