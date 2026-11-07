use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::{AppHandle, Url};
use yichen_contracts::{
    BrowserServiceLeaseRef, BrowserServiceLeaseSnapshot, BrowserServicePageRef,
};

use super::admission::BrowserServiceAdmittedCaller;
use super::backend::{self, BackendPageMeta, BrowserBackendError};
use super::network::{BrowserNavigationGrant, BrowserNetworkError};
use super::sessions::{BrowserServiceSessions, ReleaseState, ReleasedPage, SessionError};
use super::surface::BrowserAutomationSurfaces;
use crate::ipc;

const READY_POLL_INTERVAL: Duration = Duration::from_millis(50);
const MAX_READY_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_CLOSE_ATTEMPTS: usize = 3;
const CLOSE_CONFIRM_POLL_INTERVAL: Duration = Duration::from_millis(50);
const CLOSE_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NavigationError {
    InvalidInput,
    Session(SessionError),
    Browser(&'static str),
    Backend(BrowserBackendError),
    Network(BrowserNetworkError),
    Cancelled,
    TimedOut,
    CleanupRequired,
    OutcomeUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadyPage {
    pub page: BrowserServicePageRef,
    pub browser_instance_id: String,
    pub document_generation: u64,
    pub meta: BackendPageMeta,
}

pub(crate) struct NavigationContext<'a> {
    app: &'a AppHandle,
    surfaces: &'a BrowserAutomationSurfaces,
    sessions: &'a BrowserServiceSessions,
    ready_timeout: Duration,
    cancelled: &'a AtomicBool,
}

impl<'a> NavigationContext<'a> {
    pub(crate) fn new(
        app: &'a AppHandle,
        surfaces: &'a BrowserAutomationSurfaces,
        sessions: &'a BrowserServiceSessions,
        ready_timeout: Duration,
        cancelled: &'a AtomicBool,
    ) -> Self {
        Self {
            app,
            surfaces,
            sessions,
            ready_timeout,
            cancelled,
        }
    }
}

pub(crate) async fn acquire(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    sessions: &BrowserServiceSessions,
    caller: &BrowserServiceAdmittedCaller,
    now_unix_ms: u64,
    ttl_ms: u64,
) -> Result<BrowserServiceLeaseSnapshot, NavigationError> {
    // One failed page must not prevent unrelated lease admission. Its native
    // slot remains reserved while maintenance keeps retrying it.
    let _ = retry_page_closes(app, surfaces, sessions).await;
    retry_unbound_surface_cleanups(app, surfaces, sessions).await?;
    let expired = sessions
        .begin_expired(now_unix_ms)
        .map_err(NavigationError::Session)?;
    finish_releases(app, surfaces, sessions, expired).await?;
    sessions
        .acquire(caller, now_unix_ms, ttl_ms)
        .map_err(NavigationError::Session)
}

pub(crate) async fn release(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    sessions: &BrowserServiceSessions,
    caller: &BrowserServiceAdmittedCaller,
    lease: &BrowserServiceLeaseRef,
) -> Result<ReleaseState, NavigationError> {
    let released = sessions
        .release(caller, lease)
        .map_err(NavigationError::Session)?;
    finish_release(app, surfaces, sessions, &released).await?;
    Ok(released)
}

pub(crate) async fn release_owner(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    sessions: &BrowserServiceSessions,
    caller: &BrowserServiceAdmittedCaller,
) -> Result<Vec<ReleaseState>, NavigationError> {
    let releases = sessions
        .release_owner(caller)
        .map_err(NavigationError::Session)?;
    finish_releases(app, surfaces, sessions, releases).await
}

pub(crate) async fn release_all(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    sessions: &BrowserServiceSessions,
) -> Result<Vec<ReleaseState>, NavigationError> {
    let page_cleanup = retry_page_closes(app, surfaces, sessions).await;
    let unbound_cleanup = retry_unbound_surface_cleanups(app, surfaces, sessions).await;
    let releases = sessions.release_all().map_err(NavigationError::Session)?;
    let releases = finish_releases(app, surfaces, sessions, releases).await?;
    page_cleanup?;
    unbound_cleanup?;
    Ok(releases)
}

pub(crate) async fn expire(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    sessions: &BrowserServiceSessions,
    now_unix_ms: u64,
) -> Result<Vec<ReleaseState>, NavigationError> {
    let page_cleanup = retry_page_closes(app, surfaces, sessions).await;
    let unbound_cleanup = retry_unbound_surface_cleanups(app, surfaces, sessions).await;
    let releases = sessions
        .begin_expired(now_unix_ms)
        .map_err(NavigationError::Session)?;
    let releases = finish_releases(app, surfaces, sessions, releases).await?;
    page_cleanup?;
    unbound_cleanup?;
    Ok(releases)
}

pub(crate) async fn open(
    context: NavigationContext<'_>,
    caller: &BrowserServiceAdmittedCaller,
    lease: &BrowserServiceLeaseRef,
    destination: &str,
    navigation_grant: BrowserNavigationGrant,
) -> Result<ReadyPage, NavigationError> {
    let NavigationContext {
        app,
        surfaces,
        sessions,
        ready_timeout,
        cancelled,
    } = context;
    validate_destination(destination, &navigation_grant)?;
    validate_timeout(ready_timeout)?;
    let browser_instance_id = match surfaces
        .open(app, destination, navigation_grant.clone(), caller.is_beichen_controlled())
        .await
    {
        Ok(browser_instance_id) => browser_instance_id,
        Err(error) => {
            if let Some(browser_instance_id) = error.cleanup_browser_instance_id {
                let _ = sessions.register_unbound_surface_cleanup(browser_instance_id);
                return Err(NavigationError::CleanupRequired);
            }
            return Err(NavigationError::Browser(error.error));
        }
    };
    let now = match ipc::unix_time_ms() {
        Ok(now) => now,
        Err(error) => {
            cleanup_unbound_surface(app, surfaces, sessions, &browser_instance_id).await?;
            return Err(NavigationError::Browser(error));
        }
    };
    let page = match sessions.add_page(caller, lease, browser_instance_id.clone(), now) {
        Ok(page) => page,
        Err(error) => {
            cleanup_unbound_surface(app, surfaces, sessions, &browser_instance_id).await?;
            return Err(NavigationError::Session(error));
        }
    };
    let command = match sessions.page_command(caller, lease, &page, now) {
        Ok(command) => command,
        Err(error) => {
            cleanup_bound_open_failure(
                app,
                surfaces,
                sessions,
                caller,
                lease,
                &page,
                now,
                &browser_instance_id,
            )
            .await?;
            return Err(NavigationError::Session(error));
        }
    };
    let _command = command.command_lock.lock().await;
    let meta = match wait_until_ready(
        app,
        surfaces,
        &browser_instance_id,
        &navigation_grant,
        None,
        ready_timeout,
        cancelled,
    )
    .await
    {
        Ok(meta) => meta,
        Err(error) => {
            cleanup_bound_open_failure(
                app,
                surfaces,
                sessions,
                caller,
                lease,
                &page,
                now,
                &browser_instance_id,
            )
            .await?;
            return Err(error);
        }
    };
    let commit_now = match ipc::unix_time_ms() {
        Ok(now) => now,
        Err(error) => {
            cleanup_bound_open_failure(
                app,
                surfaces,
                sessions,
                caller,
                lease,
                &page,
                now,
                &browser_instance_id,
            )
            .await?;
            return Err(NavigationError::Browser(error));
        }
    };
    let document_generation =
        match sessions.commit_ready_meta(caller, lease, &page, meta.clone(), false, commit_now) {
            Ok(generation) => generation,
            Err(error) => {
                cleanup_bound_open_failure(
                    app,
                    surfaces,
                    sessions,
                    caller,
                    lease,
                    &page,
                    commit_now,
                    &browser_instance_id,
                )
                .await?;
                return Err(NavigationError::Session(error));
            }
        };
    Ok(ReadyPage {
        page,
        browser_instance_id,
        document_generation,
        meta,
    })
}

pub(crate) async fn navigate(
    context: NavigationContext<'_>,
    caller: &BrowserServiceAdmittedCaller,
    lease: &BrowserServiceLeaseRef,
    page: &BrowserServicePageRef,
    destination: &str,
    navigation_grant: BrowserNavigationGrant,
) -> Result<ReadyPage, NavigationError> {
    let NavigationContext {
        app,
        surfaces,
        sessions,
        ready_timeout,
        cancelled,
    } = context;
    validate_destination(destination, &navigation_grant)?;
    validate_timeout(ready_timeout)?;
    let now = ipc::unix_time_ms().map_err(NavigationError::Browser)?;
    let command = sessions
        .page_command(caller, lease, page, now)
        .map_err(NavigationError::Session)?;
    let _command = command.command_lock.lock().await;
    let previous_document =
        current_document_token(app, surfaces, &command.browser_instance_id).await?;
    surfaces
        .navigate(
            app,
            &command.browser_instance_id,
            destination,
            navigation_grant.clone(),
        )
        .map_err(NavigationError::Browser)?;
    let meta = after_navigation_dispatched(
        wait_until_ready(
            app,
            surfaces,
            &command.browser_instance_id,
            &navigation_grant,
            Some(previous_document.as_str()),
            ready_timeout,
            cancelled,
        )
        .await,
    )?;
    after_navigation_dispatched(
        commit_navigation(
            sessions,
            caller,
            lease,
            page,
            command.browser_instance_id.clone(),
            meta,
        )
        .await,
    )
}

pub(crate) async fn refresh(
    context: NavigationContext<'_>,
    caller: &BrowserServiceAdmittedCaller,
    lease: &BrowserServiceLeaseRef,
    page: &BrowserServicePageRef,
) -> Result<ReadyPage, NavigationError> {
    let NavigationContext {
        app,
        surfaces,
        sessions,
        ready_timeout,
        cancelled,
    } = context;
    validate_timeout(ready_timeout)?;
    let now = ipc::unix_time_ms().map_err(NavigationError::Browser)?;
    let command = sessions
        .page_command(caller, lease, page, now)
        .map_err(NavigationError::Session)?;
    let _command = command.command_lock.lock().await;
    let previous_document =
        current_document_token(app, surfaces, &command.browser_instance_id).await?;
    let navigation_grant = surfaces
        .navigation_grant(&command.browser_instance_id)
        .map_err(NavigationError::Browser)?;
    surfaces
        .refresh(app, &command.browser_instance_id)
        .map_err(NavigationError::Browser)?;
    let meta = after_navigation_dispatched(
        wait_until_ready(
            app,
            surfaces,
            &command.browser_instance_id,
            &navigation_grant,
            Some(previous_document.as_str()),
            ready_timeout,
            cancelled,
        )
        .await,
    )?;
    after_navigation_dispatched(
        commit_navigation(
            sessions,
            caller,
            lease,
            page,
            command.browser_instance_id,
            meta,
        )
        .await,
    )
}

async fn commit_navigation(
    sessions: &BrowserServiceSessions,
    caller: &BrowserServiceAdmittedCaller,
    lease: &BrowserServiceLeaseRef,
    page: &BrowserServicePageRef,
    browser_instance_id: String,
    meta: BackendPageMeta,
) -> Result<ReadyPage, NavigationError> {
    let now = ipc::unix_time_ms().map_err(NavigationError::Browser)?;
    let document_generation = sessions
        .commit_ready_meta(caller, lease, page, meta.clone(), true, now)
        .map_err(NavigationError::Session)?;
    Ok(ReadyPage {
        page: page.clone(),
        browser_instance_id,
        document_generation,
        meta,
    })
}

async fn current_document_token(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
) -> Result<String, NavigationError> {
    let meta = backend::page_meta(app, surfaces, browser_instance_id)
        .await
        .map_err(NavigationError::Backend)?;
    Ok(meta.document_token)
}

async fn wait_until_ready(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
    navigation_grant: &BrowserNavigationGrant,
    previous_document: Option<&str>,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<BackendPageMeta, NavigationError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err(NavigationError::Cancelled);
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(NavigationError::TimedOut);
        }
        match tokio::time::timeout(
            remaining,
            backend::page_meta(app, surfaces, browser_instance_id),
        )
        .await
        {
            Ok(Ok(meta))
                if meta.ready
                    && meta
                        .url
                        .parse::<Url>()
                        .is_ok_and(|url| navigation_grant.permits(&url))
                    && previous_document != Some(meta.document_token.as_str()) =>
            {
                return Ok(meta);
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) if readiness_is_pending(&error) => {}
            Ok(Err(error)) => return Err(NavigationError::Backend(error)),
            Err(_) => return Err(NavigationError::TimedOut),
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(NavigationError::TimedOut);
        }
        if cancelled.load(Ordering::Acquire) {
            return Err(NavigationError::Cancelled);
        }
        tokio::time::sleep(READY_POLL_INTERVAL.min(remaining)).await;
    }
}

fn readiness_is_pending(error: &BrowserBackendError) -> bool {
    matches!(
        error,
        BrowserBackendError::EvaluationTimeout | BrowserBackendError::DocumentNotReady
    )
}

fn after_navigation_dispatched<T>(
    result: Result<T, NavigationError>,
) -> Result<T, NavigationError> {
    result.map_err(|_| NavigationError::OutcomeUnknown)
}

async fn cleanup_unbound_surface(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    sessions: &BrowserServiceSessions,
    browser_instance_id: &str,
) -> Result<(), NavigationError> {
    let registered = sessions.register_unbound_surface_cleanup(browser_instance_id.to_owned());
    match close_surface_confirmed(app, surfaces, browser_instance_id).await {
        Ok(()) => {
            if registered.is_ok() {
                sessions
                    .confirm_unbound_surface_cleanup(browser_instance_id)
                    .map_err(NavigationError::Session)?;
            }
            Ok(())
        }
        Err(_) => {
            let _ = registered;
            Err(NavigationError::CleanupRequired)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn cleanup_bound_open_failure(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    sessions: &BrowserServiceSessions,
    caller: &BrowserServiceAdmittedCaller,
    lease: &BrowserServiceLeaseRef,
    page: &BrowserServicePageRef,
    fallback_now_unix_ms: u64,
    browser_instance_id: &str,
) -> Result<(), NavigationError> {
    close_surface_confirmed(app, surfaces, browser_instance_id)
        .await
        .map_err(|_| NavigationError::CleanupRequired)?;
    let cleanup_now = ipc::unix_time_ms().unwrap_or(fallback_now_unix_ms);
    sessions
        .remove_page(caller, lease, page, cleanup_now)
        .map(|_| ())
        .map_err(|_| NavigationError::CleanupRequired)
}

async fn retry_unbound_surface_cleanups(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    sessions: &BrowserServiceSessions,
) -> Result<(), NavigationError> {
    let pending = sessions
        .unbound_surface_cleanups()
        .map_err(NavigationError::Session)?;
    let mut cleanup_failed = false;
    for browser_instance_id in pending {
        match close_surface_confirmed(app, surfaces, &browser_instance_id).await {
            Ok(()) => sessions
                .confirm_unbound_surface_cleanup(&browser_instance_id)
                .map_err(NavigationError::Session)?,
            Err(_) => cleanup_failed = true,
        }
    }
    if cleanup_failed {
        Err(NavigationError::CleanupRequired)
    } else {
        Ok(())
    }
}

async fn retry_page_closes(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    sessions: &BrowserServiceSessions,
) -> Result<(), NavigationError> {
    let pending = sessions.pending_page_closes().map_err(NavigationError::Session)?;
    let mut first_error = None;
    for pending in pending {
        let _command = pending.page.command_lock.lock().await;
        match close_surface_confirmed(app, surfaces, &pending.page.browser_instance_id).await {
            Ok(()) => {
                if let Err(error) = sessions.confirm_page_close(&pending) {
                    first_error.get_or_insert(NavigationError::Session(error));
                }
            }
            Err(error) => { first_error.get_or_insert(error); }
        }
    }
    first_error.map_or(Ok(()), Err)
}

async fn finish_releases(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    sessions: &BrowserServiceSessions,
    releases: Vec<ReleaseState>,
) -> Result<Vec<ReleaseState>, NavigationError> {
    let mut first_error = None;
    for release in &releases {
        if let Err(error) = finish_release(app, surfaces, sessions, release).await {
            first_error.get_or_insert(error);
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(releases),
    }
}

async fn finish_release(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    sessions: &BrowserServiceSessions,
    release: &ReleaseState,
) -> Result<(), NavigationError> {
    if release.already_released {
        return Ok(());
    }
    close_pages(app, surfaces, release.pages.clone()).await?;
    sessions
        .complete_release(&release.lease)
        .map_err(NavigationError::Session)
}

async fn close_pages(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    pages: Vec<ReleasedPage>,
) -> Result<(), NavigationError> {
    let mut first_error = None;
    for page in pages {
        let _command = page.command_lock.lock().await;
        if let Err(error) = close_surface_confirmed(app, surfaces, &page.browser_instance_id).await
        {
            first_error.get_or_insert(error);
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

pub(crate) async fn close_surface_confirmed(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
) -> Result<(), NavigationError> {
    let deadline = tokio::time::Instant::now() + CLOSE_CONFIRM_TIMEOUT;
    loop {
        let last_error = match retry_cleanup(|| surfaces.close(app, browser_instance_id)) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(NavigationError::Browser(last_error));
        }
        tokio::time::sleep(CLOSE_CONFIRM_POLL_INTERVAL.min(remaining)).await;
    }
}

pub(crate) fn retry_cleanup(
    mut cleanup: impl FnMut() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let mut last_error = "browser_service.surface_cleanup_required";
    for _ in 0..MAX_CLOSE_ATTEMPTS {
        match cleanup() {
            Ok(()) => return Ok(()),
            Err(error) => last_error = error,
        }
        // Immediate retries cover idempotent close races. Longer-lived
        // failures remain in the existing session/surface closing state and
        // are retried by the person runtime's asynchronous maintenance loop.
    }
    Err(last_error)
}

fn validate_destination(
    destination: &str,
    navigation_grant: &BrowserNavigationGrant,
) -> Result<(), NavigationError> {
    if destination.len() > 8_192 {
        return Err(NavigationError::InvalidInput);
    }
    let url = destination
        .parse::<Url>()
        .map_err(|_| NavigationError::InvalidInput)?;
    navigation_grant
        .validate_navigation(&url)
        .map_err(NavigationError::Network)
}

fn validate_timeout(timeout: Duration) -> Result<(), NavigationError> {
    if timeout.is_zero() || timeout > MAX_READY_TIMEOUT {
        Err(NavigationError::InvalidInput)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_wait_retries_pending_documents_but_not_policy_denials() {
        assert!(readiness_is_pending(&BrowserBackendError::DocumentNotReady));
        assert!(readiness_is_pending(
            &BrowserBackendError::EvaluationTimeout
        ));
        assert!(!readiness_is_pending(
            &BrowserBackendError::FinancialPolicyDenied
        ));
        assert!(!readiness_is_pending(&BrowserBackendError::ScriptRejected(
            "financial_destination_denied".to_owned()
        )));
        assert!(!readiness_is_pending(
            &BrowserBackendError::SurfaceUnavailable
        ));
    }

    #[test]
    fn navigation_requires_exact_public_origin_grant() {
        let grant = BrowserNavigationGrant::for_resolved_destination(
            "https://example.com/path",
            &["93.184.216.34".parse().expect("public address")],
        )
        .expect("grant");
        assert!(validate_destination("https://example.com/path", &grant).is_ok());
        assert!(matches!(
            validate_destination("https://other.example/path", &grant),
            Err(NavigationError::Network(
                BrowserNetworkError::RedirectDenied
            ))
        ));
        assert!(matches!(
            validate_destination("http://127.0.0.1:8080/", &grant),
            Err(NavigationError::Network(
                BrowserNetworkError::RedirectDenied
            ))
        ));
        for rejected in [
            "about:blank",
            "file:///C:/secret.txt",
            "javascript:alert(1)",
            "/relative",
            "https:///missing-host",
        ] {
            assert!(matches!(
                validate_destination(rejected, &grant),
                Err(NavigationError::InvalidInput) | Err(NavigationError::Network(_))
            ));
        }
    }

    #[test]
    fn ready_timeout_is_bounded() {
        assert!(validate_timeout(Duration::from_millis(1)).is_ok());
        assert!(validate_timeout(Duration::from_secs(120)).is_ok());
        assert_eq!(
            validate_timeout(Duration::ZERO),
            Err(NavigationError::InvalidInput)
        );
        assert_eq!(
            validate_timeout(Duration::from_secs(121)),
            Err(NavigationError::InvalidInput)
        );
    }

    #[test]
    fn dispatched_navigation_or_refresh_failure_is_outcome_unknown() {
        assert_eq!(
            after_navigation_dispatched::<ReadyPage>(Err(NavigationError::TimedOut)),
            Err(NavigationError::OutcomeUnknown)
        );
        assert_eq!(
            after_navigation_dispatched::<ReadyPage>(Err(NavigationError::Session(
                SessionError::LeaseExpired,
            ))),
            Err(NavigationError::OutcomeUnknown)
        );
        assert_eq!(
            after_navigation_dispatched::<ReadyPage>(Err(NavigationError::Cancelled)),
            Err(NavigationError::OutcomeUnknown)
        );
    }

    #[test]
    fn cleanup_is_bounded_and_never_claims_success_after_three_failures() {
        let mut attempts = 0;
        assert_eq!(
            retry_cleanup(|| {
                attempts += 1;
                Err("browser_service.surface_close_failed")
            }),
            Err("browser_service.surface_close_failed")
        );
        assert_eq!(attempts, MAX_CLOSE_ATTEMPTS);
    }

    #[test]
    fn cleanup_stops_after_the_first_confirmed_close() {
        let mut attempts = 0;
        assert!(
            retry_cleanup(|| {
                attempts += 1;
                if attempts == 2 {
                    Ok(())
                } else {
                    Err("browser_service.surface_close_failed")
                }
            })
            .is_ok()
        );
        assert_eq!(attempts, 2);
    }
}
