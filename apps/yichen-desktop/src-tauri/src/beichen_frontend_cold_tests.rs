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
        assert!(
            self.path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("yichen-frontend-cold-")
        );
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

enum StartupFrontend {
    Cold,
    Ready,
    Delayed,
}

impl Fixture {
    fn new() -> Self {
        Self::with_startup_frontend(StartupFrontend::Cold)
    }

    fn with_startup_frontend(startup_frontend: StartupFrontend) -> Self {
        let root = FixtureRoot::new();
        let runtime = root.path.join("runtime");
        let resources = runtime.join("_internal");
        let data = root.path.join("worker-data");
        std::fs::create_dir_all(&resources).expect("fixture resources");
        std::fs::create_dir(&data).expect("fixture worker data");
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/fixtures/beichen_frontend_cold_launcher.rs")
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
        assert!(
            compiler
                .status()
                .expect("compile fixture launcher")
                .success()
        );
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
        let (worker, frontend_embed_info) = match startup_frontend {
            StartupFrontend::Cold => (worker, None),
            StartupFrontend::Ready | StartupFrontend::Delayed => {
                let prewarm = thread::spawn(move || {
                    let info = prewarm_frontend_embed_info(&mut worker, pid);
                    (worker, info)
                });
                expect_request(&mut control, BEICHEN_FRONTEND_EMBED_OPERATION);
                if matches!(startup_frontend, StartupFrontend::Ready) {
                    write_control(&mut control, json!({"outcome": "result"}));
                }
                prewarm.join().unwrap()
            }
        };
        let manager = Arc::new(Mutex::new(worker));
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
        state.record_sidecar_pid(Some(pid));
        state
            .publish_active(
                &DesiredBeichenOwner {
                    person_id: person.clone(),
                    identity_epoch,
                },
                ActiveBeichen {
                    person_id: person.clone(),
                    identity_epoch,
                    worker_generation: 1,
                    repair_mode: false,
                    manager: Arc::clone(&manager),
                    frontend_embed_info,
                    recovery,
                    _writer_lease: writer_lease,
                    prepared_generation: None,
                },
                DesktopBeichenLifecycle::NormalReady,
                None,
                None,
            )
            .expect("publish synthetic generation");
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
        expect_request(&mut self.control, operation);
    }

    fn reply(&mut self, value: Value) {
        write_control(&mut self.control, value);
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

    fn spawn_history(&self) -> JoinHandle<Result<Value, &'static str>> {
        let state = Arc::clone(&self.state);
        let person = self.person.clone();
        thread::spawn(move || {
            state.exchange_conversation_history(
                BEICHEN_CONVERSATION_HISTORY_MESSAGES_OPERATION,
                ipc::fresh_trace().unwrap(),
                &person,
                json!({}),
            )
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

fn expect_request(control: &mut BufReader<TcpStream>, operation: &str) {
    let event = read_control(control);
    assert_eq!(event["event"], "request");
    assert_eq!(event["operation"], operation);
}

fn write_control(control: &mut BufReader<TcpStream>, value: Value) {
    serde_json::to_writer(control.get_mut(), &value).unwrap();
    control.get_mut().write_all(b"\n").unwrap();
    control.get_mut().flush().unwrap();
}

#[test]
fn cold_frontend_inflight_request_rejects_duplicate_then_publishes_cache() {
    let mut fixture = Fixture::new();
    fixture.assert_cold_and_unleased();
    let first = fixture.spawn_frontend("cold-first");
    fixture.request(BEICHEN_FRONTEND_EMBED_OPERATION);
    fixture.assert_cold_and_unleased();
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
    let observer = fixture.spawn_history();
    fixture.request(BEICHEN_CONVERSATION_HISTORY_MESSAGES_OPERATION);
    fixture.reply(json!({"outcome": "defer", "payload": {"history_page": 1}}));
    assert_eq!(
        observer.join().unwrap(),
        Err("beichen.conversation_history_busy")
    );
    fixture.assert_cold_and_unleased();
    let frontend = fixture.spawn_frontend("cold-after-readonly-timeout");
    fixture.request(BEICHEN_FRONTEND_EMBED_OPERATION);
    fixture.reply(json!({"outcome": "result", "flush_deferred": true}));
    assert_eq!(frontend.join().unwrap().unwrap(), fixture.info);
    assert!(fixture.state.cancellations.lock().unwrap().is_empty());

    // The history observer still owns the old response and must return only the fresh page.
    let next_history = fixture.spawn_history();
    fixture.request(BEICHEN_CONVERSATION_HISTORY_MESSAGES_OPERATION);
    fixture.reply(json!({"outcome": "result", "payload": {"history_page": 2}}));
    assert_eq!(
        next_history.join().unwrap().unwrap(),
        json!({"history_page": 2})
    );
}

#[test]
fn cold_frontend_ordinary_errors_do_not_admit_business_and_allow_a_later_fill() {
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
fn prewarm_timeout_does_not_prevent_readiness_or_return_a_stale_result() {
    let mut fixture = Fixture::with_startup_frontend(StartupFrontend::Delayed);
    fixture.assert_cold_and_unleased();
    assert_eq!(
        fixture.state.inner.lock().unwrap().lifecycle,
        DesktopBeichenLifecycle::NormalReady
    );
    let pid = fixture.state.sidecar_pid.load(Ordering::Acquire);
    assert_ne!(pid, 0);
    assert_eq!(
        fixture.frontend("prewarm-still-pending"),
        Err("beichen.request_timed_out")
    );
    fixture.assert_cold_and_unleased();

    let mut old_info = fixture.info.clone();
    old_info.assistant_name = Some("synthetic-stale".to_owned());
    fixture.reply(json!({"outcome": "result", "payload": old_info}));
    {
        let mut worker = fixture.manager.lock().unwrap();
        // The fixture sends the late metadata before this health reply on the same pipe.
        worker
            .health()
            .expect("late reply must not stop the worker");
        assert_eq!(worker.readiness(), BeichenReadiness::RuntimeReady);
        assert_eq!(
            worker.snapshot().operating_system_pid.map(u64::from),
            Some(pid)
        );
    }
    let fresh = fixture.spawn_frontend("cold-after-prewarm-timeout");
    fixture.request(BEICHEN_FRONTEND_EMBED_OPERATION);
    fixture.reply(json!({"outcome": "result"}));
    assert_eq!(fresh.join().unwrap().unwrap(), fixture.info);
}

#[test]
fn prewarmed_frontend_stays_readable_with_the_business_manager_held() {
    let fixture = Fixture::with_startup_frontend(StartupFrontend::Ready);
    let cancellation = fixture
        .state
        .begin_private_operation("busy-writer", &fixture.person, false)
        .unwrap();
    let manager = fixture.manager.lock().unwrap();
    assert_eq!(
        fixture.frontend("warm-during-business").unwrap(),
        fixture.info
    );
    assert_eq!(
        fixture.state.frontend_embed_info(
            &fixture.person,
            "forced-during-business".to_owned(),
            ipc::fresh_trace().unwrap(),
            true,
        ),
        Err("beichen.operation_busy")
    );
    assert!(!cancellation.load(Ordering::Acquire));
    drop(manager);
    fixture.state.finish_operation("busy-writer", &cancellation);
}

#[test]
fn cold_frontend_does_not_need_an_exclusive_business_lease() {
    let mut fixture = Fixture::new();
    let cancellation = fixture
        .state
        .begin_private_operation("between-writes", &fixture.person, false)
        .unwrap();
    let request = fixture.spawn_frontend("cold-with-lease");
    fixture.request(BEICHEN_FRONTEND_EMBED_OPERATION);
    fixture.reply(json!({"outcome": "result"}));
    assert_eq!(request.join().unwrap().unwrap(), fixture.info);
    assert!(!cancellation.load(Ordering::Acquire));
    assert_eq!(
        fixture
            .state
            .begin_private_operation("blocked-write", &fixture.person, false)
            .unwrap_err(),
        "beichen.operation_busy"
    );
    fixture
        .state
        .finish_operation("between-writes", &cancellation);
    assert!(fixture.state.cancellations.lock().unwrap().is_empty());
}

#[test]
fn sequence_monitoring_admission_reports_contention_and_fences_scope() {
    let fixture = Fixture::new();
    let state = &fixture.state;
    let worker = state.sequence_monitoring_worker_scope(&fixture.person).unwrap();
    let request_id = "sequence-monitoring-test";
    let attempt = || state.begin_private_operation_with_state_policy(
        request_id, &fixture.person, false, true, Some(&worker),
    ).unwrap_err();

    let registry = state.cancellations.lock().unwrap();
    assert_eq!(attempt(), PrivateOperationAdmissionError::Busy("beichen.admission.cancellation_registry_mutex"));
    drop(registry);

    let inner = state.inner.lock().unwrap();
    assert_eq!(attempt(), PrivateOperationAdmissionError::Busy("beichen.admission.desktop_state_mutex"));
    drop(inner);

    let manager = fixture.manager.lock().unwrap();
    assert_eq!(attempt(), PrivateOperationAdmissionError::Busy("beichen.admission.sidecar_manager_mutex"));
    drop(manager);

    let holder = state.begin_private_operation("holder", &fixture.person, false).unwrap();
    let trace = ipc::fresh_trace().unwrap();
    let (result, records) = crate::interconnect_debug::capture_records(|| {
        state.begin_sequence_monitoring_snapshot(request_id, &fixture.person, &worker, &trace)
    });
    assert_eq!(result.unwrap_err(), "beichen.operation_busy");
    assert!(records.contains(&trace.trace_id));
    assert!(records.contains("beichen.admission.matching_live_lease"));
    assert_eq!(state.cancellations.lock().unwrap().len(), 1);
    assert_eq!(state.settings_operation(
        &fixture.person, "settings.sequence.monitoring.rules", json!({}), &trace,
    ).unwrap_err().code, "beichen.operation_busy");
    state.finish_operation("holder", &holder);

    let stale_generation = SequenceMonitoringWorker { generation: worker.generation + 1, ..worker };
    let stale_epoch = SequenceMonitoringWorker { identity_epoch: stale_generation.identity_epoch + 1,
        generation: stale_generation.generation - 1, manager: Arc::clone(&stale_generation.manager) };
    for stale in [&stale_generation, &stale_epoch] {
        assert_eq!(state.begin_sequence_monitoring_snapshot(request_id, &fixture.person, stale, &trace).unwrap_err(),
            "beichen.request_owner_mismatch");
    }
    assert!(state.cancellations.lock().unwrap().is_empty());
}

#[test]
fn sequence_monitoring_snapshot_dispatches_once_after_short_contention() {
    let mut fixture = Fixture::new();
    let state = Arc::clone(&fixture.state);
    let person = fixture.person.clone();
    let holder = state.begin_private_operation("holder", &person, false).unwrap();
    let state_for_read = Arc::clone(&state);
    let (started, waiting) = mpsc::sync_channel(0);
    let read = thread::spawn(move || {
        started.send(()).unwrap();
        state_for_read.settings_operation(
            &person, "settings.sequence.monitoring.read", json!({"synthetic": true}), &ipc::fresh_trace().unwrap(),
        )
    });
    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
    thread::sleep(Duration::from_millis(30));
    assert_eq!(state.cancellations.lock().unwrap().len(), 1);
    state.finish_operation("holder", &holder);
    fixture.request("settings.sequence.monitoring.read");
    fixture.reply(json!({"outcome": "result", "payload": {"snapshot": "synthetic"}}));
    assert_eq!(read.join().unwrap().unwrap(), json!({"snapshot": "synthetic"}));
    assert!(state.cancellations.lock().unwrap().is_empty());
}

#[test]
fn private_operation_busy_and_finish_are_bound_to_the_exact_lease() {
    let fixture = Fixture::new();
    let state = &fixture.state;
    let begin = |request| state.begin_private_operation(request, &fixture.person, false);
    let old = begin("reused-request").unwrap();
    let old_lease = state.operation_lease("reused-request", &old).unwrap();
    state
        .inner
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .worker_generation += 1;
    assert_eq!(
        state.operation_owner_is_current(&old_lease),
        Err("beichen.request_owner_mismatch")
    );

    let current = begin("new-generation").expect("old generation does not block new work");
    assert_eq!(begin("another-writer").unwrap_err(), "beichen.operation_busy");
    state.finish_operation("reused-request", &old);
    assert!(state.operation_lease("new-generation", &current).is_ok());
    state.finish_operation("new-generation", &current);

    let replacement = begin("reused-request").unwrap();
    state.finish_operation("reused-request", &old);
    assert!(
        state
            .operation_lease("reused-request", &replacement)
            .is_ok()
    );
    assert_eq!(begin("another-writer").unwrap_err(), "beichen.operation_busy");
    state.finish_operation("reused-request", &replacement);
    assert!(state.cancellations.lock().unwrap().is_empty());
}
