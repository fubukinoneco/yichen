#![cfg(windows)]

#[path = "../src/channel_state.rs"]
mod channel_state;

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use channel_state::{ChannelGrants, ChannelOwner, ChannelStateCoordinator};
use serde_json::{Value, json};
use yichen_contracts::TraceContext;
use yichen_managed_sidecar::{
    ManagedSidecarConfig, ManagedSidecarErrorKind, ManagedSidecarManager, ManagedSidecarProfile,
    ManagedSidecarReadiness,
};
use yichen_runtime::{ExitCause, ProcessPhase, StopReason};

const FIXED_ROUTE: &str = "llm-workbench-browser-service";
const FIXED_OPERATION: &str = "llm.workbench.tool_packages.call";

fn pid_listed(pid: u32) -> bool {
    let tasklist = PathBuf::from(env::var_os("SystemRoot").expect("Windows system root"))
        .join("System32/tasklist.exe");
    let output = Command::new(tasklist)
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .expect("query fixture process table");
    assert!(
        output.status.success(),
        "fixture process table query failed"
    );
    let pid = pid.to_string();
    csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(output.stdout.as_slice())
        .byte_records()
        .any(|row| row.expect("parse fixture process table").get(1) == Some(pid.as_bytes()))
}

#[test]
#[ignore = "explicit isolated diagnostic; compile the synthetic protocol peer with rustc"]
fn workbench_timeout_diagnostic_observes_generation_rebind() {
    exercise_generation_rebind("request", false);
}

#[test]
#[ignore = "explicit isolated diagnostic; compile the synthetic protocol peer with rustc"]
fn workbench_timeout_diagnostic_observes_cancel_generation_rebind() {
    exercise_generation_rebind("cancel", true);
}

fn trace() -> TraceContext {
    TraceContext::root("1".repeat(32), "2".repeat(16)).expect("fixture trace")
}

fn fixture_read(
    manager: &mut ManagedSidecarManager,
    id: &str,
    operation: &str,
    payload: Value,
) -> Value {
    manager
        .execute_request_with_timeout(
            id.into(),
            operation.into(),
            trace(),
            payload,
            Duration::from_secs(2),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap_or_else(|error| panic!("{id}: {error:?}"))
}

fn register_fixed_route(manager: &mut ManagedSidecarManager) {
    let witness = manager.worker_generation_witness();
    manager
        .register_background_host_request_handler(FIXED_ROUTE, move |request| {
            if !witness.is_current() || request.operation != FIXED_OPERATION {
                return Err("fixture.invalid_fixed_route".into());
            }
            // Exercise the real route table and peer correlation, not the browser service.
            Ok(json!({"fixture_generation": witness.worker_generation().to_string()}))
        })
        .expect("register fixed route for the current worker only");
}

fn grants(catalog_revision: u64) -> ChannelGrants {
    ChannelGrants::from_owner(json!({
        "catalog_revision": catalog_revision, "channel_grants": {},
        "search_revision": 0, "search_grant": null,
    }))
    .expect("fixture owner grant projection")
}

fn verify_model_options(manager: &mut ManagedSidecarManager, catalog_revision: u64) {
    let models = fixture_read(
        manager,
        "read-model-options",
        "host.conversation.invoke",
        json!({"operation": "llm.interactive.model_options", "payload": {}}),
    );
    assert_eq!(
        models,
        json!({
            "fixture_catalog_revision": catalog_revision,
            "fixture_models": ["fixture-model"],
            "stalled_request": false,
        })
    );
}

fn exercise_generation_rebind(case: &str, cancel: bool) {
    let scratch = PathBuf::from(
        env::var_os("YICHEN_ARTIFACT_OUTPUT")
            .expect("run this diagnostic through tools/dev/workspace_artifacts.py run"),
    );
    let root = scratch.join(format!("workbench-timeout-diagnostic-{case}"));
    fs::create_dir(&root).expect("new isolated diagnostic directory");
    let runtime = root.join("runtime");
    let internal = runtime.join("_internal");
    fs::create_dir_all(&internal).expect("synthetic runtime layout");
    let executable = runtime.join("synthetic-sidecar.exe");
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
        "../../../crates/yichen-managed-sidecar/tests/fixtures/managed_sidecar_protocol_fixture.rs",
    );
    let status = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg("--edition=2021")
        .arg(fixture)
        .arg("-o")
        .arg(&executable)
        .status()
        .expect("compile existing synthetic protocol peer");
    assert!(
        status.success(),
        "synthetic protocol peer failed to compile"
    );

    let profile = ManagedSidecarProfile::new(
        "llm.workbench.fixture",
        "YICHEN_MANAGED_SIDECAR_FIXTURE_TOKEN",
        "fixture.sidecar.v1",
        "fixture.sidecar",
    )
    .expect("fixture profile");
    let config = ManagedSidecarConfig::new(profile, executable, internal, root.join("data"))
        .expect("isolated fixture config")
        .with_startup_option("--fixture-plan", "timeout-rebind")
        .expect("fixture supports priority channel state")
        .with_channel_state_control();
    let coordinator = ChannelStateCoordinator::new();
    let mut manager = ManagedSidecarManager::new(config).expect("fixture manager");
    manager.start().expect("start generation A");
    assert_eq!(manager.snapshot().phase, ProcessPhase::Running);
    let old_pid = manager
        .snapshot()
        .operating_system_pid
        .expect("generation A pid");
    assert!(
        pid_listed(old_pid),
        "generation A OS process before request"
    );
    let old_witness = manager.worker_generation_witness();
    let old_port = manager
        .channel_state_port()
        .expect("generation A channel port");
    let owner = ChannelOwner {
        person_id: "diagnostic-owner".into(),
        identity_epoch: 1,
        // The channel owner and the Workbench recipient advance independently.
        worker_generation: 7,
    };
    coordinator
        .bind_workbench(&owner.person_id, old_port.clone())
        .expect("bind generation A");
    coordinator
        .identity(Some(&owner.person_id), owner.identity_epoch)
        .expect("fixture identity");
    coordinator
        .begin_recovery(owner.clone())
        .expect("fixture owner generation");
    coordinator
        .shared_ready(&owner, grants(1))
        .expect("generation A owner ready");
    verify_model_options(&mut manager, 1);
    register_fixed_route(&mut manager);
    assert_eq!(
        fixture_read(
            &mut manager,
            "old-route",
            "fixture.fixed_route_probe",
            json!({})
        ),
        json!({"fixed_route_outcome": old_witness.worker_generation().to_string()}),
    );

    let cancelled = AtomicBool::new(false);
    let mut waiting = false;
    let mut cancel_seen = false;
    let (timeout, kind, diagnostic_code) = if cancel {
        (
            Duration::from_secs(5),
            ManagedSidecarErrorKind::RequestCancelled,
            "fixture.sidecar.cancel_response_timed_out",
        )
    } else {
        (
            Duration::from_millis(750),
            ManagedSidecarErrorKind::RequestTimedOut,
            "fixture.sidecar.request_timed_out",
        )
    };
    let error = manager
        .execute_request_with_timeout(
            "workbench-timeout-fixture".into(),
            "fixture.waiting".into(),
            trace(),
            json!({}),
            timeout,
            &cancelled,
            |event| {
                assert!(old_witness.is_current() && old_port.is_current());
                assert!(old_witness.ended_proof().is_none() && !old_port.isolation_complete());
                if event.payload["waiting"] == true {
                    waiting = true;
                    cancelled.store(cancel, Ordering::Release);
                }
                cancel_seen |= event.payload["cancel_seen"] == true;
            },
        )
        .expect_err("fixture never sends the terminal response");
    assert!(waiting, "the real child received the uncompleted request");
    assert_eq!(
        cancel_seen, cancel,
        "a cancel frame reached only the cancel fixture"
    );
    assert_eq!(error.kind(), kind);
    assert!(
        !pid_listed(old_pid),
        "generation A OS process must actually be gone"
    );
    let proof = old_witness
        .ended_proof()
        .expect("physical termination of generation A was confirmed");
    assert!(proof.matches(&old_witness));
    assert!(!old_witness.is_current() && !old_port.is_current() && old_port.isolation_complete());
    assert_eq!(manager.snapshot().phase, ProcessPhase::RestartBackoff);
    assert_eq!(manager.snapshot().restart_attempts_in_window, 1);
    let history = manager.failure_history();
    let failure = history.first().expect("managed failure observation");
    assert_eq!(failure.worker_generation, old_witness.worker_generation());
    assert_eq!(failure.cause, ExitCause::HealthFailed);
    assert_eq!(failure.diagnostic_code, diagnostic_code);
    assert!(failure.process_diagnostic.is_some());

    let deadline = Instant::now() + Duration::from_secs(8);
    while manager.snapshot().phase != ProcessPhase::Running {
        assert!(
            Instant::now() < deadline,
            "generation B did not reach Running"
        );
        manager.maintain().expect("supervisor maintenance");
        thread::sleep(Duration::from_millis(25));
    }
    let new_pid = manager
        .snapshot()
        .operating_system_pid
        .expect("generation B pid");
    assert!(pid_listed(new_pid), "generation B OS process");
    assert_eq!(manager.readiness(), ManagedSidecarReadiness::RuntimeReady);
    let new_witness = manager.worker_generation_witness();
    assert_eq!(
        new_witness.worker_generation(),
        old_witness.worker_generation() + 1
    );
    assert!(new_witness.is_current() && new_witness.ended_proof().is_none());
    assert!(!proof.matches(&new_witness));
    let new_port = manager
        .channel_state_port()
        .expect("generation B channel port");
    assert!(!old_port.matches(&new_port));
    coordinator
        .bind_workbench(&owner.person_id, new_port)
        .expect("bind generation B after confirmed isolation");
    verify_model_options(&mut manager, 1);
    let next_owner = ChannelOwner {
        worker_generation: owner.worker_generation + 1,
        ..owner.clone()
    };
    coordinator
        .begin_recovery(next_owner.clone())
        .expect("recover generation B owner");
    assert_eq!(
        coordinator.shared_ready(&owner, grants(1)),
        Err("channels.host_state_stale")
    );
    coordinator
        .shared_ready(&next_owner, grants(2))
        .expect("generation B owner ready");
    verify_model_options(&mut manager, 2);
    assert_eq!(
        fixture_read(
            &mut manager,
            "unbound-route",
            "fixture.fixed_route_probe",
            json!({})
        ),
        json!({"fixed_route_outcome": "sidecar.host_gateway_unavailable"}),
    );
    register_fixed_route(&mut manager);
    assert_eq!(
        fixture_read(
            &mut manager,
            "new-route",
            "fixture.fixed_route_probe",
            json!({})
        ),
        json!({"fixed_route_outcome": new_witness.worker_generation().to_string()}),
    );
    assert_eq!(
        fixture_read(
            &mut manager,
            "settings",
            "llm.control.snapshot",
            json!({"schema_version": "2.0", "operation": "llm.control.snapshot"})
        ),
        json!({"fixture_default_model": "fixture-model"}),
    );
    assert_eq!(
        fixture_read(
            &mut manager,
            "session",
            "host.conversation.invoke",
            json!({"operation": "conversation.framework.session.sidebar", "payload": {}})
        ),
        json!({"fixture_session": "fixture-existing-session"}),
    );
    println!(
        "{case}: generation {} (PID {old_pid}) exited; generation {} (PID {new_pid}) rebound and readied",
        old_witness.worker_generation(), new_witness.worker_generation()
    );
    manager
        .stop(StopReason::UserRequest)
        .expect("stop only the fixture process");
}
