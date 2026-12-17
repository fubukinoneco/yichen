#![cfg(windows)]

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use yichen_managed_sidecar::{
    MANAGED_SIDECAR_REQUEST_TIMEOUT, ManagedSidecarConfig, ManagedSidecarErrorKind, ManagedSidecarHealth,
    ManagedSidecarMaintenanceOutcome, ManagedSidecarManager, ManagedSidecarProfile,
    ManagedSidecarStartOutcome,
};
use yichen_runtime::{ProcessPhase, StopReason};

const COUNTER_FILE: &str = "fixture-spawn-count.txt";
const FIXTURE_SOURCE: &str = "tests/fixtures/managed_sidecar_protocol_fixture.rs";
const FAST_AUTH_TIMEOUT: Duration = Duration::from_secs(1);
const READY_STABILITY_WINDOW: Duration = Duration::from_secs(30);

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let path = env::temp_dir().join(format!(
            "yichen-managed-sidecar-real-retry-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("runtime/_internal")).expect("create fixture runtime");
        Self(path.canonicalize().expect("canonical fixture root"))
    }

    fn runtime(&self) -> PathBuf {
        self.0.join("runtime")
    }

    fn data_root(&self) -> PathBuf {
        self.0.join("data")
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture_manager(
    root: &TestRoot,
    authentication_timeout: Duration,
    retry_limit: u32,
    plan: &str,
    delay: Duration,
    ready_exit_after: Duration,
) -> ManagedSidecarManager {
    let executable = compile_fixture(root);
    let profile = ManagedSidecarProfile::new(
        "llm.workbench.fixture",
        "YICHEN_MANAGED_SIDECAR_FIXTURE_TOKEN",
        "fixture.sidecar.v1",
        "fixture.sidecar",
    )
    .and_then(|profile| profile.with_legacy_authentication_timeout(authentication_timeout))
    .and_then(|profile| profile.with_legacy_startup_retry_limit(retry_limit))
    .expect("fixture profile");
    let config = ManagedSidecarConfig::new(
        profile,
        executable,
        root.runtime().join("_internal"),
        root.data_root(),
    )
    .expect("fixture config")
    .with_startup_option("--fixture-plan", OsString::from(plan))
    .expect("fixture plan")
    .with_startup_option(
        "--fixture-delay-ms",
        OsString::from(delay.as_millis().to_string()),
    )
    .expect("fixture delay")
    .with_startup_option(
        "--fixture-ready-exit-ms",
        OsString::from(ready_exit_after.as_millis().to_string()),
    )
    .expect("fixture ready exit delay");
    ManagedSidecarManager::new(config).expect("fixture manager")
}

fn compile_fixture(root: &TestRoot) -> PathBuf {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_SOURCE);
    let executable = root.runtime().join("managed-sidecar-protocol-fixture.exe");
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| OsString::from("rustc"));
    let status = Command::new(rustc)
        .arg("--edition=2021")
        .arg(source)
        .arg("-o")
        .arg(&executable)
        .status()
        .expect("invoke rustc for fixture");
    assert!(status.success(), "compile protocol fixture: {status}");
    executable
        .canonicalize()
        .expect("canonical fixture executable")
}

#[test]
fn real_request_and_cancel_deadlines_prove_exact_worker_end() {
    use serde_json::json;
    use std::sync::atomic::AtomicBool;
    use yichen_contracts::TraceContext;

    let root = TestRoot::new();
    let executable = compile_fixture(&root);
    for (lane, cancel, timeout, expected, diagnostic) in [
        (
            "request",
            false,
            Duration::from_millis(750),
            ManagedSidecarErrorKind::RequestTimedOut,
            "fixture.sidecar.request_timed_out",
        ),
        (
            "cancel",
            true,
            Duration::from_secs(5),
            ManagedSidecarErrorKind::RequestCancelled,
            "fixture.sidecar.cancel_response_timed_out",
        ),
    ] {
        let profile = ManagedSidecarProfile::new(
            "llm.workbench.fixture",
            "YICHEN_MANAGED_SIDECAR_FIXTURE_TOKEN",
            "fixture.sidecar.v1",
            "fixture.sidecar",
        )
        .expect("fixture profile");
        let config = ManagedSidecarConfig::new(
            profile,
            &executable,
            root.runtime().join("_internal"),
            root.0.join(lane),
        )
        .expect("isolated fixture config")
        .with_startup_option("--fixture-plan", "timeout-rebind")
        .expect("fixture plan")
        .with_channel_state_control();
        let mut manager = ManagedSidecarManager::new(config).expect("fixture manager");
        assert_eq!(manager.start().unwrap(), ManagedSidecarStartOutcome::Started);
        let witness = manager.worker_generation_witness();
        let port = manager.channel_state_port().expect("live channel port");
        let cancelled = AtomicBool::new(false);
        let mut waiting = false;
        let mut cancel_seen = false;
        let error = manager
            .execute_request_with_timeout(
                format!("real-{lane}-deadline"),
                "fixture.waiting".into(),
                TraceContext::root("1".repeat(32), "2".repeat(16)).expect("fixture trace"),
                json!({}),
                timeout,
                &cancelled,
                |event| {
                    assert!(witness.ended_proof().is_none() && !port.isolation_complete());
                    if event.payload["waiting"] == true {
                        waiting = true;
                        cancelled.store(cancel, Ordering::Release);
                    }
                    cancel_seen |= event.payload["cancel_seen"] == true;
                },
            )
            .expect_err("the peer deliberately never settles this request");
        assert!(waiting, "the child reported that it received the request");
        assert_eq!(cancel_seen, cancel);
        assert_eq!(error.kind(), expected);
        let ended = witness.ended_proof().expect("confirmed child exit proof");
        assert!(ended.matches(&witness));
        assert!(!witness.is_current() && !port.is_current() && port.isolation_complete());
        assert_eq!(manager.snapshot().phase, ProcessPhase::RestartBackoff);
        let history = manager.failure_history();
        let failure = history.first().expect("failure observation");
        assert_eq!(failure.diagnostic_code, diagnostic);
        assert!(failure.process_diagnostic.is_some());
        manager.stop(StopReason::UserRequest).expect("stop the fixture lane");
    }
}

#[test]
fn priority_channel_control_bypasses_ordinary_manager_wait_and_isolates_only_its_worker() {
    use serde_json::json;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Mutex, mpsc::sync_channel};
    use yichen_contracts::TraceContext;

    fn trace() -> TraceContext {
        TraceContext::root("1".repeat(32), "2".repeat(16)).expect("fixture trace")
    }

    fn state(revision: u64, status: &str) -> serde_json::Value {
        let ready = status == "ready";
        json!({"state_revision":revision,"status":status,"catalog_revision":ready.then_some(1),
            "channel_grants":{},"search_revision":ready.then_some(0),"search_grant":null})
    }

    let root = TestRoot::new();
    let executable = compile_fixture(&root);
    let build = |name: &str, priority: bool| {
        let profile = ManagedSidecarProfile::new("llm.workbench.fixture", "YICHEN_MANAGED_SIDECAR_FIXTURE_TOKEN",
            "fixture.sidecar.v1", "fixture.sidecar").unwrap();
        let config = ManagedSidecarConfig::new(profile, &executable, root.runtime().join("_internal"), root.0.join(name))
            .unwrap().with_startup_option("--fixture-plan", if priority { "priority" } else { "ready" }).unwrap();
        ManagedSidecarManager::new(if priority { config.with_channel_state_control() } else { config }).unwrap()
    };
    let mut manager = build("workbench", true);
    let mut peer = build("independent", false);
    assert_eq!(manager.start().unwrap(), ManagedSidecarStartOutcome::Started);
    assert_eq!(peer.start().unwrap(), ManagedSidecarStartOutcome::Started);
    assert_eq!(manager.execute_request("native-denied".into(), "llm.task.submit".into(), trace(), json!({}),
        &AtomicBool::new(false), |_| {}).unwrap_err().kind(), ManagedSidecarErrorKind::RuntimeNotReady);
    let port = manager.channel_state_port().expect("exact priority port");
    port.publish(state(1, "ready"), Duration::from_secs(1)).unwrap();

    let manager = Mutex::new(manager);
    thread::scope(|scope| {
        let (started, running) = sync_channel(1);
        let worker = &manager;
        let ordinary = scope.spawn(move || worker.lock().unwrap().execute_request_with_timeout(
            "ordinary-1".into(), "fixture.waiting".into(), trace(), json!({}), Duration::from_secs(8),
            &AtomicBool::new(false), |_| { let _ = started.try_send(()); }));
        running.recv_timeout(Duration::from_secs(1)).expect("ordinary dispatch reached child");
        assert!(manager.try_lock().is_err());
        port.pause_admission(2);
        port.publish(state(2, "recovering"), Duration::from_millis(450)).expect("ACK independent of manager lock");
        assert!(!ordinary.is_finished(), "pause must not settle or cancel existing request");
        port.publish(state(3, "ready"), Duration::from_millis(450)).unwrap();
        assert_eq!(ordinary.join().unwrap().unwrap(), json!({"finished":true}));
    });

    thread::scope(|scope| {
        let (started, running) = sync_channel(1);
        let worker = &manager;
        let ordinary = scope.spawn(move || worker.lock().unwrap().execute_request_with_timeout(
            "ordinary-2".into(), "fixture.waiting".into(), trace(), json!({}), Duration::from_secs(8),
            &AtomicBool::new(false), |_| { let _ = started.try_send(()); }));
        running.recv_timeout(Duration::from_secs(1)).unwrap();
        port.pause_admission(4);
        assert_eq!(port.publish(state(4, "recovering"), Duration::from_millis(150)).unwrap_err().kind(),
            ManagedSidecarErrorKind::ProtocolTimedOut);
        port.isolate(Duration::from_secs(1)).expect("exact owned Job was empty");
        assert!(port.isolation_complete() && !port.is_current());
        assert!(ordinary.join().unwrap().is_err());
    });

    let mut manager = manager.into_inner().unwrap();
    manager.stop(StopReason::DependencyUnavailable).unwrap();
    manager.start().unwrap();
    let replacement = manager.channel_state_port().expect("new generation");
    assert!(!port.matches(&replacement));
    assert!(port.publish(state(5, "ready"), Duration::from_millis(100)).is_err());
    replacement.publish(state(5, "ready"), Duration::from_secs(1)).unwrap();
    assert_eq!(peer.health().unwrap(), ManagedSidecarHealth::Healthy);
    manager.stop(StopReason::UserRequest).unwrap();
    peer.stop(StopReason::UserRequest).unwrap();
}

#[test]
fn external_sequence_wait_is_independent_and_late_replies_never_stop_the_worker() {
    use serde_json::json;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Mutex, mpsc::sync_channel};
    use yichen_contracts::TraceContext;
    use yichen_managed_sidecar::{
        ManagedSidecarSequenceError as Error, ManagedSidecarSequenceOperation as Op,
        ManagedSidecarSupervisionPolicy,
    };

    let root = TestRoot::new();
    let executable = compile_fixture(&root);
    let budget = Duration::from_secs(2);
    let supervision = ManagedSidecarSupervisionPolicy::new(
        budget, budget, budget, budget, 3, budget, budget, budget,
    ).unwrap();
    let profile = ManagedSidecarProfile::new("beichen.sidecar", "YICHEN_MANAGED_SIDECAR_FIXTURE_TOKEN",
        "fixture.sidecar.v1", "fixture.sidecar").unwrap()
        .with_supervised_bootstrap("fixture.supervised.v1", supervision).unwrap();
    let config = ManagedSidecarConfig::new(profile, &executable, root.runtime().join("_internal"), root.data_root())
        .unwrap().with_startup_option("--fixture-plan", "sequence").unwrap()
        .with_external_sequence_control().unwrap();
    let mut manager = ManagedSidecarManager::new(config).unwrap();
    assert_eq!(manager.start().unwrap(), ManagedSidecarStartOutcome::CoreStarted);
    assert!(manager.external_sequence_port().is_none(), "no bridge before normal readiness");
    manager.begin_supervised_load("a".repeat(32), "b".repeat(64)).unwrap();
    assert_eq!(manager.health().unwrap(), ManagedSidecarHealth::CoreHealthy);
    manager.grant_supervised_effects("c".repeat(64)).unwrap();
    assert_eq!(manager.health().unwrap(), ManagedSidecarHealth::Healthy);
    let port = manager.external_sequence_port().expect("normal generation port");
    assert!(manager.channel_state_port().is_none(), "Sequence must not grant a supervisor kill port");
    let manager = Mutex::new(manager);
    thread::scope(|scope| {
        let (started, running) = sync_channel(1);
        let worker = &manager;
        let ordinary = scope.spawn(move || worker.lock().unwrap().execute_request_with_timeout(
            "ordinary-1".into(), "fixture.waiting".into(),
            TraceContext::root("1".repeat(32), "2".repeat(16)).unwrap(), json!({}),
            Duration::from_secs(8), &AtomicBool::new(false), |_| { let _ = started.try_send(()); },
        ));
        running.recv_timeout(Duration::from_secs(1)).expect("ordinary request reached fixture");
        assert!(manager.try_lock().is_err());
        assert_eq!(port.request(Op::Discover, json!({}), Duration::from_secs(1)).unwrap(),
            json!({"state":"available"}));
        assert_eq!(port.request(Op::Read, json!({}), Duration::from_millis(250)), Err(Error::OutcomeUnknown));
        assert!(port.is_current() && !ordinary.is_finished());
        assert_eq!(port.request(Op::Discover, json!({}), Duration::from_secs(1)).unwrap(),
            json!({"state":"available"}));
        assert_eq!(port.request(Op::Cancel, json!({}), Duration::from_secs(1)).unwrap(),
            json!({"state":"absent"}));
        assert_eq!(ordinary.join().unwrap().unwrap(), json!({"finished":true}));
    });
    let mut manager = manager.into_inner().unwrap();
    assert_eq!(manager.health().unwrap(), ManagedSidecarHealth::Healthy);
    port.revoke();
    assert_eq!(port.request(Op::Discover, json!({}), Duration::from_secs(1)), Err(Error::Unavailable));
    assert_eq!(manager.health().unwrap(), ManagedSidecarHealth::Healthy);
    assert_eq!(spawn_count(&root), 1);
    manager.stop(StopReason::UserRequest).unwrap();
}

#[test]
fn furnace_private_mailbox_correlates_reverse_callbacks_and_cancel_while_manager_is_busy() {
    use serde_json::json;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Mutex, mpsc::sync_channel};
    use yichen_contracts::TraceContext;
    use yichen_managed_sidecar::{ManagedSidecarFurnaceError as Error, ManagedSidecarFurnaceOperation as Op,
        ManagedSidecarSupervisionPolicy};

    let root = TestRoot::new();
    let executable = compile_fixture(&root);
    let budget = Duration::from_secs(2);
    let profile = ManagedSidecarProfile::new("beichen.sidecar", "YICHEN_MANAGED_SIDECAR_FIXTURE_TOKEN",
        "fixture.sidecar.v1", "fixture.sidecar").unwrap().with_supervised_bootstrap("fixture.supervised.v1",
            ManagedSidecarSupervisionPolicy::new(budget, budget, budget, budget, 3, budget, budget, budget).unwrap()).unwrap();
    let config = ManagedSidecarConfig::new(profile, &executable, root.runtime().join("_internal"), root.data_root())
        .unwrap().with_startup_option("--fixture-plan", "sequence").unwrap().with_furnace_control().unwrap();
    let mut manager = ManagedSidecarManager::new(config).unwrap();
    assert_eq!(manager.start().unwrap(), ManagedSidecarStartOutcome::CoreStarted);
    assert!(manager.furnace_port().is_none());
    manager.begin_supervised_load("a".repeat(32), "b".repeat(64)).unwrap();
    assert_eq!(manager.health().unwrap(), ManagedSidecarHealth::CoreHealthy);
    manager.grant_supervised_effects("c".repeat(64)).unwrap();
    assert_eq!(manager.health().unwrap(), ManagedSidecarHealth::Healthy);
    let port = manager.furnace_port().unwrap();
    let trace = || TraceContext::root("1".repeat(32), "2".repeat(16)).unwrap();
    assert_eq!(manager.execute_request("forged-1".into(), "furnace.private.submit".into(), trace(), json!({}),
        &AtomicBool::new(false), |_| {}).unwrap_err().kind(), ManagedSidecarErrorKind::ReservedOperation);
    assert_eq!(port.request(Op::Check, json!({}), budget), Err(Error::InvalidRequest));

    let (started_read, arrivals) = sync_channel(2);
    manager.register_furnace_host_request_handler(move |request| {
        assert_eq!(request.operation, "host.furnace.check");
        started_read.send(request.payload["cursor"].as_u64().unwrap()).unwrap();
        Ok(json!({"allowed":true}))
    }).unwrap();
    let manager = Mutex::new(manager);
    thread::scope(|scope| {
        let (started, begin) = sync_channel(1);
        let worker = &manager;
        let ordinary = scope.spawn(move || worker.lock().unwrap().execute_request_with_timeout(
            "ordinary-furnace".into(), "fixture.waiting".into(), trace(), json!({}), Duration::from_secs(8),
            &AtomicBool::new(false), |_| { let _ = started.try_send(()); }));
        begin.recv_timeout(budget).unwrap();
        assert!(manager.try_lock().is_err());
        let first = scope.spawn(|| port.request(Op::Read, json!({"cursor":7}), Duration::from_secs(3)));
        let second = scope.spawn(|| port.request(Op::Read, json!({"cursor":9}), Duration::from_secs(3)));
        let mut observed = [arrivals.recv_timeout(budget).unwrap(), arrivals.recv_timeout(budget).unwrap()];
        observed.sort();
        assert_eq!(observed, [7, 9]);
        assert_eq!(port.request(Op::Submit, json!({}), budget), Err(Error::Busy));
        assert_eq!(port.request(Op::Cancel, json!({}), budget).unwrap(), json!({"cancel_requested":true}));
        assert_eq!(first.join().unwrap().unwrap(), json!({"cursor":7}));
        assert_eq!(second.join().unwrap().unwrap(), json!({"cursor":9}));
        assert_eq!(ordinary.join().unwrap().unwrap(), json!({"finished":true}));
    });
    assert_eq!(port.request(Op::Read, json!({"cursor":7}), Duration::from_millis(250)), Err(Error::OutcomeUnknown));
    assert_eq!(arrivals.recv_timeout(budget).unwrap(), 7);
    assert_eq!(port.request(Op::Cancel, json!({}), budget).unwrap(), json!({"cancel_requested":true}));
    port.revoke();
    assert_eq!(port.request(Op::Catalog, json!({}), budget), Err(Error::Unavailable));
    let mut manager = manager.into_inner().unwrap();
    assert_eq!(manager.health().unwrap(), ManagedSidecarHealth::Healthy);
    assert_eq!(spawn_count(&root), 1);
    manager.stop(StopReason::UserRequest).unwrap();
}

#[test]
fn nested_interactive_furnace_rechecks_do_not_wait_for_an_ordinary_manager_tick() {
    use serde_json::json;
    use std::sync::{Arc, Condvar, Mutex, atomic::AtomicBool, mpsc::sync_channel};
    use yichen_managed_sidecar::{ManagedSidecarFurnaceError as Error, ManagedSidecarFurnaceOperation::Check};

    let root = TestRoot::new();
    let executable = compile_fixture(&root);
    let profile = ManagedSidecarProfile::new("llm.workbench.sidecar", "YICHEN_MANAGED_SIDECAR_FIXTURE_TOKEN",
        "fixture.sidecar.v1", "fixture.sidecar").unwrap().with_staged_runtime_startup(Duration::from_secs(3)).unwrap();
    let config = ManagedSidecarConfig::new(profile, executable, root.runtime().join("_internal"), root.data_root())
        .unwrap().with_startup_option("--fixture-plan", "nested-workbench-check").unwrap().with_furnace_control().unwrap();
    let mut manager = ManagedSidecarManager::new(config).unwrap();
    manager.start().unwrap();
    let original = manager.worker_generation_witness();
    let gate = manager.furnace_port().unwrap();
    let revision = Arc::new(AtomicU64::new(17));
    let current = Arc::new(AtomicBool::new(true));
    let calls = Arc::new(AtomicU64::new(0));
    let held = Arc::new(AtomicBool::new(false));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let (entered, arrived) = sync_channel(1);
    for route in ["conversation-framework-schedule-effect", "conversation.framework.sequence_control.access",
        "llm-workbench-conversation-browser", "llm-workbench-sequence-skill", "llm-workbench-sequence-mcp"] {
        let (calls, current, revision, witness) = (calls.clone(), current.clone(), revision.clone(), original.clone());
        let (held, release, entered) = (held.clone(), release.clone(), entered.clone());
        let handler = move |request: &yichen_contracts::SidecarHostRequest| {
            assert_eq!(request.parent_request_id, route);
            assert!(witness.is_current());
            calls.fetch_add(1, Ordering::Relaxed);
            if !current.load(Ordering::Acquire) { return Err("fixture.scope_revoked".into()); }
            if route == "conversation-framework-schedule-effect" {
                assert_eq!(request.payload, json!({}));
                if held.load(Ordering::Acquire) {
                    entered.send(()).unwrap();
                    assert!(*release.1.wait_timeout_while(release.0.lock().unwrap(), Duration::from_secs(2),
                        |resumed| !*resumed).unwrap().0);
                }
                return Ok(json!({"current":true}));
            }
            let scope = request.payload.get("scope").unwrap_or(&request.payload["conversation_scope"]);
            assert_eq!(scope, &json!({"owner_person_id":"p","subject_id":"u","workspace_id":"w","identity_epoch":"e",
                "project_id":"project","conversation_id":"target","owner_epoch":0}));
            let observed = revision.load(Ordering::Acquire);
            Ok(match route {
                "conversation.framework.sequence_control.access" => json!({"state":"current","revision":observed}),
                "llm-workbench-conversation-browser" => json!({"state":"current","availability_revision":observed}),
                "llm-workbench-sequence-skill" if request.payload["kind"] == "check" => {
                    assert_eq!(request.payload["pin"], json!({"package_id":"beichen.notes.organize",
                        "version":"1.1.0","content_pin":"a".repeat(64)}));
                    json!({"state":"available","revision":observed})
                }
                _ => json!({"state":"available","offers":[]}),
            })
        };
        if route.starts_with("llm-workbench-") {
            manager.register_conversation_host_request_handler(route.into(), handler).unwrap();
        } else {
            manager.register_background_host_request_handler(route, handler).unwrap();
        }
    }
    let check = |attempt| gate.request(Check, json!({"version":1,"binding":{"person_id":"p","identity_epoch":"e",
        "workbench_generation":original.worker_generation(),"furnace_generation":1,
        "scope":{"kind":"interactive","id":"turn","parent_id":"target"}},"snapshot_id":"snap","attempt_id":attempt}), Duration::from_millis(1100));
    // The real private deadline is deliberately unchanged. An idle or busy manager
    // does not supply the extra normal-protocol polls the old nested path needed.
    assert_eq!(check("plain-control"), Ok(json!({"allowed":true})));
    assert_eq!(check("scheduled-original"), Ok(json!({"allowed":true})));
    assert_eq!(check("peer-after-tool"), Ok(json!({"allowed":true})));
    assert_eq!(calls.load(Ordering::Relaxed), 11);
    revision.store(18, Ordering::Release);
    assert_eq!(check("peer-revised"), Ok(json!({"allowed":false})));
    assert_eq!(calls.load(Ordering::Relaxed), 12);
    current.store(false, Ordering::Release);
    assert_eq!(check("scheduled-revoked"), Ok(json!({"allowed":false})));
    assert_eq!(calls.load(Ordering::Relaxed), 13);
    current.store(true, Ordering::Release);
    held.store(true, Ordering::Release);
    thread::scope(|threads| {
        let pending = threads.spawn(|| check("scheduled-detach"));
        arrived.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(manager.unregister_background_host_request_handler("conversation-framework-schedule-effect"));
        manager.register_background_host_request_handler("conversation-framework-schedule-effect",
            |_| panic!("a replacement must not answer an old callback")).unwrap();
        *release.0.lock().unwrap() = true;
        release.1.notify_one();
        assert_eq!(pending.join().unwrap(), Ok(json!({"allowed":false})));
    });
    assert_eq!(calls.load(Ordering::Relaxed), 14);
    // A child already has a pinned Skill. It must check the live revision, not rediscover it.
    revision.store(17, Ordering::Release);
    assert_eq!(check("child-skill-original"), Ok(json!({"allowed":true})));
    revision.store(18, Ordering::Release);
    assert_eq!(check("child-skill-revised"), Ok(json!({"allowed":false})));
    assert_eq!(calls.load(Ordering::Relaxed), 16);
    // Business operations on a mixed route are never serviced by a private Check.
    assert_eq!(check("ineligible-effect"), Err(Error::OutcomeUnknown));
    manager.unregister_background_host_request_handler("llm-workbench-conversation-browser");
    manager.stop(StopReason::UserRequest).unwrap();
    assert!(!original.is_current());
    assert_eq!(check("scheduled-stale"), Err(Error::Unavailable));
    assert_eq!(calls.load(Ordering::Relaxed), 16);
    assert_eq!(spawn_count(&root), 1);
}

fn spawn_count(root: &TestRoot) -> usize {
    fs::read_to_string(root.data_root().join(COUNTER_FILE))
        .expect("fixture spawn counter")
        .trim()
        .parse()
        .expect("numeric fixture spawn counter")
}

fn wait_for_next_spawn(
    manager: &mut ManagedSidecarManager,
    root: &TestRoot,
    previous_spawns: usize,
    timeout: Duration,
) -> ManagedSidecarMaintenanceOutcome {
    let deadline = Instant::now() + timeout;
    loop {
        let outcome = manager.maintain().expect("maintain fixture manager");
        if spawn_count(root) > previous_spawns {
            return outcome;
        }
        assert!(
            Instant::now() < deadline,
            "fixture restart did not begin in time"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_phase(manager: &mut ManagedSidecarManager, expected: ProcessPhase, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let _ = manager.maintain().expect("maintain fixture manager");
        if manager.snapshot().phase == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "manager never reached {expected:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

fn assert_protocol_timeout(error: yichen_managed_sidecar::ManagedSidecarError) {
    assert_eq!(error.kind(), ManagedSidecarErrorKind::ProtocolTimedOut);
}

fn cold_transport_fixture(
    root: &TestRoot,
    process_id: &str,
    plan: &str,
    delay_ms: &str,
) -> (ManagedSidecarManager, Arc<Mutex<Vec<serde_json::Value>>>) {
    let profile = ManagedSidecarProfile::new(
        process_id,
        "YICHEN_MANAGED_SIDECAR_FIXTURE_TOKEN",
        "fixture.sidecar.v1",
        "fixture.sidecar",
    )
    .and_then(|profile| profile.with_legacy_startup_retry_limit(3))
    .and_then(|profile| profile.with_staged_runtime_startup(MANAGED_SIDECAR_REQUEST_TIMEOUT))
    .unwrap();
    let config = ManagedSidecarConfig::new(
        profile,
        compile_fixture(root),
        root.runtime().join("_internal"),
        root.data_root(),
    )
    .and_then(|config| config.with_startup_option("--fixture-plan", plan))
    .and_then(|config| config.with_startup_option("--fixture-delay-ms", delay_ms))
    .unwrap()
    .with_channel_state_control();
    let mut manager = ManagedSidecarManager::new(config).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let capture = Arc::clone(&events);
    manager.set_diagnostic_observer(move |event| {
        if event["operation_class"] == "startup" {
            capture.lock().unwrap().push(event);
        }
    });
    (manager, events)
}

#[test]
#[ignore = "acceptance: real 9-second hello, health and heartbeat waits"]
fn workbench_cold_transport_accepts_slow_hello_and_first_health_but_not_slow_heartbeat() {
    let root = TestRoot::new();
    let (mut manager, events) =
        cold_transport_fixture(&root, "llm.workbench.sidecar", "delay_hello_and_health", "9000");
    manager.set_diagnostic_caller_sequence(42);
    assert_eq!(manager.start().unwrap(), ManagedSidecarStartOutcome::Started);
    let (hello_ms, initial_health_ms, total_ms) = {
        let events = events.lock().unwrap();
        let phase = |event: &serde_json::Value| event["phase"].as_str().unwrap().to_owned();
        assert_eq!(
            events.iter().map(phase).collect::<Vec<_>>(),
            [
                "startup_spawn_started", "startup_spawn_finished", "startup_hello_started",
                "startup_hello_finished", "startup_initial_health_started", "startup_initial_health_finished",
            ]
        );
        for event in events.iter() {
            assert_eq!(event.as_object().unwrap().len(), 9);
            assert_eq!(event["worker_generation"], 1);
            assert_eq!(event["caller_request_sequence"], 42);
            assert_eq!(event["startup_timeout_ms"], 20_000);
            for key in ["source", "operation_class", "phase", "elapsed_ms", "outcome", "error_kind"] {
                assert!(event.get(key).is_some(), "diagnostic field {key}");
            }
        }
        let elapsed = |index: usize| events[index]["elapsed_ms"].as_u64().unwrap();
        assert_eq!(events[5]["outcome"], "succeeded");
        (elapsed(3) - elapsed(2), elapsed(5) - elapsed(4), elapsed(5))
    };
    assert!(hello_ms > 8000 && initial_health_ms > 8000 && total_ms < 20_000);
    let start = Instant::now();
    assert_protocol_timeout(manager.health().expect_err("regular health still has eight seconds"));
    let heartbeat_ms = start.elapsed().as_millis();
    assert!(heartbeat_ms >= 7900 && heartbeat_ms < 15_000);
    assert_eq!(events.lock().unwrap().len(), 6, "heartbeat isn't a cold start");
    manager.stop(StopReason::ApplicationShutdown).unwrap();
    println!("workbench_cold_transport hello_ms={hello_ms} first_health_ms={initial_health_ms} total_ms={total_ms} heartbeat_timeout_ms={heartbeat_ms}");
}

#[test]
#[ignore = "acceptance: real shared 20-second startup deadline and delayed replacement"]
fn workbench_cold_transport_has_one_deadline_and_recovers_on_its_next_spawn() {
    use std::sync::atomic::AtomicBool;
    use yichen_contracts::TraceContext;

    let root = TestRoot::new();
    let (mut manager, events) = cold_transport_fixture(
        &root, "llm.workbench.sidecar", "delay_hello_and_health,delay_hello_with_requests", "12000",
    );
    assert_protocol_timeout(manager.start().expect_err("two 12-second phases exceed one budget"));
    assert_eq!(manager.snapshot().phase, ProcessPhase::RestartBackoff);
    assert_eq!(manager.snapshot().operating_system_pid, None);
    let budget_elapsed_ms = {
        let events = events.lock().unwrap();
        assert_eq!(events[3]["phase"], "startup_hello_finished");
        assert_eq!(events[3]["outcome"], "succeeded");
        let failed = events.last().unwrap();
        assert_eq!(failed["phase"], "startup_initial_health_finished");
        assert_eq!(failed["outcome"], "failed");
        assert_eq!(failed["error_kind"], "protocol_timed_out");
        failed["elapsed_ms"].as_u64().unwrap()
    };
    assert!((19_900..23_000).contains(&budget_elapsed_ms));
    let failed_worker = manager.worker_generation_witness();
    assert!(failed_worker.ended_proof().is_some());
    assert_eq!(
        wait_for_next_spawn(&mut manager, &root, 1, Duration::from_secs(16)),
        ManagedSidecarMaintenanceOutcome::Restarted,
    );
    assert_eq!(spawn_count(&root), 2);
    assert_eq!(manager.snapshot().phase, ProcessPhase::Running);
    let recovery_ms = {
        let events = events.lock().unwrap();
        let recovered = events.last().unwrap();
        assert_eq!(recovered["worker_generation"], 2);
        assert_eq!(recovered["phase"], "startup_initial_health_finished");
        assert_eq!(recovered["outcome"], "succeeded");
        recovered["elapsed_ms"].as_u64().unwrap()
    };
    assert!(recovery_ms > 8_000 && recovery_ms < 20_000);

    let start = Instant::now();
    let mut seen = false;
    let error = manager.execute_request_with_timeout(
        "isolated-request".to_owned(),
        "fixture.waiting".to_owned(),
        TraceContext::root("1".repeat(32), "2".repeat(16)).unwrap(),
        serde_json::json!({}),
        Duration::from_millis(750),
        &AtomicBool::new(false),
        |event| seen |= event.payload["waiting"] == true,
    ).expect_err("ordinary request still uses its own deadline");
    assert!(seen);
    assert_eq!(error.kind(), ManagedSidecarErrorKind::RequestTimedOut);
    let request_timeout_ms = start.elapsed().as_millis();
    assert!(request_timeout_ms >= 700 && request_timeout_ms < 5_000);
    manager.stop(StopReason::ApplicationShutdown).unwrap();
    println!("workbench_cold_transport combined_timeout_ms={budget_elapsed_ms} recovery_ms={recovery_ms} ordinary_timeout_ms={request_timeout_ms}");
}

#[test]
#[ignore = "acceptance: real eight-second control for a different staged worker"]
fn non_workbench_cold_transport_keeps_original_deadline() {
    let root = TestRoot::new();
    let (mut manager, events) =
        cold_transport_fixture(&root, "llm.workbench.fixture", "delay_hello_and_health", "9000");
    let start = Instant::now();
    assert_protocol_timeout(manager.start().expect_err("other staged workers still time out"));
    assert!(events.lock().unwrap().is_empty());
    assert_eq!(manager.snapshot().phase, ProcessPhase::RestartBackoff);
    let startup_timeout_ms = start.elapsed().as_millis();
    assert!(startup_timeout_ms >= 7900 && startup_timeout_ms < 15_000);
    manager.stop(StopReason::ApplicationShutdown).unwrap();
    println!("non_workbench_cold_transport startup_timeout_ms={startup_timeout_ms}");
}

#[test]
fn staged_real_process_initialization_readiness_failure_deadline_and_shutdown() {
    let root = TestRoot::new();
    let executable = compile_fixture(&root);
    let create = |plan: &str, initialization_timeout: Duration, staged: bool| {
        let mut profile = ManagedSidecarProfile::new(
            "llm.workbench.fixture",
            "YICHEN_MANAGED_SIDECAR_FIXTURE_TOKEN",
            "fixture.sidecar.v1",
            "fixture.sidecar",
        )
        .expect("profile")
        .with_legacy_startup_retry_limit(3)
        .expect("retry cap");
        if staged {
            profile = profile
                .with_staged_runtime_startup(initialization_timeout)
                .expect("staged");
        }
        let config = ManagedSidecarConfig::new(
            profile,
            &executable,
            root.runtime().join("_internal"),
            root.data_root(),
        )
        .expect("config")
        .with_startup_option("--fixture-plan", plan)
        .expect("plan")
        .with_startup_option("--fixture-delay-ms", "100")
        .expect("delay");
        ManagedSidecarManager::new(config).expect("manager")
    };
    let mut manager = create("staged_ready", Duration::from_secs(10), true);
    assert_eq!(
        manager.start().expect("authenticated startup"),
        ManagedSidecarStartOutcome::CoreStarted
    );
    assert_eq!(manager.snapshot().phase, ProcessPhase::Starting);
    let error = manager
        .execute_request(
            "pending-business".to_owned(),
            "llm.observation.task.list".to_owned(),
            yichen_contracts::TraceContext::root(
                "0123456789abcdef0123456789abcdef",
                "0123456789abcdef",
            )
            .expect("trace"),
            serde_json::json!({}),
            &std::sync::atomic::AtomicBool::new(false),
            |_| {},
        )
        .expect_err("business admission remains closed");
    assert_eq!(error.kind(), ManagedSidecarErrorKind::RuntimeNotReady);
    assert_eq!(
        manager.health().expect("loading health"),
        ManagedSidecarHealth::CoreHealthy
    );
    thread::sleep(Duration::from_millis(150));
    assert_eq!(
        manager.health().expect("runtime health"),
        ManagedSidecarHealth::Healthy
    );
    assert_eq!(manager.snapshot().phase, ProcessPhase::Running);
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("ready stop");

    let mut manager = create("staged_failed", Duration::from_secs(10), true);
    manager.start().expect("loading startup");
    thread::sleep(Duration::from_millis(150));
    assert_eq!(
        manager.health().expect_err("initialization failed").kind(),
        ManagedSidecarErrorKind::HealthCheckFailed
    );
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("failed stop");

    let mut manager = create("staged_stuck", Duration::from_millis(600), true);
    manager.start().expect("loading startup");
    for _ in 0..3 {
        assert_eq!(
            manager.health().expect("repeated loading"),
            ManagedSidecarHealth::CoreHealthy
        );
        thread::sleep(Duration::from_millis(210));
    }
    assert_eq!(
        manager.maintain().expect("deadline isolation"),
        ManagedSidecarMaintenanceOutcome::WorkerIsolated
    );
    assert!(
        manager
            .snapshot()
            .last_exit
            .as_ref()
            .expect("expected last exit record")
            .diagnostic_code
            .as_deref()
            .expect("expected stderr tail")
            .ends_with("initialization_timed_out")
    );
    assert!(manager.snapshot().operating_system_pid.is_none());
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("isolated stop");

    let mut manager = create("staged_stuck", Duration::from_secs(10), true);
    manager.start().expect("loading startup");
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("loading stop");
    assert_eq!(manager.snapshot().phase, ProcessPhase::Stopped);

    let mut legacy = create("staged_stuck", Duration::from_secs(10), false);
    assert_eq!(
        legacy.start().expect_err("legacy rejects starting").kind(),
        ManagedSidecarErrorKind::HealthCheckFailed
    );
    legacy
        .stop(StopReason::ApplicationShutdown)
        .expect("legacy cleanup");
}

#[test]
fn real_child_retries_three_times_then_explicit_start_begins_a_fresh_series() {
    let root = TestRoot::new();
    let mut manager = fixture_manager(
        &root,
        FAST_AUTH_TIMEOUT,
        3,
        "no_hello",
        Duration::ZERO,
        Duration::ZERO,
    );

    assert_protocol_timeout(manager.start().expect_err("first auth timeout"));
    assert_eq!(spawn_count(&root), 1);
    for expected_spawns in 2..=4 {
        let outcome = wait_for_next_spawn(
            &mut manager,
            &root,
            expected_spawns - 1,
            Duration::from_secs(10),
        );
        assert_eq!(
            outcome,
            if expected_spawns == 4 {
                ManagedSidecarMaintenanceOutcome::RestartExhausted
            } else {
                ManagedSidecarMaintenanceOutcome::RestartScheduled
            }
        );
        assert_eq!(spawn_count(&root), expected_spawns);
    }
    assert_eq!(manager.snapshot().phase, ProcessPhase::RestartExhausted);
    assert!(manager.snapshot().validate().is_ok());

    assert_protocol_timeout(manager.start().expect_err("explicit retry timeout"));
    assert_eq!(spawn_count(&root), 5);
    assert_eq!(manager.snapshot().phase, ProcessPhase::RestartBackoff);
    assert!(manager.snapshot().validate().is_ok());
}

#[test]
#[ignore = "acceptance: four real 60-second unauthenticated startup attempts"]
fn real_sixty_second_authentication_deadlines_exhaust_after_four_spawns() {
    let root = TestRoot::new();
    let mut manager = fixture_manager(
        &root,
        Duration::from_secs(60),
        3,
        "no_hello",
        Duration::ZERO,
        Duration::ZERO,
    );
    let started_at = Instant::now();

    assert_protocol_timeout(manager.start().expect_err("first sixty-second timeout"));
    assert_eq!(spawn_count(&root), 1);
    for expected_spawns in 2..=4 {
        let outcome = wait_for_next_spawn(
            &mut manager,
            &root,
            expected_spawns - 1,
            Duration::from_secs(75),
        );
        assert_eq!(
            outcome,
            if expected_spawns == 4 {
                ManagedSidecarMaintenanceOutcome::RestartExhausted
            } else {
                ManagedSidecarMaintenanceOutcome::RestartScheduled
            }
        );
        assert_eq!(spawn_count(&root), expected_spawns);
    }
    assert!(started_at.elapsed() >= Duration::from_secs(225));
    assert_eq!(manager.snapshot().phase, ProcessPhase::RestartExhausted);
    assert!(manager.snapshot().validate().is_ok());
    println!(
        "real_60s_evidence spawns={} phase={:?} elapsed_ms={}",
        spawn_count(&root),
        manager.snapshot().phase,
        started_at.elapsed().as_millis()
    );
}

#[test]
#[ignore = "acceptance: validates the 60-second auth exception and unchanged initial health deadline"]
fn delayed_hello_is_allowed_but_delayed_initial_health_still_times_out_at_eight_seconds() {
    let delayed_hello_root = TestRoot::new();
    let mut delayed_hello = fixture_manager(
        &delayed_hello_root,
        Duration::from_secs(60),
        3,
        "delay_hello",
        Duration::from_secs(9),
        Duration::ZERO,
    );
    let hello_started_at = Instant::now();
    assert_eq!(
        delayed_hello
            .start()
            .expect("hello may take longer than eight seconds"),
        ManagedSidecarStartOutcome::Started
    );
    let hello_elapsed = hello_started_at.elapsed();
    assert!(hello_elapsed >= Duration::from_secs(8));
    assert_eq!(delayed_hello.snapshot().phase, ProcessPhase::Running);

    let delayed_health_root = TestRoot::new();
    let mut delayed_health = fixture_manager(
        &delayed_health_root,
        Duration::from_secs(60),
        3,
        "delay_health",
        Duration::from_secs(9),
        Duration::ZERO,
    );
    let health_started_at = Instant::now();
    let error = delayed_health
        .start()
        .expect_err("initial health must retain eight-second limit");
    let health_elapsed = health_started_at.elapsed();
    // `receive_matching_frame` is the existing transport boundary, so lack of
    // an initial health response is surfaced as its canonical timeout code.
    assert_eq!(error.kind(), ManagedSidecarErrorKind::ProtocolTimedOut);
    assert!(health_elapsed >= Duration::from_secs(7));
    assert!(health_elapsed < Duration::from_secs(16));
    assert_eq!(
        delayed_health.snapshot().phase,
        ProcessPhase::RestartBackoff
    );
    assert!(delayed_health.snapshot().validate().is_ok());
    println!(
        "auth_health_evidence delayed_hello_ms={} initial_health_ms={} initial_health_error={:?}",
        hello_elapsed.as_millis(),
        health_elapsed.as_millis(),
        error.kind()
    );
}

#[test]
#[ignore = "acceptance: validates a ready sidecar clears the startup cap before a later retry series"]
fn runtime_ready_and_stable_budget_reset_allow_a_fresh_startup_retry_series() {
    let root = TestRoot::new();
    let mut manager = fixture_manager(
        &root,
        FAST_AUTH_TIMEOUT,
        2,
        "no_hello,ready_exit,no_hello,no_hello,no_hello",
        Duration::ZERO,
        Duration::from_millis(32_000),
    );

    assert_protocol_timeout(manager.start().expect_err("pre-ready timeout"));
    assert_eq!(spawn_count(&root), 1);
    assert_eq!(
        wait_for_next_spawn(&mut manager, &root, 1, Duration::from_secs(10)),
        ManagedSidecarMaintenanceOutcome::Restarted
    );
    assert_eq!(spawn_count(&root), 2);
    assert_eq!(manager.snapshot().phase, ProcessPhase::Running);

    // The legacy manager preserves its independent one-minute budget. Keep the
    // ready child alive long enough for its existing stable reset path to run.
    let stability_deadline = Instant::now() + READY_STABILITY_WINDOW + Duration::from_secs(1);
    while Instant::now() < stability_deadline {
        assert_eq!(
            manager.maintain().expect("maintain ready fixture"),
            ManagedSidecarMaintenanceOutcome::NoAction
        );
        thread::sleep(Duration::from_millis(100));
    }
    wait_for_phase(
        &mut manager,
        ProcessPhase::RestartBackoff,
        Duration::from_secs(5),
    );

    for expected_spawns in 3..=5 {
        let outcome = wait_for_next_spawn(
            &mut manager,
            &root,
            expected_spawns - 1,
            Duration::from_secs(10),
        );
        assert_eq!(
            outcome,
            if expected_spawns == 5 {
                ManagedSidecarMaintenanceOutcome::RestartExhausted
            } else {
                ManagedSidecarMaintenanceOutcome::RestartScheduled
            }
        );
        assert_eq!(spawn_count(&root), expected_spawns);
    }
    assert_eq!(manager.snapshot().phase, ProcessPhase::RestartExhausted);
    assert!(manager.snapshot().validate().is_ok());
    println!(
        "ready_reset_evidence spawns={} phase={:?}",
        spawn_count(&root),
        manager.snapshot().phase
    );
}
