//! Platform-neutral BrowserService transport payloads.
//!
//! The surrounding transport is the canonical [`crate::CommandEnvelope`] and
//! [`crate::CommandResponseEnvelope`]. Caller references in this module are
//! correlation claims only; a service host must authenticate its transport and
//! bind those claims to private authorization before executing an operation.

mod actions;
mod artifacts;
mod capture;
mod control;
mod geometry;
mod identity;
mod lifecycle;
mod page;
mod port;
mod recipes;
mod validation;

pub const BROWSER_SERVICE_SCHEMA_VERSION: u16 = 2;
pub const BROWSER_SERVICE_ACQUIRE_OPERATION: &str = "browser_service.acquire";
pub const BROWSER_SERVICE_ACT_OPERATION: &str = "browser_service.act";
pub const BROWSER_SERVICE_CANCEL_OPERATION: &str = "browser_service.cancel";
pub const BROWSER_SERVICE_CAPTURE_OPERATION: &str = "browser_service.capture";
pub const BROWSER_SERVICE_CLOSE_OPERATION: &str = "browser_service.close";
pub const BROWSER_SERVICE_DOM_SOURCE_FRAGMENT_OPERATION: &str =
    "browser_service.dom_source_fragment";
pub const BROWSER_SERVICE_EXTRACT_OPERATION: &str = "browser_service.extract";
pub const BROWSER_SERVICE_FIND_OPERATION: &str = "browser_service.find";
pub const BROWSER_SERVICE_NAVIGATE_OPERATION: &str = "browser_service.navigate";
pub const BROWSER_SERVICE_OBSERVE_OPERATION: &str = "browser_service.observe";
pub const BROWSER_SERVICE_OPEN_OPERATION: &str = "browser_service.open";
pub const BROWSER_SERVICE_RECONCILE_OPERATION: &str = "browser_service.reconcile";
pub const BROWSER_SERVICE_REFRESH_OPERATION: &str = "browser_service.refresh";
pub const BROWSER_SERVICE_RELEASE_OPERATION: &str = "browser_service.release";
pub const BROWSER_SERVICE_STATUS_OPERATION: &str = "browser_service.status";
pub const BROWSER_SERVICE_WAIT_OPERATION: &str = "browser_service.wait";
pub const BROWSER_SERVICE_LEASE_STATUS_OPERATION: &str = BROWSER_SERVICE_STATUS_OPERATION;

pub const BROWSER_SERVICE_TOOL_PACKAGE_ID: &str = "browser.service";
pub const BROWSER_SERVICE_TOOL_PACKAGE_VERSION: u32 = 2;
// Updated together with tool_packages/browser.service/manifest.json. The
// manifest digest excludes its package_digest field and uses the canonical
// JSON encoding implemented by yichen-llm-toolbox.
pub const BROWSER_SERVICE_TOOL_PACKAGE_DIGEST: &str =
    "04d3f1dfb4e48c86688438229d90d3fcc3751589bee16c5e605d31b9e504c80b";

pub use actions::{
    BrowserServiceActRequest, BrowserServiceActResult, BrowserServiceAction,
    BrowserServiceFindQuery, BrowserServiceFindRequest, BrowserServiceFindResult,
    BrowserServiceKey, BrowserServiceWaitCondition, BrowserServiceWaitRequest,
    BrowserServiceWaitResult,
};
pub use artifacts::{
    BrowserServiceArtifactKind, BrowserServiceArtifactProvenance, BrowserServiceArtifactReceipt,
};
pub use capture::{
    BrowserServiceCaptureArea, BrowserServiceCaptureRequest, BrowserServiceCaptureResult,
};
pub use control::{
    BrowserServiceCancelRequest, BrowserServiceCancelResult, BrowserServiceLeaseStatusRequest,
    BrowserServiceLeaseStatusResult, BrowserServiceOperationSnapshot, BrowserServiceOperationState,
    BrowserServiceReconcileRequest, BrowserServiceReconcileResult, BrowserServiceStatusRequest,
    BrowserServiceStatusResult,
};
pub use geometry::{
    BrowserServicePixelSize, BrowserServiceViewport, BrowserServiceVisualAnchor,
    BrowserServiceVisualState,
};

pub use identity::{
    BrowserServiceArtifactRef, BrowserServiceCallerAuthorityRef, BrowserServiceContentDigest,
    BrowserServiceElementId, BrowserServiceElementRef, BrowserServiceGeneration,
    BrowserServiceLeaseId, BrowserServiceLeaseRef, BrowserServiceOperationCorrelationRef,
    BrowserServicePageId, BrowserServicePageRef, BrowserServiceReceiptRef,
    BrowserServiceRecipeCheckpointRef, BrowserServiceRecipeRef,
};
pub use lifecycle::{
    BrowserServiceAccessSnapshot, BrowserServiceAcquireIntent, BrowserServiceCleanupDisposition,
    BrowserServiceCleanupReceipt, BrowserServiceDisposition, BrowserServiceLeaseSnapshot,
    BrowserServiceReleaseReason, BrowserServiceSitePolicyState,
};
pub use page::{
    BrowserServiceAuthenticationState, BrowserServiceCloseRequest, BrowserServiceCloseResult,
    BrowserServiceDomSourceFragmentRequest, BrowserServiceDomSourceFragmentResult,
    BrowserServiceHttpUrl, BrowserServiceNavigateRequest, BrowserServiceNavigateResult,
    BrowserServiceObservationKind, BrowserServiceObservationSnapshot,
    BrowserServiceObservationSourceKind, BrowserServiceObserveRequest, BrowserServiceObserveResult,
    BrowserServiceOpenRequest, BrowserServiceOpenResult, BrowserServicePageLoadState,
    BrowserServicePageSnapshot, BrowserServiceRefreshRequest, BrowserServiceRefreshResult,
    BrowserServiceSemanticNodeProjection, MAX_BROWSER_SERVICE_DOM_SOURCE_BYTES,
};
pub use port::{
    BrowserServiceAcquireRequest, BrowserServiceAcquireResult, BrowserServiceCommandPayload,
    BrowserServiceCommandResult, BrowserServiceReleaseRequest, BrowserServiceReleaseResult,
    BrowserServiceRequestContext, BrowserServiceResultContext, validate_browser_service_command,
    validate_browser_service_response,
};
pub use recipes::{
    BrowserServiceExtractRequest, BrowserServiceExtractResult, BrowserServiceRecipeCheckpoint,
    BrowserServiceRecipeParameterValue, BrowserServiceRecipeTermination,
};

#[cfg(test)]
mod tests;
