use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use serde_json::json;
use yichen_contracts::TraceContext;
use yichen_managed_sidecar::{
    ManagedSidecarConfig, ManagedSidecarHealth, ManagedSidecarManager, ManagedSidecarProfile,
    ManagedSidecarStartOutcome, ManagedSidecarStopOutcome,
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
    .and_then(|profile| profile.with_legacy_authentication_timeout(Duration::from_secs(60)))
    .and_then(|profile| profile.with_legacy_startup_retry_limit(3))
    .expect("workbench profile")
}

fn execute(
    manager: &mut ManagedSidecarManager,
    request_id: &str,
    operation: &str,
    payload: serde_json::Value,
) -> serde_json::Value {
    manager
        .execute_request(
            request_id.to_owned(),
            operation.to_owned(),
            TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace"),
            payload,
            &AtomicBool::new(false),
            |_| {},
        )
        .expect("workbench request")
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
    .expect("packaged config");
    let mut manager = ManagedSidecarManager::new(config).expect("manager");

    assert_eq!(
        manager.start().expect("start workbench"),
        ManagedSidecarStartOutcome::Started
    );
    assert_eq!(
        manager.health().expect("workbench health"),
        ManagedSidecarHealth::Healthy
    );

    let control = execute(
        &mut manager,
        "workbench-v2-control",
        "llm.control.snapshot",
        json!({
            "schema_version": "2.0",
            "operation": "llm.control.snapshot"
        }),
    );
    assert_eq!(control["operation"], "llm.control.snapshot.result");

    let tasks = execute(
        &mut manager,
        "workbench-v2-task",
        "llm.task.list",
        json!({
            "schema_version": "2.0",
            "operation": "llm.task.list"
        }),
    );
    assert_eq!(tasks["operation"], "llm.task.list.result");
    assert_eq!(tasks["tasks"], json!([]));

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
    assert_eq!(
        observation["operation"],
        "llm.control.observation.task.list.result"
    );
    assert_eq!(observation["tasks"], json!([]));
    assert!(observation["next_cursor"].is_null());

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
    assert_eq!(
        unknown_observation["operation"],
        "llm.control.observation.task.get.result"
    );
    assert_eq!(unknown_observation["disposition"], "not_found");
    assert!(unknown_observation["task"].is_null());
    assert!(unknown_observation["observation"].is_null());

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
    assert_eq!(reports["operation"], "llm.task.terminal-report.pull.result");
    assert_eq!(reports["reports"], json!([]));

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
    assert_eq!(
        unknown_ack["operation"],
        "llm.task.terminal-report.ack.result"
    );
    assert_eq!(unknown_ack["acknowledged"], false);
    assert_eq!(unknown_ack["error"]["code"], "terminal_report_not_found");

    let ocr = execute(
        &mut manager,
        "workbench-v2-ocr",
        "llm.ocr.catalog",
        json!({}),
    );
    assert_eq!(ocr["protocol"], "yichen.llm-workbench.ocr.v1");
    assert_eq!(ocr["models"].as_array().map(Vec::len), Some(2));

    assert_eq!(
        manager
            .stop(StopReason::UserRequest)
            .expect("stop workbench"),
        ManagedSidecarStopOutcome::Stopped
    );
}
