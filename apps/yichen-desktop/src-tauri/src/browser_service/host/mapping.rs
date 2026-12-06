use sha2::{Digest, Sha256};
use tauri::Url;
use yichen_contracts::{
    BrowserServiceAccessSnapshot, BrowserServiceAcquireResult, BrowserServiceActResult,
    BrowserServiceArtifactProvenance, BrowserServiceArtifactRef, BrowserServiceAuthenticationState,
    BrowserServiceCancelResult, BrowserServiceCaptureResult, BrowserServiceCloseResult,
    BrowserServiceCommandPayload, BrowserServiceCommandResult, BrowserServiceContentDigest,
    BrowserServiceDisposition, BrowserServiceDomSourceFragmentResult, BrowserServiceElementId,
    BrowserServiceElementRef, BrowserServiceExtractResult, BrowserServiceFindResult,
    BrowserServiceGeneration, BrowserServiceHttpUrl, BrowserServiceNavigateResult,
    BrowserServiceObserveResult, BrowserServiceOpenResult, BrowserServicePageLoadState,
    BrowserServicePageSnapshot, BrowserServiceReceiptRef, BrowserServiceReconcileResult,
    BrowserServiceRefreshResult, BrowserServiceReleaseResult, BrowserServiceResultContext,
    BrowserServiceSitePolicyState, BrowserServiceStatusResult, BrowserServiceViewport,
    BrowserServiceVisualState, BrowserServiceWaitResult, CommandEnvelope, CommandResponseEnvelope,
    ErrorCategory, ErrorEnvelope, ErrorSeverity, IdempotencyResult, IdempotencyResultOrigin,
    Retryability, validate_browser_service_response,
};

use super::HostAccessFailure;
use crate::browser_service::backend::{BackendPageMeta, BrowserBackendError};
use crate::browser_service::navigation::{NavigationError, ReadyPage};
use crate::browser_service::network::BrowserNetworkError;
use crate::browser_service::sessions::SessionError;
use crate::browser_service::settings::{
    BrowserSiteDecision, BrowserSitePolicy, BrowserSitePolicySnapshot,
};
use crate::ipc;

pub(super) trait HostResult {
    fn context(&self) -> &BrowserServiceResultContext;
}

pub(super) trait EmptyHostResult: HostResult + Sized {
    fn empty(context: BrowserServiceResultContext) -> Self;
}

macro_rules! simple_empty_result {
    ($type:ty, $($field:ident : $value:expr),* $(,)?) => {
        impl HostResult for $type {
            fn context(&self) -> &BrowserServiceResultContext { &self.context }
        }
        impl EmptyHostResult for $type {
            fn empty(context: BrowserServiceResultContext) -> Self {
                Self { context, $($field: $value),* }
            }
        }
    };
}

simple_empty_result!(BrowserServiceAcquireResult, lease: None);
simple_empty_result!(BrowserServiceOpenResult, page: None);
simple_empty_result!(BrowserServiceCloseResult, page: None);
simple_empty_result!(BrowserServiceNavigateResult, page: None);
simple_empty_result!(BrowserServiceRefreshResult, page: None);
simple_empty_result!(BrowserServiceReleaseResult, cleanup: None);
simple_empty_result!(BrowserServiceWaitResult, condition_met: false, page: None);
simple_empty_result!(BrowserServiceObserveResult, observation: None);
simple_empty_result!(BrowserServiceFindResult, page: None, matches: Vec::new());
simple_empty_result!(BrowserServiceActResult, page: None);
simple_empty_result!(BrowserServiceCaptureResult, page: None, visual_state: None, image_size: None, artifact: None);
simple_empty_result!(
    BrowserServiceDomSourceFragmentResult,
    page: None,
    artifact: None,
    fragment: None,
    offset_bytes: 0,
    returned_bytes: 0,
    total_bytes: 0,
    complete: false,
);
simple_empty_result!(BrowserServiceExtractResult, page: None, artifact: None, checkpoint: None);
simple_empty_result!(BrowserServiceStatusResult, lease: None, operations: Vec::new());
simple_empty_result!(BrowserServiceReconcileResult, operation: None);
simple_empty_result!(BrowserServiceCancelResult, operation: None);

pub(super) fn empty_result<R: EmptyHostResult>(
    disposition: BrowserServiceDisposition,
    receipt_ref: BrowserServiceReceiptRef,
) -> R {
    R::empty(result_context(disposition, receipt_ref, Vec::new()))
}

pub(super) fn result_context(
    disposition: BrowserServiceDisposition,
    receipt_ref: BrowserServiceReceiptRef,
    artifact_refs: Vec<BrowserServiceArtifactRef>,
) -> BrowserServiceResultContext {
    BrowserServiceResultContext {
        schema_version: yichen_contracts::BROWSER_SERVICE_SCHEMA_VERSION,
        disposition,
        outcome_known: disposition != BrowserServiceDisposition::OutcomeUnknown,
        receipt_ref: Some(receipt_ref),
        artifact_refs,
    }
}

pub(super) fn new_receipt_ref() -> Result<BrowserServiceReceiptRef, &'static str> {
    BrowserServiceReceiptRef::new(format!(
        "browser-receipt-{}",
        ipc::random_hex(16).map_err(|_| "browser_service.receipt_unavailable")?
    ))
    .map_err(|_| "browser_service.receipt_unavailable")
}

pub(super) fn access_disposition(failure: HostAccessFailure) -> BrowserServiceDisposition {
    match failure {
        HostAccessFailure::AuthenticationRequired => {
            BrowserServiceDisposition::AuthenticationRequired
        }
        HostAccessFailure::UserAuthorizationRequired => {
            BrowserServiceDisposition::UserAuthorizationRequired
        }
        HostAccessFailure::BackendUnavailable => BrowserServiceDisposition::BackendUnavailable,
    }
}

pub(super) fn policy_disposition(
    decision: BrowserSiteDecision,
) -> Option<BrowserServiceDisposition> {
    match decision {
        BrowserSiteDecision::Allowed => None,
        BrowserSiteDecision::UserActionRequired => {
            Some(BrowserServiceDisposition::UserAuthorizationRequired)
        }
        BrowserSiteDecision::Denied => Some(BrowserServiceDisposition::SitePolicyDenied),
        BrowserSiteDecision::FinancialPolicyDenied => {
            Some(BrowserServiceDisposition::FinancialPolicyDenied)
        }
    }
}

pub(super) fn response<Request, Payload>(
    request: &CommandEnvelope<Request>,
    data: Payload,
    idempotency_origin: Option<IdempotencyResultOrigin>,
) -> Result<CommandResponseEnvelope<Payload>, &'static str>
where
    Request: BrowserServiceCommandPayload,
    Payload: BrowserServiceCommandResult<Request>,
{
    let mut response =
        CommandResponseEnvelope::succeeded(request.trace.clone(), request.command_id.clone(), data)
            .map_err(|_| "browser_service.response_invalid")?;
    match (&request.idempotency, idempotency_origin) {
        (Some(idempotency), Some(origin)) => {
            response = response
                .with_idempotency(
                    IdempotencyResult::new(idempotency.key.clone(), origin)
                        .map_err(|_| "browser_service.response_invalid")?,
                )
                .map_err(|_| "browser_service.response_invalid")?;
        }
        (None, None) => {}
        _ => return Err("browser_service.response_invalid"),
    }
    validate_browser_service_response(request, &response)
        .map_err(|_| "browser_service.response_invalid")?;
    Ok(response)
}

pub(super) fn in_progress_response<Request, Payload>(
    request: &CommandEnvelope<Request>,
) -> Result<CommandResponseEnvelope<Payload>, &'static str>
where
    Request: BrowserServiceCommandPayload,
    Payload: BrowserServiceCommandResult<Request>,
{
    let error = ErrorEnvelope::new(
        "browser_service.operation_in_progress",
        ErrorCategory::Conflict,
        "error.browser_service.operation_in_progress",
        Retryability::AfterCondition,
        ErrorSeverity::Info,
        request.trace.trace_id.clone(),
    )
    .map_err(|_| "browser_service.response_invalid")?;
    let mut response =
        CommandResponseEnvelope::failed(request.trace.clone(), request.command_id.clone(), error)
            .map_err(|_| "browser_service.response_invalid")?;
    let idempotency = request
        .idempotency
        .as_ref()
        .ok_or("browser_service.idempotency_required")?;
    response = response
        .with_idempotency(
            IdempotencyResult::new(idempotency.key.clone(), IdempotencyResultOrigin::Reused)
                .map_err(|_| "browser_service.response_invalid")?,
        )
        .map_err(|_| "browser_service.response_invalid")?;
    validate_browser_service_response(request, &response)
        .map_err(|_| "browser_service.response_invalid")?;
    Ok(response)
}

pub(super) fn previous_attempt_outcome_unknown_response<Request, Payload>(
    request: &CommandEnvelope<Request>,
) -> Result<CommandResponseEnvelope<Payload>, &'static str>
where
    Request: BrowserServiceCommandPayload,
    Payload: BrowserServiceCommandResult<Request>,
{
    let error = ErrorEnvelope::new(
        "browser_service.previous_attempt_outcome_unknown",
        ErrorCategory::Conflict,
        "error.browser_service.previous_attempt_outcome_unknown",
        Retryability::Manual,
        ErrorSeverity::Warning,
        request.trace.trace_id.clone(),
    )
    .map_err(|_| "browser_service.response_invalid")?;
    let mut response =
        CommandResponseEnvelope::failed(request.trace.clone(), request.command_id.clone(), error)
            .map_err(|_| "browser_service.response_invalid")?;
    let idempotency = request
        .idempotency
        .as_ref()
        .ok_or("browser_service.idempotency_required")?;
    response = response
        .with_idempotency(
            IdempotencyResult::new(idempotency.key.clone(), IdempotencyResultOrigin::Reused)
                .map_err(|_| "browser_service.response_invalid")?,
        )
        .map_err(|_| "browser_service.response_invalid")?;
    validate_browser_service_response(request, &response)
        .map_err(|_| "browser_service.response_invalid")?;
    Ok(response)
}

pub(super) fn page_snapshot(
    ready: &ReadyPage,
    policies: &BrowserSitePolicySnapshot,
    now_unix_ms: u64,
) -> Result<BrowserServicePageSnapshot, &'static str> {
    page_snapshot_from_meta(
        &ready.page,
        ready.document_generation,
        &ready.meta,
        policies,
        now_unix_ms,
    )
}

pub(super) fn page_snapshot_from_meta(
    page: &yichen_contracts::BrowserServicePageRef,
    document_generation: u64,
    meta: &BackendPageMeta,
    policies: &BrowserSitePolicySnapshot,
    now_unix_ms: u64,
) -> Result<BrowserServicePageSnapshot, &'static str> {
    let snapshot = BrowserServicePageSnapshot {
        page: page.clone(),
        document_generation: BrowserServiceGeneration::new(document_generation)
            .map_err(|_| "browser_service.page_invalid")?,
        current_url: public_http_url(&meta.url).map_err(|_| "browser_service.page_invalid")?,
        title: meta.title.clone(),
        load_state: if meta.ready {
            BrowserServicePageLoadState::Ready
        } else {
            BrowserServicePageLoadState::Navigating
        },
        ready: meta.ready,
        access: BrowserServiceAccessSnapshot {
            authentication_state: BrowserServiceAuthenticationState::Unknown,
            site_policy_state: site_policy_state(policies.policy_for_url(&meta.url)),
        },
        updated_at_unix_ms: now_unix_ms,
    };
    snapshot
        .validate()
        .map_err(|_| "browser_service.page_invalid")?;
    Ok(snapshot)
}

pub(super) fn element_ref(
    page: &yichen_contracts::BrowserServicePageRef,
    document_generation: u64,
    element_id: String,
    expires_at_unix_ms: u64,
) -> Result<BrowserServiceElementRef, &'static str> {
    let element = BrowserServiceElementRef {
        element_ref: BrowserServiceElementId::new(element_id)
            .map_err(|_| "browser_service.element_invalid")?,
        page: page.clone(),
        document_generation: BrowserServiceGeneration::new(document_generation)
            .map_err(|_| "browser_service.element_invalid")?,
        expires_at_unix_ms,
    };
    element
        .validate()
        .map_err(|_| "browser_service.element_invalid")?;
    Ok(element)
}

pub(super) fn artifact_provenance(
    operation: yichen_contracts::BrowserServiceOperationCorrelationRef,
    page: yichen_contracts::BrowserServicePageRef,
    document_generation: u64,
    meta: &BackendPageMeta,
    produced_at_unix_ms: u64,
) -> Result<BrowserServiceArtifactProvenance, &'static str> {
    let provenance = BrowserServiceArtifactProvenance {
        operation,
        page,
        document_generation: BrowserServiceGeneration::new(document_generation)
            .map_err(|_| "browser_service.artifact_invalid")?,
        final_url: public_http_url(&meta.url).map_err(|_| "browser_service.artifact_invalid")?,
        document_digest: BrowserServiceContentDigest::new(format!(
            "{:x}",
            Sha256::digest(meta.document_token.as_bytes())
        ))
        .map_err(|_| "browser_service.artifact_invalid")?,
        produced_at_unix_ms,
    };
    provenance
        .validate()
        .map_err(|_| "browser_service.artifact_invalid")?;
    Ok(provenance)
}

/// Projects a private navigation URL into the caller-visible form permitted by
/// the BrowserService contract. Query and fragment data can contain session or
/// authorization material and must never reach result or artifact DTOs.
pub(super) fn public_http_url(value: &str) -> Result<BrowserServiceHttpUrl, &'static str> {
    let mut parsed = Url::parse(value).map_err(|_| "browser_service.url_projection_invalid")?;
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
        return Err("browser_service.url_projection_invalid");
    }
    parsed.set_query(None);
    parsed.set_fragment(None);
    BrowserServiceHttpUrl::new(parsed.to_string())
        .map_err(|_| "browser_service.url_projection_invalid")
}

pub(super) fn visual_state(meta: &BackendPageMeta, zoom_percent: u16) -> BrowserServiceVisualState {
    BrowserServiceVisualState {
        viewport: BrowserServiceViewport {
            width_px: meta.viewport_width_px,
            height_px: meta.viewport_height_px,
        },
        device_scale_milli: meta.device_scale_milli,
        zoom_percent,
        scroll_x_px: meta.scroll_x_px,
        scroll_y_px: meta.scroll_y_px,
    }
}

pub(super) fn navigation_disposition(error: &NavigationError) -> BrowserServiceDisposition {
    match error {
        NavigationError::Session(error) => session_disposition(*error),
        NavigationError::Backend(error) => backend_disposition(error),
        NavigationError::Network(BrowserNetworkError::FinancialPolicyDenied) => {
            BrowserServiceDisposition::FinancialPolicyDenied
        }
        NavigationError::Network(_) => BrowserServiceDisposition::NetworkPolicyDenied,
        NavigationError::SitePolicy(decision) => policy_disposition(*decision)
            .unwrap_or(BrowserServiceDisposition::BackendUnavailable),
        NavigationError::TimedOut => BrowserServiceDisposition::TimedOut,
        NavigationError::Cancelled => BrowserServiceDisposition::Cancelled,
        NavigationError::CleanupRequired | NavigationError::OutcomeUnknown => {
            BrowserServiceDisposition::OutcomeUnknown
        }
        NavigationError::InvalidInput => BrowserServiceDisposition::Failed,
        NavigationError::Browser(_) => BrowserServiceDisposition::BackendUnavailable,
    }
}

pub(super) fn backend_disposition(error: &BrowserBackendError) -> BrowserServiceDisposition {
    match error {
        BrowserBackendError::DispatchBlocked(disposition) => *disposition,
        BrowserBackendError::EffectUnconfirmed => BrowserServiceDisposition::OutcomeUnknown,
        BrowserBackendError::StaleDocument => BrowserServiceDisposition::StaleGeneration,
        BrowserBackendError::FinancialPolicyDenied => {
            BrowserServiceDisposition::FinancialPolicyDenied
        }
        BrowserBackendError::ScriptRejected(message)
            if message == "financial_destination_denied" =>
        {
            BrowserServiceDisposition::FinancialPolicyDenied
        }
        BrowserBackendError::EvaluationTimeout | BrowserBackendError::CaptureTimeout => {
            BrowserServiceDisposition::TimedOut
        }
        BrowserBackendError::InvalidInput
        | BrowserBackendError::EvaluationResultInvalid
        | BrowserBackendError::ScriptRejected(_)
        | BrowserBackendError::CaptureTooLarge => BrowserServiceDisposition::Failed,
        _ => BrowserServiceDisposition::BackendUnavailable,
    }
}

pub(super) fn action_backend_disposition(error: &BrowserBackendError) -> BrowserServiceDisposition {
    match error {
        BrowserBackendError::EvaluationTimeout
        | BrowserBackendError::EvaluationResultUnavailable
        | BrowserBackendError::EvaluationResultInvalid
        | BrowserBackendError::ViewportUpdateFailed
        | BrowserBackendError::ZoomUpdateFailed => BrowserServiceDisposition::OutcomeUnknown,
        BrowserBackendError::ScriptRejected(message) if message == "script_failed" => {
            BrowserServiceDisposition::OutcomeUnknown
        }
        BrowserBackendError::ScriptRejected(message) if message == "stale_element" => {
            BrowserServiceDisposition::StaleGeneration
        }
        _ => backend_disposition(error),
    }
}

pub(super) fn session_disposition(error: SessionError) -> BrowserServiceDisposition {
    match error {
        SessionError::LeaseExpired
        | SessionError::LeaseUnavailable
        | SessionError::LeaseClosing => BrowserServiceDisposition::LeaseExpired,
        SessionError::PageUnavailable => BrowserServiceDisposition::StaleGeneration,
        SessionError::InvalidInput | SessionError::GenerationExhausted => {
            BrowserServiceDisposition::Failed
        }
        _ => BrowserServiceDisposition::BackendUnavailable,
    }
}

fn site_policy_state(policy: BrowserSitePolicy) -> BrowserServiceSitePolicyState {
    match policy {
        BrowserSitePolicy::Allowed => BrowserServiceSitePolicyState::Allowed,
        BrowserSitePolicy::ObserveOnly => BrowserServiceSitePolicyState::ObserveOnly,
        BrowserSitePolicy::UserActionRequired => BrowserServiceSitePolicyState::UserActionRequired,
        BrowserSitePolicy::Denied => BrowserServiceSitePolicyState::Denied,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caller_visible_urls_remove_query_and_fragment_secrets() {
        let projected = public_http_url(
            "https://example.com/oauth/callback?code=secret&state=opaque#access-token",
        )
        .expect("projected URL");
        assert_eq!(projected.as_str(), "https://example.com/oauth/callback");
    }

    #[test]
    fn caller_visible_urls_reject_credentials_and_non_http_schemes() {
        for value in [
            "https://user:secret@example.com/private",
            "https://@example.com/private",
            "file:///C:/private.txt",
            "javascript:alert(1)",
        ] {
            assert_eq!(
                public_http_url(value),
                Err("browser_service.url_projection_invalid")
            );
        }
    }
}
