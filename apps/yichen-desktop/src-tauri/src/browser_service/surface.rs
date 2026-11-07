mod hidden_host;

use std::collections::BTreeMap;
#[cfg(all(feature = "browser-service-real-e2e", windows))]
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use tauri::{AppHandle, Manager, Url, Webview};

use self::hidden_host::{build_service_window, install_request_guard};
use super::network::BrowserNavigationGrant;

const MAX_AUTOMATION_SURFACES: usize = 64;
const AUTOMATION_SURFACE_LABEL_PREFIX: &str = "browser-service-surface-";
static NEXT_AUTOMATION_SURFACE: AtomicU64 = AtomicU64::new(0);
static CONTROLLED_SURFACE_PROCESS_NONCE: OnceLock<Result<String, &'static str>> = OnceLock::new();

pub(crate) struct BrowserAutomationSurfaces {
    profile_directory: PathBuf,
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
    close_confirmed: Arc<SurfaceCloseConfirmation>,
    #[cfg(all(feature = "browser-service-real-e2e", windows))]
    real_e2e_hold_close: bool,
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
}

impl Drop for SurfaceOpenGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.owner.inner.lock() {
            state.in_flight_opens = state.in_flight_opens.saturating_sub(1);
        }
    }
}

pub(crate) struct ServiceSurfaceOpenError {
    pub error: &'static str,
    pub cleanup_browser_instance_id: Option<String>,
    #[allow(
        dead_code,
        reason = "Retained lower-layer surface diagnostic for host adapter compatibility; current host mapping does not read it."
    )]
    pub diagnostic: Option<String>,
}

impl From<&'static str> for ServiceSurfaceOpenError {
    fn from(error: &'static str) -> Self {
        Self {
            error,
            cleanup_browser_instance_id: None,
            diagnostic: None,
        }
    }
}

impl BrowserAutomationSurfaces {
    pub(crate) fn new(profile_directory: PathBuf) -> Self {
        Self {
            profile_directory,
            inner: Mutex::new(SurfaceState::default()),
        }
    }

    pub(crate) async fn open(
        &self,
        app: &AppHandle,
        destination: &str,
        grant: BrowserNavigationGrant,
        beichen_controlled: bool,
    ) -> Result<String, ServiceSurfaceOpenError> {
        let destination_url = validated_destination(destination, &grant)?;
        let (browser_instance_id, shared_grant, open_guard) = self.begin_open(grant, beichen_controlled)?;
        if beichen_controlled {
            if let Err(error) = app.state::<crate::browser::DesktopBrowserState>().register_beichen_surface(
                app, &browser_instance_id, &self.profile_directory, destination, Arc::clone(&shared_grant),
            ) {
                drop(open_guard);
                self.remove(&browser_instance_id)?;
                return Err(error.into());
            }
        }
        let window = build_service_window(
            app,
            &browser_instance_id,
            self.profile_directory.clone(),
            Arc::clone(&shared_grant),
            beichen_controlled,
        )
        .await;

        let created = async {
            let window = window?;
            install_request_guard(&window, shared_grant).await?;
            self.require_active_surface(&browser_instance_id)
                .map_err(ServiceSurfaceOpenError::from)?;
            window
                .navigate(destination_url)
                .map_err(|_| ServiceSurfaceOpenError::from("browser_service.navigation_failed"))?;
            self.require_active_surface(&browser_instance_id)
                .map_err(ServiceSurfaceOpenError::from)
        }
        .await;
        // The guard spans window construction, request-guard installation,
        // both active checks, and navigation.  Cleanup must not observe the
        // surface as settled while any of those steps are still running.
        drop(open_guard);

        if let Err(mut error) = created {
            if self.close(app, &browser_instance_id).is_err() {
                error.error = "browser_service.surface_cleanup_required";
                error.cleanup_browser_instance_id = Some(browser_instance_id);
            }
            return Err(error);
        }

        // Invalidation may have raced with the final active check.  Once the
        // guard is released, close the just-created surface instead of
        // returning a successful handle that cleanup can no longer observe.
        if self.is_closing().map_err(ServiceSurfaceOpenError::from)? {
            if self.close(app, &browser_instance_id).is_err() {
                return Err(ServiceSurfaceOpenError {
                    error: "browser_service.surface_cleanup_required",
                    cleanup_browser_instance_id: Some(browser_instance_id),
                    diagnostic: None,
                });
            }
            return Err(ServiceSurfaceOpenError::from(
                "browser_service.host_invalidated",
            ));
        }
        Ok(browser_instance_id)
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
    ) -> Result<(), &'static str> {
        self.webview(app, browser_instance_id)?
            .reload()
            .map_err(|_| "browser_service.refresh_failed")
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
        let (registered, close_requested, in_flight_opens, confirmation) = {
            let state = self
                .inner
                .lock()
                .map_err(|_| "browser_service.surface_state_unavailable")?;
            #[cfg(all(feature = "browser-service-real-e2e", windows))]
            if state.surfaces.get(browser_instance_id).is_some_and(|record| record.real_e2e_hold_close) {
                return Err("browser_service.real_e2e_held_close");
            }
            (
                state.surfaces.contains_key(browser_instance_id),
                state
                    .surfaces
                    .get(browser_instance_id)
                    .is_some_and(|record| record.close_requested),
                state.in_flight_opens,
                state.surfaces.get(browser_instance_id).map(|record| Arc::clone(&record.close_confirmed)),
            )
        };
        if !registered {
            return if native_surface_exists(app, browser_instance_id) {
                Err("browser_service.surface_cleanup_required")
            } else {
                Ok(())
            };
        }
        let confirmation = confirmation.ok_or("browser_service.surface_cleanup_required")?;
        let controlled = crate::browser::is_beichen_browser_instance_id(browser_instance_id);
        if !close_requested || native_surface_exists(app, browser_instance_id)
            || (controlled && !confirmation.is_confirmed())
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
        if in_flight_opens != 0 || native_surface_exists(app, browser_instance_id)
            || (controlled && !confirmation.is_confirmed())
        {
            return Err("browser_service.surface_cleanup_required");
        }
        if controlled {
            app.state::<crate::browser::DesktopBrowserState>().forget_beichen_surface(
                app, browser_instance_id, &self.profile_directory,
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
        for window in native_windows.values() {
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
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "browser_service.surface_state_unavailable")?;
        if state.closing {
            return Err("browser_service.host_invalidated");
        }
        let class_count = state.surfaces.values().filter(|record| record.beichen_controlled == beichen_controlled).count();
        let class_limit = if beichen_controlled { crate::browser::MAX_BEICHEN_BROWSER_INSTANCES } else { MAX_AUTOMATION_SURFACES };
        if class_count >= class_limit {
            return Err("browser_service.instance_limit_reached");
        }
        let browser_instance_id = next_automation_surface_id(beichen_controlled)?;
        state.in_flight_opens = state
            .in_flight_opens
            .checked_add(1)
            .ok_or("browser_service.instance_limit_reached")?;
        let navigation_grant = Arc::new(Mutex::new(navigation_grant));
        state.surfaces.insert(
            browser_instance_id.clone(),
            SurfaceRecord {
                navigation_grant: Arc::clone(&navigation_grant),
                close_requested: false,
                beichen_controlled,
                close_confirmed: Arc::new(SurfaceCloseConfirmation::default()),
                #[cfg(all(feature = "browser-service-real-e2e", windows))]
                real_e2e_hold_close: false,
            },
        );
        Ok((
            browser_instance_id,
            navigation_grant,
            SurfaceOpenGuard { owner: self },
        ))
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
    if crate::browser::is_beichen_browser_instance_id(browser_instance_id) {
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
    if crate::browser::is_beichen_browser_instance_id(browser_instance_id) {
        crate::browser::surface_label(browser_instance_id)
    } else {
        format!("{AUTOMATION_SURFACE_LABEL_PREFIX}{browser_instance_id}")
    }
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

    #[test]
    fn old_native_close_acknowledgement_cannot_confirm_a_newer_close() {
        let confirmation = SurfaceCloseConfirmation::default();
        confirmation.requested.store(2, Ordering::Release);
        confirmation.completed.store(1, Ordering::Release);
        assert!(!confirmation.is_confirmed());
        confirmation.completed.store(2, Ordering::Release);
        assert!(confirmation.is_confirmed());
    }

    fn grant(destination: &str, address: &str) -> BrowserNavigationGrant {
        BrowserNavigationGrant::for_resolved_destination(
            destination,
            &[address.parse().expect("public address")],
        )
        .expect("navigation grant")
    }

    #[test]
    fn controlled_admission_reserves_three_until_confirmed_cleanup_and_keeps_other_64() {
        let surfaces = BrowserAutomationSurfaces::new(PathBuf::from("synthetic/b7-profile"));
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
        let surfaces = BrowserAutomationSurfaces::new(PathBuf::from("person/browser-profile"));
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
