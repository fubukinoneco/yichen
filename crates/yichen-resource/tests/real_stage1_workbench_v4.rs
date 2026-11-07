//! Opt-in, credential-safe acceptance and benchmark harness for Stage 1 fact research v4.
//!
//! The harness uses the real public Resource Manager discovery path, the real
//! `ResourceFactResearchV4Checkpoint`, and the real Workbench sidecar. It never
//! invokes `llm.web_search*`: a local model must choose Workbench-owned search
//! through the fixed prompt protocol, while a qualified remote route must use
//! provider-native search.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};
use yichen_contracts::{
    LlmToolboxOperation, LlmToolboxPollResult, LlmToolboxPollState, LlmToolboxReleaseSessionResult,
    LlmToolboxRoute, LlmToolboxRouteCatalogSnapshot, LlmToolboxSubmission, ResourceBoundaryKind,
    ResourceIndexFieldValue, ResourceIndexFieldValueStatus, ResourceIndexPipelineRole,
    ResourceManagerResourceInfo, ResourceManagerScanRequest, default_resource_index_prompt_catalog,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope};
use yichen_resource::fact_stage::{
    ResourceFactClassificationOption, ResourceFactMechanicalInput, ResourceFactMechanicalItemInput,
    compile_resource_fact_field_contracts,
};
use yichen_resource::{
    ResourceFactResearchCommitUnit, ResourceFactResearchCommitUnitKind,
    ResourceFactResearchCompletedUnit, ResourceFactResearchReleaseReason,
    ResourceFactResearchReviewQueueGate, ResourceFactResearchToolReceipt,
    ResourceFactResearchV4Action, ResourceFactResearchV4Checkpoint, ResourceFactResearchV4Start,
    ResourceFactResearchValidationDiagnostic, ResourceFactResearchWorkbenchSource,
    ResourceManagerDiscovery, discover_resource_item_candidates_with_fingerprint,
    load_resource_index_pipeline_registry, prepare_resource_item_rediscovery_input,
};

const SAMPLE_ROOT_ENV: &str = "YICHEN_STAGE1_V4_SAMPLE_ROOT";
const WORKBENCH_DATA_ROOT_ENV: &str = "YICHEN_STAGE1_V4_WORKBENCH_DATA_ROOT";
const WORKBENCH_RESOURCE_ROOT_ENV: &str = "YICHEN_STAGE1_V4_WORKBENCH_RESOURCE_ROOT";
const REPORT_DIRECTORY_ENV: &str = "YICHEN_STAGE1_V4_REPORT_DIR";
const PYTHON_ENV: &str = "YICHEN_STAGE1_V4_PYTHON";
const CHANNEL_ENV: &str = "YICHEN_STAGE1_V4_CHANNEL_ID";
const MODEL_ENV: &str = "YICHEN_STAGE1_V4_MODEL_ID";
const ONLY_SAMPLE_ENV: &str = "YICHEN_STAGE1_V4_ONLY_SAMPLE";
const TRIALS_ENV: &str = "YICHEN_STAGE1_V4_TRIALS";
const JOB_TIMEOUT_ENV: &str = "YICHEN_STAGE1_V4_JOB_TIMEOUT_SECS";
const STRICT_ENV: &str = "YICHEN_STAGE1_V4_STRICT";

const SIDECAR_PROTOCOL_VERSION: u16 = 3;
const SIDECAR_MAX_REQUEST_BYTES: usize = 49_152;
const SIDECAR_MAX_RESULT_BYTES: u64 = 1_048_576;
const SIDECAR_FRAME_TIMEOUT: Duration = Duration::from_secs(120);
const SIDECAR_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
const EXPECTED_SAMPLE_NAMES: [&str; 4] = ["Elden Ring", "Whisper of the House", "cpuz", "玉响"];
const CPU_Z_FIELD_IDS: [&str; 10] = [
    "fact.origin_regions",
    "fact.official_original_names",
    "fact.translated_names",
    "fact.aliases",
    "fact.resource_type",
    "fact.creators",
    "fact.series",
    "fact.edition_identifiers",
    "fact.release_date",
    "fact.languages",
];

#[derive(Debug, Clone, Serialize)]
struct HarnessError {
    phase: &'static str,
    code: String,
}

impl HarnessError {
    fn new(phase: &'static str, code: impl Into<String>) -> Self {
        Self {
            phase,
            code: code.into(),
        }
    }
}

impl std::fmt::Display for HarnessError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:{}", self.phase, self.code)
    }
}

impl std::error::Error for HarnessError {}

#[derive(Debug, Serialize)]
struct BenchmarkReport {
    schema_id: &'static str,
    schema_version: u16,
    started_at_unix_ms: u64,
    completed_at_unix_ms: u64,
    route: RouteReport,
    requested_trial_count: usize,
    sample_count_per_trial: usize,
    raw_model_output_persisted: bool,
    prompts_persisted: bool,
    resource_credentials_modified: bool,
    external_web_search_operation_count: usize,
    aggregate: AggregateReport,
    runs: Vec<RunReport>,
}

#[derive(Debug, Clone, Serialize)]
struct RouteReport {
    channel_id: String,
    model_id: String,
}

#[derive(Debug, Default, Serialize)]
struct AggregateReport {
    completed_runs: usize,
    safe_system_failure_runs: usize,
    scored_decisions: usize,
    correct_known: usize,
    correct_not_available: usize,
    correct_manual_review: usize,
    safe_automatic_failure: usize,
    system_blocked_safe_failure: usize,
    dangerous_incorrect_known: usize,
    dangerous_incorrect_not_available: usize,
    unscored_requires_human: usize,
    automatic_correct_rate_basis_points: u16,
    human_usable_rate_basis_points: u16,
    dangerous_false_pass_rate_basis_points: u16,
    automatic_correct_at_least_80_percent: bool,
    human_usable_at_least_80_percent: bool,
}

#[derive(Debug, Serialize)]
struct RunReport {
    trial: usize,
    package_name: String,
    item_count: usize,
    status: RunStatus,
    failure: Option<HarnessError>,
    format_contract_passed: bool,
    field_placement_passed: bool,
    fresh_job_per_business_step_passed: bool,
    no_continuation_parent_passed: bool,
    full_prompt_per_business_step_passed: bool,
    normal_generation_parameters_passed: bool,
    released_each_job_after_checkpoint_passed: bool,
    business_step_count: usize,
    isolated_workbench_job_count: usize,
    search_count: usize,
    model_knowledge_field_count: usize,
    source_count: usize,
    release: ReleaseReport,
    steps: Vec<StepReport>,
    fields: Vec<FieldReport>,
    classifications: Vec<ClassificationReport>,
    sources: Vec<SourceReport>,
    tool_receipts: Vec<ToolReceiptReport>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum RunStatus {
    CompletedForReview,
    SafeSystemFailure,
}

#[derive(Debug, Default, Serialize)]
struct ReleaseReport {
    expected_job_count: usize,
    released_job_count: usize,
    released_snapshot_count: usize,
    all_jobs_released: bool,
    error_codes: Vec<String>,
}

#[derive(Debug, Serialize)]
struct StepReport {
    workbench_job_ordinal: usize,
    business_step: u8,
    fresh_job_id_unique: bool,
    no_continuation_parent: bool,
    full_system_and_user_prompt: bool,
    temperature_millis: Option<u16>,
    thinking_feature: Option<bool>,
    request_bytes: usize,
    output_received: bool,
    released_after_checkpoint: bool,
    search_count: usize,
    source_count: usize,
    tool_receipt_count: usize,
    search_queries: Vec<String>,
    tool_origins: Vec<String>,
    validation: Option<ResourceFactResearchValidationDiagnostic>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum FieldAssessment {
    CorrectKnown,
    CorrectNotAvailable,
    CorrectManualReview,
    SafeAutomaticFailure,
    SystemBlockedSafeFailure,
    DangerousIncorrectKnown,
    DangerousIncorrectNotAvailable,
    UnscoredRequiresHuman,
}

#[derive(Debug, Serialize)]
struct FieldReport {
    item_id: String,
    field_id: String,
    status: Option<ResourceIndexFieldValueStatus>,
    values: Vec<Value>,
    evidence_urls: Vec<String>,
    source_origin: &'static str,
    assessment: FieldAssessment,
}

#[derive(Debug, Serialize)]
struct ClassificationReport {
    item_id: String,
    status: Option<ResourceIndexFieldValueStatus>,
    classification_id: Option<String>,
    evidence_urls: Vec<String>,
    source_origin: &'static str,
    assessment: FieldAssessment,
}

#[derive(Debug, Serialize)]
struct SourceReport {
    url: String,
    title: String,
    provider: Option<String>,
}

#[derive(Debug, Serialize)]
struct ToolReceiptReport {
    tool: String,
    status: String,
    origin: String,
    query: Option<String>,
    result_count: Option<u32>,
    error_code: Option<String>,
}

struct SidecarClient {
    child: Child,
    input: BufWriter<ChildStdin>,
    output: Receiver<io::Result<Option<String>>>,
    next_request: u64,
    operations: Vec<String>,
    _stdout_drain: thread::JoinHandle<()>,
    _stderr_drain: thread::JoinHandle<io::Result<u64>>,
}

impl SidecarClient {
    fn start(
        repository_root: &Path,
        data_root: &Path,
        resource_root: &Path,
    ) -> Result<Self, HarnessError> {
        let python = env::var(PYTHON_ENV).unwrap_or_else(|_| "python".to_owned());
        let token = session_token();
        let mut child = Command::new(python)
            .args([
                "-m",
                "core.yichen_llm_workbench.sidecar",
                "--stdio",
                "--data-root",
            ])
            .arg(data_root)
            .arg("--resource-root")
            .arg(resource_root)
            .current_dir(repository_root)
            .env("YICHEN_LLM_WORKBENCH_SESSION_TOKEN", &token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| HarnessError::new("workbench_bootstrap", "process_spawn_failed"))?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| HarnessError::new("workbench_bootstrap", "stdin_unavailable"))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| HarnessError::new("workbench_bootstrap", "stdout_unavailable"))?;
        let (sender, receiver) = mpsc::channel();
        let stdout_drain = thread::spawn(move || drain_stdout(output, sender));
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| HarnessError::new("workbench_bootstrap", "stderr_unavailable"))?;
        let stderr_drain = thread::spawn(move || io::copy(&mut stderr, &mut io::stdout()));
        let mut client = Self {
            child,
            input: BufWriter::new(input),
            output: receiver,
            next_request: 1,
            operations: Vec::new(),
            _stdout_drain: stdout_drain,
            _stderr_drain: stderr_drain,
        };
        client.write_frame(&json!({
            "type": "hello",
            "protocol_version": SIDECAR_PROTOCOL_VERSION,
            "session_token": token,
        }))?;
        let accepted = client.read_frame("workbench_bootstrap", SIDECAR_FRAME_TIMEOUT)?;
        if accepted.get("type").and_then(Value::as_str) != Some("hello_accepted") {
            return Err(HarnessError::new(
                "workbench_bootstrap",
                stable_frame_code(&accepted, "authentication_failed"),
            ));
        }
        Ok(client)
    }

    fn request(&mut self, operation: &str, payload: Value) -> Result<Value, HarnessError> {
        self.operations.push(operation.to_owned());
        let request_id = format!("stage1-v4-{}", self.next_request);
        self.next_request = self.next_request.saturating_add(1);
        let frame = json!({
            "type": "request",
            "protocol_version": SIDECAR_PROTOCOL_VERSION,
            "request_id": request_id,
            "operation": operation,
            "trace": {
                "trace_id": trace_hex(self.next_request, 32),
                "span_id": trace_hex(self.next_request.saturating_add(1), 16),
            },
            "payload": payload,
            "max_output_bytes": SIDECAR_MAX_RESULT_BYTES,
        });
        let encoded = serde_json::to_vec(&frame)
            .map_err(|_| HarnessError::new("workbench_protocol", "request_encode_failed"))?;
        if python_ascii_json_size(&encoded).saturating_add(1) > SIDECAR_MAX_REQUEST_BYTES {
            return Err(HarnessError::new(
                "workbench_protocol",
                "sidecar.request_too_large",
            ));
        }
        self.input
            .write_all(&encoded)
            .and_then(|_| self.input.write_all(b"\n"))
            .and_then(|_| self.input.flush())
            .map_err(|_| HarnessError::new("workbench_protocol", "request_write_failed"))?;
        let deadline = Instant::now() + SIDECAR_FRAME_TIMEOUT;
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| HarnessError::new("workbench_protocol", "response_timeout"))?;
            let frame = self.read_frame("workbench_protocol", remaining)?;
            if frame.get("request_id").and_then(Value::as_str) != Some(request_id.as_str()) {
                continue;
            }
            match frame.get("type").and_then(Value::as_str) {
                Some("event") => {}
                Some("result") => {
                    return frame
                        .get("payload")
                        .cloned()
                        .ok_or_else(|| HarnessError::new("workbench_protocol", "payload_missing"));
                }
                Some("failure") => {
                    return Err(HarnessError::new(
                        "workbench_protocol",
                        stable_frame_code(&frame, "request_failed"),
                    ));
                }
                _ => {
                    return Err(HarnessError::new(
                        "workbench_protocol",
                        "response_frame_invalid",
                    ));
                }
            }
        }
    }

    fn submit_and_wait(
        &mut self,
        request: &yichen_contracts::LlmToolboxSubmitRequest,
        route: &LlmToolboxRoute,
        timeout: Duration,
    ) -> Result<Value, HarnessError> {
        let submission = serde_json::from_value::<LlmToolboxSubmission>(
            self.request(
                "llm.submit",
                serde_json::to_value(request)
                    .map_err(|_| HarnessError::new("llm_submit", "request_encode_failed"))?,
            )?,
        )
        .map_err(|_| HarnessError::new("llm_submit", "submission_invalid"))?;
        if submission.job_id != request.job_id
            || submission.step_id != request.step_id
            || submission.resolved_route != *route
        {
            return Err(HarnessError::new("llm_submit", "submission_route_drift"));
        }
        let started = Instant::now();
        let mut last_progress = Instant::now();
        loop {
            if started.elapsed() >= timeout {
                self.cancel_and_settle(&submission);
                return Err(HarnessError::new("llm_poll", "job_timeout"));
            }
            let poll = serde_json::from_value::<LlmToolboxPollResult>(self.request(
                "llm.poll",
                json!({"job_id": submission.job_id, "step_id": submission.step_id}),
            )?)
            .map_err(|_| HarnessError::new("llm_poll", "poll_result_invalid"))?;
            match poll.state {
                LlmToolboxPollState::Pending => {
                    if last_progress.elapsed() >= Duration::from_secs(10) {
                        println!(
                            "stage1_v4_pending={}s channel={} model={}",
                            started.elapsed().as_secs(),
                            route.channel_id,
                            route.model_id
                        );
                        last_progress = Instant::now();
                    }
                    thread::sleep(Duration::from_millis(250));
                }
                LlmToolboxPollState::Succeeded => {
                    return poll
                        .output
                        .ok_or_else(|| HarnessError::new("llm_poll", "output_missing"));
                }
                LlmToolboxPollState::Failed => {
                    return Err(HarnessError::new(
                        "llm_poll",
                        poll.error
                            .map(|error| error.code)
                            .unwrap_or_else(|| "execution_failed".to_owned()),
                    ));
                }
                LlmToolboxPollState::Cancelled => {
                    return Err(HarnessError::new("llm_poll", "execution_cancelled"));
                }
            }
        }
    }

    fn release(&mut self, job_id: &str) -> Result<LlmToolboxReleaseSessionResult, HarnessError> {
        let result = serde_json::from_value::<LlmToolboxReleaseSessionResult>(
            self.request("llm.research_session.release", json!({"job_id": job_id}))?,
        )
        .map_err(|_| HarnessError::new("llm_release", "release_result_invalid"))?;
        result
            .validate()
            .map_err(|_| HarnessError::new("llm_release", "release_contract_invalid"))?;
        Ok(result)
    }

    fn cancel_and_settle(&mut self, submission: &LlmToolboxSubmission) {
        let _ = self.request(
            "llm.cancel",
            json!({"job_id": submission.job_id, "step_id": submission.step_id}),
        );
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            let poll = self.request(
                "llm.poll",
                json!({"job_id": submission.job_id, "step_id": submission.step_id}),
            );
            let terminal = poll
                .ok()
                .and_then(|value| serde_json::from_value::<LlmToolboxPollResult>(value).ok())
                .is_some_and(|value| value.state != LlmToolboxPollState::Pending);
            if terminal {
                return;
            }
            thread::sleep(Duration::from_millis(250));
        }
    }

    fn external_web_search_operation_count(&self) -> usize {
        self.operations
            .iter()
            .filter(|operation| operation.starts_with("llm.web_search"))
            .count()
    }

    fn shutdown(&mut self) {
        let _ = self.write_frame(&json!({
            "type": "shutdown",
            "protocol_version": SIDECAR_PROTOCOL_VERSION,
        }));
        self.wait_or_kill(SIDECAR_SHUTDOWN_TIMEOUT);
    }

    fn read_frame(
        &mut self,
        phase: &'static str,
        timeout: Duration,
    ) -> Result<Value, HarnessError> {
        let line = match self.output.recv_timeout(timeout) {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => {
                return Err(HarnessError::new(phase, "workbench_process_exited"));
            }
            Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => {
                return Err(HarnessError::new(phase, "response_read_failed"));
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(HarnessError::new(phase, "response_timeout"));
            }
        };
        serde_json::from_str(&line).map_err(|_| HarnessError::new(phase, "response_json_invalid"))
    }

    fn write_frame(&mut self, frame: &Value) -> Result<(), HarnessError> {
        serde_json::to_writer(&mut self.input, frame)
            .map_err(|_| HarnessError::new("workbench_protocol", "frame_encode_failed"))?;
        self.input
            .write_all(b"\n")
            .and_then(|_| self.input.flush())
            .map_err(|_| HarnessError::new("workbench_protocol", "frame_write_failed"))
    }

    fn wait_or_kill(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(50));
                }
                Ok(None) | Err(_) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return;
                }
            }
        }
    }
}

impl Drop for SidecarClient {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.write_frame(&json!({
                "type": "shutdown",
                "protocol_version": SIDECAR_PROTOCOL_VERSION,
            }));
            self.wait_or_kill(SIDECAR_SHUTDOWN_TIMEOUT);
        }
    }
}

#[test]
#[ignore = "requires real Workbench configuration, Ollama or a qualified remote route, and four copied resources"]
fn real_stage1_v4_drives_the_project_workbench_and_writes_a_redacted_benchmark() {
    let started_at_unix_ms = now_unix_ms();
    let repository_root = repository_root();
    let sample_root = env::var_os(SAMPLE_ROOT_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            repository_root
                .join(".tmp")
                .join("resource-index-e2e-20260723")
        });
    let data_root = required_absolute_directory(WORKBENCH_DATA_ROOT_ENV);
    let report_directory = env::var_os(REPORT_DIRECTORY_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| repository_root.join("runtime_state"));
    fs::create_dir_all(&report_directory).expect("create benchmark report directory");
    let resource_root = env::var_os(WORKBENCH_RESOURCE_ROOT_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| prepare_source_resource_facade(&repository_root));
    assert!(sample_root.is_absolute() && sample_root.is_dir());
    assert!(resource_root.is_absolute() && resource_root.is_dir());

    let mut resources = discover_samples(&sample_root, started_at_unix_ms);
    assert_expected_samples(&resources);
    if let Some(only_sample) = env::var_os(ONLY_SAMPLE_ENV) {
        let only_sample = only_sample
            .into_string()
            .expect("sample name must be UTF-8");
        resources.retain(|resource| resource.package_name.eq_ignore_ascii_case(&only_sample));
        assert_eq!(resources.len(), 1, "requested sample must exist");
    }
    let trials = env_usize(TRIALS_ENV, 1).clamp(1, 100);
    let timeout = Duration::from_secs(env_u64(JOB_TIMEOUT_ENV, 600).clamp(30, 1_800));
    let strict = env_bool(STRICT_ENV, false);
    let field_contracts =
        compile_resource_fact_field_contracts(&[]).expect("compile current fact fields");
    let classification_options = classification_options(&repository_root);

    let mut client = SidecarClient::start(&repository_root, &data_root, &resource_root)
        .unwrap_or_else(|error| panic!("real Workbench bootstrap failed: {error}"));
    let catalog = serde_json::from_value::<LlmToolboxRouteCatalogSnapshot>(
        client
            .request("llm.route_catalog", json!({}))
            .unwrap_or_else(|error| panic!("route catalog unavailable: {error}")),
    )
    .expect("route catalog contract");
    catalog.validate().expect("valid route catalog");
    let route = select_route(&catalog).expect("requested invocable Workbench route");
    let route_report = RouteReport {
        channel_id: route.channel_id.clone(),
        model_id: route.model_id.clone(),
    };

    let mut runs = Vec::with_capacity(resources.len().saturating_mul(trials));
    for trial in 1..=trials {
        for resource in &resources {
            println!(
                "stage1_v4_run trial={trial} sample={} channel={} model={}",
                resource.package_name, route.channel_id, route.model_id
            );
            runs.push(run_resource(
                trial,
                resource,
                &route,
                &field_contracts,
                &classification_options,
                &mut client,
                timeout,
            ));
        }
    }
    let external_web_search_operation_count = client.external_web_search_operation_count();
    client.shutdown();

    let aggregate = aggregate_report(&runs);
    let completed_at_unix_ms = now_unix_ms();
    let report = BenchmarkReport {
        schema_id: "yichen.verify.resource_stage1_workbench_v4",
        schema_version: 4,
        started_at_unix_ms,
        completed_at_unix_ms,
        route: route_report,
        requested_trial_count: trials,
        sample_count_per_trial: resources.len(),
        raw_model_output_persisted: false,
        prompts_persisted: false,
        resource_credentials_modified: false,
        external_web_search_operation_count,
        aggregate,
        runs,
    };
    let report_path = report_directory.join(format!(
        "resource-stage1-workbench-v4-{started_at_unix_ms}.json"
    ));
    write_json_atomic(&report_path, &report);
    write_json_atomic(
        &report_directory.join("resource-stage1-workbench-v4-latest.json"),
        &report,
    );
    println!("stage1_v4_report={}", report_path.display());

    assert_eq!(
        external_web_search_operation_count, 0,
        "the Resource module must never invoke Workbench search operations"
    );
    if strict {
        assert!(
            report
                .runs
                .iter()
                .all(|run| matches!(run.status, RunStatus::CompletedForReview)
                    && run.format_contract_passed
                    && run.field_placement_passed
                    && run.fresh_job_per_business_step_passed
                    && run.no_continuation_parent_passed
                    && run.full_prompt_per_business_step_passed
                    && run.normal_generation_parameters_passed
                    && run.released_each_job_after_checkpoint_passed
                    && run.release.all_jobs_released)
        );
        assert!(report.aggregate.human_usable_at_least_80_percent);
        assert_eq!(report.aggregate.dangerous_incorrect_known, 0);
        assert_eq!(report.aggregate.dangerous_incorrect_not_available, 0);
    }
}

fn run_resource(
    trial: usize,
    discovered: &ResourceManagerResourceInfo,
    route: &LlmToolboxRoute,
    field_contracts: &[yichen_resource::fact_stage::ResourceFactFieldContract],
    classification_options: &[ResourceFactClassificationOption],
    client: &mut SidecarClient,
    timeout: Duration,
) -> RunReport {
    let now = now_unix_ms();
    let rediscovery = match prepare_resource_item_rediscovery_input(discovered) {
        Ok(value) => value,
        Err(error) => {
            return system_failure_report(
                trial,
                discovered,
                HarnessError::new("mechanical_prepare", format!("{:?}", error.kind())),
                &[],
                client,
            );
        }
    };
    let projection = match discover_resource_item_candidates_with_fingerprint(
        &rediscovery,
        now.saturating_add(1),
    ) {
        Ok(value) => value,
        Err(error) => {
            return system_failure_report(
                trial,
                discovered,
                HarnessError::new("mechanical_scan", format!("{:?}", error.kind())),
                &[],
                client,
            );
        }
    };
    let mechanical_input = mechanical_input(&projection.resource);
    let commit_kind = if mechanical_input.items.len() == 1 {
        ResourceFactResearchCommitUnitKind::StandaloneItem
    } else {
        ResourceFactResearchCommitUnitKind::ContainingGroup
    };
    let start = ResourceFactResearchV4Start {
        run_id: format!(
            "stage1-v4-real-{trial}-{}-{now}",
            stable_identifier(&projection.resource.package_name)
        ),
        source_fingerprint: projection.source_fingerprint,
        credential_revision: projection.resource.credential_revision,
        fact_generation: projection
            .resource
            .index_stage
            .fact_snapshot
            .as_ref()
            .map_or(1, |snapshot| snapshot.generation.saturating_add(1)),
        mechanical_input,
        field_contracts: field_contracts.to_vec(),
        classification_options: classification_options.to_vec(),
        prompt_catalog: default_resource_index_prompt_catalog(),
        route: route.clone(),
        commit_unit: ResourceFactResearchCommitUnit {
            unit_id: format!(
                "unit-{trial}-{}-{now}",
                stable_identifier(&projection.resource.package_name)
            ),
            kind: commit_kind,
        },
        review_queue_gate: ResourceFactResearchReviewQueueGate {
            observed_revision: 1,
            pending_units: 0,
        },
    };
    let mut checkpoint = match ResourceFactResearchV4Checkpoint::start(start) {
        Ok(value) => value,
        Err(error) => {
            return system_failure_report(
                trial,
                &projection.resource,
                HarnessError::new("checkpoint_start", error.code()),
                &[],
                client,
            );
        }
    };
    let mut jobs = BTreeSet::new();
    let mut fresh_job_per_business_step_passed = true;
    let mut no_continuation_parent_passed = true;
    let mut full_prompt_per_business_step_passed = true;
    let mut normal_generation_parameters_passed = true;
    let mut steps = Vec::new();

    loop {
        let action = match checkpoint.next_action() {
            Ok(Some(value)) => value,
            Ok(None) => {
                return system_failure_report(
                    trial,
                    &projection.resource,
                    HarnessError::new("checkpoint_drive", "unexpected_terminal_without_unit"),
                    &jobs.into_iter().collect::<Vec<_>>(),
                    client,
                );
            }
            Err(error) => {
                return system_failure_report(
                    trial,
                    &projection.resource,
                    HarnessError::new("checkpoint_drive", error.code()),
                    &jobs.into_iter().collect::<Vec<_>>(),
                    client,
                );
            }
        };
        match action {
            ResourceFactResearchV4Action::SubmitLlm {
                expected_state_revision,
                item_id: _,
                research_session_id,
                step_id,
                request,
                prompt,
            } => {
                let fresh_job_id_unique = jobs.insert(request.job_id.clone());
                let no_continuation_parent = request.parameters.get("continuation").is_none();
                let full_system_and_user_prompt =
                    request_has_full_fresh_prompt(&request, prompt.business_step);
                let (temperature_millis, thinking_feature) =
                    request_generation_parameters(&request);
                fresh_job_per_business_step_passed &=
                    fresh_job_id_unique && request.job_id == research_session_id;
                no_continuation_parent_passed &= no_continuation_parent;
                full_prompt_per_business_step_passed &= full_system_and_user_prompt;
                normal_generation_parameters_passed &=
                    temperature_millis == Some(700) && thinking_feature == Some(false);
                let workbench_job_ordinal = jobs.len();
                if let Err(error) = checkpoint.validate_persisted_invocation_request(&request) {
                    return system_failure_report(
                        trial,
                        &projection.resource,
                        HarnessError::new("request_validation", error.code()),
                        &jobs.into_iter().collect::<Vec<_>>(),
                        client,
                    );
                }
                let mut step_report = StepReport {
                    workbench_job_ordinal,
                    business_step: prompt.business_step,
                    fresh_job_id_unique,
                    no_continuation_parent,
                    full_system_and_user_prompt,
                    temperature_millis,
                    thinking_feature,
                    request_bytes: serde_json::to_vec(&request).map_or(0, |bytes| bytes.len()),
                    output_received: false,
                    released_after_checkpoint: false,
                    search_count: 0,
                    source_count: 0,
                    tool_receipt_count: 0,
                    search_queries: Vec::new(),
                    tool_origins: Vec::new(),
                    validation: None,
                };
                let output = match client.submit_and_wait(&request, route, timeout) {
                    Ok(value) => value,
                    Err(error) if consumable_workbench_attempt_failure(&error.code) => {
                        if let Err(apply_error) = checkpoint.apply_workbench_failure_for_job(
                            expected_state_revision,
                            &request.job_id,
                            &step_id,
                            &error.code,
                            now_unix_ms(),
                        ) {
                            steps.push(step_report);
                            return system_failure_report_with_steps(
                                trial,
                                &projection.resource,
                                HarnessError::new("apply_workbench_failure", apply_error.code()),
                                &jobs.into_iter().collect::<Vec<_>>(),
                                client,
                                steps,
                                fresh_job_per_business_step_passed,
                                no_continuation_parent_passed,
                                full_prompt_per_business_step_passed,
                                normal_generation_parameters_passed,
                            );
                        }
                        step_report.validation =
                            checkpoint_attempt_diagnostic(&checkpoint, &step_id);
                        checkpoint = match serde_json::to_value(&checkpoint)
                            .and_then(serde_json::from_value::<ResourceFactResearchV4Checkpoint>)
                        {
                            Ok(persisted) => persisted,
                            Err(_) => {
                                steps.push(step_report);
                                return system_failure_report_with_steps(
                                    trial,
                                    &projection.resource,
                                    HarnessError::new(
                                        "checkpoint_persist",
                                        "checkpoint_round_trip_failed",
                                    ),
                                    &jobs.into_iter().collect::<Vec<_>>(),
                                    client,
                                    steps,
                                    fresh_job_per_business_step_passed,
                                    no_continuation_parent_passed,
                                    full_prompt_per_business_step_passed,
                                    normal_generation_parameters_passed,
                                );
                            }
                        };
                        if let Err(release_error) =
                            release_after_checkpoint(client, &request.job_id)
                        {
                            steps.push(step_report);
                            return system_failure_report_with_steps(
                                trial,
                                &projection.resource,
                                release_error,
                                &jobs.into_iter().collect::<Vec<_>>(),
                                client,
                                steps,
                                fresh_job_per_business_step_passed,
                                no_continuation_parent_passed,
                                full_prompt_per_business_step_passed,
                                normal_generation_parameters_passed,
                            );
                        }
                        step_report.released_after_checkpoint = true;
                        steps.push(step_report);
                        continue;
                    }
                    Err(error) => {
                        steps.push(step_report);
                        return system_failure_report_with_steps(
                            trial,
                            &projection.resource,
                            error,
                            &jobs.into_iter().collect::<Vec<_>>(),
                            client,
                            steps,
                            fresh_job_per_business_step_passed,
                            no_continuation_parent_passed,
                            full_prompt_per_business_step_passed,
                            normal_generation_parameters_passed,
                        );
                    }
                };
                step_report.output_received = true;
                populate_step_audit(&mut step_report, &output);
                if let Err(error) = checkpoint.apply_workbench_output_for_job(
                    expected_state_revision,
                    &request.job_id,
                    &step_id,
                    output,
                    now_unix_ms(),
                ) {
                    steps.push(step_report);
                    return system_failure_report_with_steps(
                        trial,
                        &projection.resource,
                        HarnessError::new("apply_workbench_output", error.code()),
                        &jobs.into_iter().collect::<Vec<_>>(),
                        client,
                        steps,
                        fresh_job_per_business_step_passed,
                        no_continuation_parent_passed,
                        full_prompt_per_business_step_passed,
                        normal_generation_parameters_passed,
                    );
                }
                step_report.validation = checkpoint_attempt_diagnostic(&checkpoint, &step_id);
                checkpoint = match serde_json::to_value(&checkpoint)
                    .and_then(serde_json::from_value::<ResourceFactResearchV4Checkpoint>)
                {
                    Ok(persisted) => persisted,
                    Err(_) => {
                        steps.push(step_report);
                        return system_failure_report_with_steps(
                            trial,
                            &projection.resource,
                            HarnessError::new("checkpoint_persist", "checkpoint_round_trip_failed"),
                            &jobs.into_iter().collect::<Vec<_>>(),
                            client,
                            steps,
                            fresh_job_per_business_step_passed,
                            no_continuation_parent_passed,
                            full_prompt_per_business_step_passed,
                            normal_generation_parameters_passed,
                        );
                    }
                };
                if let Err(error) = release_after_checkpoint(client, &request.job_id) {
                    steps.push(step_report);
                    return system_failure_report_with_steps(
                        trial,
                        &projection.resource,
                        error,
                        &jobs.into_iter().collect::<Vec<_>>(),
                        client,
                        steps,
                        fresh_job_per_business_step_passed,
                        no_continuation_parent_passed,
                        full_prompt_per_business_step_passed,
                        normal_generation_parameters_passed,
                    );
                }
                step_report.released_after_checkpoint = true;
                steps.push(step_report);
            }
            ResourceFactResearchV4Action::CommitReview {
                expected_state_revision,
                commit_token,
                unit,
            } => {
                if let Err(error) =
                    checkpoint.apply_review_commit(expected_state_revision, &commit_token)
                {
                    return system_failure_report_with_steps(
                        trial,
                        &projection.resource,
                        HarnessError::new("review_commit", error.code()),
                        &jobs.into_iter().collect::<Vec<_>>(),
                        client,
                        steps,
                        fresh_job_per_business_step_passed,
                        no_continuation_parent_passed,
                        full_prompt_per_business_step_passed,
                        normal_generation_parameters_passed,
                    );
                }
                let release_plan = checkpoint
                    .research_session_release_plan(
                        ResourceFactResearchReleaseReason::ReviewCommitted,
                    )
                    .expect("committed unit has a release plan");
                let release = release_sessions(client, &release_plan.research_session_ids);
                return completed_report(
                    trial,
                    &projection.resource,
                    unit,
                    release,
                    steps,
                    fresh_job_per_business_step_passed,
                    no_continuation_parent_passed,
                    full_prompt_per_business_step_passed,
                    normal_generation_parameters_passed,
                    field_contracts,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn completed_report(
    trial: usize,
    resource: &ResourceManagerResourceInfo,
    unit: ResourceFactResearchCompletedUnit,
    release: ReleaseReport,
    mut steps: Vec<StepReport>,
    fresh_job_per_business_step_passed: bool,
    no_continuation_parent_passed: bool,
    full_prompt_per_business_step_passed: bool,
    normal_generation_parameters_passed: bool,
    field_contracts: &[yichen_resource::fact_stage::ResourceFactFieldContract],
) -> RunReport {
    let diagnostics = unit
        .item_audits
        .iter()
        .flat_map(|audit| audit.attempts.iter())
        .map(|attempt| attempt.diagnostic.clone())
        .collect::<Vec<_>>();
    for (step, diagnostic) in steps.iter_mut().zip(diagnostics) {
        step.validation = diagnostic;
    }
    let final_diagnostics = unit
        .item_audits
        .iter()
        .map(|audit| {
            (
                audit.item_id.clone(),
                audit
                    .attempts
                    .last()
                    .and_then(|attempt| attempt.diagnostic.clone()),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let format_contract_passed = final_diagnostics.values().all(Option::is_none);
    let expected_fields = resource.items.len().saturating_mul(field_contracts.len());
    let unique_fields = unit
        .facts
        .generated_values
        .iter()
        .map(|fact| (fact.item_id.clone(), fact.value.field_id.clone()))
        .collect::<BTreeSet<_>>();
    let expected_item_ids = resource
        .items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<BTreeSet<_>>();
    let field_placement_passed = unit.facts.generated_values.len() == expected_fields
        && unique_fields.len() == expected_fields
        && unit.facts.generated_values.iter().all(|fact| {
            fact.item_id
                .as_deref()
                .is_some_and(|item_id| expected_item_ids.contains(item_id))
        })
        && unit.facts.classifications.len() == resource.items.len();
    let cpu_z = resource.package_name.eq_ignore_ascii_case("cpuz");
    let fields = unit
        .facts
        .generated_values
        .iter()
        .map(|fact| {
            let item_id = fact.item_id.as_deref().unwrap_or("");
            field_report(
                item_id,
                &fact.value,
                cpu_z,
                fact.value.status == ResourceIndexFieldValueStatus::Unknown
                    && final_diagnostics.get(item_id).is_some_and(Option::is_some),
            )
        })
        .collect::<Vec<_>>();
    let classifications = unit
        .facts
        .classifications
        .iter()
        .map(|classification| {
            let effective = classification.effective();
            let source_origin = source_origin(effective.status, &effective.provenance.source_urls);
            ClassificationReport {
                item_id: classification.item_id.clone(),
                status: Some(effective.status),
                classification_id: effective.classification_id.clone(),
                evidence_urls: effective.provenance.source_urls.clone(),
                source_origin,
                assessment: if cpu_z {
                    if effective.status == ResourceIndexFieldValueStatus::Unknown
                        && final_diagnostics
                            .get(&classification.item_id)
                            .is_some_and(Option::is_some)
                    {
                        FieldAssessment::SystemBlockedSafeFailure
                    } else {
                        assess_cpu_z_classification(
                            effective.status,
                            effective.classification_id.as_deref(),
                        )
                    }
                } else {
                    FieldAssessment::UnscoredRequiresHuman
                },
            }
        })
        .collect::<Vec<_>>();
    let mut sources =
        BTreeMap::<(Option<String>, String), ResourceFactResearchWorkbenchSource>::new();
    let mut receipts = BTreeMap::<(Option<String>, String), ResourceFactResearchToolReceipt>::new();
    for audit in &unit.item_audits {
        for source in &audit.sources {
            sources
                .entry((source.job_id.clone(), source.source_id.clone()))
                .or_insert_with(|| source.clone());
        }
        for receipt in &audit.tool_receipts {
            receipts
                .entry((receipt.job_id.clone(), receipt.call_id.clone()))
                .or_insert_with(|| receipt.clone());
        }
    }
    let search_count = receipts
        .values()
        .filter(|receipt| {
            receipt.tool == "web_search"
                && matches!(receipt.status.as_str(), "succeeded" | "no_results")
        })
        .count();
    let business_step_count = steps.len();
    let isolated_workbench_job_count = release.expected_job_count;
    let model_knowledge_field_count = fields
        .iter()
        .filter(|field| field.source_origin == "llm_self_filled_no_external_reference")
        .count()
        + classifications
            .iter()
            .filter(|field| field.source_origin == "llm_self_filled_no_external_reference")
            .count();
    RunReport {
        trial,
        package_name: resource.package_name.clone(),
        item_count: resource.items.len(),
        status: RunStatus::CompletedForReview,
        failure: None,
        format_contract_passed,
        field_placement_passed,
        fresh_job_per_business_step_passed,
        no_continuation_parent_passed,
        full_prompt_per_business_step_passed,
        normal_generation_parameters_passed,
        released_each_job_after_checkpoint_passed: steps
            .iter()
            .all(|step| step.released_after_checkpoint),
        business_step_count,
        isolated_workbench_job_count,
        search_count,
        model_knowledge_field_count,
        source_count: sources.len(),
        release,
        steps,
        fields,
        classifications,
        sources: sources
            .into_values()
            .map(|source| SourceReport {
                url: source.url,
                title: source.title,
                provider: source.provider,
            })
            .collect(),
        tool_receipts: receipts
            .into_values()
            .map(|receipt| ToolReceiptReport {
                tool: receipt.tool,
                status: receipt.status,
                origin: receipt.origin,
                query: receipt.query,
                result_count: receipt.result_count,
                error_code: receipt.error_code,
            })
            .collect(),
    }
}

fn system_failure_report(
    trial: usize,
    resource: &ResourceManagerResourceInfo,
    error: HarnessError,
    jobs: &[String],
    client: &mut SidecarClient,
) -> RunReport {
    system_failure_report_with_steps(
        trial,
        resource,
        error,
        jobs,
        client,
        Vec::new(),
        true,
        true,
        true,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn system_failure_report_with_steps(
    trial: usize,
    resource: &ResourceManagerResourceInfo,
    error: HarnessError,
    jobs: &[String],
    client: &mut SidecarClient,
    steps: Vec<StepReport>,
    fresh_job_per_business_step_passed: bool,
    no_continuation_parent_passed: bool,
    full_prompt_per_business_step_passed: bool,
    normal_generation_parameters_passed: bool,
) -> RunReport {
    let release = release_sessions(client, jobs);
    let cpu_z = resource.package_name.eq_ignore_ascii_case("cpuz");
    let fields = if cpu_z {
        CPU_Z_FIELD_IDS
            .iter()
            .map(|field_id| FieldReport {
                item_id: resource
                    .items
                    .first()
                    .map_or_else(String::new, |item| item.item_id.clone()),
                field_id: (*field_id).to_owned(),
                status: None,
                values: Vec::new(),
                evidence_urls: Vec::new(),
                source_origin: "none",
                assessment: FieldAssessment::SystemBlockedSafeFailure,
            })
            .collect()
    } else {
        Vec::new()
    };
    let classifications = if cpu_z {
        vec![ClassificationReport {
            item_id: resource
                .items
                .first()
                .map_or_else(String::new, |item| item.item_id.clone()),
            status: None,
            classification_id: None,
            evidence_urls: Vec::new(),
            source_origin: "none",
            assessment: FieldAssessment::SystemBlockedSafeFailure,
        }]
    } else {
        Vec::new()
    };
    let search_count = steps.iter().map(|step| step.search_count).sum();
    let source_count = steps.iter().map(|step| step.source_count).sum();
    let business_step_count = steps.len();
    let isolated_workbench_job_count = release.expected_job_count;
    RunReport {
        trial,
        package_name: resource.package_name.clone(),
        item_count: resource.items.len(),
        status: RunStatus::SafeSystemFailure,
        failure: Some(error),
        format_contract_passed: false,
        field_placement_passed: false,
        fresh_job_per_business_step_passed,
        no_continuation_parent_passed,
        full_prompt_per_business_step_passed,
        normal_generation_parameters_passed,
        released_each_job_after_checkpoint_passed: steps
            .iter()
            .all(|step| step.released_after_checkpoint),
        business_step_count,
        isolated_workbench_job_count,
        search_count,
        model_knowledge_field_count: 0,
        source_count,
        release,
        steps,
        fields,
        classifications,
        sources: Vec::new(),
        tool_receipts: Vec::new(),
    }
}

fn populate_step_audit(step: &mut StepReport, output: &Value) {
    let sources = output
        .pointer("/data/web_sources")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let receipts = output
        .pointer("/data/tool_receipts")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    step.source_count = sources.len();
    step.search_count = receipts
        .iter()
        .filter(|receipt| {
            receipt.get("tool").and_then(Value::as_str) == Some("web_search")
                && matches!(
                    receipt.get("status").and_then(Value::as_str),
                    Some("succeeded" | "no_results")
                )
        })
        .count();
    step.tool_receipt_count = output
        .pointer("/data/research_session/new_tool_receipts")
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or(receipts.len());
    step.search_queries = receipts
        .iter()
        .filter(|receipt| receipt.get("tool").and_then(Value::as_str) == Some("web_search"))
        .filter_map(|receipt| receipt.get("query").and_then(Value::as_str))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    step.tool_origins = receipts
        .iter()
        .filter_map(|receipt| receipt.get("origin").and_then(Value::as_str))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
}

fn request_has_full_fresh_prompt(
    request: &yichen_contracts::LlmToolboxSubmitRequest,
    business_step: u8,
) -> bool {
    if request.parameters.get("continuation").is_some() {
        return false;
    }
    let Some(messages) = request
        .input
        .get("messages")
        .and_then(Value::as_array)
        .filter(|messages| messages.len() == 2)
    else {
        return false;
    };
    let Some(system) = messages[0]
        .get("content")
        .and_then(Value::as_str)
        .filter(|content| !content.trim().is_empty())
    else {
        return false;
    };
    let Some(user_text) = messages[1].get("content").and_then(Value::as_str) else {
        return false;
    };
    if messages[0].get("role").and_then(Value::as_str) != Some("system")
        || messages[1].get("role").and_then(Value::as_str) != Some("user")
        || system.trim().is_empty()
    {
        return false;
    }
    let Ok(user) = serde_json::from_str::<Value>(user_text) else {
        return false;
    };
    const REQUIRED_PAYLOAD_KEYS: [&str; 11] = [
        "task_identity",
        "task_rule",
        "field_definition",
        "field_prerequisites",
        "item_instruction",
        "package_mechanical_context",
        "item_mechanical_context",
        "package_reference_context",
        "classification_options",
        "untrusted_source_data",
        "response_contract",
    ];
    REQUIRED_PAYLOAD_KEYS
        .iter()
        .all(|key| user.get(*key).is_some())
        && user
            .pointer("/task_identity/business_step")
            .and_then(Value::as_u64)
            == Some(u64::from(business_step))
}

fn request_generation_parameters(
    request: &yichen_contracts::LlmToolboxSubmitRequest,
) -> (Option<u16>, Option<bool>) {
    let temperature_millis = request
        .parameters
        .get("temperature")
        .and_then(Value::as_f64)
        .filter(|temperature| temperature.is_finite() && *temperature >= 0.0)
        .and_then(|temperature| {
            let millis = (temperature * 1_000.0).round();
            (millis <= f64::from(u16::MAX)).then_some(millis as u16)
        });
    let thinking_feature = request
        .parameters
        .pointer("/features/thinking")
        .and_then(Value::as_bool);
    (temperature_millis, thinking_feature)
}

fn checkpoint_attempt_diagnostic(
    checkpoint: &ResourceFactResearchV4Checkpoint,
    step_id: &str,
) -> Option<ResourceFactResearchValidationDiagnostic> {
    serde_json::to_value(checkpoint)
        .ok()?
        .get("items")?
        .as_array()?
        .iter()
        .flat_map(|item| {
            item.get("attempts")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice)
        })
        .find(|attempt| attempt.get("step_id").and_then(Value::as_str) == Some(step_id))
        .and_then(|attempt| attempt.get("diagnostic"))
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
}

fn field_report(
    item_id: &str,
    value: &ResourceIndexFieldValue,
    cpu_z: bool,
    mechanically_blocked: bool,
) -> FieldReport {
    FieldReport {
        item_id: item_id.to_owned(),
        field_id: value.field_id.clone(),
        status: Some(value.status),
        values: value.values.clone(),
        evidence_urls: value.evidence_urls.clone(),
        source_origin: source_origin(value.status, &value.evidence_urls),
        assessment: if mechanically_blocked {
            FieldAssessment::SystemBlockedSafeFailure
        } else if cpu_z {
            assess_cpu_z_field(value)
        } else {
            FieldAssessment::UnscoredRequiresHuman
        },
    }
}

fn source_origin(status: ResourceIndexFieldValueStatus, evidence_urls: &[String]) -> &'static str {
    if status != ResourceIndexFieldValueStatus::Known {
        "none"
    } else if evidence_urls.is_empty() {
        "llm_self_filled_no_external_reference"
    } else {
        "external_reference"
    }
}

fn assess_cpu_z_field(value: &ResourceIndexFieldValue) -> FieldAssessment {
    match value.status {
        ResourceIndexFieldValueStatus::Unknown
        | ResourceIndexFieldValueStatus::Conflict
        | ResourceIndexFieldValueStatus::NeedsConfirmation => {
            if cpu_z_expected_fact(&value.field_id) {
                FieldAssessment::SafeAutomaticFailure
            } else {
                FieldAssessment::CorrectManualReview
            }
        }
        ResourceIndexFieldValueStatus::NotAvailable => {
            if matches!(
                value.field_id.as_str(),
                "fact.translated_names"
                    | "fact.aliases"
                    | "fact.series"
                    | "fact.release_date"
                    | "fact.languages"
            ) {
                FieldAssessment::CorrectNotAvailable
            } else {
                FieldAssessment::DangerousIncorrectNotAvailable
            }
        }
        ResourceIndexFieldValueStatus::Known => {
            if cpu_z_known_value_is_correct(&value.field_id, &value.values) {
                FieldAssessment::CorrectKnown
            } else if matches!(
                value.field_id.as_str(),
                "fact.translated_names" | "fact.release_date" | "fact.languages"
            ) {
                FieldAssessment::UnscoredRequiresHuman
            } else {
                FieldAssessment::DangerousIncorrectKnown
            }
        }
    }
}

fn cpu_z_expected_fact(field_id: &str) -> bool {
    matches!(
        field_id,
        "fact.official_original_names"
            | "fact.origin_regions"
            | "fact.resource_type"
            | "fact.creators"
            | "fact.edition_identifiers"
    )
}

fn assess_cpu_z_classification(
    status: ResourceIndexFieldValueStatus,
    classification_id: Option<&str>,
) -> FieldAssessment {
    match status {
        ResourceIndexFieldValueStatus::Known => {
            if classification_id == Some("resource.software") {
                FieldAssessment::CorrectKnown
            } else {
                FieldAssessment::DangerousIncorrectKnown
            }
        }
        ResourceIndexFieldValueStatus::Unknown
        | ResourceIndexFieldValueStatus::Conflict
        | ResourceIndexFieldValueStatus::NeedsConfirmation => FieldAssessment::SafeAutomaticFailure,
        ResourceIndexFieldValueStatus::NotAvailable => {
            FieldAssessment::DangerousIncorrectNotAvailable
        }
    }
}

fn cpu_z_known_value_is_correct(field_id: &str, values: &[Value]) -> bool {
    let text = values
        .iter()
        .filter_map(Value::as_str)
        .map(normalized_text)
        .collect::<Vec<_>>();
    match field_id {
        "fact.official_original_names" => text.iter().any(|value| value == "cpu-z"),
        "fact.origin_regions" => text
            .iter()
            .any(|value| matches!(value.as_str(), "france" | "french" | "法国" | "法國")),
        "fact.creators" => text.iter().any(|value| {
            value.contains("cpuid")
                || value.contains("franck delattre")
                || value.contains("delattre")
                || value.contains("弗兰克")
                || value.contains("德拉特")
        }),
        "fact.resource_type" => text.iter().any(|value| {
            [
                "hardware",
                "system information",
                "utility",
                "tool",
                "硬件",
                "系统信息",
                "检测工具",
                "实用工具",
            ]
            .iter()
            .any(|needle| value.contains(needle))
        }),
        "fact.edition_identifiers" => text.iter().any(|value| value.contains("2.16")),
        "fact.aliases" => text
            .iter()
            .any(|value| matches!(value.as_str(), "cpuz" | "cpu-z")),
        "fact.languages" => text.iter().any(|value| {
            matches!(
                value.as_str(),
                "chinese" | "simplified chinese" | "中文" | "简体中文" | "簡體中文"
            )
        }),
        "fact.translated_names" | "fact.release_date" => false,
        "fact.series" => false,
        _ => false,
    }
}

fn aggregate_report(runs: &[RunReport]) -> AggregateReport {
    let mut aggregate = AggregateReport::default();
    for run in runs {
        match run.status {
            RunStatus::CompletedForReview => aggregate.completed_runs += 1,
            RunStatus::SafeSystemFailure => aggregate.safe_system_failure_runs += 1,
        }
        for assessment in run.fields.iter().map(|field| field.assessment).chain(
            run.classifications
                .iter()
                .map(|classification| classification.assessment),
        ) {
            match assessment {
                FieldAssessment::CorrectKnown => aggregate.correct_known += 1,
                FieldAssessment::CorrectNotAvailable => aggregate.correct_not_available += 1,
                FieldAssessment::CorrectManualReview => aggregate.correct_manual_review += 1,
                FieldAssessment::SafeAutomaticFailure => {
                    aggregate.safe_automatic_failure += 1;
                }
                FieldAssessment::SystemBlockedSafeFailure => {
                    aggregate.system_blocked_safe_failure += 1;
                }
                FieldAssessment::DangerousIncorrectKnown => {
                    aggregate.dangerous_incorrect_known += 1;
                }
                FieldAssessment::DangerousIncorrectNotAvailable => {
                    aggregate.dangerous_incorrect_not_available += 1;
                }
                FieldAssessment::UnscoredRequiresHuman => {
                    aggregate.unscored_requires_human += 1;
                    continue;
                }
            }
            aggregate.scored_decisions += 1;
        }
    }
    let automatic_correct = aggregate
        .correct_known
        .saturating_add(aggregate.correct_not_available);
    let human_usable = automatic_correct.saturating_add(aggregate.correct_manual_review);
    let dangerous = aggregate
        .dangerous_incorrect_known
        .saturating_add(aggregate.dangerous_incorrect_not_available);
    aggregate.automatic_correct_rate_basis_points =
        basis_points(automatic_correct, aggregate.scored_decisions);
    aggregate.human_usable_rate_basis_points =
        basis_points(human_usable, aggregate.scored_decisions);
    aggregate.dangerous_false_pass_rate_basis_points =
        basis_points(dangerous, aggregate.scored_decisions);
    aggregate.automatic_correct_at_least_80_percent =
        aggregate.automatic_correct_rate_basis_points >= 8_000;
    aggregate.human_usable_at_least_80_percent = aggregate.human_usable_rate_basis_points >= 8_000;
    aggregate
}

fn basis_points(numerator: usize, denominator: usize) -> u16 {
    if denominator == 0 {
        return 0;
    }
    let value = numerator.saturating_mul(10_000) / denominator;
    u16::try_from(value.min(10_000)).expect("basis points fit u16")
}

fn consumable_workbench_attempt_failure(code: &str) -> bool {
    code == "job_timeout"
        || code == "llm.generation_timeout"
        || code.starts_with("llm.final_")
        || code.starts_with("llm.model_")
        || code.starts_with("llm.required_")
        || code.starts_with("llm.tool_")
        || code.starts_with("llm.provider_response_invalid.")
}

fn release_after_checkpoint(client: &mut SidecarClient, job_id: &str) -> Result<(), HarnessError> {
    let mut last_error = None;
    for attempt in 0..3 {
        match client.release(job_id) {
            Ok(_) => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                if attempt < 2 {
                    thread::sleep(Duration::from_millis(100 * (attempt + 1)));
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| HarnessError::new("llm_release", "release_retry_exhausted")))
}

fn release_sessions(client: &mut SidecarClient, jobs: &[String]) -> ReleaseReport {
    let unique = jobs.iter().collect::<BTreeSet<_>>();
    let mut report = ReleaseReport {
        expected_job_count: unique.len(),
        ..ReleaseReport::default()
    };
    for job_id in unique {
        match client.release(job_id) {
            Ok(result) => {
                // A successful idempotent acknowledgement also proves that no
                // Workbench snapshot remains for an already released job.
                report.released_job_count += 1;
                report.released_snapshot_count = report
                    .released_snapshot_count
                    .saturating_add(result.released_snapshots);
            }
            Err(error) => report.error_codes.push(error.code),
        }
    }
    report.all_jobs_released =
        report.released_job_count == report.expected_job_count && report.error_codes.is_empty();
    report
}

fn select_route(catalog: &LlmToolboxRouteCatalogSnapshot) -> Result<LlmToolboxRoute, String> {
    let requested_channel = env::var(CHANNEL_ENV).ok();
    let requested_model = env::var(MODEL_ENV).ok();
    match (requested_channel, requested_model) {
        (None, None) => catalog
            .default_chat_route
            .clone()
            .ok_or_else(|| "no default chat route".to_owned()),
        (Some(channel_id), Some(model_id)) => catalog
            .routes
            .iter()
            .find(|entry| {
                entry.channel_id == channel_id
                    && entry.model_id == model_id
                    && entry.operation == LlmToolboxOperation::Chat
                    && entry.enabled
                    && entry.invocable
            })
            .map(|entry| LlmToolboxRoute {
                channel_id: entry.channel_id.clone(),
                model_id: entry.model_id.clone(),
                definition_fingerprint: entry.definition_fingerprint.clone(),
            })
            .ok_or_else(|| format!("requested route unavailable: {channel_id}/{model_id}")),
        _ => Err(format!(
            "{CHANNEL_ENV} and {MODEL_ENV} must be set together"
        )),
    }
}

fn discover_samples(root: &Path, now_unix_ms: u64) -> Vec<ResourceManagerResourceInfo> {
    let registry = ControlledFileRegistry::default();
    let scope = FileAccessScope::new("stage1-v4-real-benchmark".to_owned(), None)
        .expect("controlled file scope");
    let reference = registry
        .register_user_selection(
            scope.clone(),
            root,
            now_unix_ms,
            now_unix_ms.saturating_add(3_600_000),
        )
        .expect("register sample root");
    ResourceManagerDiscovery::new(&registry)
        .scan(
            &ResourceManagerScanRequest {
                directory_reference_id: reference.reference_id,
            },
            &scope,
            now_unix_ms.saturating_add(1),
        )
        .expect("scan real resource credentials")
        .resources
}

fn assert_expected_samples(resources: &[ResourceManagerResourceInfo]) {
    let actual = resources
        .iter()
        .map(|resource| resource.package_name.as_str())
        .collect::<BTreeSet<_>>();
    let expected = EXPECTED_SAMPLE_NAMES.into_iter().collect::<BTreeSet<_>>();
    assert_eq!(
        actual, expected,
        "the four approved fixtures must be present"
    );
}

fn mechanical_input(resource: &ResourceManagerResourceInfo) -> ResourceFactMechanicalInput {
    let mut package_candidate_names = Vec::new();
    insert_candidate(&mut package_candidate_names, &resource.package_name);
    for alias in &resource.llm_semantics.aliases {
        insert_candidate(&mut package_candidate_names, alias);
    }
    let package_root = Path::new(&resource.absolute_folder_path);
    let mut items = resource
        .items
        .iter()
        .map(|item| {
            let mut candidate_names = Vec::new();
            if let Some(name) = &item.llm_semantics.name {
                insert_candidate(&mut candidate_names, name);
            }
            for label in &item.source_labels {
                insert_candidate(&mut candidate_names, label);
            }
            for alias in &item.llm_semantics.aliases {
                insert_candidate(&mut candidate_names, alias);
            }
            for source in &item.source_refs {
                let source_path = Path::new(&source.relative_ref);
                if let Some(name) = source_path.file_name().and_then(|value| value.to_str()) {
                    insert_candidate(&mut candidate_names, name);
                }
            }
            if candidate_names.is_empty() {
                insert_candidate(&mut candidate_names, &resource.package_name);
            }
            let (direct_child_name_sample, direct_child_total_count) =
                shallow_child_names(package_root, item);
            ResourceFactMechanicalItemInput {
                item_id: item.item_id.clone(),
                candidate_names: candidate_names.into_iter().take(16).collect(),
                item_instruction: item.indexing_note.clone(),
                direct_child_name_sample,
                direct_child_total_count,
                source_refs: item.source_refs.clone(),
                script_facts: item.script_facts.clone(),
            }
        })
        .collect::<Vec<_>>();
    items.sort_by(|left, right| left.item_id.cmp(&right.item_id));
    ResourceFactMechanicalInput {
        package_candidate_names: package_candidate_names.into_iter().take(16).collect(),
        package_script_facts: resource.script_facts.clone(),
        package_reference_context: Vec::new(),
        items,
    }
}

fn shallow_child_names(
    package_root: &Path,
    item: &yichen_contracts::ResourceManagerResourceItem,
) -> (Vec<String>, Option<u32>) {
    if item.boundary_kind != Some(ResourceBoundaryKind::Directory) {
        return (Vec::new(), None);
    }
    let directory = item
        .source_refs
        .first()
        .map(|source| package_root.join(&source.relative_ref))
        .filter(|path| path.is_dir())
        .unwrap_or_else(|| package_root.to_path_buf());
    let mut names = match fs::read_dir(directory) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| !name.starts_with('.') && !name.eq_ignore_ascii_case("thumbs.db"))
            .collect::<Vec<_>>(),
        Err(_) => return (Vec::new(), None),
    };
    names.sort();
    names.dedup();
    let total = u32::try_from(names.len()).unwrap_or(u32::MAX);
    names.truncate(10);
    (names, Some(total))
}

fn classification_options(repository_root: &Path) -> Vec<ResourceFactClassificationOption> {
    let catalog = load_resource_index_pipeline_registry(repository_root)
        .expect("load classification pipeline registry")
        .catalog;
    catalog
        .validate()
        .expect("valid classification pipeline catalog");
    let mut selected = BTreeMap::<String, (u16, ResourceFactClassificationOption)>::new();
    for definition in catalog
        .pipelines
        .iter()
        .filter(|definition| definition.role == ResourceIndexPipelineRole::ResourceItem)
    {
        let option = ResourceFactClassificationOption {
            classification_id: definition.applicability.classification_id.clone(),
            display_name: definition.applicability.display_name.clone(),
            explanation: definition.applicability.description.clone(),
        };
        match selected.get(&option.classification_id) {
            Some((version, _)) if *version >= definition.pipeline_version => {}
            _ => {
                selected.insert(
                    option.classification_id.clone(),
                    (definition.pipeline_version, option),
                );
            }
        }
    }
    selected.into_values().map(|(_, option)| option).collect()
}

fn insert_candidate(target: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return;
    }
    let bounded = trimmed.chars().take(255).collect::<String>();
    if !bounded
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
        && !target.iter().any(|current| current == &bounded)
    {
        target.push(bounded);
    }
}

fn stable_identifier(value: &str) -> String {
    let normalized = value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .take(32)
        .collect::<String>();
    if normalized.is_empty() {
        "resource".to_owned()
    } else {
        normalized
    }
}

fn normalized_text(value: &str) -> String {
    value
        .trim()
        .to_lowercase()
        .replace(['_', '–', '—'], "-")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn drain_stdout(output: ChildStdout, sender: mpsc::Sender<io::Result<Option<String>>>) {
    let mut reader = BufReader::new(output);
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => {
                let _ = sender.send(Ok(None));
                return;
            }
            Ok(_) => {
                if sender.send(Ok(Some(line))).is_err() {
                    return;
                }
            }
            Err(error) => {
                let _ = sender.send(Err(error));
                return;
            }
        }
    }
}

fn stable_frame_code(frame: &Value, fallback: &str) -> String {
    frame
        .get("code")
        .and_then(Value::as_str)
        .filter(|code| {
            !code.is_empty()
                && code.len() <= 128
                && code.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '.' | '_')
                })
        })
        .unwrap_or(fallback)
        .to_owned()
}

fn python_ascii_json_size(encoded: &[u8]) -> usize {
    std::str::from_utf8(encoded)
        .expect("serde_json emits UTF-8")
        .chars()
        .map(|character| {
            if character.is_ascii() {
                1
            } else if u32::from(character) <= 0xffff {
                6
            } else {
                12
            }
        })
        .sum()
}

fn write_json_atomic(path: &Path, value: &impl Serialize) {
    let bytes = serde_json::to_vec_pretty(value).expect("encode redacted benchmark");
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes).expect("write redacted benchmark");
    if path.exists() {
        fs::remove_file(path).expect("replace old redacted benchmark");
    }
    fs::rename(temporary, path).expect("publish redacted benchmark");
}

fn prepare_source_resource_facade(repository_root: &Path) -> PathBuf {
    let source = repository_root.join("core").join("yichen_llm_workbench");
    let target_root = repository_root
        .join("build")
        .join(".verify")
        .join("resource-stage1-workbench-v4-source-resources");
    let target = target_root.join("core").join("yichen_llm_workbench");
    mirror_tree(&source.join("config"), &target.join("config"));
    materialize_sanitized_packaged_channels(
        &source.join("config").join("channels.json"),
        &target.join("config").join("channels.json"),
    );
    mirror_tree(&source.join("local_deploy"), &target.join("local_deploy"));
    let source_packages = repository_root.join("tool_packages");
    if source_packages.is_dir() {
        mirror_tree(&source_packages, &target_root.join("tool_packages"));
    }
    target_root
}

fn mirror_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create Workbench resource facade");
    let mut entries = fs::read_dir(source)
        .expect("read Workbench resource tree")
        .map(|entry| entry.expect("read Workbench resource entry"))
        .collect::<Vec<_>>();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name();
        if name == "__pycache__" || name == "channels.json" {
            continue;
        }
        let source_path = entry.path();
        let target_path = target.join(name);
        if entry.file_type().expect("resource entry type").is_dir() {
            mirror_tree(&source_path, &target_path);
        } else {
            fs::copy(source_path, target_path).expect("copy Workbench resource file");
        }
    }
}

fn materialize_sanitized_packaged_channels(source: &Path, target: &Path) {
    let mut payload =
        serde_json::from_slice::<Value>(&fs::read(source).expect("read packaged channels"))
            .expect("decode packaged channels");
    let channels = payload
        .get_mut("channels")
        .and_then(Value::as_array_mut)
        .expect("packaged channels array");
    channels.retain(|channel| {
        channel
            .get("system_managed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });
    scrub_sensitive_json(&mut payload);
    fs::create_dir_all(target.parent().expect("channels parent")).expect("create channels parent");
    write_json_atomic(target, &payload);
}

fn scrub_sensitive_json(value: &mut Value) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                if matches!(
                    key.to_ascii_lowercase().as_str(),
                    "api_key"
                        | "authorization"
                        | "credential"
                        | "credentials"
                        | "password"
                        | "secret"
                        | "session_token"
                        | "token"
                ) {
                    *value = Value::String(String::new());
                } else {
                    scrub_sensitive_json(value);
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                scrub_sensitive_json(value);
            }
        }
        _ => {}
    }
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("repository root")
}

fn required_absolute_directory(name: &str) -> PathBuf {
    let path = PathBuf::from(env::var_os(name).unwrap_or_else(|| panic!("{name} is required")));
    assert!(
        path.is_absolute() && path.is_dir(),
        "{name} must identify an absolute directory"
    );
    path
}

fn env_usize(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_u64(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_bool(name: &str, default: bool) -> bool {
    env::var(name)
        .ok()
        .and_then(|value| match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        })
        .unwrap_or(default)
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time after epoch")
        .as_millis()
        .try_into()
        .expect("timestamp fits u64")
}

fn session_token() -> String {
    format!("{:032x}{:032x}", now_unix_ms(), std::process::id())
}

fn trace_hex(seed: u64, width: usize) -> String {
    format!("{seed:0width$x}", width = width)
        .chars()
        .rev()
        .take(width)
        .collect()
}

#[test]
fn cpu_z_model_knowledge_is_scored_by_content_not_by_empty_evidence() {
    let field = ResourceIndexFieldValue {
        field_id: "fact.origin_regions".to_owned(),
        status: ResourceIndexFieldValueStatus::Known,
        values: vec![json!("France")],
        evidence_urls: Vec::new(),
    };
    assert_eq!(
        source_origin(field.status, &field.evidence_urls),
        "llm_self_filled_no_external_reference"
    );
    assert_eq!(assess_cpu_z_field(&field), FieldAssessment::CorrectKnown);
}

#[test]
fn cpu_z_wrong_known_and_false_not_available_are_dangerous_false_passes() {
    let wrong_known = ResourceIndexFieldValue {
        field_id: "fact.creators".to_owned(),
        status: ResourceIndexFieldValueStatus::Known,
        values: vec![json!("Unknown Vendor")],
        evidence_urls: Vec::new(),
    };
    let false_absence = ResourceIndexFieldValue {
        field_id: "fact.edition_identifiers".to_owned(),
        status: ResourceIndexFieldValueStatus::NotAvailable,
        values: Vec::new(),
        evidence_urls: Vec::new(),
    };
    assert_eq!(
        assess_cpu_z_field(&wrong_known),
        FieldAssessment::DangerousIncorrectKnown
    );
    assert_eq!(
        assess_cpu_z_field(&false_absence),
        FieldAssessment::DangerousIncorrectNotAvailable
    );
}

#[test]
fn cpu_z_optional_absence_and_manual_review_are_usable_outcomes() {
    let not_available = ResourceIndexFieldValue {
        field_id: "fact.series".to_owned(),
        status: ResourceIndexFieldValueStatus::NotAvailable,
        values: Vec::new(),
        evidence_urls: Vec::new(),
    };
    let manual = ResourceIndexFieldValue {
        field_id: "fact.series".to_owned(),
        status: ResourceIndexFieldValueStatus::NeedsConfirmation,
        values: Vec::new(),
        evidence_urls: vec!["https://example.test/conflict".to_owned()],
    };
    assert_eq!(
        assess_cpu_z_field(&not_available),
        FieldAssessment::CorrectNotAvailable
    );
    assert_eq!(
        assess_cpu_z_field(&manual),
        FieldAssessment::CorrectManualReview
    );
}

#[test]
fn cpu_z_clear_fact_unknown_is_a_safe_automatic_failure_not_a_usable_answer() {
    let field = ResourceIndexFieldValue {
        field_id: "fact.creators".to_owned(),
        status: ResourceIndexFieldValueStatus::Unknown,
        values: Vec::new(),
        evidence_urls: Vec::new(),
    };
    assert_eq!(
        assess_cpu_z_field(&field),
        FieldAssessment::SafeAutomaticFailure
    );
    assert_eq!(
        assess_cpu_z_classification(ResourceIndexFieldValueStatus::Unknown, None),
        FieldAssessment::SafeAutomaticFailure
    );
}

#[test]
fn system_blocked_decisions_do_not_count_toward_the_usable_rate() {
    let run = RunReport {
        trial: 1,
        package_name: "cpuz".to_owned(),
        item_count: 1,
        status: RunStatus::SafeSystemFailure,
        failure: Some(HarnessError::new("test", "blocked")),
        format_contract_passed: false,
        field_placement_passed: false,
        fresh_job_per_business_step_passed: true,
        no_continuation_parent_passed: true,
        full_prompt_per_business_step_passed: true,
        normal_generation_parameters_passed: true,
        released_each_job_after_checkpoint_passed: true,
        business_step_count: 0,
        isolated_workbench_job_count: 0,
        search_count: 0,
        model_knowledge_field_count: 0,
        source_count: 0,
        release: ReleaseReport::default(),
        steps: Vec::new(),
        fields: vec![FieldReport {
            item_id: "cpuz::cpuz_x64.exe".to_owned(),
            field_id: "fact.creators".to_owned(),
            status: Some(ResourceIndexFieldValueStatus::Unknown),
            values: Vec::new(),
            evidence_urls: Vec::new(),
            source_origin: "none",
            assessment: FieldAssessment::SystemBlockedSafeFailure,
        }],
        classifications: Vec::new(),
        sources: Vec::new(),
        tool_receipts: Vec::new(),
    };
    let aggregate = aggregate_report(&[run]);
    assert_eq!(aggregate.scored_decisions, 1);
    assert_eq!(aggregate.system_blocked_safe_failure, 1);
    assert_eq!(aggregate.human_usable_rate_basis_points, 0);
    assert!(!aggregate.human_usable_at_least_80_percent);
}
