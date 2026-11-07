use super::*;
use std::cell::Cell;
use std::io::{BufRead, BufReader};
use std::net::{Shutdown, TcpListener};
use std::process::Command;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

struct FixtureRoot {
    path: PathBuf,
    parent: PathBuf,
}

impl FixtureRoot {
    fn new() -> Self {
        let parent = std::env::temp_dir().canonicalize().expect("canonical temp");
        let path = parent.join(format!(
            "yichen-frontend-cold-{}",
            ipc::random_hex(16).expect("fixture name")
        ));
        std::fs::create_dir(&path).expect("new isolated root");
        let path = path.canonicalize().expect("canonical fixture root");
        assert_eq!(path.parent(), Some(parent.as_path()));
        Self { path, parent }
    }
}

impl Drop for FixtureRoot {
    fn drop(&mut self) {
        assert_eq!(self.path.parent(), Some(self.parent.as_path()));
        assert!(self
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("yichen-frontend-cold-"));
        std::fs::remove_dir_all(&self.path).expect("remove only the fresh fixture root");
    }
}

struct Fixture {
    state: Arc<DesktopBeichenState>,
    manager: Arc<Mutex<BeichenSidecarManager>>,
    control: BufReader<TcpStream>,
    info: BeichenFrontendEmbedInfo,
    person: String,
    _root: FixtureRoot,
}

impl Fixture {
    fn new() -> Self {
        std::env::var_os("YICHEN_TEST_PYTHON").expect("set explicit fixture Python before running");
        let root = FixtureRoot::new();
        let runtime = root.path.join("runtime");
        let resources = runtime.join("_internal");
        let data = root.path.join("worker-data");
        std::fs::create_dir_all(&resources).expect("fixture resources");
        std::fs::create_dir(&data).expect("fixture worker data");
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.validation/pdi-20261017/r4-frontend-cold-launcher.rs")
            .canonicalize()
            .expect("fixture launcher source");
        let executable = runtime.join("frontend-cold-fixture.exe");
        let mut compiler =
            Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
        compiler
            .args(["--edition=2021"])
            .arg(source)
            .arg("-o")
            .arg(&executable);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            compiler.creation_flags(0x0800_0000);
        }
        assert!(compiler
            .status()
            .expect("compile fixture launcher")
            .success());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("fixture control");
        std::fs::write(
            data.join("frontend-cold-fixture.json"),
            serde_json::to_vec(&json!({
                "control_port": listener.local_addr().unwrap().port()
            }))
            .unwrap(),
        )
        .expect("synthetic fixture configuration");
        let mut worker = BeichenSidecarManager::new(
            BeichenSidecarConfig::new(executable, resources, data).expect("fixture config"),
        )
        .expect("fixture manager");
        worker.start().expect("synthetic core ready");
        worker
            .begin_load("synthetic-cold-generation", "1".repeat(64))
            .expect("begin fixture load");
        worker.health().expect("fixture awaiting grant");
        worker
            .grant_effects("2".repeat(64))
            .expect("grant fixture effects");
        worker.health().expect("fixture runtime ready");
        assert_eq!(worker.readiness(), BeichenReadiness::RuntimeReady);
        let pid = worker.snapshot().operating_system_pid.expect("fixture PID");
        let manager = Arc::new(Mutex::new(worker));
        let (stream, _) = listener
            .accept()
            .expect("fixture connected before its hello");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut control = BufReader::new(stream);
        let hello = read_control(&mut control);
        assert_eq!(hello["event"], "ready");
        let info = serde_json::from_value(hello["info"].clone()).expect("synthetic frontend info");
        let layout = DataRootLayout::initialize(
            &std::env::current_exe().unwrap(),
            Some(&root.path.join("Data")),
        )
        .unwrap();
        let state = Arc::new(DesktopBeichenState::with_runtime_override(layout, None));
        let person = "1".repeat(64);
        let identity_epoch = state.bind_person(&person).expect("bind synthetic person");
        let recovery = BeichenRecoveryCoordinator::new(&state.data_root, &person).unwrap();
        let writer_lease = recovery.acquire_writer_lease().unwrap();
        {
            let mut inner = state.inner.lock().unwrap();
            inner.active = Some(ActiveBeichen {
                person_id: person.clone(),
                identity_epoch,
                worker_generation: 1,
                repair_mode: false,
                manager: Arc::clone(&manager),
                frontend_embed_info: None,
                recovery,
                _writer_lease: writer_lease,
                prepared_generation: None,
            });
            inner.lifecycle = DesktopBeichenLifecycle::NormalReady;
            inner.next_worker_generation = 2;
        }
        state.sidecar_pid.store(u64::from(pid), Ordering::Release);
        Self {
            state,
            manager,
            control,
            info,
            person,
            _root: root,
        }
    }

    fn request(&mut self, operation: &str) {
        let event = read_control(&mut self.control);
        assert_eq!(event["event"], "request");
        assert_eq!(event["operation"], operation);
    }

    fn reply(&mut self, value: Value) {
        serde_json::to_writer(self.control.get_mut(), &value).unwrap();
        self.control.get_mut().write_all(b"\n").unwrap();
        self.control.get_mut().flush().unwrap();
    }

    fn frontend(&self, request: &str) -> Result<BeichenFrontendEmbedInfo, &'static str> {
        self.state.frontend_embed_info(
            &self.person,
            request.to_owned(),
            ipc::fresh_trace().unwrap(),
            false,
        )
    }

    fn spawn_frontend(
        &self,
        request: &str,
    ) -> JoinHandle<Result<BeichenFrontendEmbedInfo, &'static str>> {
        let state = Arc::clone(&self.state);
        let person = self.person.clone();
        let request = request.to_owned();
        thread::spawn(move || {
            state.frontend_embed_info(&person, request, ipc::fresh_trace().unwrap(), false)
        })
    }

    fn assert_cold_and_unleased(&self) {
        assert!(self.state.frontend_cache.lock().unwrap().is_none());
        assert!(self.state.cancellations.lock().unwrap().is_empty());
        assert_eq!(
            self.state
                .observation_business_waiters
                .load(Ordering::Acquire),
            0
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // A failed assertion must release the synthetic peer before waiting for its manager.
        let _ = self.control.get_mut().shutdown(Shutdown::Both);
        self.manager
            .lock()
            .unwrap()
            .stop_with_timeout(StopReason::ApplicationShutdown, Duration::from_secs(5))
            .expect("owned fixture stop");
    }
}

fn read_control(control: &mut BufReader<TcpStream>) -> Value {
    let mut line = String::new();
    assert_ne!(
        control
            .read_line(&mut line)
            .expect("bounded fixture control read"),
        0
    );
    serde_json::from_str(&line).expect("synthetic control JSON")
}

#[test]
fn cold_frontend_inflight_request_rejects_duplicate_then_publishes_cache() {
    let mut fixture = Fixture::new();
    fixture.assert_cold_and_unleased();
    let first = fixture.spawn_frontend("cold-first");
    fixture.request(BEICHEN_FRONTEND_EMBED_OPERATION);
    assert_eq!(fixture.state.cancellations.lock().unwrap().len(), 1);
    assert_eq!(
        fixture.frontend("cold-duplicate"),
        Err("beichen.operation_busy")
    );
    fixture.reply(json!({"outcome": "result"}));
    assert_eq!(first.join().unwrap().unwrap(), fixture.info);
    assert!(fixture.state.cancellations.lock().unwrap().is_empty());
    assert_eq!(fixture.frontend("cold-now-cached").unwrap(), fixture.info);
}

#[test]
fn cold_frontend_readonly_contention_does_not_leave_a_waiting_business_intent() {
    let mut fixture = Fixture::new();
    let manager = Arc::clone(&fixture.manager);
    let state = Arc::clone(&fixture.state);
    let (entered, waiting) = mpsc::channel();
    let (resume, released) = mpsc::channel();
    let observer = thread::spawn(move || {
        let checked = Cell::new(false);
        manager.lock().unwrap().observe_readonly_request(
            "cold-readonly".to_owned(),
            BEICHEN_CONVERSATION_HISTORY_MESSAGES_OPERATION.to_owned(),
            ipc::fresh_trace().unwrap(),
            json!({}),
            Duration::from_millis(150),
            || {
                // Pin the existing observer at its first yield check, with manager already held.
                if !checked.replace(true) {
                    entered.send(()).unwrap();
                    released.recv_timeout(Duration::from_secs(5)).unwrap();
                }
                state.observation_business_waiters.load(Ordering::Acquire) != 0
            },
        )
    });
    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        fixture.frontend("cold-during-readonly"),
        Err("beichen.operation_busy")
    );
    fixture.assert_cold_and_unleased();
    resume.send(()).unwrap();
    fixture.request(BEICHEN_CONVERSATION_HISTORY_MESSAGES_OPERATION);
    fixture.reply(json!({"outcome": "result", "payload": {"synthetic": true}}));
    match observer.join().unwrap() {
        Ok(payload) => assert_eq!(payload, json!({"synthetic": true})),
        Err(error) => assert_eq!(error.kind(), BeichenSidecarErrorKind::ProtocolTimedOut),
    }
    assert_eq!(
        fixture.manager.lock().unwrap().readiness(),
        BeichenReadiness::RuntimeReady
    );
    let next = fixture.spawn_frontend("cold-after-readonly");
    fixture.request(BEICHEN_FRONTEND_EMBED_OPERATION);
    fixture.reply(json!({"outcome": "result"}));
    assert_eq!(next.join().unwrap().unwrap(), fixture.info);
}

#[test]
fn cold_frontend_admits_after_readonly_timeout_before_the_old_reply_arrives() {
    let mut fixture = Fixture::new();
    let state = Arc::clone(&fixture.state);
    let person = fixture.person.clone();
    let observer = thread::spawn(move || {
        state.exchange_conversation_history(
            BEICHEN_CONVERSATION_HISTORY_MESSAGES_OPERATION,
            ipc::fresh_trace().unwrap(),
            &person,
            json!({}),
        )
    });
    fixture.request(BEICHEN_CONVERSATION_HISTORY_MESSAGES_OPERATION);
    assert_eq!(
        observer.join().unwrap(),
        Err("beichen.conversation_history_busy")
    );
    fixture.assert_cold_and_unleased();
    let (written, waiting) = mpsc::channel();
    {
        let mut worker = fixture.manager.lock().unwrap();
        assert_eq!(worker.readiness(), BeichenReadiness::RuntimeReady);
        assert_eq!(worker.snapshot().phase, ProcessPhase::Running);
        worker.set_diagnostic_observer(move |event| {
            if event["phase"] == "request_written" {
                let _ = written.send(());
            }
        });
    }
    let frontend = fixture.spawn_frontend("cold-after-readonly-timeout");
    waiting
        .recv_timeout(Duration::from_secs(5))
        .expect("frontend dispatched before old readonly reply");
    assert_eq!(fixture.state.cancellations.lock().unwrap().len(), 1);
    assert!(!frontend.is_finished());
    // The peer is deliberately serial; this is not a claim about Python production scheduling.
    fixture.reply(json!({"outcome": "result", "payload": {"unrelated_readonly": true}}));
    fixture.request(BEICHEN_FRONTEND_EMBED_OPERATION);
    fixture.reply(json!({"outcome": "result"}));
    assert_eq!(frontend.join().unwrap().unwrap(), fixture.info);
    assert!(fixture.state.cancellations.lock().unwrap().is_empty());
}

#[test]
fn cold_frontend_ordinary_errors_release_the_lease_and_allow_a_later_fill() {
    let mut fixture = Fixture::new();
    let pid = fixture
        .manager
        .lock()
        .unwrap()
        .snapshot()
        .operating_system_pid;
    for (index, reply, expected) in [
        (0, json!({"outcome": "failure"}), "beichen.request_failed"),
        (
            1,
            json!({"outcome": "result", "payload": {"url": "invalid"}}),
            "beichen.frontend_response_invalid",
        ),
    ] {
        let request = fixture.spawn_frontend(&format!("cold-error-{index}"));
        fixture.request(BEICHEN_FRONTEND_EMBED_OPERATION);
        fixture.reply(reply);
        assert_eq!(request.join().unwrap(), Err(expected));
        fixture.assert_cold_and_unleased();
        let worker = fixture.manager.lock().unwrap();
        assert_eq!(worker.readiness(), BeichenReadiness::RuntimeReady);
        assert_eq!(worker.snapshot().operating_system_pid, pid);
    }
    let next = fixture.spawn_frontend("cold-after-errors");
    fixture.request(BEICHEN_FRONTEND_EMBED_OPERATION);
    fixture.reply(json!({"outcome": "result"}));
    assert_eq!(next.join().unwrap().unwrap(), fixture.info);
}

#[test]
fn cold_frontend_before_ready_has_no_spontaneous_cache_fill_after_ready() {
    let mut fixture = Fixture::new();
    fixture.state.inner.lock().unwrap().lifecycle = DesktopBeichenLifecycle::LoadingNormal;
    assert_eq!(
        fixture.frontend("cold-before-ready"),
        Err("beichen.not_ready")
    );
    fixture.state.inner.lock().unwrap().lifecycle = DesktopBeichenLifecycle::NormalReady;
    fixture.assert_cold_and_unleased();
    assert_eq!(
        fixture.state.terminal_frontend_embed_info(&fixture.person),
        Err("beichen.frontend_unavailable")
    );
    let explicit = fixture.spawn_frontend("cold-explicit-after-ready");
    fixture.request(BEICHEN_FRONTEND_EMBED_OPERATION);
    fixture.reply(json!({"outcome": "result"}));
    assert_eq!(explicit.join().unwrap().unwrap(), fixture.info);
}

#[test]
fn bounded_manager_timeout_makes_a_later_cold_read_not_ready_not_busy() {
    let mut fixture = Fixture::new();
    let manager = Arc::clone(&fixture.manager);
    let request = thread::spawn(move || {
        manager.lock().unwrap().execute_request_with_timeout(
            "cold-bounded-timeout".to_owned(),
            BEICHEN_FRONTEND_EMBED_OPERATION.to_owned(),
            ipc::fresh_trace().unwrap(),
            json!({}),
            Duration::from_millis(200),
            &AtomicBool::new(false),
            |_| {},
        )
    });
    fixture.request(BEICHEN_FRONTEND_EMBED_OPERATION);
    assert_eq!(
        request.join().unwrap().unwrap_err().kind(),
        BeichenSidecarErrorKind::RequestTimedOut
    );
    fixture.assert_cold_and_unleased();
    assert!(fixture
        .manager
        .lock()
        .unwrap()
        .snapshot()
        .operating_system_pid
        .is_none());
    assert_eq!(
        fixture.frontend("cold-after-bounded-timeout"),
        Err("beichen.not_ready")
    );
}

#[test]
#[ignore = "exact frontend wrapper uses the unchanged 180-second production deadline"]
fn cold_frontend_production_timeout_releases_the_private_lease() {
    let mut fixture = Fixture::new();
    let request = fixture.spawn_frontend("cold-production-timeout");
    fixture.request(BEICHEN_FRONTEND_EMBED_OPERATION);
    assert_eq!(request.join().unwrap(), Err("beichen.request_timed_out"));
    fixture.assert_cold_and_unleased();
    assert_eq!(
        fixture.frontend("cold-after-production-timeout"),
        Err("beichen.not_ready")
    );
}
