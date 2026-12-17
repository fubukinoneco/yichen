//! Native project-page display. The trusted Tauri renderer never receives author bytes.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};
use tauri::{AppHandle, Manager, Webview};
use yichen_component_realm::ProjectPageAssets;
use yichen_contracts::{BrowserSurfaceBounds, BrowserSurfaceRegion};

use crate::{auth::{AuthenticatedInterconnectScope, DesktopIdentityState}, conversation_workbench::identity_payload,
    ipc, ipc_caller::is_main_renderer, llm_workbench::DesktopLlmWorkbenchState};

const RESOLVE: &str = "conversation.framework.project.plugin.pages.resolve";
const DENIED: &str = "conversation.framework.project_plugin_management_denied";
const INVALID: &str = "conversation.framework.project_plugin_page_invalid";
const UNAVAILABLE: &str = "conversation.framework.project_plugin_pages_unavailable";
const MEDIA_UNAVAILABLE: &str = "conversation.framework.project_media_unavailable";
const MEDIA: &str = "project-media.v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenProjectPage {
    project_id: String,
    plugin_id: String,
    expected_revision: u64,
    page_id: String,
    page_revision: String,
    session: String,
    #[serde(default)]
    local_view: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LayoutProjectPage {
    session: String,
    bounds: BrowserSurfaceBounds,
    visible_regions: Vec<BrowserSurfaceRegion>,
    visible: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerAsset {
    path: String,
    sha256: String,
    bytes_base64: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerSnapshot {
    page_id: String,
    #[serde(rename = "title")]
    _title: String,
    page_revision: String,
    entry: String,
    assets: Vec<OwnerAsset>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerMedia {
    page_id: String,
    page_revision: String,
    local_view: String,
    root_fingerprint: String,
}

enum Page {
    Offline(ProjectPageAssets),
    Gallery(String),
}

#[derive(Clone, Serialize)]
pub(crate) struct PageSurfaceState {
    session: String,
    state: &'static str,
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn check(request: &OpenProjectPage) -> Result<(), &'static str> {
    if !hex(&request.project_id, 32) || !hex(&request.plugin_id, 32) || !hex(&request.session, 32)
        || !hex(&request.page_revision, 64) || request.expected_revision == 0 || request.expected_revision >= 1 << 53
        || request.local_view.as_deref().is_some_and(|kind| kind != MEDIA)
        || request.page_id.is_empty() || request.page_id.len() > 48
        || !request.page_id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_'))
    { return Err(INVALID); }
    Ok(())
}

fn scope_current(app: &AppHandle, scope: &AuthenticatedInterconnectScope) -> bool {
    app.state::<DesktopIdentityState>().check_interconnect_scope(scope).is_ok()
        && app.state::<crate::mode::DesktopModeState>().personal_browser_available() == Ok(true)
}

fn resolve(app: &AppHandle, scope: &AuthenticatedInterconnectScope, request: &OpenProjectPage) -> Result<Page, &'static str> {
    let worker = app.state::<DesktopLlmWorkbenchState>();
    worker.ensure_person_active(&scope.native.owner_person_id)?;
    if !scope_current(app, scope) { return Err(DENIED); }
    let payload = json!({"project_id":request.project_id,"plugin_id":request.plugin_id,
        "expected_revision":request.expected_revision,"page_id":request.page_id,"page_revision":request.page_revision});
    let reply = worker.native_conversation_request(&scope.native.owner_person_id, ipc::fresh_trace()?, identity_payload(scope, RESOLVE, payload))?;
    if !scope_current(app, scope) { return Err(DENIED); }
    owner_page(request, reply)
}

fn owner_page(request: &OpenProjectPage, reply: serde_json::Value) -> Result<Page, &'static str> {
    if request.local_view.as_deref() == Some(MEDIA) {
        let view: OwnerMedia = serde_json::from_value(reply).map_err(|_| INVALID)?;
        if view.local_view != MEDIA || view.page_id != request.page_id
            || view.page_revision != request.page_revision || !hex(&view.root_fingerprint, 16)
        { return Err(INVALID); }
        return Ok(Page::Gallery(view.root_fingerprint));
    }
    let reply: OwnerSnapshot = serde_json::from_value(reply).map_err(|_| INVALID)?;
    if reply.page_id != request.page_id || reply.page_revision != request.page_revision || reply.assets.len() > 24 {
        return Err(INVALID);
    }
    let mut files = BTreeMap::new();
    let mut total = 0usize;
    for asset in reply.assets {
        let bytes = STANDARD.decode(asset.bytes_base64).map_err(|_| INVALID)?;
        total = total.saturating_add(bytes.len());
        if total > 1024 * 1024 || format!("{:x}", Sha256::digest(&bytes)) != asset.sha256
            || files.insert(asset.path, Arc::from(bytes)).is_some()
        { return Err(INVALID); }
    }
    ProjectPageAssets::new(&reply.entry, files).map(Page::Offline).map_err(|_| INVALID)
}

// Match the original service's own fallback ports and /api/health identity.
// No redirect, proxy, ambient credentials, gallery token, path or media read.
async fn gallery(root: &str, current: impl Fn() -> bool) -> Result<ProjectPageAssets, &'static str> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_millis(500))
        .build().map_err(|_| MEDIA_UNAVAILABLE)?;
    for port in 8190..=8199 {
        if !current() { return Err(DENIED); }
        let url = format!("http://127.0.0.1:{port}/api/health");
        let Ok(response) = client.get(url).send().await else { continue; };
        if response.status() != reqwest::StatusCode::OK || !matches!(response.content_length(), Some(1..=1024)) {
            continue;
        }
        let Ok(body) = response.bytes().await else { continue; };
        if let Ok(assets) = ProjectPageAssets::project_media(port, root, &body) {
            return Ok(assets);
        }
    }
    Err(MEDIA_UNAVAILABLE)
}

#[tauri::command]
pub(crate) async fn conversation_project_page_open(app: AppHandle, webview: Webview, request: OpenProjectPage)
    -> Result<PageSurfaceState, &'static str> {
    if !is_main_renderer(&webview) { return Err(DENIED); }
    check(&request)?;
    #[cfg(not(windows))]
    { let _ = app; Err(UNAVAILABLE) }
    #[cfg(windows)]
    {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity.authenticated_interconnect_scope()?.ok_or(DENIED)?;
        let epoch = windows::current_generation();
        let worker_app = app.clone();
        let worker_scope = scope.clone();
        let (request, page) = tauri::async_runtime::spawn_blocking(move || {
            let page = resolve(&worker_app, &worker_scope, &request)?;
            Ok::<_, &'static str>((request, page))
        }).await.map_err(|_| UNAVAILABLE)??;
        let assets = match page {
            Page::Offline(assets) => assets,
            Page::Gallery(root) => gallery(&root, || {
                epoch == windows::current_generation() && scope_current(&app, &scope)
            }).await?,
        };
        let dispatch = app.clone();
        on_ui(&app, move || windows::create(&dispatch, scope, request, assets, epoch)).await
    }
}

#[tauri::command]
pub(crate) async fn conversation_project_page_layout(app: AppHandle, webview: Webview, request: LayoutProjectPage)
    -> Result<(), &'static str> {
    if !is_main_renderer(&webview) { return Err(DENIED); }
    if !hex(&request.session, 32) || request.bounds.validate().is_err() || request.visible_regions.len() > 256 {
        return Err(INVALID);
    }
    #[cfg(not(windows))]
    { let _ = app; Err(UNAVAILABLE) }
    #[cfg(windows)]
    {
        let dispatch = app.clone();
        on_ui(&app, move || windows::layout(&dispatch, request)).await
    }
}

#[tauri::command]
pub(crate) async fn conversation_project_page_close(app: AppHandle, webview: Webview, session: String)
    -> Result<(), &'static str> {
    if !is_main_renderer(&webview) { return Err(DENIED); }
    if !hex(&session, 32) { return Err(INVALID); }
    #[cfg(not(windows))]
    { let _ = app; Err(UNAVAILABLE) }
    #[cfg(windows)]
    {
        let dispatch = app.clone();
        on_ui(&app, move || { windows::remove(&dispatch, &session); Ok(()) }).await
    }
}

#[tauri::command]
pub(crate) async fn conversation_project_page_focus(app: AppHandle, webview: Webview, session: String)
    -> Result<(), &'static str> {
    if !is_main_renderer(&webview) { return Err(DENIED); }
    if !hex(&session, 32) { return Err(INVALID); }
    #[cfg(not(windows))]
    { let _ = app; Err(UNAVAILABLE) }
    #[cfg(windows)]
    {
        let dispatch = app.clone();
        on_ui(&app, move || windows::focus(&dispatch, &session)).await
    }
}

#[cfg(windows)]
async fn on_ui<T: Send + 'static>(app: &AppHandle, run: impl FnOnce() -> Result<T, &'static str> + Send + 'static)
    -> Result<T, &'static str> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || { let _ = sender.send(run()); }).map_err(|_| UNAVAILABLE)?;
    receiver.await.map_err(|_| UNAVAILABLE)?
}

pub(crate) fn invalidate_project(app: &AppHandle, project: String) {
    #[cfg(windows)]
    windows::invalidate(app, Some(project));
    #[cfg(not(windows))]
    let _ = (app, project);
}

pub(crate) fn invalidate_identity(app: &AppHandle) {
    #[cfg(windows)]
    windows::invalidate(app, None);
    #[cfg(not(windows))]
    let _ = app;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_page_gallery_needs_the_matching_owner_resolution_and_explicit_display_choice() {
        let mut request = OpenProjectPage {
            project_id: "a".repeat(32), plugin_id: "b".repeat(32), expected_revision: 1,
            session: "c".repeat(32), page_id: "gallery".to_owned(), page_revision: "d".repeat(64), local_view: None,
        };
        let owner = json!({"local_view": MEDIA, "page_id": "gallery", "page_revision": "d".repeat(64),
            "root_fingerprint": "cafef00dcafef00d"});
        assert!(owner_page(&request, owner.clone()).is_err());
        request.local_view = Some(MEDIA.to_owned());
        assert!(matches!(owner_page(&request, owner.clone()).unwrap(), Page::Gallery(_)));
        for (key, value) in [("page_revision", json!("e".repeat(64))), ("assets", json!([])),
            ("page_id", json!("other")), ("url", json!("http://127.0.0.1:8190/"))] {
            let mut other = owner.clone();
            other[key] = value;
            assert!(owner_page(&request, other).is_err());
        }
        let offline = json!({"page_id":"gallery","page_revision":"d".repeat(64),"title":"Gallery",
            "entry":"index.html","assets":[]});
        assert!(owner_page(&request, offline).is_err());
        request.local_view = Some("http://127.0.0.1:8190/".to_owned());
        assert!(check(&request).is_err());
    }

    #[test]
    #[ignore = "uses two disposable galleries from tools/verify/painting-project-media.py"]
    fn project_media_discovers_the_actual_bound_root_not_the_first_listener() {
        let fixture = std::path::PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_OUTPUT").unwrap());
        assert!(fixture.join("gallery-health.json").is_file());
        let home = fixture.join("gallery").join("image manger");
        let pin = format!("{:x}", Sha256::digest(home.to_str().unwrap().as_bytes()));
        let matches = std::sync::atomic::AtomicUsize::new(0);
        tauri::async_runtime::block_on(gallery(&pin[..16], || {
            matches.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 2
        })).expect("second port belongs to the bound project");
        assert_eq!(matches.into_inner(), 2);
        assert!(matches!(tauri::async_runtime::block_on(gallery(&pin[..16], || false)), Err(DENIED)));
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{cell::{Cell, RefCell}, rc::Rc, sync::atomic::{AtomicBool, AtomicU64, Ordering}, time::Duration};
    use tauri::Emitter;
    use yichen_component_realm::{RealmLayout, RealmPreparationState, WindowsRealm};
    use yichen_webview_native::{BrowserEnvironmentExitObservation, ClipRect, ClipRegion};
    use crate::{component_local_profile_cache::{ProfileCache, ProfileRegistration}, webview2::SelectedRuntime};

    const MAX_VIEWS: usize = 3;
    const MAX_PENDING_PROFILES: usize = 12;
    const EVENT: &str = "conversation-project-page-surface";
    static RESOLUTION_GENERATION: AtomicU64 = AtomicU64::new(0);

    struct Display {
        scope: AuthenticatedInterconnectScope,
        project: String,
        generation: u64,
        realm: WindowsRealm,
        live: Arc<AtomicBool>,
        profile: Arc<ProfileCache>,
        registration: ProfileRegistration,
        exit: RefCell<Option<BrowserEnvironmentExitObservation>>,
    }

    thread_local! {
        static VIEWS: RefCell<BTreeMap<String, Rc<Display>>> = const { RefCell::new(BTreeMap::new()) };
        static CREATING: RefCell<BTreeMap<String, Rc<Cell<bool>>>> = const { RefCell::new(BTreeMap::new()) };
        static CACHE: RefCell<Option<Arc<ProfileCache>>> = const { RefCell::new(None) };
        static PROFILE_EXITS: RefCell<Vec<(Arc<ProfileCache>, ProfileRegistration, BrowserEnvironmentExitObservation)>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn current_generation() -> u64 { RESOLUTION_GENERATION.load(Ordering::Acquire) }

    struct Creation {
        session: String,
        cancelled: Rc<Cell<bool>>,
    }

    impl Creation {
        fn reserve(session: &str) -> Result<Self, &'static str> {
            let (active, duplicate) = VIEWS.with(|views| {
                let views = views.borrow();
                (views.len(), views.contains_key(session))
            });
            CREATING.with(|creating| {
                let mut creating = creating.borrow_mut();
                if duplicate || creating.contains_key(session) || active + creating.len() >= MAX_VIEWS {
                    return Err(UNAVAILABLE);
                }
                let cancelled = Rc::new(Cell::new(false));
                creating.insert(session.to_owned(), Rc::clone(&cancelled));
                Ok(Self { session: session.to_owned(), cancelled })
            })
        }
    }

    impl Drop for Creation {
        fn drop(&mut self) {
            CREATING.with(|creating| creating.borrow_mut().remove(&self.session));
        }
    }

    fn notify(app: &AppHandle, session: &str, state: &'static str) {
        let _ = app.emit_to("main", EVENT, PageSurfaceState { session: session.to_owned(), state });
    }

    fn cache(app: &AppHandle) -> Result<Arc<ProfileCache>, &'static str> {
        CACHE.with(|slot| {
            if let Some(known) = slot.borrow().as_ref() { return Ok(Arc::clone(known)); }
            let root = app.path().app_local_data_dir().map_err(|_| UNAVAILABLE)?.join("project-page-profiles");
            let cache = Arc::new(ProfileCache::open(root).map_err(|_| UNAVAILABLE)?);
            slot.replace(Some(Arc::clone(&cache)));
            Ok(cache)
        })
    }

    fn reap() {
        PROFILE_EXITS.with(|rows| rows.borrow_mut().retain(|(cache, registration, exit)|
            exit.exited_at_unix_ms().is_none_or(|at| cache.mark_released(registration, at).is_err())));
    }

    pub(super) fn invalidate(app: &AppHandle, project: Option<String>) {
        // Synchronous generation change also fences already-started resolution.
        let cutoff = RESOLUTION_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            let sessions: Vec<_> = VIEWS.with(|views| views.borrow().iter()
                .filter(|(_, view)| view.generation < cutoff && project.as_ref().is_none_or(|id| id == &view.project))
                .map(|(session, _)| session.clone()).collect());
            for session in sessions { notify(&handle, &session, "failed"); remove(&handle, &session); }
        });
    }

    pub(super) fn create(app: &AppHandle, scope: AuthenticatedInterconnectScope, request: OpenProjectPage,
        assets: ProjectPageAssets, generation: u64) -> Result<PageSurfaceState, &'static str> {
        reap();
        if generation != current_generation() || !scope_current(app, &scope)
            || PROFILE_EXITS.with(|rows| rows.borrow().len() >= MAX_PENDING_PROFILES)
        { return Err(UNAVAILABLE); }
        let creation = Creation::reserve(&request.session)?;
        let parent = app.get_window("main").ok_or(UNAVAILABLE)?;
        let runtime = app.try_state::<SelectedRuntime>().ok_or(UNAVAILABLE)?;
        let profile = cache(app)?;
        let leaf = format!("local-{}", ipc::random_hex(24)?);
        let path = profile.new_profile_path(&leaf).map_err(|_| UNAVAILABLE)?;
        let live = Arc::new(AtomicBool::new(true));
        let current_live = Arc::clone(&live);
        let current_app = app.clone();
        let current_scope = scope.clone();
        let event_app = app.clone();
        let event_session = request.session.clone();
        let clip = ClipRegion::new(1, 1, vec![]).map_err(|_| INVALID)?;
        let layout = RealmLayout { x: 0.0, y: 0.0, width: 1.0, height: 1.0, visible: false };
        let attempt = (|| {
            let realm = WindowsRealm::create_project_page(&parent, path, runtime.bundled_runtime(), assets, layout, &clip,
                move || Ok(current_live.load(Ordering::Acquire) && scope_current(&current_app, &current_scope)),
                move |state| {
                    match state {
                        RealmPreparationState::Ready => notify(&event_app, &event_session, "ready"),
                        RealmPreparationState::Failed => notify(&event_app, &event_session, "failed"),
                        RealmPreparationState::Pending => {}
                    }
                }).map_err(|_| UNAVAILABLE)?;
            let exit = realm.observe_browser_exit().map_err(|_| UNAVAILABLE)?;
            let registration = profile.register_created(&leaf, ipc::unix_time_ms()?).map_err(|_| UNAVAILABLE)?;
            Ok::<_, &'static str>(Rc::new(Display { scope, project: request.project_id, generation, realm, live, profile: Arc::clone(&profile), registration,
                exit: RefCell::new(Some(exit)) }))
        })();
        let view = match attempt {
            Ok(view) => view,
            Err(error) => { let _ = profile.abandon_pending(&leaf); return Err(error); }
        };
        let cancelled = creation.cancelled.get();
        VIEWS.with(|views| views.borrow_mut().insert(request.session.clone(), Rc::clone(&view)));
        drop(creation);
        if cancelled || generation != current_generation() || !scope_current(app, &view.scope) {
            remove(app, &request.session);
            return Err(UNAVAILABLE);
        }
        let state = match view.realm.preparation_state() {
            RealmPreparationState::Pending => "loading",
            RealmPreparationState::Ready => "ready",
            RealmPreparationState::Failed => { remove(app, &request.session); return Err(UNAVAILABLE); }
        };
        let handle = app.clone();
        let pending_session = request.session.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(12)).await;
            let dispatch = handle.clone();
            let _ = handle.run_on_main_thread(move || {
                let pending = VIEWS.with(|views| views.borrow().get(&pending_session)
                    .is_some_and(|view| view.realm.preparation_state() != RealmPreparationState::Ready));
                if pending { notify(&dispatch, &pending_session, "failed"); remove(&dispatch, &pending_session); }
            });
        });
        Ok(PageSurfaceState { session: request.session, state })
    }

    pub(super) fn remove(app: &AppHandle, session: &str) {
        CREATING.with(|creating| {
            if let Some(cancelled) = creating.borrow().get(session) { cancelled.set(true); }
        });
        let view = VIEWS.with(|views| views.borrow_mut().remove(session));
        let Some(view) = view else { return; };
        view.live.store(false, Ordering::Release);
        let exit = view.exit.borrow_mut().take().map(|exit| (Arc::clone(&view.profile), view.registration.clone(), exit));
        drop(view);
        if let Some(exit) = exit { PROFILE_EXITS.with(|rows| rows.borrow_mut().push(exit)); }
        reap();
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let _ = handle.run_on_main_thread(|| {
                reap();
                CACHE.with(|slot| {
                    if let Some(cache) = slot.borrow().as_ref().cloned() {
                        tauri::async_runtime::spawn_blocking(move || {
                            if let Ok(now) = ipc::unix_time_ms() { let _ = cache.maintain(now); }
                        });
                    }
                });
            });
        });
    }

    pub(super) fn layout(app: &AppHandle, request: LayoutProjectPage) -> Result<(), &'static str> {
        let view = VIEWS.with(|views| views.borrow().get(&request.session).cloned()).ok_or(UNAVAILABLE)?;
        if !scope_current(app, &view.scope) {
            view.live.store(false, Ordering::Release);
            let _ = view.realm.hide();
            return Err(DENIED);
        }
        let bounds = request.bounds;
        let clip = ClipRegion::new(bounds.width, bounds.height, request.visible_regions.iter()
            .map(|r| ClipRect { x: r.x, y: r.y, width: r.width, height: r.height }).collect()).map_err(|_| INVALID)?;
        let layout = RealmLayout { x: f64::from(bounds.x), y: f64::from(bounds.y), width: f64::from(bounds.width),
            height: f64::from(bounds.height), visible: request.visible && !request.visible_regions.is_empty() };
        view.realm.layout(layout, Some(&clip)).map_err(|_| UNAVAILABLE)
    }

    pub(super) fn focus(app: &AppHandle, session: &str) -> Result<(), &'static str> {
        let view = VIEWS.with(|views| views.borrow().get(session).cloned()).ok_or(UNAVAILABLE)?;
        if !scope_current(app, &view.scope) { return Err(DENIED); }
        view.realm.focus().map_err(|_| UNAVAILABLE)
    }
}
