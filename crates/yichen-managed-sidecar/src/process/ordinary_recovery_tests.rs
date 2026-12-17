use super::tests::TestRoot;
use super::*;

const RESPONSE_BUDGET: Duration = Duration::from_millis(180);
const PROBE_BUDGET: Duration = Duration::from_millis(800);
const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(130);

fn trace() -> TraceContext {
    TraceContext::root("a".repeat(32), "b".repeat(16)).unwrap()
}

fn ordinary(
    manager: &mut ManagedSidecarManager,
    id: &str,
    operation: &str,
    payload: serde_json::Value,
    budget: Duration,
) -> Result<serde_json::Value, ManagedSidecarError> {
    manager.execute_request_with_host_gateway_timeout(
        id.to_owned(), operation.to_owned(), trace(), payload, budget, &AtomicBool::new(false),
        (
            |_| panic!("fixture sent an event to the wrong owner"),
            |_| panic!("fixture lent a retired parent the current request's callback"),
        ),
    )
}

fn deadline(error: ManagedSidecarError) {
    assert_eq!(error.kind(), ManagedSidecarErrorKind::RequestTimedOut);
    assert_eq!(error.failure_code(), Some("beichen.request_timed_out"));
    assert_eq!(error.failure_retryable(), Some(false));
}

fn marker(root: &TestRoot, name: &str) -> PathBuf {
    root.0.join(name)
}

fn frames(root: &TestRoot) -> Vec<SidecarInboundFrame> {
    fs::read_to_string(marker(root, "frames.jsonl")).unwrap().lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn fixture(root: &TestRoot, scenario: &str) -> ManagedSidecarManager {
    let profile = ManagedSidecarProfile::new(
        "beichen.sidecar", "YICHEN_FIXTURE_TOKEN", "beichen-sidecar-bootstrap.v2", "beichen",
    ).unwrap().with_supervised_bootstrap(
        "beichen.supervised.v1",
        ManagedSidecarSupervisionPolicy::new(
            Duration::from_secs(5), PROBE_BUDGET, Duration::from_secs(2), HEARTBEAT_INTERVAL,
            3, Duration::from_secs(30), Duration::from_secs(30), Duration::from_secs(30),
        ).unwrap(),
    ).unwrap();
    let runtime = root.0.join("runtime");
    let resources = runtime.join("_internal");
    let executable = runtime.join("fixture.exe");
    fs::create_dir_all(&resources).unwrap();
    fs::write(&executable, b"retained launcher path; fixture uses pwsh").unwrap();
    let config = ManagedSidecarConfig::new(profile, executable, resources, root.0.join("data")).unwrap();
    let mut manager = ManagedSidecarManager::new(config).unwrap();
    let mut child = hidden_command(Path::new("pwsh.exe"))
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", include_str!("ordinary_recovery_fixture.ps1")])
        .env("BEICHEN_FIXTURE_LOG", marker(root, "frames.jsonl"))
        .env("BEICHEN_FIXTURE_WRITES", marker(root, "effects.log"))
        .env("BEICHEN_FIXTURE_SCENARIO", scenario)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().unwrap();
    let job = attach_kill_on_close_job(&child).unwrap().unwrap();
    let input = PriorityInput::start(child.stdin.take().unwrap(), job)
        .unwrap_or_else(|(error, _)| panic!("fixture writer: {error}"));
    let output = spawn_protocol_reader(child.stdout.take().unwrap(), Some(input.reader()), None);
    let (stderr, stderr_reader) = spawn_stderr_reader(child.stderr.take().unwrap());
    let pid = child.id();

    // These fixtures target the steady-state deadline, not supervised startup.
    // They still exercise the real child, validator, writer and Job containment.
    manager.running = Some(RunningSidecar {
        _job: None, child, input: SidecarInput::Priority(input), output,
        deferred_output: VecDeque::new(), library_requests: HashSet::new(),
        retired_library_requests: HashSet::new(), beichen_background: BeichenBackgroundSlot::Idle,
        beichen_ordinary_recovery: BeichenOrdinaryRecovery::default(), stderr,
        stderr_reader: Some(stderr_reader), last_health_check: Instant::now(), termination_requested: false,
    });
    manager.worker_generation = 1;
    manager.runtime_lifetime.advance(1);
    manager.supervision.readiness = ManagedSidecarReadiness::RuntimeReady;
    manager.supervision.data_generation = Some("fixture-data".to_owned());
    manager.snapshot.desired = DesiredProcessState::Running;
    manager.snapshot.phase = ProcessPhase::Running;
    manager.snapshot.health = ProcessHealth::Healthy;
    manager.snapshot.operating_system_pid = Some(pid);
    ordinary(&mut manager, "warm", "fixture.warm", json!({}), Duration::from_secs(5)).unwrap();
    manager
}

#[test]
fn beichen_ordinary_five_seconds_preserves_generation_and_never_replays_written_effect() {
    let root = TestRoot::new();
    let mut manager = fixture(&root, "healthy");
    let pid = manager.snapshot().operating_system_pid;
    let witness = manager.worker_generation_witness();
    let evidence = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&evidence);
    manager.set_diagnostic_observer(move |event| observed.lock().unwrap().push(event));

    deadline(ordinary(&mut manager, "slow-read", "settings.notebook.read",
        json!({"hold": true}), RESPONSE_BUDGET).unwrap_err());
    manager.maintain().unwrap();
    assert_eq!(manager.snapshot().health, ProcessHealth::Healthy);
    assert!(manager.running.as_ref().unwrap().beichen_ordinary_recovery.unresolved.contains("slow-read"));
    let read = ordinary(&mut manager, "read-fresh", "fixture.release_with_fresh_read",
        json!({"release": "slow-read"}), Duration::from_secs(2)).unwrap();
    assert_eq!(read["id"], "read-fresh");

    let (release, wait) = mpsc::sync_channel(1);
    let wait = Mutex::new(wait);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    manager.register_conversation_host_request_handler("slow-write".to_owned(), move |request| {
        assert_eq!(request.gateway_request_id, "slow-write-started");
        counter.fetch_add(1, Ordering::AcqRel);
        wait.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
        Ok(json!({"stale": true}))
    }).unwrap();
    let started = Instant::now();
    deadline(ordinary(&mut manager, "slow-write", "xingshi.formal.submit",
        json!({"hold": true, "mutate": true, "start_callback": true, "probe_callback": true}),
        Duration::from_secs(5)).unwrap_err());
    let response_deadline_elapsed = started.elapsed();
    assert!((Duration::from_secs(5)..Duration::from_secs(8)).contains(&response_deadline_elapsed));
    assert_eq!(calls.load(Ordering::Acquire), 1, "one callback already started before timeout");
    release.send(()).unwrap();
    assert!(manager.background_host_request_routes.pending.lock().unwrap().is_empty());
    assert_eq!(manager.snapshot().operating_system_pid, pid);
    assert!(witness.is_current());
    assert!(manager.failure_history().is_empty());

    let busy = ordinary(&mut manager, "not-dispatched", "fixture.fresh",
        json!({}), RESPONSE_BUDGET).unwrap_err();
    assert_eq!(busy.failure_code(), Some("beichen.operation_busy"));
    assert_eq!(manager.maintain().unwrap(), ManagedSidecarMaintenanceOutcome::NoAction);
    assert_eq!(manager.snapshot().health, ProcessHealth::Healthy);
    assert!(manager.running.as_ref().unwrap().beichen_ordinary_recovery.unresolved.contains("slow-write"));
    deadline(ordinary(&mut manager, "slow-write", "xingshi.formal.submit",
        json!({"mutate": true}), RESPONSE_BUDGET).unwrap_err());
    assert_eq!(manager.register_background_host_request_handler("slow-write", |_| Ok(json!({})))
        .unwrap_err().kind(), ManagedSidecarErrorKind::ReservedOperation);

    let fresh = ordinary(&mut manager, "write-fresh", "fixture.release_with_fresh_read",
        json!({"release": "slow-write"}), Duration::from_secs(2)).unwrap();
    assert_eq!(fresh["id"], "write-fresh");
    deadline(ordinary(&mut manager, "slow-write", "xingshi.formal.submit",
        json!({"mutate": true}), RESPONSE_BUDGET).unwrap_err());
    manager.stop(StopReason::UserRequest).unwrap();

    let received = frames(&root);
    let issued = |id| received.iter().filter(|frame| {
        matches!(frame, SidecarInboundFrame::Request(request) if request.request_id == id)
    }).count();
    assert_eq!(issued("slow-read"), 1);
    assert_eq!(issued("slow-write"), 1);
    assert_eq!(issued("not-dispatched"), 0);
    assert_eq!(fs::read_to_string(marker(&root, "effects.log")).unwrap().lines().collect::<Vec<_>>(), ["slow-write"]);
    assert!(received.iter().any(|frame| matches!(frame, SidecarInboundFrame::HostFailure(failure)
        if failure.gateway_request_id == "slow-write-probe" && failure.code == HOST_GATEWAY_UNAVAILABLE_CODE)));
    assert!(!received.iter().any(|frame| matches!(frame, SidecarInboundFrame::HostResult(result)
        if result.gateway_request_id.starts_with("slow-write"))));
    assert_eq!(calls.load(Ordering::Acquire), 1);
    let events = evidence.lock().unwrap();
    let read_deadline = events.iter().find(|row| row["phase"] == "ordinary_response_deadline"
        && row["operation"] == "settings.notebook.read").unwrap();
    let read_probe = events.iter().find(|row| row["phase"] == "ordinary_revalidation_finished"
        && row["request_sequence"] == read_deadline["request_sequence"]).unwrap();
    assert_eq!(read_probe["request_timeout_ms"], RESPONSE_BUDGET.as_millis() as u64);
    assert_eq!(read_probe["worker_generation"], 1);
    assert_eq!(read_probe["outcome"], "succeeded");
    println!("BC-01 confirmed ordinary_deadline_ms={} generation={} business_dispatches=1 effects=1",
        response_deadline_elapsed.as_millis(), witness.worker_generation());
}

fn packaged_manager(root: &TestRoot) -> ManagedSidecarManager {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_TEST_PACKAGED_BEICHEN_ROOT").unwrap());
    assert!(runtime.is_absolute());
    let data = root.0.join("data");
    fs::create_dir(&data).unwrap();
    let generation = "candidate-normal-generation";
    let marker = json!({
        "schema_version": 1, "generation_kind": "first_profile", "owner_digest": "0".repeat(64),
        "generation_id": generation, "origin_role": "candidate_probe",
        "origin_transaction_id": "candidate-normal-transaction",
    });
    fs::write(data.join(".yichen-generation.v1"), marker.to_string()).unwrap();
    let config = ManagedSidecarConfig::new(
        super::tests::supervised_probe_test_profile("beichen.sidecar"),
        runtime.join("beichen-sidecar.exe"), runtime.join("_internal"), data,
    ).unwrap();
    let mut manager = ManagedSidecarManager::new(config).unwrap();
    manager.start().expect("packaged normal bootstrap");
    manager.begin_supervised_load_with_native_owner(
        generation, "a".repeat(64), "candidate-normal-owner", false,
    ).unwrap();
    let wait_ready = |manager: &mut ManagedSidecarManager, expected| {
        let deadline = Instant::now() + Duration::from_secs(90);
        while manager.readiness() != expected {
            assert!(Instant::now() < deadline, "bootstrap stalled at {:?}", manager.readiness());
            thread::sleep(Duration::from_millis(200));
            manager.health().unwrap();
            assert_ne!(manager.readiness(), ManagedSidecarReadiness::Failed);
        }
    };
    wait_ready(&mut manager, ManagedSidecarReadiness::AwaitingEffectsGrant);
    manager.grant_supervised_effects("b".repeat(64)).unwrap();
    wait_ready(&mut manager, ManagedSidecarReadiness::RuntimeReady);
    manager
}

#[test]
#[ignore = "requires an explicitly selected packaged Beichen worker"]
fn packaged_ordinary_save_survives_delayed_reply_and_preserves_the_original_worker() {
    let root = TestRoot::new();
    let mut manager = packaged_manager(&root);
    let pid = manager.snapshot().operating_system_pid.unwrap();
    let worker = manager.worker_generation();
    let budget = Duration::from_secs(5);
    let read = |manager: &mut ManagedSidecarManager, id| {
        let result = ordinary(manager, id, "settings.notebook.read", json!({}), budget).unwrap();
        assert!(result.get("applied").is_none(), "late save result routed to a read");
        result
    };
    let before = read(&mut manager, "before-save");
    let field = &before["rows"][0];
    let revision = field["revision"].as_u64().unwrap();
    let evidence = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&evidence);
    manager.set_diagnostic_observer(move |event| observed.lock().unwrap().push(event));

    // Hold only delivery to the manager. The real worker, protocol reader and write are untouched.
    let (hold, empty) = mpsc::channel();
    let output = std::mem::replace(&mut manager.running.as_mut().unwrap().output, empty);
    let result = ordinary(&mut manager, "delayed-save", "settings.notebook.save", json!({
        "field_key": field["field_key"], "expected_revision": revision,
        "content": "candidate sample", "modified_by": "candidate-normal-owner",
    }), budget);
    manager.running.as_mut().unwrap().output = output;
    drop(hold);
    deadline(result.unwrap_err());
    manager.maintain().unwrap();
    let after = read(&mut manager, "after-save");
    assert_eq!(manager.snapshot().operating_system_pid, Some(pid));
    assert_eq!(manager.worker_generation(), worker);
    assert_eq!(manager.snapshot().health, ProcessHealth::Healthy);
    assert_eq!(manager.readiness(), ManagedSidecarReadiness::RuntimeReady);
    assert_eq!(after["rows"][0]["field_key"], field["field_key"]);
    assert_eq!(after["rows"][0]["revision"], revision + 1);
    assert_eq!(after["rows"][0]["content"], "candidate sample");
    assert!(manager.running.as_ref().unwrap().beichen_ordinary_recovery.drained
        .iter().any(|id| id == "delayed-save"));
    let events = evidence.lock().unwrap();
    let timeout = events.iter().find(|event| event["phase"] == "ordinary_response_deadline").unwrap();
    let phases = |phase: &str| events.iter().filter(|event| {
        event["request_sequence"] == timeout["request_sequence"] && event["phase"] == phase
    }).count();
    assert_eq!(phases("request_written"), 1);
    assert_eq!(phases("ordinary_revalidation_finished"), 1);
    assert!(events.iter().any(|event| event["phase"] == "ordinary_revalidation_finished"
        && event["request_sequence"] == timeout["request_sequence"] && event["outcome"] == "succeeded"));
    println!("BC-01 pid={pid} generation={worker} request_ms={} writes=1 revision_delta=1 late_drained=true health=ok",
        timeout["elapsed_ms"]);
    drop(events);
    assert_eq!(manager.stop(StopReason::UserRequest).unwrap(), ManagedSidecarStopOutcome::Stopped);
}

#[test]
#[ignore = "requires an explicitly selected packaged Beichen worker"]
fn packaged_ordinary_lost_replies_distinguish_health_loss_from_stuck_slots() {
    for lose_health in [true, false] {
        let root = TestRoot::new();
        let mut manager = packaged_manager(&root);
        let pid = manager.snapshot().operating_system_pid.unwrap();
        let witness = manager.worker_generation_witness();
        let (forward, receiver) = mpsc::channel();
        let wire = std::mem::replace(&mut manager.running.as_mut().unwrap().output, receiver);
        // Discard only selected replies after the real protocol reader has decoded them.
        let relay = thread::spawn(move || {
            let mut reads = HashSet::new();
            let mut health = HashSet::new();
            while let Ok(frame) = wire.recv() {
                if let Ok(SidecarOutboundFrame::Result(result)) = &frame {
                    if result.request_id.starts_with("lost-read-") {
                        assert!(reads.insert(result.request_id.clone()));
                        continue;
                    }
                    if result.request_id.starts_with(BEICHEN_REVALIDATION_HEALTH_PREFIX)
                        || result.request_id.starts_with("health-")
                    {
                        assert!(health.insert(result.request_id.clone()));
                        if lose_health { continue; }
                    }
                }
                if forward.send(frame).is_err() { break; }
            }
            (reads.len(), health.len())
        });

        let read_count = if lose_health { 1 } else { usize::from(SIDECAR_MAX_IN_FLIGHT) };
        for index in 0..read_count {
            deadline(ordinary(&mut manager, &format!("lost-read-{index}"),
                "settings.notebook.read", json!({}), Duration::from_secs(5)).unwrap_err());
            assert_eq!(manager.maintain().unwrap(), ManagedSidecarMaintenanceOutcome::NoAction);
            assert!(witness.is_current());
        }
        let (expected, diagnostic, probes) = if lose_health {
            assert_eq!(manager.supervision.consecutive_health_failures, 1);
            assert_eq!(manager.maintain().unwrap(), ManagedSidecarMaintenanceOutcome::NoAction);
            assert_eq!(manager.supervision.consecutive_health_failures, 2);
            (ManagedSidecarMaintenanceOutcome::RestartScheduled, "beichen.protocol_timed_out", 3)
        } else {
            let blocked = ordinary(&mut manager, "lost-read-unwritten", "settings.notebook.read",
                json!({}), Duration::from_secs(5)).unwrap_err();
            assert_eq!(blocked.failure_code(), Some(BEICHEN_ORDINARY_SLOTS_EXHAUSTED));
            assert_eq!(blocked.failure_retryable(), Some(false));
            thread::sleep(manager.config.profile.heartbeat_interval());
            assert_eq!(manager.maintain().unwrap(), ManagedSidecarMaintenanceOutcome::NoAction);
            assert_eq!(manager.snapshot().health, ProcessHealth::Healthy);
            thread::sleep(manager.config.profile.heartbeat_interval());
            (ManagedSidecarMaintenanceOutcome::WorkerIsolated, "beichen.ordinary_slots_stalled", read_count + 2)
        };
        assert!(witness.is_current());
        assert_eq!(manager.maintain().unwrap(), expected);
        assert!(witness.ended_proof().is_some());
        assert_eq!(manager.failure_history().len(), 1);
        assert_eq!(manager.failure_history()[0].diagnostic_code, diagnostic);
        assert_eq!(relay.join().unwrap(), (read_count, probes));
        assert_eq!(manager.maintain().unwrap(), ManagedSidecarMaintenanceOutcome::RestartScheduled);
        assert!(manager.running.is_none(), "a supervised restart cannot reuse the old owner's grant");
        println!("BC-01 pid={pid} reads={read_count} health={probes} lose_health={lose_health} diagnostic={diagnostic} isolated=true");
    }
}

#[test]
fn beichen_ordinary_revalidation_ignores_late_health_then_isolates_genuinely_unresponsive_worker() {
    let root = TestRoot::new();
    let mut manager = fixture(&root, "stale_health");
    let witness = manager.worker_generation_witness();
    deadline(ordinary(&mut manager, "held", "fixture.write", json!({"hold": true}),
        RESPONSE_BUDGET).unwrap_err());
    assert_eq!(manager.supervision.consecutive_health_failures, 0);

    for miss in 1..=2 {
        assert_eq!(manager.maintain().unwrap(), ManagedSidecarMaintenanceOutcome::NoAction);
        assert_eq!(manager.supervision.consecutive_health_failures, miss);
        assert!(witness.is_current(), "one health miss is not isolation");
    }
    assert_eq!(manager.maintain().unwrap(), ManagedSidecarMaintenanceOutcome::RestartScheduled);
    assert!(witness.ended_proof().is_some());
    assert_eq!(manager.failure_history().len(), 1);
    assert_eq!(manager.failure_history()[0].diagnostic_code, "beichen.protocol_timed_out");
    let issued = frames(&root);
    assert_eq!(issued.iter().filter(|frame| matches!(frame, SidecarInboundFrame::Request(request)
        if request.request_id == "held")).count(), 1);
    let health_ids = issued.iter().filter_map(|frame| match frame {
        SidecarInboundFrame::Request(request) if request.operation == "system.health" => Some(&request.request_id),
        _ => None,
    }).collect::<HashSet<_>>();
    assert_eq!(health_ids.len(), 3);
}

#[test]
fn beichen_ordinary_protocol_failure_and_wrong_worker_generation_are_not_healthy_replies() {
    for scenario in ["wrong_generation", "malformed"] {
        let root = TestRoot::new();
        let mut manager = fixture(&root, scenario);
        let witness = manager.worker_generation_witness();
        let outcome = if scenario == "malformed" {
            let invalid = ordinary(&mut manager, "bad-local", "bad operation", json!({}),
                RESPONSE_BUDGET).unwrap_err();
            assert_eq!(invalid.kind(), ManagedSidecarErrorKind::ProtocolFailed);
            assert!(witness.is_current(), "local encoding must not be treated as a wire fault");
            let broken = ordinary(&mut manager, "bad-wire", "fixture.malformed", json!({}),
                Duration::from_secs(2)).unwrap_err();
            assert_eq!(broken.kind(), ManagedSidecarErrorKind::ProtocolFailed);
            assert_eq!(broken.failure_retryable(), Some(false));
            assert!(!witness.is_current() && witness.ended_proof().is_none());
            (ManagedSidecarMaintenanceOutcome::WorkerIsolated, "beichen.protocol_failed")
        } else {
            deadline(ordinary(&mut manager, "held", "fixture.write", json!({"hold": true}),
                RESPONSE_BUDGET).unwrap_err());
            (ManagedSidecarMaintenanceOutcome::RestartScheduled, "beichen.bootstrap_state_invalid")
        };
        assert_eq!(manager.maintain().unwrap(), outcome.0);
        assert!(witness.ended_proof().is_some());
        assert_eq!(manager.failure_history()[0].diagnostic_code, outcome.1);
    }
}

#[test]
fn beichen_ordinary_saturation_recovers_when_an_exact_terminal_arrives_or_isolates_after_three_checks() {
    for scenario in ["release_slot", "healthy", "alternating"] {
        let root = TestRoot::new();
        let mut manager = fixture(&root, scenario);
        let witness = manager.worker_generation_witness();
        for sequence in 0..SIDECAR_MAX_IN_FLIGHT {
            deadline(ordinary(&mut manager, &format!("slot-{sequence}"), "fixture.write",
                json!({"hold": true}), RESPONSE_BUDGET).unwrap_err());
            assert_eq!(manager.maintain().unwrap(), ManagedSidecarMaintenanceOutcome::NoAction);
        }
        let blocked = ordinary(&mut manager, "unwritten", "fixture.fresh",
            json!({}), RESPONSE_BUDGET).unwrap_err();
        assert_eq!(blocked.failure_code(), Some(BEICHEN_ORDINARY_SLOTS_EXHAUSTED));
        assert_eq!(blocked.failure_retryable(), Some(false));
        assert_eq!(manager.snapshot().health, ProcessHealth::Healthy);
        assert!(witness.is_current());
        for index in 2..=BEICHEN_ORDINARY_STALL_CHECKS {
            thread::sleep(HEARTBEAT_INTERVAL);
            let isolate = index == BEICHEN_ORDINARY_STALL_CHECKS && scenario != "release_slot";
            assert_eq!(manager.maintain().unwrap(), if isolate {
                ManagedSidecarMaintenanceOutcome::WorkerIsolated
            } else { ManagedSidecarMaintenanceOutcome::NoAction });
        }
        if scenario == "release_slot" {
            assert!(manager.failure_history().is_empty());
            assert!(witness.is_current());
            assert_eq!(ordinary(&mut manager, "admitted", "fixture.fresh", json!({}),
                Duration::from_secs(2)).unwrap()["id"], "admitted");
            manager.stop(StopReason::UserRequest).unwrap();
        } else {
            assert_eq!(manager.failure_history()[0].diagnostic_code, "beichen.ordinary_slots_stalled");
            assert!(witness.ended_proof().is_some());
        }
        assert!(!frames(&root).iter().any(|frame| matches!(frame, SidecarInboundFrame::Request(request)
            if request.request_id == "unwritten")));
    }
}

#[test]
fn beichen_ordinary_revalidation_defers_but_preserves_existing_scoped_feedback_route() {
    let root = TestRoot::new();
    let mut manager = fixture(&root, "healthy");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    manager.register_background_host_request_handler("workbench-terminal-1", move |request| {
        assert_eq!(request.gateway_request_id, "workbench-terminal-1-probe");
        counter.fetch_add(1, Ordering::AcqRel);
        Ok(json!({"scoped": true}))
    }).unwrap();
    deadline(ordinary(&mut manager, "workbench-terminal-1", "beichen.workbench.terminal",
        json!({"hold": true, "probe_callback": true}), RESPONSE_BUDGET).unwrap_err());
    manager.maintain().unwrap();
    assert_eq!(calls.load(Ordering::Acquire), 0, "health must not run an unrelated synchronous callback");
    assert_eq!(manager.drain_background_host_requests().unwrap().dispatched, 1);
    assert_eq!(calls.load(Ordering::Acquire), 1);
    manager.stop(StopReason::UserRequest).unwrap();
    assert!(frames(&root).iter().any(|frame| matches!(frame, SidecarInboundFrame::HostResult(result)
        if result.gateway_request_id == "workbench-terminal-1-probe")));
}
