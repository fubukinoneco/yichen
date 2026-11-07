use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use yichen_contracts::RuntimeServiceState;
use yichen_postgres_runtime::{
    BootstrapCredential, PostgresClusterInitializer, PostgresHealth, PostgresMaintenanceOutcome,
    PostgresProcessManager, PostgresResourceSampler,
};
use yichen_runtime::{ProcessPhase, StopReason};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new(name: &str) -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../var/test/postgresql-diagnostics")
            .join(format!(
                "{name}-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&root).expect("create diagnostics test root");
        Self(root.canonicalize().expect("canonical test root"))
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove diagnostics test root");
    }
}

fn runtime() -> PathBuf {
    PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("canonical runtime")
}

fn initialized_manager(name: &str) -> (TestRoot, PostgresProcessManager) {
    let runtime = runtime();
    let fixture = TestRoot::new(name);
    let cluster = fixture.0.join("cluster");
    let credential = BootstrapCredential::generate().expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize cluster");
    let manager = PostgresProcessManager::new(runtime, cluster, credential).expect("manager");
    (fixture, manager)
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn samples_idle_process_tree_and_recovers_one_crash() {
    let (_fixture, mut manager) = initialized_manager("recover");
    manager.start().expect("start PostgreSQL");
    let first_process_id = manager
        .snapshot()
        .operating_system_pid
        .expect("first process ID");

    let mut sampler = PostgresResourceSampler::default();
    let _ = manager.status_summary(Some(&mut sampler));
    thread::sleep(Duration::from_millis(500));
    let summary = manager.status_summary(Some(&mut sampler));
    let resources = summary.resources.as_ref().expect("resource summary");
    assert_eq!(summary.state, RuntimeServiceState::Healthy);
    assert!(summary.validate().is_ok());
    assert!(resources.process_count >= 1);
    assert!(resources.resident_memory_bytes > 0);
    assert!(resources.cpu_usage_milli_percent < 400_000);
    println!(
        "idle postgres baseline: processes={}, memory_bytes={}, cpu_milli_percent={}, read_bytes={}, written_bytes={}",
        resources.process_count,
        resources.resident_memory_bytes,
        resources.cpu_usage_milli_percent,
        resources.disk_read_bytes,
        resources.disk_written_bytes
    );

    force_kill_process_tree(first_process_id);
    let deadline = Instant::now() + Duration::from_secs(15);
    let restarted_port = loop {
        match manager.maintain().expect("maintain PostgreSQL") {
            PostgresMaintenanceOutcome::Restarted { port } => break port,
            PostgresMaintenanceOutcome::RestartScheduled | PostgresMaintenanceOutcome::NoAction => {
                thread::sleep(Duration::from_millis(100))
            }
            PostgresMaintenanceOutcome::RestartExhausted => {
                panic!("single crash must not exhaust restart budget")
            }
        }
        assert!(Instant::now() < deadline, "restart deadline exceeded");
    };
    assert!(restarted_port > 0);
    assert_ne!(
        manager
            .snapshot()
            .operating_system_pid
            .expect("restarted process ID"),
        first_process_id
    );
    assert_eq!(manager.health().expect("health"), PostgresHealth::Healthy);
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop PostgreSQL");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn repeated_invalid_restarts_stop_at_budget() {
    let (fixture, mut manager) = initialized_manager("exhaust");
    manager.start().expect("start PostgreSQL");
    fs::OpenOptions::new()
        .append(true)
        .open(fixture.0.join("cluster/postgresql.conf"))
        .expect("open PostgreSQL config")
        .write_all(b"\nyichen_invalid_setting = true\n")
        .expect("append invalid setting");
    let process_id = manager.snapshot().operating_system_pid.expect("process ID");
    force_kill_process_tree(process_id);

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match manager.maintain().expect("maintain failed PostgreSQL") {
            PostgresMaintenanceOutcome::RestartExhausted => break,
            PostgresMaintenanceOutcome::RestartScheduled
            | PostgresMaintenanceOutcome::NoAction
            | PostgresMaintenanceOutcome::Restarted { .. } => {
                thread::sleep(Duration::from_millis(100));
            }
        }
        assert!(
            Instant::now() < deadline,
            "restart exhaustion deadline exceeded"
        );
    }
    assert_eq!(manager.snapshot().phase, ProcessPhase::RestartExhausted);
    assert_eq!(manager.snapshot().restart_attempts_in_window, 3);
    assert_eq!(manager.port(), None);
    let summary = manager.status_summary(None);
    assert_eq!(summary.state, RuntimeServiceState::RestartExhausted);
    assert!(summary.validate().is_ok());
}

fn force_kill_process_tree(process_id: u32) {
    let status = Command::new("taskkill")
        .args(["/PID", &process_id.to_string(), "/T", "/F"])
        .status()
        .expect("run taskkill fixture");
    assert!(status.success(), "taskkill fixture must succeed");
}
