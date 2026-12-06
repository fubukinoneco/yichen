mod hidden_host;

use std::collections::BTreeMap;
#[cfg(all(feature = "browser-service-real-e2e", windows))]
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use tauri::{AppHandle, Manager, Url, Webview};

use self::hidden_host::{build_service_window, install_request_guard};
use super::conversation_scope::ConversationBrowserScope;
use super::network::BrowserNavigationGrant;
use super::navigation::NavigationError;
use super::sessions::PageOpenReservation;
use crate::browser::open_diagnostics::{
    BrowserOpenCaller, BrowserOpenCause, BrowserOpenDiagnostics, BrowserOpenStage,
};
use crate::browser::{BrowserContext, DesktopBrowserState, storage};
use crate::browser::chat_scoped::is_controlled_chat_browser_instance_id;

const MAX_AUTOMATION_SURFACES: usize = 64;
const AUTOMATION_SURFACE_LABEL_PREFIX: &str = "browser-service-surface-";
static NEXT_AUTOMATION_SURFACE: AtomicU64 = AtomicU64::new(0);
static CONTROLLED_SURFACE_PROCESS_NONCE: OnceLock<Result<String, &'static str>> = OnceLock::new();

pub(crate) struct BrowserAutomationSurfaces {
    owner: BrowserContext,
    inner: Mutex<SurfaceState>,
}

#[cfg(all(feature = "browser-service-real-e2e", windows))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BrowserAutomationSurfaceEvidence {
    pub registered_count: usize,
    pub native_window_count: usize,
    pub registry_matches_native: bool,
    pub all_hidden: bool,
    pub all_unfocused: bool,
}

#[derive(Default)]
struct SurfaceState {
    closing: bool,
    in_flight_opens: usize,
    surfaces: BTreeMap<String, SurfaceRecord>,
}

struct SurfaceRecord {
    navigation_grant: Arc<Mutex<BrowserNavigationGrant>>,
    close_requested: bool,
    beichen_controlled: bool,
    conversation_scope: Option<ConversationBrowserScope>,
    delivered_to_user: bool,
    close_confirmed: Arc<SurfaceCloseConfirmation>,
    opening: Arc<AtomicBool>,
    native_creation: Option<Weak<()>>,
    #[cfg(all(feature = "browser-service-real-e2e", windows))]
    real_e2e_hold_close: bool,
}

impl SurfaceRecord {
    fn creation_pending(&self) -> bool {
        self.opening.load(Ordering::Acquire)
            || self.native_creation.as_ref().is_some_and(|permit| permit.strong_count() != 0)
    }

    fn close_confirmed(&self, native_exists: bool, embedded: bool) -> bool {
        !self.creation_pending() && !native_exists
            && (!embedded || self.native_creation.is_none() || self.close_confirmed.is_confirmed())
    }
}

#[derive(Default)]
struct SurfaceCloseConfirmation {
    requested: AtomicU64,
    completed: AtomicU64,
}

impl SurfaceCloseConfirmation {
    fn is_confirmed(&self) -> bool {
        let requested = self.requested.load(Ordering::Acquire);
        requested != 0 && self.completed.load(Ordering::Acquire) == requested
            && self.requested.load(Ordering::Acquire) == requested
    }
}

struct SurfaceOpenGuard<'a> {
    owner: &'a BrowserAutomationSurfaces,
    opening: Arc<AtomicBool>,
}

impl Drop for SurfaceOpenGuard<'_> {
    fn drop(&mut self) {
        self.opening.store(false, Ordering::Release);
        if let Ok(mut state) = self.owner.inner.lock() {
            state.in_flight_opens = state.in_flight_opens.saturating_sub(1);
        }
    }
}

pub(crate) struct ServiceSurfaceOpenError {
    pub error: NavigationError,
    pub cleanup_browser_instance_id: Option<String>,
}

impl From<&'static str> for ServiceSurfaceOpenError {
    fn from(error: &'static str) -> Self {
        Self {
            error: NavigationError::Browser(error),
            cleanup_browser_instance_id: None,
        }
    }
}

impl BrowserAutomationSurfaces {
    pub(crate) fn new(owner: BrowserContext) -> Self {
        Self {
            owner,
            inner: Mutex::new(SurfaceState::default()),
        }
    }

    pub(super) fn has_owner(&self, owner: &BrowserContext) -> bool {
        &self.owner == owner
    }

    pub(super) fn while_accepting<T>(&self, admit: impl FnOnce() -> T) -> Result<T, &'static str> {
        let state = self.inner.lock().map_err(|_| "browser_service.surface_state_unavailable")?;
        if state.closing {
            return Err("browser_service.host_invalidated");
        }
        Ok(admit())
    }

    #[allow(clippy::too_many_arguments, reason = "Private browser open preserves the original caller, slot and navigation proof.")]
    pub(super) async fn open_scoped(
        &self,
        app: &AppHandle,
        destination: &str,
        grant: BrowserNavigationGrant,
        caller: &super::admission::BrowserServiceAdmittedCaller,
        trace_id: Option<&str>,
        reservation: &PageOpenReservation<'_>,
        before_navigation: impl FnOnce() -> Result<(), NavigationError> + Send,
    ) -> Result<String, ServiceSurfaceOpenError> {
        let conversation_scope = caller.conversation_scope();
        let beichen_controlled = conversation_scope.is_none() && caller.is_beichen_controlled();
        self.open_guarded(app, destination, grant, conversation_scope, beichen_controlled,
            Some(reservation), trace_id, before_navigation).await
    }

    /// Opens a new tab with the existing request fence, but without a tool
    /// lease or model-visible page reference. The source page remains separate.
    pub(super) async fn open_user_delivery(
        &self,
        app: &AppHandle,
        scope: &ConversationBrowserScope,
        destination: &str,
        grant: BrowserNavigationGrant,
        before_navigation: impl FnOnce() -> Result<(), NavigationError> + Send,
    ) -> Result<String, ServiceSurfaceOpenError> {
        self.open_guarded(app, destination, grant, Some(scope), false, None, None, before_navigation).await
    }

    #[allow(clippy::too_many_arguments, reason = "Tool and user opens share the same native request fence.")]
    async fn open_guarded(
        &self,
        app: &AppHandle,
        destination: &str,
        grant: BrowserNavigationGrant,
        conversation_scope: Option<&ConversationBrowserScope>,
        beichen_controlled: bool,
        reservation: Option<&PageOpenReservation<'_>>,
        trace_id: Option<&str>,
        before_navigation: impl FnOnce() -> Result<(), NavigationError> + Send,
    ) -> Result<String, ServiceSurfaceOpenError> {
        let destination_url = validated_destination(destination, &grant)?;
        let diagnostic = BrowserOpenDiagnostics {
            app: Some(app),
            caller: if beichen_controlled {
                BrowserOpenCaller::BeichenControlled
            } else {
                BrowserOpenCaller::BrowserService
            },
            trace_id,
        };
        let reserved = if let Some(scope) = conversation_scope {
            scope.check_live(&app.state::<crate::auth::DesktopIdentityState>())?;
            let browser = app.state::<DesktopBrowserState>();
            let id = if reservation.is_some() {
                browser.reserve_conversation_tab(&self.owner, scope, destination)?
            } else {
                browser.reserve_retained_page(&self.owner, scope, &destination_url.origin().ascii_serialization())?
            };
            Some((id, scope))
        } else {
            None
        };
        let registered = match &reserved {
            Some((id, scope)) => self.begin_open_owned(grant, false, Some((id, scope, reservation.is_none()))),
            None => self.begin_open(grant, beichen_controlled),
        };
        let (browser_instance_id, shared_grant, open_guard) = match registered {
            Ok(registered) => registered,
            Err(error) => {
                if let Some((id, scope)) = &reserved {
                    app.state::<DesktopBrowserState>()
                        .forget_conversation_tab(app, &self.owner, id, scope)?;
                }
                return Err(error.into());
            }
        };
        if let Some(reservation) = reservation
            && let Err(error) = reservation.attach_surface(&browser_instance_id)
        {
            drop(open_guard);
            if self.close(app, &browser_instance_id).is_err() {
                return Err(ServiceSurfaceOpenError {
                    error: NavigationError::CleanupRequired,
                    cleanup_browser_instance_id: Some(browser_instance_id),
                });
            }
            return Err(ServiceSurfaceOpenError {
                error: NavigationError::Session(error),
                cleanup_browser_instance_id: None,
            });
        }
        let profile = match storage::open_profile(&self.owner) {
            Ok(profile) => profile,
            Err(error) => {
                let error = diagnostic.fail(BrowserOpenStage::ProfileStorage, error);
                drop(open_guard);
                return Err(self.settle_failed_open(app, browser_instance_id, error.into()));
            }
        };
        if beichen_controlled {
            if let Err(error) = app.state::<crate::browser::DesktopBrowserState>().register_beichen_surface(
                app, &browser_instance_id, &self.owner, destination, Arc::clone(&shared_grant),
            ) {
                drop(open_guard);
                return Err(self.settle_failed_open(app, browser_instance_id, error.into()));
            }
        }
        let native_creation = match self.begin_native_creation(&browser_instance_id) {
            Ok(native_creation) => native_creation,
            Err(error) => {
                drop(open_guard);
                return Err(self.settle_failed_open(app, browser_instance_id, error.into()));
            }
        };
        let window = build_service_window(
            app,
            &browser_instance_id,
            &profile,
            Arc::clone(&shared_grant),
            beichen_controlled || conversation_scope.is_some(),
            diagnostic,
            native_creation,
        )
        .await;

        let created = async {
            let window = window?;
            install_request_guard(&window, shared_grant).await.map_err(|error| {
                if let NavigationError::Browser(code) = &error.error {
                    diagnostic.fail(BrowserOpenStage::RequestGuard, *code);
                }
                error
            })?;
            self.require_active_surface(&browser_instance_id)
                .map_err(ServiceSurfaceOpenError::from)?;
            before_navigation().map_err(|error| ServiceSurfaceOpenError {
                error,
                cleanup_browser_instance_id: None,
            })?;
            window
                .navigate(destination_url)
                .map_err(|error| {
                    diagnostic.fail(
                        BrowserOpenStage::InitialNavigation,
                        BrowserOpenCause::tauri("browser_service.navigation_failed", &error),
                    );
                    ServiceSurfaceOpenError { error: NavigationError::OutcomeUnknown, cleanup_browser_instance_id: None }
                })?;
            self.require_active_surface(&browser_instance_id)
                .map_err(|_| ServiceSurfaceOpenError { error: NavigationError::OutcomeUnknown, cleanup_browser_instance_id: None })
        }
        .await;
        // The guard spans window construction, request-guard installation,
        // both active checks, and navigation.  Cleanup must not observe the
        // surface as settled while any of those steps are still running.
        drop(open_guard);

        if let Err(error) = created {
            return Err(self.settle_failed_open(app, browser_instance_id, error));
        }

        // Invalidation may have raced with the final active check.  Once the
        // guard is released, close the just-created surface instead of
        // returning a successful handle that cleanup can no longer observe.
        if !matches!(self.is_closing(), Ok(false)) {
            return Err(self.settle_failed_open(app, browser_instance_id, ServiceSurfaceOpenError {
                error: NavigationError::OutcomeUnknown,
                cleanup_browser_instance_id: None,
            }));
        }
        Ok(browser_instance_id)
    }

    fn settle_failed_open(
        &self,
        app: &AppHandle,
        browser_instance_id: String,
        mut error: ServiceSurfaceOpenError,
    ) -> ServiceSurfaceOpenError {
        if self.close(app, &browser_instance_id).is_err() {
            error.error = NavigationError::CleanupRequired;
            error.cleanup_browser_instance_id = Some(browser_instance_id);
        }
        error
    }

    pub(super) fn publish_conversation(
        &self,
        app: &AppHandle,
        browser_instance_id: &str,
        scope: &ConversationBrowserScope,
    ) -> Result<(), &'static str> {
        scope.check_current_beichen(app)?;
        self.require_active_surface(browser_instance_id)?;
        app.state::<DesktopBrowserState>()
            .publish_conversation_tab(app, &self.owner, browser_instance_id, scope)
    }

    pub(crate) fn navigate(
        &self,
        app: &AppHandle,
        browser_instance_id: &str,
        destination: &str,
        grant: BrowserNavigationGrant,
    ) -> Result<(), &'static str> {
        let destination_url = validated_destination(destination, &grant)?;
        let shared = self.navigation_grant_handle(browser_instance_id)?;
        let previous = {
            let mut current = shared
                .lock()
                .map_err(|_| "browser_service.surface_state_unavailable")?;
            std::mem::replace(&mut *current, grant)
        };
        let result = self
            .webview(app, browser_instance_id)?
            .navigate(destination_url)
            .map_err(|_| "browser_service.navigation_failed");
        if result.is_err()
            && let Ok(mut current) = shared.lock()
        {
            *current = previous;
        }
        result
    }

    pub(crate) fn refresh(
        &self,
        app: &AppHandle,
        browser_instance_id: &str,
        expected_url: &str,
    ) -> Result<(), NavigationError> {
        let webview = self.webview(app, browser_instance_id).map_err(NavigationError::Browser)?;
        let url = webview.url().map_err(|_| NavigationError::Browser("browser_service.surface_unavailable"))?;
        if url.as_str() != expected_url {
            return Err(NavigationError::Backend(super::backend::BrowserBackendError::StaleDocument));
        }
        webview.reload().map_err(|_| NavigationError::OutcomeUnknown)
    }

    pub(crate) fn navigation_grant(
        &self,
        browser_instance_id: &str,
    ) -> Result<BrowserNavigationGrant, &'static str> {
        self.navigation_grant_handle(browser_instance_id)?
            .lock()
            .map_err(|_| "browser_service.surface_state_unavailable")
            .map(|grant| grant.clone())
    }

    pub(crate) fn close(
        &self,
        app: &AppHandle,
        browser_instance_id: &str,
    ) -> Result<(), &'static str> {
        let registered = {
            let state = self
                .inner
                .lock()
                .map_err(|_| "browser_service.surface_state_unavailable")?;
            #[cfg(all(feature = "browser-service-real-e2e", windows))]
            if state.surfaces.get(browser_instance_id).is_some_and(|record| record.real_e2e_hold_close) {
                return Err("browser_service.real_e2e_held_close");
            }
            if let Some(record) = state.surfaces.get(browser_instance_id) {
                if record.creation_pending() {
                    return Err("browser_service.surface_cleanup_required");
                }
                Some((record.close_requested, Arc::clone(&record.close_confirmed),
                    record.conversation_scope.clone(), record.native_creation.is_some()))
            } else {
                None
            }
        };
        let Some((close_requested, confirmation, conversation_scope, creation_queued)) = registered else {
            return if native_surface_exists(app, browser_instance_id) {
                Err("browser_service.surface_cleanup_required")
            } else {
                Ok(())
            };
        };
        let embedded = is_embedded_surface(browser_instance_id);
        if (creation_queued && (!close_requested || (embedded && !confirmation.is_confirmed())))
            || native_surface_exists(app, browser_instance_id)
        {
            close_surface_window(app, browser_instance_id, Arc::clone(&confirmation))?;
            let mut state = self
                .inner
                .lock()
                .map_err(|_| "browser_service.surface_state_unavailable")?;
            if let Some(record) = state.surfaces.get_mut(browser_instance_id) {
                record.close_requested = true;
            }
        }
        // `WebviewWindow::close` only posts CloseRequested. Keep the record
        // until a later poll observes that the native object is actually gone;
        // otherwise a person/profile switch could lose its cleanup obligation.
        let native_exists = native_surface_exists(app, browser_instance_id);
        let confirmed = self.inner.lock().map_err(|_| "browser_service.surface_state_unavailable")?
            .surfaces.get(browser_instance_id)
            .map_or(!native_exists, |record| record.close_confirmed(native_exists, embedded));
        if !confirmed {
            return Err("browser_service.surface_cleanup_required");
        }
        if let Some(scope) = &conversation_scope {
            app.state::<DesktopBrowserState>().forget_conversation_tab(
                app, &self.owner, browser_instance_id, scope,
            )?;
        } else if crate::browser::is_beichen_browser_instance_id(browser_instance_id) {
            app.state::<crate::browser::DesktopBrowserState>().forget_beichen_surface(
                app, browser_instance_id, &self.owner,
            )?;
        }
        self.remove(browser_instance_id)
    }

    pub(crate) fn close_all(&self, app: &AppHandle) -> Result<(), &'static str> {
        let (browser_instance_ids, in_flight_opens) = {
            let mut state = self
                .inner
                .lock()
                .map_err(|_| "browser_service.surface_state_unavailable")?;
            state.closing = true;
            (
                state.surfaces.keys().cloned().collect::<Vec<_>>(),
                state.in_flight_opens,
            )
        };
        let mut first_error = None;
        for browser_instance_id in browser_instance_ids {
            if let Err(error) = self.close(app, &browser_instance_id) {
                first_error.get_or_insert(error);
            }
        }
        // A WebView build may need the Tauri thread running this cleanup. Do
        // not block it; retain ownership and require a later cleanup retry.
        if in_flight_opens != 0 {
            first_error.get_or_insert("browser_service.surface_cleanup_required");
        }
        first_error.map_or(Ok(()), Err)
    }

    pub(crate) fn cleanup_complete(&self) -> Result<bool, &'static str> {
        let state = self
            .inner
            .lock()
            .map_err(|_| "browser_service.surface_state_unavailable")?;
        Ok(state.closing && state.in_flight_opens == 0 && state.surfaces.is_empty())
    }

    pub(crate) fn is_closing(&self) -> Result<bool, &'static str> {
        self.inner
            .lock()
            .map_err(|_| "browser_service.surface_state_unavailable")
            .map(|state| state.closing)
    }

    pub(super) fn contains(&self, browser_instance_id: &str) -> Result<bool, &'static str> {
        Ok(self.inner.lock().map_err(|_| "browser_service.surface_state_unavailable")?
            .surfaces.contains_key(browser_instance_id))
    }

    pub(super) fn is_user_delivery(
        &self,
        browser_instance_id: &str,
        scope: &ConversationBrowserScope,
    ) -> Result<bool, &'static str> {
        let state = self.inner.lock().map_err(|_| "browser_service.surface_state_unavailable")?;
        Ok(state.surfaces.get(browser_instance_id).is_some_and(|record|
            record.delivered_to_user && record.conversation_scope.as_ref() == Some(scope)))
    }

    pub(super) fn conversation_surface_ids(
        &self,
        scope: &ConversationBrowserScope,
    ) -> Result<Vec<String>, &'static str> {
        let state = self.inner.lock().map_err(|_| "browser_service.surface_state_unavailable")?;
        Ok(state.surfaces.iter()
            .filter(|(_, record)| record.conversation_scope.as_ref() == Some(scope))
            .map(|(id, _)| id.clone())
            .collect())
    }

    #[cfg(all(feature = "browser-service-real-e2e", windows))]
    pub(super) fn real_e2e_hold_close(&self, browser_instance_id: &str, hold: bool) -> Result<(), &'static str> {
        let mut state = self.inner.lock().map_err(|_| "browser_service.surface_state_unavailable")?;
        let record = state.surfaces.get_mut(browser_instance_id)
            .filter(|record| record.beichen_controlled)
            .ok_or("browser_service.surface_unavailable")?;
        record.real_e2e_hold_close = hold;
        Ok(())
    }

    #[cfg(all(feature = "browser-service-real-e2e", windows))]
    pub(crate) fn real_e2e_automation_windows_pending(app: &AppHandle) -> bool {
        // A CloseRequested window can lose its native getters before Tauri
        // processes Destroyed and removes its manager entries.
        app.windows().keys().any(|label| label.starts_with(AUTOMATION_SURFACE_LABEL_PREFIX))
            || app.webviews().keys().any(|label| label.starts_with(AUTOMATION_SURFACE_LABEL_PREFIX))
    }

    #[cfg(all(feature = "browser-service-real-e2e", windows))]
    pub(crate) fn real_e2e_evidence(
        &self,
        app: &AppHandle,
    ) -> Result<BrowserAutomationSurfaceEvidence, &'static str> {
        let registered_labels = self
            .inner
            .lock()
            .map_err(|_| "browser_service.surface_state_unavailable")?
            .surfaces
            .keys()
            .map(|browser_instance_id| surface_label(browser_instance_id))
            .collect::<BTreeSet<_>>();
        let native_windows = app
            .webview_windows()
            .into_iter()
            .filter(|(label, _)| label.starts_with(AUTOMATION_SURFACE_LABEL_PREFIX))
            .collect::<BTreeMap<_, _>>();
        let native_labels = native_windows.keys().cloned().collect::<BTreeSet<_>>();
        let mut all_hidden = true;
        let mut all_unfocused = true;
        for (label, window) in &native_windows {
            if !registered_labels.contains(label) {
                continue;
            }
            all_hidden &= !window
                .is_visible()
                .map_err(|_| "browser_service.real_e2e_window_state_unavailable")?;
            all_unfocused &= !window
                .is_focused()
                .map_err(|_| "browser_service.real_e2e_window_state_unavailable")?;
        }
        Ok(BrowserAutomationSurfaceEvidence {
            registered_count: registered_labels.len(),
            native_window_count: native_labels.len(),
            registry_matches_native: registered_labels == native_labels,
            all_hidden,
            all_unfocused,
        })
    }

    fn begin_open(
        &self,
        navigation_grant: BrowserNavigationGrant,
        beichen_controlled: bool,
    ) -> Result<
        (
            String,
            Arc<Mutex<BrowserNavigationGrant>>,
            SurfaceOpenGuard<'_>,
        ),
        &'static str,
    > {
        self.begin_open_owned(navigation_grant, beichen_controlled, None)
    }

    fn begin_open_owned(
        &self,
        navigation_grant: BrowserNavigationGrant,
        beichen_controlled: bool,
        conversation: Option<(&str, &ConversationBrowserScope, bool)>,
    ) -> Result<(String, Arc<Mutex<BrowserNavigationGrant>>, SurfaceOpenGuard<'_>), &'static str> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "browser_service.surface_state_unavailable")?;
        if state.closing {
            return Err("browser_service.host_invalidated");
        }
        let browser_instance_id = if let Some((id, _, _)) = conversation {
            if !is_controlled_chat_browser_instance_id(id) {
                return Err("browser_service.conversation_scope_invalid");
            }
            id.to_owned()
        } else {
            let class_count = state.surfaces.values().filter(|record| {
                record.conversation_scope.is_none() && record.beichen_controlled == beichen_controlled
            }).count();
            let class_limit = if beichen_controlled { crate::browser::MAX_BEICHEN_BROWSER_INSTANCES } else { MAX_AUTOMATION_SURFACES };
            if class_count >= class_limit {
                return Err("browser_service.instance_limit_reached");
            }
            next_automation_surface_id(beichen_controlled)?
        };
        if state.surfaces.contains_key(&browser_instance_id) {
            return Err("browser_service.instance_limit_reached");
        }
        state.in_flight_opens = state
            .in_flight_opens
            .checked_add(1)
            .ok_or("browser_service.instance_limit_reached")?;
        let opening = Arc::new(AtomicBool::new(true));
        let navigation_grant = Arc::new(Mutex::new(navigation_grant));
        state.surfaces.insert(
            browser_instance_id.clone(),
            SurfaceRecord {
                navigation_grant: Arc::clone(&navigation_grant),
                close_requested: false,
                beichen_controlled,
                conversation_scope: conversation.map(|(_, scope, _)| scope.clone()),
                delivered_to_user: conversation.is_some_and(|(_, _, delivered)| delivered),
                close_confirmed: Arc::new(SurfaceCloseConfirmation::default()),
                opening: Arc::clone(&opening),
                native_creation: None,
                #[cfg(all(feature = "browser-service-real-e2e", windows))]
                real_e2e_hold_close: false,
            },
        );
        Ok((
            browser_instance_id,
            navigation_grant,
            SurfaceOpenGuard { owner: self, opening },
        ))
    }

    fn begin_native_creation(&self, browser_instance_id: &str) -> Result<Arc<()>, &'static str> {
        let mut state = self.inner.lock().map_err(|_| "browser_service.surface_state_unavailable")?;
        if state.closing {
            return Err("browser_service.host_invalidated");
        }
        let record = state.surfaces.get_mut(browser_instance_id).ok_or("browser_service.surface_unavailable")?;
        if record.native_creation.is_some() || !record.opening.load(Ordering::Acquire) {
            return Err("browser_service.surface_unavailable");
        }
        let permit = Arc::new(());
        record.native_creation = Some(Arc::downgrade(&permit));
        Ok(permit)
    }

    fn navigation_grant_handle(
        &self,
        browser_instance_id: &str,
    ) -> Result<Arc<Mutex<BrowserNavigationGrant>>, &'static str> {
        let state = self
            .inner
            .lock()
            .map_err(|_| "browser_service.surface_state_unavailable")?;
        if state.closing {
            return Err("browser_service.host_invalidated");
        }
        state
            .surfaces
            .get(browser_instance_id)
            .map(|record| Arc::clone(&record.navigation_grant))
            .ok_or("browser_service.surface_unavailable")
    }

    fn require_active_surface(&self, browser_instance_id: &str) -> Result<(), &'static str> {
        let state = self
            .inner
            .lock()
            .map_err(|_| "browser_service.surface_state_unavailable")?;
        if state.closing {
            return Err("browser_service.host_invalidated");
        }
        state
            .surfaces
            .contains_key(browser_instance_id)
            .then_some(())
            .ok_or("browser_service.surface_unavailable")
    }

    pub(crate) fn webview(
        &self,
        app: &AppHandle,
        browser_instance_id: &str,
    ) -> Result<Webview<tauri::Wry>, &'static str> {
        let state = self
            .inner
            .lock()
            .map_err(|_| "browser_service.surface_state_unavailable")?;
        if state.closing {
            return Err("browser_service.host_invalidated");
        }
        if !state.surfaces.contains_key(browser_instance_id) {
            return Err("browser_service.surface_unavailable");
        }
        app.get_webview(&surface_label(browser_instance_id))
            .ok_or("browser_service.surface_unavailable")
    }

    fn remove(&self, browser_instance_id: &str) -> Result<(), &'static str> {
        self.inner
            .lock()
            .map_err(|_| "browser_service.surface_state_unavailable")?
            .surfaces
            .remove(browser_instance_id);
        Ok(())
    }
}

fn validated_destination(
    destination: &str,
    grant: &BrowserNavigationGrant,
) -> Result<Url, &'static str> {
    let url = destination
        .parse::<Url>()
        .map_err(|_| "browser_service.navigation_failed")?;
    if !matches!(url.scheme(), "http" | "https") || grant.validate_navigation(&url).is_err() {
        return Err("browser_service.navigation_denied");
    }
    Ok(url)
}

fn close_surface_window(app: &AppHandle, browser_instance_id: &str, confirmation: Arc<SurfaceCloseConfirmation>) -> Result<(), &'static str> {
    let label = surface_label(browser_instance_id);
    if is_embedded_surface(browser_instance_id) {
        let generation = confirmation.requested.fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| value.checked_add(1))
            .map_err(|_| "browser_service.surface_close_failed")? + 1;
        if let Some(webview) = app.get_webview(&label) {
            webview.close().map_err(|_| "browser_service.surface_close_failed")?;
        }
        // Tauri removes the manager entry before the runtime destroys a child.
        // Dispatch from a worker so this acknowledgement follows the queued
        // native Close message, including when invalidation runs on the UI thread.
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = app.run_on_main_thread(move || {
                if confirmation.requested.load(Ordering::Acquire) == generation {
                    confirmation.completed.store(generation, Ordering::Release);
                }
            });
        });
        return Ok(());
    }
    if let Some(window) = app.get_webview_window(&label) {
        window
            .close()
            .map_err(|_| "browser_service.surface_close_failed")?;
    } else if let Some(webview) = app.get_webview(&label) {
        webview
            .close()
            .map_err(|_| "browser_service.surface_close_failed")?;
    }
    Ok(())
}

fn native_surface_exists(app: &AppHandle, browser_instance_id: &str) -> bool {
    let label = surface_label(browser_instance_id);
    app.get_webview_window(&label).is_some() || app.get_webview(&label).is_some()
}

fn surface_label(browser_instance_id: &str) -> String {
    if is_embedded_surface(browser_instance_id) {
        crate::browser::surface_label(browser_instance_id)
    } else {
        format!("{AUTOMATION_SURFACE_LABEL_PREFIX}{browser_instance_id}")
    }
}

fn is_embedded_surface(browser_instance_id: &str) -> bool {
    crate::browser::is_beichen_browser_instance_id(browser_instance_id)
        || is_controlled_chat_browser_instance_id(browser_instance_id)
}

fn next_automation_surface_id(beichen_controlled: bool) -> Result<String, &'static str> {
    let process_nonce = if beichen_controlled {
        Some(CONTROLLED_SURFACE_PROCESS_NONCE.get_or_init(|| crate::ipc::random_hex(12))
            .as_ref().map_err(|_| "browser_service.instance_identity_unavailable")?)
    } else { None };
    NEXT_AUTOMATION_SURFACE
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_add(1)
        })
        .map_err(|_| "browser_service.instance_limit_reached")?
        .checked_add(1)
        .map(|value| match process_nonce {
            Some(nonce) => format!("{}{nonce}-{value:016x}", crate::browser::BEICHEN_BROWSER_INSTANCE_PREFIX),
            None => format!("automation-page-{value:016x}"),
        })
        .ok_or("browser_service.instance_limit_reached")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surfaces() -> BrowserAutomationSurfaces {
        BrowserAutomationSurfaces::new(BrowserContext {
            person_id: "synthetic-person".to_owned(),
            device_id: "synthetic-device".to_owned(),
            identity_directory: "synthetic/synthetic-person".into(),
        })
    }

    #[test]
    fn old_native_close_acknowledgement_cannot_confirm_a_newer_close() {
        let confirmation = SurfaceCloseConfirmation::default();
        confirmation.requested.store(2, Ordering::Release);
        confirmation.completed.store(1, Ordering::Release);
        assert!(!confirmation.is_confirmed());
        confirmation.completed.store(2, Ordering::Release);
        assert!(confirmation.is_confirmed());
    }

    #[test]
    fn late_create_after_request_drop_keeps_exact_surface_slot_until_native_close_ack() {
        let surfaces = surfaces();
        let (a, _, request) = surfaces.begin_open(grant("https://example.com/", "93.184.216.34"), true).unwrap();
        let queued_ui_create = surfaces.begin_native_creation(&a).unwrap();
        let (b, _, sibling_request) = surfaces.begin_open(grant("https://example.com/", "93.184.216.34"), true).unwrap();
        drop(sibling_request);
        drop(request);
        let native_confirmation = {
            let state = surfaces.inner.lock().unwrap();
            let a = &state.surfaces[&a];
            let b = &state.surfaces[&b];
            assert!(a.creation_pending());
            assert!(!a.close_confirmed(false, true));
            assert!(b.close_confirmed(false, true), "A cannot block a different surface's close");
            Arc::clone(&a.close_confirmed)
        };
        // Native creation now ran (or its callback dropped on dispatch error).
        drop(queued_ui_create);
        let state = surfaces.inner.lock().unwrap();
        let a = &state.surfaces[&a];
        assert!(!a.creation_pending());
        assert!(!a.close_confirmed(true, true));
        assert!(!a.close_confirmed(false, true));
        native_confirmation.requested.store(2, Ordering::Release);
        native_confirmation.completed.store(1, Ordering::Release);
        assert!(!a.close_confirmed(false, true));
        native_confirmation.completed.store(2, Ordering::Release);
        assert!(a.close_confirmed(false, true));
    }

    fn grant(destination: &str, address: &str) -> BrowserNavigationGrant {
        BrowserNavigationGrant::for_resolved_destination(
            destination,
            &[address.parse().expect("public address")],
        )
        .expect("navigation grant")
    }

    #[test]
    fn retained_surface_has_the_original_scope_but_is_not_the_tool_surface() {
        let surfaces = surfaces();
        let scope = crate::browser_service::test_native_beichen_scope("261113134256", 7);
        for (id, delivered) in [("chat-browser-workbench-tool", false), ("chat-browser-workbench-kept", true)] {
            let (_, _, guard) = surfaces.begin_open_owned(grant("https://example.com/", "93.184.216.34"),
                false, Some((id, &scope, delivered))).unwrap();
            drop(guard);
            assert_eq!(surfaces.is_user_delivery(id, &scope).unwrap(), delivered);
            let next_generation = crate::browser_service::test_native_beichen_scope("261113134256", 8);
            assert!(!surfaces.is_user_delivery(id, &next_generation).unwrap());
        }
        assert_eq!(surfaces.conversation_surface_ids(&scope).unwrap().len(), 2);
    }

    #[test]
    fn controlled_admission_reserves_three_until_confirmed_cleanup_and_keeps_other_64() {
        let surfaces = surfaces();
        let scoped_id = "chat-browser-workbench-test";
        let scope = crate::browser_service::test_conversation_scope();
        let (id, _, guard) = surfaces.begin_open_owned(
            grant("https://example.com/", "93.184.216.34"), false, Some((scoped_id, &scope, false)),
        ).unwrap();
        assert_eq!(id, scoped_id);
        assert_eq!(surface_label(&id), crate::browser::surface_label(&id));
        drop(guard);
        let mut controlled = Vec::new();
        for _ in 0..3 {
            let (id, _, guard) = surfaces.begin_open(grant("https://example.com/", "93.184.216.34"), true).unwrap();
            assert!(crate::browser::is_beichen_browser_instance_id(&id));
            assert_eq!(surface_label(&id), crate::browser::surface_label(&id));
            controlled.push(id);
            drop(guard);
        }
        // A close request/failed build cannot release admission by itself.
        surfaces.inner.lock().unwrap().surfaces.get_mut(&controlled[0]).unwrap().close_requested = true;
        assert!(matches!(surfaces.begin_open(grant("https://example.com/", "93.184.216.34"), true), Err("browser_service.instance_limit_reached")));
        for _ in 0..MAX_AUTOMATION_SURFACES {
            let (_, _, guard) = surfaces.begin_open(grant("https://example.com/", "93.184.216.34"), false).unwrap();
            drop(guard);
        }
        assert!(matches!(surfaces.begin_open(grant("https://example.com/", "93.184.216.34"), false), Err("browser_service.instance_limit_reached")));
        // This tests the registry's confirmed-removal primitive, not native destruction.
        surfaces.remove(&controlled[0]).unwrap();
        let (_, _, guard) = surfaces.begin_open(grant("https://example.com/", "93.184.216.34"), true).unwrap();
        drop(guard);
    }

    #[test]
    fn open_guard_covers_final_active_check_and_delays_cleanup_completion() {
        let surfaces = surfaces();
        let (page, _, open_guard) = surfaces
            .begin_open(grant("https://example.com/", "93.184.216.34"), false)
            .expect("register service page");

        assert!(page.starts_with("automation-page-"));
        assert!(surface_label(&page).starts_with(AUTOMATION_SURFACE_LABEL_PREFIX));
        assert!(surfaces.require_active_surface(&page).is_ok());
        assert_eq!(
            surfaces
                .inner
                .lock()
                .expect("surface state")
                .in_flight_opens,
            1
        );
        assert!(!surfaces.cleanup_complete().expect("cleanup state"));
        assert!(!surfaces.is_closing().expect("surface lifecycle"));

        // This is the point after the final active check but before the
        // asynchronous open has released its guard.
        assert!(surfaces.require_active_surface(&page).is_ok());
        surfaces.inner.lock().expect("surface state").closing = true;
        assert!(surfaces.is_closing().expect("surface lifecycle"));
        assert_eq!(surfaces.while_accepting(|| panic!("teardown admitted a new lease")),
            Err::<(), _>("browser_service.host_invalidated"));
        assert_eq!(
            surfaces.require_active_surface(&page),
            Err("browser_service.host_invalidated")
        );
        drop(open_guard);
        assert_eq!(
            surfaces
                .inner
                .lock()
                .expect("surface state")
                .in_flight_opens,
            0
        );
        assert!(!surfaces.cleanup_complete().expect("cleanup state"));

        surfaces.remove(&page).expect("remove service page");
        surfaces
            .remove(&page)
            .expect("repeated removal remains idempotent");
        assert!(surfaces.cleanup_complete().expect("cleanup state"));

        assert!(matches!(
            surfaces.begin_open(grant("https://example.com/", "93.184.216.34"), false),
            Err("browser_service.host_invalidated")
        ));
    }
}
