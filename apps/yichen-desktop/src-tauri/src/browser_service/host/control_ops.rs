use std::sync::Arc;
use std::time::Duration;

use tauri::AppHandle;
use yichen_contracts::{
    BrowserServiceAcquireRequest, BrowserServiceAcquireResult, BrowserServiceCancelRequest,
    BrowserServiceCancelResult, BrowserServiceCleanupDisposition, BrowserServiceCleanupReceipt,
    BrowserServiceDisposition, BrowserServiceOperationState, BrowserServiceReconcileRequest,
    BrowserServiceReconcileResult, BrowserServiceReleaseRequest, BrowserServiceReleaseResult,
    BrowserServiceStatusRequest, BrowserServiceStatusResult, CommandEnvelope,
    CommandResponseEnvelope, validate_browser_service_command,
};

use super::mapping::{
    empty_result, navigation_disposition, new_receipt_ref, response, result_context,
    session_disposition,
};
use super::operation::{access_failure, journal_snapshot, run_idempotent};
use super::{BrowserServiceHost, PersonRuntime};
use crate::auth::DesktopIdentityState;
use crate::browser_service::admission::{
    BrowserServiceCommandSlice, BrowserServiceHostAuthorization,
};
use crate::browser_service::navigation;
use crate::ipc;
use crate::mode::DesktopModeState;

const DEFAULT_LEASE_TTL_MS: u64 = 15 * 60 * 1_000;

impl BrowserServiceHost {
    pub(crate) async fn acquire(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceAcquireRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceAcquireResult>, &'static str> {
        validate_browser_service_command(&command)
            .map_err(|_| "browser_service.command_invalid")?;
        let runtime = match self.current_runtime(identity, mode) {
            Ok(runtime) => runtime,
            Err(failure) => return access_failure(&command, failure),
        };
        self.ensure_cleanup_worker(app, &runtime);
        let caller = runtime
            .admission
            .admit(
                authorization,
                &command.payload.context.caller,
                BrowserServiceCommandSlice::Acquire,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        run_idempotent(
            runtime,
            caller,
            &command,
            None,
            |runtime, caller, receipt, cancelled| async move {
                if let Err(error) = navigation::check_current_owner(app, &runtime.surfaces, &caller, &cancelled) {
                    return empty_result(navigation_disposition(&error), receipt);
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
                match navigation::acquire(
                    &runtime.surfaces,
                    &runtime.sessions,
                    &caller,
                    now,
                    DEFAULT_LEASE_TTL_MS,
                )
                {
                    Ok(lease) => {
                        schedule_lease_expiry(app, &runtime, now, lease.expires_at_unix_ms);
                        BrowserServiceAcquireResult {
                            context: result_context(
                                BrowserServiceDisposition::Succeeded,
                                receipt,
                                Vec::new(),
                            ),
                            lease: Some(lease),
                        }
                    }
                    Err(error) => empty_result(navigation_disposition(&error), receipt),
                }
            },
        )
        .await
    }

    pub(crate) async fn release(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceReleaseRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceReleaseResult>, &'static str> {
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
                BrowserServiceCommandSlice::Release,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        let request = command.payload.clone();
        run_idempotent(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                if let Err(error) = navigation::check_current_owner(app, &runtime.surfaces, &caller, &cancelled) {
                    return empty_result(navigation_disposition(&error), receipt);
                }
                match navigation::release(
                    app,
                    &runtime.surfaces,
                    &runtime.sessions,
                    &caller,
                    &request.lease,
                )
                .await
                {
                    Ok(released) => {
                        let now = ipc::unix_time_ms().unwrap_or(1);
                        BrowserServiceReleaseResult {
                            context: result_context(
                                BrowserServiceDisposition::Succeeded,
                                receipt,
                                Vec::new(),
                            ),
                            cleanup: Some(BrowserServiceCleanupReceipt {
                                lease: request.lease.clone(),
                                disposition: if released.already_released {
                                    BrowserServiceCleanupDisposition::AlreadyReleased
                                } else {
                                    BrowserServiceCleanupDisposition::Released
                                },
                                closed_pages: released
                                    .pages
                                    .into_iter()
                                    .map(|page| page.page)
                                    .collect(),
                                completed_at_unix_ms: now,
                            }),
                        }
                    }
                    Err(error) if release_may_have_started(&error) => BrowserServiceReleaseResult {
                        context: result_context(
                            BrowserServiceDisposition::OutcomeUnknown,
                            receipt,
                            Vec::new(),
                        ),
                        cleanup: Some(BrowserServiceCleanupReceipt {
                            lease: request.lease.clone(),
                            disposition: BrowserServiceCleanupDisposition::OutcomeUnknown,
                            closed_pages: Vec::new(),
                            completed_at_unix_ms: ipc::unix_time_ms().unwrap_or(1),
                        }),
                    },
                    Err(error) => empty_result(navigation_disposition(&error), receipt),
                }
            },
        )
        .await
    }

    pub(crate) fn status(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceStatusRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceStatusResult>, &'static str> {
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
                BrowserServiceCommandSlice::Status,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        runtime.activity.ensure_valid()?;
        let receipt = new_receipt_ref()?;
        if let Err(disposition) = caller.check_invocation() {
            return response(&command, empty_result(disposition, receipt), None);
        }
        let now = ipc::unix_time_ms().map_err(|_| "browser_service.clock_unavailable")?;
        let data = match runtime
            .sessions
            .snapshot(&caller, &command.payload.lease, now)
        {
            Ok(lease) => BrowserServiceStatusResult {
                context: result_context(BrowserServiceDisposition::Succeeded, receipt, Vec::new()),
                operations: runtime
                    .activity
                    .for_lease(&caller, &command.payload.lease)?,
                lease: Some(lease),
            },
            Err(error) => empty_result(session_disposition(error), receipt),
        };
        response(&command, data, None)
    }

    pub(crate) async fn reconcile(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceReconcileRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceReconcileResult>, &'static str> {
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
                BrowserServiceCommandSlice::Reconcile,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        let request = command.payload.clone();
        run_idempotent(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                if let Err(disposition) = caller.check_operation(&cancelled) {
                    return empty_result(disposition, receipt);
                }
                if request.operation == caller.claim().correlation_ref {
                    return empty_result(BrowserServiceDisposition::Failed, receipt);
                }
                match journal_snapshot(&runtime, &caller, &request.operation) {
                    Ok(Some(operation)) => {
                        let disposition = if operation.state
                            == BrowserServiceOperationState::Settled
                            && operation.disposition
                                == Some(BrowserServiceDisposition::OutcomeUnknown)
                        {
                            BrowserServiceDisposition::OutcomeUnknown
                        } else {
                            BrowserServiceDisposition::Succeeded
                        };
                        BrowserServiceReconcileResult {
                            context: result_context(disposition, receipt, Vec::new()),
                            operation: Some(operation),
                        }
                    }
                    Ok(None) => {
                        let now = match ipc::unix_time_ms() {
                            Ok(now) => now,
                            Err(_) => {
                                return empty_result(
                                    BrowserServiceDisposition::BackendUnavailable,
                                    receipt,
                                );
                            }
                        };
                        if runtime
                            .sessions
                            .snapshot(&caller, &request.lease, now)
                            .is_err()
                        {
                            empty_result(BrowserServiceDisposition::LeaseExpired, receipt)
                        } else {
                            empty_result(BrowserServiceDisposition::Failed, receipt)
                        }
                    }
                    Err(_) => empty_result(BrowserServiceDisposition::BackendUnavailable, receipt),
                }
            },
        )
        .await
    }

    pub(crate) async fn cancel(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceCancelRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceCancelResult>, &'static str> {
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
                BrowserServiceCommandSlice::Cancel,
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
                if runtime
                    .sessions
                    .snapshot(&caller, &request.lease, now)
                    .is_err()
                {
                    return empty_result(BrowserServiceDisposition::LeaseExpired, receipt);
                }
                if request.operation == caller.claim().correlation_ref {
                    return empty_result(BrowserServiceDisposition::Failed, receipt);
                }
                if let Err(disposition) = caller.check_operation(&cancelled) {
                    return empty_result(disposition, receipt);
                }
                let operation = match runtime.activity.cancel(&caller, &request.operation) {
                    Ok(Some(operation)) => Some(operation),
                    Ok(None) => journal_snapshot(&runtime, &caller, &request.operation)
                        .ok()
                        .flatten(),
                    Err(_) => None,
                };
                match operation {
                    Some(operation)
                        if operation.disposition
                            == Some(BrowserServiceDisposition::OutcomeUnknown) =>
                    {
                        BrowserServiceCancelResult {
                            context: result_context(
                                BrowserServiceDisposition::OutcomeUnknown,
                                receipt,
                                Vec::new(),
                            ),
                            operation: Some(operation),
                        }
                    }
                    Some(operation) => BrowserServiceCancelResult {
                        context: result_context(
                            BrowserServiceDisposition::Succeeded,
                            receipt,
                            Vec::new(),
                        ),
                        operation: Some(operation),
                    },
                    None => empty_result(BrowserServiceDisposition::Failed, receipt),
                }
            },
        )
        .await
    }
}

fn schedule_lease_expiry(
    app: &AppHandle,
    runtime: &Arc<PersonRuntime>,
    acquired_at_unix_ms: u64,
    expires_at_unix_ms: u64,
) {
    let delay_ms = expires_at_unix_ms
        .saturating_sub(acquired_at_unix_ms)
        .saturating_add(1);
    let app = app.clone();
    let runtime = Arc::downgrade(runtime);
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        let Some(runtime) = runtime.upgrade() else {
            return;
        };
        let _ = navigation::expire(
            &app,
            &runtime.surfaces,
            &runtime.sessions,
            expires_at_unix_ms.saturating_add(1),
        )
        .await;
    });
}

fn release_may_have_started(error: &navigation::NavigationError) -> bool {
    !matches!(
        error,
        navigation::NavigationError::Session(
            crate::browser_service::sessions::SessionError::InvalidInput
                | crate::browser_service::sessions::SessionError::LeaseExpired
                | crate::browser_service::sessions::SessionError::LeaseUnavailable
                | crate::browser_service::sessions::SessionError::LeaseClosing
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser_service::sessions::SessionError;

    #[test]
    fn uncertain_cleanup_is_never_reported_as_released() {
        assert!(release_may_have_started(
            &navigation::NavigationError::CleanupRequired
        ));
        assert!(release_may_have_started(
            &navigation::NavigationError::Browser("browser_service.surface_close_failed")
        ));
        assert!(!release_may_have_started(
            &navigation::NavigationError::Session(SessionError::LeaseUnavailable)
        ));
    }
}
