use std::net::IpAddr;
use std::time::Duration;

use tauri::AppHandle;
use yichen_contracts::{
    BrowserServiceCloseRequest, BrowserServiceCloseResult, BrowserServiceDisposition,
    BrowserServiceNavigateRequest, BrowserServiceNavigateResult, BrowserServiceOpenRequest,
    BrowserServiceOpenResult, BrowserServicePageLoadState, BrowserServiceRefreshRequest,
    BrowserServiceRefreshResult, BrowserServiceWaitCondition, BrowserServiceWaitRequest,
    BrowserServiceWaitResult, CommandEnvelope, CommandResponseEnvelope,
    validate_browser_service_command,
};

use super::BrowserServiceHost;
use super::mapping::{
    backend_disposition, empty_result, navigation_disposition, page_snapshot,
    page_snapshot_from_meta, policy_disposition, result_context, session_disposition,
};
use super::operation::{access_failure, is_cancelled, run_idempotent, run_read};
use crate::auth::DesktopIdentityState;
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
        let request = command.payload.clone();
        run_idempotent(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                if is_cancelled(&cancelled) {
                    return empty_result(BrowserServiceDisposition::Cancelled, receipt);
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
                let grant = match navigation_grant(request.destination.as_str()).await {
                    Ok(grant) => grant,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                if is_cancelled(&cancelled) {
                    return empty_result(BrowserServiceDisposition::Cancelled, receipt);
                }
                match navigation::open(
                    navigation::NavigationContext::new(
                        app,
                        &runtime.surfaces,
                        &runtime.sessions,
                        READY_TIMEOUT,
                        cancelled.as_ref(),
                    ),
                    &caller,
                    &request.lease,
                    request.destination.as_str(),
                    grant,
                )
                .await
                {
                    Ok(ready) => match ipc::unix_time_ms()
                        .and_then(|now| page_snapshot(&ready, &policies, now))
                    {
                        Ok(page) => BrowserServiceOpenResult {
                            context: result_context(
                                BrowserServiceDisposition::Succeeded,
                                receipt,
                                Vec::new(),
                            ),
                            page: Some(page),
                        },
                        Err(_) => {
                            empty_result(BrowserServiceDisposition::BackendUnavailable, receipt)
                        }
                    },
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
        .await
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
        let request = command.payload.clone();
        run_idempotent(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                if is_cancelled(&cancelled) {
                    return empty_result(BrowserServiceDisposition::Cancelled, receipt);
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
                let grant = match navigation_grant(request.destination.as_str()).await {
                    Ok(grant) => grant,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                if is_cancelled(&cancelled) {
                    return empty_result(BrowserServiceDisposition::Cancelled, receipt);
                }
                match navigation::navigate(
                    navigation::NavigationContext::new(
                        app,
                        &runtime.surfaces,
                        &runtime.sessions,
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
                    Ok(ready) => match ipc::unix_time_ms()
                        .and_then(|now| page_snapshot(&ready, &policies, now))
                    {
                        Ok(page) => BrowserServiceNavigateResult {
                            context: result_context(
                                BrowserServiceDisposition::Succeeded,
                                receipt,
                                Vec::new(),
                            ),
                            page: Some(page),
                        },
                        Err(_) => {
                            empty_result(BrowserServiceDisposition::BackendUnavailable, receipt)
                        }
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
                if is_cancelled(&cancelled) {
                    return empty_result(BrowserServiceDisposition::Cancelled, receipt);
                }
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
                if is_cancelled(&cancelled) {
                    return empty_result(BrowserServiceDisposition::Cancelled, receipt);
                }
                // A navigate/refresh may have completed while close waited for
                // the lock. Re-read the canonical session state under that lock
                // so the closed snapshot cannot describe an older document.
                let close_now = match ipc::unix_time_ms() {
                    Ok(now) => now,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                let current = match runtime.sessions.page_command(
                    &caller,
                    &request.lease,
                    &request.page,
                    close_now,
                ) {
                    Ok(current) => current,
                    Err(error) => return empty_result(session_disposition(error), receipt),
                };
                if current.browser_instance_id != page_command.browser_instance_id
                    || !std::sync::Arc::ptr_eq(&current.command_lock, &page_command.command_lock)
                {
                    return empty_result(BrowserServiceDisposition::StaleGeneration, receipt);
                }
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
                if is_cancelled(&cancelled) {
                    return empty_result(BrowserServiceDisposition::Cancelled, receipt);
                }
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
                let policies = match runtime.policies.snapshot() {
                    Ok(policies) => policies,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                let Some(current_url) = page_command
                    .last_meta
                    .as_ref()
                    .map(|meta| meta.url.as_str())
                else {
                    return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt);
                };
                if let Some(disposition) = policy_disposition(
                    policies.decision_for_url(current_url, BrowserSiteOperation::Read),
                ) {
                    return empty_result(disposition, receipt);
                }
                if is_cancelled(&cancelled) {
                    return empty_result(BrowserServiceDisposition::Cancelled, receipt);
                }
                match navigation::refresh(
                    navigation::NavigationContext::new(
                        app,
                        &runtime.surfaces,
                        &runtime.sessions,
                        READY_TIMEOUT,
                        cancelled.as_ref(),
                    ),
                    &caller,
                    &request.lease,
                    &request.page,
                )
                .await
                {
                    Ok(ready) => match ipc::unix_time_ms()
                        .and_then(|now| page_snapshot(&ready, &policies, now))
                    {
                        Ok(page) => BrowserServiceRefreshResult {
                            context: result_context(
                                BrowserServiceDisposition::Succeeded,
                                receipt,
                                Vec::new(),
                            ),
                            page: Some(page),
                        },
                        Err(_) => {
                            empty_result(BrowserServiceDisposition::BackendUnavailable, receipt)
                        }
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
                let policies = match runtime.policies.snapshot() {
                    Ok(policies) => policies,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                let Some(expected) = page_command.last_meta.clone() else {
                    return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt);
                };
                if let Some(disposition) = policy_disposition(
                    policies.decision_for_url(&expected.url, BrowserSiteOperation::Read),
                ) {
                    return empty_result(disposition, receipt);
                }
                if let BrowserServiceWaitCondition::ElementVisible { element } = &request.condition
                    && (element.document_generation.get() != page_command.document_generation
                        || element.expires_at_unix_ms < now)
                {
                    return empty_result(BrowserServiceDisposition::StaleGeneration, receipt);
                }
                let _page_lock = page_command.command_lock.lock().await;
                let deadline = tokio::time::Instant::now()
                    + Duration::from_millis(u64::from(request.timeout_ms));
                loop {
                    if is_cancelled(&cancelled) {
                        return empty_result(BrowserServiceDisposition::Cancelled, receipt);
                    }
                    if tokio::time::Instant::now() >= deadline {
                        return empty_result(BrowserServiceDisposition::TimedOut, receipt);
                    }
                    match evaluate_wait_condition(
                        app,
                        &runtime.surfaces,
                        &page_command.browser_instance_id,
                        &expected,
                        &request.condition,
                    )
                    .await
                    {
                        Ok(Some(meta)) => {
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
                    tokio::time::sleep(WAIT_POLL_INTERVAL).await;
                }
            },
        )
        .await
    }
}

async fn navigation_grant(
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
    fn network_quiet_is_not_claimed_without_network_activity_evidence() {
        assert!(!supported_wait_condition(
            &BrowserServiceWaitCondition::NetworkQuiet
        ));
        assert!(supported_wait_condition(
            &BrowserServiceWaitCondition::PageReady
        ));
    }
}
