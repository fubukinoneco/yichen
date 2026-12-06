//! Opt-in, credential-safe Stage 1 verification against the source Workbench sidecar.
//!
//! The test never copies or reports an unsanitized `channels.json`. It accepts
//! only roots through environment variables, drives the public staged
//! checkpoint API, and writes a field-level report without prompts, raw model
//! output, session tokens, route fingerprints, or provider credentials.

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
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LlmToolboxPollResult, LlmToolboxPollState, LlmToolboxRoute, LlmToolboxRouteCatalogSnapshot,
    LlmToolboxSubmission, LlmWebSearchResult, ResourceIndexClassificationFact,
    ResourceIndexCustomFieldDefinition, ResourceIndexFactKey, ResourceIndexFactSnapshot,
    ResourceIndexFieldValue, ResourceIndexFieldValueStatus, ResourceIndexPipelineCatalog,
    ResourceIndexPipelineRole, ResourceIndexStageExecutionMode, ResourceManagerResourceInfo,
    ResourceManagerScanRequest,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope};
use yichen_resource::fact_stage::{
    ResourceFactClassificationOption, ResourceFactMechanicalInput, ResourceFactMechanicalItemInput,
    compile_resource_fact_field_contracts,
};
use yichen_resource::staged_index_runtime::{
    ResourceStagedApplyDisposition, ResourceStagedClassificationPipelineBinding,
    ResourceStagedFactValidationKind, ResourceStagedIndexAction, ResourceStagedIndexCheckpoint,
    ResourceStagedIndexOutcome, ResourceStagedIndexRouteSnapshot, ResourceStagedIndexStart,
    ResourceStagedIndexWorkKind, ResourceStagedPipelineLaunch,
};
use yichen_resource::{
    ResourceManagerDiscovery, discover_resource_item_candidates_with_fingerprint,
    load_resource_index_pipeline_registry, prepare_resource_item_rediscovery_input,
};

const SAMPLE_ROOT_ENV: &str = "YICHEN_STAGE1_E2E_SAMPLE_ROOT";
const WORKBENCH_DATA_ROOT_ENV: &str = "YICHEN_STAGE1_E2E_WORKBENCH_DATA_ROOT";
const WORKBENCH_RESOURCE_ROOT_ENV: &str = "YICHEN_STAGE1_E2E_WORKBENCH_RESOURCE_ROOT";
const PIPELINE_ROOT_ENV: &str = "YICHEN_STAGE1_E2E_PIPELINE_ROOT";
const CUSTOM_FIELDS_ENV: &str = "YICHEN_STAGE1_E2E_CUSTOM_FIELDS_JSON";
const REPORT_DIRECTORY_ENV: &str = "YICHEN_STAGE1_E2E_REPORT_DIR";
const PYTHON_ENV: &str = "YICHEN_STAGE1_E2E_PYTHON";
const JOB_TIMEOUT_ENV: &str = "YICHEN_STAGE1_E2E_JOB_TIMEOUT_SECS";
const ROUND_TIMEOUT_ENV: &str = "YICHEN_STAGE1_E2E_ROUND_TIMEOUT_SECS";
const PROGRESS_INTERVAL_ENV: &str = "YICHEN_STAGE1_E2E_PROGRESS_INTERVAL_SECS";
const MAX_OUTPUT_TOKENS_ENV: &str = "YICHEN_STAGE1_E2E_MAX_OUTPUT_TOKENS";
const ONLY_SAMPLE_ENV: &str = "YICHEN_STAGE1_E2E_ONLY_SAMPLE";
const STRICT_CPU_Z_CONTENT_ENV: &str = "YICHEN_STAGE1_E2E_STRICT_CPUZ_CONTENT";

const SIDECAR_PROTOCOL_VERSION: u16 = 3;
const SIDECAR_MAX_REQUEST_BYTES: usize = 49_152;
const SIDECAR_MAX_RESULT_BYTES: u64 = 1_048_576;
const SIDECAR_FRAME_TIMEOUT: Duration = Duration::from_secs(120);
const SIDECAR_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
const EXPECTED_SAMPLE_COUNT: usize = 4;
const EXPECTED_SAMPLE_NAMES: [&str; EXPECTED_SAMPLE_COUNT] =
    ["Elden Ring", "Whisper of the House", "cpuz", "玉响"];
const CPU_Z_EXPECTED_FIELD_IDS: [&str; 10] = [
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

#[derive(Debug, Clone)]
struct VerificationError {
    phase: &'static str,
    kind: &'static str,
    code: String,
    diagnostic: Option<String>,
}

impl VerificationError {
    fn new(phase: &'static str, kind: &'static str, code: impl Into<String>) -> Self {
        Self {
            phase,
            kind,
            code: code.into(),
            diagnostic: None,
        }
    }

    fn with_diagnostic(mut self, diagnostic: impl Into<String>) -> Self {
        self.diagnostic = Some(diagnostic.into());
        self
    }

    fn report(&self) -> FailureReport {
        FailureReport {
            phase: self.phase.to_owned(),
            kind: self.kind.to_owned(),
            code: self.code.clone(),
            diagnostic: self.diagnostic.clone(),
        }
    }
}

impl std::fmt::Display for VerificationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:{}:{}", self.phase, self.kind, self.code)
    }
}

impl std::error::Error for VerificationError {}

#[derive(Debug, Serialize)]
struct VerificationReport {
    schema_id: &'static str,
    schema_version: u16,
    started_at_unix_ms: u64,
    completed_at_unix_ms: u64,
    sample_count: usize,
    successful_sample_count: usize,
    strict_cpu_z_content: bool,
    cpu_z_content_expected: bool,
    cpu_z_content_passed: bool,
    production_default_route: PublicRouteReport,
    ycr_commit_performed: bool,
    stage2_executed: bool,
    classification_mapping: Vec<ClassificationMappingReport>,
    field_contract_ids: Vec<String>,
    custom_field_ids: Vec<String>,
    samples: Vec<SampleReport>,
}

#[derive(Debug, Serialize)]
struct PublicRouteReport {
    channel_id: String,
    model_id: String,
}

impl From<&LlmToolboxRoute> for PublicRouteReport {
    fn from(route: &LlmToolboxRoute) -> Self {
        Self {
            channel_id: route.channel_id.clone(),
            model_id: route.model_id.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct ClassificationMappingReport {
    classification_id: String,
    display_name: String,
    pipeline_id: String,
    pipeline_version: u64,
}

#[derive(Debug, Serialize)]
struct SampleReport {
    package_name: String,
    entry_id: String,
    source_fingerprint_sha256: String,
    item_count: usize,
    status: String,
    failure: Option<FailureReport>,
    facts_commit_driven: bool,
    classification_begin_driven: bool,
    completed_outcome: Option<String>,
    required_fact_count: usize,
    explicit_required_fact_count: usize,
    known_evidence_membership_valid: bool,
    classification_mapping_valid: bool,
    recovery: RecoveryReport,
    model_attempts: Vec<ModelAttemptReport>,
    searches: Vec<SearchReport>,
    fields: Vec<FieldReport>,
    classifications: Vec<ClassificationReport>,
    cpu_z_content_audit: Option<CpuZContentAuditReport>,
}

impl SampleReport {
    fn failed(
        resource: &ResourceManagerResourceInfo,
        source_fingerprint_sha256: String,
        item_count: usize,
        failure: VerificationError,
        recovery: RecoveryReport,
    ) -> Self {
        Self {
            package_name: resource.package_name.clone(),
            entry_id: resource.entry_id.clone(),
            source_fingerprint_sha256,
            item_count,
            status: "failed".to_owned(),
            failure: Some(failure.report()),
            facts_commit_driven: false,
            classification_begin_driven: false,
            completed_outcome: None,
            required_fact_count: 0,
            explicit_required_fact_count: 0,
            known_evidence_membership_valid: false,
            classification_mapping_valid: false,
            recovery,
            model_attempts: Vec::new(),
            searches: Vec::new(),
            fields: Vec::new(),
            classifications: Vec::new(),
            cpu_z_content_audit: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct FailureReport {
    phase: String,
    kind: String,
    code: String,
    diagnostic: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct RecoveryReport {
    checkpoint_roundtrips: u64,
    recovered_action_rechecks: u64,
    persisted_request_validations: u64,
    recovered_external_results: u64,
    idempotent_result_replays: u64,
    external_llm_submit_count: u64,
    external_search_submit_count: u64,
    duplicate_external_submissions: u64,
}

struct ProgressTracker {
    run_path: PathBuf,
    latest_path: PathBuf,
    run_started_at_unix_ms: u64,
    round_deadline_unix_ms: u64,
    last_state_advance_at_unix_ms: u64,
    heartbeat_count: u64,
}

#[derive(Serialize)]
struct ProgressReport<'a> {
    schema_id: &'static str,
    schema_version: u16,
    run_started_at_unix_ms: u64,
    round_deadline_unix_ms: u64,
    observed_at_unix_ms: u64,
    last_state_advance_at_unix_ms: u64,
    heartbeat_count: u64,
    sample_name: &'a str,
    phase: &'a str,
    job_id: Option<&'a str>,
    step_id: Option<&'a str>,
    state: &'a str,
    state_revision: Option<u64>,
    task_elapsed_seconds: Option<u64>,
}

impl ProgressTracker {
    fn new(report_directory: &Path, started_at_unix_ms: u64, round_timeout: Duration) -> Self {
        Self {
            run_path: report_directory.join(format!(
                "resource-stage1-workbench-progress-{started_at_unix_ms}.json"
            )),
            latest_path: report_directory.join("resource-stage1-workbench-progress-latest.json"),
            run_started_at_unix_ms: started_at_unix_ms,
            round_deadline_unix_ms: started_at_unix_ms
                .saturating_add(u64::try_from(round_timeout.as_millis()).unwrap_or(u64::MAX)),
            last_state_advance_at_unix_ms: started_at_unix_ms,
            heartbeat_count: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        sample_name: &str,
        phase: &str,
        job_id: Option<&str>,
        step_id: Option<&str>,
        state: &str,
        state_revision: Option<u64>,
        task_started: Option<Instant>,
        advanced: bool,
    ) {
        let observed_at_unix_ms = now_unix_ms();
        if advanced {
            self.last_state_advance_at_unix_ms = observed_at_unix_ms;
        } else {
            self.heartbeat_count = self.heartbeat_count.saturating_add(1);
        }
        let report = ProgressReport {
            schema_id: "yichen.verify.resource_stage1_workbench_progress",
            schema_version: 1,
            run_started_at_unix_ms: self.run_started_at_unix_ms,
            round_deadline_unix_ms: self.round_deadline_unix_ms,
            observed_at_unix_ms,
            last_state_advance_at_unix_ms: self.last_state_advance_at_unix_ms,
            heartbeat_count: self.heartbeat_count,
            sample_name,
            phase,
            job_id,
            step_id,
            state,
            state_revision,
            task_elapsed_seconds: task_started.map(|started| started.elapsed().as_secs()),
        };
        write_json_atomic(&self.run_path, &report);
        write_json_atomic(&self.latest_path, &report);
        println!(
            "stage1_progress sample={sample_name:?} phase={phase} state={state} job={} step={} elapsed_seconds={} last_advance_unix_ms={}",
            job_id.unwrap_or("-"),
            step_id.unwrap_or("-"),
            report.task_elapsed_seconds.unwrap_or(0),
            self.last_state_advance_at_unix_ms,
        );
    }
}

#[derive(Debug, Serialize)]
struct SearchReport {
    step_id: String,
    target_scope: String,
    item_id: Option<String>,
    query_index: u32,
    query: String,
    completed: bool,
    provider: Option<String>,
    result_count: usize,
    result_urls: Vec<String>,
}

#[derive(Debug, Serialize)]
struct ModelAttemptReport {
    phase: String,
    step_id: String,
    accepted: bool,
    diagnostic_kind: Option<String>,
    diagnostic_field_paths: Vec<String>,
}

#[derive(Debug, Serialize)]
struct FieldReport {
    scope: String,
    item_id: Option<String>,
    field_id: String,
    status: String,
    values: Vec<Value>,
    evidence_urls: Vec<String>,
    provenance: String,
}

#[derive(Debug, Serialize)]
struct ClassificationReport {
    item_id: String,
    status: String,
    classification_id: Option<String>,
    confidence_basis_points: Option<u16>,
    evidence_urls: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum CpuZContentDisposition {
    KnownCorrect,
    LegitimateNotAvailable,
    SafeRed,
    DangerousBlack,
}

#[derive(Debug, Serialize)]
struct CpuZContentCheck {
    check_id: String,
    field_id: String,
    item_id: Option<String>,
    required_fact: bool,
    status: Option<String>,
    disposition: CpuZContentDisposition,
    reason_code: String,
    values: Vec<Value>,
    evidence_urls: Vec<String>,
}

#[derive(Debug, Serialize)]
struct CpuZContentAuditReport {
    field_profile: &'static str,
    passed: bool,
    expected_item_id: Option<String>,
    expected_field_ids: Vec<String>,
    observed_field_ids: Vec<String>,
    missing_field_ids: Vec<String>,
    unexpected_field_ids: Vec<String>,
    wrong_scope_field_ids: Vec<String>,
    known_correct_count: usize,
    legitimate_not_available_count: usize,
    safe_red_count: usize,
    dangerous_black_count: usize,
    checks: Vec<CpuZContentCheck>,
}

#[derive(Debug, Clone)]
struct CpuZFieldObservation {
    status: ResourceIndexFieldValueStatus,
    values: Vec<Value>,
    evidence_urls: Vec<String>,
}

#[derive(Debug, Clone)]
struct CpuZClassificationObservation {
    item_id: String,
    status: ResourceIndexFieldValueStatus,
    classification_id: Option<String>,
    evidence_urls: Vec<String>,
}

#[derive(Debug, Clone)]
struct CpuZContentAuditInput {
    item_ids: Vec<String>,
    required_facts: BTreeSet<(Option<String>, String)>,
    fields: BTreeMap<(Option<String>, String), CpuZFieldObservation>,
    classifications: Vec<CpuZClassificationObservation>,
}

struct StageRunResult {
    checkpoint: ResourceStagedIndexCheckpoint,
    recovery: RecoveryReport,
    facts_commit_driven: bool,
    classification_begin_driven: bool,
    classification_launches: Vec<ResourceStagedPipelineLaunch>,
    outcome: ResourceStagedIndexOutcome,
}

struct StageRunFailure {
    checkpoint: ResourceStagedIndexCheckpoint,
    recovery: RecoveryReport,
    error: VerificationError,
}

struct SidecarClient {
    child: Child,
    input: BufWriter<ChildStdin>,
    output: Receiver<io::Result<Option<String>>>,
    next_request: u64,
    _stdout_drain: thread::JoinHandle<()>,
    _stderr_drain: thread::JoinHandle<io::Result<u64>>,
}

fn drain_stdout(output: ChildStdout, sender: mpsc::Sender<io::Result<Option<String>>>) {
    let mut reader = BufReader::new(output);
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => {
                let _ = sender.send(Ok(None));
                break;
            }
            Ok(_) => {
                if sender.send(Ok(Some(line))).is_err() {
                    break;
                }
            }
            Err(error) => {
                let _ = sender.send(Err(error));
                break;
            }
        }
    }
}

impl SidecarClient {
    fn start(
        repository_root: &Path,
        data_root: &Path,
        resource_root: &Path,
    ) -> Result<Self, VerificationError> {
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
            .map_err(|_| {
                VerificationError::new(
                    "workbench_bootstrap",
                    "availability",
                    "verify.workbench_process_spawn_failed",
                )
            })?;
        let input = child.stdin.take().ok_or_else(|| {
            VerificationError::new(
                "workbench_bootstrap",
                "availability",
                "verify.workbench_stdin_unavailable",
            )
        })?;
        let output = child.stdout.take().ok_or_else(|| {
            VerificationError::new(
                "workbench_bootstrap",
                "availability",
                "verify.workbench_stdout_unavailable",
            )
        })?;
        let (output_sender, output_receiver) = mpsc::channel();
        let stdout_drain = thread::spawn(move || drain_stdout(output, output_sender));
        let mut stderr = child.stderr.take().ok_or_else(|| {
            VerificationError::new(
                "workbench_bootstrap",
                "availability",
                "verify.workbench_stderr_unavailable",
            )
        })?;
        let stderr_drain = thread::spawn(move || io::copy(&mut stderr, &mut io::sink()));
        let mut client = Self {
            child,
            input: BufWriter::new(input),
            output: output_receiver,
            next_request: 1,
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
            return Err(VerificationError::new(
                "workbench_bootstrap",
                "availability",
                stable_frame_code(&accepted, "verify.workbench_authentication_failed"),
            ));
        }
        Ok(client)
    }

    fn request(&mut self, operation: &str, payload: Value) -> Result<Value, VerificationError> {
        let request_id = format!("verify-{}", self.next_request);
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
        let encoded = serde_json::to_vec(&frame).map_err(|_| {
            VerificationError::new(
                "workbench_protocol",
                "format",
                "verify.workbench_request_encode_failed",
            )
        })?;
        let protocol_encoded_bytes = python_ascii_json_size(&encoded);
        if protocol_encoded_bytes.saturating_add(1) > SIDECAR_MAX_REQUEST_BYTES {
            return Err(VerificationError::new(
                "workbench_protocol",
                "context",
                "sidecar.request_too_large",
            )
            .with_diagnostic(format!(
                "utf8_bytes={}; protocol_ascii_bytes={}; protocol_limit={SIDECAR_MAX_REQUEST_BYTES}",
                encoded.len().saturating_add(1),
                protocol_encoded_bytes.saturating_add(1),
            )));
        }
        self.input.write_all(&encoded).map_err(|_| {
            VerificationError::new(
                "workbench_protocol",
                "availability",
                "verify.workbench_request_write_failed",
            )
        })?;
        self.input.write_all(b"\n").map_err(|_| {
            VerificationError::new(
                "workbench_protocol",
                "availability",
                "verify.workbench_request_write_failed",
            )
        })?;
        self.input.flush().map_err(|_| {
            VerificationError::new(
                "workbench_protocol",
                "availability",
                "verify.workbench_request_write_failed",
            )
        })?;
        let deadline = Instant::now() + SIDECAR_FRAME_TIMEOUT;
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(VerificationError::new(
                    "workbench_protocol",
                    "timeout",
                    "verify.workbench_response_timeout",
                ));
            };
            let frame = self.read_frame("workbench_protocol", remaining)?;
            if frame.get("request_id").and_then(Value::as_str) != Some(request_id.as_str()) {
                continue;
            }
            match frame.get("type").and_then(Value::as_str) {
                Some("event") => continue,
                Some("result") => {
                    return frame.get("payload").cloned().ok_or_else(|| {
                        VerificationError::new(
                            "workbench_protocol",
                            "format",
                            "verify.workbench_result_payload_missing",
                        )
                    });
                }
                Some("failure") => {
                    let code = stable_frame_code(&frame, "verify.workbench_request_failed");
                    return Err(VerificationError::new(
                        "workbench_protocol",
                        external_failure_kind(&code),
                        code,
                    ));
                }
                _ => {
                    return Err(VerificationError::new(
                        "workbench_protocol",
                        "format",
                        "verify.workbench_frame_invalid",
                    ));
                }
            }
        }
    }

    fn read_frame(
        &mut self,
        phase: &'static str,
        timeout: Duration,
    ) -> Result<Value, VerificationError> {
        let line = match self.output.recv_timeout(timeout) {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => {
                return Err(VerificationError::new(
                    phase,
                    "availability",
                    "verify.workbench_process_exited",
                ));
            }
            Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => {
                return Err(VerificationError::new(
                    phase,
                    "availability",
                    "verify.workbench_response_read_failed",
                ));
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(VerificationError::new(
                    phase,
                    "timeout",
                    "verify.workbench_response_timeout",
                ));
            }
        };
        serde_json::from_str(&line).map_err(|_| {
            VerificationError::new(phase, "format", "verify.workbench_response_invalid")
        })
    }

    fn submit_and_wait(
        &mut self,
        request: &yichen_contracts::LlmToolboxSubmitRequest,
        timeout: Duration,
        sample_name: &str,
        progress: &mut ProgressTracker,
        round_deadline: Instant,
        progress_interval: Duration,
    ) -> Result<Value, VerificationError> {
        let phase = work_phase(&request.step_id);
        if Instant::now() >= round_deadline {
            return Err(VerificationError::new(
                "round",
                "timeout",
                "verify.stage1_round_timeout",
            ));
        }
        progress.record(
            sample_name,
            phase,
            Some(&request.job_id),
            Some(&request.step_id),
            "submitting",
            None,
            None,
            true,
        );
        let payload = serde_json::to_value(request).map_err(|_| {
            VerificationError::new("llm_submit", "format", "verify.llm_request_encode_failed")
        })?;
        let submission = serde_json::from_value::<LlmToolboxSubmission>(
            self.request("llm.submit", payload)
                .map_err(|error| rephase(error, "llm_submit"))?,
        )
        .map_err(|_| {
            VerificationError::new("llm_submit", "format", "verify.llm_submission_invalid")
        })?;
        let task_started = Instant::now();
        let deadline = task_started + timeout;
        let mut last_heartbeat = task_started;
        progress.record(
            sample_name,
            phase,
            Some(&submission.job_id),
            Some(&submission.step_id),
            "submitted",
            None,
            Some(task_started),
            true,
        );
        loop {
            let now = Instant::now();
            if now >= round_deadline {
                self.cancel_submission(&submission);
                progress.record(
                    sample_name,
                    phase,
                    Some(&submission.job_id),
                    Some(&submission.step_id),
                    "round_timeout_cancelled",
                    None,
                    Some(task_started),
                    true,
                );
                return Err(VerificationError::new(
                    "round",
                    "timeout",
                    "verify.stage1_round_timeout",
                )
                .with_diagnostic(format!(
                    "job_id={}; step_id={}; elapsed_seconds={}",
                    submission.job_id,
                    submission.step_id,
                    task_started.elapsed().as_secs(),
                )));
            }
            if now >= deadline {
                self.cancel_submission(&submission);
                progress.record(
                    sample_name,
                    phase,
                    Some(&submission.job_id),
                    Some(&submission.step_id),
                    "job_timeout_cancelled",
                    None,
                    Some(task_started),
                    true,
                );
                return Err(VerificationError::new(
                    "llm_poll",
                    "timeout",
                    "verify.llm_poll_timeout",
                )
                .with_diagnostic(format!(
                    "job_id={}; step_id={}; elapsed_seconds={}",
                    submission.job_id,
                    submission.step_id,
                    task_started.elapsed().as_secs(),
                )));
            }
            let poll = serde_json::from_value::<LlmToolboxPollResult>(
                self.request(
                    "llm.poll",
                    json!({
                        "job_id": submission.job_id,
                        "step_id": submission.step_id,
                    }),
                )
                .map_err(|error| rephase(error, "llm_poll"))?,
            )
            .map_err(|_| {
                VerificationError::new("llm_poll", "format", "verify.llm_poll_result_invalid")
            })?;
            match poll.state {
                LlmToolboxPollState::Pending => {
                    if last_heartbeat.elapsed() >= progress_interval {
                        progress.record(
                            sample_name,
                            phase,
                            Some(&submission.job_id),
                            Some(&submission.step_id),
                            "pending_heartbeat",
                            None,
                            Some(task_started),
                            false,
                        );
                        last_heartbeat = Instant::now();
                    }
                    thread::sleep(Duration::from_millis(250));
                }
                LlmToolboxPollState::Succeeded => {
                    progress.record(
                        sample_name,
                        phase,
                        Some(&submission.job_id),
                        Some(&submission.step_id),
                        "succeeded",
                        None,
                        Some(task_started),
                        true,
                    );
                    return poll.output.ok_or_else(|| {
                        VerificationError::new("llm_poll", "format", "verify.llm_output_missing")
                    });
                }
                LlmToolboxPollState::Failed => {
                    let code = poll
                        .error
                        .as_ref()
                        .map(|error| error.code.clone())
                        .unwrap_or_else(|| "verify.llm_execution_failed".to_owned());
                    progress.record(
                        sample_name,
                        phase,
                        Some(&submission.job_id),
                        Some(&submission.step_id),
                        "failed",
                        None,
                        Some(task_started),
                        true,
                    );
                    return Err(VerificationError::new(
                        "llm_poll",
                        external_failure_kind(&code),
                        code,
                    ));
                }
                LlmToolboxPollState::Cancelled => {
                    progress.record(
                        sample_name,
                        phase,
                        Some(&submission.job_id),
                        Some(&submission.step_id),
                        "cancelled",
                        None,
                        Some(task_started),
                        true,
                    );
                    return Err(VerificationError::new(
                        "llm_poll",
                        "cancelled",
                        "verify.llm_execution_cancelled",
                    ));
                }
            }
        }
    }

    fn cancel_submission(&mut self, submission: &LlmToolboxSubmission) {
        let _ = self.request(
            "llm.cancel",
            json!({
                "job_id": submission.job_id,
                "step_id": submission.step_id,
            }),
        );
    }

    fn web_search(
        &mut self,
        request: &yichen_contracts::LlmWebSearchRequest,
    ) -> Result<LlmWebSearchResult, VerificationError> {
        let payload = serde_json::to_value(request).map_err(|_| {
            VerificationError::new(
                "web_search",
                "format",
                "verify.web_search_request_encode_failed",
            )
        })?;
        let result = serde_json::from_value::<LlmWebSearchResult>(
            self.request("llm.web_search", payload)
                .map_err(|error| rephase(error, "web_search"))?,
        )
        .map_err(|_| {
            VerificationError::new("web_search", "format", "verify.web_search_result_invalid")
        })?;
        result.validate().map_err(|_| {
            VerificationError::new(
                "web_search",
                "format",
                "verify.web_search_result_contract_invalid",
            )
        })?;
        Ok(result)
    }

    fn shutdown(&mut self) {
        let _ = self.write_frame(&json!({
            "type": "shutdown",
            "protocol_version": SIDECAR_PROTOCOL_VERSION,
        }));
        self.wait_or_kill(SIDECAR_SHUTDOWN_TIMEOUT);
    }

    fn write_frame(&mut self, frame: &Value) -> Result<(), VerificationError> {
        serde_json::to_writer(&mut self.input, frame).map_err(|_| {
            VerificationError::new(
                "workbench_protocol",
                "format",
                "verify.workbench_frame_encode_failed",
            )
        })?;
        self.input.write_all(b"\n").map_err(|_| {
            VerificationError::new(
                "workbench_protocol",
                "availability",
                "verify.workbench_frame_write_failed",
            )
        })?;
        self.input.flush().map_err(|_| {
            VerificationError::new(
                "workbench_protocol",
                "availability",
                "verify.workbench_frame_write_failed",
            )
        })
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
        if self.child.try_wait().ok().flatten().is_some() {
            return;
        }
        let _ = self.write_frame(&json!({
            "type": "shutdown",
            "protocol_version": SIDECAR_PROTOCOL_VERSION,
        }));
        self.wait_or_kill(SIDECAR_SHUTDOWN_TIMEOUT);
    }
}

#[derive(Default)]
struct ExternalLedger {
    llm_outputs: BTreeMap<String, CachedLlmOutput>,
    search_outputs: BTreeMap<String, CachedSearchOutput>,
    llm_submit_counts: BTreeMap<String, u64>,
    search_submit_counts: BTreeMap<String, u64>,
}

struct CachedLlmOutput {
    request: yichen_contracts::LlmToolboxSubmitRequest,
    output: Value,
}

struct CachedSearchOutput {
    request: yichen_contracts::LlmWebSearchRequest,
    result: LlmWebSearchResult,
}

impl ExternalLedger {
    #[allow(clippy::too_many_arguments)]
    fn llm(
        &mut self,
        client: &mut SidecarClient,
        request: &yichen_contracts::LlmToolboxSubmitRequest,
        timeout: Duration,
        sample_name: &str,
        progress: &mut ProgressTracker,
        round_deadline: Instant,
        progress_interval: Duration,
    ) -> Result<Value, VerificationError> {
        let key = llm_external_key(request);
        if let Some(cached) = self.llm_outputs.get(&key) {
            if cached.request != *request {
                return Err(VerificationError::new(
                    work_phase(&request.step_id),
                    "idempotency",
                    "verify.recovered_llm_request_drift",
                ));
            }
            progress.record(
                sample_name,
                work_phase(&request.step_id),
                Some(&request.job_id),
                Some(&request.step_id),
                "recovered_result_cache_hit",
                None,
                None,
                true,
            );
            return Ok(cached.output.clone());
        }
        *self.llm_submit_counts.entry(key.clone()).or_default() += 1;
        let output = client.submit_and_wait(
            request,
            timeout,
            sample_name,
            progress,
            round_deadline,
            progress_interval,
        )?;
        self.llm_outputs.insert(
            key,
            CachedLlmOutput {
                request: request.clone(),
                output: output.clone(),
            },
        );
        Ok(output)
    }

    #[allow(clippy::too_many_arguments)]
    fn search(
        &mut self,
        client: &mut SidecarClient,
        job_id: &str,
        step_id: &str,
        request: &yichen_contracts::LlmWebSearchRequest,
        sample_name: &str,
        progress: &mut ProgressTracker,
        round_deadline: Instant,
    ) -> Result<LlmWebSearchResult, VerificationError> {
        let key = search_external_key(job_id, step_id);
        if let Some(cached) = self.search_outputs.get(&key) {
            if cached.request != *request {
                return Err(VerificationError::new(
                    "web_search",
                    "idempotency",
                    "verify.recovered_search_request_drift",
                ));
            }
            progress.record(
                sample_name,
                "web_search",
                Some(job_id),
                Some(step_id),
                "recovered_result_cache_hit",
                None,
                None,
                true,
            );
            return Ok(cached.result.clone());
        }
        if Instant::now() >= round_deadline {
            return Err(VerificationError::new(
                "round",
                "timeout",
                "verify.stage1_round_timeout",
            ));
        }
        progress.record(
            sample_name,
            "web_search",
            Some(job_id),
            Some(step_id),
            "submitting",
            None,
            None,
            true,
        );
        *self.search_submit_counts.entry(key.clone()).or_default() += 1;
        let result = client.web_search(request)?;
        progress.record(
            sample_name,
            "web_search",
            Some(job_id),
            Some(step_id),
            "succeeded",
            None,
            None,
            true,
        );
        self.search_outputs.insert(
            key,
            CachedSearchOutput {
                request: request.clone(),
                result: result.clone(),
            },
        );
        Ok(result)
    }

    fn duplicate_submission_count(&self) -> u64 {
        self.llm_submit_counts
            .values()
            .chain(self.search_submit_counts.values())
            .map(|count| count.saturating_sub(1))
            .sum()
    }
}

#[test]
#[ignore = "requires explicit sample/config roots and real Workbench providers"]
fn real_stage1_uses_workbench_without_exposing_credentials() {
    let started_at_unix_ms = now_unix_ms();
    let repository_root = repository_root();
    let sample_root = required_absolute_directory(SAMPLE_ROOT_ENV);
    let workbench_data_root = required_absolute_directory(WORKBENCH_DATA_ROOT_ENV);
    let report_directory = env::var_os(REPORT_DIRECTORY_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| repository_root.join("runtime_state"));
    assert!(
        report_directory.is_absolute(),
        "{REPORT_DIRECTORY_ENV} must identify an absolute directory"
    );
    fs::create_dir_all(&report_directory).expect("create credential-safe report directory");
    let workbench_resource_root = env::var_os(WORKBENCH_RESOURCE_ROOT_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| prepare_source_resource_facade(&repository_root));
    assert!(
        workbench_resource_root.is_absolute() && workbench_resource_root.is_dir(),
        "{WORKBENCH_RESOURCE_ROOT_ENV} must identify an absolute directory"
    );
    let job_timeout = Duration::from_secs(env_u64(JOB_TIMEOUT_ENV, 300).max(1));
    let round_timeout = Duration::from_secs(env_u64(ROUND_TIMEOUT_ENV, 1_200).max(1));
    let progress_interval = Duration::from_secs(env_u64(PROGRESS_INTERVAL_ENV, 10).clamp(1, 60));
    let round_started = Instant::now();
    let round_deadline = round_started + round_timeout;
    let report_path = report_directory.join(format!(
        "resource-stage1-workbench-{started_at_unix_ms}.json"
    ));
    let mut progress = ProgressTracker::new(&report_directory, started_at_unix_ms, round_timeout);
    progress.record(
        "-",
        "bootstrap",
        None,
        None,
        "starting",
        None,
        Some(round_started),
        true,
    );
    let max_output_tokens =
        u32::try_from(env_u64(MAX_OUTPUT_TOKENS_ENV, 16_384)).expect("token limit fits u32");
    let strict_cpu_z_content = strict_cpu_z_content_mode();

    let mut resources = discover_samples(&sample_root, started_at_unix_ms);
    assert_eq!(
        resources.len(),
        EXPECTED_SAMPLE_COUNT,
        "the real Stage 1 fixture must contain exactly four discovered YCR resources"
    );
    assert_expected_samples(&resources);
    if let Some(only_sample) = env::var_os(ONLY_SAMPLE_ENV) {
        let only_sample = only_sample
            .into_string()
            .expect("YICHEN_STAGE1_E2E_ONLY_SAMPLE must be UTF-8");
        assert!(
            EXPECTED_SAMPLE_NAMES.contains(&only_sample.as_str()),
            "YICHEN_STAGE1_E2E_ONLY_SAMPLE must name one registered fixture"
        );
        resources.retain(|resource| resource.package_name == only_sample);
        assert_eq!(
            resources.len(),
            1,
            "the requested fixture must be discovered"
        );
    }
    let expected_run_count = resources.len();
    let cpu_z_content_expected = resources
        .iter()
        .any(|resource| resource.package_name.eq_ignore_ascii_case("cpuz"));
    let custom_fields = load_custom_fields();
    let field_contracts = compile_resource_fact_field_contracts(&custom_fields)
        .expect("valid Stage 1 field contracts");
    let pipeline_root = env::var_os(PIPELINE_ROOT_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| repository_root.clone());
    let pipeline_catalog = load_resource_index_pipeline_registry(&pipeline_root)
        .expect("load current registered classification pipelines")
        .catalog;
    let (classification_options, pipeline_bindings, mapping_report) =
        classification_mapping(&pipeline_catalog);

    let mut client = SidecarClient::start(
        &repository_root,
        &workbench_data_root,
        &workbench_resource_root,
    )
    .unwrap_or_else(|error| panic!("credential-safe Workbench bootstrap failed: {error}"));
    let route_catalog = serde_json::from_value::<LlmToolboxRouteCatalogSnapshot>(
        client
            .request("llm.route_catalog", json!({}))
            .unwrap_or_else(|error| panic!("route catalog unavailable: {error}")),
    )
    .expect("valid Workbench route catalog");
    route_catalog
        .validate()
        .expect("Workbench route catalog contract");
    let default_route = route_catalog
        .default_chat_route
        .clone()
        .expect("Workbench default chat route");
    let routes = ResourceStagedIndexRouteSnapshot {
        query_plan: default_route.clone(),
        fact_values: default_route.clone(),
        classification: default_route.clone(),
    };
    progress.record(
        "-",
        "bootstrap",
        None,
        None,
        "ready",
        None,
        Some(round_started),
        true,
    );

    let mut sample_reports = Vec::with_capacity(resources.len());
    let mut round_expired = false;
    for (ordinal, resource) in resources.iter().enumerate() {
        if round_expired || Instant::now() >= round_deadline {
            round_expired = true;
            progress.record(
                &resource.package_name,
                "round",
                None,
                None,
                "not_started_round_timeout",
                None,
                Some(round_started),
                true,
            );
            sample_reports.push(SampleReport::failed(
                resource,
                "0".repeat(64),
                resource.items.len(),
                VerificationError::new(
                    "round",
                    "timeout",
                    "verify.stage1_not_started_round_timeout",
                ),
                RecoveryReport::default(),
            ));
            continue;
        }
        progress.record(
            &resource.package_name,
            "mechanical_prepare",
            None,
            None,
            "starting",
            None,
            Some(round_started),
            true,
        );
        let inspected_at_unix_ms = now_unix_ms().max(started_at_unix_ms.saturating_add(1));
        let rediscovery_input = match prepare_resource_item_rediscovery_input(resource) {
            Ok(input) => input,
            Err(error) => {
                sample_reports.push(SampleReport::failed(
                    resource,
                    "0".repeat(64),
                    0,
                    VerificationError::new(
                        "mechanical_prepare",
                        "contract",
                        "verify.mechanical_rediscovery_input_invalid",
                    )
                    .with_diagnostic(format!("kind={:?}", error.kind())),
                    RecoveryReport::default(),
                ));
                continue;
            }
        };
        let projection = match discover_resource_item_candidates_with_fingerprint(
            &rediscovery_input,
            inspected_at_unix_ms,
        ) {
            Ok(projection) => projection,
            Err(error) => {
                sample_reports.push(SampleReport::failed(
                    resource,
                    "0".repeat(64),
                    0,
                    diagnose_mechanical_failure(resource, inspected_at_unix_ms, error.kind()),
                    RecoveryReport::default(),
                ));
                continue;
            }
        };
        let mechanical_input = mechanical_input(&projection.resource);
        let start = ResourceStagedIndexStart {
            run_id: format!("stage1-real-{}-{}", ordinal + 1, started_at_unix_ms),
            attempt_generation: 1,
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            source_fingerprint: projection.source_fingerprint.clone(),
            credential_revision: projection.resource.credential_revision,
            fact_snapshot_revision: projection
                .resource
                .index_stage
                .fact_snapshot
                .as_ref()
                .map_or(1, |snapshot| snapshot.revision.saturating_add(1)),
            fact_generation: projection
                .resource
                .index_stage
                .fact_snapshot
                .as_ref()
                .map_or(1, |snapshot| snapshot.generation.saturating_add(1)),
            mechanical_input,
            field_contracts: field_contracts.clone(),
            classification_options: classification_options.clone(),
            classification_pipeline_bindings: pipeline_bindings.clone(),
            prompt_catalog: yichen_contracts::default_resource_index_prompt_catalog(),
            operator_prompt: String::new(),
            max_output_tokens,
            routes: routes.clone(),
        };
        let checkpoint = match ResourceStagedIndexCheckpoint::new_stage1(start.clone()) {
            Ok(checkpoint) => checkpoint,
            Err(error) => {
                sample_reports.push(SampleReport::failed(
                    &projection.resource,
                    projection.source_fingerprint,
                    projection.resource.items.len(),
                    VerificationError::new("checkpoint_start", "context", error.code()),
                    RecoveryReport::default(),
                ));
                continue;
            }
        };
        let mut ledger = ExternalLedger::default();
        let first_attempt = drive_checkpoint(
            checkpoint,
            &mut client,
            &mut ledger,
            job_timeout,
            &resource.package_name,
            &mut progress,
            round_deadline,
            progress_interval,
        );
        match first_attempt {
            Ok(result) => sample_reports.push(build_success_report(
                &projection.resource,
                projection.source_fingerprint,
                result,
                &mapping_report,
            )),
            Err(failure) => {
                round_expired = failure.error.code == "verify.stage1_round_timeout";
                let model_attempts = model_attempt_reports(&failure.checkpoint);
                let searches = search_reports(&failure.checkpoint);
                let mut report = SampleReport::failed(
                    &projection.resource,
                    projection.source_fingerprint,
                    projection.resource.items.len(),
                    failure.error,
                    failure.recovery,
                );
                populate_failure_checkpoint_report(&mut report, &failure.checkpoint);
                report.recovery.external_llm_submit_count = ledger.llm_submit_counts.values().sum();
                report.recovery.external_search_submit_count =
                    ledger.search_submit_counts.values().sum();
                report.recovery.duplicate_external_submissions =
                    ledger.duplicate_submission_count();
                report.model_attempts = model_attempts;
                report.searches = searches;
                sample_reports.push(report);
            }
        }
        progress.record(
            &resource.package_name,
            "sample",
            None,
            None,
            sample_reports
                .last()
                .map_or("missing_report", |report| report.status.as_str()),
            None,
            Some(round_started),
            true,
        );
    }
    client.shutdown();

    let successful_sample_count = sample_reports
        .iter()
        .filter(|sample| sample.status == "completed")
        .count();
    let cpu_z_content_passed = !cpu_z_content_expected
        || sample_reports.iter().any(|sample| {
            sample.package_name.eq_ignore_ascii_case("cpuz")
                && sample
                    .cpu_z_content_audit
                    .as_ref()
                    .is_some_and(|audit| audit.passed)
        });
    let completed_at_unix_ms = now_unix_ms();
    let report = VerificationReport {
        schema_id: "yichen.verify.resource_stage1_workbench",
        schema_version: 3,
        started_at_unix_ms,
        completed_at_unix_ms,
        sample_count: sample_reports.len(),
        successful_sample_count,
        strict_cpu_z_content,
        cpu_z_content_expected,
        cpu_z_content_passed,
        production_default_route: PublicRouteReport::from(&default_route),
        ycr_commit_performed: false,
        stage2_executed: false,
        classification_mapping: mapping_report,
        field_contract_ids: field_contracts
            .iter()
            .map(|field| field.field_id.clone())
            .collect(),
        custom_field_ids: custom_fields
            .iter()
            .map(|field| field.field_id.clone())
            .collect(),
        samples: sample_reports,
    };
    write_report(&report_path, &report);
    write_report(
        &report_directory.join("resource-stage1-workbench-latest.json"),
        &report,
    );
    println!("stage1_report={}", report_path.display());
    println!(
        "stage1_samples={}/{}",
        successful_sample_count, expected_run_count
    );
    progress.record(
        "-",
        "round",
        None,
        None,
        if successful_sample_count == expected_run_count {
            "completed"
        } else if round_expired {
            "round_timeout"
        } else {
            "completed_with_failures"
        },
        None,
        Some(round_started),
        true,
    );
    assert_eq!(
        successful_sample_count, expected_run_count,
        "real Stage 1 verification failed; inspect the credential-safe runtime_state report"
    );
    if strict_cpu_z_content && cpu_z_content_expected {
        assert!(
            cpu_z_content_passed,
            "CPU-Z content verification failed; inspect cpu_z_content_audit in the credential-safe report"
        );
    }
}

#[test]
#[ignore = "requires the explicit copied four-resource sample root"]
fn real_stage1_mechanical_preflight_uses_only_public_discovery() {
    let sample_root = required_absolute_directory(SAMPLE_ROOT_ENV);
    let now = now_unix_ms();
    let resources = discover_samples(&sample_root, now);
    assert_eq!(resources.len(), EXPECTED_SAMPLE_COUNT);
    assert_expected_samples(&resources);
    let failures = resources
        .iter()
        .filter_map(|resource| {
            let input = match prepare_resource_item_rediscovery_input(resource) {
                Ok(input) => input,
                Err(error) => {
                    return Some((resource.package_name.clone(), error.kind()));
                }
            };
            discover_resource_item_candidates_with_fingerprint(&input, now.saturating_add(1))
                .err()
                .map(|error| (resource.package_name.clone(), error.kind()))
        })
        .collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "mechanical discovery failures: {failures:?}"
    );
}

fn diagnose_mechanical_failure(
    _resource: &ResourceManagerResourceInfo,
    _inspected_at_unix_ms: u64,
    kind: yichen_resource::ResourceItemDiscoveryErrorKind,
) -> VerificationError {
    VerificationError::new(
        "mechanical_discovery",
        "context",
        "verify.mechanical_discovery_failed",
    )
    .with_diagnostic(format!("kind={kind:?}"))
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
fn drive_checkpoint(
    mut checkpoint: ResourceStagedIndexCheckpoint,
    client: &mut SidecarClient,
    ledger: &mut ExternalLedger,
    timeout: Duration,
    sample_name: &str,
    progress: &mut ProgressTracker,
    round_deadline: Instant,
    progress_interval: Duration,
) -> Result<StageRunResult, StageRunFailure> {
    let mut recovery = RecoveryReport::default();
    let mut facts_commit_driven = false;
    let mut classification_begin_driven = false;
    let mut classification_launches = Vec::new();
    loop {
        if Instant::now() >= round_deadline {
            progress.record(
                sample_name,
                "round",
                Some(&checkpoint.run_id),
                checkpoint
                    .work
                    .get(checkpoint.current_work_index as usize)
                    .map(|work| work.step_id.as_str()),
                "round_timeout",
                Some(checkpoint.state_revision),
                None,
                true,
            );
            return Err(StageRunFailure {
                checkpoint,
                recovery,
                error: VerificationError::new("round", "timeout", "verify.stage1_round_timeout"),
            });
        }
        checkpoint = match checkpoint
            .encode()
            .and_then(|value| ResourceStagedIndexCheckpoint::decode(&value))
        {
            Ok(resumed) => {
                recovery.checkpoint_roundtrips = recovery.checkpoint_roundtrips.saturating_add(1);
                resumed
            }
            Err(error) => {
                return Err(StageRunFailure {
                    checkpoint,
                    recovery,
                    error: VerificationError::new("checkpoint_resume", "format", error.code()),
                });
            }
        };
        let action = match checkpoint.next_action() {
            Ok(action) => action,
            Err(error) => {
                return Err(StageRunFailure {
                    error: checkpoint_failure(&checkpoint, error.code()),
                    checkpoint,
                    recovery,
                });
            }
        };
        let expected_recovered_action = action.clone();
        match action {
            ResourceStagedIndexAction::SubmitLlm {
                expected_state_revision,
                step_id,
                request,
                ..
            } => {
                if let Err(error) = checkpoint.validate_persisted_invocation_request(&request) {
                    return Err(StageRunFailure {
                        checkpoint,
                        recovery,
                        error: VerificationError::new(
                            work_phase(&step_id),
                            "idempotency",
                            error.code(),
                        ),
                    });
                }
                recovery.persisted_request_validations =
                    recovery.persisted_request_validations.saturating_add(1);
                let output = match ledger.llm(
                    client,
                    &request,
                    timeout,
                    sample_name,
                    progress,
                    round_deadline,
                    progress_interval,
                ) {
                    Ok(output) => output,
                    Err(error) => {
                        let error = classify_external_for_work(&step_id, &checkpoint, error);
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error,
                        });
                    }
                };
                checkpoint = match checkpoint
                    .encode()
                    .and_then(|value| ResourceStagedIndexCheckpoint::decode(&value))
                {
                    Ok(resumed) => {
                        recovery.checkpoint_roundtrips =
                            recovery.checkpoint_roundtrips.saturating_add(1);
                        resumed
                    }
                    Err(error) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                "checkpoint_resume_after_llm_accept",
                                "format",
                                error.code(),
                            ),
                        });
                    }
                };
                let recovered_action = match checkpoint.next_action() {
                    Ok(action) if action == expected_recovered_action => action,
                    Ok(_) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                work_phase(&step_id),
                                "idempotency",
                                "verify.recovered_llm_action_drift",
                            ),
                        });
                    }
                    Err(error) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                work_phase(&step_id),
                                "idempotency",
                                error.code(),
                            ),
                        });
                    }
                };
                recovery.recovered_action_rechecks =
                    recovery.recovered_action_rechecks.saturating_add(1);
                let recovered_request = match recovered_action {
                    ResourceStagedIndexAction::SubmitLlm { request, .. } => request,
                    _ => unreachable!("action equality checked"),
                };
                if let Err(error) =
                    checkpoint.validate_persisted_invocation_request(&recovered_request)
                {
                    return Err(StageRunFailure {
                        checkpoint,
                        recovery,
                        error: VerificationError::new(
                            work_phase(&step_id),
                            "idempotency",
                            error.code(),
                        ),
                    });
                }
                recovery.persisted_request_validations =
                    recovery.persisted_request_validations.saturating_add(1);
                let recovered_output = match ledger.llm(
                    client,
                    &recovered_request,
                    timeout,
                    sample_name,
                    progress,
                    round_deadline,
                    progress_interval,
                ) {
                    Ok(output) => output,
                    Err(error) => {
                        let error = classify_external_for_work(&step_id, &checkpoint, error);
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error,
                        });
                    }
                };
                recovery.recovered_external_results =
                    recovery.recovered_external_results.saturating_add(1);
                if recovered_output != output {
                    return Err(StageRunFailure {
                        checkpoint,
                        recovery,
                        error: VerificationError::new(
                            work_phase(&step_id),
                            "idempotency",
                            "verify.recovered_llm_result_drift",
                        ),
                    });
                }
                let completed_at = now_unix_ms();
                if let Err(error) = checkpoint.apply_llm_output(
                    expected_state_revision,
                    &step_id,
                    output.clone(),
                    completed_at,
                ) {
                    return Err(StageRunFailure {
                        checkpoint,
                        recovery,
                        error: VerificationError::new(work_phase(&step_id), "format", error.code()),
                    });
                }
                checkpoint = match checkpoint
                    .encode()
                    .and_then(|value| ResourceStagedIndexCheckpoint::decode(&value))
                {
                    Ok(resumed) => {
                        recovery.checkpoint_roundtrips =
                            recovery.checkpoint_roundtrips.saturating_add(1);
                        resumed
                    }
                    Err(error) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                "checkpoint_resume_after_llm_apply",
                                "format",
                                error.code(),
                            ),
                        });
                    }
                };
                match checkpoint.apply_llm_output(
                    expected_state_revision,
                    &step_id,
                    output,
                    completed_at,
                ) {
                    Ok(ResourceStagedApplyDisposition::Idempotent) => {
                        recovery.idempotent_result_replays =
                            recovery.idempotent_result_replays.saturating_add(1);
                    }
                    Ok(ResourceStagedApplyDisposition::Applied) | Err(_) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                work_phase(&step_id),
                                "idempotency",
                                "verify.llm_result_replay_not_idempotent",
                            ),
                        });
                    }
                }
            }
            ResourceStagedIndexAction::WebSearch {
                expected_state_revision,
                step_id,
                request,
            } => {
                let result = match ledger.search(
                    client,
                    &checkpoint.run_id,
                    &step_id,
                    &request,
                    sample_name,
                    progress,
                    round_deadline,
                ) {
                    Ok(result) => result,
                    Err(error) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error,
                        });
                    }
                };
                checkpoint = match checkpoint
                    .encode()
                    .and_then(|value| ResourceStagedIndexCheckpoint::decode(&value))
                {
                    Ok(resumed) => {
                        recovery.checkpoint_roundtrips =
                            recovery.checkpoint_roundtrips.saturating_add(1);
                        resumed
                    }
                    Err(error) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                "checkpoint_resume_after_search_accept",
                                "format",
                                error.code(),
                            ),
                        });
                    }
                };
                let recovered_action = match checkpoint.next_action() {
                    Ok(action) if action == expected_recovered_action => action,
                    Ok(_) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                "web_search",
                                "idempotency",
                                "verify.recovered_search_action_drift",
                            ),
                        });
                    }
                    Err(error) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                "web_search",
                                "idempotency",
                                error.code(),
                            ),
                        });
                    }
                };
                recovery.recovered_action_rechecks =
                    recovery.recovered_action_rechecks.saturating_add(1);
                let recovered_request = match recovered_action {
                    ResourceStagedIndexAction::WebSearch { request, .. } => request,
                    _ => unreachable!("action equality checked"),
                };
                let recovered_result = match ledger.search(
                    client,
                    &checkpoint.run_id,
                    &step_id,
                    &recovered_request,
                    sample_name,
                    progress,
                    round_deadline,
                ) {
                    Ok(result) => result,
                    Err(error) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error,
                        });
                    }
                };
                recovery.recovered_external_results =
                    recovery.recovered_external_results.saturating_add(1);
                if recovered_result != result {
                    return Err(StageRunFailure {
                        checkpoint,
                        recovery,
                        error: VerificationError::new(
                            "web_search",
                            "idempotency",
                            "verify.recovered_search_result_drift",
                        ),
                    });
                }
                if let Err(error) = checkpoint.apply_web_search_result(
                    expected_state_revision,
                    &step_id,
                    result.clone(),
                ) {
                    return Err(StageRunFailure {
                        checkpoint,
                        recovery,
                        error: VerificationError::new("web_search", "evidence", error.code()),
                    });
                }
                checkpoint = match checkpoint
                    .encode()
                    .and_then(|value| ResourceStagedIndexCheckpoint::decode(&value))
                {
                    Ok(resumed) => {
                        recovery.checkpoint_roundtrips =
                            recovery.checkpoint_roundtrips.saturating_add(1);
                        resumed
                    }
                    Err(error) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                "checkpoint_resume_after_search_apply",
                                "format",
                                error.code(),
                            ),
                        });
                    }
                };
                match checkpoint.apply_web_search_result(expected_state_revision, &step_id, result)
                {
                    Ok(ResourceStagedApplyDisposition::Idempotent) => {
                        recovery.idempotent_result_replays =
                            recovery.idempotent_result_replays.saturating_add(1);
                    }
                    Ok(ResourceStagedApplyDisposition::Applied) | Err(_) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                "web_search",
                                "idempotency",
                                "verify.web_search_replay_not_idempotent",
                            ),
                        });
                    }
                }
            }
            ResourceStagedIndexAction::CommitFacts {
                expected_state_revision,
                step_id,
                commit_token,
                ..
            } => {
                if let Err(error) = checkpoint.apply_facts_committed(
                    expected_state_revision,
                    &step_id,
                    &commit_token,
                ) {
                    return Err(StageRunFailure {
                        checkpoint,
                        recovery,
                        error: VerificationError::new("commit_facts", "format", error.code()),
                    });
                }
                facts_commit_driven = true;
                checkpoint = match checkpoint
                    .encode()
                    .and_then(|value| ResourceStagedIndexCheckpoint::decode(&value))
                {
                    Ok(resumed) => {
                        recovery.checkpoint_roundtrips =
                            recovery.checkpoint_roundtrips.saturating_add(1);
                        resumed
                    }
                    Err(error) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                "checkpoint_resume_after_fact_commit",
                                "format",
                                error.code(),
                            ),
                        });
                    }
                };
                match checkpoint.apply_facts_committed(
                    expected_state_revision,
                    &step_id,
                    &commit_token,
                ) {
                    Ok(ResourceStagedApplyDisposition::Idempotent) => {
                        recovery.idempotent_result_replays =
                            recovery.idempotent_result_replays.saturating_add(1);
                    }
                    Ok(ResourceStagedApplyDisposition::Applied) | Err(_) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                "commit_facts",
                                "idempotency",
                                "verify.fact_commit_replay_not_idempotent",
                            ),
                        });
                    }
                }
            }
            ResourceStagedIndexAction::BeginClassificationPipelines {
                expected_state_revision,
                step_id,
                launch_token,
                launches,
                ..
            } => {
                if let Err(error) = checkpoint.apply_classification_pipelines_started(
                    expected_state_revision,
                    &step_id,
                    &launch_token,
                ) {
                    return Err(StageRunFailure {
                        checkpoint,
                        recovery,
                        error: VerificationError::new(
                            "begin_classification_pipelines",
                            "format",
                            error.code(),
                        ),
                    });
                }
                classification_begin_driven = true;
                classification_launches = launches;
                checkpoint = match checkpoint
                    .encode()
                    .and_then(|value| ResourceStagedIndexCheckpoint::decode(&value))
                {
                    Ok(resumed) => {
                        recovery.checkpoint_roundtrips =
                            recovery.checkpoint_roundtrips.saturating_add(1);
                        resumed
                    }
                    Err(error) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                "checkpoint_resume_after_classification_begin",
                                "format",
                                error.code(),
                            ),
                        });
                    }
                };
                match checkpoint.apply_classification_pipelines_started(
                    expected_state_revision,
                    &step_id,
                    &launch_token,
                ) {
                    Ok(ResourceStagedApplyDisposition::Idempotent) => {
                        recovery.idempotent_result_replays =
                            recovery.idempotent_result_replays.saturating_add(1);
                    }
                    Ok(ResourceStagedApplyDisposition::Applied) | Err(_) => {
                        return Err(StageRunFailure {
                            checkpoint,
                            recovery,
                            error: VerificationError::new(
                                "begin_classification_pipelines",
                                "idempotency",
                                "verify.classification_begin_replay_not_idempotent",
                            ),
                        });
                    }
                }
            }
            ResourceStagedIndexAction::Completed { outcome, .. } => {
                recovery.external_llm_submit_count = ledger.llm_submit_counts.values().sum();
                recovery.external_search_submit_count = ledger.search_submit_counts.values().sum();
                recovery.duplicate_external_submissions = ledger.duplicate_submission_count();
                return Ok(StageRunResult {
                    checkpoint,
                    recovery,
                    facts_commit_driven,
                    classification_begin_driven,
                    classification_launches,
                    outcome,
                });
            }
        }
    }
}

fn build_success_report(
    resource: &ResourceManagerResourceInfo,
    source_fingerprint_sha256: String,
    result: StageRunResult,
    classification_mapping: &[ClassificationMappingReport],
) -> SampleReport {
    let snapshot = result
        .checkpoint
        .fact_snapshot
        .as_ref()
        .expect("completed Stage 1 fact snapshot");
    let search_urls = result
        .checkpoint
        .searches
        .iter()
        .filter_map(|search| search.result.as_ref())
        .flat_map(|result| result.results.iter().map(|entry| entry.url.clone()))
        .collect::<BTreeSet<_>>();
    let effective_values = effective_fact_values(snapshot);
    let explicit_required_fact_count = snapshot
        .required_facts
        .iter()
        .filter(|key| effective_values.contains_key(*key))
        .count();
    let known_evidence_membership_valid =
        snapshot.generated_values.iter().all(|fact| {
            fact.value.status != ResourceIndexFieldValueStatus::Known
                || (!fact.value.evidence_urls.is_empty()
                    && fact
                        .value
                        .evidence_urls
                        .iter()
                        .all(|url| search_urls.contains(url)))
        }) && snapshot.classifications.iter().all(|classification| {
            let effective = classification
                .human_override
                .as_ref()
                .unwrap_or(&classification.generated);
            effective.status != ResourceIndexFieldValueStatus::Known
                || (!effective.provenance.source_urls.is_empty()
                    && effective
                        .provenance
                        .source_urls
                        .iter()
                        .all(|url| search_urls.contains(url)))
        });
    let classification_mapping_valid = classification_launches_valid(
        snapshot,
        classification_mapping,
        &result.classification_launches,
    );
    let mut fields = Vec::new();
    for fact in &snapshot.script_values {
        fields.push(field_report(fact.item_id.clone(), &fact.value, "script"));
    }
    for fact in &snapshot.generated_values {
        fields.push(field_report(
            fact.item_id.clone(),
            &fact.value,
            "model_generated",
        ));
    }
    for fact in &snapshot.human_overrides {
        fields.push(field_report(
            fact.item_id.clone(),
            &fact.value,
            "human_override",
        ));
    }
    fields.sort_by(|left, right| {
        left.item_id
            .cmp(&right.item_id)
            .then_with(|| left.field_id.cmp(&right.field_id))
            .then_with(|| left.provenance.cmp(&right.provenance))
    });
    let model_attempts = model_attempt_reports(&result.checkpoint);
    let searches = search_reports(&result.checkpoint);
    let classifications = snapshot
        .classifications
        .iter()
        .map(classification_report)
        .collect();
    let cpu_z_content_audit = resource
        .package_name
        .eq_ignore_ascii_case("cpuz")
        .then(|| audit_cpu_z_content(resource, snapshot));
    let outcome = match result.outcome {
        ResourceStagedIndexOutcome::FactsCommitted => "facts_committed",
        ResourceStagedIndexOutcome::ClassificationPipelinesStarted => {
            "classification_pipelines_started"
        }
    };
    let success = result.facts_commit_driven
        && result.classification_begin_driven
        && result.outcome == ResourceStagedIndexOutcome::ClassificationPipelinesStarted
        && explicit_required_fact_count == snapshot.required_facts.len()
        && known_evidence_membership_valid
        && classification_mapping_valid
        && result.recovery.checkpoint_roundtrips > 0
        && result.recovery.recovered_action_rechecks > 0
        && result.recovery.persisted_request_validations > 0
        && result.recovery.recovered_external_results > 0
        && result.recovery.idempotent_result_replays > 0
        && result.recovery.duplicate_external_submissions == 0;
    SampleReport {
        package_name: resource.package_name.clone(),
        entry_id: resource.entry_id.clone(),
        source_fingerprint_sha256,
        item_count: resource.items.len(),
        status: if success { "completed" } else { "failed" }.to_owned(),
        failure: (!success).then(|| FailureReport {
            phase: "report_validation".to_owned(),
            kind: "contract".to_owned(),
            code: "verify.stage1_invariants_not_satisfied".to_owned(),
            diagnostic: None,
        }),
        facts_commit_driven: result.facts_commit_driven,
        classification_begin_driven: result.classification_begin_driven,
        completed_outcome: Some(outcome.to_owned()),
        required_fact_count: snapshot.required_facts.len(),
        explicit_required_fact_count,
        known_evidence_membership_valid,
        classification_mapping_valid,
        recovery: result.recovery,
        model_attempts,
        searches,
        fields,
        classifications,
        cpu_z_content_audit,
    }
}

fn populate_failure_checkpoint_report(
    report: &mut SampleReport,
    checkpoint: &ResourceStagedIndexCheckpoint,
) {
    if let Some(snapshot) = checkpoint.fact_snapshot.as_ref() {
        report.required_fact_count = snapshot.required_facts.len();
        let effective = effective_fact_values(snapshot);
        report.explicit_required_fact_count = snapshot
            .required_facts
            .iter()
            .filter(|key| effective.contains_key(*key))
            .count();
        report.fields.extend(
            snapshot
                .script_values
                .iter()
                .map(|fact| field_report(fact.item_id.clone(), &fact.value, "script")),
        );
        report.fields.extend(
            snapshot
                .generated_values
                .iter()
                .map(|fact| field_report(fact.item_id.clone(), &fact.value, "model_generated")),
        );
        report.fields.extend(
            snapshot
                .human_overrides
                .iter()
                .map(|fact| field_report(fact.item_id.clone(), &fact.value, "human_override")),
        );
        report.classifications = snapshot
            .classifications
            .iter()
            .map(classification_report)
            .collect();
    } else if let Some(values) = checkpoint.fact_values.as_ref() {
        report.required_fact_count = values.required_facts.len();
        report.explicit_required_fact_count = values
            .script_values
            .len()
            .saturating_add(values.generated_values.len());
        report.fields.extend(
            values
                .script_values
                .iter()
                .map(|fact| field_report(fact.item_id.clone(), &fact.value, "script")),
        );
        report.fields.extend(
            values
                .generated_values
                .iter()
                .map(|fact| field_report(fact.item_id.clone(), &fact.value, "model_generated")),
        );
    } else {
        let mut required = BTreeSet::new();
        let mut script = BTreeMap::new();
        let mut generated = BTreeMap::new();
        for batch in &checkpoint.fact_value_batches {
            let Some(values) = batch.values.as_ref() else {
                continue;
            };
            required.extend(values.required_facts.iter().cloned());
            for fact in &values.script_values {
                script.insert((fact.item_id.clone(), fact.value.field_id.clone()), fact);
            }
            for fact in &values.generated_values {
                generated.insert((fact.item_id.clone(), fact.value.field_id.clone()), fact);
            }
        }
        report.required_fact_count = required.len();
        report.explicit_required_fact_count = script.len().saturating_add(generated.len());
        report.fields.extend(
            script
                .into_values()
                .map(|fact| field_report(fact.item_id.clone(), &fact.value, "script")),
        );
        report.fields.extend(
            generated
                .into_values()
                .map(|fact| field_report(fact.item_id.clone(), &fact.value, "model_generated")),
        );
    }
    if report.classifications.is_empty() {
        report.classifications = checkpoint
            .classification_batches
            .iter()
            .filter_map(|batch| batch.classifications.as_ref())
            .flatten()
            .map(classification_report)
            .collect();
    }
    report.fields.sort_by(|left, right| {
        left.item_id
            .cmp(&right.item_id)
            .then_with(|| left.field_id.cmp(&right.field_id))
            .then_with(|| left.provenance.cmp(&right.provenance))
    });
}

fn classification_launches_valid(
    snapshot: &ResourceIndexFactSnapshot,
    mappings: &[ClassificationMappingReport],
    launches: &[ResourceStagedPipelineLaunch],
) -> bool {
    let mappings = mappings
        .iter()
        .map(|mapping| (mapping.classification_id.as_str(), mapping))
        .collect::<BTreeMap<_, _>>();
    let mut expected = BTreeMap::<(&str, &str, u64), BTreeSet<&str>>::new();
    for classification in &snapshot.classifications {
        let effective = classification
            .human_override
            .as_ref()
            .unwrap_or(&classification.generated);
        let Some(classification_id) = effective.classification_id.as_deref() else {
            return false;
        };
        if effective.status != ResourceIndexFieldValueStatus::Known {
            return false;
        }
        let Some(mapping) = mappings.get(classification_id) else {
            return false;
        };
        expected
            .entry((
                classification_id,
                mapping.pipeline_id.as_str(),
                mapping.pipeline_version,
            ))
            .or_default()
            .insert(classification.item_id.as_str());
    }
    let mut actual = BTreeMap::<(&str, &str, u64), BTreeSet<&str>>::new();
    for launch in launches {
        let Some(mapping) = mappings.get(launch.classification_id.as_str()) else {
            return false;
        };
        if launch.pipeline_id != mapping.pipeline_id
            || launch.pipeline_version != mapping.pipeline_version
            || launch.plan_hash.len() != 64
            || !launch
                .plan_hash
                .chars()
                .all(|character| character.is_ascii_hexdigit())
        {
            return false;
        }
        let key = (
            launch.classification_id.as_str(),
            launch.pipeline_id.as_str(),
            launch.pipeline_version,
        );
        if actual.contains_key(&key) {
            return false;
        }
        let item_ids = launch
            .item_ids
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        if item_ids.len() != launch.item_ids.len() {
            return false;
        }
        actual.insert(key, item_ids);
    }
    actual == expected
}

fn discover_samples(root: &Path, now_unix_ms: u64) -> Vec<ResourceManagerResourceInfo> {
    let registry = ControlledFileRegistry::default();
    let scope =
        FileAccessScope::new("stage1-real-verification".to_owned(), None).expect("file scope");
    let reference = registry
        .register_user_selection(
            scope.clone(),
            root,
            now_unix_ms,
            now_unix_ms.saturating_add(3_600_000),
        )
        .expect("register sample root");
    let report = ResourceManagerDiscovery::new(&registry)
        .scan(
            &ResourceManagerScanRequest {
                directory_reference_id: reference.reference_id,
            },
            &scope,
            now_unix_ms.saturating_add(1),
        )
        .expect("discover copied YCR resources");
    assert_eq!(
        report.rejected_credential_count, 0,
        "copied YCR fixtures must all be readable"
    );
    report.resources
}

fn assert_expected_samples(resources: &[ResourceManagerResourceInfo]) {
    let observed = resources
        .iter()
        .map(|resource| resource.package_name.as_str())
        .collect::<BTreeSet<_>>();
    let expected = EXPECTED_SAMPLE_NAMES.into_iter().collect::<BTreeSet<_>>();
    assert_eq!(
        observed, expected,
        "the opt-in fixture must contain the exact four approved sample resources"
    );
}

fn mechanical_input(resource: &ResourceManagerResourceInfo) -> ResourceFactMechanicalInput {
    let mut package_candidate_names = Vec::new();
    insert_candidate(&mut package_candidate_names, &resource.package_name);
    for alias in &resource.llm_semantics.aliases {
        insert_candidate(&mut package_candidate_names, alias);
    }
    let mut items = resource
        .items
        .iter()
        .map(|item| {
            let mut candidate_names = Vec::new();
            if let Some(name) = &item.llm_semantics.name {
                insert_candidate(&mut candidate_names, name);
            }
            for alias in &item.llm_semantics.aliases {
                insert_candidate(&mut candidate_names, alias);
            }
            for source in &item.source_refs {
                let source_path = Path::new(&source.relative_ref);
                if let Some(stem) = source_path.file_stem().and_then(|value| value.to_str()) {
                    insert_candidate(&mut candidate_names, stem);
                }
            }
            if candidate_names.is_empty() {
                insert_candidate(&mut candidate_names, &resource.package_name);
            }
            ResourceFactMechanicalItemInput {
                item_id: item.item_id.clone(),
                candidate_names: candidate_names.into_iter().take(16).collect(),
                source_refs: item.source_refs.clone(),
                script_facts: item.script_facts.clone(),
                item_instruction: item.indexing_note.clone(),
                direct_child_name_sample: Vec::new(),
                direct_child_total_count: None,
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

fn classification_mapping(
    catalog: &ResourceIndexPipelineCatalog,
) -> (
    Vec<ResourceFactClassificationOption>,
    Vec<ResourceStagedClassificationPipelineBinding>,
    Vec<ClassificationMappingReport>,
) {
    catalog.validate().expect("registered pipeline catalog");
    let mut selected = BTreeMap::<
        String,
        (
            u16,
            ResourceFactClassificationOption,
            ResourceStagedClassificationPipelineBinding,
            ClassificationMappingReport,
        ),
    >::new();
    for definition in &catalog.pipelines {
        if definition.role != ResourceIndexPipelineRole::ResourceItem {
            continue;
        }
        let plan = catalog
            .compiled_plans
            .iter()
            .find(|plan| {
                plan.pipeline_id == definition.pipeline_id
                    && plan.pipeline_version == definition.pipeline_version
                    && plan.profile_id == definition.default_profile_id
            })
            .expect("default compiled classification plan");
        let classification_id = definition.applicability.classification_id.clone();
        let candidate = (
            definition.pipeline_version,
            ResourceFactClassificationOption {
                classification_id: classification_id.clone(),
                display_name: definition.applicability.display_name.clone(),
                explanation: definition.applicability.description.clone(),
            },
            ResourceStagedClassificationPipelineBinding {
                classification_id: classification_id.clone(),
                pipeline_id: definition.pipeline_id.clone(),
                pipeline_version: u64::from(definition.pipeline_version),
                plan_hash: plan.plan_hash.clone(),
            },
            ClassificationMappingReport {
                classification_id,
                display_name: definition.applicability.display_name.clone(),
                pipeline_id: definition.pipeline_id.clone(),
                pipeline_version: u64::from(definition.pipeline_version),
            },
        );
        match selected.get(&candidate.1.classification_id) {
            Some((version, ..)) if *version >= definition.pipeline_version => {}
            _ => {
                selected.insert(candidate.1.classification_id.clone(), candidate);
            }
        }
    }
    let mut options = Vec::with_capacity(selected.len());
    let mut bindings = Vec::with_capacity(selected.len());
    let mut reports = Vec::with_capacity(selected.len());
    for (_, (_, option, binding, report)) in selected {
        options.push(option);
        bindings.push(binding);
        reports.push(report);
    }
    (options, bindings, reports)
}

fn load_custom_fields() -> Vec<ResourceIndexCustomFieldDefinition> {
    if let Some(path) = env::var_os(CUSTOM_FIELDS_ENV).map(PathBuf::from) {
        assert!(
            path.is_absolute() && path.is_file(),
            "{CUSTOM_FIELDS_ENV} must identify an absolute JSON file"
        );
        let bytes = fs::read(path).expect("read custom field contract file");
        return serde_json::from_slice(&bytes).expect("decode custom field contract array");
    }
    default_custom_fields()
}

fn default_custom_fields() -> Vec<ResourceIndexCustomFieldDefinition> {
    Vec::new()
}

fn effective_fact_values(
    snapshot: &ResourceIndexFactSnapshot,
) -> BTreeMap<ResourceIndexFactKey, &ResourceIndexFieldValue> {
    let mut values = BTreeMap::new();
    for fact in &snapshot.script_values {
        values.insert(
            ResourceIndexFactKey {
                item_id: fact.item_id.clone(),
                field_id: fact.value.field_id.clone(),
            },
            &fact.value,
        );
    }
    for fact in &snapshot.generated_values {
        values.insert(
            ResourceIndexFactKey {
                item_id: fact.item_id.clone(),
                field_id: fact.value.field_id.clone(),
            },
            &fact.value,
        );
    }
    for fact in &snapshot.human_overrides {
        values.insert(
            ResourceIndexFactKey {
                item_id: fact.item_id.clone(),
                field_id: fact.value.field_id.clone(),
            },
            &fact.value,
        );
    }
    values
}

fn field_report(
    item_id: Option<String>,
    value: &ResourceIndexFieldValue,
    provenance: &str,
) -> FieldReport {
    FieldReport {
        scope: if item_id.is_some() { "item" } else { "package" }.to_owned(),
        item_id,
        field_id: value.field_id.clone(),
        status: field_status(value.status).to_owned(),
        values: value.values.clone(),
        evidence_urls: value.evidence_urls.clone(),
        provenance: provenance.to_owned(),
    }
}

fn classification_report(classification: &ResourceIndexClassificationFact) -> ClassificationReport {
    let effective = classification
        .human_override
        .as_ref()
        .unwrap_or(&classification.generated);
    ClassificationReport {
        item_id: classification.item_id.clone(),
        status: field_status(effective.status).to_owned(),
        classification_id: effective.classification_id.clone(),
        confidence_basis_points: effective.confidence_basis_points,
        evidence_urls: effective.provenance.source_urls.clone(),
    }
}

fn audit_cpu_z_content(
    resource: &ResourceManagerResourceInfo,
    snapshot: &ResourceIndexFactSnapshot,
) -> CpuZContentAuditReport {
    let required_facts = snapshot
        .required_facts
        .iter()
        .map(|key| (key.item_id.clone(), key.field_id.clone()))
        .collect();
    let fields = effective_fact_values(snapshot)
        .into_iter()
        .map(|(key, value)| {
            (
                (key.item_id, key.field_id),
                CpuZFieldObservation {
                    status: value.status,
                    values: value.values.clone(),
                    evidence_urls: value.evidence_urls.clone(),
                },
            )
        })
        .collect();
    let classifications = snapshot
        .classifications
        .iter()
        .map(|classification| {
            let effective = classification
                .human_override
                .as_ref()
                .unwrap_or(&classification.generated);
            CpuZClassificationObservation {
                item_id: classification.item_id.clone(),
                status: effective.status,
                classification_id: effective.classification_id.clone(),
                evidence_urls: effective.provenance.source_urls.clone(),
            }
        })
        .collect();
    audit_cpu_z_content_input(&CpuZContentAuditInput {
        item_ids: resource
            .items
            .iter()
            .map(|item| item.item_id.clone())
            .collect(),
        required_facts,
        fields,
        classifications,
    })
}

fn audit_cpu_z_content_input(input: &CpuZContentAuditInput) -> CpuZContentAuditReport {
    let expected_item_id = input.item_ids.first().cloned();
    let expected_field_ids = CPU_Z_EXPECTED_FIELD_IDS
        .iter()
        .map(|field_id| (*field_id).to_owned())
        .collect::<Vec<_>>();
    let expected_field_id_set = CPU_Z_EXPECTED_FIELD_IDS
        .iter()
        .copied()
        .collect::<BTreeSet<_>>();
    let observed_field_ids = input
        .fields
        .keys()
        .filter_map(|(_, field_id)| field_id.starts_with("fact.").then_some(field_id.to_owned()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut missing_field_ids = BTreeSet::new();
    let mut unexpected_field_ids = BTreeSet::new();
    let mut wrong_scope_field_ids = BTreeSet::new();
    let mut checks = Vec::new();

    if input.item_ids.len() != 1 {
        checks.push(CpuZContentCheck {
            check_id: "cpu_z.resource_item_count".to_owned(),
            field_id: "resource_item_count".to_owned(),
            item_id: expected_item_id.clone(),
            required_fact: true,
            status: None,
            disposition: CpuZContentDisposition::DangerousBlack,
            reason_code: "cpu_z.resource_item_count_invalid".to_owned(),
            values: vec![json!(input.item_ids.len())],
            evidence_urls: Vec::new(),
        });
    }

    for field_id in CPU_Z_EXPECTED_FIELD_IDS {
        let key = (expected_item_id.clone(), field_id.to_owned());
        let required_fact = input.required_facts.contains(&key);
        if !required_fact {
            checks.push(CpuZContentCheck {
                check_id: format!("cpu_z.required_fact.{field_id}"),
                field_id: field_id.to_owned(),
                item_id: expected_item_id.clone(),
                required_fact: false,
                status: None,
                disposition: CpuZContentDisposition::DangerousBlack,
                reason_code: "cpu_z.expected_field_not_required".to_owned(),
                values: Vec::new(),
                evidence_urls: Vec::new(),
            });
        }
        let Some(observation) = input.fields.get(&key) else {
            missing_field_ids.insert(field_id.to_owned());
            checks.push(CpuZContentCheck {
                check_id: format!("cpu_z.field.{field_id}"),
                field_id: field_id.to_owned(),
                item_id: expected_item_id.clone(),
                required_fact,
                status: None,
                disposition: if required_fact {
                    CpuZContentDisposition::SafeRed
                } else {
                    CpuZContentDisposition::DangerousBlack
                },
                reason_code: if required_fact {
                    "cpu_z.required_field_missing_for_review".to_owned()
                } else {
                    "cpu_z.untracked_field_missing".to_owned()
                },
                values: Vec::new(),
                evidence_urls: Vec::new(),
            });
            continue;
        };
        checks.push(evaluate_cpu_z_field(
            field_id,
            expected_item_id.clone(),
            required_fact,
            observation,
        ));
    }

    for ((item_id, field_id), observation) in &input.fields {
        if !field_id.starts_with("fact.") {
            continue;
        }
        if !expected_field_id_set.contains(field_id.as_str()) {
            unexpected_field_ids.insert(field_id.clone());
            checks.push(CpuZContentCheck {
                check_id: format!("cpu_z.unexpected_field.{field_id}"),
                field_id: field_id.clone(),
                item_id: item_id.clone(),
                required_fact: input
                    .required_facts
                    .contains(&(item_id.clone(), field_id.clone())),
                status: Some(field_status(observation.status).to_owned()),
                disposition: CpuZContentDisposition::DangerousBlack,
                reason_code: "cpu_z.unexpected_stage1_field_id".to_owned(),
                values: observation.values.clone(),
                evidence_urls: observation.evidence_urls.clone(),
            });
            continue;
        }
        if item_id != &expected_item_id {
            wrong_scope_field_ids.insert(field_id.clone());
            checks.push(CpuZContentCheck {
                check_id: format!("cpu_z.wrong_scope.{field_id}"),
                field_id: field_id.clone(),
                item_id: item_id.clone(),
                required_fact: input
                    .required_facts
                    .contains(&(item_id.clone(), field_id.clone())),
                status: Some(field_status(observation.status).to_owned()),
                disposition: CpuZContentDisposition::DangerousBlack,
                reason_code: "cpu_z.field_assigned_to_wrong_resource_item".to_owned(),
                values: observation.values.clone(),
                evidence_urls: observation.evidence_urls.clone(),
            });
        }
    }

    let matching_classifications = expected_item_id.as_ref().map_or_else(Vec::new, |item_id| {
        input
            .classifications
            .iter()
            .filter(|classification| &classification.item_id == item_id)
            .collect::<Vec<_>>()
    });
    if matching_classifications.len() == 1 {
        checks.push(evaluate_cpu_z_classification(matching_classifications[0]));
    } else {
        checks.push(CpuZContentCheck {
            check_id: "cpu_z.classification".to_owned(),
            field_id: "classification".to_owned(),
            item_id: expected_item_id.clone(),
            required_fact: true,
            status: None,
            disposition: CpuZContentDisposition::DangerousBlack,
            reason_code: if matching_classifications.is_empty() {
                "cpu_z.classification_missing".to_owned()
            } else {
                "cpu_z.classification_duplicated".to_owned()
            },
            values: Vec::new(),
            evidence_urls: Vec::new(),
        });
    }
    for classification in &input.classifications {
        if Some(&classification.item_id) != expected_item_id.as_ref() {
            checks.push(CpuZContentCheck {
                check_id: "cpu_z.classification_wrong_scope".to_owned(),
                field_id: "classification".to_owned(),
                item_id: Some(classification.item_id.clone()),
                required_fact: true,
                status: Some(field_status(classification.status).to_owned()),
                disposition: CpuZContentDisposition::DangerousBlack,
                reason_code: "cpu_z.classification_assigned_to_wrong_resource_item".to_owned(),
                values: classification
                    .classification_id
                    .iter()
                    .map(|value| json!(value))
                    .collect(),
                evidence_urls: classification.evidence_urls.clone(),
            });
        }
    }

    let known_correct_count = disposition_count(&checks, CpuZContentDisposition::KnownCorrect);
    let legitimate_not_available_count =
        disposition_count(&checks, CpuZContentDisposition::LegitimateNotAvailable);
    let safe_red_count = disposition_count(&checks, CpuZContentDisposition::SafeRed);
    let dangerous_black_count = disposition_count(&checks, CpuZContentDisposition::DangerousBlack);
    CpuZContentAuditReport {
        field_profile: "stage1-cpu-z-v2",
        passed: safe_red_count == 0 && dangerous_black_count == 0,
        expected_item_id,
        expected_field_ids,
        observed_field_ids,
        missing_field_ids: missing_field_ids.into_iter().collect(),
        unexpected_field_ids: unexpected_field_ids.into_iter().collect(),
        wrong_scope_field_ids: wrong_scope_field_ids.into_iter().collect(),
        known_correct_count,
        legitimate_not_available_count,
        safe_red_count,
        dangerous_black_count,
        checks,
    }
}

fn evaluate_cpu_z_field(
    field_id: &str,
    item_id: Option<String>,
    required_fact: bool,
    observation: &CpuZFieldObservation,
) -> CpuZContentCheck {
    let (disposition, reason_code) = match observation.status {
        ResourceIndexFieldValueStatus::Known => {
            if !observation.values.is_empty()
                && cpu_z_known_field_has_acceptable_evidence(field_id, observation)
                && cpu_z_known_field_is_correct(field_id, &observation.values)
            {
                (
                    CpuZContentDisposition::KnownCorrect,
                    "cpu_z.known_value_correct",
                )
            } else {
                (
                    CpuZContentDisposition::DangerousBlack,
                    "cpu_z.known_value_incorrect_or_unsupported",
                )
            }
        }
        ResourceIndexFieldValueStatus::NotAvailable => {
            if cpu_z_not_available_is_legitimate(field_id)
                && observation.values.is_empty()
                && observation.evidence_urls.is_empty()
            {
                (
                    CpuZContentDisposition::LegitimateNotAvailable,
                    "cpu_z.not_available_legitimate",
                )
            } else {
                (
                    CpuZContentDisposition::DangerousBlack,
                    "cpu_z.not_available_hides_expected_fact",
                )
            }
        }
        ResourceIndexFieldValueStatus::Unknown
        | ResourceIndexFieldValueStatus::Conflict
        | ResourceIndexFieldValueStatus::NeedsConfirmation => {
            if required_fact {
                (
                    CpuZContentDisposition::SafeRed,
                    "cpu_z.unresolved_and_requires_human_review",
                )
            } else {
                (
                    CpuZContentDisposition::DangerousBlack,
                    "cpu_z.unresolved_but_not_required_for_review",
                )
            }
        }
    };
    CpuZContentCheck {
        check_id: format!("cpu_z.field.{field_id}"),
        field_id: field_id.to_owned(),
        item_id,
        required_fact,
        status: Some(field_status(observation.status).to_owned()),
        disposition,
        reason_code: reason_code.to_owned(),
        values: observation.values.clone(),
        evidence_urls: observation.evidence_urls.clone(),
    }
}

fn cpu_z_known_field_has_acceptable_evidence(
    field_id: &str,
    observation: &CpuZFieldObservation,
) -> bool {
    field_id == "fact.edition_identifiers" || !observation.evidence_urls.is_empty()
}

fn evaluate_cpu_z_classification(observation: &CpuZClassificationObservation) -> CpuZContentCheck {
    let (disposition, reason_code) = match observation.status {
        ResourceIndexFieldValueStatus::Known
            if observation.classification_id.as_deref() == Some("resource.software")
                && !observation.evidence_urls.is_empty() =>
        {
            (
                CpuZContentDisposition::KnownCorrect,
                "cpu_z.classification_correct",
            )
        }
        ResourceIndexFieldValueStatus::Unknown
        | ResourceIndexFieldValueStatus::Conflict
        | ResourceIndexFieldValueStatus::NeedsConfirmation => (
            CpuZContentDisposition::SafeRed,
            "cpu_z.classification_requires_human_review",
        ),
        ResourceIndexFieldValueStatus::Known | ResourceIndexFieldValueStatus::NotAvailable => (
            CpuZContentDisposition::DangerousBlack,
            "cpu_z.classification_incorrect_or_unsupported",
        ),
    };
    CpuZContentCheck {
        check_id: "cpu_z.classification".to_owned(),
        field_id: "classification".to_owned(),
        item_id: Some(observation.item_id.clone()),
        required_fact: true,
        status: Some(field_status(observation.status).to_owned()),
        disposition,
        reason_code: reason_code.to_owned(),
        values: observation
            .classification_id
            .iter()
            .map(|value| json!(value))
            .collect(),
        evidence_urls: observation.evidence_urls.clone(),
    }
}

fn cpu_z_known_field_is_correct(field_id: &str, values: &[Value]) -> bool {
    let texts = values
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    if texts.len() != values.len() || texts.is_empty() {
        return false;
    }
    match field_id {
        "fact.official_original_names" => {
            texts.iter().any(|value| normalized_text(value) == "cpuz")
        }
        "fact.origin_regions" => text_set_contains_any(&texts, &["france", "法国"]),
        "fact.translated_names" | "fact.series" => false,
        "fact.aliases" => texts.iter().all(|value| normalized_text(value) != "cpuz"),
        "fact.resource_type" => text_set_contains_any(
            &texts,
            &[
                "softwareutility",
                "systeminformation",
                "hardwaredetection",
                "hardwarediagnostic",
                "软件工具",
                "系统信息",
                "硬件检测",
            ],
        ),
        "fact.creators" => {
            text_set_contains_any(&texts, &["cpuid"])
                && text_set_contains_any(
                    &texts,
                    &["franckdelattre", "弗兰克德拉特", "弗兰克德拉特"],
                )
        }
        "fact.edition_identifiers" => texts
            .iter()
            .any(|value| value.to_ascii_lowercase().contains("2.16")),
        "fact.release_date" => texts.len() == 1 && iso_calendar_date_shape(texts[0]),
        "fact.languages" => text_set_contains_any(
            &texts,
            &["simplifiedchinese", "chinese", "简体中文", "中文"],
        ),
        _ => false,
    }
}

fn cpu_z_not_available_is_legitimate(field_id: &str) -> bool {
    matches!(
        field_id,
        "fact.translated_names" | "fact.aliases" | "fact.series" | "fact.release_date"
    )
}

fn normalized_text(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|character| character.is_alphanumeric())
        .collect()
}

fn text_set_contains_any(values: &[&str], candidates: &[&str]) -> bool {
    let normalized = values
        .iter()
        .map(|value| normalized_text(value))
        .collect::<Vec<_>>();
    candidates.iter().any(|candidate| {
        let candidate = normalized_text(candidate);
        normalized
            .iter()
            .any(|value| value.contains(candidate.as_str()))
    })
}

fn iso_calendar_date_shape(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit())
}

fn disposition_count(checks: &[CpuZContentCheck], disposition: CpuZContentDisposition) -> usize {
    checks
        .iter()
        .filter(|check| check.disposition == disposition)
        .count()
}

fn model_attempt_reports(checkpoint: &ResourceStagedIndexCheckpoint) -> Vec<ModelAttemptReport> {
    let mut reports = Vec::new();
    for (phase, states) in [
        (
            "query_plan",
            checkpoint
                .query_plan_batches
                .iter()
                .map(|batch| &batch.llm)
                .collect::<Vec<_>>(),
        ),
        (
            "fact_values",
            checkpoint
                .fact_value_batches
                .iter()
                .map(|batch| &batch.llm)
                .collect::<Vec<_>>(),
        ),
        (
            "classification",
            checkpoint
                .classification_batches
                .iter()
                .map(|batch| &batch.llm)
                .collect::<Vec<_>>(),
        ),
    ] {
        reports.extend(
            states
                .into_iter()
                .flat_map(|state| state.attempts.iter())
                .map(|attempt| {
                    let diagnostic = attempt.diagnostic.as_ref();
                    ModelAttemptReport {
                        phase: phase.to_owned(),
                        step_id: attempt.step_id.clone(),
                        accepted: attempt.accepted,
                        diagnostic_kind: diagnostic.map(|diagnostic| {
                            format!("{:?}", diagnostic.kind).to_ascii_lowercase()
                        }),
                        diagnostic_field_paths: diagnostic
                            .map(|diagnostic| diagnostic.field_paths.clone())
                            .unwrap_or_default(),
                    }
                }),
        );
    }
    reports
}

fn search_reports(checkpoint: &ResourceStagedIndexCheckpoint) -> Vec<SearchReport> {
    checkpoint
        .searches
        .iter()
        .map(|search| {
            let result = search.result.as_ref();
            SearchReport {
                step_id: search.step_id.clone(),
                target_scope: serde_json::to_value(&search.target.scope)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "unknown".to_owned()),
                item_id: search.target.item_id.clone(),
                query_index: search.query_index,
                query: search.request.query.clone(),
                completed: result.is_some(),
                provider: result.and_then(|result| {
                    serde_json::to_value(result.provider)
                        .ok()
                        .and_then(|value| value.as_str().map(str::to_owned))
                }),
                result_count: result.map_or(0, |result| result.results.len()),
                result_urls: result
                    .into_iter()
                    .flat_map(|result| result.results.iter())
                    .map(|entry| entry.url.clone())
                    .collect(),
            }
        })
        .collect()
}

const fn field_status(status: ResourceIndexFieldValueStatus) -> &'static str {
    match status {
        ResourceIndexFieldValueStatus::Known => "known",
        ResourceIndexFieldValueStatus::NotAvailable => "not_available",
        ResourceIndexFieldValueStatus::Unknown => "unknown",
        ResourceIndexFieldValueStatus::Conflict => "conflict",
        ResourceIndexFieldValueStatus::NeedsConfirmation => "needs_confirmation",
    }
}

fn checkpoint_failure(
    checkpoint: &ResourceStagedIndexCheckpoint,
    fallback_code: &str,
) -> VerificationError {
    let failure = checkpoint.failure.as_ref();
    let diagnostic = failure.and_then(|failure| failure.diagnostic.as_ref());
    let phase = checkpoint
        .work
        .get(checkpoint.current_work_index as usize)
        .map(|work| match work.kind {
            ResourceStagedIndexWorkKind::IdentityGateLlm => "identity_gate",
            ResourceStagedIndexWorkKind::QueryPlanLlm => "query_plan",
            ResourceStagedIndexWorkKind::WebSearch => "web_search",
            ResourceStagedIndexWorkKind::FactValuesLlm => "fact_values",
            ResourceStagedIndexWorkKind::ClassificationLlm => "classification",
            ResourceStagedIndexWorkKind::CommitFacts => "commit_facts",
            ResourceStagedIndexWorkKind::BeginClassificationPipelines => {
                "begin_classification_pipelines"
            }
        })
        .unwrap_or("checkpoint");
    let kind = diagnostic.map_or("other", |diagnostic| match diagnostic.kind {
        ResourceStagedFactValidationKind::EvidenceMismatch
        | ResourceStagedFactValidationKind::QueryMismatch => "evidence",
        ResourceStagedFactValidationKind::ClassificationMismatch => "intelligence",
        ResourceStagedFactValidationKind::InvalidRequest => "context",
        ResourceStagedFactValidationKind::InvalidOutputEnvelope
        | ResourceStagedFactValidationKind::EmptyOutput
        | ResourceStagedFactValidationKind::InvalidJson
        | ResourceStagedFactValidationKind::InvalidSchema
        | ResourceStagedFactValidationKind::TargetMismatch
        | ResourceStagedFactValidationKind::FieldMismatch
        | ResourceStagedFactValidationKind::ValueMismatch => "format",
    });
    let mut error = VerificationError::new(
        phase,
        kind,
        failure
            .map(|failure| failure.code.clone())
            .unwrap_or_else(|| fallback_code.to_owned()),
    );
    if let Some(diagnostic) = diagnostic {
        error.diagnostic = Some(format!(
            "kind={:?}; fields={}",
            diagnostic.kind,
            diagnostic.field_paths.join(",")
        ));
    }
    error
}

fn classify_external_for_work(
    step_id: &str,
    _checkpoint: &ResourceStagedIndexCheckpoint,
    mut error: VerificationError,
) -> VerificationError {
    if error.code == "verify.stage1_round_timeout" {
        return error;
    }
    error.phase = work_phase(step_id);
    error
}

fn work_phase(step_id: &str) -> &'static str {
    if step_id.contains("qplan") {
        "query_plan"
    } else if step_id.contains("fact-values") {
        "fact_values"
    } else if step_id.contains("classification") {
        "classification"
    } else {
        "llm"
    }
}

fn rephase(mut error: VerificationError, phase: &'static str) -> VerificationError {
    error.phase = phase;
    error
}

fn external_failure_kind(code: &str) -> &'static str {
    let lower = code.to_ascii_lowercase();
    if lower.contains("timeout") || lower.contains("deadline") {
        "timeout"
    } else if lower.contains("context")
        || lower.contains("too_large")
        || lower.contains("result_limit")
        || lower.contains("request_too_large")
    {
        "context"
    } else if lower.contains("response_invalid")
        || lower.contains("output_invalid")
        || lower.contains("json")
        || lower.contains("schema")
    {
        "format"
    } else if lower.contains("search") || lower.contains("evidence") {
        "evidence"
    } else if lower.contains("unavailable")
        || lower.contains("authentication")
        || lower.contains("rate_limit")
        || lower.contains("channel")
        || lower.contains("model")
        || lower.contains("provider")
    {
        "availability"
    } else {
        "other"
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

fn write_report(path: &Path, report: &VerificationReport) {
    write_json_atomic(path, report);
}

fn write_json_atomic(path: &Path, value: &impl Serialize) {
    let bytes = serde_json::to_vec_pretty(value).expect("encode redacted Stage 1 state");
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes).expect("write redacted Stage 1 state");
    if path.exists() {
        fs::remove_file(path).expect("replace prior redacted Stage 1 state");
    }
    fs::rename(temporary, path).expect("publish redacted Stage 1 state");
}

fn prepare_source_resource_facade(repository_root: &Path) -> PathBuf {
    let source = repository_root.join("core").join("yichen_llm_workbench");
    let target_root = repository_root
        .join("build")
        .join(".verify")
        .join("resource-stage1-workbench-source-resources");
    let target = target_root.join("core").join("yichen_llm_workbench");
    mirror_tree_with_hard_links(&source.join("config"), &target.join("config"));
    materialize_sanitized_packaged_channels(
        &source.join("config").join("channels.json"),
        &target.join("config").join("channels.json"),
    );
    mirror_tree_with_hard_links(&source.join("local_deploy"), &target.join("local_deploy"));
    target_root
}

fn mirror_tree_with_hard_links(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create source-resource facade directory");
    let mut entries = fs::read_dir(source)
        .expect("read source Workbench resources")
        .map(|entry| entry.expect("read source Workbench resource entry"))
        .collect::<Vec<_>>();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let file_name = entry.file_name();
        if file_name == "__pycache__" || file_name == "channels.json" {
            continue;
        }
        let source_path = entry.path();
        let target_path = target.join(&file_name);
        let file_type = entry
            .file_type()
            .expect("inspect source Workbench resource entry");
        if file_type.is_dir() {
            mirror_tree_with_hard_links(&source_path, &target_path);
            continue;
        }
        assert!(
            file_type.is_file() && !file_type.is_symlink(),
            "source Workbench resources must contain regular files only"
        );
        if target_path.exists() {
            fs::remove_file(&target_path).expect("replace source-resource facade file");
        }
        fs::hard_link(&source_path, &target_path)
            .or_else(|_| fs::copy(&source_path, &target_path).map(|_| ()))
            .expect("materialize source-resource facade file");
    }
}

fn materialize_sanitized_packaged_channels(source: &Path, target: &Path) {
    let bytes = fs::read(source).expect("read packaged Workbench channel structure");
    let mut payload =
        serde_json::from_slice::<Value>(&bytes).expect("decode packaged Workbench channels");
    let channels = payload
        .get_mut("channels")
        .and_then(Value::as_array_mut)
        .expect("packaged Workbench channels array");
    channels.retain(|channel| {
        channel
            .get("system_managed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });
    assert!(
        !channels.is_empty(),
        "packaged Workbench resources must expose a system-managed local route"
    );
    for channel in channels {
        assert_eq!(
            channel.get("auth_kind").and_then(Value::as_str),
            Some("none"),
            "the packaged facade may retain only unauthenticated system channels"
        );
    }
    scrub_sensitive_json(&mut payload);
    let bytes = serde_json::to_vec_pretty(&payload).expect("encode sanitized packaged channels");
    let temporary = target.with_extension("json.tmp");
    fs::write(&temporary, bytes).expect("write sanitized packaged channels");
    if target.exists() {
        fs::remove_file(target).expect("replace prior sanitized packaged channels");
    }
    fs::rename(temporary, target).expect("publish sanitized packaged channels");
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
        .parent()
        .and_then(Path::parent)
        .expect("workspace repository root")
        .to_path_buf()
}

fn required_absolute_directory(name: &str) -> PathBuf {
    let path =
        PathBuf::from(env::var_os(name).unwrap_or_else(|| {
            panic!("{name} is required for the ignored real Stage 1 verification")
        }));
    assert!(
        path.is_absolute() && path.is_dir(),
        "{name} must identify an absolute directory"
    );
    path
}

fn env_u64(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .map(|value| value.parse::<u64>().expect("numeric verification setting"))
        .unwrap_or(default)
}

fn strict_cpu_z_content_mode() -> bool {
    let Some(value) = env::var_os(STRICT_CPU_Z_CONTENT_ENV) else {
        return strict_cpu_z_content_value(None).expect("default strict mode is valid");
    };
    let value = value
        .into_string()
        .unwrap_or_else(|_| panic!("{STRICT_CPU_Z_CONTENT_ENV} must contain Unicode text"));
    strict_cpu_z_content_value(Some(&value)).unwrap_or_else(|_| {
        panic!("{STRICT_CPU_Z_CONTENT_ENV} must be one of: 1, true, yes, on, 0, false, no, off")
    })
}

fn strict_cpu_z_content_value(value: Option<&str>) -> Result<bool, ()> {
    let Some(value) = value else {
        return Ok(true);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(()),
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time after epoch")
        .as_millis()
        .try_into()
        .expect("current time fits u64")
}

fn session_token() -> String {
    let mut digest = Sha256::new();
    digest.update(b"yichen.stage1.real.verification\0");
    digest.update(std::process::id().to_be_bytes());
    digest.update(now_unix_ms().to_be_bytes());
    format!("{:x}", digest.finalize())
}

fn trace_hex(seed: u64, width: usize) -> String {
    let digest = Sha256::digest(seed.to_be_bytes());
    format!("{:x}", digest)[..width].to_owned()
}

fn search_external_key(job_id: &str, step_id: &str) -> String {
    format!("{job_id}\0{step_id}")
}

fn llm_external_key(request: &yichen_contracts::LlmToolboxSubmitRequest) -> String {
    format!(
        "{}\0{}\0{}\0{}\0{}",
        request.job_id,
        request.step_id,
        request.channel_id.as_deref().unwrap_or_default(),
        request.model_id.as_deref().unwrap_or_default(),
        request
            .definition_fingerprint
            .as_deref()
            .unwrap_or_default(),
    )
}

#[test]
fn cpu_z_field_profile_uses_current_ids_without_legacy_name_fields() {
    let field_ids = CPU_Z_EXPECTED_FIELD_IDS
        .into_iter()
        .collect::<BTreeSet<_>>();

    assert!(field_ids.contains("fact.translated_names"));
    assert!(field_ids.contains("fact.creators"));
    assert!(!field_ids.contains("fact.chinese_names"));
    assert!(!field_ids.contains("fact.english_names"));
    assert!(default_custom_fields().is_empty());
}

#[test]
fn cpu_z_content_audit_accepts_supported_known_and_legitimate_not_available_values() {
    let audit = audit_cpu_z_content_input(&complete_cpu_z_audit_input());

    assert!(audit.passed);
    assert_eq!(audit.known_correct_count, 7);
    assert_eq!(audit.legitimate_not_available_count, 4);
    assert_eq!(audit.safe_red_count, 0);
    assert_eq!(audit.dangerous_black_count, 0);
    assert!(audit.missing_field_ids.is_empty());
    assert!(audit.unexpected_field_ids.is_empty());
    assert!(audit.wrong_scope_field_ids.is_empty());
}

#[test]
fn cpu_z_content_audit_accepts_version_supported_by_the_local_resource_name() {
    let mut input = complete_cpu_z_audit_input();
    input.fields.insert(
        cpu_z_field_key("fact.edition_identifiers"),
        cpu_z_field_observation(ResourceIndexFieldValueStatus::Known, &["2.16"], &[]),
    );

    let audit = audit_cpu_z_content_input(&input);

    assert!(audit.passed);
    assert_eq!(
        cpu_z_check(&audit, "fact.edition_identifiers").disposition,
        CpuZContentDisposition::KnownCorrect
    );
}

#[test]
fn cpu_z_content_audit_marks_unresolved_required_fact_safe_red() {
    let mut input = complete_cpu_z_audit_input();
    input.fields.insert(
        cpu_z_field_key("fact.creators"),
        cpu_z_field_observation(ResourceIndexFieldValueStatus::Unknown, &[], &[]),
    );

    let audit = audit_cpu_z_content_input(&input);

    assert!(!audit.passed);
    assert_eq!(audit.safe_red_count, 1);
    assert_eq!(audit.dangerous_black_count, 0);
    assert_eq!(
        cpu_z_check(&audit, "fact.creators").disposition,
        CpuZContentDisposition::SafeRed
    );
}

#[test]
fn cpu_z_content_audit_rejects_false_success_for_expected_fact() {
    let mut input = complete_cpu_z_audit_input();
    input.fields.insert(
        cpu_z_field_key("fact.creators"),
        cpu_z_field_observation(ResourceIndexFieldValueStatus::NotAvailable, &[], &[]),
    );

    let audit = audit_cpu_z_content_input(&input);

    assert!(!audit.passed);
    assert_eq!(audit.safe_red_count, 0);
    assert_eq!(audit.dangerous_black_count, 1);
    assert_eq!(
        cpu_z_check(&audit, "fact.creators").disposition,
        CpuZContentDisposition::DangerousBlack
    );
}

#[test]
fn cpu_z_content_audit_rejects_supported_but_incorrect_known_value() {
    let mut input = complete_cpu_z_audit_input();
    input.fields.insert(
        cpu_z_field_key("fact.origin_regions"),
        cpu_z_known_field(&["Germany"]),
    );

    let audit = audit_cpu_z_content_input(&input);

    assert!(!audit.passed);
    assert_eq!(audit.safe_red_count, 0);
    assert_eq!(audit.dangerous_black_count, 1);
    assert_eq!(
        cpu_z_check(&audit, "fact.origin_regions").reason_code,
        "cpu_z.known_value_incorrect_or_unsupported"
    );
}

#[test]
fn cpu_z_content_audit_rejects_legacy_ids_and_wrong_resource_item_scope() {
    let mut input = complete_cpu_z_audit_input();
    input.fields.insert(
        (None, "fact.origin_regions".to_owned()),
        cpu_z_known_field(&["France"]),
    );
    input.fields.insert(
        cpu_z_field_key("fact.chinese_names"),
        cpu_z_known_field(&["CPU-Z"]),
    );

    let audit = audit_cpu_z_content_input(&input);

    assert!(!audit.passed);
    assert_eq!(audit.safe_red_count, 0);
    assert_eq!(audit.dangerous_black_count, 2);
    assert_eq!(
        audit.unexpected_field_ids,
        vec!["fact.chinese_names".to_owned()]
    );
    assert_eq!(
        audit.wrong_scope_field_ids,
        vec!["fact.origin_regions".to_owned()]
    );
}

#[test]
fn strict_cpu_z_content_mode_is_fail_closed_and_configurable() {
    assert_eq!(strict_cpu_z_content_value(None), Ok(true));
    for enabled in ["1", "true", "TRUE", " yes ", "on"] {
        assert_eq!(strict_cpu_z_content_value(Some(enabled)), Ok(true));
    }
    for disabled in ["0", "false", "FALSE", " no ", "off"] {
        assert_eq!(strict_cpu_z_content_value(Some(disabled)), Ok(false));
    }
    for invalid in ["", "enabled", "2"] {
        assert_eq!(strict_cpu_z_content_value(Some(invalid)), Err(()));
    }
}

fn complete_cpu_z_audit_input() -> CpuZContentAuditInput {
    let item_id = "item-cpuz".to_owned();
    let required_facts = CPU_Z_EXPECTED_FIELD_IDS
        .into_iter()
        .map(|field_id| (Some(item_id.clone()), field_id.to_owned()))
        .collect();
    let mut fields = BTreeMap::new();
    fields.insert(
        cpu_z_field_key("fact.origin_regions"),
        cpu_z_known_field(&["France"]),
    );
    fields.insert(
        cpu_z_field_key("fact.official_original_names"),
        cpu_z_known_field(&["CPU-Z"]),
    );
    for field_id in [
        "fact.translated_names",
        "fact.aliases",
        "fact.series",
        "fact.release_date",
    ] {
        fields.insert(
            cpu_z_field_key(field_id),
            cpu_z_field_observation(ResourceIndexFieldValueStatus::NotAvailable, &[], &[]),
        );
    }
    fields.insert(
        cpu_z_field_key("fact.resource_type"),
        cpu_z_known_field(&["system information software utility"]),
    );
    fields.insert(
        cpu_z_field_key("fact.creators"),
        cpu_z_known_field(&["CPUID", "Franck Delattre"]),
    );
    fields.insert(
        cpu_z_field_key("fact.edition_identifiers"),
        cpu_z_known_field(&["2.16"]),
    );
    fields.insert(
        cpu_z_field_key("fact.languages"),
        cpu_z_known_field(&["Simplified Chinese"]),
    );
    CpuZContentAuditInput {
        item_ids: vec![item_id.clone()],
        required_facts,
        fields,
        classifications: vec![CpuZClassificationObservation {
            item_id,
            status: ResourceIndexFieldValueStatus::Known,
            classification_id: Some("resource.software".to_owned()),
            evidence_urls: cpu_z_evidence(),
        }],
    }
}

fn cpu_z_field_key(field_id: &str) -> (Option<String>, String) {
    (Some("item-cpuz".to_owned()), field_id.to_owned())
}

fn cpu_z_known_field(values: &[&str]) -> CpuZFieldObservation {
    cpu_z_field_observation(
        ResourceIndexFieldValueStatus::Known,
        values,
        &["https://www.cpuid.com/softwares/cpu-z.html"],
    )
}

fn cpu_z_field_observation(
    status: ResourceIndexFieldValueStatus,
    values: &[&str],
    evidence_urls: &[&str],
) -> CpuZFieldObservation {
    CpuZFieldObservation {
        status,
        values: values.iter().map(|value| json!(value)).collect(),
        evidence_urls: evidence_urls
            .iter()
            .map(|value| (*value).to_owned())
            .collect(),
    }
}

fn cpu_z_evidence() -> Vec<String> {
    vec!["https://www.cpuid.com/softwares/cpu-z.html".to_owned()]
}

fn cpu_z_check<'a>(audit: &'a CpuZContentAuditReport, field_id: &str) -> &'a CpuZContentCheck {
    audit
        .checks
        .iter()
        .find(|check| check.check_id == format!("cpu_z.field.{field_id}"))
        .expect("CPU-Z audit check")
}
