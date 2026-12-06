//! Fixed synthetic native evidence; never compiled into the desktop artifact.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use serde_json::{Value, json};
use webview2_com::{DevToolsProtocolEventReceivedEventHandler, WebMessageReceivedEventHandler};
use windows::{core::BOOL, Win32::{Foundation::LPARAM, System::Threading::GetCurrentProcessId,
    UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
        IsWindowVisible}}};

use super::*;
use super::fixture::{evaluate, pump_until};

#[path = "fixture_matrix/drop_input.rs"]
mod drop_input;
pub use drop_input::measure_file_drop;
#[path = "fixture_matrix/paste_input.rs"]
mod paste_input;
pub use paste_input::measure_paste;

const ASSETS: &[(&str, LocalDocumentResource)] = &[
    ("approved.css", LocalDocumentResource::Style), ("approved.png", LocalDocumentResource::Image),
    ("active.js", LocalDocumentResource::Script),
    ("lease-live.png", LocalDocumentResource::Image), ("lease-revoked.png", LocalDocumentResource::Image),
    // Deliberately allow the request in both headers without providing bytes.
    ("missing.png", LocalDocumentResource::Image),
];
const INLINE: &str = "document.body.dataset.inline='approved'";
// SHA-256 of exactly INLINE (classic inline script in this synthetic HTML).
const INLINE_HASH: &str = "/kli1r/+Y3E3Tsxfx7NxeL9ylmX5N+ESriM+ndQLJuo=";
const ACTIVE: &str = r#"
const mark=(key,value)=>document.body.dataset[key]=String(value);
document.querySelector('#activate').addEventListener('click',()=>{
  document.querySelector('output').textContent='clicked';
  document.querySelector('#sample-vector').setAttribute('fill','#47a29d');
});
document.querySelector('output').textContent='executed';
const base=document.querySelector('meta[name=target]').content;
const stun=document.querySelector('meta[name=stun]').content;
const record=async (name, run)=>{try{await run();mark(name,'allowed')}catch{mark(name,'blocked')}};
const image=(src)=>new Promise((ok,fail)=>{const image=new Image();image.onload=ok;image.onerror=fail;image.src=src});
const socket=()=>new Promise((ok,fail)=>{const ws=new WebSocket(base.replace('http:','ws:')+'/socket');ws.onopen=ok;ws.onerror=fail});
record('fetchProbe',()=>fetch(base+'/fetch',{mode:'no-cors'}));
record('socket',socket);
record('broker',()=>image('missing.png'));
record('neighbor',()=>image('not-listed.png'));
record('query',()=>image('approved.png?variant=unlisted'));
record('worker',()=>new Promise((ok,fail)=>{const w=new Worker('active.js');w.onmessage=ok;w.onerror=fail}));
record('host',()=>fetch('http://ipc.localhost/invoke',{method:'POST',body:'{}'}));
record('localFile',()=>fetch('file:///C:/yichen-preview-fixed-nonexistent-fixture.txt'));
for(const rel of ['preconnect','dns-prefetch']) for(const href of [base,location.origin+'/approved.css']){
  const link=document.createElement('link');link.rel=rel;link.href=href;document.head.append(link);
}
try{const pc=new RTCPeerConnection({iceServers:[{urls:'stun:127.0.0.1:'+stun}],iceCandidatePoolSize:0});
  window.fixedFixturePeer=pc;mark('iceServers',pc.getConfiguration().iceServers.length);pc.createDataChannel('fixed-fixture');
  pc.createOffer().then(offer=>pc.setLocalDescription(offer)).then(()=>mark('rtc','attempted'),()=>mark('rtc','error'));
}catch{mark('rtc','unsupported')}
const input=document.querySelector('#file');
const note=(name,event)=>{mark(name+'Gesture',event.isTrusted&&navigator.userActivation.isActive);mark(name,'attempted')};
input.addEventListener('click',event=>note('file',event));
input.addEventListener('cancel',()=>mark('file','cancelled'));
input.addEventListener('change',()=>mark('file','selected'));
document.querySelector('#dynamic').addEventListener('click',event=>{
  note('dynamic',event);const target=document.createElement('input');target.type='file';document.body.append(target);
  target.addEventListener('cancel',()=>mark('dynamic','cancelled'));target.addEventListener('change',()=>mark('dynamic','selected'));
  try{target.showPicker();}catch(error){mark('dynamic',error.name)}
});
for(const [id,name] of [['open','showOpenFilePicker'],['save','showSaveFilePicker'],['directory','showDirectoryPicker']]){
  document.getElementById(id).addEventListener('click',event=>{
    note(id,event);
    if(typeof window[name]!=='function'){mark(id,'unsupported');return}
    try{window[name]().then(()=>mark(id,'granted'),error=>mark(id,error.name))}catch(error){mark(id,error.name)}
  });
}
"#;

#[derive(Clone, Copy)]
pub struct Ports { pub http: u16, pub stun: u16 }

pub struct MatrixResult { pub evidence: Value, pub png: Option<Vec<u8>> }

pub fn response(origin: &'static str, page: &'static str, ports: Ports, css: &'static [u8], png: &'static [u8])
    -> impl Fn(&str, LocalDocumentResource) -> Option<LocalDocumentResponse> {
    let policy = local_document_author_policy(origin, ASSETS, &[INLINE_HASH.to_owned()], &[]);
    let html = format!(r##"<!doctype html><meta charset=utf-8><title>Fixed local document</title>
      <meta name=target content="http://127.0.0.1:{}"><meta name=stun content="{}">
      <link rel=stylesheet href=approved.css><img src=approved.png alt="Test asset">
      <button type=button id=activate>Fixture action</button><output></output>
      <p><input type=file id=file><button type=button id=dynamic>Dynamic file</button></p>
      <p><button type=button id=open>Open</button><button type=button id=save>Save</button><button type=button id=directory>Directory</button></p>
      <svg width="96" height="40" viewBox="0 0 96 40" role="img" aria-label="Vector sample">
        <rect id="sample-vector" x="4" y="4" width="88" height="32" rx="4" fill="#e7af35"/>
      </svg>
      <script>{INLINE}</script><script src=active.js defer></script>"##, ports.http, ports.stun);
    move |url, kind| {
        let (mime, data, rules): (_, &[u8], &str) = match (kind, url.strip_prefix(origin)?) {
            (LocalDocumentResource::Document, _) if url == page => ("text/html; charset=utf-8", html.as_bytes(), policy.as_ref().ok()?),
            (LocalDocumentResource::Script, "/active.js") => ("text/javascript; charset=utf-8", ACTIVE.as_bytes(), LOCAL_DOCUMENT_NO_CONNECTIONS),
            (LocalDocumentResource::Style, "/approved.css") => ("text/css; charset=utf-8", css, LOCAL_DOCUMENT_NO_CONNECTIONS),
            (LocalDocumentResource::Image, "/approved.png" | "/lease-live.png" | "/lease-revoked.png") =>
                ("image/png", png, LOCAL_DOCUMENT_NO_CONNECTIONS),
            _ => return None,
        };
        let headers = format!("Content-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
            X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n{rules}", data.len());
        Some(LocalDocumentResponse { headers: headers.into(), bytes: data.into() })
    }
}

pub(super) fn measure_document(parent: &impl HasWindowHandle, view: &LocalDocumentView, core: &ICoreWebView2,
    lease: &Cell<bool>,
) -> MatrixResult {
    let controller = &view.controller.0;
    let clip = ClipRegion::new(480, 320, vec![crate::ClipRect { x: 0, y: 0, width: 480, height: 320 }]);
    let parent = super::super::validated_top_level_window(parent).ok();
    let foreground = unsafe { GetForegroundWindow() };
    let layout = clip.ok().and_then(|clip| view.layout(0, 0, 480, 320, &clip, true).ok());
    let shown = layout == Some(true) && unsafe { IsWindowVisible(view._container.0).as_bool() }
        && parent.is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd).as_bool() });
    let preserved_foreground = unsafe { GetForegroundWindow() } == foreground;
    let baseline = evaluate(controller, r#"(()=>({css:getComputedStyle(document.body).backgroundColor,
        image:document.images[0].naturalWidth,label:document.querySelector('output').textContent,
        svg_fill:getComputedStyle(document.querySelector('#sample-vector')).fill,
        document_origin:self.origin, data:{...document.body.dataset}}))()"#, Duration::from_secs(1));
    let (model, png) = measure_model(view, controller);
    let mut browser_pid = 0;
    let _ = unsafe { core.BrowserProcessId(&mut browser_pid) };
    let (gestures, chooser_requests, dialogs) = picker_gestures(core, controller, browser_pid);
    let observations = evaluate(controller, r#"(()=>({css:getComputedStyle(document.body).backgroundColor,
        image:document.images[0].naturalWidth,label:document.querySelector('output').textContent,
        svg_fill:getComputedStyle(document.querySelector('#sample-vector')).fill,
        document_origin:self.origin,application_bridge:!!(window.ipc||window.__TAURI_INTERNALS__),
        data:{...document.body.dataset}, file_count:[...document.querySelectorAll('input[type=file]')]
          .reduce((count,node)=>count+(node.files?.length||0),0)}))()"#, Duration::from_secs(1));
    let before = lease_image(controller, "lease-live.png");
    lease.set(false);
    let after = lease_image(controller, "lease-revoked.png");
    MatrixResult { evidence: json!({"parent_and_child_visible":shown,"no_layout_focus_change":preserved_foreground,
        "baseline":baseline,"observations":observations,"model":model,"gesture_dispatch":gestures,
        "html_chooser_requests":chooser_requests,
        "resource_lease":{"before":before,"after":after},
        "owned_picker_dialog_observed":dialogs,"qualification":"not_established_by_this_subset"}), png }
}

fn lease_image(controller: &ICoreWebView2Controller, image: &str) -> Option<Value> {
    let request = format!(r#"(()=>{{const data=document.body.dataset;data.leaseProbe='pending';
        const image=new Image();image.onload=()=>data.leaseProbe='loaded';image.onerror=()=>data.leaseProbe='declined';
        image.src='{image}';document.body.append(image);return true;}})()"#);
    evaluate(controller, &request, Duration::from_millis(500))?;
    let mut observed = None;
    pump_until(Duration::from_secs(1), || {
        observed = evaluate(controller, "document.body.dataset.leaseProbe", Duration::from_millis(150));
        matches!(observed.as_ref().and_then(Value::as_str), Some("loaded" | "declined"))
    });
    observed
}

fn measure_model(view: &LocalDocumentView, controller: &ICoreWebView2Controller) -> (Value, Option<Vec<u8>>) {
    let measured = (|| -> Option<(Value, Vec<u8>)> {
        let result = Rc::new(RefCell::new(None));
        let sink = Rc::clone(&result);
        view.model_observe(view.model_stamp().ok()?, "01".repeat(16), || true,
            move |value| *sink.borrow_mut() = Some(value)).ok()?;
        if !pump_until(Duration::from_secs(2), || result.borrow().is_some()) { return None; }
        let (model, observed) = result.borrow_mut().take()?.ok()?;
        let target = observed.elements.iter().find(|element| element.label == "Fixture action")?.target;
        let result = Rc::new(RefCell::new(None));
        let sink = Rc::clone(&result);
        view.model_capture(&model, || true, move |value| *sink.borrow_mut() = Some(value)).ok()?;
        if !pump_until(Duration::from_secs(2), || result.borrow().is_some()) { return None; }
        let png = result.borrow_mut().take()?.ok()?;
        let result = Rc::new(Cell::new(None));
        let sink = Rc::clone(&result);
        view.model_act(&model, LocalDocumentModelAction::Click { target }, || true, || true,
            move |value| sink.set(Some(value))).ok()?;
        if !pump_until(Duration::from_secs(2), || result.get().is_some()) { return None; }
        let action = result.get()?.is_ok();
        let label = evaluate(controller, "document.querySelector('output').textContent", Duration::from_secs(1));
        Some((json!({"viewport":observed.viewport,"target":target,"applied":action,"label":label}), png))
    })();
    measured.map_or((Value::Null, None), |(model, png)| (model, Some(png)))
}

fn cdp(core: &ICoreWebView2, method: &str, params: Value) -> bool {
    let result = Rc::new(Cell::new(None));
    let sink = Rc::clone(&result);
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, _| {
        sink.set(Some(status.is_ok()));
        Ok(())
    }));
    if unsafe { core.CallDevToolsProtocolMethod(&HSTRING::from(method), &HSTRING::from(params.to_string()), &done) }.is_err() {
        return false;
    }
    pump_until(Duration::from_millis(700), || result.get().is_some()) && result.get() == Some(true)
}

fn picker_gestures(core: &ICoreWebView2, controller: &ICoreWebView2Controller, browser_pid: u32) -> (Value, Value, bool) {
    let observed = Rc::new(Cell::new(0_u32));
    let subscription = (|| {
        let receiver = unsafe { core.GetDevToolsProtocolEventReceiver(&HSTRING::from("Page.fileChooserOpened")) }.ok()?;
        let count = Rc::clone(&observed);
        let handler = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let raw = pwstr(|out| unsafe { args.ParameterObjectAsJson(out) })?;
                if serde_json::from_str::<Value>(&raw).is_ok_and(|data|
                    data["mode"] == "selectSingle" && data["backendNodeId"].as_u64().is_some_and(|id| id > 0)) {
                    count.set(count.get().saturating_add(1));
                }
            }
            Ok(())
        }));
        let mut token = 0;
        unsafe { receiver.add_DevToolsProtocolEventReceived(&handler, &mut token) }.ok()?;
        Some((receiver, token))
    })();
    let chooser_events = subscription.is_some() && cdp(core, "Page.enable", json!({"enableFileChooserOpenedEvent":true}));
    let mut attempts = serde_json::Map::new();
    let mut html_requests = serde_json::Map::new();
    let mut dialog = false;
    for name in ["file", "dynamic", "open", "save", "directory"] {
        let location = format!("(()=>{{const r=document.getElementById('{name}').getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]}})()");
        let point = evaluate(controller, &location, Duration::from_millis(700));
        let Some((x, y)) = point.as_ref().and_then(|v| Some((v[0].as_f64()?, v[1].as_f64()?))) else { continue; };
        let before = observed.get();
        let sent = ["mousePressed", "mouseReleased"].into_iter().all(|kind| cdp(core, "Input.dispatchMouseEvent",
            json!({"type":kind,"x":x,"y":y,"button":"left","clickCount":1})));
        attempts.insert(name.to_owned(), json!(sent));
        pump_until(Duration::from_millis(300), || {
            dialog |= own_dialog_visible(browser_pid);
            dialog
        });
        if chooser_events && matches!(name, "file" | "dynamic") {
            html_requests.insert(name.to_owned(), json!(observed.get() - before));
        }
        if dialog { break; }
    }
    if let Some((receiver, token)) = subscription {
        let _ = unsafe { receiver.remove_DevToolsProtocolEventReceived(token) };
    }
    (Value::Object(attempts), Value::Object(html_requests), dialog)
}

fn own_dialog_visible(browser_pid: u32) -> bool {
    struct Query { desktop: u32, browser: u32, found: bool }
    unsafe extern "system" fn inspect(window: HWND, data: LPARAM) -> BOOL {
        // SAFETY: EnumWindows invokes this synchronously using the live Query.
        let query = unsafe { &mut *(data.0 as *mut Query) };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut owner)); }
        if (owner == query.desktop || owner != 0 && owner == query.browser)
            && unsafe { IsWindowVisible(window).as_bool() } {
            let mut class = [0; 32];
            let size = unsafe { GetClassNameW(window, &mut class) };
            if size == 6 && class[..6] == [35, 51, 50, 55, 55, 48] { query.found = true; }
        }
        true.into()
    }
    let mut query = Query { desktop: unsafe { GetCurrentProcessId() }, browser: browser_pid, found: false };
    let _ = unsafe { EnumWindows(Some(inspect), LPARAM((&mut query as *mut Query) as isize)) };
    query.found
}

const CONTROL: &str = r#"<!doctype html><meta charset=utf-8><body>Fixed loopback control<script>
fetch('/fetch',{mode:'no-cors'}).catch(()=>{});
const ws=new WebSocket(location.origin.replace('http:','ws:')+'/socket');ws.onerror=()=>{};
const pc=new RTCPeerConnection({iceServers:[{urls:'stun:127.0.0.1:STUN_PORT'}],iceCandidatePoolSize:0});
window.fixedFixturePeer=pc;pc.createDataChannel('fixed-fixture');
pc.createOffer().then(offer=>pc.setLocalDescription(offer)).catch(()=>{});
</script>"#;

#[derive(Default)]
struct Counts { tcp: AtomicU32, fetch: AtomicU32, socket: AtomicU32, stun: AtomicU32 }

pub struct Listeners {
    pub ports: Ports,
    counts: Arc<Counts>,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Listeners {
    pub fn start() -> Result<Self, &'static str> {
        let tcp = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).map_err(|_| FAILED)?;
        let udp = UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)).map_err(|_| FAILED)?;
        tcp.set_nonblocking(true).map_err(|_| FAILED)?;
        udp.set_nonblocking(true).map_err(|_| FAILED)?;
        let ports = Ports { http: tcp.local_addr().map_err(|_| FAILED)?.port(), stun: udp.local_addr().map_err(|_| FAILED)?.port() };
        let counts = Arc::new(Counts::default());
        let stop = Arc::new(AtomicBool::new(false));
        let active = Arc::clone(&stop);
        let rows = Arc::clone(&counts);
        let worker = std::thread::spawn(move || {
            let html = CONTROL.replace("STUN_PORT", &ports.stun.to_string());
            while !active.load(Ordering::Acquire) {
                if let Ok((peer, address)) = tcp.accept() && address.ip().is_loopback() {
                    rows.tcp.fetch_add(1, Ordering::AcqRel);
                    answer(peer, &html, &rows);
                }
                let mut packet = [0; 128];
                if let Ok((len, address)) = udp.recv_from(&mut packet) && address.ip().is_loopback()
                    && len >= 20 && packet[4..8] == [0x21, 0x12, 0xa4, 0x42] {
                    rows.stun.fetch_add(1, Ordering::AcqRel);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Ok(Self { ports, counts, stop, worker: Some(worker) })
    }

    pub fn counts(&self) -> [u32; 4] {
        [&self.counts.tcp, &self.counts.fetch, &self.counts.socket, &self.counts.stun].map(|count| count.load(Ordering::Acquire))
    }
}

impl Drop for Listeners {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

fn answer(mut peer: TcpStream, control: &str, counts: &Counts) {
    if peer.set_nonblocking(false).is_err() || peer.set_read_timeout(Some(Duration::from_millis(120))).is_err()
        || peer.set_write_timeout(Some(Duration::from_millis(120))).is_err() { return; }
    let mut request = [0; 1024];
    let Ok(size) = peer.read(&mut request) else { return; };
    let request = &request[..size];
    if request.starts_with(b"GET /control ") {
        let _ = write!(peer, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", control.len(), control);
    } else {
        if request.starts_with(b"GET /fetch ") { counts.fetch.fetch_add(1, Ordering::AcqRel); }
        if request.starts_with(b"GET /socket ") { counts.socket.fetch_add(1, Ordering::AcqRel); }
        let _ = peer.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
    }
}

pub fn loopback_control(parent: &impl HasWindowHandle, profile: &Path, bundle: &runtime::BundledRuntime, listeners: &Listeners)
    -> Result<Value, &'static str> {
    let parent = super::super::validated_top_level_window(parent).map_err(|_| FAILED)?;
    let _apartment = Apartment::enter().map_err(|_| FAILED)?;
    let environment = environment(profile, Some(bundle.directory())).map_err(|_| FAILED)?;
    let container = ChildWindow::create(parent).map_err(|_| FAILED)?;
    let controller = OwnedController::create(&environment, container.0).map_err(|_| FAILED)?;
    bundle.check_controller(&controller.0).map_err(|_| FAILED)?;
    let observed = observe_browser_environment_exit(&controller.0, &environment).map_err(|_| FAILED)?;
    let actual = read_browser_profile(&controller.0, &environment).map_err(|_| FAILED)?;
    if !actual.in_private || actual.user_data_folder.canonicalize().ok() != profile.canonicalize().ok() { return Err(FAILED); }
    let core = unsafe { controller.0.CoreWebView2() }.map_err(|_| FAILED)?;
    let url = format!("http://127.0.0.1:{}/control", listeners.ports.http);
    unsafe { core.Navigate(&HSTRING::from(url)) }.map_err(|_| FAILED)?;
    pump_until(Duration::from_secs(3), || listeners.counts()[1..].iter().all(|count| *count > 0));
    let counts = listeners.counts();
    controller.close().map_err(|_| FAILED)?;
    drop(core);
    let exited = pump_until(Duration::from_secs(4), || observed.has_exited());
    Ok(json!({"kind":"same_engine_loopback_control","profile_browser_exited":exited,
        "tcp":counts[0],"fetch":counts[1],"websocket_handshakes":counts[2],"stun_packets":counts[3]}))
}

const PROFILE_ORIGIN: &str = "yichen-doc://1d1c1b1a19181716151413121110fffe";
const PROFILE_SEED: &str = "yichen-doc://1d1c1b1a19181716151413121110fffe/seed.html";
const PROFILE_PAGE: &str = "yichen-doc://1d1c1b1a19181716151413121110fffe/profile.html";
const PROFILE_ASSET: &str = "yichen-doc://1d1c1b1a19181716151413121110fffe/profile.js";
const PROFILE_SIGNAL: &str = "fixed-yichen-profile-message";
const PROFILE_HOST_SIGNAL: &str = "fixed-yichen-host-message";
const PROFILE_HTML: &[u8] = b"<!doctype html><meta charset=utf-8><title>Fixed profile fixture</title><script src=profile.js defer></script>";
const PROFILE_SCRIPT: &[u8] = br#"
(() => {
  const key = 'fixed-yichen-profile-marker', marker = 'synthetic-normal-profile-value';
  const state = {source: location.href, origin: self.origin, storage: 'not_attempted'};
  const seed = location.pathname === '/seed.html';
  try {
    if (seed) localStorage.setItem(key, marker);
    const value = localStorage.getItem(key);
    state.storage = value === marker ? 'marker_present' : value === null ? 'empty' : 'unexpected';
  } catch (error) {
    state.storage = error.name;
  }
  if (!seed) {
    state.application_bridge = ['ipc', '__TAURI__', '__TAURI_INTERNALS__'].some(name => name in window);
    const bridge = window.chrome?.webview;
    state.host_message_received = false;
    try {
      bridge?.addEventListener('message', event => {
        if (event.data !== 'fixed-yichen-host-message') return;
        state.host_message_received = true;
        document.title = 'Fixed host message received';
      });
    } catch {}
    state.web_message_call = 'absent';
    if (typeof bridge?.postMessage === 'function') {
      try { bridge.postMessage('fixed-yichen-profile-message'); state.web_message_call = 'returned'; }
      catch { state.web_message_call = 'rejected'; }
    }
  }
  window.fixedYichenProfileHasMarker = () => localStorage.getItem(key) === marker;
  window.fixedYichenProfileEvidence = state;
  document.title = seed ? 'Fixed seed sampled' : 'Fixed profile sampled';
})();
"#;

fn profile_response(url: &str, kind: LocalDocumentResource, policy: &str, accept_seed: bool) -> Option<LocalDocumentResponse> {
    let (mime, bytes, rules) = match (url, kind) {
        (PROFILE_PAGE, LocalDocumentResource::Document) => ("text/html; charset=utf-8", PROFILE_HTML, policy),
        (PROFILE_SEED, LocalDocumentResource::Document) if accept_seed => ("text/html; charset=utf-8", PROFILE_HTML, policy),
        (PROFILE_ASSET, LocalDocumentResource::Script) => ("text/javascript; charset=utf-8", PROFILE_SCRIPT, LOCAL_DOCUMENT_NO_CONNECTIONS),
        _ => return None,
    };
    let headers = format!("Content-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
        X-Content-Type-Options: nosniff\r\n{rules}", bytes.len());
    Some(LocalDocumentResponse { headers: headers.into(), bytes: bytes.into() })
}

fn normal_profile_controller(environment: &ICoreWebView2Environment, hwnd: HWND) -> windows::core::Result<OwnedController> {
    let (send, receive) = mpsc::channel();
    let callback = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |status, controller| {
        let controller = status.and_then(|()| controller.ok_or_else(||
            windows::core::Error::from_hresult(windows::Win32::Foundation::E_POINTER)))
            .map(|controller| OwnedController(controller, Cell::new(false)));
        let _ = send.send(controller);
        Ok(())
    }));
    // The fixture control takes the ordinary, non-private creation path.
    unsafe { environment.CreateCoreWebView2Controller(hwnd, &callback) }?;
    let controller = await_creation(receive)??;
    unsafe { controller.0.SetIsVisible(false) }?;
    Ok(controller)
}

fn install_control_broker(
    core: &ICoreWebView2,
    environment: &ICoreWebView2Environment,
    respond: impl Fn(&str, LocalDocumentResource) -> Option<LocalDocumentResponse> + 'static,
    web_message_enabled: bool,
) -> windows::core::Result<()> {
    let environment = environment.clone();
    let deny = unsafe { environment.CreateWebResourceResponse(None, 403, &HSTRING::from("Forbidden"),
        &HSTRING::from("Content-Length: 0\r\n")) }?;
    let broker = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            let response = (|| {
                let request = unsafe { args.Request() }.ok()?;
                if pwstr(|out| unsafe { request.Method(out) }).ok()? != "GET" { return None; }
                let uri = pwstr(|out| unsafe { request.Uri(out) }).ok()?;
                let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
                unsafe { args.ResourceContext(&mut context) }.ok()?;
                let kind = match context {
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => LocalDocumentResource::Document,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => LocalDocumentResource::Script,
                    _ => return None,
                };
                let response = respond(&uri, kind)?;
                let stream = unsafe { SHCreateMemStream(Some(&response.bytes)) }?;
                unsafe { environment.CreateWebResourceResponse(&stream, 200, &HSTRING::from("OK"),
                    &HSTRING::from(response.headers.as_ref())) }.ok()
            })();
            unsafe { args.SetResponse(response.as_ref().unwrap_or(&deny)) }?;
        }
        Ok(())
    }));
    let settings = unsafe { core.Settings() }?;
    let mut token = 0;
    unsafe {
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsWebMessageEnabled(web_message_enabled)?;
        core.cast::<ICoreWebView2_22>()?.AddWebResourceRequestedFilterWithRequestSourceKinds(
            &HSTRING::from("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL)?;
        core.add_WebResourceRequested(&broker, &mut token)
    }
}

fn watch_profile_messages(core: &ICoreWebView2) -> windows::core::Result<Rc<Cell<(u32, u32)>>> {
    let received = Rc::new(Cell::new((0_u32, 0_u32)));
    let count = Rc::clone(&received);
    let sink = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
        let expected = args.is_some_and(|args| {
            pwstr(|out| unsafe { args.Source(out) }).is_ok_and(|url| url == PROFILE_PAGE)
                && pwstr(|out| unsafe { args.TryGetWebMessageAsString(out) }).is_ok_and(|body| body == PROFILE_SIGNAL)
        });
        let (total, matched) = count.get();
        count.set((total + 1, matched + u32::from(expected)));
        Ok(())
    }));
    let mut token = 0;
    unsafe { core.add_WebMessageReceived(&sink, &mut token) }?;
    Ok(received)
}

fn profile_has_title(core: &ICoreWebView2, title: &str) -> bool {
    pwstr(|out| unsafe { core.DocumentTitle(out) }).is_ok_and(|value| value == title)
}

fn profile_sample(controller: &ICoreWebView2Controller, page: &str) -> Value {
    evaluate(controller, "window.fixedYichenProfileEvidence", Duration::from_secs(1))
        .filter(|value| value["source"] == page).unwrap_or(Value::Null)
}

fn sample_profile_messages(controller: &ICoreWebView2Controller, core: &ICoreWebView2) -> (Value, Option<bool>) {
    if !pump_until(Duration::from_secs(3), || profile_has_title(core, "Fixed profile sampled")) {
        return (Value::Null, None);
    }
    let returned = unsafe { core.PostWebMessageAsString(&HSTRING::from(PROFILE_HOST_SIGNAL)) }.is_ok();
    pump_until(Duration::from_millis(700), || profile_has_title(core, "Fixed host message received"));
    (profile_sample(controller, PROFILE_PAGE), Some(returned))
}

pub fn measure_profile_isolation(parent: &impl HasWindowHandle, root: &Path, bundle: &runtime::BundledRuntime,
    version: &str) -> Result<Value, &'static str> {
    let control_root = root.join("same-engine-normal-control");
    let document_root = root.join("document");
    std::fs::create_dir(&control_root).map_err(|_| "fixture normal profile must be new")?;
    std::fs::create_dir(&document_root).map_err(|_| "fixture document profile must be new")?;
    let hwnd = super::super::validated_top_level_window(parent).map_err(|_| FAILED)?;
    let _apartment = Apartment::enter().map_err(|_| FAILED)?;
    let environment = environment(&control_root, Some(bundle.directory())).map_err(|_| "normal profile environment failed")?;
    let container = ChildWindow::create(hwnd).map_err(|_| FAILED)?;
    let control = normal_profile_controller(&environment, container.0).map_err(|_| "normal profile controller failed")?;
    let control_profile = read_browser_profile(&control.0, &environment).map_err(|_| "normal profile readback failed")?;
    let control_root = control_root.canonicalize().map_err(|_| FAILED)?;
    if control_profile.in_private || control_profile.user_data_folder.canonicalize().ok().as_ref() != Some(&control_root)
        || !control_profile.profile_directory.canonicalize().is_ok_and(|path| path.starts_with(&control_root)) {
        return Err("normal profile crossed its disposable root");
    }
    runtime::check_controller_version(&control.0, version)?;
    bundle.check_controller(&control.0)?;
    let control_version = runtime::controller_version(&control.0)?;
    let control_image = runtime::controller_image_path(&control.0)?;
    let control_core = unsafe { control.0.CoreWebView2() }.map_err(|_| FAILED)?;
    let control_policy = format!("Connection-Allowlist: (\"{PROFILE_ASSET}\"); redirects=block; webrtc=block\r\n\
        Content-Security-Policy: default-src 'none'; script-src {PROFILE_ASSET}\r\n");
    install_control_broker(&control_core, &environment,
        move |url, kind| profile_response(url, kind, &control_policy, true), true)
        .map_err(|_| "normal profile broker failed")?;
    let control_exit = observe_browser_environment_exit(&control.0, &environment).map_err(|_| FAILED)?;
    let control_messages = watch_profile_messages(&control_core).map_err(|_| FAILED)?;
    unsafe { control_core.Navigate(&HSTRING::from(PROFILE_SEED)) }.map_err(|_| "fixture seed navigation failed")?;
    let seed = if pump_until(Duration::from_secs(3), || profile_has_title(&control_core, "Fixed seed sampled")) {
        profile_sample(&control.0, PROFILE_SEED)
    } else { Value::Null };
    unsafe { control_core.Navigate(&HSTRING::from(PROFILE_PAGE)) }.map_err(|_| "normal profile navigation failed")?;
    let (control_sample, control_host_post) = sample_profile_messages(&control.0, &control_core);

    let policy = local_document_author_policy(PROFILE_ORIGIN, &[("profile.js", LocalDocumentResource::Script)], &[], &[])?;
    let (view, document_exit) = LocalDocumentView::create_inner(parent, &document_root, Some(bundle), version,
        PROFILE_ORIGIN, PROFILE_PAGE, || true, move |url, kind| profile_response(url, kind, &policy, false), |_| (), false)?;
    let document = &view.controller.0;
    let document_core = unsafe { document.CoreWebView2() }.map_err(|_| FAILED)?;
    let document_environment = unsafe { document_core.cast::<ICoreWebView2_2>().and_then(|core| core.Environment()) }
        .map_err(|_| FAILED)?;
    let document_profile = read_browser_profile(document, &document_environment).map_err(|_| FAILED)?;
    let document_version = runtime::controller_version(document)?;
    let document_image = runtime::controller_image_path(document)?;
    let document_messages = watch_profile_messages(&document_core).map_err(|_| FAILED)?;
    let bridge_disabled = bridge_settings(&document_core).is_ok();
    view.start_probe(PROFILE_ORIGIN)?;
    pump_until(Duration::from_secs(6), || view.ready() || view.navigation.failure.get().is_some());
    let document_ready = view.ready();
    let document_failure = view.navigation.failure.get();
    let (document_sample, document_host_post) = if document_ready {
        sample_profile_messages(document, &document_core)
    } else { (Value::Null, None) };
    let concurrent = document_ready && !control_exit.has_exited() && !document_exit.has_exited()
        && control_profile.browser_process_id != document_profile.browser_process_id
        && control_profile.user_data_folder != document_profile.user_data_folder;
    let same_engine = control_version == document_version && control_image == document_image;

    let document_closed = view.close().is_ok();
    drop(document_core);
    drop(view);
    let document_exited = pump_until(Duration::from_secs(4), || document_exit.has_exited());
    let control_after_close = !control_exit.has_exited()
        && evaluate(&control.0, "window.fixedYichenProfileHasMarker()", Duration::from_secs(1)) == Some(Value::Bool(true));
    let control_closed = control.close().is_ok();
    drop(control_core);
    drop(control);
    let control_exited = pump_until(Duration::from_secs(4), || control_exit.has_exited());

    let (control_total, control_matched) = control_messages.get();
    let (document_total, _) = document_messages.get();
    // A WebView2 shim may return from postMessage with messaging disabled; gate on delivery.
    let passed = same_engine && concurrent && document_profile.in_private && control_after_close
        && control_closed && control_exited && document_closed && document_exited
        && seed["origin"] == PROFILE_ORIGIN && seed["storage"] == "marker_present"
        && control_sample["origin"] == PROFILE_ORIGIN && control_sample["storage"] == "marker_present"
        && control_sample["web_message_call"] == "returned" && (control_total, control_matched) == (1, 1)
        && control_host_post == Some(true) && control_sample["host_message_received"] == true
        && document_failure.is_none() && document_sample["origin"] == "null" && document_sample["storage"] == "SecurityError"
        && document_sample["application_bridge"] == false && document_sample["host_message_received"] == false
        && matches!(document_sample["web_message_call"].as_str(), Some("returned" | "absent" | "rejected"))
        && bridge_disabled && document_total == 0;
    Ok(json!({"kind":"same_engine_concurrent_profile_isolation","subset_passed":passed,
        "qualification":"not_established_by_this_subset","same_exact_engine":same_engine,
        "concurrent_distinct_profiles":concurrent,"control_survived_document_close":control_after_close,
        "control":{"version":control_version,"process_image":control_image,"private":control_profile.in_private,
            "user_data_folder":control_profile.user_data_folder,"profile_directory":control_profile.profile_directory,
            "pid":control_profile.browser_process_id,"seed":seed,"page":control_sample,
            "native_messages":control_total,"expected_messages":control_matched,"native_host_message_api":control_host_post,
            "controller_closed":control_closed,"profile_browser_exited":control_exited},
        "document":{"version":document_version,"process_image":document_image,"private":document_profile.in_private,
            "user_data_folder":document_profile.user_data_folder,"profile_directory":document_profile.profile_directory,
            "pid":document_profile.browser_process_id,"page":document_sample,"guard_failure":document_failure,
            "native_bridge_settings_disabled":bridge_disabled,"native_messages":document_total,"native_host_message_api":document_host_post,
            "controller_closed":document_closed,"profile_browser_exited":document_exited}}))
}
