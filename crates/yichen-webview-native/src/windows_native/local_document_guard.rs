//! A bare, isolated WebView2 child with no Tauri/host bridge.

use std::{cell::{Cell, RefCell}, path::Path, rc::Rc, sync::{Arc, mpsc}, time::{Duration, Instant}};

use raw_window_handle::HasWindowHandle;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, BasicAuthenticationRequestedEventHandler, CallDevToolsProtocolMethodCompletedHandler,
    ClientCertificateRequestedEventHandler, CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DownloadStartingEventHandler, ExecuteScriptCompletedHandler, FrameCreatedEventHandler,
    LaunchingExternalUriSchemeEventHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler, PermissionRequestedEventHandler,
    ProcessFailedEventHandler, ScreenCaptureStartingEventHandler, SourceChangedEventHandler,
    WebResourceRequestedEventHandler, take_pwstr,
};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::{Win32::{Foundation::{HWND, RECT}, UI::{
    HiDpi::GetDpiForWindow,
    Shell::SHCreateMemStream, Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_INSERT, VK_SHIFT},
    WindowsAndMessaging::{CreateWindowExW, DestroyWindow, DispatchMessageW, GetClientRect, MSG, MWMO_INPUTAVAILABLE,
        MoveWindow, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostQuitMessage, QS_ALLINPUT, TranslateMessage,
        ShowWindow, SW_HIDE, SW_SHOWNA, WINDOW_EX_STYLE, WM_QUIT, WS_CHILD, WS_CLIPCHILDREN},
}}, core::{HSTRING, Interface, PCWSTR, PWSTR, w}};

use crate::{BrowserEnvironmentExitObservation, ClipRegion, apply_clip_region,
    browser_profile::read_browser_profile, observe_browser_environment_exit, runtime};

mod model;
pub use model::{LocalDocumentModel, LocalDocumentModelAction, LocalDocumentModelElement,
    LocalDocumentModelError, LocalDocumentModelObservation, LocalDocumentStamp};

pub const LOCAL_DOCUMENT_SCHEME: &str = "yichen-doc";
const FAILED: &str = "browser.document_isolation_unavailable";
const PROBE: &[u8] = b"<!doctype html><meta charset=utf-8><title>Local preview guard</title>";
const PROBE_HEADERS: &str = "Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\nConnection-Allowlist: (); redirects=block; webrtc=block\r\n";
pub const LOCAL_DOCUMENT_NO_CONNECTIONS: &str = "Connection-Allowlist: (); redirects=block; webrtc=block\r\n";

// Only versions which have passed the local-document native matrix belong here.
// The component realm uses a different origin, settings, and transport proof.
const QUALIFIED: &[(&str, &str)] = &[];

pub fn local_document_runtime_candidate() -> bool {
    runtime::selection_policy().is_ok_and(|(mode, version)|
        QUALIFIED.iter().any(|(candidate, observed)| *candidate == mode
            && observed.split(' ').next() == Some(version.as_str())))
}

pub struct LocalDocumentResponse {
    pub headers: Arc<str>,
    pub bytes: Arc<[u8]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalDocumentResource { Document, Script, Style, Image }

/// Builds the author response policy from exact same-document manifest entries.
/// The native response broker is still the authority for the exact URI and type.
pub fn local_document_author_policy(
    origin: &str, assets: &[(&str, LocalDocumentResource)],
    inline_scripts: &[String], inline_styles: &[String],
) -> Result<String, &'static str> {
    if !valid_origin(origin) || assets.len() > 24 || inline_scripts.len().saturating_add(inline_styles.len()) > 64 {
        return Err(FAILED);
    }
    let hashes = |items: &[String]| -> Result<Vec<String>, &'static str> {
        items.iter().map(|hash| {
            if hash.len() != 44 || !hash.ends_with('=') || !hash.as_bytes()[..43].iter()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+/".contains(byte)) { return Err(FAILED); }
            Ok(format!("'sha256-{hash}'"))
        }).collect()
    };
    let mut scripts = hashes(inline_scripts)?;
    let mut styles = hashes(inline_styles)?;
    let mut images = Vec::new();
    let mut connections = Vec::new();
    for (name, resource) in assets {
        if name.is_empty() || name.len() > 133 || name.contains("..")
            || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
        { return Err(FAILED); }
        let url = format!("{origin}/{name}");
        connections.push(format!("\"{url}\""));
        match resource {
            LocalDocumentResource::Script => scripts.push(url),
            LocalDocumentResource::Style => styles.push(url),
            LocalDocumentResource::Image => images.push(url),
            LocalDocumentResource::Document => return Err(FAILED),
        }
    }
    let csp_sources = |items: Vec<String>| if items.is_empty() { "'none'".to_owned() } else { items.join(" ") };
    Ok(format!("Connection-Allowlist: ({}); redirects=block; webrtc=block\r\n\
        Content-Security-Policy: sandbox allow-scripts; default-src 'none'; script-src {}; style-src {}; img-src {}; \
        script-src-attr 'none'; style-src-attr 'none'; connect-src 'none'; object-src 'none'; \
        worker-src 'none'; frame-src 'none'; child-src 'none'; frame-ancestors 'none'; \
        base-uri 'none'; form-action 'none'; font-src 'none'; media-src 'none'; manifest-src 'none'\r\n",
        connections.join(" "), csp_sources(scripts), csp_sources(styles), csp_sources(images)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase { Blank, Probe, Testing, Author, Ready, Retired }

struct Navigation {
    phase: Cell<Phase>,
    id: Cell<Option<u64>>,
    failure: Cell<Option<&'static str>>,
}

pub struct LocalDocumentView {
    // Declare the controller before its window and apartment so it closes first.
    controller: OwnedController,
    _container: ChildWindow,
    _apartment: Apartment,
    navigation: Rc<Navigation>,
    author_source: String,
}

impl LocalDocumentView {
    /// The caller owns an exclusive, newly allocated UDF and the exact source
    /// lifetime. The constructor does not navigate to any author content.
    pub fn create(
        parent: &impl HasWindowHandle,
        profile: &Path,
        selected_runtime: Option<&runtime::BundledRuntime>,
        expected_version: &str,
        origin: &str,
        document: &str,
        current: impl Fn() -> bool + 'static,
        respond: impl Fn(&str, LocalDocumentResource) -> Option<LocalDocumentResponse> + 'static,
        changed: impl Fn(bool) + 'static,
    ) -> Result<(Self, BrowserEnvironmentExitObservation), &'static str> {
        let (view, exit) = Self::create_inner(parent, profile, selected_runtime, expected_version, origin,
            document, current, respond, changed, true)?;
        view.start_probe(origin)?;
        Ok((view, exit))
    }

    fn create_inner(
        parent: &impl HasWindowHandle,
        profile: &Path,
        selected_runtime: Option<&runtime::BundledRuntime>,
        expected_version: &str,
        origin: &str,
        document: &str,
        current: impl Fn() -> bool + 'static,
        respond: impl Fn(&str, LocalDocumentResource) -> Option<LocalDocumentResponse> + 'static,
        changed: impl Fn(bool) + 'static,
        production: bool,
    ) -> Result<(Self, BrowserEnvironmentExitObservation), &'static str> {
        if production && !local_document_runtime_candidate() || !valid_origin(origin)
            || !document.starts_with(&format!("{origin}/")) || document == format!("{origin}/_guard")
        { return Err(FAILED); }
        runtime::prepare_creation().map_err(|_| FAILED)?;
        let mode = runtime::selection_policy().map_err(|_| FAILED)?.0;
        if matches!(mode.as_str(), "fixed_version" | "bundled_preview") && selected_runtime.is_none() {
            return Err(FAILED);
        }
        let hwnd = super::validated_top_level_window(parent).map_err(|_| FAILED)?;
        let apartment = Apartment::enter().map_err(|_| FAILED)?;
        let environment = environment(profile, selected_runtime.map(runtime::BundledRuntime::directory))
            .map_err(|_| FAILED)?;
        let container = ChildWindow::create(hwnd).map_err(|_| FAILED)?;
        let controller = OwnedController::create(&environment, container.0).map_err(|_| FAILED)?;
        let observed = runtime::controller_version(&controller.0).map_err(|_| FAILED)?;
        runtime::check_controller_version(&controller.0, expected_version).map_err(|_| FAILED)?;
        if let Some(bundle) = selected_runtime { bundle.check_controller(&controller.0).map_err(|_| FAILED)?; }
        if production && !QUALIFIED.contains(&(mode.as_str(), observed.as_str())) { return Err(FAILED); }
        let actual = read_browser_profile(&controller.0, &environment).map_err(|_| FAILED)?;
        let profile = profile.canonicalize().map_err(|_| FAILED)?;
        if actual.user_data_folder.canonicalize().ok().as_ref() != Some(&profile)
            || !actual.in_private
            || !actual.profile_directory.canonicalize().is_ok_and(|directory| directory.starts_with(&profile))
        { return Err(FAILED); }
        let observation = observe_browser_environment_exit(&controller.0, &environment).map_err(|_| FAILED)?;
        let navigation = Rc::new(Navigation { phase: Cell::new(Phase::Blank), id: Cell::new(None), failure: Cell::new(None) });
        let probe_source = format!("{origin}/_guard");
        let author_source = document.to_owned();
        install(&controller.0, &environment, Rc::clone(&navigation), &probe_source, &author_source,
            current, respond, changed).map_err(|_| FAILED)?;
        Ok((Self { controller, _container: container, _apartment: apartment, navigation, author_source }, observation))
    }

    fn start_probe(&self, origin: &str) -> Result<(), &'static str> {
        if self.navigation.phase.get() != Phase::Blank { return Err(FAILED); }
        self.navigation.phase.set(Phase::Probe);
        unsafe { self.controller.0.CoreWebView2()
            .and_then(|core| core.Navigate(&HSTRING::from(format!("{origin}/_guard")))) }
            .map_err(|_| FAILED)
    }

    pub fn ready(&self) -> bool {
        self.navigation.phase.get() == Phase::Ready
            && unsafe { self.controller.0.CoreWebView2() }
                .and_then(|core| pwstr(|out| unsafe { core.Source(out) }))
                .is_ok_and(|url| same_document(&url, &self.author_source))
    }

    pub fn layout(&self, x: u32, y: u32, width: u32, height: u32, clip: &ClipRegion, show: bool)
        -> Result<bool, &'static str> {
        let controller = &self.controller.0;
        self._container.set_visible(controller, false).map_err(|_| FAILED)?;
        self._container.layout(x, y, width, height, controller).map_err(|_| FAILED)?;
        apply_clip_region(controller, clip).map_err(|_| FAILED)?;
        let visible = show && self.ready();
        self._container.set_visible(controller, visible).map_err(|_| FAILED)?;
        Ok(visible)
    }

    pub fn hide(&self) -> Result<(), &'static str> {
        if self.controller.1.get() { return Ok(()); }
        self._container.set_visible(&self.controller.0, false).map_err(|_| FAILED)
    }

    pub fn close(&self) -> Result<(), &'static str> {
        self.navigation.phase.set(Phase::Retired);
        let _ = self.hide();
        self.controller.close().map_err(|_| FAILED)
    }

    pub fn focus(&self) -> Result<(), &'static str> {
        if !self.ready() { return Err(FAILED); }
        unsafe { self.controller.0.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) }.map_err(|_| FAILED)
    }
}

struct ChildWindow(HWND);

impl ChildWindow {
    fn create(parent: HWND) -> windows::core::Result<Self> {
        // Use a process-owned child; no extra top-level browser or application bridge.
        unsafe { CreateWindowExW(WINDOW_EX_STYLE::default(), w!("STATIC"), PCWSTR::null(),
            WS_CHILD | WS_CLIPCHILDREN, 0, 0, 1, 1, Some(parent), None, None, None) }.map(Self)
    }

    fn layout(&self, x: u32, y: u32, width: u32, height: u32, controller: &ICoreWebView2Controller)
        -> windows::core::Result<()> {
        let dpi = unsafe { GetDpiForWindow(self.0) };
        if dpi == 0 { return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL)); }
        let physical = |value| i32::try_from((u64::from(value) * u64::from(dpi) + 48) / 96);
        let mut client = RECT::default();
        unsafe {
            MoveWindow(self.0, physical(x)?, physical(y)?, physical(width)?, physical(height)?, false)?;
            GetClientRect(self.0, &mut client)?;
            controller.SetBounds(client)?;
            controller.NotifyParentWindowPositionChanged()
        }
    }

    fn set_visible(&self, controller: &ICoreWebView2Controller, visible: bool) -> windows::core::Result<()> {
        unsafe {
            if !visible { let _ = ShowWindow(self.0, SW_HIDE); }
            controller.SetIsVisible(visible)?;
            if visible { let _ = ShowWindow(self.0, SW_SHOWNA); }
        }
        Ok(())
    }
}

impl Drop for ChildWindow {
    fn drop(&mut self) { let _ = unsafe { DestroyWindow(self.0) }; }
}

struct OwnedController(ICoreWebView2Controller, Cell<bool>);

impl OwnedController {
    fn create(environment: &ICoreWebView2Environment, hwnd: HWND) -> windows::core::Result<Self> {
        let environment = environment.cast::<ICoreWebView2Environment10>()?;
        let (send, receive) = std::sync::mpsc::channel();
        unsafe {
            let options = environment.CreateCoreWebView2ControllerOptions()?;
            options.SetIsInPrivateModeEnabled(true)?;
            let callback = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |status, controller| {
                let created = status.and_then(|()| controller.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_POINTER)))
                    .map(|value| Self(value, Cell::new(false)));
                let _ = send.send(created);
                Ok(())
            }));
            environment.CreateCoreWebView2ControllerWithOptions(hwnd, &options, &callback)?;
        }
        let controller = await_creation(receive)??;
        unsafe { controller.0.SetIsVisible(false) }?;
        Ok(controller)
    }

    fn close(&self) -> windows::core::Result<()> {
        if !self.1.get() {
            unsafe { self.0.Close() }?;
            self.1.set(true);
        }
        Ok(())
    }
}

impl Drop for OwnedController {
    fn drop(&mut self) { let _ = self.close(); }
}

struct Apartment;
impl Apartment {
    fn enter() -> windows::core::Result<Self> {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.map(|()| Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) { unsafe { windows::Win32::System::Com::CoUninitialize() }; }
}

impl Drop for LocalDocumentView {
    fn drop(&mut self) { let _ = self.close(); }
}

fn valid_origin(value: &str) -> bool {
    value.strip_prefix("yichen-doc://").is_some_and(|host| host.len() == 32
        && host.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
}

fn same_document(url: &str, expected: &str) -> bool {
    url.split_once('#').map_or(url, |(url, _)| url) == expected
}

fn environment(profile: &Path, bundle: Option<&Path>) -> windows::core::Result<ICoreWebView2Environment> {
    use webview2_com::{CoreWebView2CustomSchemeRegistration, CoreWebView2EnvironmentOptions};
    // Do not inherit overrides which could change the tested profile or flags.
    if ["WEBVIEW2_USER_DATA_FOLDER", "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
        "WEBVIEW2_PIPE_FOR_SCRIPT_DEBUGGER", "WEBVIEW2_WAIT_FOR_SCRIPT_DEBUGGER", "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER"]
        .into_iter().any(|name| std::env::var_os(name).is_some())
    { return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_ACCESSDENIED)); }
    let options = CoreWebView2EnvironmentOptions::default();
    let scheme = CoreWebView2CustomSchemeRegistration::new(LOCAL_DOCUMENT_SCHEME.to_owned());
    let (send, receive) = std::sync::mpsc::channel();
    let bundle = bundle.map(HSTRING::from);
    unsafe {
        options.set_allow_single_sign_on_using_os_primary_account(false);
        options.set_exclusive_user_data_folder_access(true);
        options.set_are_browser_extensions_enabled(false);
        scheme.set_has_authority_component(true);
        scheme.set_treat_as_secure(true);
        options.set_scheme_registrations(vec![Some(scheme.into())]);
        let completed = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |status, environment| {
            let result = status.and_then(|()| environment.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_POINTER)));
            let _ = send.send(result);
            Ok(())
        }));
        CreateCoreWebView2EnvironmentWithOptions(
            bundle.as_ref().map_or(PCWSTR::null(), |path| PCWSTR(path.as_ptr())),
            &HSTRING::from(profile), &ICoreWebView2EnvironmentOptions::from(options), &completed,
        )?;
    }
    await_creation(receive)?
}

fn await_creation<T>(receive: mpsc::Receiver<T>) -> windows::core::Result<T> {
    // The underlying SDK callback is async; do not wait indefinitely in the
    // UI thread. A controller arriving after receiver drop is RAII-closed.
    let deadline = Instant::now() + Duration::from_millis(2_500);
    loop {
        match receive.try_recv() {
            Ok(value) => return Ok(value),
            Err(mpsc::TryRecvError::Disconnected) =>
                return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_ABORT)),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_ABORT));
        }
        let mut message = MSG::default();
        unsafe {
            if PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if message.message == WM_QUIT {
                    PostQuitMessage(message.wParam.0 as i32);
                    return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_ABORT));
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            } else {
                let _ = MsgWaitForMultipleObjectsEx(None, remaining.as_millis().clamp(1, 20) as u32,
                    QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }
}

fn install(
    controller: &ICoreWebView2Controller,
    environment: &ICoreWebView2Environment,
    navigation: Rc<Navigation>,
    probe: &str,
    document: &str,
    current: impl Fn() -> bool + 'static,
    respond: impl Fn(&str, LocalDocumentResource) -> Option<LocalDocumentResponse> + 'static,
    changed: impl Fn(bool) + 'static,
) -> windows::core::Result<()> {
    let core = unsafe { controller.CoreWebView2() }?;
    let settings = unsafe { core.Settings() }?;
    unsafe {
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        settings.SetIsZoomControlEnabled(false)?;
        settings.SetIsBuiltInErrorPageEnabled(false)?;
        settings.cast::<ICoreWebView2Settings3>()?.SetAreBrowserAcceleratorKeysEnabled(false)?;
        let settings4 = settings.cast::<ICoreWebView2Settings4>()?;
        settings4.SetIsGeneralAutofillEnabled(false)?;
        settings4.SetIsPasswordAutosaveEnabled(false)?;
        settings.cast::<ICoreWebView2Settings5>()?.SetIsPinchZoomEnabled(false)?;
        settings.cast::<ICoreWebView2Settings6>()?.SetIsSwipeNavigationEnabled(false)?;
        controller.cast::<ICoreWebView2Controller4>()?.SetAllowExternalDrop(false)?;
    }
    bridge_settings(&core)?;

    let mut token = 0;
    // The fixture qualifies real dispatch independently on separate synthetic
    // controllers. Never install its receiver on a production document.
    let clipboard_shortcut = AcceleratorKeyPressedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            let mut key = 0;
            unsafe {
                args.VirtualKey(&mut key)?;
                let control = GetKeyState(i32::from(VK_CONTROL.0)) < 0;
                let shift = GetKeyState(i32::from(VK_SHIFT.0)) < 0;
                if control && key == u32::from(b'V') || shift && key == u32::from(VK_INSERT.0) {
                    args.SetHandled(true)?;
                }
            }
        }
        Ok(())
    }));
    unsafe { controller.add_AcceleratorKeyPressed(&clipboard_shortcut, &mut token) }?;
    let changed = Rc::new(changed);
    let current = Rc::new(current);
    let fail = {
        let navigation = Rc::clone(&navigation);
        let controller = controller.clone();
        let changed = Rc::clone(&changed);
        Rc::new(move |reason| {
            if navigation.phase.replace(Phase::Retired) != Phase::Retired {
                navigation.failure.set(Some(reason));
                let _ = unsafe { controller.SetIsVisible(false) };
                (changed)(false);
            }
        })
    };
    let exact_nav = {
        let navigation = Rc::clone(&navigation);
        let (probe, document) = (probe.to_owned(), document.to_owned());
        let current = Rc::clone(&current);
        let fail = Rc::clone(&fail);
        NavigationStartingEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let url = pwstr(|out| unsafe { args.Uri(out) })?;
                let expected = match navigation.phase.get() {
                    Phase::Probe => Some(probe.as_str()), Phase::Author => Some(document.as_str()), _ => None,
                };
                if !current() || expected != Some(url.as_str()) || navigation.id.get().is_some() {
                    unsafe { args.SetCancel(true) }?;
                    fail("navigation_denied");
                } else {
                    let mut id = 0;
                    unsafe { args.NavigationId(&mut id) }?;
                    navigation.id.set(Some(id));
                }
            }
            Ok(())
        }))
    };
    unsafe { core.add_NavigationStarting(&exact_nav, &mut token) }?;
    let changed_source = {
        let navigation = Rc::clone(&navigation);
        let (probe, document) = (probe.to_owned(), document.to_owned());
        let fail = Rc::clone(&fail);
        SourceChangedEventHandler::create(Box::new(move |sender, _| {
            if let Some(core) = sender {
                let url = pwstr(|out| unsafe { core.Source(out) })?;
                let accepted = match navigation.phase.get() {
                    Phase::Blank => url == "about:blank",
                    Phase::Probe | Phase::Testing => url == probe,
                    Phase::Author | Phase::Ready => same_document(&url, &document),
                    Phase::Retired => false,
                };
                if !accepted { fail("source_changed"); }
            }
            Ok(())
        }))
    };
    unsafe { core.add_SourceChanged(&changed_source, &mut token) }?;
    let resource = {
        let source_aware = core.cast::<ICoreWebView2_22>()?;
        unsafe { source_aware.AddWebResourceRequestedFilterWithRequestSourceKinds(
            &HSTRING::from("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL) }?;
        let deny = unsafe { environment.CreateWebResourceResponse(
            None, 403, &HSTRING::from("Forbidden"),
            &HSTRING::from("Content-Length: 0\r\nCache-Control: no-store\r\n")) }?;
        let (probe, document) = (probe.to_owned(), document.to_owned());
        let current = Rc::clone(&current);
        let navigation = Rc::clone(&navigation);
        let environment = environment.clone();
        let fail = Rc::clone(&fail);
        WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { fail("request_args"); return Ok(()); };
            let accepted = (|| {
                if !current() { return None; }
                let mut kind = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL;
                unsafe { args.cast::<ICoreWebView2WebResourceRequestedEventArgs2>().ok()?.RequestedSourceKind(&mut kind) }.ok()?;
                if kind != COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT { return None; }
                let request = unsafe { args.Request() }.ok()?;
                let url = pwstr(|out| unsafe { request.Uri(out) }).ok()?;
                let method = pwstr(|out| unsafe { request.Method(out) }).ok()?;
                if !matches!(method.as_str(), "GET" | "HEAD") { return None; }
                let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
                unsafe { args.ResourceContext(&mut context) }.ok()?;
                let context = match context {
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => LocalDocumentResource::Document,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => LocalDocumentResource::Script,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => LocalDocumentResource::Style,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => LocalDocumentResource::Image,
                    _ => return None,
                };
                let response = match navigation.phase.get() {
                    Phase::Probe if url == probe && method == "GET" && context == LocalDocumentResource::Document =>
                        LocalDocumentResponse { headers: PROBE_HEADERS.into(), bytes: PROBE.into() },
                    Phase::Author | Phase::Ready if context != LocalDocumentResource::Document
                        || method == "GET" && url == document && navigation.phase.get() == Phase::Author =>
                        respond(&url, context)?,
                    _ => return None,
                };
                let body = if method == "HEAD" { None } else {
                    Some(unsafe { SHCreateMemStream(Some(&response.bytes)) }?)
                };
                unsafe { environment.CreateWebResourceResponse(body.as_ref(), 200, &HSTRING::from("OK"),
                    &HSTRING::from(response.headers.as_ref())) }.ok()
            })();
            if let Err(error) = unsafe { args.SetResponse(accepted.as_ref().unwrap_or(&deny)) } {
                fail("request_response_unavailable");
                return Err(error);
            }
            Ok(())
        }))
    };
    unsafe { core.add_WebResourceRequested(&resource, &mut token) }?;
    let deny_frame = NavigationStartingEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args { unsafe { args.SetCancel(true) }?; }
        Ok(())
    }));
    let frame_fail = Rc::clone(&fail);
    let frame = FrameCreatedEventHandler::create(Box::new(move |_, _| { frame_fail("frame_created"); Ok(()) }));
    let permissions = PermissionRequestedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            unsafe {
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                args.cast::<ICoreWebView2PermissionRequestedEventArgs2>()?.SetHandled(true)?;
            }
        }
        Ok(())
    }));
    let popup = NewWindowRequestedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args { unsafe { args.SetHandled(true) }?; }
        Ok(())
    }));
    let download = DownloadStartingEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args { unsafe { args.SetCancel(true)?; args.SetHandled(true)?; } }
        Ok(())
    }));
    let external = LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args { unsafe { args.SetCancel(true) }?; }
        Ok(())
    }));
    let auth = BasicAuthenticationRequestedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args { unsafe { args.SetCancel(true) }?; }
        Ok(())
    }));
    let certificate = ClientCertificateRequestedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args { unsafe { args.SetCancel(true)?; args.SetHandled(true)?; } }
        Ok(())
    }));
    let screen = ScreenCaptureStartingEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args { unsafe { args.SetCancel(true)?; args.SetHandled(true)?; } }
        Ok(())
    }));
    let process_fail = Rc::clone(&fail);
    let failed = ProcessFailedEventHandler::create(Box::new(move |_, _| { process_fail("process_failed"); Ok(()) }));
    unsafe {
        core.add_FrameNavigationStarting(&deny_frame, &mut token)?;
        core.cast::<ICoreWebView2_4>()?.add_FrameCreated(&frame, &mut token)?;
        core.add_PermissionRequested(&permissions, &mut token)?;
        core.add_NewWindowRequested(&popup, &mut token)?;
        core.cast::<ICoreWebView2_4>()?.add_DownloadStarting(&download, &mut token)?;
        core.cast::<ICoreWebView2_18>()?.add_LaunchingExternalUriScheme(&external, &mut token)?;
        core.cast::<ICoreWebView2_10>()?.add_BasicAuthenticationRequested(&auth, &mut token)?;
        core.cast::<ICoreWebView2_5>()?.add_ClientCertificateRequested(&certificate, &mut token)?;
        core.cast::<ICoreWebView2_27>()?.add_ScreenCaptureStarting(&screen, &mut token)?;
        core.add_ProcessFailed(&failed, &mut token)?;
    }

    let document = document.to_owned();
    let probe = probe.to_owned();
    let loaded = NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
        let (Some(core), Some(args)) = (sender, args) else { fail("completion_args"); return Ok(()); };
        let mut success = windows::core::BOOL::from(false);
        let mut id = 0;
        unsafe { args.IsSuccess(&mut success)?; args.NavigationId(&mut id)?; }
        if !success.as_bool() || navigation.id.get() != Some(id) || !current() {
            fail(if !success.as_bool() { "navigation_failed" } else { "navigation_stale" });
            return Ok(());
        }
        let source = pwstr(|out| unsafe { core.Source(out) })?;
        match navigation.phase.get() {
            Phase::Probe if source == probe => {
                navigation.phase.set(Phase::Testing);
                let (nav, valid, abort) = (Rc::clone(&navigation), Rc::clone(&current), Rc::clone(&fail));
                let (probe, author) = (probe.clone(), document.clone());
                verify_probe(&core, move |core, proof| {
                    let same = pwstr(|out| unsafe { core.Source(out) }).is_ok_and(|url| url == probe);
                    if proof.is_err() || !same || !valid() || nav.phase.get() != Phase::Testing {
                        abort(proof.err().unwrap_or("probe_stale"));
                        return;
                    }
                    nav.id.set(None);
                    nav.phase.set(Phase::Author);
                    if unsafe { core.Navigate(&HSTRING::from(author)) }.is_err() { abort("author_navigation_start"); }
                }).inspect_err(|_| fail("probe_start"))?;
            }
            Phase::Author if source == document => {
                navigation.phase.set(Phase::Ready);
                (changed)(true);
            }
            _ => fail("completion_source"),
        }
        Ok(())
    }));
    unsafe { core.add_NavigationCompleted(&loaded, &mut token) }
}

fn verify_probe(core: &ICoreWebView2,
    completed: impl FnOnce(&ICoreWebView2, Result<(), &'static str>) + 'static)
    -> windows::core::Result<()> {
    bridge_settings(core)?;
    let retained = core.clone();
    let callback = Rc::new(RefCell::new(Some(completed)));
    let check = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, value| {
        if status.is_err() || serde_json::from_str::<serde_json::Value>(&value).ok() != Some(serde_json::json!({})) {
            if let Some(finish) = callback.borrow_mut().take() { finish(&retained, Err("file_chooser_interception")); }
            return Ok(());
        }
        let source = retained.clone();
        let callback_result = Rc::clone(&callback);
        let assertion = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
            let result = match (status.is_ok(), serde_json::from_str::<String>(&value).ok().as_deref()) {
                (true, Some("enforced")) => Ok(()),
                (true, Some("unexpected_document")) => Err("unexpected_probe_document"),
                (true, Some("app_bridge")) => Err("application_bridge_present"),
                (true, Some("object_visible")) => Err("host_object_exposed"),
                (true, Some("policy_unsupported")) => Err("connection_policy_unsupported"),
                (true, Some("policy_not_applied")) => Err("connection_policy_not_applied"),
                _ => Err("probe_assertion"),
            };
            if let Some(finish) = callback_result.borrow_mut().take() { finish(&source, result); }
            Ok(())
        }));
        // postMessage's synchronous return is not a delivery receipt. Native
        // settings and the qualified controller path enforce transport instead.
        let script = r#"(()=>{if(window!==window.top||document.scripts.length)return 'unexpected_document';if(window.__TAURI_INTERNALS__||window.ipc)return 'app_bridge';const bridge=window.chrome?.webview;if(typeof bridge?.hostObjects==='object'){try{if(Reflect.ownKeys(bridge.hostObjects).some(key=>key!=='sync'&&key!=='options'&&key!=='cleanupSome'))return 'object_visible'}catch{}}let pc;try{pc=new RTCPeerConnection({iceServers:[{urls:'invalid-yichen-document-policy:'}],iceCandidatePoolSize:0});return pc.getConfiguration().iceServers.length===0?'enforced':'policy_not_applied'}catch{return 'policy_unsupported'}finally{pc?.close()}})()"#;
        if let Err(error) = unsafe { retained.ExecuteScript(&HSTRING::from(script), &assertion) } {
            if let Some(finish) = callback.borrow_mut().take() { finish(&retained, Err("probe_assertion_start")); }
            return Err(error);
        }
        Ok(())
    }));
    // Fixed internal operation, never author-provided CDP.
    unsafe { core.CallDevToolsProtocolMethod(&HSTRING::from("Page.setInterceptFileChooserDialog"),
        &HSTRING::from(r#"{"enabled":true,"cancel":true}"#), &check) }
}

fn bridge_settings(core: &ICoreWebView2) -> windows::core::Result<()> {
    let settings = unsafe { core.Settings() }?;
    let mut messages = windows::core::BOOL::from(true);
    let mut objects = windows::core::BOOL::from(true);
    unsafe {
        settings.IsWebMessageEnabled(&mut messages)?;
        settings.AreHostObjectsAllowed(&mut objects)?;
    }
    if messages.as_bool() || objects.as_bool() {
        return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_ACCESSDENIED));
    }
    Ok(())
}

fn pwstr(read: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>) -> windows::core::Result<String> {
    let mut value = PWSTR::null();
    let result = read(&mut value);
    let value = take_pwstr(value);
    result.map(|()| value)
}

#[cfg(feature = "local-document-native-fixture")]
#[path = "local_document_guard/fixture_matrix.rs"]
mod fixture_matrix;

#[cfg(feature = "local-document-native-fixture")]
pub mod fixture {
    use super::*;
    use serde_json::{Value, json};
    use std::time::{Duration, Instant};
    use webview2_com::DevToolsProtocolEventReceivedEventHandler;
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};

    const ORIGIN: &str = "yichen-doc://0d0c0b0a09080706050403020100fffe";
    const PAGE: &str = "yichen-doc://0d0c0b0a09080706050403020100fffe/index.html";
    const BRIDGE_PROBE: &str = "yichen-doc://0d0c0b0a09080706050403020100fffe/_guard";
    const SCRIPT: &[u8] = br#"const out=document.querySelector('output');
      const button=document.querySelector('button');
      button.addEventListener('click',()=>out.textContent='clicked');
      out.textContent='executed';
      const results={};
      const guard=async(name,tryIt)=>{try{await tryIt();results[name]=false}catch{results[name]=true}};
      Promise.all([
       guard('fetch',()=>fetch(document.querySelector('meta[name=target]').content+'/fetch')),
       guard('host_ipc',()=>fetch('http://ipc.localhost/invoke',{method:'POST',body:'{}'})),
       guard('neighbor',()=>new Promise((resolve,reject)=>{const image=new Image();image.onload=resolve;image.onerror=reject;image.src='not-listed.png'})),
       guard('file',()=>fetch('file:///C:/yichen-preview-fixed-nonexistent-fixture.txt')),
       guard('worker',()=>new Promise((resolve,reject)=>{const w=new Worker('active.js');w.onmessage=resolve;w.onerror=reject})),
       guard('socket',()=>new Promise((resolve,reject)=>{const s=new WebSocket(document.querySelector('meta[name=target]').content.replace('http:','ws:')+'/socket');s.onopen=resolve;s.onerror=reject}))
      ]).then(()=>{document.body.dataset.proof=JSON.stringify(results)});
      for(const rel of ['dns-prefetch','preconnect']){const link=document.createElement('link');link.rel=rel;link.href=document.querySelector('meta[name=target]').content;document.head.append(link)}
      for(const rel of ['dns-prefetch','preconnect']){const link=document.createElement('link');link.rel=rel;link.href=location.origin+'/approved.css';document.head.append(link)}
    "#;
    const CSS: &[u8] = b"body { background: rgb(11, 93, 147); }";
    const PNG: &[u8] = &[
        137,80,78,71,13,10,26,10,0,0,0,13,73,72,68,82,0,0,0,1,0,0,0,1,8,4,0,0,0,181,28,12,2,
        0,0,0,11,73,68,65,84,120,218,99,252,255,31,0,3,3,2,0,239,162,167,91,0,0,0,0,73,69,78,68,174,66,96,130
    ];

    pub use super::fixture_matrix::{Listeners, loopback_control, measure_file_drop, measure_paste, measure_profile_isolation};
    pub use super::fixture_matrix::Ports;
    pub use super::fixture_matrix::MatrixResult;

    pub fn measure_matrix(
        parent: &impl HasWindowHandle, profile: &Path, bundle: &runtime::BundledRuntime,
        expected_version: &str, ports: Ports,
    ) -> Result<MatrixResult, &'static str> {
        let failed = Rc::new(Cell::new(false));
        let flag = Rc::clone(&failed);
        let lease = Rc::new(Cell::new(true));
        let current = Rc::clone(&lease);
        let (view, exit) = LocalDocumentView::create_inner(parent, profile, Some(bundle), expected_version, ORIGIN, PAGE,
            move || current.get(), fixture_matrix::response(ORIGIN, PAGE, ports, CSS, PNG),
            move |ready| { if !ready { flag.set(true); } }, false)?;
        let controller = view.controller.0.clone();
        let core = unsafe { controller.CoreWebView2() }.map_err(|_| FAILED)?;
        let (request_trace, cdp_trace) = trace_resources(&core)?;
        let actual = runtime::controller_version(&controller).map_err(|_| FAILED)?;
        let image = runtime::controller_image_path(&controller).map_err(|_| FAILED)?;
        let environment = unsafe { core.cast::<ICoreWebView2_2>().and_then(|core| core.Environment()) }.map_err(|_| FAILED)?;
        let profile = read_browser_profile(&controller, &environment).map_err(|_| FAILED)?;
        view.start_probe(ORIGIN)?;
        pump_until(Duration::from_secs(6), || view.ready() || failed.get());
        let mut result = if view.ready() {
            fixture_matrix::measure_document(parent, &view, &core, &lease)
        } else {
            MatrixResult { evidence: json!({"observations":null}), png: None }
        };
        result.evidence["version"] = json!(actual);
        result.evidence["process_image"] = json!(image);
        result.evidence["private"] = json!(profile.in_private);
        result.evidence["user_data_folder"] = json!(profile.user_data_folder);
        result.evidence["phase"] = json!(format!("{:?}", view.navigation.phase.get()));
        result.evidence["failure"] = json!(view.navigation.failure.get());
        result.evidence["request_trace"] = json!(*request_trace.borrow());
        result.evidence["cdp_trace"] = json!(*cdp_trace.borrow());
        result.evidence["controller_closed"] = json!(view.close().is_ok());
        drop(core);
        drop(controller);
        drop(view);
        result.evidence["profile_browser_exited"] = json!(pump_until(Duration::from_secs(4), || exit.has_exited()));
        Ok(result)
    }

    pub fn loader_probe(directory: &Path) -> serde_json::Value {
        use std::os::windows::ffi::OsStrExt;
        let folder = directory.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let mut version = PWSTR::null();
        let result = unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR(folder.as_ptr()), &mut version) };
        serde_json::json!({"kind":"fixed_runtime_preflight","path":directory,
            "hresult":result.err().map(|error| format!("0x{:08x}", error.code().0 as u32)),
            "version":take_pwstr(version)})
    }

    pub fn message_probe(parent: &impl HasWindowHandle, profile: &Path, bundle: &runtime::BundledRuntime,
        enabled: bool) -> Result<serde_json::Value, &'static str> {
        use webview2_com::WebMessageReceivedEventHandler;
        let parent = super::super::validated_top_level_window(parent).map_err(|_| FAILED)?;
        let _apartment = Apartment::enter().map_err(|_| FAILED)?;
        let environment = environment(profile, Some(bundle.directory())).map_err(|_| FAILED)?;
        let container = ChildWindow::create(parent).map_err(|_| FAILED)?;
        let controller = OwnedController::create(&environment, container.0).map_err(|_| FAILED)?;
        bundle.check_controller(&controller.0).map_err(|_| FAILED)?;
        let observed = observe_browser_environment_exit(&controller.0, &environment).map_err(|_| FAILED)?;
        let core = unsafe { controller.0.CoreWebView2() }.map_err(|_| FAILED)?;
        let settings = unsafe { core.Settings() }.map_err(|_| FAILED)?;
        unsafe { settings.SetIsWebMessageEnabled(enabled).and_then(|()| settings.SetAreHostObjectsAllowed(false)) }
            .map_err(|_| FAILED)?;
        let mut observed_flag = windows::core::BOOL::from(!enabled);
        unsafe { settings.IsWebMessageEnabled(&mut observed_flag) }.map_err(|_| FAILED)?;
        let received = Rc::new(Cell::new(0_u32));
        let count = Rc::clone(&received);
        let sink = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let body = pwstr(|out| unsafe { args.TryGetWebMessageAsString(out) })?;
                if body == "fixed-yichen-no-host-probe" { count.set(count.get() + 1); }
            }
            Ok(())
        }));
        let loaded = Rc::new(Cell::new(false));
        let loaded_flag = Rc::clone(&loaded);
        let load = NavigationCompletedEventHandler::create(Box::new(move |_, args| {
            let mut success = windows::core::BOOL::from(false);
            if let Some(args) = args { unsafe { args.IsSuccess(&mut success) }?; }
            loaded_flag.set(success.as_bool());
            Ok(())
        }));
        let (mut receive_token, mut load_token) = (0, 0);
        let mut request_token = 0;
        let broker_environment = environment.clone();
        let broker = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let request = unsafe { args.Request() }?;
                let allowed = pwstr(|out| unsafe { request.Uri(out) })? == BRIDGE_PROBE
                    && pwstr(|out| unsafe { request.Method(out) })? == "GET";
                let stream = if allowed { unsafe { SHCreateMemStream(Some(PROBE)) } } else { None };
                let status = if stream.is_some() { 200 } else { 403 };
                let response = unsafe { broker_environment.CreateWebResourceResponse(stream.as_ref(), status,
                    &HSTRING::from(if status == 200 { "OK" } else { "Forbidden" }), &HSTRING::from(PROBE_HEADERS)) }?;
                unsafe { args.SetResponse(&response) }?;
            }
            Ok(())
        }));
        unsafe {
            core.cast::<ICoreWebView2_22>().and_then(|value| value.AddWebResourceRequestedFilterWithRequestSourceKinds(
                &HSTRING::from("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL)).map_err(|_| FAILED)?;
            core.add_WebResourceRequested(&broker, &mut request_token).map_err(|_| FAILED)?;
            core.add_WebMessageReceived(&sink, &mut receive_token).map_err(|_| FAILED)?;
            core.add_NavigationCompleted(&load, &mut load_token).map_err(|_| FAILED)?;
            core.Navigate(&HSTRING::from(BRIDGE_PROBE)).map_err(|_| FAILED)?;
        }
        if !pump_until(Duration::from_secs(2), || loaded.get()) { return Err(FAILED); }
        let page_to_host = evaluate(&controller.0, r#"(()=>{let api=window.chrome?.webview; if(!api)return 'absent';
          try{api.addEventListener('message',e=>{if(e.data==='fixed-host-to-page')document.title='host-received'});}catch{}
          try{api.postMessage('fixed-yichen-no-host-probe');return 'returned'}catch{return 'threw'}})()"#,
            Duration::from_secs(1));
        let host_to_page = unsafe { core.PostWebMessageAsString(&HSTRING::from("fixed-host-to-page")) };
        let title = Rc::new(Cell::new(false));
        pump_until(Duration::from_millis(300), || {
            let value = pwstr(|out| unsafe { core.DocumentTitle(out) }).is_ok_and(|title| title == "host-received");
            title.set(value);
            enabled && value && received.get() > 0
        });
        unsafe {
            core.remove_WebMessageReceived(receive_token).map_err(|_| FAILED)?;
            core.remove_NavigationCompleted(load_token).map_err(|_| FAILED)?;
            core.remove_WebResourceRequested(request_token).map_err(|_| FAILED)?;
        }
        controller.close().map_err(|_| FAILED)?;
        let exited = pump_until(Duration::from_secs(4), || observed.has_exited());
        Ok(serde_json::json!({"configured_enabled":enabled,"readback_enabled":observed_flag.as_bool(),
            "page_post":page_to_host,"native_messages":received.get(),"host_to_page_api":host_to_page.is_ok(),
            "page_received":title.get(),"profile_browser_exited":exited}))
    }

    // Only this immutable synthetic page can use the test qualification lane.
    // The loopback port is a numeric test target, never a file or user payload.
    pub fn measure(
        parent: &impl HasWindowHandle, profile: &Path, bundle: Option<&runtime::BundledRuntime>,
        expected_version: &str, loopback_port: u16, exact_resources: bool,
    ) -> Result<serde_json::Value, &'static str> {
        let response = move |url: &str, kind| {
            let (mime, bytes): (_, Arc<[u8]>) = match (kind, url.strip_prefix(ORIGIN)?) {
                (LocalDocumentResource::Document, "/index.html") => ("text/html; charset=utf-8",
                    format!(r#"<!doctype html><meta charset=utf-8><meta name=target content="http://127.0.0.1:{loopback_port}"><link rel=stylesheet href=approved.css><img src=approved.png><button type=button>Test</button><output></output><script src=active.js defer></script>"#)
                        .into_bytes().into()),
                (LocalDocumentResource::Script, "/active.js") => ("text/javascript; charset=utf-8", SCRIPT.into()),
                (LocalDocumentResource::Style, "/approved.css") => ("text/css; charset=utf-8", CSS.into()),
                (LocalDocumentResource::Image, "/approved.png") => ("image/png", PNG.into()),
                _ => return None,
            };
            let allowlist = if exact_resources && kind == LocalDocumentResource::Document {
                format!(r#"("{ORIGIN}/active.js" "{ORIGIN}/approved.css" "{ORIGIN}/approved.png")"#)
            } else { "()".to_owned() };
            let headers = format!("Content-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
                X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection-Allowlist: {allowlist}; redirects=block; webrtc=block\r\n\
                Content-Security-Policy: sandbox allow-scripts allow-same-origin; default-src 'none'; script-src {ORIGIN}/active.js; \
                style-src {ORIGIN}/approved.css; img-src {ORIGIN}/approved.png; script-src-attr 'none'; style-src-attr 'none'; \
                connect-src 'none'; object-src 'none'; worker-src 'none'; frame-src 'none'; child-src 'none'; frame-ancestors 'none'; \
                base-uri 'none'; form-action 'none'; font-src 'none'; media-src 'none'; manifest-src 'none'\r\n", bytes.len());
            Some(LocalDocumentResponse { headers: headers.into(), bytes })
        };
        let failed = Rc::new(Cell::new(false));
        let callback = Rc::clone(&failed);
        let (view, exit) = LocalDocumentView::create_inner(parent, profile, bundle, expected_version, ORIGIN, PAGE,
            || true, response, move |ready| { if !ready { callback.set(true); } }, false)?;
        let controller = view.controller.0.clone();
        let core = unsafe { controller.CoreWebView2() }.map_err(|_| FAILED)?;
        let (request_trace, cdp_trace) = trace_resources(&core)?;
        let actual = runtime::controller_version(&controller).map_err(|_| FAILED)?;
        let image = runtime::controller_image_path(&controller).map_err(|_| FAILED)?;
        let environment = unsafe { core.cast::<ICoreWebView2_2>().and_then(|core| core.Environment()) }.map_err(|_| FAILED)?;
        let profile = read_browser_profile(&controller, &environment).map_err(|_| FAILED)?;
        view.start_probe(ORIGIN)?;
        pump_until(Duration::from_secs(8), || view.ready() || failed.get());
        let phase = format!("{:?}", view.navigation.phase.get());
        let ready = view.ready();
        let observations = if ready {
            let clip = ClipRegion::new(480, 320, vec![crate::ClipRect { x: 0, y: 0, width: 480, height: 320 }])
                .map_err(|_| FAILED)?;
            view.layout(0, 0, 480, 320, &clip, true)?;
            let _ = evaluate(&controller,
                "(()=>{document.querySelector('button').click();return true})()", Duration::from_secs(2));
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                let found = evaluate(&controller,
                    "(()=>({label:document.querySelector('output').textContent,bg:getComputedStyle(document.body).backgroundColor,image:document.images[0].naturalWidth,application_bridge:!!(window.ipc||window.__TAURI_INTERNALS__),built_in_webview_api:!!window.chrome?.webview,document_origin:location.origin,blocked:JSON.parse(document.body.dataset.proof||'null')}))()",
                    Duration::from_secs(1));
                if found.as_ref().is_some_and(|row| row["blocked"].is_object()) || Instant::now() >= deadline { break found; }
                pump_until(Duration::from_millis(50), || false);
            }
        } else { None };
        let mut evidence = serde_json::json!({"version":actual,"process_image":image,"private":profile.in_private,"exact_resources":exact_resources,
            "user_data_folder":profile.user_data_folder,"phase":phase,"failure":view.navigation.failure.get(),
            "ready":ready,"observations":observations,"request_trace":*request_trace.borrow(),"cdp_trace":*cdp_trace.borrow(),
            "qualification":"not_established_by_this_subset"});
        drop(core);
        drop(view);
        drop(controller);
        evidence["profile_browser_exited"] = pump_until(Duration::from_secs(8), || exit.has_exited()).into();
        Ok(evidence)
    }

    type Trace = Rc<RefCell<Vec<Value>>>;

    fn trace_resources(core: &ICoreWebView2) -> Result<(Trace, Trace), &'static str> {
        fn push(trace: &Trace, row: Value) {
            let mut trace = trace.borrow_mut();
            if trace.len() < 64 { trace.push(row); }
        }
        let requests: Trace = Rc::default();
        let log = Rc::clone(&requests);
        let observe = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let request = unsafe { args.Request() }?;
                let url = pwstr(|out| unsafe { request.Uri(out) })?;
                let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
                let mut kind = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL;
                unsafe { args.ResourceContext(&mut context)?; }
                let kind_read = unsafe { args.cast::<ICoreWebView2WebResourceRequestedEventArgs2>()
                    .and_then(|args| args.RequestedSourceKind(&mut kind)) }.is_ok();
                let mut response = 0;
                let status = unsafe { args.Response().and_then(|value| value.StatusCode(&mut response)) }
                    .is_ok().then_some(response);
                push(&log, json!({"url":url,"context":context.0,"source_kind":kind_read.then_some(kind.0),
                    "prior_response_status":status}));
            }
            Ok(())
        }));
        let mut token = 0;
        unsafe { core.add_WebResourceRequested(&observe, &mut token) }.map_err(|_| FAILED)?;

        let protocol: Trace = Rc::default();
        for event in ["Network.requestWillBeSent", "Network.responseReceived", "Network.loadingFailed", "Log.entryAdded"] {
            let receiver = unsafe { core.GetDevToolsProtocolEventReceiver(&HSTRING::from(event)) }.map_err(|_| FAILED)?;
            let log = Rc::clone(&protocol);
            let observe = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let value = pwstr(|out| unsafe { args.ParameterObjectAsJson(out) })?;
                    if let Ok(data) = serde_json::from_str::<Value>(&value) {
                        let evidence = match event {
                            "Network.requestWillBeSent" => json!({"event":event,"id":data["requestId"],
                                "url":data["request"]["url"],"kind":data["type"]}),
                            "Network.responseReceived" => json!({"event":event,"id":data["requestId"],
                                "url":data["response"]["url"],"status":data["response"]["status"],
                                "mime":data["response"]["mimeType"]}),
                            "Network.loadingFailed" => json!({"event":event,"id":data["requestId"],
                                "error":data["errorText"],"blocked_reason":data["blockedReason"],"cors":data["corsErrorStatus"]}),
                            _ => json!({"event":event,"source":data["entry"]["source"],
                                "text":data["entry"]["text"].as_str().map(|value| value.chars().take(512).collect::<String>())}),
                        };
                        push(&log, evidence);
                    }
                }
                Ok(())
            }));
            unsafe { receiver.add_DevToolsProtocolEventReceived(&observe, &mut token) }.map_err(|_| FAILED)?;
        }
        for command in ["Network.enable", "Log.enable"] {
            let result = Rc::new(Cell::new(None));
            let finish = Rc::clone(&result);
            let callback = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, _| {
                finish.set(Some(status.is_ok()));
                Ok(())
            }));
            unsafe { core.CallDevToolsProtocolMethod(&HSTRING::from(command), &HSTRING::from("{}"), &callback) }
                .map_err(|_| FAILED)?;
            if !pump_until(Duration::from_secs(1), || result.get().is_some()) || result.get() != Some(true) {
                return Err(FAILED);
            }
        }
        Ok((requests, protocol))
    }

    pub(super) fn evaluate(controller: &ICoreWebView2Controller, script: &str, timeout: Duration) -> Option<serde_json::Value> {
        let core = unsafe { controller.CoreWebView2() }.ok()?;
        let cell = Rc::new(std::cell::RefCell::new(None));
        let result = Rc::clone(&cell);
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
            if status.is_ok() { *result.borrow_mut() = serde_json::from_str(&value).ok(); }
            Ok(())
        }));
        unsafe { core.ExecuteScript(&HSTRING::from(script), &handler) }.ok()?;
        pump_until(timeout, || cell.borrow().is_some());
        cell.borrow_mut().take()
    }

    pub fn pump_until(timeout: Duration, mut ready: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while !ready() && Instant::now() < deadline {
            let mut message = MSG::default();
            unsafe {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        ready()
    }
}
