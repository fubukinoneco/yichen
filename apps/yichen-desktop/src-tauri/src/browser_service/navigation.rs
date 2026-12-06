use std::sync::atomic::AtomicBool;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, Url};
use yichen_contracts::{
    BrowserServiceDisposition, BrowserServiceLeaseRef, BrowserServiceLeaseSnapshot, BrowserServicePageRef,
};

use super::admission::BrowserServiceAdmittedCaller;
use super::backend::{self, BackendPageMeta, BrowserBackendError};
use super::conversation_delivery::{ConversationPageOffers, PageOffer};
use super::network::{BrowserNavigationGrant, BrowserNetworkError};
use super::sessions::{BrowserServiceSessions, PageCommand, ReleaseState, ReleasedPage, SessionError};
use super::settings::{BrowserSiteDecision, BrowserSiteOperation, BrowserSitePolicyStore};
use super::surface::BrowserAutomationSurfaces;
use crate::auth::DesktopIdentityState;
use crate::ipc;
use crate::mode::DesktopModeState;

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
    SitePolicy(BrowserSiteDecision),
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
    policies: &'a BrowserSitePolicyStore,
    ready_timeout: Duration,
    cancelled: &'a AtomicBool,
    trace_id: Option<&'a str>,
}

impl<'a> NavigationContext<'a> {
    pub(crate) fn new(
        app: &'a AppHandle,
        surfaces: &'a BrowserAutomationSurfaces,
        sessions: &'a BrowserServiceSessions,
        policies: &'a BrowserSitePolicyStore,
        ready_timeout: Duration,
        cancelled: &'a AtomicBool,
    ) -> Self {
        Self {
            app,
            surfaces,
            sessions,
            policies,
            ready_timeout,
            cancelled,
            trace_id: None,
        }
    }

    pub(crate) fn with_open_trace(mut self, trace_id: &'a str) -> Self {
        self.trace_id = Some(trace_id);
        self
    }

    pub(super) fn check_live(&self, caller: &BrowserServiceAdmittedCaller) -> Result<(), NavigationError> {
        check_current_owner(self.app, self.surfaces, caller, self.cancelled)?;
        if let Some(scope) = caller.conversation_scope() {
            scope.check_current_beichen(self.app).map_err(NavigationError::Browser)?;
        }
        Ok(())
    }
}

pub(super) fn check_current_owner(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    caller: &BrowserServiceAdmittedCaller,
    cancelled: &AtomicBool,
) -> Result<(), NavigationError> {
    check_operation(caller, cancelled)?;
    let identity = app.state::<DesktopIdentityState>();
    let owner = identity.authenticated_browser_context().map_err(NavigationError::Browser)?;
    if !owner.as_ref().is_some_and(|owner| surfaces.has_owner(owner))
        || !app.state::<DesktopModeState>().personal_browser_available().map_err(NavigationError::Browser)?
        || surfaces.is_closing().map_err(NavigationError::Browser)?
    {
        return Err(NavigationError::Browser("browser_service.host_invalidated"));
    }
    if let Some(scope) = caller.conversation_scope() {
        scope.check_live(&identity).map_err(NavigationError::Browser)?;
    }
    Ok(())
}

pub(crate) fn acquire(
    surfaces: &BrowserAutomationSurfaces,
    sessions: &BrowserServiceSessions,
    caller: &BrowserServiceAdmittedCaller,
    now_unix_ms: u64,
    ttl_ms: u64,
) -> Result<BrowserServiceLeaseSnapshot, NavigationError> {
    // Maintenance owns cleanup. Only global teardown can close admission;
    // unsettled leases/surfaces keep their own slots in the meantime.
    surfaces.while_accepting(|| sessions.acquire(caller, now_unix_ms, ttl_ms))
        .map_err(NavigationError::Browser)?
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
    let NavigationContext { app, surfaces, sessions, ready_timeout, cancelled, trace_id, .. } = context;
    validate_destination(destination, &navigation_grant)?;
    validate_timeout(ready_timeout)?;
    context.check_live(caller)?;
    let preflight_now = ipc::unix_time_ms().map_err(NavigationError::Browser)?;
    let reservation = sessions.reserve_page_open(caller, lease, preflight_now)
        .map_err(NavigationError::Session)?;
    let browser_instance_id = match surfaces.open_scoped(
        app, destination, navigation_grant.clone(), caller, trace_id, &reservation, || {
            context.check_live(caller)?;
            require_current_read_policy(context.policies, destination)?;
            reservation.require_active(caller, ipc::unix_time_ms().map_err(NavigationError::Browser)?)
                .map_err(NavigationError::Session)?;
            check_operation(caller, cancelled)
        },
    ).await {
        Ok(browser_instance_id) => browser_instance_id,
        Err(error) => {
            if error.cleanup_browser_instance_id.is_none() {
                reservation.clear_after_close().map_err(|_| NavigationError::CleanupRequired)?;
            }
            return Err(error.error);
        }
    };
    let pending = match ipc::unix_time_ms().map_err(NavigationError::Browser).and_then(|now|
        reservation.bind_page(caller, &browser_instance_id, now).map_err(NavigationError::Session))
    {
        Ok(pending) => pending,
        Err(_) => {
            close_surface_confirmed(app, surfaces, &browser_instance_id).await
                .map_err(|_| NavigationError::CleanupRequired)?;
            reservation.clear_after_close().map_err(|_| NavigationError::CleanupRequired)?;
            return Err(NavigationError::OutcomeUnknown);
        }
    };
    let prepared = async {
        let page = pending.page();
        let now = ipc::unix_time_ms().map_err(NavigationError::Browser)?;
        let command = sessions.page_command(caller, lease, page, now).map_err(NavigationError::Session)?;
        let _guard = command.command_lock.lock().await;
        context.check_live(caller)?;
        current_page_command(sessions, caller, lease, &command)?;
        let meta = wait_until_ready(app, surfaces, &browser_instance_id, &navigation_grant,
            None, ready_timeout, || check_operation(caller, cancelled)).await?;
        context.check_live(caller)?;
        require_current_read_policy(context.policies, &meta.url)?;
        check_operation(caller, cancelled)?;
        let now = ipc::unix_time_ms().map_err(NavigationError::Browser)?;
        let document_generation = sessions.commit_ready_meta(caller, lease, page, meta.clone(), false, now)
            .map_err(NavigationError::Session)?;
        if let Some(scope) = caller.conversation_scope() {
            surfaces.publish_conversation(app, &browser_instance_id, scope).map_err(NavigationError::Browser)?;
        }
        Ok((meta, document_generation))
    }.await;
    let (meta, document_generation) = after_navigation_dispatched(prepared)?;
    Ok(ReadyPage {
        page: pending.finish(),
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
    validate_destination(destination, &navigation_grant)?;
    change_page(context, caller, lease, page, Some((destination, navigation_grant))).await
}

pub(crate) async fn refresh(
    context: NavigationContext<'_>,
    caller: &BrowserServiceAdmittedCaller,
    lease: &BrowserServiceLeaseRef,
    page: &BrowserServicePageRef,
) -> Result<ReadyPage, NavigationError> {
    change_page(context, caller, lease, page, None).await
}

async fn change_page(
    context: NavigationContext<'_>,
    caller: &BrowserServiceAdmittedCaller,
    lease: &BrowserServiceLeaseRef,
    page: &BrowserServicePageRef,
    destination: Option<(&str, BrowserNavigationGrant)>,
) -> Result<ReadyPage, NavigationError> {
    let NavigationContext { app, surfaces, sessions, policies, ready_timeout, cancelled, .. } = context;
    validate_timeout(ready_timeout)?;
    context.check_live(caller)?;
    let now = ipc::unix_time_ms().map_err(NavigationError::Browser)?;
    let command = sessions
        .page_command(caller, lease, page, now)
        .map_err(NavigationError::Session)?;
    let _command = command.command_lock.lock().await;
    context.check_live(caller)?;
    let current = current_page_command(sessions, caller, lease, &command)?;
    if let Some((url, _)) = &destination {
        require_current_read_policy(policies, url)?;
    } else if let Some(meta) = current.last_meta.as_ref() {
        require_current_read_policy(policies, &meta.url)?;
    } else {
        return Err(NavigationError::Backend(BrowserBackendError::DocumentNotReady));
    }
    let previous = backend::page_meta(app, surfaces, &current.browser_instance_id)
        .await.map_err(NavigationError::Backend)?;
    let navigation_grant = match destination {
        Some((url, grant)) => {
            context.check_live(caller)?;
            dispatch_page_change(sessions, policies, caller, lease, &current, url, cancelled,
                || after_navigation_dispatched(surfaces.navigate(app, &current.browser_instance_id, url, grant.clone())
                    .map_err(NavigationError::Browser)))?;
            grant
        }
        None => {
            let grant = surfaces.navigation_grant(&current.browser_instance_id).map_err(NavigationError::Browser)?;
            validate_destination(&previous.url, &grant)?;
            context.check_live(caller)?;
            dispatch_page_change(sessions, policies, caller, lease, &current, &previous.url, cancelled,
                || surfaces.refresh(app, &current.browser_instance_id, &previous.url))?;
            grant
        }
    };
    let meta = after_navigation_dispatched(
        wait_until_ready(
            app,
            surfaces,
            &current.browser_instance_id,
            &navigation_grant,
            Some(previous.document_token.as_str()),
            ready_timeout,
            || check_operation(caller, cancelled),
        )
        .await,
    )?;
    after_navigation_dispatched(context.check_live(caller))?;
    after_navigation_dispatched(require_current_read_policy(policies, &meta.url))?;
    after_navigation_dispatched(check_operation(caller, cancelled))?;
    after_navigation_dispatched(commit_navigation(sessions, caller, lease, page, current.browser_instance_id, meta))
}

fn commit_navigation(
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

fn check_operation(caller: &BrowserServiceAdmittedCaller, cancelled: &AtomicBool) -> Result<(), NavigationError> {
    caller.check_operation(cancelled).map_err(|disposition| match disposition {
        BrowserServiceDisposition::Cancelled => NavigationError::Cancelled,
        BrowserServiceDisposition::TimedOut => NavigationError::TimedOut,
        _ => NavigationError::Browser("browser_service.clock_unavailable"),
    })
}

fn current_page_command(
    sessions: &BrowserServiceSessions,
    caller: &BrowserServiceAdmittedCaller,
    lease: &BrowserServiceLeaseRef,
    expected: &PageCommand,
) -> Result<PageCommand, NavigationError> {
    let now = ipc::unix_time_ms().map_err(NavigationError::Browser)?;
    sessions.recheck_page_command(caller, lease, expected, now).map_err(NavigationError::Session)
}

// Retain only a destination proven against the ready native tab. This does not
// transfer the model lease or authorize the later user navigation.
pub(super) async fn prepare_conversation_page_offer(
    context: &NavigationContext<'_>,
    caller: &BrowserServiceAdmittedCaller,
    lease: &BrowserServiceLeaseRef,
    page: &BrowserServicePageRef,
    document_generation: u64,
    offers: &ConversationPageOffers,
    before_publish: impl FnOnce() -> Result<(), &'static str>,
) -> Result<PageOffer, NavigationError> {
    let scope = caller.conversation_scope().ok_or(NavigationError::InvalidInput)?;
    context.check_live(caller)?;
    let command = context.sessions.page_command(
        caller, lease, page, ipc::unix_time_ms().map_err(NavigationError::Browser)?,
    ).map_err(NavigationError::Session)?;
    let _guard = command.command_lock.lock().await;
    let current = current_page_command(context.sessions, caller, lease, &command)?;
    let committed = current.last_meta.as_ref().ok_or(NavigationError::InvalidInput)?;
    if document_generation == 0 || current.document_generation != document_generation {
        return Err(NavigationError::Backend(BrowserBackendError::StaleDocument));
    }
    context.check_live(caller)?;
    let observed = tokio::time::timeout(
        context.ready_timeout,
        backend::page_meta(context.app, context.surfaces, &current.browser_instance_id),
    ).await.map_err(|_| NavigationError::TimedOut)?.map_err(NavigationError::Backend)?;
    before_publish().map_err(NavigationError::Browser)?;
    let visible = context.surfaces.webview(context.app, &current.browser_instance_id)
        .map_err(NavigationError::Browser)?.url()
        .map_err(|_| NavigationError::Browser("browser_service.conversation_offer_unavailable"))?;
    if !observed.ready || !committed.ready || observed.document_token != committed.document_token
        || observed.url != committed.url || visible.as_str() != observed.url
    {
        return Err(NavigationError::Backend(BrowserBackendError::StaleDocument));
    }
    require_current_read_policy(context.policies, visible.as_str())?;
    context.check_live(caller)?;
    if current_page_command(context.sessions, caller, lease, &current)?.document_generation != document_generation {
        return Err(NavigationError::Backend(BrowserBackendError::StaleDocument));
    }
    offers.publish(scope, &caller.claim().correlation_ref, visible, Instant::now()).map_err(NavigationError::Browser)
}

pub(super) fn require_current_read_policy(
    policies: &BrowserSitePolicyStore,
    url: &str,
) -> Result<(), NavigationError> {
    let snapshot = policies.snapshot().map_err(NavigationError::Browser)?;
    let decision = snapshot.decision_for_url(url, BrowserSiteOperation::Read);
    if decision != BrowserSiteDecision::Allowed {
        return Err(NavigationError::SitePolicy(decision));
    }
    Ok(())
}

// Run only under the original page lock, and do not yield between the last
// lease/policy/cancel checks and handing the operation to the native backend.
#[allow(clippy::too_many_arguments, reason = "Bind the exact page and URL at the native dispatch point.")]
fn dispatch_page_change(
    sessions: &BrowserServiceSessions,
    policies: &BrowserSitePolicyStore,
    caller: &BrowserServiceAdmittedCaller,
    lease: &BrowserServiceLeaseRef,
    expected: &PageCommand,
    url: &str,
    cancelled: &AtomicBool,
    dispatch: impl FnOnce() -> Result<(), NavigationError>,
) -> Result<(), NavigationError> {
    check_operation(caller, cancelled)?;
    require_current_read_policy(policies, url)?;
    let current = current_page_command(sessions, caller, lease, expected)?;
    if current.document_generation != expected.document_generation {
        return Err(NavigationError::Backend(BrowserBackendError::StaleDocument));
    }
    check_operation(caller, cancelled)?;
    dispatch()
}

pub(super) async fn wait_until_ready(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
    navigation_grant: &BrowserNavigationGrant,
    previous_document: Option<&str>,
    timeout: Duration,
    check_owner: impl Fn() -> Result<(), NavigationError>,
) -> Result<BackendPageMeta, NavigationError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        check_owner()?;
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
        check_owner()?;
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
    use super::super::sessions::tests::caller;
    use super::super::settings::BrowserSitePolicy;
    use std::cell::Cell;
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    const PAGE_URL: &str = "https://example.com/page";

    #[test]
    fn queued_page_change_never_dispatches_after_cancellation_expiry_close_or_policy_revoke() {
        for reason in ["cancel", "expired", "closing", "document", "site", "active"] {
            let root = std::env::temp_dir().join(format!("yichen-browser-queue-{}", ipc::random_hex(12).unwrap()));
            std::fs::create_dir(&root).unwrap();
            let policies = BrowserSitePolicyStore::open(&root).unwrap();
            let sessions = BrowserServiceSessions::new("queue-check").unwrap();
            let owner = caller("caller.service", "subject-a", "operation-a", 1);
            let now = ipc::unix_time_ms().unwrap();
            let (opened_at, ttl) = if reason == "expired" { (now - 100, 1) } else { (now, 60_000) };
            let lease = sessions.acquire(&owner, opened_at, ttl).unwrap().lease;
            let page = sessions.add_page(&owner, &lease, "browser-queued".into(), opened_at).unwrap();
            let queued = sessions.page_command(&owner, &lease, &page, opened_at).unwrap();
            let first = queued.command_lock.try_lock().unwrap();
            let cancelled = AtomicBool::new(false);
            let dispatches = Cell::new(0);
            let mut queued_operation = std::pin::pin!(async {
                let _guard = queued.command_lock.lock().await;
                dispatch_page_change(&sessions, &policies, &owner, &lease, &queued,
                    PAGE_URL, &cancelled, || { dispatches.set(dispatches.get() + 1); Ok(()) })
            });
            let mut context = Context::from_waker(Waker::noop());
            assert!(queued_operation.as_mut().poll(&mut context).is_pending());
            let expected = match reason {
                "cancel" => {
                    cancelled.store(true, Ordering::Release);
                    NavigationError::Cancelled
                }
                "expired" => NavigationError::Session(SessionError::LeaseExpired),
                "closing" => {
                    sessions.begin_page_close(&owner, &lease, &page, "browser-queued", now).unwrap();
                    NavigationError::Session(SessionError::LeaseClosing)
                }
                "document" => {
                    let mut meta = super::super::sessions::tests::ready_meta("new-doc");
                    meta.url = PAGE_URL.to_owned();
                    sessions.commit_ready_meta(&owner, &lease, &page, meta, true, now).unwrap();
                    NavigationError::Backend(BrowserBackendError::StaleDocument)
                }
                "site" => {
                    policies.set_policy(policies.snapshot().unwrap().generation, "https://example.com", BrowserSitePolicy::Denied).unwrap();
                    NavigationError::SitePolicy(BrowserSiteDecision::Denied)
                }
                "active" => {
                    drop(first);
                    assert_eq!(queued_operation.as_mut().poll(&mut context), Poll::Ready(Ok(())));
                    assert_eq!(dispatches.get(), 1);
                    std::fs::remove_dir(&root).unwrap();
                    continue;
                }
                _ => unreachable!(),
            };
            drop(first);
            assert_eq!(queued_operation.as_mut().poll(&mut context), Poll::Ready(Err(expected)));
            assert_eq!(dispatches.get(), 0, "native dispatch on {reason}");
            if reason == "site" {
                std::fs::remove_file(root.join("site-ai-policy.json")).unwrap();
            }
            std::fs::remove_dir(&root).unwrap();
        }
    }

    #[test]
    fn queued_native_run_retirement_preserves_other_page_dispatch() {
        use super::super::admission::{
            BrowserInvocationFence, BrowserServiceAdmissionIssuer, BrowserServiceAuthenticatedCaller,
            BrowserServiceCommandSlice,
        };
        use std::sync::Arc;

        let root = std::env::temp_dir().join(format!("yichen-browser-retire-{}", ipc::random_hex(12).unwrap()));
        std::fs::create_dir(&root).unwrap();
        let policies = BrowserSitePolicyStore::open(&root).unwrap();
        let sessions = BrowserServiceSessions::new("native-retire").unwrap();
        let live = Arc::new(AtomicBool::new(true));
        let witness = Arc::clone(&live);
        let native = BrowserServiceAuthenticatedCaller::from_test_parts(
            "caller.service", "subject-a", "operation-a", 1,
        ).unwrap().with_invocation_fence(BrowserInvocationFence::new(u64::MAX, move || witness.load(Ordering::Acquire)));
        let claim = native.claim().clone();
        let issuer = BrowserServiceAdmissionIssuer::default();
        let authority = issuer.issue(native, BrowserServiceCommandSlice::Navigate);
        let native = issuer.admit(&authority, &claim, BrowserServiceCommandSlice::Navigate).unwrap();
        let sibling = caller("caller.service", "subject-b", "operation-b", 1);
        let now = ipc::unix_time_ms().unwrap();
        let lease_a = sessions.acquire(&native, now, 60_000).unwrap().lease;
        let lease_b = sessions.acquire(&sibling, now, 60_000).unwrap().lease;
        let page_a = sessions.add_page(&native, &lease_a, "browser-a".into(), now).unwrap();
        let page_b = sessions.add_page(&sibling, &lease_b, "browser-b".into(), now).unwrap();
        let queued_a = sessions.page_command(&native, &lease_a, &page_a, now).unwrap();
        let command_b = sessions.page_command(&sibling, &lease_b, &page_b, now).unwrap();
        let cancelled_a = AtomicBool::new(false);
        let cancelled_b = AtomicBool::new(false);
        let first_a = queued_a.command_lock.try_lock().unwrap();
        let count_a = Cell::new(0);
        let count_b = Cell::new(0);
        let mut a = std::pin::pin!(async {
            let _guard = queued_a.command_lock.lock().await;
            dispatch_page_change(&sessions, &policies, &native, &lease_a, &queued_a,
                PAGE_URL, &cancelled_a, || { count_a.set(count_a.get() + 1); Ok(()) })
        });
        let mut context = Context::from_waker(Waker::noop());
        assert!(a.as_mut().poll(&mut context).is_pending());
        let _guard_b = command_b.command_lock.try_lock().unwrap();
        dispatch_page_change(&sessions, &policies, &sibling, &lease_b, &command_b,
            PAGE_URL, &cancelled_b, || { count_b.set(count_b.get() + 1); Ok(()) }).unwrap();
        assert_eq!(count_b.get(), 1);
        live.store(false, Ordering::Release);
        assert!(!cancelled_a.load(Ordering::Acquire));
        drop(first_a);
        assert_eq!(a.as_mut().poll(&mut context), Poll::Ready(Err(NavigationError::Cancelled)));
        assert_eq!(count_a.get(), 0);
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn acquire_ignores_foreign_cleanup_without_reusing_its_capacity() {
        let sessions = BrowserServiceSessions::new("isolated-cleanup").unwrap();
        let surfaces = BrowserAutomationSurfaces::new(crate::browser::BrowserContext {
            person_id: "person-test".into(), device_id: "device-test".into(), identity_directory: "synthetic".into(),
        });
        let a = caller("caller.service", "a", "acquire-a", 1);
        let b = caller("caller.service", "b", "acquire-b", 1);
        let a_lease = acquire(&surfaces, &sessions, &a, 1_000, 1).unwrap().lease;
        let reservation = sessions.reserve_page_open(&a, &a_lease, 1_000).unwrap();
        reservation.attach_surface("unbound-a").unwrap();
        drop(reservation);
        assert_eq!(sessions.unbound_surface_cleanups().unwrap(), ["unbound-a"]);
        assert_eq!(sessions.complete_release(&a_lease), Err(SessionError::CleanupRequired));
        assert!(matches!(acquire(&surfaces, &sessions, &a, 1_002, 100), Err(NavigationError::Session(SessionError::CleanupRequired))));
        let b_lease = acquire(&surfaces, &sessions, &b, 1_002, 100).unwrap().lease;
        assert_ne!(a_lease, b_lease);
        assert!(sessions.reserve_page_open(&b, &b_lease, 1_002).is_ok());
        assert!(matches!(sessions.reserve_page_open(&b, &a_lease, 1_002), Err(SessionError::LeaseUnavailable)));
        assert_eq!(sessions.unbound_surface_cleanups().unwrap(), ["unbound-a"]);
        sessions.confirm_unbound_surface_cleanup("unbound-a").unwrap();
        sessions.complete_release(&a_lease).unwrap();
        let next = acquire(&surfaces, &sessions, &a, 1_003, 100).unwrap().lease;
        assert_ne!(a_lease, next);
        assert!(sessions.snapshot(&b, &b_lease, 1_003).is_ok());
    }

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
