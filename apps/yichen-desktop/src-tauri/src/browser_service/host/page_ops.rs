use std::net::IpAddr;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::AppHandle;
use yichen_contracts::{
    BrowserServiceCloseRequest, BrowserServiceCloseResult, BrowserServiceCommandResult,
    BrowserServiceDisposition, BrowserServiceNavigateRequest, BrowserServiceNavigateResult,
    BrowserServiceOpenRequest, BrowserServiceOpenResult, BrowserServicePageLoadState,
    BrowserServiceRefreshRequest, BrowserServiceRefreshResult, BrowserServiceResultContext,
    BrowserServiceWaitCondition, BrowserServiceWaitRequest, BrowserServiceWaitResult,
    CommandEnvelope, CommandOutcome, CommandResponseEnvelope, ContractValidationError,
    ErrorCategory, ErrorEnvelope, ErrorSeverity, Retryability, SafeValue,
    validate_browser_service_command, validate_browser_service_response,
};

use super::BrowserServiceHost;
use super::mapping::{
    EmptyHostResult, HostResult, backend_disposition, empty_result, navigation_disposition, page_snapshot,
    page_snapshot_from_meta, policy_disposition, result_context, session_disposition,
};
use super::operation::{access_failure, recheck_locked_page, run_idempotent, run_read};
use crate::auth::DesktopIdentityState;
use crate::browser::chat_scoped::CHAT_BROWSER_LIMIT_REACHED;
use crate::browser_service::admission::{
    BrowserServiceCommandSlice, BrowserServiceHostAuthorization,
};
use crate::browser_service::backend::{self, BackendPageMeta};
use crate::browser_service::navigation;
use crate::browser_service::network::{
    BrowserNavigationGrant, BrowserNetworkError, destination_resolution_target,
};
use crate::browser_service::settings::BrowserSiteOperation;
use crate::ipc;
use crate::mode::DesktopModeState;

const READY_TIMEOUT: Duration = Duration::from_secs(30);
const DNS_TIMEOUT: Duration = Duration::from_secs(8);
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(50);

// Only this operation needs the extra rejection reason in its private journal.
// Existing open receipts have the unchanged BrowserServiceOpenResult shape.
#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
enum OpenCompletion {
    Domain(BrowserServiceOpenResult),
    QuotaRejected { quota_rejection: BrowserServiceResultContext },
}

impl HostResult for OpenCompletion {
    fn context(&self) -> &BrowserServiceResultContext {
        match self {
            Self::Domain(result) => &result.context,
            Self::QuotaRejected { quota_rejection } => quota_rejection,
        }
    }
}

impl EmptyHostResult for OpenCompletion {
    fn empty(context: BrowserServiceResultContext) -> Self {
        Self::Domain(BrowserServiceOpenResult::empty(context))
    }
}

impl BrowserServiceCommandResult<BrowserServiceOpenRequest> for OpenCompletion {
    fn validate_for_request(&self, request: &BrowserServiceOpenRequest) -> Result<(), ContractValidationError> {
        match self {
            Self::Domain(result) => result.validate_for_request(request),
            Self::QuotaRejected { quota_rejection } => quota_rejection.validate(),
        }
    }
}

fn open_response(
    command: &CommandEnvelope<BrowserServiceOpenRequest>,
    response: CommandResponseEnvelope<OpenCompletion>,
) -> Result<CommandResponseEnvelope<BrowserServiceOpenResult>, &'static str> {
    let outcome = match response.outcome {
        CommandOutcome::Succeeded { data: OpenCompletion::Domain(data) } => CommandOutcome::Succeeded { data },
        CommandOutcome::Succeeded { data: OpenCompletion::QuotaRejected { quota_rejection } } => {
            if quota_rejection.disposition != BrowserServiceDisposition::Failed
                || !quota_rejection.artifact_refs.is_empty()
            {
                return Err("browser_service.response_invalid");
            }
            let mut error = ErrorEnvelope::new(
                "browser_service.chat_quota_reached", ErrorCategory::Conflict,
                "error.browser_service.chat_quota_reached", Retryability::AfterCondition,
                ErrorSeverity::Info, response.trace.trace_id.clone(),
            ).map_err(|_| "browser_service.response_invalid")?;
            let receipt = quota_rejection.receipt_ref.ok_or("browser_service.response_invalid")?;
            error.safe_params.insert("receipt_ref".into(), SafeValue::String(receipt.as_str().into()));
            CommandOutcome::Failed { error: Box::new(error) }
        }
        CommandOutcome::Failed { error } => CommandOutcome::Failed { error },
    };
    let response = CommandResponseEnvelope {
        protocol_version: response.protocol_version, trace: response.trace,
        command_id: response.command_id, idempotency: response.idempotency, outcome,
    };
    validate_browser_service_response(command, &response)
        .map_err(|_| "browser_service.response_invalid")?;
    Ok(response)
}

impl BrowserServiceHost {
    pub(crate) async fn open(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceOpenRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceOpenResult>, &'static str> {
        validate_browser_service_command(&command)
            .map_err(|_| "browser_service.command_invalid")?;
        let runtime = match self.current_runtime(identity, mode) {
            Ok(runtime) => runtime,
            Err(failure) => return access_failure(&command, failure),
        };
        let caller = runtime
            .admission
            .admit(
                authorization,
                &command.payload.context.caller,
                BrowserServiceCommandSlice::Open,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        #[cfg(all(feature = "browser-service-real-e2e", windows))]
        let fixture_command_id = command.command_id.clone();
        let request = command.payload.clone();
        let open_trace_id = command.trace.trace_id.clone();
        let response = run_idempotent(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                // A request from before the storage rebuild has no live
                // lease, even if the new operation journal has no record of it.
                let now = match ipc::unix_time_ms() {
                    Ok(now) => now,
                    Err(_) => return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt),
                };
                if let Err(error) = runtime.sessions.require_page_open_slot(&caller, &request.lease, now) {
                    return empty_result(session_disposition(error), receipt);
                }
                let policies = match runtime.policies.snapshot() {
                    Ok(policies) => policies,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                if let Some(disposition) = policy_disposition(
                    policies
                        .decision_for_url(request.destination.as_str(), BrowserSiteOperation::Read),
                ) {
                    return empty_result(disposition, receipt);
                }
                let grant = match navigation_grant(
                    request.destination.as_str(),
                    #[cfg(all(feature = "browser-service-real-e2e", windows))]
                    (&caller.claim().subject_ref, &fixture_command_id),
                )
                .await
                {
                    Ok(grant) => grant,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                if let Err(disposition) = caller.check_operation(&cancelled) {
                    return empty_result(disposition, receipt);
                }
                match navigation::open(
                    navigation::NavigationContext::new(
                        app,
                        &runtime.surfaces,
                        &runtime.sessions,
                        &runtime.policies,
                        READY_TIMEOUT,
                        cancelled.as_ref(),
                    )
                    .with_open_trace(&open_trace_id),
                    &caller,
                    &request.lease,
                    request.destination.as_str(),
                    grant,
                )
                .await
                {
                    Ok(ready) => match current_page_snapshot(&runtime.policies, &ready) {
                        Ok(page) => OpenCompletion::Domain(BrowserServiceOpenResult {
                            context: result_context(
                                BrowserServiceDisposition::Succeeded,
                                receipt,
                                Vec::new(),
                            ),
                            page: Some(page),
                        }),
                        Err(_) => empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
                    },
                    Err(navigation::NavigationError::Browser(CHAT_BROWSER_LIMIT_REACHED)) => {
                        OpenCompletion::QuotaRejected {
                            quota_rejection: result_context(BrowserServiceDisposition::Failed, receipt, Vec::new()),
                        }
                    }
                    Err(error) => {
                        if matches!(&error, navigation::NavigationError::CleanupRequired) {
                            // A failed open cleanup may still own an unbound or
                            // session-bound surface. Escalate the lease to its
                            // existing closing state so the runtime maintenance
                            // loop keeps retrying instead of leaving a live page.
                            let _ = runtime.sessions.release(&caller, &request.lease);
                        }
                        empty_result(navigation_disposition(&error), receipt)
                    }
                }
            },
        )
        .await?;
        open_response(&command, response)
    }

    pub(crate) async fn navigate(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceNavigateRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceNavigateResult>, &'static str> {
        validate_browser_service_command(&command)
            .map_err(|_| "browser_service.command_invalid")?;
        let runtime = match self.current_runtime(identity, mode) {
            Ok(runtime) => runtime,
            Err(failure) => return access_failure(&command, failure),
        };
        let caller = runtime
            .admission
            .admit(
                authorization,
                &command.payload.context.caller,
                BrowserServiceCommandSlice::Navigate,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        #[cfg(all(feature = "browser-service-real-e2e", windows))]
        let fixture_command_id = command.command_id.clone();
        let request = command.payload.clone();
        run_idempotent(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                let policies = match runtime.policies.snapshot() {
                    Ok(policies) => policies,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                if let Some(disposition) = policy_disposition(
                    policies
                        .decision_for_url(request.destination.as_str(), BrowserSiteOperation::Read),
                ) {
                    return empty_result(disposition, receipt);
                }
                let grant = match navigation_grant(
                    request.destination.as_str(),
                    #[cfg(all(feature = "browser-service-real-e2e", windows))]
                    (&caller.claim().subject_ref, &fixture_command_id),
                )
                .await
                {
                    Ok(grant) => grant,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                if let Err(disposition) = caller.check_operation(&cancelled) {
                    return empty_result(disposition, receipt);
                }
                match navigation::navigate(
                    navigation::NavigationContext::new(
                        app,
                        &runtime.surfaces,
                        &runtime.sessions,
                        &runtime.policies,
                        READY_TIMEOUT,
                        cancelled.as_ref(),
                    ),
                    &caller,
                    &request.lease,
                    &request.page,
                    request.destination.as_str(),
                    grant,
                )
                .await
                {
                    Ok(ready) => match current_page_snapshot(&runtime.policies, &ready) {
                        Ok(page) => BrowserServiceNavigateResult {
                            context: result_context(
                                BrowserServiceDisposition::Succeeded,
                                receipt,
                                Vec::new(),
                            ),
                            page: Some(page),
                        },
                        Err(_) => empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
                    },
                    Err(error) => empty_result(navigation_disposition(&error), receipt),
                }
            },
        )
        .await
    }

    pub(crate) async fn close(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceCloseRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceCloseResult>, &'static str> {
        validate_browser_service_command(&command)
            .map_err(|_| "browser_service.command_invalid")?;
        let runtime = match self.current_runtime(identity, mode) {
            Ok(runtime) => runtime,
            Err(failure) => return access_failure(&command, failure),
        };
        let caller = runtime
            .admission
            .admit(
                authorization,
                &command.payload.context.caller,
                BrowserServiceCommandSlice::Close,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        let request = command.payload.clone();
        run_idempotent(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                let now = match ipc::unix_time_ms() {
                    Ok(now) => now,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                let page_command =
                    match runtime
                        .sessions
                        .page_command(&caller, &request.lease, &request.page, now)
                    {
                        Ok(command) => command,
                        Err(error) => return empty_result(session_disposition(error), receipt),
                    };
                // Ownership is committed only after the physical surface close.
                // The per-page lock prevents navigation or action from racing it.
                let _page_lock = page_command.command_lock.lock().await;
                // A navigate/refresh may have completed while close waited for
                // the lock. Re-read the canonical session state under that lock
                // so the closed snapshot cannot describe an older document.
                let (current, close_now) = match recheck_locked_page(
                    app, &runtime, &caller, &request.lease, &page_command, &cancelled, None,
                ) {
                    Ok(checked) => checked,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                let Some(current_meta) = current.last_meta.clone() else {
                    return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt);
                };
                let policies = match runtime.policies.snapshot() {
                    Ok(policies) => policies,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                let mut closed_page = match page_snapshot_from_meta(
                    &request.page,
                    current.document_generation,
                    &current_meta,
                    &policies,
                    close_now,
                ) {
                    Ok(page) => page,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                closed_page.load_state = BrowserServicePageLoadState::Closed;
                closed_page.ready = false;
                if closed_page.validate().is_err() {
                    return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt);
                }
                let close_now = match recheck_locked_page(
                    app, &runtime, &caller, &request.lease, &current, &cancelled, None,
                ) {
                    Ok((_, now)) => now,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                if let Err(error) = runtime.sessions.begin_page_close(
                    &caller, &request.lease, &request.page, &current.browser_instance_id, close_now,
                ) {
                    return empty_result(session_disposition(error), receipt);
                }

                if navigation::close_surface_confirmed(
                    app,
                    &runtime.surfaces,
                    &current.browser_instance_id,
                )
                .await
                .is_err()
                {
                    // The original page entry retains its lock, binding and
                    // slot. Maintenance retries this page, not its siblings.
                    return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt);
                }
                if runtime
                    .sessions
                    .remove_page(&caller, &request.lease, &request.page, close_now)
                    .is_err()
                {
                    // A lease expiry/release can race physical confirmation.
                    // Its existing page-closing entry remains the obligation.
                    return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt);
                }
                BrowserServiceCloseResult {
                    context: result_context(
                        BrowserServiceDisposition::Succeeded,
                        receipt,
                        Vec::new(),
                    ),
                    page: Some(closed_page),
                }
            },
        )
        .await
    }

    pub(crate) async fn refresh(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceRefreshRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceRefreshResult>, &'static str> {
        validate_browser_service_command(&command)
            .map_err(|_| "browser_service.command_invalid")?;
        let runtime = match self.current_runtime(identity, mode) {
            Ok(runtime) => runtime,
            Err(failure) => return access_failure(&command, failure),
        };
        let caller = runtime
            .admission
            .admit(
                authorization,
                &command.payload.context.caller,
                BrowserServiceCommandSlice::Refresh,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        let request = command.payload.clone();
        run_idempotent(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                match navigation::refresh(
                    navigation::NavigationContext::new(
                        app,
                        &runtime.surfaces,
                        &runtime.sessions,
                        &runtime.policies,
                        READY_TIMEOUT,
                        cancelled.as_ref(),
                    ),
                    &caller,
                    &request.lease,
                    &request.page,
                )
                .await
                {
                    Ok(ready) => match current_page_snapshot(&runtime.policies, &ready) {
                        Ok(page) => BrowserServiceRefreshResult {
                            context: result_context(
                                BrowserServiceDisposition::Succeeded,
                                receipt,
                                Vec::new(),
                            ),
                            page: Some(page),
                        },
                        Err(_) => empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
                    },
                    Err(error) => empty_result(navigation_disposition(&error), receipt),
                }
            },
        )
        .await
    }

    pub(crate) async fn wait(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceWaitRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceWaitResult>, &'static str> {
        validate_browser_service_command(&command)
            .map_err(|_| "browser_service.command_invalid")?;
        let runtime = match self.current_runtime(identity, mode) {
            Ok(runtime) => runtime,
            Err(failure) => return access_failure(&command, failure),
        };
        let caller = runtime
            .admission
            .admit(
                authorization,
                &command.payload.context.caller,
                BrowserServiceCommandSlice::Wait,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        let request = command.payload.clone();
        run_read(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                if !supported_wait_condition(&request.condition) {
                    return empty_result(BrowserServiceDisposition::AutomationProhibited, receipt);
                }
                let context = navigation::NavigationContext::new(
                    app, &runtime.surfaces, &runtime.sessions, &runtime.policies,
                    READY_TIMEOUT, cancelled.as_ref(),
                );
                let now = match ipc::unix_time_ms() {
                    Ok(now) => now,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                let page_command =
                    match runtime
                        .sessions
                        .page_command(&caller, &request.lease, &request.page, now)
                    {
                        Ok(command) => command,
                        Err(error) => return empty_result(session_disposition(error), receipt),
                    };
                let _page_lock = page_command.command_lock.lock().await;
                if let Err(error) = context.check_live(&caller) {
                    return empty_result(navigation_disposition(&error), receipt);
                }
                let now = match ipc::unix_time_ms() {
                    Ok(now) => now,
                    Err(_) => return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt),
                };
                let current = match runtime.sessions.recheck_page_command(&caller, &request.lease, &page_command, now) {
                    Ok(current) => current,
                    Err(error) => return empty_result(session_disposition(error), receipt),
                };
                let Some(expected) = current.last_meta.as_ref() else {
                    return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt);
                };
                if let BrowserServiceWaitCondition::ElementVisible { element } = &request.condition
                    && (element.document_generation.get() != current.document_generation
                        || element.expires_at_unix_ms < now)
                {
                    return empty_result(BrowserServiceDisposition::StaleGeneration, receipt);
                }
                let deadline = tokio::time::Instant::now()
                    + Duration::from_millis(u64::from(request.timeout_ms));
                loop {
                    if let Err(error) = context.check_live(&caller) {
                        return empty_result(navigation_disposition(&error), receipt);
                    }
                    let now = match ipc::unix_time_ms() {
                        Ok(now) => now,
                        Err(_) => return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt),
                    };
                    if let Err(error) = runtime.sessions.recheck_page_command(&caller, &request.lease, &current, now) {
                        return empty_result(session_disposition(error), receipt);
                    }
                    let policies = match runtime.policies.snapshot() {
                        Ok(policies) => policies,
                        Err(_) => return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt),
                    };
                    if let Some(disposition) = policy_disposition(
                        policies.decision_for_url(&expected.url, BrowserSiteOperation::Read),
                    ) {
                        return empty_result(disposition, receipt);
                    }
                    match wait_probe_before_deadline(
                        deadline,
                        evaluate_wait_condition(
                            app,
                            &runtime.surfaces,
                            &current.browser_instance_id,
                            expected,
                            &request.condition,
                        ),
                    )
                    .await
                    {
                        Ok(Some(meta)) => {
                            if let Err(error) = context.check_live(&caller) {
                                return empty_result(navigation_disposition(&error), receipt);
                            }
                            let policies = match runtime.policies.snapshot() {
                                Ok(policies) => policies,
                                Err(_) => return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt),
                            };
                            if let Some(disposition) = policy_disposition(
                                policies.decision_for_url(&meta.url, BrowserSiteOperation::Read),
                            ) {
                                return empty_result(disposition, receipt);
                            }
                            let commit_now = match ipc::unix_time_ms() {
                                Ok(now) => now,
                                Err(_) => {
                                    return empty_result(
                                        BrowserServiceDisposition::BackendUnavailable,
                                        receipt,
                                    );
                                }
                            };
                            let generation = match runtime.sessions.commit_ready_meta(
                                &caller,
                                &request.lease,
                                &request.page,
                                meta.clone(),
                                meta.document_token != expected.document_token,
                                commit_now,
                            ) {
                                Ok(generation) => generation,
                                Err(error) => {
                                    return empty_result(session_disposition(error), receipt);
                                }
                            };
                            return match page_snapshot_from_meta(
                                &request.page,
                                generation,
                                &meta,
                                &policies,
                                commit_now,
                            ) {
                                Ok(page) => BrowserServiceWaitResult {
                                    context: result_context(
                                        BrowserServiceDisposition::Succeeded,
                                        receipt,
                                        Vec::new(),
                                    ),
                                    condition_met: true,
                                    page: Some(page),
                                },
                                Err(_) => empty_result(
                                    BrowserServiceDisposition::BackendUnavailable,
                                    receipt,
                                ),
                            };
                        }
                        Ok(None) => {}
                        Err(disposition) => return empty_result(disposition, receipt),
                    }
                    tokio::time::sleep_until(
                        (tokio::time::Instant::now() + WAIT_POLL_INTERVAL).min(deadline),
                    )
                    .await;
                }
            },
        )
        .await
    }
}

fn current_page_snapshot(
    policies: &crate::browser_service::settings::BrowserSitePolicyStore,
    ready: &navigation::ReadyPage,
) -> Result<yichen_contracts::BrowserServicePageSnapshot, &'static str> {
    let policies = policies.snapshot()?;
    if policy_disposition(policies.decision_for_url(&ready.meta.url, BrowserSiteOperation::Read)).is_some() {
        return Err("browser_service.site_policy_changed_after_navigation");
    }
    page_snapshot(ready, &policies, ipc::unix_time_ms()?)
}

async fn navigation_grant(
    destination: &str,
    #[cfg(all(feature = "browser-service-real-e2e", windows))] fixture_call: (&str, &str),
) -> Result<BrowserNavigationGrant, BrowserServiceDisposition> {
    #[cfg(all(feature = "browser-service-real-e2e", windows))]
    if let Some(grant) = crate::browser_service::real_e2e::standard_tools::take_loopback_grant(
        fixture_call.0,
        fixture_call.1,
        destination,
    ) {
        return Ok(grant);
    }
    public_navigation_grant(destination).await
}

pub(in crate::browser_service) async fn public_navigation_grant(
    destination: &str,
) -> Result<BrowserNavigationGrant, BrowserServiceDisposition> {
    let (host, port) = destination_resolution_target(destination).map_err(network_disposition)?;
    let addresses =
        tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((host.as_str(), port)))
            .await
            .map_err(|_| BrowserServiceDisposition::BackendUnavailable)?
            .map_err(|_| BrowserServiceDisposition::BackendUnavailable)?
            .map(|address| address.ip())
            .collect::<Vec<IpAddr>>();
    BrowserNavigationGrant::for_resolved_destination(destination, &addresses)
        .map_err(network_disposition)
}

fn network_disposition(error: BrowserNetworkError) -> BrowserServiceDisposition {
    match error {
        BrowserNetworkError::FinancialPolicyDenied => {
            BrowserServiceDisposition::FinancialPolicyDenied
        }
        BrowserNetworkError::ResolutionUnavailable => BrowserServiceDisposition::BackendUnavailable,
        _ => BrowserServiceDisposition::NetworkPolicyDenied,
    }
}

async fn wait_probe_before_deadline<T>(
    deadline: tokio::time::Instant,
    probe: impl std::future::Future<Output = Result<T, BrowserServiceDisposition>>,
) -> Result<T, BrowserServiceDisposition> {
    if tokio::time::Instant::now() >= deadline {
        return Err(BrowserServiceDisposition::TimedOut);
    }
    // Dropping the wait only abandons its readback. An evaluation already
    // dispatched to WebView2 is not cancelled, and cannot settle this result.
    let result = tokio::time::timeout_at(deadline, probe)
        .await
        .map_err(|_| BrowserServiceDisposition::TimedOut)?;
    // A probe can return Ready after overrunning the timer without yielding.
    if tokio::time::Instant::now() >= deadline {
        return Err(BrowserServiceDisposition::TimedOut);
    }
    result
}

async fn evaluate_wait_condition(
    app: &AppHandle,
    surfaces: &crate::browser_service::surface::BrowserAutomationSurfaces,
    browser_instance_id: &str,
    expected: &BackendPageMeta,
    condition: &BrowserServiceWaitCondition,
) -> Result<Option<BackendPageMeta>, BrowserServiceDisposition> {
    match condition {
        BrowserServiceWaitCondition::PageReady => {
            let meta = backend::page_meta(app, surfaces, browser_instance_id)
                .await
                .map_err(|error| backend_disposition(&error))?;
            ensure_same_document(expected, &meta)?;
            Ok(meta.ready.then_some(meta))
        }
        BrowserServiceWaitCondition::NetworkQuiet => {
            Err(BrowserServiceDisposition::AutomationProhibited)
        }
        BrowserServiceWaitCondition::DocumentChanged => {
            let meta = backend::page_meta(app, surfaces, browser_instance_id)
                .await
                .map_err(|error| backend_disposition(&error))?;
            Ok((meta.ready && meta.document_token != expected.document_token).then_some(meta))
        }
        BrowserServiceWaitCondition::TextPresent { text } => {
            let observation = backend::observe(app, surfaces, browser_instance_id, 128, 65_536)
                .await
                .map_err(|error| backend_disposition(&error))?;
            ensure_same_document(expected, &observation.page)?;
            Ok(observation
                .visible_text
                .contains(text)
                .then_some(observation.page))
        }
        BrowserServiceWaitCondition::ElementVisible { element } => {
            let observation = backend::observe(app, surfaces, browser_instance_id, 128, 65_536)
                .await
                .map_err(|error| backend_disposition(&error))?;
            ensure_same_document(expected, &observation.page)?;
            Ok(observation
                .nodes
                .iter()
                .any(|node| node.element_id.as_deref() == Some(element.element_ref.as_str()))
                .then_some(observation.page))
        }
    }
}

fn supported_wait_condition(condition: &BrowserServiceWaitCondition) -> bool {
    !matches!(condition, BrowserServiceWaitCondition::NetworkQuiet)
}

fn ensure_same_document(
    expected: &BackendPageMeta,
    actual: &BackendPageMeta,
) -> Result<(), BrowserServiceDisposition> {
    if expected.document_token != actual.document_token || expected.url != actual.url {
        Err(BrowserServiceDisposition::StaleGeneration)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_quota_rejection_preserves_error_and_receipt_when_replayed() {
        use yichen_contracts::{
            BROWSER_SERVICE_OPEN_OPERATION, BrowserServiceCallerAuthorityRef,
            BrowserServiceGeneration, BrowserServiceHttpUrl, BrowserServiceLeaseId,
            BrowserServiceLeaseRef, BrowserServiceOperationCorrelationRef, BrowserServiceReceiptRef,
            BrowserServiceRequestContext, IdempotencyContext, IdempotencyResultOrigin, TraceContext,
        };

        let payload = BrowserServiceOpenRequest {
            context: BrowserServiceRequestContext::current(BrowserServiceCallerAuthorityRef {
                authority_namespace: "caller.service".into(),
                subject_ref: "quota-test".into(),
                correlation_ref: BrowserServiceOperationCorrelationRef::new("open-quota-test").unwrap(),
                generation: BrowserServiceGeneration::new(1).unwrap(),
            }),
            lease: BrowserServiceLeaseRef {
                lease_ref: BrowserServiceLeaseId::new("lease-quota-test").unwrap(),
                generation: BrowserServiceGeneration::new(1).unwrap(),
            },
            destination: BrowserServiceHttpUrl::new("https://example.com/").unwrap(),
        };
        let receipt_ref = BrowserServiceReceiptRef::new("browser-receipt-quota-test").unwrap();
        let context = result_context(BrowserServiceDisposition::Failed, receipt_ref.clone(), Vec::new());
        let previous = serde_json::to_value(BrowserServiceOpenResult::empty(context.clone())).unwrap();
        let previous_completion: OpenCompletion = serde_json::from_value(previous.clone()).unwrap();
        assert_eq!(serde_json::to_value(previous_completion).unwrap(), previous);

        let capacity_bytes = serde_json::to_vec(&OpenCompletion::QuotaRejected { quota_rejection: context }).unwrap();
        for (hex, origin) in [("a", IdempotencyResultOrigin::Executed), ("b", IdempotencyResultOrigin::Reused)] {
            let trace = TraceContext::root(hex.repeat(32), hex.repeat(16)).unwrap();
            let command = CommandEnvelope::new(trace, "open-quota-test", BROWSER_SERVICE_OPEN_OPERATION, payload.clone())
                .unwrap()
                .with_idempotency(IdempotencyContext::new("c".repeat(32), "d".repeat(64), BROWSER_SERVICE_OPEN_OPERATION).unwrap())
                .unwrap();
            let completion = serde_json::from_slice::<OpenCompletion>(&capacity_bytes).unwrap();
            let response = super::super::mapping::response(&command, completion, Some(origin)).unwrap();
            let result = open_response(&command, response).unwrap();
            assert_eq!(result.idempotency.unwrap().origin, origin);
            let CommandOutcome::Failed { error } = result.outcome else { panic!("expected quota refusal") };
            assert_eq!(error.code, "browser_service.chat_quota_reached");
            assert_eq!(error.trace_id, command.trace.trace_id);
            assert_eq!(error.retryability, Retryability::AfterCondition);
            assert_eq!(error.safe_params.get("receipt_ref"), Some(&SafeValue::String(receipt_ref.as_str().into())));
        }
    }

    #[test]
    fn browser_wait_probe_preserves_in_time_results_and_bounds_pending_readback() {
        tauri::async_runtime::block_on(async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
            assert_eq!(
                wait_probe_before_deadline(deadline, async { Ok(Some(true)) }).await,
                Ok(Some(true))
            );
            let deadline = tokio::time::Instant::now() + Duration::from_millis(20);
            assert_eq!(
                wait_probe_before_deadline(
                    deadline,
                    std::future::pending::<Result<Option<bool>, BrowserServiceDisposition>>(),
                )
                .await,
                Err(BrowserServiceDisposition::TimedOut)
            );
        });
    }

    #[test]
    fn browser_wait_probe_rejects_true_returned_after_deadline_without_yielding() {
        tauri::async_runtime::block_on(async {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(50);
            let probe_completed = std::cell::Cell::new(false);
            let result = wait_probe_before_deadline(deadline, async {
                std::thread::sleep(
                    deadline.saturating_duration_since(tokio::time::Instant::now())
                        + Duration::from_millis(10),
                );
                probe_completed.set(true);
                Ok(Some(true))
            })
            .await;
            assert!(probe_completed.get());
            assert_eq!(result, Err(BrowserServiceDisposition::TimedOut));
        });
    }

    #[test]
    fn network_quiet_is_not_claimed_without_network_activity_evidence() {
        assert!(!supported_wait_condition(
            &BrowserServiceWaitCondition::NetworkQuiet
        ));
        assert!(supported_wait_condition(
            &BrowserServiceWaitCondition::PageReady
        ));
    }
}
