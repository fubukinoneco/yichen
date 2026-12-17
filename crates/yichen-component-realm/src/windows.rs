use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::{Rc, Weak},
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    thread::{self, ThreadId},
};

use raw_window_handle::HasWindowHandle;
use serde_json::Value;
use wry::{
    PageLoadEvent, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows,
    WebViewExtWindows,
    dpi::{LogicalPosition, LogicalSize},
};
use yichen_webview_native::{
    BrowserEnvironmentExitObservation, ClipRegion, ComponentRealmEvent, apply_clip_region,
    check_project_page_loaded, install_component_realm_guard, install_project_page_realm_guard,
    observe_browser_environment_exit, post_component_realm_json, runtime,
    verify_component_realm_connection_policy, verify_project_page_inputs, verify_project_page_profile,
};

use crate::{
    MAX_MESSAGE_BYTES, PAGE_URL, ProjectPageAssets, RealmAssets, RealmDisplayLifecycle, RealmError, RealmLayout,
    RealmPreparationState, RealmRetirement,
    assets::{AUTHOR_LOADER, connection_allowlist, is_author_page},
    policy_admission::PolicyAdmission,
};

#[cfg(test)]
mod project_page_smoke;

type Current = dyn Fn() -> Result<bool, &'static str> + Send + Sync;
type Receive = dyn Fn(&str) + Send + Sync;
type Retire = dyn Fn(RealmRetirement) + Send + Sync;
type Prepared = dyn Fn(RealmPreparationState) + Send + Sync;
type AuthorLoadStarted = dyn Fn() + Send + Sync;

/// Native-captured callbacks. No renderer operation can replace this receiver.
pub struct RealmCallbacks {
    current: Arc<Current>,
    reply_current: Arc<Current>,
    receive: Arc<Receive>,
    retire_display: Arc<Retire>,
    prepared: Arc<Prepared>,
    author_load_started: Arc<AuthorLoadStarted>,
}

impl RealmCallbacks {
    pub fn new(
        current: impl Fn() -> Result<bool, &'static str> + Send + Sync + 'static,
        reply_current: impl Fn() -> Result<bool, &'static str> + Send + Sync + 'static,
        receive: impl Fn(&str) + Send + Sync + 'static,
        retire_display: impl Fn(RealmRetirement) + Send + Sync + 'static,
    ) -> Self {
        Self {
            current: Arc::new(current),
            reply_current: Arc::new(reply_current),
            receive: Arc::new(receive),
            retire_display: Arc::new(retire_display),
            prepared: Arc::new(|_| {}),
            author_load_started: Arc::new(|| {}),
        }
    }

    pub fn with_prepared_callback(
        mut self,
        prepared: impl Fn(RealmPreparationState) + Send + Sync + 'static,
    ) -> Self {
        self.prepared = Arc::new(prepared);
        self
    }

    pub fn with_author_load_started_callback(
        mut self,
        started: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        self.author_load_started = Arc::new(started);
        self
    }
}

pub struct ScopedMediaHandler {
    handler: Box<dyn Fn(wry::http::Request<Vec<u8>>, wry::RequestAsyncResponder)>,
}

impl ScopedMediaHandler {
    /// The captured owner must still admit each source and hold its native read permit.
    pub fn new(
        handler: impl Fn(wry::http::Request<Vec<u8>>, wry::RequestAsyncResponder) + 'static,
    ) -> Self {
        Self {
            handler: Box::new(handler),
        }
    }
}

pub struct WindowsRealm {
    inner: Rc<RealmInner>,
}

struct RealmInner {
    thread: ThreadId,
    callbacks: Arc<RealmCallbacks>,
    lifecycle: Arc<RealmDisplayLifecycle>,
    admission: Arc<PolicyAdmission>,
    requires_clip: bool,
    desired_layout: Cell<RealmLayout>,
    visible_without_region: Cell<bool>,
    preparation: Cell<RealmPreparationState>,
    project_source: Option<String>,
    view: Option<WebView>,
    context: Option<WebContext>,
}

enum Content {
    Component(RealmAssets),
    Project(ProjectPageAssets),
}

impl Content {
    fn permits(&self, admission: &PolicyAdmission, media: bool, method: &str, uri: &str) -> bool {
        match self {
            Self::Component(assets) => admission.permits_request(assets, media, method, uri),
            Self::Project(assets) => !admission.retired() && assets.permits(method, uri, admission.author_allowed()),
        }
    }

    fn resolve(&self, ready: bool, uri: &wry::http::Uri, method: &str) -> Option<(&'static str, &[u8])> {
        match self {
            Self::Component(assets) => assets.resolve(uri.path()),
            Self::Project(assets) => assets.resolve(method, &canonical_protocol_uri(uri), ready),
        }
    }
}

impl WindowsRealm {
    /// `profile` is a fresh native-owned path, never a path from author input.
    /// A private runtime must come from the owner's verified active program.
    /// The owner must separately enforce installation approval.
    pub fn create<W: HasWindowHandle>(
        parent: &W,
        profile: PathBuf,
        bundled_runtime: Option<&runtime::BundledRuntime>,
        assets: RealmAssets,
        bootstrap: Value,
        layout: RealmLayout,
        initial_clip: Option<&ClipRegion>,
        callbacks: RealmCallbacks,
        media: Option<ScopedMediaHandler>,
    ) -> Result<Self, RealmError> {
        let script = bootstrap_script(&bootstrap, layout.visible)?;
        Self::create_inner(parent, profile, bundled_runtime, Content::Component(assets), Some(script),
            layout, initial_clip, callbacks, media)
    }

    /// Project pages use the already-qualified controller transport, but expose no native message port.
    pub fn create_project_page<W: HasWindowHandle>(
        parent: &W,
        profile: PathBuf,
        bundled_runtime: Option<&runtime::BundledRuntime>,
        assets: ProjectPageAssets,
        layout: RealmLayout,
        initial_clip: &ClipRegion,
        current: impl Fn() -> Result<bool, &'static str> + Send + Sync + 'static,
        prepared: impl Fn(RealmPreparationState) + Send + Sync + 'static,
    ) -> Result<Self, RealmError> {
        let callbacks = RealmCallbacks::new(current, || Ok(false), |_| {}, |_| {}).with_prepared_callback(prepared);
        Self::create_inner(parent, profile, bundled_runtime, Content::Project(assets), None,
            layout, Some(initial_clip), callbacks, None)
    }

    fn create_inner<W: HasWindowHandle>(
        parent: &W,
        profile: PathBuf,
        bundled_runtime: Option<&runtime::BundledRuntime>,
        assets: Content,
        bootstrap: Option<String>,
        layout: RealmLayout,
        initial_clip: Option<&ClipRegion>,
        callbacks: RealmCallbacks,
        media: Option<ScopedMediaHandler>,
    ) -> Result<Self, RealmError> {
        let layout = layout.validate()?;
        let project_source = match &assets {
            Content::Project(assets) => Some(assets.source().to_owned()),
            Content::Component(_) => None,
        };
        let gallery = matches!(&assets, Content::Project(page) if page.is_project_media());
        let callbacks = Arc::new(callbacks);
        require_current(&callbacks.current)?;
        runtime::prepare_creation().map_err(|_| RealmError::CreateFailed)?;
        let (mode, runtime_version) =
            runtime::selection_policy().map_err(|_| RealmError::CreateFailed)?;
        match bundled_runtime {
            Some(bundle) if matches!(mode.as_str(), "fixed_version" | "bundled_preview")
                && bundle.version() == runtime_version =>
            {
                bundle.check_host().map_err(|_| RealmError::GuardUnavailable)?;
                bundle.check_profile(&profile).map_err(|_| RealmError::GuardUnavailable)?;
            }
            None if mode == "system_registered" => {}
            _ => return Err(RealmError::GuardUnavailable),
        }
        create_profile(&profile)?;
        let mut context = WebContext::new(Some(profile.clone()));
        let lifecycle = Arc::new(RealmDisplayLifecycle::new());
        let admission = Arc::new(PolicyAdmission::new());
        let pending_document: Rc<RefCell<Weak<RealmInner>>> = Rc::new(RefCell::new(Weak::new()));
        let document_owner = Rc::clone(&pending_document);
        let assets = Arc::new(assets);
        let has_media = media.is_some();
        let response_assets = Arc::clone(&assets);
        let response_callbacks = Arc::clone(&callbacks);
        let response_lifecycle = Arc::clone(&lifecycle);
        let response_admission = Arc::clone(&admission);
        let ipc_callbacks = Arc::clone(&callbacks);
        let ipc_lifecycle = Arc::clone(&lifecycle);
        let ipc_admission = Arc::clone(&admission);
        let navigation_callbacks = Arc::clone(&callbacks);
        let navigation_lifecycle = Arc::clone(&lifecycle);
        let navigation_admission = Arc::clone(&admission);
        let navigation_project_source = project_source.clone();
        let project_navigation_available = AtomicBool::new(true);

        // Do not give the builder an author URL: all native guards precede Navigate.
        let mut builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_visible(false)
            .with_focused(false)
            .with_bounds(bounds(layout))
            .with_devtools(false)
            .with_clipboard(false)
            .with_browser_accelerator_keys(false)
            .with_browser_extensions_enabled(false)
            .with_https_scheme(false)
            .with_incognito(project_source.is_some())
            .with_custom_protocol("component".into(), move |_, request| {
                let uri = canonical_protocol_uri(request.uri());
                let permitted = !response_lifecycle.is_retired()
                    && (response_callbacks.current)().unwrap_or(false)
                    && request.body().is_empty()
                    && response_assets.permits(&response_admission, false, request.method().as_str(), &uri);
                let (status, mime, body): (_, _, Cow<'static, [u8]>) = if permitted {
                    response_assets
                        .resolve(response_admission.author_allowed(), request.uri(), request.method().as_str())
                        .map(|(mime, bytes)| (200, mime, Cow::Owned(bytes.to_vec())))
                        .unwrap_or((403, "text/plain", Cow::Borrowed(b"")))
                } else {
                    (403, "text/plain", Cow::Borrowed(b""))
                };
                let (csp, connections) = match response_assets.as_ref() {
                    Content::Component(_) => (content_security_policy(has_media), connection_allowlist(has_media)),
                    Content::Project(assets) => (assets.csp(), assets.connections()),
                };
                let mut response = wry::http::Response::builder()
                    .status(status)
                    .header("Content-Type", mime)
                    .header("Content-Security-Policy", csp)
                    .header("X-Content-Type-Options", "nosniff")
                    .header("Cache-Control", "no-store")
                    .header("Connection-Allowlist", connections);
                if let Content::Project(assets) = response_assets.as_ref() {
                    response = response.header("Referrer-Policy", "no-referrer")
                        .header("X-DNS-Prefetch-Control", "off")
                        .header("Permissions-Policy", "camera=(), microphone=(), display-capture=(), geolocation=(), clipboard-read=(), clipboard-write=(), usb=(), serial=(), hid=()");
                    if status == 200 && assets.is_asset(request.uri().path()) {
                        response = response.header("Access-Control-Allow-Origin", "null");
                    }
                }
                response
                    .body(body)
                    .expect("closed realm response headers")
            })
            .with_navigation_handler(move |uri| {
                let allowed = (navigation_callbacks.current)().unwrap_or(false)
                    && if navigation_project_source.as_deref() == Some(uri.as_str()) {
                        !navigation_lifecycle.is_retired() && navigation_admission.author_allowed()
                            && project_navigation_available.swap(false, Ordering::AcqRel)
                    } else {
                        navigation_lifecycle.admit_navigation(is_author_page(&uri))
                    };
                if !allowed {
                    navigation_admission.retire();
                    if navigation_lifecycle.retire() {
                        (navigation_callbacks.retire_display)(RealmRetirement::NavigationDenied);
                        (navigation_callbacks.prepared)(RealmPreparationState::Failed);
                    }
                }
                allowed
            })
            .with_on_page_load_handler(move |event, source| {
                if matches!(event, PageLoadEvent::Finished) && source == PAGE_URL {
                    let original = document_owner.borrow().upgrade();
                    if let Some(inner) = original {
                        inner.verify_loaded_document();
                    }
                }
            })
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_download_started_handler(|_, _| false);
        if gallery {
            // The external gallery also has standalone-only file/clipboard
            // actions. Do not offer them in an isolated display.
            builder = builder.with_initialization_script(r#"
                document.addEventListener('DOMContentLoaded', () => {
                    const grid = document.getElementById('gallery');
                    if (!grid) return;
                    for (const id of ['upload', 'preview-copy', 'preview-download']) {
                        const control = document.getElementById(id);
                        if (control) control.hidden = true;
                    }
                    const hideCopy = () => {
                        for (const button of grid.querySelectorAll('button[aria-label="复制路径"]')) button.hidden = true;
                    };
                    new MutationObserver(hideCopy).observe(grid, { childList: true });
                    hideCopy();
                }, {once:true});
            "#);
        }
        if let Some(bootstrap) = bootstrap {
            builder = builder.with_initialization_script(bootstrap).with_ipc_handler(move |request| {
                if request.body().len() <= MAX_MESSAGE_BYTES
                    && is_author_page(&request.uri().to_string())
                    && !ipc_lifecycle.is_retired()
                    && ipc_admission.author_allowed()
                    && (ipc_callbacks.current)().unwrap_or(false)
                {
                    (ipc_callbacks.receive)(request.body());
                }
            });
        }
        if let Some(media) = media {
            let media_callbacks = Arc::clone(&callbacks);
            let media_lifecycle = Arc::clone(&lifecycle);
            let media_admission = Arc::clone(&admission);
            builder = builder.with_asynchronous_custom_protocol(
                "yichen-media".into(),
                move |_, request, responder| {
                    if !media_lifecycle.is_retired()
                        && media_admission.author_allowed()
                        && (media_callbacks.current)().unwrap_or(false)
                    {
                        (media.handler)(request, responder);
                    } else {
                        responder.respond(
                            wry::http::Response::builder()
                                .status(403)
                                .header("Content-Type", "text/plain")
                                .header("X-Content-Type-Options", "nosniff")
                                .body(Vec::<u8>::new())
                                .expect("fixed unavailable media response"),
                        );
                    }
                },
            );
        }
        let view = builder
            .build_as_child(parent)
            .map_err(|_| RealmError::CreateFailed)?;
        runtime::check_controller_version(&view.controller(), &runtime_version)
            .map_err(|_| RealmError::GuardUnavailable)?;
        if let Some(bundle) = bundled_runtime {
            bundle.check_controller(&view.controller()).map_err(|_| RealmError::GuardUnavailable)?;
        }
        if project_source.is_some() {
            verify_project_page_profile(&view.controller(), &view.environment(), &profile)
                .map_err(|_| RealmError::GuardUnavailable)?;
        }
        let request_callbacks = Arc::clone(&callbacks);
        let request_lifecycle = Arc::clone(&lifecycle);
        let request_admission = Arc::clone(&admission);
        let event_callbacks = Arc::clone(&callbacks);
        let event_lifecycle = Arc::clone(&lifecycle);
        let event_admission = Arc::clone(&admission);
        let permits = move |method: &str, uri: &str| {
            !request_lifecycle.is_retired() && (request_callbacks.current)().unwrap_or(false)
                && assets.permits(&request_admission, has_media, method, uri)
        };
        let on_native_event = move |event| {
                let reason = match event {
                    ComponentRealmEvent::DocumentSourceDenied => RealmRetirement::NavigationDenied,
                    ComponentRealmEvent::ProcessFailed => RealmRetirement::ProcessFailed,
                    ComponentRealmEvent::RendererUnresponsive => {
                        RealmRetirement::RendererUnresponsive
                    }
                };
                event_admission.retire();
                if event_lifecycle.retire() {
                    (event_callbacks.retire_display)(reason);
                    (event_callbacks.prepared)(RealmPreparationState::Failed);
                }
        };
        let guard = if let Some(source) = &project_source {
            install_project_page_realm_guard(&view.controller(), &view.environment(), PAGE_URL, source.clone(), gallery, permits, on_native_event)
        } else {
            install_component_realm_guard(&view.controller(), &view.environment(), PAGE_URL, permits, on_native_event)
        };
        if guard.is_err() {
            drop(view);
            drop(context);
            return Err(RealmError::GuardUnavailable);
        }
        if let Some(source) = &project_source {
            let owner = Rc::clone(&pending_document);
            check_project_page_loaded(&view.controller(), source.clone(), move |ok| {
                let inner = owner.borrow().upgrade();
                if let Some(inner) = inner {
                    if !ok || inner.show_project_page().is_err() {
                        inner.retire_display(RealmRetirement::NetworkIsolationFailed);
                    }
                }
            }).map_err(|_| RealmError::GuardUnavailable)?;
        }
        if let Some(clip) = initial_clip {
            apply_clip_region(&view.controller(), clip).map_err(|_| RealmError::LayoutFailed)?;
        }
        require_current(&callbacks.current)?;
        if lifecycle.is_retired() {
            drop(view);
            drop(context);
            return Err(RealmError::Retired);
        }
        let inner = Rc::new(RealmInner {
            thread: thread::current().id(),
            callbacks,
            lifecycle,
            admission,
            requires_clip: initial_clip.is_some(),
            desired_layout: Cell::new(layout),
            visible_without_region: Cell::new(false),
            preparation: Cell::new(RealmPreparationState::Pending),
            project_source,
            view: Some(view),
            context: Some(context),
        });
        *pending_document.borrow_mut() = Rc::downgrade(&inner);
        if inner.load_trusted_document().is_err() {
            inner.retire_display(RealmRetirement::NetworkIsolationFailed);
            return Err(RealmError::GuardUnavailable);
        }
        Ok(Self { inner })
    }

    pub fn layout(&self, layout: RealmLayout, clip: Option<&ClipRegion>) -> Result<(), RealmError> {
        self.inner.layout(layout, clip)
    }

    pub fn hide(&self) -> Result<(), RealmError> {
        self.inner.hide()
    }

    pub fn post_json(&self, payload: &Value) -> Result<(), RealmError> {
        self.inner.post_json(payload)
    }

    pub fn focus(&self) -> Result<(), RealmError> {
        self.inner.focus()
    }

    pub fn preparation_state(&self) -> RealmPreparationState {
        if self.inner.lifecycle.is_retired() {
            RealmPreparationState::Failed
        } else {
            self.inner.preparation.get()
        }
    }

    pub fn retire_display(&self, reason: RealmRetirement) {
        self.inner.retire_display(reason);
    }

    /// Native owner observation only; it neither retires a view nor grants author access.
    pub fn observe_browser_exit(&self) -> Result<BrowserEnvironmentExitObservation, RealmError> {
        self.inner.check_thread()?;
        let view = self.inner.view.as_ref().ok_or(RealmError::Retired)?;
        observe_browser_environment_exit(&view.controller(), &view.environment())
            .map_err(|_| RealmError::GuardUnavailable)
    }
}

impl RealmInner {
    fn load_trusted_document(&self) -> Result<(), RealmError> {
        self.check_thread()?;
        self.check_live()?;
        require_current(&self.callbacks.current)?;
        if self.preparation.get() != RealmPreparationState::Pending {
            return Err(RealmError::NotReady);
        }
        let view = self.view.as_ref().ok_or(RealmError::Retired)?;
        view.load_url(PAGE_URL).map_err(|_| RealmError::LoadFailed)
    }

    fn verify_loaded_document(self: &Rc<Self>) {
        if self.preparation.get() != RealmPreparationState::Pending || self.lifecycle.is_retired() {
            return;
        }
        if self.check_thread().is_err() || require_current(&self.callbacks.current).is_err() {
            self.retire_display(RealmRetirement::NetworkIsolationFailed);
            return;
        }
        if !self.admission.begin_check() {
            return;
        }
        let Some(view) = &self.view else {
            self.retire_display(RealmRetirement::NetworkIsolationFailed);
            return;
        };
        if self.project_source.is_some() {
            let pending = Rc::downgrade(self);
            let started = verify_project_page_inputs(&view.controller(), move |ready| {
                if let Some(inner) = pending.upgrade() {
                    if ready { inner.verify_transport(); }
                    else { inner.retire_display(RealmRetirement::NetworkIsolationFailed); }
                }
            });
            if started.is_err() { self.retire_display(RealmRetirement::NetworkIsolationFailed); }
        } else {
            self.verify_transport();
        }
    }

    fn verify_transport(self: &Rc<Self>) {
        let Some(view) = &self.view else { return; };
        let pending = Rc::downgrade(self);
        let started = verify_component_realm_connection_policy(&view.controller(), move |result| {
            let Some(inner) = pending.upgrade() else {
                return;
            };
            let same_controller = result.ok().is_some_and(|receipt| {
                inner
                    .view
                    .as_ref()
                    .is_some_and(|view| receipt.belongs_to(&view.controller()))
            });
            let current_owner = inner.check_thread().is_ok()
                && inner.check_live().is_ok()
                && require_current(&inner.callbacks.current).is_ok();
            if !inner.admission.admit_author(same_controller, current_owner)
                || inner.load_author_and_show().is_err()
            {
                inner.retire_display(RealmRetirement::NetworkIsolationFailed);
            }
        });
        if started.is_err() {
            self.retire_display(RealmRetirement::NetworkIsolationFailed);
        }
    }

    fn load_author_and_show(&self) -> Result<(), RealmError> {
        self.check_thread()?;
        self.check_live()?;
        require_current(&self.callbacks.current)?;
        if !self.admission.author_allowed()
            || self.preparation.get() != RealmPreparationState::Pending
        {
            return Err(RealmError::NotReady);
        }
        let view = self.view.as_ref().ok_or(RealmError::Retired)?;
        if view.url().ok().as_deref() != Some(PAGE_URL) {
            return Err(RealmError::Retired);
        }
        (self.callbacks.author_load_started)();
        if let Some(source) = &self.project_source {
            return view.load_url(source).map_err(|_| RealmError::LoadFailed);
        }
        view.evaluate_script(AUTHOR_LOADER)
            .map_err(|_| RealmError::LoadFailed)?;
        require_current(&self.callbacks.current)?;
        self.check_live()?;
        view.set_visible(self.desired_layout.get().visible)
            .map_err(|_| RealmError::LayoutFailed)?;
        self.preparation.set(RealmPreparationState::Ready);
        (self.callbacks.prepared)(RealmPreparationState::Ready);
        Ok(())
    }

    fn show_project_page(&self) -> Result<(), RealmError> {
        self.check_thread()?;
        self.check_live()?;
        require_current(&self.callbacks.current)?;
        let view = self.view.as_ref().ok_or(RealmError::Retired)?;
        let source = self.project_source.as_ref().ok_or(RealmError::LoadFailed)?;
        if !self.admission.author_allowed() || self.preparation.get() != RealmPreparationState::Pending
            || view.url().ok().as_ref() != Some(source)
        {
            return Err(RealmError::LoadFailed);
        }
        view.set_visible(self.desired_layout.get().visible).map_err(|_| RealmError::LayoutFailed)?;
        self.preparation.set(RealmPreparationState::Ready);
        (self.callbacks.prepared)(RealmPreparationState::Ready);
        Ok(())
    }

    fn layout(&self, layout: RealmLayout, clip: Option<&ClipRegion>) -> Result<(), RealmError> {
        self.check_thread()?;
        let layout = layout.validate()?;
        if self.requires_clip && clip.is_none() {
            return Err(RealmError::InvalidLayout);
        }
        self.check_live()?;
        let view = self.view.as_ref().ok_or(RealmError::Retired)?;
        // A full clip is implemented by *clearing* the HWND region. Between two
        // such frames the container can resize without a hide/redraw/show cycle.
        let full = layout.visible && clip.is_some_and(ClipRegion::is_full_surface);
        let resize_only = self.visible_without_region.replace(false) && full;
        let update = || {
            require_current(&self.callbacks.current)?;
            if !resize_only {
                view.set_visible(false).map_err(|_| RealmError::LayoutFailed)?;
            }
            view.set_bounds(bounds(layout)).map_err(|_| RealmError::LayoutFailed)?;
            if let Some(clip) = clip.filter(|_| !resize_only) {
                apply_clip_region(&view.controller(), clip).map_err(|_| RealmError::LayoutFailed)?;
            }
            self.check_live()?;
            require_current(&self.callbacks.current)
        };
        if let Err(error) = update() {
            self.desired_layout.set(RealmLayout { visible: false, ..layout });
            let _ = view.set_visible(false);
            return Err(error);
        }
        self.desired_layout.set(layout);
        if self.preparation.get() != RealmPreparationState::Ready {
            return Ok(());
        }
        if !resize_only {
            if self.project_source.is_none() {
                view.evaluate_script(&format!("window.__YICHEN_COMPONENT_VISIBILITY__?.({});", layout.visible))
                    .map_err(|_| RealmError::LayoutFailed)?;
            }
            view.set_visible(layout.visible).map_err(|_| RealmError::LayoutFailed)?;
        }
        self.visible_without_region.set(full);
        Ok(())
    }

    /// Hiding is not retirement; the current session's owner may finish its handoff.
    fn hide(&self) -> Result<(), RealmError> {
        self.check_thread()?;
        self.check_live()?;
        self.visible_without_region.set(false);
        self.desired_layout.set(RealmLayout {
            visible: false,
            ..self.desired_layout.get()
        });
        let view = self.view.as_ref().ok_or(RealmError::Retired)?;
        if self.project_source.is_none() {
            view.evaluate_script("window.__YICHEN_COMPONENT_VISIBILITY__?.(false);")
                .map_err(|_| RealmError::LayoutFailed)?;
        }
        view.set_visible(false)
            .map_err(|_| RealmError::LayoutFailed)
    }

    /// Payload belongs to this captured receiver; no target ID is supplied by a child.
    fn post_json(&self, payload: &Value) -> Result<(), RealmError> {
        self.check_thread()?;
        self.check_live()?;
        if self.preparation.get() != RealmPreparationState::Ready {
            return Err(RealmError::NotReady);
        }
        require_current(&self.callbacks.reply_current)?;
        let body = serde_json::to_string(payload).map_err(|_| RealmError::InvalidMessage)?;
        if body.len() > MAX_MESSAGE_BYTES {
            return Err(RealmError::InvalidMessage);
        }
        let view = self.view.as_ref().ok_or(RealmError::Retired)?;
        post_component_realm_json(&view.controller(), &body).map_err(|_| RealmError::ReplyFailed)
    }

    fn focus(&self) -> Result<(), RealmError> {
        self.check_thread()?;
        self.check_live()?;
        if self.preparation.get() != RealmPreparationState::Ready
            || !self.desired_layout.get().visible
        {
            return Err(RealmError::NotReady);
        }
        require_current(&self.callbacks.current)?;
        self.view
            .as_ref()
            .ok_or(RealmError::Retired)?
            .focus()
            .map_err(|_| RealmError::LayoutFailed)
    }

    fn retire_display(&self, reason: RealmRetirement) {
        self.admission.retire();
        self.preparation.set(RealmPreparationState::Failed);
        if self.lifecycle.retire() {
            if let Some(view) = &self.view {
                let _ = view.set_visible(false);
            }
            (self.callbacks.retire_display)(reason);
            (self.callbacks.prepared)(RealmPreparationState::Failed);
        }
    }

    fn check_thread(&self) -> Result<(), RealmError> {
        (thread::current().id() == self.thread)
            .then_some(())
            .ok_or(RealmError::WrongThread)
    }

    fn check_live(&self) -> Result<(), RealmError> {
        (!self.lifecycle.is_retired())
            .then_some(())
            .ok_or(RealmError::Retired)
    }
}

impl Drop for WindowsRealm {
    fn drop(&mut self) {
        // Retirement is immediate even if the current UI callback temporarily
        // holds the inner owner. That callback may finish, but cannot reload it.
        self.inner.retire_display(RealmRetirement::DisplayDropped);
    }
}

impl Drop for RealmInner {
    fn drop(&mut self) {
        self.retire_display(RealmRetirement::DisplayDropped);
        // The caller serializes this owner on the parent window's UI thread.
        drop(self.view.take());
        drop(self.context.take());
    }
}

fn require_current(current: &Arc<Current>) -> Result<(), RealmError> {
    current()
        .ok()
        .filter(|current| *current)
        .map(|_| ())
        .ok_or(RealmError::StaleOwner)
}

fn create_profile(profile: &std::path::Path) -> Result<(), RealmError> {
    use std::os::windows::fs::MetadataExt;

    const REPARSE_POINT: u32 = 0x400;
    if !profile.is_absolute() {
        return Err(RealmError::ProfileUnavailable);
    }
    let leaf = profile.file_name().and_then(|name| name.to_str())
        .ok_or(RealmError::ProfileUnavailable)?;
    let parent = profile.parent().ok_or(RealmError::ProfileUnavailable)?;
    let mut ancestors = parent.ancestors().collect::<Vec<_>>();
    ancestors.reverse();
    for ancestor in ancestors {
        if let Err(error) = std::fs::symlink_metadata(ancestor) {
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(RealmError::ProfileUnavailable);
            }
            std::fs::create_dir(ancestor).map_err(|_| RealmError::ProfileUnavailable)?;
        }
        let metadata =
            std::fs::symlink_metadata(ancestor).map_err(|_| RealmError::ProfileUnavailable)?;
        if !metadata.is_dir() || metadata.file_attributes() & REPARSE_POINT != 0 {
            return Err(RealmError::ProfileUnavailable);
        }
    }
    yichen_file_native::NativeDirectory::open_trusted(parent)
        .and_then(|parent| parent.create_webview_profile(leaf))
        .map(|_| ())
        .map_err(|_| RealmError::ProfileUnavailable)
}

fn bounds(layout: RealmLayout) -> wry::Rect {
    wry::Rect {
        position: LogicalPosition::new(layout.x, layout.y).into(),
        size: LogicalSize::new(layout.width, layout.height).into(),
    }
}

fn canonical_protocol_uri(uri: &wry::http::Uri) -> String {
    if uri.scheme_str() == Some("component")
        && uri
            .authority()
            .is_some_and(|authority| authority.as_str() == "localhost")
    {
        format!(
            "http://component.localhost{}",
            uri.path_and_query().map_or("", |value| value.as_str())
        )
    } else {
        uri.to_string()
    }
}

fn bootstrap_script(bootstrap: &Value, visible: bool) -> Result<String, RealmError> {
    if !bootstrap.is_object() {
        return Err(RealmError::InvalidBootstrap);
    }
    let body = serde_json::to_string(bootstrap).map_err(|_| RealmError::InvalidBootstrap)?;
    if body.len() > 65_536 {
        return Err(RealmError::InvalidBootstrap);
    }
    Ok(format!(
        "Object.defineProperty(window,'__YICHEN_COMPONENT_BOOTSTRAP__',{{value:Object.freeze({body}),writable:false,configurable:false}});Object.defineProperty(window,'__YICHEN_COMPONENT_VISIBLE__',{{value:{visible},writable:false,configurable:false}});window.chrome.webview.addEventListener('message',event=>{{window.__YICHEN_COMPONENT_REPLY__?.(event.data);}});"
    ))
}

fn content_security_policy(scoped_media: bool) -> &'static str {
    if scoped_media {
        "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src data: blob: http://yichen-media.localhost; font-src 'none'; connect-src 'none'; frame-src 'none'; child-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; worker-src 'none'"
    } else {
        "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src data: blob:; font-src 'none'; connect-src 'none'; frame-src 'none'; child-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; worker-src 'none'"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_is_data_and_never_generates_author_selected_javascript() {
        let bootstrap = serde_json::json!({"componentId":"\";window.changed=true;//"});
        let script = bootstrap_script(&bootstrap, true).expect("JSON bootstrap");
        assert!(script.contains("window.chrome.webview.addEventListener('message'"));
        assert!(script.contains("\\\";window.changed=true;//"));
        assert!(bootstrap_script(&Value::String("not an object".into()), true).is_err());
    }

    #[test]
    fn unregistered_media_origin_does_not_enter_the_csp() {
        assert!(!content_security_policy(false).contains("yichen-media"));
        assert!(content_security_policy(true).contains("http://yichen-media.localhost"));
        for csp in [
            content_security_policy(false),
            content_security_policy(true),
        ] {
            assert!(csp.contains("worker-src 'none'"));
            assert!(csp.contains("connect-src 'none'"));
            assert!(!csp.contains("unsafe-eval"));
        }
    }
}
