use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use yichen_contracts::TraceContext;
use yichen_managed_sidecar::{
    MANAGED_SIDECAR_REQUEST_TIMEOUT, ManagedSidecarConfig, ManagedSidecarError,
    ManagedSidecarHealth, ManagedSidecarManager, ManagedSidecarProfile, ManagedSidecarStartOutcome,
    ManagedSidecarStopOutcome,
};
use yichen_runtime::StopReason;

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "yichen-workbench-managed-sidecar-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("create test root");
        Self(path.canonicalize().expect("canonical test root"))
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove test root");
    }
}

fn workbench_profile() -> ManagedSidecarProfile {
    ManagedSidecarProfile::new(
        "llm.workbench.sidecar",
        "YICHEN_LLM_WORKBENCH_SESSION_TOKEN",
        "yichen.llm-workbench-sidecar.v2",
        "llm.workbench",
    )
    .and_then(|profile| profile.with_legacy_startup_retry_limit(3))
    .and_then(|profile| profile.with_staged_runtime_startup(MANAGED_SIDECAR_REQUEST_TIMEOUT))
    .expect("workbench profile")
}

fn execute(
    manager: &mut ManagedSidecarManager,
    request_id: &str,
    operation: &str,
    payload: serde_json::Value,
) -> Result<serde_json::Value, ManagedSidecarError> {
    manager.execute_request(
        request_id.to_owned(),
        operation.to_owned(),
        TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef").expect("trace"),
        payload,
        &AtomicBool::new(false),
        |_| {},
    )
}

#[test]
#[ignore = "requires a packaged llm-workbench-sidecar bundle"]
fn rust_manager_starts_packaged_v2_workbench_and_calls_standard_ports() {
    let bundle = std::env::var_os("YICHEN_TEST_LLM_WORKBENCH_BUNDLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../build/runtime/llm-workbench-sidecar")
        })
        .canonicalize()
        .expect("packaged workbench bundle");
    let root = TestRoot::new();
    let data = root.0.join("workbench-data");
    let config = ManagedSidecarConfig::new(
        workbench_profile(),
        bundle.join("llm-workbench-sidecar.exe"),
        bundle.join("_internal"),
        &data,
    )
    .and_then(|config| {
        config
            .with_channel_state_control()
            .with_startup_option("--channel-config-root", &root.0.join("config/llm_core"))
    })
    .and_then(|config| {
        config.with_startup_option(
            "--search-channel-config",
            &root
                .0
                .join("runtime_state/beichen_hub/search_channels.json"),
        )
    })
    .and_then(|config| {
        config.with_startup_option(
            "--channel-permit-root",
            &root.0.join("system/beichen-channel-permits/test"),
        )
    })
    .expect("packaged config");
    let mut manager = ManagedSidecarManager::new(config).expect("manager");

    assert!(matches!(
        manager.start().expect("start workbench"),
        ManagedSidecarStartOutcome::CoreStarted | ManagedSidecarStartOutcome::Started
    ));
    let deadline = Instant::now() + MANAGED_SIDECAR_REQUEST_TIMEOUT;
    loop {
        match manager.health().expect("workbench health") {
            ManagedSidecarHealth::Healthy => break,
            ManagedSidecarHealth::CoreHealthy if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(250));
            }
            health => panic!("workbench did not become ready: {health:?}"),
        }
    }
    manager
        .channel_state_port()
        .expect("ready channel recipient")
        .publish(
            json!({"state_revision": 1, "status": "unavailable", "catalog_revision": null,
            "channel_grants": {}, "search_revision": null, "search_grant": null}),
            Duration::from_secs(10),
        )
        .expect("publish pristine host channel state");

    let control = execute(
        &mut manager,
        "workbench-v2-control",
        "llm.control.snapshot",
        json!({
            "schema_version": "2.0",
            "operation": "llm.control.snapshot"
        }),
    )
    .expect("workbench control snapshot");
    assert_eq!(control["operation"], "llm.control.snapshot.result");
    assert_eq!(control["model_options"]["options"], json!([]));

    let tasks = execute(
        &mut manager,
        "workbench-v2-task",
        "llm.task.list",
        json!({
            "schema_version": "2.0",
            "operation": "llm.task.list"
        }),
    );
    // A clean profile serves settings and OCR, but has no configured chat Task kernel.
    let dormant = Some("llm.workbench.runtime_not_started");
    assert_eq!(tasks.unwrap_err().failure_code(), dormant);

    let observation = execute(
        &mut manager,
        "workbench-v2-observation-list",
        "llm.observation.task.list",
        json!({
            "schema_version": "2.0",
            "operation": "llm.observation.task.list",
            "lifecycle_states": ["active", "terminal"],
            "limit": 50
        }),
    );
    assert_eq!(observation.unwrap_err().failure_code(), dormant);

    let unknown_observation = execute(
        &mut manager,
        "workbench-v2-observation-get",
        "llm.observation.task.get",
        json!({
            "schema_version": "2.0",
            "operation": "llm.observation.task.get",
            "execution_ref": format!("task:{}", "0".repeat(64))
        }),
    );
    assert_eq!(unknown_observation.unwrap_err().failure_code(), dormant);

    let reports = execute(
        &mut manager,
        "workbench-v2-terminal-pull",
        "llm.task.terminal_report.pull",
        json!({
            "schema_version": "2.0",
            "operation": "llm.task.terminal-report.pull",
            "limit": 1
        }),
    );
    assert_eq!(reports.unwrap_err().failure_code(), dormant);

    let unknown_ack = execute(
        &mut manager,
        "workbench-v2-terminal-ack",
        "llm.task.terminal_report.ack",
        json!({
            "schema_version": "2.0",
            "operation": "llm.task.terminal-report.ack",
            "caller_idempotency_key": "packaged-no-report-ack",
            "report_ref": format!("terminal-report:{}", "0".repeat(64)),
            "disposition": "accepted"
        }),
    );
    assert_eq!(unknown_ack.unwrap_err().failure_code(), dormant);

    let ocr = execute(
        &mut manager,
        "workbench-v2-ocr",
        "llm.ocr.catalog",
        json!({}),
    )
    .expect("workbench OCR catalog");
    assert_eq!(ocr["protocol"], "yichen.llm-workbench.ocr.v1");
    assert_eq!(ocr["models"].as_array().map(Vec::len), Some(2));

    assert_eq!(
        manager
            .stop(StopReason::UserRequest)
            .expect("stop workbench"),
        ManagedSidecarStopOutcome::Stopped
    );
}
