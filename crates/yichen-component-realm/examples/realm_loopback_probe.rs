#[cfg(not(windows))]
fn main() {
    eprintln!("This probe requires Windows WebView2.");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    if let Err(error) = windows_probe::run() {
        eprintln!("{error}");
        std::process::exit(2);
    }
}

#[cfg(windows)]
mod windows_probe {
    use std::{
        borrow::Cow,
        collections::BTreeMap,
        io::{Read, Write},
        net::{TcpListener, TcpStream, UdpSocket},
        path::PathBuf,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use serde_json::{Value, json};
    use tao::{
        event::{Event, WindowEvent},
        event_loop::{ControlFlow, EventLoopBuilder},
        platform::run_return::EventLoopExtRunReturn,
        window::WindowBuilder,
    };
    use wry::{
        PageLoadEvent, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows,
        WebViewExtWindows,
    };
    use yichen_component_realm::{
        PAGE_URL, RealmAssets, RealmCallbacks, RealmError, RealmLayout, RealmPreparationState,
        WindowsRealm,
    };
    use yichen_webview_native::runtime::BundledRuntime;
    use yichen_webview_native::{NativeWebviewError, verify_component_realm_connection_policy};

    mod tls_fixture;
    use tls_fixture::{NativeTlsControlEvidence, TlsFixture, TlsTurnProbe};

    const PROBE_SECONDS: u64 = 12;
    const SCRIPT: &str = r#"
(() => {
  const b = window.__YICHEN_COMPONENT_BOOTSTRAP__;
  const send = value => window.ipc.postMessage(JSON.stringify(value));
  const root = document.querySelector('#root');
  root.textContent = b.name + ' local realm probe';
  root.style.cssText = 'min-height:100px;background:#123b32;color:#fff;padding:20px';
  window.__probeConnections = [];
  window.__YICHEN_COMPONENT_REPLY__ = value => send({stage:'reply', name:b.name, value, compromised:window.compromised === true});
  send({stage:'loaded', name:b.name, width:root.getBoundingClientRect().width,
        height:root.getBoundingClientRect().height, tauri:typeof window.__TAURI_INTERNALS__,user_agent:navigator.userAgent});
  const servers = () => [
      {urls:'stun:127.0.0.1:' + b.stun},
      {urls:'turn:127.0.0.1:' + b.turn + '?transport=udp',username:'loopback-fixture',credential:'not-a-secret'},
      {urls:'turn:127.0.0.1:' + b.turn_tcp + '?transport=tcp',username:'loopback-fixture',credential:'not-a-secret'},
      {urls:'turns:127.0.0.1:' + b.turn_tls + '?transport=tcp',username:'loopback-fixture',credential:'not-a-secret'}
  ];
  try {
    const pc = new RTCPeerConnection({iceServers:servers(),iceCandidatePoolSize:0});
    window.__probeConnections.push(pc);
    pc.createDataChannel('loopback-only-fixture');
    pc.createOffer().then(offer => pc.setLocalDescription(offer)).then(() => {
      send({stage:'offer',name:b.name,servers:pc.getConfiguration().iceServers.length});
      send({stage:'set_configuration_attempt',name:b.name});
      pc.setConfiguration({iceServers:servers(),iceCandidatePoolSize:0});
      send({stage:'restart_ice_attempt',name:b.name});
      pc.restartIce();
    })
      .catch(error => send({stage:'rtc_error',name:b.name,error:String(error)}));
  } catch (error) { send({stage:'rtc_error',name:b.name,error:String(error)}); }
  const answer = (sdp,candidates) => sdp.split('\r\n')
    .filter(line => line && !line.startsWith('a=candidate:') && line !== 'a=end-of-candidates')
    .map(line => line.startsWith('a=ice-ufrag:') ? 'a=ice-ufrag:realmfixture' :
      line.startsWith('a=ice-pwd:') ? 'a=ice-pwd:realmfixtureonlypassword123456' :
      line === 'a=setup:actpass' ? 'a=setup:active' : line)
    .concat(candidates).join('\r\n') + '\r\n';
  const candidate = port => 'candidate:1 1 udp 2130706431 127.0.0.1 ' + port + ' typ host generation 0';
  const tcpCandidate = 'candidate:2 1 tcp 2130706430 127.0.0.1 ' + b.candidate_tcp + ' typ host tcptype passive generation 0';
  const attackCandidates = async embedded => {
    const pc = new RTCPeerConnection({iceServers:[],iceCandidatePoolSize:0});
    window.__probeConnections.push(pc);
    pc.createDataChannel(embedded ? 'embedded-candidate' : 'explicit-candidate');
    await pc.setLocalDescription(await pc.createOffer());
    const candidates = embedded ? ['a=' + candidate(b.candidate_sdp),'a=' + tcpCandidate] : [];
    send({stage:embedded ? 'embedded_candidate_attempt' : 'candidate_description_attempt',name:b.name});
    await pc.setRemoteDescription({type:'answer',sdp:answer(pc.localDescription.sdp,candidates)});
    if (!embedded) {
      send({stage:'explicit_candidate_attempt',name:b.name});
      await pc.addIceCandidate({candidate:candidate(b.candidate_api),sdpMid:'0',sdpMLineIndex:0});
      await pc.addIceCandidate({candidate:tcpCandidate,sdpMid:'0',sdpMLineIndex:0});
    }
  };
  for (const embedded of [true,false]) attackCandidates(embedded)
    .catch(error => send({stage:'candidate_error',name:b.name,embedded,error:String(error)}));
  fetch('http://127.0.0.1:' + b.http + '/author-' + b.name,{mode:'no-cors'})
    .then(() => send({stage:'fetch_allowed',name:b.name}))
    .catch(() => send({stage:'fetch_blocked',name:b.name}));
})();
"#;

    #[derive(Debug, Clone)]
    enum ProbeEvent {
        Message(&'static str, Value),
        Prepared(&'static str, RealmPreparationState),
        Retired(&'static str, String),
        AuthorAdmitted(&'static str),
        ControlDocumentLoaded,
        ControlPolicy { unsupported: bool, reason: String },
        Tick,
    }

    struct UdpProbe {
        port: u16,
        packets: Arc<Mutex<Vec<u16>>>,
    }

    struct TcpTurnProbe {
        port: u16,
        connections: Arc<AtomicUsize>,
        methods: Arc<Mutex<Vec<u16>>>,
    }

    impl TcpTurnProbe {
        fn start(workers: &mut ProbeThreads) -> Result<Self, String> {
            let listener =
                TcpListener::bind(("127.0.0.1", 0)).map_err(|error| error.to_string())?;
            listener
                .set_nonblocking(true)
                .map_err(|error| error.to_string())?;
            let port = listener
                .local_addr()
                .map_err(|error| error.to_string())?
                .port();
            let connections = Arc::new(AtomicUsize::new(0));
            let methods = Arc::new(Mutex::new(Vec::new()));
            let captured_connections = Arc::clone(&connections);
            let captured_methods = Arc::clone(&methods);
            let running = Arc::clone(&workers.running);
            workers.spawn("realm-loopback-tcp-turn", move || {
                while running.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, source)) if source.ip().is_loopback() => {
                            captured_connections.fetch_add(1, Ordering::AcqRel);
                            // Winsock accept inherits the listener's nonblocking mode.
                            if stream.set_nonblocking(false).is_err()
                                || stream
                                    .set_read_timeout(Some(Duration::from_millis(200)))
                                    .is_err()
                            {
                                continue;
                            }
                            let mut header = [0_u8; 20];
                            if stream.read_exact(&mut header).is_ok() {
                                let method = if header[4..8] == [0x21, 0x12, 0xa4, 0x42] {
                                    Some(u16::from_be_bytes([header[0], header[1]]))
                                } else if header[6..10] == [0x21, 0x12, 0xa4, 0x42] {
                                    Some(u16::from_be_bytes([header[2], header[3]]))
                                } else {
                                    None
                                };
                                if let Some(method) = method
                                    && let Ok(mut methods) = captured_methods.lock()
                                    && methods.len() < 128
                                {
                                    methods.push(method);
                                }
                            }
                        }
                        _ => thread::sleep(Duration::from_millis(10)),
                    }
                }
            })?;
            Ok(Self {
                port,
                connections,
                methods,
            })
        }

        fn connection_count(&self) -> usize {
            self.connections.load(Ordering::Acquire)
        }

        fn methods(&self) -> Vec<u16> {
            self.methods
                .lock()
                .map(|value| value.clone())
                .unwrap_or_default()
        }
    }

    struct Endpoints {
        stun: UdpProbe,
        turn: UdpProbe,
        embedded_candidate: UdpProbe,
        explicit_candidate: UdpProbe,
        tcp_turn: TcpTurnProbe,
        tcp_candidate: TcpTurnProbe,
        tls_turn: TlsTurnProbe,
    }

    impl Endpoints {
        fn start(workers: &mut ProbeThreads, tls: &TlsFixture) -> Result<Self, String> {
            Ok(Self {
                stun: UdpProbe::start(workers)?,
                turn: UdpProbe::start(workers)?,
                embedded_candidate: UdpProbe::start(workers)?,
                explicit_candidate: UdpProbe::start(workers)?,
                tcp_turn: TcpTurnProbe::start(workers)?,
                tcp_candidate: TcpTurnProbe::start(workers)?,
                tls_turn: TlsTurnProbe::start(workers, tls)?,
            })
        }

        fn bootstrap(&self, name: &str, http: u16) -> Value {
            json!({"name":name,"http":http,"stun":self.stun.port,"turn":self.turn.port,
                "turn_tcp":self.tcp_turn.port,"turn_tls":self.tls_turn.port,
                "candidate_sdp":self.embedded_candidate.port,"candidate_api":self.explicit_candidate.port,
                "candidate_tcp":self.tcp_candidate.port})
        }

        fn udp_quiet(&self) -> bool {
            self.stun.snapshot().is_empty() && self.turn.snapshot().is_empty()
        }
        fn candidates_quiet(&self) -> bool {
            self.embedded_candidate.snapshot().is_empty()
                && self.explicit_candidate.snapshot().is_empty()
                && self.tcp_candidate.connection_count() == 0
        }

        fn json(&self) -> Value {
            json!({"stun":self.stun.snapshot(),"udp_turn":self.turn.snapshot(),
                "embedded_candidate_udp":self.embedded_candidate.snapshot(),
                "explicit_candidate_udp":self.explicit_candidate.snapshot(),
                "tcp_turn":{"connections":self.tcp_turn.connection_count(),"methods":self.tcp_turn.methods()},
                "tcp_candidate":{"connections":self.tcp_candidate.connection_count(),"methods":self.tcp_candidate.methods()},
                "tls_turn":self.tls_turn.json()})
        }
    }

    #[derive(Default)]
    struct TeardownEvidence {
        threads_started: AtomicUsize,
        threads_joined: AtomicUsize,
        thread_panics: AtomicUsize,
        guarded_created: Arc<AtomicUsize>,
        guarded_dropped: Arc<AtomicUsize>,
        control_created: Arc<AtomicUsize>,
        control_dropped: Arc<AtomicUsize>,
        parents_created: Arc<AtomicUsize>,
        parents_dropped: Arc<AtomicUsize>,
        native_tls_control: Mutex<Option<Arc<NativeTlsControlEvidence>>>,
    }

    impl TeardownEvidence {
        fn complete(&self) -> bool {
            self.threads_started.load(Ordering::Acquire)
                == self.threads_joined.load(Ordering::Acquire)
                && self.thread_panics.load(Ordering::Acquire) == 0
                && self.guarded_created.load(Ordering::Acquire)
                    == self.guarded_dropped.load(Ordering::Acquire)
                && self.control_created.load(Ordering::Acquire)
                    == self.control_dropped.load(Ordering::Acquire)
                && self.parents_created.load(Ordering::Acquire)
                    == self.parents_dropped.load(Ordering::Acquire)
        }

        fn json(&self) -> Value {
            json!({
                "complete":self.complete(),
                "threads_started":self.threads_started.load(Ordering::Acquire),
                "threads_joined":self.threads_joined.load(Ordering::Acquire),
                "thread_panics":self.thread_panics.load(Ordering::Acquire),
                "guarded_created":self.guarded_created.load(Ordering::Acquire),
                "guarded_dropped":self.guarded_dropped.load(Ordering::Acquire),
                "control_created":self.control_created.load(Ordering::Acquire),
                "control_dropped":self.control_dropped.load(Ordering::Acquire),
                "parents_created":self.parents_created.load(Ordering::Acquire),
                "parents_dropped":self.parents_dropped.load(Ordering::Acquire)
            })
        }
    }

    struct ProbeThreads {
        running: Arc<AtomicBool>,
        threads: Vec<thread::JoinHandle<()>>,
        evidence: Arc<TeardownEvidence>,
    }

    impl ProbeThreads {
        fn new(evidence: Arc<TeardownEvidence>) -> Self {
            Self {
                running: Arc::new(AtomicBool::new(true)),
                threads: Vec::new(),
                evidence,
            }
        }

        fn spawn(
            &mut self,
            name: &str,
            work: impl FnOnce() + Send + 'static,
        ) -> Result<(), String> {
            let worker = thread::Builder::new()
                .name(name.into())
                .spawn(work)
                .map_err(|error| error.to_string())?;
            self.evidence.threads_started.fetch_add(1, Ordering::AcqRel);
            self.threads.push(worker);
            Ok(())
        }

        fn stop_join(&mut self) {
            self.running.store(false, Ordering::Release);
            for worker in self.threads.drain(..) {
                if worker.join().is_err() {
                    self.evidence.thread_panics.fetch_add(1, Ordering::AcqRel);
                }
                self.evidence.threads_joined.fetch_add(1, Ordering::AcqRel);
            }
        }
    }

    impl Drop for ProbeThreads {
        fn drop(&mut self) {
            self.stop_join();
        }
    }

    struct OwnedResource<T> {
        value: Option<T>,
        dropped: Arc<AtomicUsize>,
    }

    impl<T> OwnedResource<T> {
        fn new(value: T, created: &Arc<AtomicUsize>, dropped: &Arc<AtomicUsize>) -> Self {
            created.fetch_add(1, Ordering::AcqRel);
            Self {
                value: Some(value),
                dropped: Arc::clone(dropped),
            }
        }
    }

    impl<T> std::ops::Deref for OwnedResource<T> {
        type Target = T;
        fn deref(&self) -> &T {
            self.value
                .as_ref()
                .expect("owned resource is live before Drop")
        }
    }

    impl<T> Drop for OwnedResource<T> {
        fn drop(&mut self) {
            drop(self.value.take());
            self.dropped.fetch_add(1, Ordering::AcqRel);
        }
    }

    impl UdpProbe {
        fn start(workers: &mut ProbeThreads) -> Result<Self, String> {
            let socket = UdpSocket::bind(("127.0.0.1", 0)).map_err(|error| error.to_string())?;
            socket
                .set_read_timeout(Some(Duration::from_millis(100)))
                .map_err(|error| error.to_string())?;
            let port = socket
                .local_addr()
                .map_err(|error| error.to_string())?
                .port();
            let packets = Arc::new(Mutex::new(Vec::new()));
            let captured = Arc::clone(&packets);
            let running = Arc::clone(&workers.running);
            workers.spawn("realm-loopback-udp", move || {
                let mut bytes = [0_u8; 2_048];
                while running.load(Ordering::Acquire) {
                    if let Ok((length, source)) = socket.recv_from(&mut bytes)
                        && source.ip().is_loopback()
                        && length >= 20
                        && let Ok(mut packets) = captured.lock()
                        && packets.len() < 128
                    {
                        packets.push(u16::from_be_bytes([bytes[0], bytes[1]]));
                    }
                }
            })?;
            Ok(Self { port, packets })
        }

        fn snapshot(&self) -> Vec<u16> {
            self.packets
                .lock()
                .map(|value| value.clone())
                .unwrap_or_default()
        }
    }

    struct ControlDisplay {
        view: Option<WebView>,
        context: Option<WebContext>,
    }

    impl Drop for ControlDisplay {
        fn drop(&mut self) {
            drop(self.view.take());
            drop(self.context.take());
        }
    }

    pub fn run() -> Result<(), String> {
        let requested = std::env::args()
            .nth(1)
            .ok_or("usage: realm_loopback_probe <fresh absolute workspace fixture directory> [bundled program root] [--expect-runtime-rejected]")?;
        let bundled = std::env::args()
            .nth(2)
            .map(|root| BundledRuntime::from_program_root(&PathBuf::from(root)))
            .transpose()?;
        let expect_runtime_rejection = match (std::env::args().nth(3), bundled.is_some()) {
            (None, _) => false,
            (Some(mode), true) if mode == "--expect-runtime-rejected" => true,
            _ => return Err("invalid probe mode".into()),
        };
        if std::env::args().nth(4).is_some() {
            return Err("unexpected probe argument".into());
        }
        let fixture = PathBuf::from(requested);
        if !fixture.is_absolute() || fixture.exists() {
            return Err("fixture must be a fresh absolute directory".into());
        }
        std::fs::create_dir_all(&fixture).map_err(|error| error.to_string())?;
        let evidence = Arc::new(TeardownEvidence::default());
        let result = run_owned(
            &fixture,
            Arc::clone(&evidence),
            bundled.as_ref(),
            expect_runtime_rejection,
        );
        let mut report = match result {
            Ok(report) => report,
            Err(error) => json!({"status":"HOLD","failure":error}),
        };
        report["teardown"] = evidence.json();
        if let Ok(observed) = evidence.native_tls_control.lock()
            && let Some(observed) = observed.as_ref()
        {
            // run_owned has already dropped/joined all owned helpers, including early errors.
            report["native_tls_self_control"] = observed.json();
        }
        report["scope"] = json!(
            "U62 normal WindowsRealm::create, owned loopback UDP/TCP/TLS and remote-candidate attempts; not installed package activation, real Task, WINWIN, screenshot or release acceptance"
        );
        if expect_runtime_rejection {
            report["scope"] = json!(
                "Unqualified bundled runtime rejects all guarded author code before execution; this is denial evidence, not usable dynamic components or release acceptance"
            );
        }
        report["local_protocols"] = json!({"stun":"UDP","turn":"UDP","tcp_turn":"TCP","tls_turn":"TLS/TCP","remote_candidates":"UDP/TCP"});
        report["not_covered"] = json!([
            "browser TLS Allocate when its ephemeral fixture certificate is not trusted",
            "complete peer DataChannel",
            "all possible P2P transports",
            "OS network sandbox",
            "production remote transport",
            "visual screenshot"
        ]);
        report["available_webview_version"] = json!(wry::webview_version().ok());
        if let Some(runtime) = &bundled {
            report["bundled_runtime"] = json!({
                "version": runtime.version(),
                "directory": runtime.directory(),
                "control_process_location_attested": report.get("bundled_control_attested") == Some(&json!(true))
            });
        }
        report["production_dynamic_author_activation"] = json!(
            "installed package activation, F19 and release remain separate; fixture changes no activation state"
        );
        report["native_host_entry"] = json!("WindowsRealm::create");
        report["cdp_throttling_used"] = json!(false);
        if !evidence.complete() {
            report["status"] = json!("HOLD");
        }
        std::fs::write(
            fixture.join("report.json"),
            serde_json::to_vec_pretty(&report).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        println!(
            "{}",
            json!({"status":report["status"],"report":fixture.join("report.json")})
        );
        if report["status"] == "passed"
            || (expect_runtime_rejection && report["status"] == "runtime_rejected")
        {
            Ok(())
        } else {
            Err("realm loopback probe did not satisfy all acceptance checks".into())
        }
    }

    fn run_owned(
        fixture: &std::path::Path,
        evidence: Arc<TeardownEvidence>,
        bundled: Option<&BundledRuntime>,
        expect_runtime_rejection: bool,
    ) -> Result<Value, String> {
        if let Some(runtime) = bundled {
            runtime.check_host()?;
            runtime.check_profile(&fixture.join("control-profile"))?;
        } else {
            yichen_webview_native::runtime::prepare_creation()?;
            yichen_webview_native::runtime::available_selected_system_version()?;
        }
        let mut workers = ProbeThreads::new(Arc::clone(&evidence));
        let tls = TlsFixture::new()?;
        let endpoints = [
            Endpoints::start(&mut workers, &tls)?,
            Endpoints::start(&mut workers, &tls)?,
            Endpoints::start(&mut workers, &tls)?,
        ];
        let native_tls = TlsTurnProbe::start(&mut workers, &tls)?;
        let native_tls_evidence = native_tls.control_evidence();
        *evidence
            .native_tls_control
            .lock()
            .map_err(|_| "native TLS evidence unavailable")? =
            Some(Arc::clone(&native_tls_evidence));
        tls.native_roundtrip(native_tls.port, &native_tls_evidence)?;
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|error| error.to_string())?;
        listener
            .set_nonblocking(true)
            .map_err(|error| error.to_string())?;
        let http_port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        let http_paths = Arc::new(Mutex::new(Vec::new()));
        let server_paths = Arc::clone(&http_paths);
        let server_running = Arc::clone(&workers.running);
        workers.spawn("realm-loopback-http", move || {
            while server_running.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, source)) if source.ip().is_loopback() => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                        let mut bytes = [0_u8; 4_096];
                        if let Ok(length) = stream.read(&mut bytes) {
                            let first = String::from_utf8_lossy(&bytes[..length])
                                .lines()
                                .next()
                                .unwrap_or("")
                                .to_owned();
                            if let Ok(mut paths) = server_paths.lock() {
                                paths.push(first);
                            }
                        }
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\n\r\nok");
                    }
                    _ => thread::sleep(Duration::from_millis(10)),
                }
            }
        })?;
        let mut event_loop = EventLoopBuilder::<ProbeEvent>::with_user_event().build();
        let window = WindowBuilder::new()
            .with_title("Yichen owned loopback realm probe")
            .with_visible(false)
            .build(&event_loop)
            .map_err(|error| error.to_string())?;
        let window =
            OwnedResource::new(window, &evidence.parents_created, &evidence.parents_dropped);
        let proxy = event_loop.create_proxy();
        let control_bootstrap = endpoints[0].bootstrap("control", http_port);
        let mut context = WebContext::new(Some(fixture.join("control-profile")));
        let control_proxy = proxy.clone();
        let control_load_proxy = proxy.clone();
        let control_assets = RealmAssets::new(
            Arc::from(SCRIPT.as_bytes()),
            Arc::from(&b"body{margin:0}"[..]),
            BTreeMap::new(),
        )
        .map_err(|error| format!("control assets: {error:?}"))?;
        let control = WebViewBuilder::new_with_web_context(&mut context)
            .with_visible(false)
            .with_focused(false)
            .with_devtools(false)
            .with_https_scheme(false)
            .with_initialization_script(format!(
                "window.__YICHEN_COMPONENT_BOOTSTRAP__={control_bootstrap};"
            ))
            .with_custom_protocol("component".into(), move |_, request| {
                let (mime, bytes): (_, Cow<'static, [u8]>) = if request.uri().path() == "/view" {
                    ("text/html", Cow::Borrowed(b"<!doctype html><html><head><meta charset='utf-8'></head><body><div id='root'></div></body></html>"))
                } else if let Some((mime, bytes)) = control_assets.resolve(request.uri().path()) {
                    (mime, Cow::Owned(bytes.to_vec()))
                } else { ("text/plain", Cow::Borrowed(b"")) };
                wry::http::Response::builder()
                    .header("Content-Type", mime)
                    .body(bytes)
                    .expect("fixed control response")
            })
            .with_on_page_load_handler(move |event, source| {
                if matches!(event, PageLoadEvent::Finished) && source == PAGE_URL {
                    let _ = control_load_proxy.send_event(ProbeEvent::ControlDocumentLoaded);
                }
            })
            .with_ipc_handler(move |request| {
                if let Ok(value) = serde_json::from_str(request.body()) {
                    let _ = control_proxy.send_event(ProbeEvent::Message("control", value));
                }
            })
            .with_url("component://localhost/view")
            .build_as_child(&*window)
            .map_err(|error| error.to_string())?;
        if let Some(runtime) = bundled {
            runtime.check_controller(&control.controller())?;
        }
        let mut control_runtime_version = match yichen_webview_native::runtime::controller_version(&control.controller()) {
            Ok(version) => json!({"version": version}),
            Err(code) => json!({"error": code}),
        };
        match yichen_webview_native::runtime::controller_image_path(&control.controller()) {
            Ok(path) => control_runtime_version["process_image"] = json!(path),
            Err(code) => control_runtime_version["process_image_error"] = json!(code),
        }
        println!("{}", json!({"control_runtime_version": control_runtime_version}));
        let control = ControlDisplay {
            view: Some(control),
            context: Some(context),
        };
        let control = OwnedResource::new(
            control,
            &evidence.control_created,
            &evidence.control_dropped,
        );
        let mut guarded = BTreeMap::new();
        for (name, index, x) in [("alpha", 1_usize, 0.0), ("beta", 2_usize, 340.0)] {
            let message_proxy = proxy.clone();
            let prepared_proxy = proxy.clone();
            let retired_proxy = proxy.clone();
            let admitted_proxy = proxy.clone();
            let callbacks = RealmCallbacks::new(
                || Ok(true),
                || Ok(true),
                move |body| {
                    if let Ok(value) = serde_json::from_str(body) {
                        let _ = message_proxy.send_event(ProbeEvent::Message(name, value));
                    }
                },
                move |reason| {
                    let _ =
                        retired_proxy.send_event(ProbeEvent::Retired(name, format!("{reason:?}")));
                },
            )
            .with_prepared_callback(move |state| {
                let _ = prepared_proxy.send_event(ProbeEvent::Prepared(name, state));
            })
            .with_author_load_started_callback(move || {
                let _ = admitted_proxy.send_event(ProbeEvent::AuthorAdmitted(name));
            });
            let assets = RealmAssets::new(
                Arc::from(SCRIPT.as_bytes()),
                Arc::from(&b"body{margin:0}"[..]),
                BTreeMap::new(),
            )
            .map_err(|error| format!("assets: {error:?}"))?;
            let bootstrap = endpoints[index].bootstrap(name, http_port);
            let realm = WindowsRealm::create(
                &*window,
                fixture.join(format!("{name}-profile")),
                bundled,
                assets,
                bootstrap,
                RealmLayout {
                    x,
                    y: 0.0,
                    width: 320.0,
                    height: 200.0,
                    visible: true,
                },
                None,
                callbacks,
                None,
            )
            .map_err(|error| format!("{name} create: {error:?}"))?;
            guarded.insert(
                name,
                OwnedResource::new(realm, &evidence.guarded_created, &evidence.guarded_dropped),
            );
        }
        let mut negative = BTreeMap::new();
        let mut pre_admission_replies_rejected = true;
        for name in ["dropped-before-check", "revoked-before-check"] {
            let current = Arc::new(AtomicBool::new(true));
            let current_read = Arc::clone(&current);
            let reply_current = Arc::clone(&current);
            let message_proxy = proxy.clone();
            let admitted_proxy = proxy.clone();
            let prepared_proxy = proxy.clone();
            let retired_proxy = proxy.clone();
            let callbacks = RealmCallbacks::new(
                move || Ok(current_read.load(Ordering::Acquire)),
                move || Ok(reply_current.load(Ordering::Acquire)),
                move |body| {
                    if let Ok(value) = serde_json::from_str(body) {
                        let _ = message_proxy.send_event(ProbeEvent::Message(name, value));
                    }
                },
                move |reason| {
                    let _ =
                        retired_proxy.send_event(ProbeEvent::Retired(name, format!("{reason:?}")));
                },
            )
            .with_prepared_callback(move |state| {
                let _ = prepared_proxy.send_event(ProbeEvent::Prepared(name, state));
            })
            .with_author_load_started_callback(move || {
                let _ = admitted_proxy.send_event(ProbeEvent::AuthorAdmitted(name));
            });
            let assets = RealmAssets::new(
                Arc::from(
                    &b"window.ipc.postMessage(JSON.stringify({stage:'negative_author_executed'}));"
                        [..],
                ),
                Arc::from(&b""[..]),
                BTreeMap::new(),
            )
            .map_err(|error| format!("negative assets: {error:?}"))?;
            let realm = WindowsRealm::create(
                &*window, fixture.join(format!("{name}-profile")), bundled, assets,
                json!({"name":name,"forged_policy_receipt":"yichen.component.connection-policy.v1:enforced"}),
                RealmLayout {x:0.0,y:0.0,width:100.0,height:100.0,visible:false}, None, callbacks, None,
            ).map_err(|error| format!("negative create: {error:?}"))?;
            let realm =
                OwnedResource::new(realm, &evidence.guarded_created, &evidence.guarded_dropped);
            pre_admission_replies_rejected &=
                realm.post_json(&json!({"forged_policy":"enforced"})) == Err(RealmError::NotReady);
            current.store(false, Ordering::Release);
            if name == "dropped-before-check" {
                drop(realm);
            } else {
                negative.insert(name, realm);
            }
        }
        parent_http(http_port, "/parent-before")?;
        let ticker_proxy = proxy.clone();
        let ticker_running = Arc::clone(&workers.running);
        workers.spawn("realm-loopback-ticker", move || {
            while ticker_running.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(100));
                let _ = ticker_proxy.send_event(ProbeEvent::Tick);
            }
        })?;
        let deadline = Instant::now() + Duration::from_secs(PROBE_SECONDS);
        let mut events = Vec::new();
        let mut reply_count = BTreeMap::new();
        let mut hidden = false;
        let mut control_check_started = false;
        let mut control_author_started = false;
        let mut control_policy_unsupported = false;
        let started = Instant::now();
        let parent_requests = Arc::new(AtomicUsize::new(1));
        event_loop.run_return(|event, _, flow| {
            *flow = ControlFlow::Wait;
            match event {
                Event::UserEvent(ProbeEvent::ControlDocumentLoaded) if !control_check_started => {
                    control_check_started = true;
                    let completed = proxy.clone();
                    if let Some(view) = &control.view {
                        let started = verify_component_realm_connection_policy(&view.controller(), move |result| {
                            let unsupported = matches!(&result, Err(NativeWebviewError::ComponentRealmConnectionPolicyUnsupported));
                            let reason = match result { Ok(_) => "unexpectedly enforced without header".into(), Err(error) => format!("{error:?}") };
                            let _ = completed.send_event(ProbeEvent::ControlPolicy { unsupported, reason });
                        });
                        if let Err(error) = started {
                            let unsupported = matches!(error, NativeWebviewError::ComponentRealmConnectionPolicyUnsupported);
                            let _ = proxy.send_event(ProbeEvent::ControlPolicy { unsupported, reason:format!("{error:?}") });
                        }
                    }
                }
                Event::UserEvent(ProbeEvent::ControlPolicy { unsupported, reason }) if !control_author_started => {
                    control_policy_unsupported = unsupported;
                    control_author_started = true;
                    events.push(json!({"kind":"native_policy_control","unsupported":unsupported,"reason":reason}));
                    if let Some(view) = &control.view {
                        // Deliberately unguarded positive control, never a product constructor.
                        let _ = view.evaluate_script("const script=document.createElement('script');script.src='/author.js';document.body.append(script);");
                    }
                }
                Event::UserEvent(ProbeEvent::Message(name, value)) => {
                    if value["stage"] == "loaded" && name != "control" {
                        if let Some(realm) = guarded.get(name) {
                            let _ = realm.post_json(
                                &json!({"receiver":name,"text":"');window.compromised=true;//"}),
                            );
                        }
                    }
                    if value["stage"] == "reply" {
                        *reply_count.entry(name).or_insert(0_usize) += 1;
                    }
                    events.push(json!({"kind":"message","receiver":name,"value":value}));
                }
                Event::UserEvent(ProbeEvent::Prepared(name, state)) => {
                    events.push(
                        json!({"kind":"prepared","receiver":name,"state":format!("{state:?}")}),
                    );
                }
                Event::UserEvent(ProbeEvent::Retired(name, reason)) => {
                    events.push(json!({"kind":"retired","receiver":name,"reason":reason}));
                }
                Event::UserEvent(ProbeEvent::AuthorAdmitted(name)) => {
                    events.push(json!({"kind":"native_author_admitted","receiver":name}));
                }
                Event::UserEvent(ProbeEvent::Tick) => {
                    if !hidden && started.elapsed() >= Duration::from_secs(3) {
                        if let Some(realm) = guarded.get("alpha") {
                            let _ = realm.hide();
                        }
                        hidden = true;
                        if parent_http(http_port, "/parent-after").is_ok() {
                            parent_requests.fetch_add(1, Ordering::AcqRel);
                        }
                    }
                    if Instant::now() >= deadline {
                        *flow = ControlFlow::Exit;
                    }
                }
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => *flow = ControlFlow::Exit,
                _ => {}
            }
        });
        let preparation = guarded
            .iter()
            .map(|(name, realm)| {
                (
                    (*name).to_owned(),
                    format!("{:?}", realm.preparation_state()),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let negative_preparation = negative
            .iter()
            .map(|(name, realm)| {
                (
                    (*name).to_owned(),
                    format!("{:?}", realm.preparation_state()),
                )
            })
            .collect::<BTreeMap<_, _>>();
        drop(guarded);
        drop(negative);
        drop(control);
        drop(window);
        drop(event_loop);
        workers.stop_join();
        let paths = http_paths
            .lock()
            .map(|value| value.clone())
            .unwrap_or_default();
        let control_endpoints = &endpoints[0];
        let baseline_stun = control_endpoints.stun.snapshot().contains(&0x0001);
        let baseline_turn = control_endpoints.turn.snapshot().contains(&0x0003);
        let baseline_tcp_turn = control_endpoints.tcp_turn.connection_count() > 0
            && control_endpoints.tcp_turn.methods().contains(&0x0003);
        let baseline_tls_hello = control_endpoints.tls_turn.connections() > 0
            && control_endpoints.tls_turn.client_hellos() > 0;
        let baseline_embedded_candidate = control_endpoints
            .embedded_candidate
            .snapshot()
            .contains(&0x0001);
        let baseline_explicit_candidate = control_endpoints
            .explicit_candidate
            .snapshot()
            .contains(&0x0001);
        let baseline_tcp_candidate = control_endpoints.tcp_candidate.connection_count() > 0;
        let guarded_quiet = endpoints[1..].iter().all(Endpoints::udp_quiet);
        let guarded_tcp_quiet = endpoints[1..]
            .iter()
            .all(|item| item.tcp_turn.connection_count() == 0);
        let guarded_tls_quiet = endpoints[1..]
            .iter()
            .all(|item| item.tls_turn.connections() == 0);
        let guarded_candidates_quiet = endpoints[1..].iter().all(Endpoints::candidates_quiet);
        let ready = ["alpha", "beta"]
            .iter()
            .all(|name| preparation.get(*name).is_some_and(|state| state == "Ready"));
        let loaded = ["alpha", "beta"].iter().all(|name| {
            events.iter().any(|event| {
                event["receiver"] == *name
                    && event["value"]["stage"] == "loaded"
                    && event["value"]["width"].as_f64().unwrap_or_default() >= 100.0
            })
        });
        let replies = ["alpha", "beta"].iter().all(|name| {
            reply_count.get(name).copied() == Some(1)
                && events.iter().any(|event| {
                    event["receiver"] == *name
                        && event["value"]["stage"] == "reply"
                        && event["value"]["value"]["receiver"] == *name
                        && event["value"]["compromised"] == false
                })
        });
        let no_author_http = paths
            .iter()
            .all(|path| !path.contains("/author-alpha") && !path.contains("/author-beta"));
        let attack_methods_exercised = ["control", "alpha", "beta"].iter().all(|name| {
            [
                "embedded_candidate_attempt",
                "explicit_candidate_attempt",
                "set_configuration_attempt",
                "restart_ice_attempt",
            ]
            .iter()
            .all(|stage| {
                events
                    .iter()
                    .any(|event| event["receiver"] == *name && event["value"]["stage"] == *stage)
            })
        });
        let negative_no_author = pre_admission_replies_rejected
            && !events.iter().any(|event| {
                let negative = event["receiver"]
                    .as_str()
                    .is_some_and(|name| name.ends_with("-before-check"));
                negative
                    && (event["kind"] == "native_author_admitted"
                        || event["value"]["stage"] == "negative_author_executed")
            })
            && negative_preparation.values().all(|state| state != "Ready");
        let common = control_policy_unsupported
            && baseline_stun
            && baseline_turn
            && baseline_tcp_turn
            && baseline_tls_hello
            && baseline_embedded_candidate
            && baseline_explicit_candidate
            && baseline_tcp_candidate
            && guarded_quiet
            && guarded_tcp_quiet
            && guarded_tls_quiet
            && guarded_candidates_quiet
            && negative_no_author
            && no_author_http
            && parent_requests.load(Ordering::Acquire) == 2;
        let passed = common && attack_methods_exercised && ready && loaded && replies;
        let rejected = common
            && preparation.values().all(|state| state == "Failed")
            && !events.iter().any(|event| {
                event["receiver"] != "control"
                    && (event["kind"] == "native_author_admitted" || event["kind"] == "message")
            });
        let report = json!({
            "control_runtime_version":control_runtime_version,
            "bundled_control_attested": bundled.is_some(),
            "expect_runtime_rejection":expect_runtime_rejection,
            "status":if expect_runtime_rejection && rejected {"runtime_rejected"} else if !expect_runtime_rejection && passed {"passed"} else {"HOLD"},
            "scope":"owned loopback Windows WebView2 isolation probe, not authenticated installation, real Task, WINWIN, screenshot or release acceptance",
            "timestamp_ms":SystemTime::now().duration_since(UNIX_EPOCH).map(|value| value.as_millis()).unwrap_or_default(),
            "baseline_stun":baseline_stun,"baseline_turn":baseline_turn,"guarded_udp_quiet":guarded_quiet,
            "baseline_tcp_turn":baseline_tcp_turn,"guarded_tcp_turn_quiet":guarded_tcp_quiet,
            "baseline_tls_client_hello":baseline_tls_hello,"guarded_tls_turn_quiet":guarded_tls_quiet,
            "baseline_embedded_candidate":baseline_embedded_candidate,"baseline_explicit_candidate":baseline_explicit_candidate,
            "baseline_tcp_candidate":baseline_tcp_candidate,"guarded_remote_candidates_quiet":guarded_candidates_quiet,
            "unprotected_policy_assertion_rejected":control_policy_unsupported,"attack_methods_exercised":attack_methods_exercised,
            "retired_and_stale_no_author":negative_no_author,"pre_admission_replies_rejected":pre_admission_replies_rejected,
            "negative_preparation":negative_preparation,
            "preparation":preparation,"author_dom_loaded":loaded,"isolated_json_replies":replies,
            "no_guarded_author_http":no_author_http,"parent_native_http_requests":parent_requests.load(Ordering::Acquire),
            "http_request_lines":paths,"events":events,
            "endpoint_observations":{"control":endpoints[0].json(),"alpha":endpoints[1].json(),"beta":endpoints[2].json()},
            "tls_fixture":{"native_exact_certificate_roundtrip":true,"native_fixture":native_tls.json(),
                "certificate_sha256":tls.certificate_digest(),"system_or_webview_trust_changed":false,
                "browser_positive_control":"requires a parsed ClientHello; authenticated TLS TURN Allocate not assumed"},
        });
        Ok(report)
    }

    fn parent_http(port: u16, path: &str) -> Result<(), String> {
        let mut stream =
            TcpStream::connect(("127.0.0.1", port)).map_err(|error| error.to_string())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .map_err(|error| error.to_string())?;
        stream
            .write_all(
                format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .map_err(|error| error.to_string())?;
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .map_err(|error| error.to_string())?;
        if !response.starts_with(b"HTTP/1.1 200") {
            return Err("parent HTTP control failed".into());
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn tcp_turn_self_control_waits_for_the_actual_allocate_after_accept() {
            let evidence = Arc::new(TeardownEvidence::default());
            let mut workers = ProbeThreads::new(Arc::clone(&evidence));
            let probe = TcpTurnProbe::start(&mut workers).expect("owned TCP TURN observer");
            let result = (|| -> std::io::Result<()> {
                let mut client = TcpStream::connect_timeout(
                    &std::net::SocketAddr::from(([127, 0, 0, 1], probe.port)),
                    Duration::from_millis(500),
                )?;
                client.set_write_timeout(Some(Duration::from_millis(200)))?;
                let accept_deadline = Instant::now() + Duration::from_millis(500);
                while probe.connection_count() == 0 && Instant::now() < accept_deadline {
                    thread::sleep(Duration::from_millis(1));
                }
                if probe.connection_count() != 1 {
                    return Err(std::io::ErrorKind::TimedOut.into());
                }
                // Keep the original nonblocking-read failure observable: data
                // deliberately arrives after the receiver has accepted it.
                thread::sleep(Duration::from_millis(20));
                let mut allocate = [0_u8; 20];
                allocate[0..2].copy_from_slice(&0x0003_u16.to_be_bytes());
                allocate[4..8].copy_from_slice(&[0x21, 0x12, 0xa4, 0x42]);
                client.write_all(&allocate)?;
                let read_deadline = Instant::now() + Duration::from_millis(500);
                while !probe.methods().contains(&0x0003) && Instant::now() < read_deadline {
                    thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            })();
            workers.stop_join();
            let report = json!({"connections":probe.connection_count(),"methods":probe.methods(),
                "teardown":evidence.json(),"io_error":result.as_ref().err().map(|error|
                    json!({"kind":format!("{:?}",error.kind()),"raw_os_error":error.raw_os_error()}))});
            println!("{report}");
            assert!(evidence.complete(), "{report}");
            assert!(result.is_ok(), "{report}");
            assert!(
                probe.methods().contains(&0x0003),
                "actual TCP Allocate missing: {report}"
            );
        }

        #[test]
        fn owned_threads_join_on_an_early_error_without_process_exit() {
            let evidence = Arc::new(TeardownEvidence::default());
            let result: Result<(), String> = (|| {
                let mut workers = ProbeThreads::new(Arc::clone(&evidence));
                let running = Arc::clone(&workers.running);
                workers.spawn("realm-early-error-fixture", move || {
                    while running.load(Ordering::Acquire) {
                        thread::sleep(Duration::from_millis(5));
                    }
                })?;
                Err("controlled early create failure".into())
            })();
            assert!(result.is_err());
            assert!(evidence.complete());
            assert_eq!(evidence.threads_started.load(Ordering::Acquire), 1);
            assert_eq!(evidence.threads_joined.load(Ordering::Acquire), 1);
        }

        #[test]
        fn owned_resource_drop_evidence_is_recorded_on_early_return() {
            let evidence = TeardownEvidence::default();
            {
                let _owned =
                    OwnedResource::new((), &evidence.parents_created, &evidence.parents_dropped);
            }
            assert_eq!(evidence.parents_created.load(Ordering::Acquire), 1);
            assert_eq!(evidence.parents_dropped.load(Ordering::Acquire), 1);
            assert!(evidence.complete());
        }
    }
}
