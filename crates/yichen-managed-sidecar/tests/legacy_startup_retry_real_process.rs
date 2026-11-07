#![cfg(windows)]

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use yichen_managed_sidecar::{
    ManagedSidecarConfig, ManagedSidecarErrorKind, ManagedSidecarHealth,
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
