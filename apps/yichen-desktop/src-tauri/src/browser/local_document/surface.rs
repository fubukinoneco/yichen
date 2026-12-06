use std::{cell::RefCell, collections::{BTreeMap, BTreeSet}, rc::Rc, sync::Arc, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{BrowserExecutionState, BrowserSurfaceActionResult};
use yichen_webview_native::{BrowserEnvironmentExitObservation, ClipRect, ClipRegion,
    LOCAL_DOCUMENT_NO_CONNECTIONS, LOCAL_DOCUMENT_SCHEME, LocalDocumentResource,
    LocalDocumentResponse, LocalDocumentView, local_document_author_policy};

use crate::{auth::DesktopIdentityState, component_local_profile_cache::{ProfileCache, ProfileRegistration},
    webview2::SelectedRuntime};

use super::{Document, DocumentLease, UNAVAILABLE};
use super::super::{BrowserSurfacePresentation, DesktopBrowserState, MAIN_WEBVIEW_LABEL,
    SurfaceClipDisposition, chat_scoped::emit_chat_browser_changed, queue_browser_execution_completion};

thread_local! {
    static VIEWS: RefCell<BTreeMap<String, Rc<Surface>>> = const { RefCell::new(BTreeMap::new()) };
    static PROFILES: RefCell<Option<Arc<ProfileCache>>> = const { RefCell::new(None) };
    static RETIRED: RefCell<Vec<RetiredProfile>> = const { RefCell::new(Vec::new()) };
    static CREATING: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
}

struct Creation(String);
impl Creation {
    fn reserve(id: &str) -> Option<Self> {
        CREATING.with(|items| items.borrow_mut().insert(id.to_owned())).then(|| Self(id.to_owned()))
    }
}
impl Drop for Creation {
    fn drop(&mut self) { CREATING.with(|items| { items.borrow_mut().remove(&self.0); }); }
}

struct Surface {
    view: LocalDocumentView,
    lease: Arc<DocumentLease>,
    profile: Arc<ProfileCache>,
    registration: ProfileRegistration,
    exit: RefCell<Option<BrowserEnvironmentExitObservation>>,
}

struct RetiredProfile {
    profile: Arc<ProfileCache>,
    registration: ProfileRegistration,
    exit: BrowserEnvironmentExitObservation,
}

const MAX_UNCONFIRMED_PROFILES: usize = 16;

fn child_profiles(app: &AppHandle) -> Result<Arc<ProfileCache>, &'static str> {
    PROFILES.with(|slot| {
        if let Some(cache) = slot.borrow().as_ref() { return Ok(Arc::clone(cache)); }
        let root = app.path().app_local_data_dir().map_err(|_| UNAVAILABLE)?
            .join("browser-document-profiles");
        let cache = Arc::new(ProfileCache::open(root).map_err(|_| UNAVAILABLE)?);
        *slot.borrow_mut() = Some(Arc::clone(&cache));
        Ok(cache)
    })
}

fn reap_profiles() {
    RETIRED.with(|profiles| {
        profiles.borrow_mut().retain(|row| row.exit.exited_at_unix_ms().is_none_or(|when|
            row.profile.mark_released(&row.registration, when).is_err()));
    });
}

fn maintain_owned_profiles(profile: Arc<ProfileCache>) {
    queue_browser_execution_completion(move || {
        if let Ok(now) = crate::ipc::unix_time_ms() {
            let _ = profile.maintain(now);
        }
    });
}

pub(in super::super) fn retire_on_ui(id: &str) -> Result<(), &'static str> {
    if CREATING.with(|items| items.borrow().contains(id)) {
        return Err("browser.document_cleanup_pending");
    }
    let previous = VIEWS.with(|views| views.borrow().get(id).cloned());
    if let Some(surface) = previous {
        super::model::retire_on_ui(&surface.lease);
        surface.view.close()?;
        VIEWS.with(|views| views.borrow_mut().remove(id));
        let exit = surface.exit.borrow_mut().take();
        if let Some(exit) = exit {
            RETIRED.with(|profiles| profiles.borrow_mut().push(RetiredProfile {
                profile: Arc::clone(&surface.profile), registration: surface.registration.clone(), exit,
            }));
        }
    }
    reap_profiles();
    Ok(())
}

pub(in super::super) fn hide_on_ui(id: &str) -> Result<(), &'static str> {
    VIEWS.with(|views| views.borrow().get(id).map_or(Ok(()), |surface| surface.view.hide()))
}

fn current(app: &AppHandle, lease: &DocumentLease) -> bool {
    lease.live()
        && app.state::<crate::mode::DesktopModeState>().personal_browser_available() == Ok(true)
        && lease.scope.check_live(&app.state::<DesktopIdentityState>()).is_ok()
        && lease.scope.check_current_beichen(app).is_ok()
}

fn response_table(doc: &Document, origin: &str)
    -> Result<BTreeMap<String, (LocalDocumentResource, LocalDocumentResponse)>, &'static str> {
    let html = std::str::from_utf8(&doc.parts[0].bytes).map_err(|_| UNAVAILABLE)?;
    let parsed = dom_query::Document::from(html.trim_start_matches('\u{feff}'));
    let mut scripts = Vec::new();
    let mut styles = Vec::new();
    for node in parsed.select("script:not([src])").nodes() {
        let text = node.text();
        scripts.push(STANDARD.encode(Sha256::digest(text.as_bytes())));
    }
    for node in parsed.select("style").nodes() {
        let text = node.text();
        styles.push(STANDARD.encode(Sha256::digest(text.as_bytes())));
    }
    let mut assets = Vec::new();
    let mut result = BTreeMap::new();
    for part in doc.parts.iter().skip(1) {
        let resource = match part.mime {
            "text/javascript; charset=utf-8" => LocalDocumentResource::Script,
            "text/css; charset=utf-8" => LocalDocumentResource::Style,
            "image/png" | "image/jpeg" | "image/webp" => LocalDocumentResource::Image,
            _ => return Err(UNAVAILABLE),
        };
        assets.push((part.name.as_str(), resource));
    }
    let policy = local_document_author_policy(origin, &assets, &scripts, &styles)?;
    for (i, part) in doc.parts.iter().enumerate() {
        let (resource, rules) = if i == 0 { (LocalDocumentResource::Document, policy.as_str()) }
            else { (assets[i - 1].1, LOCAL_DOCUMENT_NO_CONNECTIONS) };
        let headers = format!(
            "Content-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
             X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n{rules}",
            part.mime, part.bytes.len());
        result.insert(format!("{origin}/{}", part.name), (resource,
            LocalDocumentResponse { headers: headers.into(), bytes: Arc::clone(&part.bytes) }));
    }
    Ok(result)
}

fn create(app: &AppHandle, id: &str, lease: &Arc<DocumentLease>) -> Result<Rc<Surface>, &'static str> {
    reap_profiles();
    if RETIRED.with(|profiles| profiles.borrow().len()) >= MAX_UNCONFIRMED_PROFILES || !current(app, lease) {
        return Err(UNAVAILABLE);
    }
    let parent = app.get_window(MAIN_WEBVIEW_LABEL).ok_or(UNAVAILABLE)?;
    let selected = app.try_state::<SelectedRuntime>().ok_or(UNAVAILABLE)?;
    let profile = child_profiles(app)?;
    maintain_owned_profiles(Arc::clone(&profile));
    let leaf = format!("local-{}", crate::ipc::random_hex(24)?);
    let profile_path = profile.new_profile_path(&leaf).map_err(|_| UNAVAILABLE)?;
    let attempt = (|| {
        std::fs::create_dir(&profile_path).map_err(|_| UNAVAILABLE)?;
        crate::webview2::check_profile(app, &profile_path).map_err(|_| UNAVAILABLE)?;
        let origin = format!("{LOCAL_DOCUMENT_SCHEME}://{}", crate::ipc::random_hex(16)?);
        let source = format!("{origin}/{}", lease.document.display_name);
        let table = response_table(&lease.document, &origin)?;
        let (life_app, life_lease) = (app.clone(), Arc::clone(lease));
        let (event_app, event_id, event_lease) = (app.clone(), id.to_owned(), Arc::clone(lease));
        let (view, exit) = LocalDocumentView::create(
            &parent, &profile_path, selected.bundled_runtime(), &selected.version,
            &origin, &source, move || current(&life_app, &life_lease),
            move |url, kind| table.get(url).filter(|(expected, _)| *expected == kind)
                .map(|(_, value)| LocalDocumentResponse { headers: Arc::clone(&value.headers), bytes: Arc::clone(&value.bytes) }),
            move |ready| {
                let app = event_app.clone();
                let id = event_id.clone();
                let lease = Arc::clone(&event_lease);
                if !ready { lease.retire(); }
                // Never close the originating COM controller in its own event.
                queue_browser_execution_completion(move || {
                    let dispatch = app.clone();
                    let _ = app.run_on_main_thread(move || {
                        if ready {
                            let browser = dispatch.state::<DesktopBrowserState>();
                            let _ = browser.apply_document_current_presentation(&dispatch, &id);
                        } else {
                            let _ = dispatch.state::<DesktopBrowserState>().retire_document_tab(&dispatch, &id);
                        }
                        emit_chat_browser_changed(&dispatch);
                    });
                });
            })?;
        let registration = profile.register_created(&leaf, crate::ipc::unix_time_ms()?).map_err(|_| UNAVAILABLE)?;
        Ok(Rc::new(Surface { view, lease: Arc::clone(lease), profile: Arc::clone(&profile), registration,
            exit: RefCell::new(Some(exit)) }))
    })();
    if attempt.is_err() { let _ = profile.abandon_pending(&leaf); }
    attempt
}

pub(in super::super) fn present_on_ui(app: &AppHandle, id: &str, lease: Arc<DocumentLease>,
    presentation: &BrowserSurfacePresentation, disposition: impl Fn() -> SurfaceClipDisposition)
    -> Result<BrowserSurfaceActionResult, &'static str> {
    let mut surface = VIEWS.with(|views| views.borrow().get(id).cloned());
    if !current(app, &lease) {
        lease.retire();
        retire_on_ui(id)?;
        return Err(UNAVAILABLE);
    }
    if disposition() == SurfaceClipDisposition::Stale {
        return Err(UNAVAILABLE);
    }
    if surface.is_none() && presentation.visible {
        let Some(creation) = Creation::reserve(id) else { return Ok(result(id, false, false)); };
        // The earlier credential check may have passed before a mode/identity
        // transition. Native callbacks repeat it before serving any bytes.
        let new_surface = create(app, id, &lease)?;
        drop(creation);
        VIEWS.with(|views| views.borrow_mut().insert(id.to_owned(), Rc::clone(&new_surface)));
        if !current(app, &lease) {
            retire_on_ui(id)?;
            return Err(UNAVAILABLE);
        }
        if disposition() == SurfaceClipDisposition::Stale {
            // A replacement presentation is authoritative; keep this child's
            // geometry hidden and let the newer token apply after the pump.
            let dispatch = app.clone();
            let id = id.to_owned();
            queue_browser_execution_completion(move || {
                let app = dispatch.clone();
                let _ = dispatch.run_on_main_thread(move || {
                    let _ = app.state::<DesktopBrowserState>().apply_document_current_presentation(&app, &id);
                });
            });
            return Err(UNAVAILABLE);
        }
        surface = Some(new_surface);
    }
    let Some(surface) = surface else {
        return Ok(result(id, false, false));
    };
    if !Arc::ptr_eq(&surface.lease, &lease) { return Err(UNAVAILABLE); }
    let bounds = presentation.bounds;
    let clip = ClipRegion::new(bounds.width, bounds.height, presentation.visible_regions.iter()
        .map(|region| ClipRect { x: region.x, y: region.y, width: region.width, height: region.height }).collect())
        .map_err(|_| UNAVAILABLE)?;
    let visible = surface.view.layout(bounds.x, bounds.y, bounds.width, bounds.height, &clip,
        disposition() == SurfaceClipDisposition::Show)?;
    Ok(result(id, true, visible))
}

fn result(id: &str, attached: bool, visible: bool) -> BrowserSurfaceActionResult {
    BrowserSurfaceActionResult { browser_instance_id: id.to_owned(), attached, visible,
        execution_state: if attached { BrowserExecutionState::Running } else { BrowserExecutionState::Unloaded } }
}

pub(in super::super) fn focus_on_ui(app: &AppHandle, id: &str) -> Result<(), &'static str> {
    let surface = VIEWS.with(|views| views.borrow().get(id).cloned()).ok_or(UNAVAILABLE)?;
    if !current(app, &surface.lease) { return Err(UNAVAILABLE); }
    surface.view.focus()
}

pub(super) fn with_model_view<T>(id: &str, lease: &Arc<DocumentLease>,
    run: impl FnOnce(&LocalDocumentView) -> Result<T, &'static str>) -> Result<T, &'static str> {
    let surface = VIEWS.with(|views| views.borrow().get(id).cloned()).ok_or(UNAVAILABLE)?;
    if !Arc::ptr_eq(&surface.lease, lease) || !lease.live() || !surface.view.ready() { return Err(UNAVAILABLE); }
    run(&surface.view)
}

pub(in super::super) fn after_close(app: &AppHandle) {
    // Bounded delayed cleanup of already-closed controllers, not a poller.
    let delayed = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = delayed.run_on_main_thread(|| {
            reap_profiles();
            PROFILES.with(|cache| {
                if let Some(profile) = cache.borrow().as_ref() { maintain_owned_profiles(Arc::clone(profile)); }
            });
        });
    });
}
