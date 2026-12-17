use std::collections::{BTreeMap, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, LockResult, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};
use yichen_contracts::{
    BrowserServiceArtifactReceipt, BrowserServiceCallerAuthorityRef, BrowserServiceGeneration,
    BrowserServiceOperationCorrelationRef, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    LLM_CHANNEL_LIST_OPERATION, LLM_TOOLBOX_CANCEL_OPERATION, LLM_TOOLBOX_POLL_OPERATION,
    LLM_TOOLBOX_RELEASE_SESSION_OPERATION, LLM_TOOLBOX_RESOLVE_ROUTE_OPERATION,
    LLM_TOOLBOX_RESOLVED_ASSET_BINDINGS_KEY, LLM_TOOLBOX_ROUTE_CATALOG_OPERATION,
    LLM_TOOLBOX_SUBMIT_OPERATION, LLM_WORKBENCH_OCR_CATALOG_OPERATION,
    LLM_WORKBENCH_OCR_POLICY_UPDATE_OPERATION, LLM_WORKBENCH_OCR_SETTINGS_GET_OPERATION,
    LLM_WORKBENCH_OCR_SETTINGS_UPDATE_OPERATION, LLM_WORKBENCH_OCR_TASK_CANCEL_OPERATION,
    LLM_WORKBENCH_OCR_TASK_LIST_OPERATION, LLM_WORKBENCH_OCR_TASK_RESULT_OPERATION,
    LLM_WORKBENCH_OCR_TASK_START_OPERATION, LLM_WORKBENCH_OCR_TASK_STATUS_OPERATION,
    LLM_WORKBENCH_RUN_CANCEL_OPERATION, LLM_WORKBENCH_RUN_GET_OPERATION,
    LLM_WORKBENCH_RUN_LIST_OPERATION, LLM_WORKBENCH_RUN_SUBMIT_OPERATION, LlmChannelListRequest,
    LlmChannelListResult, LlmToolboxJobRef, LlmToolboxPollResult, LlmToolboxPollState,
    LlmToolboxReleaseSessionRequest, LlmToolboxReleaseSessionResult, LlmToolboxRoute,
    LlmToolboxRouteCatalogRequest, LlmToolboxRouteCatalogSnapshot, LlmToolboxRouteRequest,
    LlmToolboxSubmission, LlmToolboxSubmitRequest, LlmWebSearchRequest, LlmWebSearchResult,
    LlmWorkbenchOcrCatalogRequest, LlmWorkbenchOcrCatalogSnapshot, LlmWorkbenchOcrExecutionResult,
    LlmWorkbenchOcrModelDescriptor, LlmWorkbenchOcrPolicyUpdateRequest,
    LlmWorkbenchOcrSettingsSnapshot, LlmWorkbenchOcrSettingsUpdateRequest,
    LlmWorkbenchOcrTaskCancelRequest, LlmWorkbenchOcrTaskListRequest,
    LlmWorkbenchOcrTaskListSnapshot, LlmWorkbenchOcrTaskReference, LlmWorkbenchOcrTaskSnapshot,
    LlmWorkbenchOcrTaskStartRequest, LlmWorkbenchRunListRequest, LlmWorkbenchRunListResult,
    LlmWorkbenchRunReference, LlmWorkbenchRunSnapshot, LlmWorkbenchRunSubmitRequest,
    ResourceStage1RunBindingStage, ResourceStage1ToolContext, ResourceStage2ToolTrustedContext,
    ResourceStage3Session, ResourceStage3SessionState, ResourceStage3ToolMode,
    ResourceStage3ToolTrustedContext, Retryability, SafeValue, SidecarHostRequest, TraceContext,
};
use yichen_llm_toolbox::{LlmRouteCatalogPort, LlmRuntimePort, LlmWorkbenchOcrPort};
use yichen_managed_sidecar::{
    MANAGED_SIDECAR_REQUEST_TIMEOUT, ManagedSidecarConfig, ManagedSidecarError,
    ManagedSidecarErrorKind, ManagedSidecarFailureObservation, ManagedSidecarManager,
    ManagedSidecarProcessDiagnostic, ManagedSidecarProfile,
    ManagedSidecarRecoveryEnvelopeDiagnostic,
    ManagedSidecarRuntimeWitness,
};
use yichen_runtime::{DataDirectory, DataRootLayout, ExitObservation, ProcessPhase, StopReason};

use crate::desktop_startup_progress::{WorkbenchStartupActivation, WorkbenchStartupObservation};

#[path = "llm_workbench_readiness.rs"]
mod readiness_edges;

#[path = "conversation_workbench_transport.rs"]
mod conversation_transport;
pub(crate) use conversation_transport::{BEICHEN_CONTROL_GATEWAY, BeichenControlApproval};

#[path = "conversation_attachment_admission.rs"]
mod attachment_admission;

#[path = "sequence_workbench_transport.rs"]
pub(crate) mod sequence_transport;

#[path = "furnace_workbench_transport.rs"]
pub(crate) mod furnace_transport;

#[path = "llm_workbench_session.rs"]
mod native_session;
#[path = "llm_workbench_native_drafts.rs"]
mod native_drafts;
pub(crate) use native_drafts::NativeBeichenTaskDraft;
#[cfg(all(test, windows))]
pub(crate) use native_session::test_support::NativeSessionFixture;
pub(crate) use native_session::{
    NativeWorkbenchEndedProof, NativeWorkbenchInterruptionProof, NativeWorkbenchSession,
    INTERRUPTED as WORKBENCH_TASK_INTERRUPTED,
};

const LLM_WORKBENCH_PROCESS_ID: &str = "llm.workbench.sidecar";
const LLM_WORKBENCH_SESSION_TOKEN_ENVIRONMENT: &str = "YICHEN_LLM_WORKBENCH_SESSION_TOKEN";
const LLM_WORKBENCH_RUNTIME_PROTOCOL: &str = "yichen.llm-workbench-sidecar.v2";
const LLM_WEB_SEARCH_START_OPERATION: &str = "llm.web_search.start";
const LLM_WEB_SEARCH_POLL_OPERATION: &str = "llm.web_search.poll";
const LLM_WEB_SEARCH_CANCEL_OPERATION: &str = "llm.web_search.cancel";
const LLM_WEB_SEARCH_INITIAL_POLL_INTERVAL: Duration = Duration::from_millis(100);
const LLM_WEB_SEARCH_MAX_POLL_INTERVAL: Duration = Duration::from_millis(500);
const LLM_WEB_SEARCH_TICKET_TIMEOUT: Duration = Duration::from_secs(65);
const LLM_WEB_SEARCH_CANCEL_TIMEOUT: Duration = Duration::from_millis(250);
const LLM_JOB_CANCEL_TIMEOUT: Duration = Duration::from_secs(10);
const LLM_WORKBENCH_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(10);
const TOOL_PACKAGE_HOST_CONTEXT_FIELD: &str = "_tool_package_host_context";
const WORKBENCH_ORIGIN_FIELD: &str = "_workbench_origin";
const RESOURCE_INDEX_E2E_TRACE_PATH_ENVIRONMENT: &str = "YICHEN_RESOURCE_INDEX_E2E_TRACE_PATH";
const RESOURCE_INDEX_E2E_TRACE_JOB_PREFIXES: [&str; 2] = ["resource-index-run-", "resource-unit-"];
const RESOURCE_INDEX_E2E_TRACE_SCHEMA_VERSION: u8 = 1;
const RESOURCE_INDEX_E2E_TRACE_MAX_LINE_BYTES: usize = 2 * 1024 * 1024;
const MAX_RETAINED_WORKBENCH_EXIT_RECORDS: usize = 6;
const TEST_CAPTURE_SESSION_ENVIRONMENT: &str = "YICHEN_TEST_CAPTURE_SESSION";
const TEST_CAPTURE_DEADLINE_ENVIRONMENT: &str = "YICHEN_TEST_CAPTURE_DEADLINE_UNIX_MS";
const TEST_CAPTURE_MAX_FUTURE_MS: u64 = 60 * 60 * 1_000;
const WORKBENCH_CAPTURE_CHANNEL_CAPACITY: usize = 256;
const WORKBENCH_CAPTURE_RECENT_EVENT_LIMIT: usize = 64;
const WORKBENCH_CAPTURE_PROCESS_FAILURE_LIMIT: usize = 8;
const WORKBENCH_CAPTURE_FILE_MAX_BYTES: u64 = 32 * 1024 * 1024;
const WORKBENCH_CAPTURE_FILE_MAX_EVENTS: u64 = 65_536;
const WORKBENCH_CAPTURE_TERMINAL_RESERVE_BYTES: u64 = 2 * 1024;
const BROWSER_SERVICE_HOST_ROUTE: &str = "llm-workbench-browser-service";
const CONVERSATION_BROWSER_HOST_ROUTE: &str = "llm-workbench-conversation-browser";
const BROWSER_SERVICE_HOST_OPERATION: &str = "llm.workbench.tool_packages.call";
const SCOPED_BROWSER_RECEIPT_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_SCOPED_BROWSER_RECEIPTS: usize = 512;
const MAX_SCOPED_BROWSER_ATTACHMENT_BYTES: usize = 32 * 1024 * 1024;
const BEICHEN_INPUT_HOST_ROUTE: &str = "llm-workbench-beichen-input";
const BEICHEN_INPUT_HOST_OPERATION: &str = "llm.workbench.beichen_input.resolve";
const COMPONENT_INPUT_HOST_ROUTE: &str = "llm-workbench-component-input";
const COMPONENT_INPUT_HOST_OPERATION: &str = "llm.workbench.component_input.resolve";
const BROWSER_SERVICE_PACKAGE_ID: &str = "browser.service";
const BROWSER_SERVICE_PACKAGE_VERSION: u64 = 2;
pub(crate) const BROWSER_SERVICE_PACKAGE_DIGEST: &str =
    "04d3f1dfb4e48c86688438229d90d3fcc3751589bee16c5e605d31b9e504c80b";
const BEICHEN_TARGET_PACKAGE_ID: &str = "beichen.target";
const BEICHEN_TARGET_PACKAGE_VERSION: u64 = 1;
const BEICHEN_TARGET_PACKAGE_DIGEST: &str =
    "0dc4f5e9d9702980c0713998879c477d49e0509fe772e22d0e74787c9182883d";
static RESOURCE_INDEX_E2E_TRACE_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

// Sidecar envelope namespaces use underscores; V2 payload operations retain their contract names.
fn workbench_sidecar_operation(operation: &str) -> &str {
    match operation {
        "llm.task.terminal-report.pull" => "llm.task.terminal_report.pull",
        "llm.task.terminal-report.ack" => "llm.task.terminal_report.ack",
        "component.llm_workbench.task.terminal-report.pull" => {
            "component.llm_workbench.task.terminal_report.pull"
        }
        "component.llm_workbench.task.terminal-report.ack" => {
            "component.llm_workbench.task.terminal_report.ack"
        }
        "module.llm_workbench.task.terminal-report.pull" => {
            "module.llm_workbench.task.terminal_report.pull"
        }
        "module.llm_workbench.task.terminal-report.ack" => {
            "module.llm_workbench.task.terminal_report.ack"
        }
        "beichen.llm_workbench.task.terminal-report.pull" => {
            "beichen.llm_workbench.task.terminal_report.pull"
        }
        "beichen.llm_workbench.task.terminal-report.ack" => {
            "beichen.llm_workbench.task.terminal_report.ack"
        }
        "resource.llm_workbench.task.terminal-report.pull" => {
            "resource.llm_workbench.task.terminal_report.pull"
        }
        "resource.llm_workbench.task.terminal-report.ack" => {
            "resource.llm_workbench.task.terminal_report.ack"
        }
        _ => operation,
    }
}

#[derive(serde::Serialize)]
struct ResourceIndexE2eSubmitTrace<'a> {
    schema_version: u8,
    event: &'static str,
    actor_id: &'a str,
    job_id: &'a str,
    step_id: &'a str,
    timestamp_unix_ms: u64,
    request: &'a LlmToolboxSubmitRequest,
}

#[derive(serde::Serialize)]
struct ResourceIndexE2eResultTrace<'a> {
    schema_version: u8,
    event: &'static str,
    actor_id: &'a str,
    job_id: &'a str,
    step_id: &'a str,
    timestamp_unix_ms: u64,
    result: &'a LlmToolboxPollResult,
}

#[derive(serde::Serialize)]
struct ResourceIndexE2eWebSearchTrace<'a> {
    schema_version: u8,
    event: &'static str,
    search_id: &'a str,
    query_sha256: &'a str,
    operation: &'a str,
    elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    timestamp_unix_ms: u64,
}

fn resource_index_e2e_trace_path() -> Option<PathBuf> {
    let value = std::env::var_os(RESOURCE_INDEX_E2E_TRACE_PATH_ENVIRONMENT)?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    if !path.is_absolute() || path.file_name().is_none() {
        return None;
    }
    let parent = path.parent()?;
    if parent.as_os_str().is_empty() || !parent.is_dir() {
        return None;
    }
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.file_type().is_file() => None,
        Ok(_) => Some(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(path),
        Err(_) => None,
    }
}

fn resource_index_e2e_trace_timestamp_unix_ms() -> Option<u64> {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

fn resource_index_e2e_trace_job_id(job_id: &str) -> bool {
    RESOURCE_INDEX_E2E_TRACE_JOB_PREFIXES
        .iter()
        .any(|prefix| job_id.starts_with(prefix))
}

fn append_resource_index_e2e_trace(path: &Path, record: &impl serde::Serialize) {
    let Ok(mut encoded) = serde_json::to_vec(record) else {
        return;
    };
    if encoded.len().saturating_add(1) > RESOURCE_INDEX_E2E_TRACE_MAX_LINE_BYTES {
        return;
    }
    encoded.push(b'\n');
    let Ok(_guard) = RESOURCE_INDEX_E2E_TRACE_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
    else {
        return;
    };
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    if file.write_all(&encoded).is_ok() {
        let _ = file.flush();
    }
}

fn trace_resource_index_e2e_submit(actor_id: &str, request: &LlmToolboxSubmitRequest) {
    if !resource_index_e2e_trace_job_id(&request.job_id) {
        return;
    }
    let Some(path) = resource_index_e2e_trace_path() else {
        return;
    };
    let Some(timestamp_unix_ms) = resource_index_e2e_trace_timestamp_unix_ms() else {
        return;
    };
    append_resource_index_e2e_trace(
        &path,
        &ResourceIndexE2eSubmitTrace {
            schema_version: RESOURCE_INDEX_E2E_TRACE_SCHEMA_VERSION,
            event: "submit_request",
            actor_id,
            job_id: &request.job_id,
            step_id: &request.step_id,
            timestamp_unix_ms,
            request,
        },
    );
}

fn trace_resource_index_e2e_result(
    event: &'static str,
    actor_id: &str,
    result: &LlmToolboxPollResult,
) {
    if result.state == LlmToolboxPollState::Pending
        || !resource_index_e2e_trace_job_id(&result.job_id)
    {
        return;
    }
    let Some(path) = resource_index_e2e_trace_path() else {
        return;
    };
    let Some(timestamp_unix_ms) = resource_index_e2e_trace_timestamp_unix_ms() else {
        return;
    };
    append_resource_index_e2e_trace(
        &path,
        &ResourceIndexE2eResultTrace {
            schema_version: RESOURCE_INDEX_E2E_TRACE_SCHEMA_VERSION,
            event,
            actor_id,
            job_id: &result.job_id,
            step_id: &result.step_id,
            timestamp_unix_ms,
            result,
        },
    );
}

fn trace_resource_index_e2e_web_search(
    event: &'static str,
    search_id: &str,
    query_sha256: &str,
    operation: &str,
    started_at: Instant,
    error: Option<&str>,
) {
    let Some(path) = resource_index_e2e_trace_path() else {
        return;
    };
    let Some(timestamp_unix_ms) = resource_index_e2e_trace_timestamp_unix_ms() else {
        return;
    };
    append_resource_index_e2e_trace(
        &path,
        &ResourceIndexE2eWebSearchTrace {
            schema_version: RESOURCE_INDEX_E2E_TRACE_SCHEMA_VERSION,
            event,
            search_id,
            query_sha256,
            operation,
            elapsed_ms: u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
            error,
            timestamp_unix_ms,
        },
    );
}

fn web_search_query_sha256(query: &str) -> String {
    format!("{:x}", Sha256::digest(query.as_bytes()))
}

#[derive(serde::Serialize)]
struct LlmWebSearchTicketStartRequest<'a> {
    search_id: &'a str,
    request: &'a LlmWebSearchRequest,
}

#[derive(serde::Serialize)]
struct LlmWebSearchTicketRequest<'a> {
    search_id: &'a str,
}

#[derive(serde::Deserialize)]
struct LlmWebSearchTicketState {
    search_id: String,
    state: String,
    result: Option<LlmWebSearchResult>,
}

#[derive(serde::Deserialize)]
struct LlmWebSearchTicketCancellation {
    search_id: String,
    accepted: bool,
}

fn next_web_search_poll_interval(current: Duration) -> Duration {
    current
        .saturating_mul(2)
        .min(LLM_WEB_SEARCH_MAX_POLL_INTERVAL)
}

fn remaining_until(deadline: Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    (!remaining.is_zero()).then_some(remaining)
}

fn web_search_cleanup_deadline() -> Instant {
    Instant::now() + LLM_WEB_SEARCH_CANCEL_TIMEOUT
}

fn normalize_web_search_exchange_error(
    trace: &TraceContext,
    error: Box<ErrorEnvelope>,
    cancellation: &AtomicBool,
    deadline: Instant,
) -> Box<ErrorEnvelope> {
    if cancellation.load(Ordering::Acquire) {
        port_error(trace, "llm.web_search.cancelled", Retryability::Never)
    } else if remaining_until(deadline).is_none() || error.code == "llm.workbench.request_timed_out"
    {
        port_error(trace, "llm.web_search.timeout", Retryability::Automatic)
    } else {
        error
    }
}

#[derive(Default)]
struct WorkbenchCaptureState {
    recent_events: VecDeque<serde_json::Value>,
    active_requests: BTreeMap<String, serde_json::Value>,
    process_failures: VecDeque<serde_json::Value>,
    mutex_holder: Option<serde_json::Value>,
}

struct ActiveWorkbenchCapture {
    capture_session: String,
    deadline_unix_ms: u64,
    writer_pid: u32,
    writer_started_at_unix_ms: u64,
    instance_ref: String,
    started_at: Instant,
    sender: SyncSender<serde_json::Value>,
    state: Mutex<WorkbenchCaptureState>,
    writer_dropped_events: Arc<AtomicU64>,
    writer_closed: Arc<AtomicBool>,
    snapshot_gaps: AtomicU64,
}

#[derive(Clone, Default)]
struct WorkbenchDiagnosticCapture {
    active: Option<Arc<ActiveWorkbenchCapture>>,
}

struct WorkbenchMutexCapture {
    capture: WorkbenchDiagnosticCapture,
    request_sequence: u64,
    operation_class: &'static str,
    wait_started_at: Instant,
    acquired_at: Option<Instant>,
    completes_request: bool,
}

impl WorkbenchMutexCapture {
    fn new(
        capture: &WorkbenchDiagnosticCapture,
        request_sequence: u64,
        operation_class: &'static str,
        completes_request: bool,
    ) -> Self {
        Self {
            capture: capture.clone(),
            request_sequence,
            operation_class,
            wait_started_at: Instant::now(),
            acquired_at: None,
            completes_request,
        }
    }

    fn acquired(&mut self) {
        if self.capture.active.is_none() {
            return;
        }
        self.acquired_at = Some(Instant::now());
        self.capture.record(serde_json::json!({
            "source":"desktop", "request_sequence":self.request_sequence,
            "operation_class":self.operation_class, "phase":"inner_lock_acquired",
            "lock_wait_ms":u64::try_from(self.wait_started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
        }));
    }
}

impl Drop for WorkbenchMutexCapture {
    fn drop(&mut self) {
        if let Some(acquired_at) = self.acquired_at {
            self.capture.record(serde_json::json!({
                "source":"desktop", "request_sequence":self.request_sequence,
                "operation_class":self.operation_class, "phase":"inner_lock_released",
                "hold_elapsed_ms":u64::try_from(acquired_at.elapsed().as_millis()).unwrap_or(u64::MAX),
            }));
            if self.completes_request {
                self.capture.desktop_phase(
                    self.request_sequence,
                    self.operation_class,
                    "request_finished",
                    self.wait_started_at,
                    None,
                    None,
                );
            }
        }
    }
}

impl WorkbenchDiagnosticCapture {
    fn from_environment(data_root: &DataRootLayout) -> Self {
        let Some((capture_session, deadline_unix_ms)) = validated_test_capture_environment() else {
            return Self::default();
        };
        Self::start(data_root, capture_session, deadline_unix_ms)
    }

    fn start(data_root: &DataRootLayout, capture_session: String, deadline_unix_ms: u64) -> Self {
        Self::start_with_writer_limits(
            data_root,
            capture_session,
            deadline_unix_ms,
            WORKBENCH_CAPTURE_FILE_MAX_BYTES,
            WORKBENCH_CAPTURE_FILE_MAX_EVENTS,
        )
    }

    fn start_with_writer_limits(
        data_root: &DataRootLayout,
        capture_session: String,
        deadline_unix_ms: u64,
        file_max_bytes: u64,
        file_max_events: u64,
    ) -> Self {
        let writer_pid = std::process::id();
        let now = workbench_capture_timestamp_unix_ms();
        let instance_ref = format!(
            "{writer_pid:08x}{:08x}",
            u32::try_from(now & u64::from(u32::MAX)).unwrap_or(u32::MAX)
        );
        let directory = workbench_diagnostic_capture_directory(data_root);
        let path = directory.join(format!("llm-workbench-{capture_session}.jsonl"));
        let (sender, receiver) = sync_channel(WORKBENCH_CAPTURE_CHANNEL_CAPACITY);
        let writer_dropped_events = Arc::new(AtomicU64::new(0));
        let thread_dropped_events = Arc::clone(&writer_dropped_events);
        let writer_closed = Arc::new(AtomicBool::new(false));
        let thread_writer_closed = Arc::clone(&writer_closed);
        let thread_capture_session = capture_session.clone();
        let thread_instance_ref = instance_ref.clone();
        let writer_thread = thread::Builder::new()
            .name("llm-workbench-safe-diagnostic-writer".to_owned())
            .spawn(move || {
                if std::fs::create_dir_all(&directory).is_err() {
                    thread_dropped_events.fetch_add(1, Ordering::Relaxed);
                    thread_writer_closed.store(true, Ordering::Release);
                    return;
                }
                let Ok(mut file) = OpenOptions::new().create_new(true).write(true).open(path)
                else {
                    thread_dropped_events.fetch_add(1, Ordering::Relaxed);
                    thread_writer_closed.store(true, Ordering::Release);
                    return;
                };
                let writer_started_at = Instant::now();
                let usable_bytes =
                    file_max_bytes.saturating_sub(WORKBENCH_CAPTURE_TERMINAL_RESERVE_BYTES);
                let mut written_bytes = 0_u64;
                let mut written_events = 0_u64;
                let terminal_reason = loop {
                    let current_time = workbench_capture_timestamp_unix_ms();
                    if current_time >= deadline_unix_ms {
                        break ("deadline_reached", "succeeded");
                    }
                    let wait = Duration::from_millis(
                        deadline_unix_ms
                            .saturating_sub(current_time)
                            .clamp(1, 1_000),
                    );
                    match receiver.recv_timeout(wait) {
                        Ok(record) => {
                            let Ok(mut encoded) = serde_json::to_vec(&record) else {
                                thread_dropped_events.fetch_add(1, Ordering::Relaxed);
                                continue;
                            };
                            encoded.push(b'\n');
                            let encoded_len = u64::try_from(encoded.len()).unwrap_or(u64::MAX);
                            if written_events >= file_max_events.saturating_sub(1)
                                || written_bytes.saturating_add(encoded_len) > usable_bytes
                            {
                                thread_dropped_events.fetch_add(1, Ordering::Relaxed);
                                break ("file_limit_reached", "failed");
                            }
                            if file.write_all(&encoded).is_err() {
                                thread_dropped_events.fetch_add(1, Ordering::Relaxed);
                                thread_writer_closed.store(true, Ordering::Release);
                                thread_dropped_events.fetch_add(
                                    u64::try_from(receiver.try_iter().count()).unwrap_or(u64::MAX),
                                    Ordering::Relaxed,
                                );
                                return;
                            }
                            written_bytes = written_bytes.saturating_add(encoded_len);
                            written_events = written_events.saturating_add(1);
                            let _ = file.flush();
                        }
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => {
                            break ("producer_closed", "succeeded");
                        }
                    }
                };
                thread_writer_closed.store(true, Ordering::Release);
                thread_dropped_events.fetch_add(
                    u64::try_from(receiver.try_iter().count()).unwrap_or(u64::MAX),
                    Ordering::Relaxed,
                );
                let observed_at_unix_ms = workbench_capture_timestamp_unix_ms();
                let terminal = serde_json::json!({
                    "schema_version": 1,
                    "capture_session": thread_capture_session,
                    "deadline_unix_ms": deadline_unix_ms,
                    "writer_pid": writer_pid,
                    "writer_started_at_unix_ms": now,
                    "instance_ref": thread_instance_ref,
                    "observed_at_unix_ms": observed_at_unix_ms,
                    "capture_elapsed_ms": u64::try_from(writer_started_at.elapsed().as_millis())
                        .unwrap_or(u64::MAX),
                    "event": {
                        "source": "desktop",
                        "phase": "capture_finished",
                        "outcome": terminal_reason.1,
                        "error_code": terminal_reason.0,
                        "writer_dropped_events": thread_dropped_events.load(Ordering::Relaxed),
                        "written_events": written_events,
                    },
                });
                if let Ok(mut encoded) = serde_json::to_vec(&terminal) {
                    encoded.push(b'\n');
                    let encoded_len = u64::try_from(encoded.len()).unwrap_or(u64::MAX);
                    if written_bytes.saturating_add(encoded_len) <= file_max_bytes {
                        if file.write_all(&encoded).is_err() {
                            thread_dropped_events.fetch_add(1, Ordering::Relaxed);
                        } else {
                            let _ = file.flush();
                        }
                    } else {
                        thread_dropped_events.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        if writer_thread.is_err() {
            writer_dropped_events.fetch_add(1, Ordering::Relaxed);
            writer_closed.store(true, Ordering::Release);
        }
        Self {
            active: Some(Arc::new(ActiveWorkbenchCapture {
                capture_session,
                deadline_unix_ms,
                writer_pid,
                writer_started_at_unix_ms: now,
                instance_ref,
                started_at: Instant::now(),
                sender,
                state: Mutex::new(WorkbenchCaptureState::default()),
                writer_dropped_events,
                writer_closed,
                snapshot_gaps: AtomicU64::new(0),
            })),
        }
    }

    fn record(&self, event: serde_json::Value) {
        let Some(active) = self.active.as_ref() else {
            return;
        };
        let observed_at_unix_ms = workbench_capture_timestamp_unix_ms();
        if observed_at_unix_ms >= active.deadline_unix_ms {
            return;
        }
        let record = serde_json::json!({
            "schema_version": 1,
            "capture_session": active.capture_session,
            "deadline_unix_ms": active.deadline_unix_ms,
            "writer_pid": active.writer_pid,
            "writer_started_at_unix_ms": active.writer_started_at_unix_ms,
            "instance_ref": active.instance_ref,
            "observed_at_unix_ms": observed_at_unix_ms,
            "capture_elapsed_ms": u64::try_from(active.started_at.elapsed().as_millis())
                .unwrap_or(u64::MAX),
            "event": event,
        });
        match active.state.try_lock() {
            Ok(mut state) => update_workbench_capture_state(&mut state, &record),
            Err(_) => {
                active.snapshot_gaps.fetch_add(1, Ordering::Relaxed);
            }
        }
        if active.writer_closed.load(Ordering::Acquire) {
            active.writer_dropped_events.fetch_add(1, Ordering::Relaxed);
        } else if let Err(error) = active.sender.try_send(record) {
            if matches!(error, TrySendError::Full(_) | TrySendError::Disconnected(_)) {
                active.writer_dropped_events.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn desktop_phase(
        &self,
        request_sequence: u64,
        operation_class: &'static str,
        phase: &'static str,
        started_at: Instant,
        outcome: Option<&'static str>,
        error_code: Option<&str>,
    ) {
        if self.active.is_none() {
            return;
        }
        self.record(serde_json::json!({
            "source": "desktop",
            "request_sequence": request_sequence,
            "operation_class": operation_class,
            "phase": phase,
            "elapsed_ms": u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
            "outcome": outcome,
            "error_code": error_code,
        }));
    }

    fn snapshot(&self) -> serde_json::Value {
        let Some(active) = self.active.as_ref() else {
            return serde_json::json!({"status": "off"});
        };
        let now = workbench_capture_timestamp_unix_ms();
        let status = if now >= active.deadline_unix_ms {
            "expired"
        } else {
            "active"
        };
        let base = serde_json::json!({
            "status": status,
            "capture_session": active.capture_session,
            "deadline_unix_ms": active.deadline_unix_ms,
            "writer_pid": active.writer_pid,
            "writer_started_at_unix_ms": active.writer_started_at_unix_ms,
            "instance_ref": active.instance_ref,
            "writer_dropped_events": active.writer_dropped_events.load(Ordering::Relaxed),
            "writer_closed": active.writer_closed.load(Ordering::Acquire),
            "snapshot_gaps": active.snapshot_gaps.load(Ordering::Relaxed),
        });
        let Ok(state) = active.state.try_lock() else {
            let mut busy = base;
            busy["status"] = serde_json::Value::String("busy".to_owned());
            return busy;
        };
        let mut snapshot = base;
        snapshot["active_requests"] =
            serde_json::Value::Array(state.active_requests.values().cloned().collect());
        snapshot["recent_events"] =
            serde_json::Value::Array(state.recent_events.iter().cloned().collect());
        snapshot["process_failures"] =
            serde_json::Value::Array(state.process_failures.iter().cloned().collect());
        snapshot["mutex_holder"] = state
            .mutex_holder
            .clone()
            .map(|mut holder| {
                holder["hold_elapsed_ms"] = serde_json::json!(
                    now.saturating_sub(holder["acquired_at_unix_ms"].as_u64().unwrap_or(now))
                );
                holder
            })
            .unwrap_or(serde_json::Value::Null);
        snapshot
    }
}

fn workbench_diagnostic_capture_directory(data_root: &DataRootLayout) -> PathBuf {
    data_root
        .directory(DataDirectory::Logs)
        .join("llm-workbench-diagnostics")
}

fn update_workbench_capture_state(state: &mut WorkbenchCaptureState, record: &serde_json::Value) {
    let Some(event) = record.get("event").and_then(serde_json::Value::as_object) else {
        return;
    };
    let source = event
        .get("source")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let phase = event
        .get("phase")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    if let Some(sequence) = event
        .get("request_sequence")
        .and_then(serde_json::Value::as_u64)
    {
        if source == "desktop" {
            if phase == "inner_lock_acquired" {
                state.mutex_holder = Some(serde_json::json!({
                    "request_sequence":sequence,
                    "operation_class":event.get("operation_class"),
                    "phase":phase,
                    "lock_wait_ms":event.get("lock_wait_ms"),
                    "acquired_at_unix_ms":record.get("observed_at_unix_ms"),
                }));
            } else if state
                .mutex_holder
                .as_ref()
                .is_some_and(|holder| holder["request_sequence"].as_u64() == Some(sequence))
            {
                if phase == "inner_lock_released" {
                    state.mutex_holder = None;
                } else if let Some(holder) = state.mutex_holder.as_mut() {
                    holder["phase"] = serde_json::json!(phase);
                }
            }
        }
        let key = format!("{source}:{sequence}");
        if matches!(phase, "request_finished" | "health_finished") {
            state.active_requests.remove(&key);
        } else {
            state.active_requests.insert(key, record.clone());
            while state.active_requests.len() > WORKBENCH_CAPTURE_RECENT_EVENT_LIMIT {
                let Some(first) = state.active_requests.keys().next().cloned() else {
                    break;
                };
                state.active_requests.remove(&first);
            }
        }
    }
    if phase == "process_failure" {
        state.process_failures.push_front(record.clone());
        while state.process_failures.len() > WORKBENCH_CAPTURE_PROCESS_FAILURE_LIMIT {
            state.process_failures.pop_back();
        }
    }
    state.recent_events.push_front(record.clone());
    while state.recent_events.len() > WORKBENCH_CAPTURE_RECENT_EVENT_LIMIT {
        state.recent_events.pop_back();
    }
}

fn workbench_capture_timestamp_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

fn validated_test_capture_environment() -> Option<(String, u64)> {
    let capture_session = std::env::var(TEST_CAPTURE_SESSION_ENVIRONMENT).ok()?;
    if !(16..=32).contains(&capture_session.len())
        || !capture_session
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    let deadline_unix_ms = std::env::var(TEST_CAPTURE_DEADLINE_ENVIRONMENT)
        .ok()?
        .parse::<u64>()
        .ok()?;
    let now = workbench_capture_timestamp_unix_ms();
    (deadline_unix_ms > now && deadline_unix_ms.saturating_sub(now) <= TEST_CAPTURE_MAX_FUTURE_MS)
        .then_some((capture_session, deadline_unix_ms))
}

fn desktop_diagnostic_operation_class(operation: &str) -> &'static str {
    if operation.starts_with("beichen.") {
        "beichen_task"
    } else if operation.starts_with("component.") {
        "component_task"
    } else if operation.starts_with("resource.") {
        "resource_task"
    } else if operation.starts_with("llm.task.") {
        "llm_task"
    } else if operation.starts_with("llm.run.") {
        "llm_run"
    } else if operation.starts_with("llm.") {
        "llm_control"
    } else {
        "other"
    }
}

struct ActiveLlmWorkbench {
    person_id: String,
    manager_instance_ref: String,
    manager: ManagedSidecarManager,
    fixed_routes: FixedRouteBinding,
    private_tool_routes: BTreeMap<String, crate::private_tool_runtime::PrivateToolSubmission>,
    schedule_poll: Option<conversation_transport::PendingSchedulePoll>,
    beichen_control: Option<conversation_transport::PendingBeichenControl>,
    schedule_effect_route: Option<conversation_transport::ScheduleEffectRoute>,
}

#[derive(Default)]
struct FixedRouteBinding(Option<(u64, Result<(), &'static str>)>);

impl FixedRouteBinding {
    fn outcome(&self, generation: u64) -> Option<Result<(), &'static str>> {
        self.0.filter(|(bound, _)| *bound == generation).map(|(_, result)| result)
    }

    fn bind(&mut self, generation: u64, phase: ProcessPhase, install: impl FnOnce() -> Result<(), &'static str>)
        -> Result<(), &'static str>
    {
        if phase != ProcessPhase::Running { return Ok(()); }
        if let Some(result) = self.outcome(generation) { return result; }
        let result = install();
        self.0 = Some((generation, result));
        result
    }
}

// A partial batch withdraws only the fixed routes it actually installed.
// Task loans, outstanding requests and another owner's routes are never replayed or removed.
struct FixedHostRoutes<'a> {
    manager: &'a mut ManagedSidecarManager,
    added: Vec<&'static str>,
}

impl FixedHostRoutes<'_> {
    fn ordinary(&mut self, route: &'static str,
        handler: impl Fn(&SidecarHostRequest) -> Result<serde_json::Value, String> + Send + Sync + 'static,
    ) -> Result<(), ManagedSidecarError> {
        self.manager.register_background_host_request_handler(route, handler)?;
        self.added.push(route);
        Ok(())
    }

    fn conversation(&mut self, route: &'static str,
        handler: impl Fn(&SidecarHostRequest) -> Result<serde_json::Value, String> + Send + Sync + 'static,
    ) -> Result<(), ManagedSidecarError> {
        self.manager.register_conversation_host_request_handler(route.to_owned(), handler)?;
        self.added.push(route);
        Ok(())
    }

    fn commit(mut self) { self.added.clear(); }
}

impl Drop for FixedHostRoutes<'_> {
    fn drop(&mut self) {
        for route in self.added.drain(..).rev() {
            self.manager.unregister_background_host_request_handler(route);
        }
    }
}

impl ActiveLlmWorkbench {
    fn fixed_routes_ready(&self) -> bool {
        self.fixed_routes.outcome(self.manager.worker_generation()) == Some(Ok(()))
    }

    fn reap_retired_private_tool_routes(&mut self) {
        let retired: Vec<_> = self
            .private_tool_routes
            .iter()
            .filter(|(_, submission)| submission.is_released())
            .map(|(route, _)| route.clone())
            .collect();
        for route in retired {
            self.manager
                .unregister_background_host_request_handler(&route);
            self.private_tool_routes.remove(&route);
        }
    }

    fn task_runtime_instance_ref(&self) -> String {
        format!(
            "{}:{}",
            self.manager_instance_ref,
            self.manager.worker_generation()
        )
    }
}

struct LlmWorkbenchDesktopInner {
    active: Option<ActiveLlmWorkbench>,
    diagnostic_code: Option<&'static str>,
    last_exit_records: VecDeque<serde_json::Value>,
}

struct BrowserServiceAttemptAttachment {
    attachment_ref: String,
    media_type: String,
    sha256: String,
    bytes: Vec<u8>,
    receipt: BrowserServiceArtifactReceipt,
}

struct BrowserServiceAttemptRecord {
    person_id: String,
    conversation_scope: Option<crate::browser_service::ConversationBrowserScope>,
    completed_at: Instant,
    current_identity: Option<CurrentToolAttemptIdentity>,
    rejected_before_dispatch: bool,
    response: serde_json::Value,
    operation: BrowserServiceOperationCorrelationRef,
    owner: BrowserServiceCallerAuthorityRef,
    attachments: Vec<BrowserServiceAttemptAttachment>,
}

type BrowserServiceAttemptRegistry =
    Arc<Mutex<BTreeMap<(String, String), BrowserServiceAttemptRecord>>>;

#[derive(Clone)]
struct BeichenTargetAttemptRecord {
    person_id: String,
    current_identity: Option<CurrentToolAttemptIdentity>,
    response: serde_json::Value,
}

type BeichenTargetAttemptRegistry =
    Arc<Mutex<BTreeMap<(String, String), BeichenTargetAttemptRecord>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct CurrentToolAttemptIdentity {
    owner_epoch: String,
    package_id: String,
    handler_ref: String,
    idempotency_key: String,
    generation: u64,
    step_id: String,
    controller_request_sha256: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserServiceTransportAttempt {
    schema_version: String,
    operation: String,
    package_id: String,
    package_version: u64,
    package_digest: String,
    handler_ref: String,
    host_operation: String,
    attempt_ref: String,
    idempotency_key: String,
    effect_receipt_ref: Option<String>,
    #[serde(default)]
    current_owner_epoch: Option<String>,
    arguments: serde_json::Value,
    execution_id: String,
    generation: u64,
    step_id: String,
    controller_request_sha256: String,
    timeout_ms: u64,
    request_sha256: String,
}

impl BrowserServiceTransportAttempt {
    fn browser_idempotency_key(&self) -> String {
        let Some(epoch) = &self.current_owner_epoch else {
            return self.idempotency_key.clone();
        };
        // The Workbench key is opaque; BrowserService requires a 32-digit hex key.
        // Keep the original in current_identity for attempt lookup and reconciliation.
        let mut digest = Sha256::new();
        digest.update(b"workbench-browser-idempotency-v1");
        for field in [epoch, &self.execution_id, &self.attempt_ref, &self.idempotency_key] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
        format!("{:x}", digest.finalize())[..32].to_owned()
    }

    fn current_identity(&self) -> Option<CurrentToolAttemptIdentity> {
        self.current_owner_epoch
            .as_ref()
            .map(|epoch| CurrentToolAttemptIdentity {
                owner_epoch: epoch.clone(),
                package_id: self.package_id.clone(),
                handler_ref: self.handler_ref.clone(),
                idempotency_key: self.idempotency_key.clone(),
                generation: self.generation,
                step_id: self.step_id.clone(),
                controller_request_sha256: self.controller_request_sha256.clone(),
            })
    }

    fn valid_dispatch_contract(&self) -> bool {
        let execute = self.operation == "execute";
        if !matches!(self.operation.as_str(), "execute" | "query" | "reconcile")
            || self.execution_id.is_empty()
            || self.attempt_ref.is_empty()
            || self.idempotency_key.is_empty()
            || self.generation == 0
            || !self.arguments.is_object()
            || (!execute
                && self
                    .arguments
                    .as_object()
                    .is_none_or(|args| !args.is_empty()))
        {
            return false;
        }
        match &self.current_owner_epoch {
            Some(epoch) => {
                !epoch.is_empty() && epoch.len() <= 192 && self.effect_receipt_ref.is_none()
            }
            None if execute => self
                .effect_receipt_ref
                .as_ref()
                .is_some_and(|value| !value.is_empty()),
            None => self.effect_receipt_ref.is_none(),
        }
    }
}

#[cfg(test)]
mod current_tool_transport_contract_tests {
    use super::*;

    fn request(operation: &str) -> BrowserServiceTransportAttempt {
        serde_json::from_value(serde_json::json!({
            "schema_version": "1.0", "operation": operation,
            "package_id": "beichen.target", "package_version": 1,
            "package_digest": "a".repeat(64), "handler_ref": "beichen_target.read",
            "host_operation": "llm.workbench.tool_packages.call",
            "attempt_ref": "attempt-1", "idempotency_key": "idempotency-1",
            "effect_receipt_ref": null, "current_owner_epoch": "epoch-1",
            "arguments": {}, "execution_id": "task-1", "generation": 1,
            "step_id": "step-1", "controller_request_sha256": "b".repeat(64),
            "timeout_ms": 1000, "request_sha256": "c".repeat(64)
        }))
        .expect("current envelope")
    }

    #[test]
    fn current_execute_and_observation_do_not_fabricate_legacy_receipts() {
        for operation in ["execute", "query", "reconcile"] {
            let request = request(operation);
            assert!(request.valid_dispatch_contract());
            assert!(request.effect_receipt_ref.is_none());
            assert!(request.current_identity().is_some());
        }
    }

    #[test]
    fn legacy_dispatch_and_current_dispatch_are_mutually_exclusive() {
        let mut request = request("execute");
        request.effect_receipt_ref = Some("legacy-effect-1".to_owned());
        assert!(!request.valid_dispatch_contract());
        request.current_owner_epoch = None;
        assert!(request.valid_dispatch_contract());
        request.effect_receipt_ref = None;
        assert!(!request.valid_dispatch_contract());
        request.operation = "query".to_owned();
        assert!(request.valid_dispatch_contract());
    }

    #[test]
    fn current_attempt_identity_is_stable_for_query_but_not_another_owner() {
        let execute = request("execute");
        let mut query = request("query");
        assert_eq!(execute.current_identity(), query.current_identity());
        query.current_owner_epoch = Some("another-epoch".to_owned());
        assert_ne!(execute.current_identity(), query.current_identity());
        query = request("query");
        query.idempotency_key = "another-key".to_owned();
        assert_ne!(execute.current_identity(), query.current_identity());
        query = request("query");
        query.controller_request_sha256 = "d".repeat(64);
        assert_ne!(execute.current_identity(), query.current_identity());
    }

    #[test]
    fn current_workbench_attempt_key_satisfies_native_browser_contract() {
        let mut attempt = request("execute");
        let key = "attempt-00112233445566778899aabbccddeeff";
        attempt.attempt_ref = key.to_owned();
        attempt.idempotency_key = key.to_owned();
        let native = attempt.browser_idempotency_key();
        assert!(yichen_contracts::IdempotencyContext::new(
            native.clone(), "1".repeat(64), "browser.service.acquire",
        ).is_ok());
        assert_eq!(attempt.current_identity().unwrap().idempotency_key, key);
        attempt.operation = "query".to_owned();
        attempt.timeout_ms += 1;
        attempt.request_sha256 = "2".repeat(64);
        assert_eq!(attempt.browser_idempotency_key(), native);
        attempt.attempt_ref = "attempt-10112233445566778899aabbccddeeff".to_owned();
        assert_ne!(attempt.browser_idempotency_key(), native);
        attempt.current_owner_epoch = None;
        assert_eq!(attempt.browser_idempotency_key(), key);
    }

    #[test]
    fn malformed_current_authority_or_query_arguments_are_rejected() {
        for epoch in ["".to_owned(), "a".repeat(193)] {
            let mut request = request("execute");
            request.current_owner_epoch = Some(epoch);
            assert!(!request.valid_dispatch_contract());
        }
        let mut request = request("query");
        request.arguments = serde_json::json!({"target_ref": "target:other"});
        assert!(!request.valid_dispatch_contract());
        request = self::request("execute");
        request.generation = 0;
        assert!(!request.valid_dispatch_contract());
        request = self::request("execute");
        request.operation = "unknown".to_owned();
        assert!(!request.valid_dispatch_contract());
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedInputResolveRequest {
    execution_id: String,
    public_execution_ref: String,
    #[serde(default)]
    external_task_ref: Option<String>,
    public_ref: String,
    expected_kind: String,
    expected_media_type: String,
    expected_size_bytes: u64,
    expected_sha256: String,
    expected_display_name: Option<String>,
}

fn dispatch_beichen_input_host_request(
    app: &AppHandle,
    person_id: &str,
    host_request: &SidecarHostRequest,
) -> Result<serde_json::Value, String> {
    if host_request.parent_request_id != BEICHEN_INPUT_HOST_ROUTE
        || host_request.operation != BEICHEN_INPUT_HOST_OPERATION
    {
        return Err("llm.workbench.beichen_input_route_invalid".to_owned());
    }
    let request: ManagedInputResolveRequest = serde_json::from_value(host_request.payload.clone())
        .map_err(|_| "llm.workbench.beichen_input_request_invalid".to_owned())?;
    if request.execution_id.is_empty()
        || request.public_execution_ref.is_empty()
        || request
            .external_task_ref
            .as_deref()
            .is_none_or(str::is_empty)
        || request.public_ref.is_empty()
        || !matches!(
            request.expected_kind.as_str(),
            "image" | "audio" | "video" | "file"
        )
        || request.expected_media_type.len() < 3
        || request.expected_sha256.len() != 64
        || !request
            .expected_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err("llm.workbench.beichen_input_request_invalid".to_owned());
    }
    let identity = app.state::<crate::auth::DesktopIdentityState>();
    if identity
        .authenticated_person_id()
        .map_err(str::to_owned)?
        .as_deref()
        != Some(person_id)
    {
        return Err("llm.workbench.identity_changed".to_owned());
    }
    let beichen = app.state::<crate::beichen::DesktopBeichenState>();
    let mut delivery =
        crate::beichen_workbench_delivery::DeliveryStore::open(&beichen.workbench_delivery_path())
            .map_err(str::to_owned)?;
    let binding = delivery
        .bind_execution_reference_for_external(
            person_id,
            &request.public_execution_ref,
            request
                .external_task_ref
                .as_deref()
                .expect("validated external Task reference"),
        )
        .map_err(str::to_owned)?;
    let prepared = delivery
        .get_prepared_submission(person_id, &binding.workspace_id, &binding.local_task_id)
        .map_err(str::to_owned)?
        .ok_or_else(|| "llm.workbench.beichen_input_not_bound".to_owned())?;
    let input = prepared
        .inputs
        .iter()
        .find(|input| input.public_ref == request.public_ref)
        .ok_or_else(|| "llm.workbench.beichen_input_scope_mismatch".to_owned())?;
    let owner = crate::workbench_gateway::AuthorizedWorkbenchCallerScope::module_instance(
        person_id,
        "module.llm_workbench",
        &binding.workspace_id,
        "beichen-primary",
    )
    .map_err(str::to_owned)?;
    app.state::<crate::workbench_assets::DesktopWorkbenchAssetState>()
        .resolve_beichen_task_input(
            &owner,
            &binding.request.call_id,
            input,
            crate::workbench_assets::ExpectedAssetMetadata {
                kind: &request.expected_kind,
                media_type: &request.expected_media_type,
                size_bytes: request.expected_size_bytes,
                sha256: &request.expected_sha256,
                display_name: request.expected_display_name.as_deref(),
            },
        )
        .map_err(str::to_owned)
}

fn dispatch_component_input_host_request(
    app: &AppHandle,
    person_id: &str,
    host_request: &SidecarHostRequest,
) -> Result<serde_json::Value, String> {
    if host_request.parent_request_id != COMPONENT_INPUT_HOST_ROUTE
        || host_request.operation != COMPONENT_INPUT_HOST_OPERATION
    {
        return Err("llm.workbench.component_input_route_invalid".to_owned());
    }
    let request: ManagedInputResolveRequest = serde_json::from_value(host_request.payload.clone())
        .map_err(|_| "llm.workbench.component_input_request_invalid".to_owned())?;
    if request.execution_id.is_empty()
        || request.public_execution_ref.is_empty()
        || request.external_task_ref.is_some()
        || request.public_ref.is_empty()
        || !matches!(
            request.expected_kind.as_str(),
            "image" | "audio" | "video" | "file"
        )
        || request.expected_media_type.len() < 3
        || request.expected_sha256.len() != 64
        || !request
            .expected_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err("llm.workbench.component_input_request_invalid".to_owned());
    }
    let identity = app.state::<crate::auth::DesktopIdentityState>();
    if identity
        .authenticated_person_id()
        .map_err(str::to_owned)?
        .as_deref()
        != Some(person_id)
    {
        return Err("llm.workbench.identity_changed".to_owned());
    }
    app.state::<crate::component_llm_workbench::DesktopComponentLlmWorkbenchState>()
        .resolve_input(
            &request.public_execution_ref,
            &app.state::<crate::workbench_assets::DesktopWorkbenchAssetState>(),
            &request.public_ref,
            crate::workbench_assets::ExpectedAssetMetadata {
                kind: &request.expected_kind,
                media_type: &request.expected_media_type,
                size_bytes: request.expected_size_bytes,
                sha256: &request.expected_sha256,
                display_name: request.expected_display_name.as_deref(),
            },
        )
        .map_err(str::to_owned)
}

fn browser_service_subject(execution_id: &str) -> String {
    execution_id.to_owned()
}

fn browser_service_operation(
    attempt_ref: &str,
) -> Result<BrowserServiceOperationCorrelationRef, String> {
    BrowserServiceOperationCorrelationRef::new(attempt_ref.to_owned())
        .map_err(|_| "browser_service.authenticated_caller_invalid".to_owned())
}

fn browser_service_caller(
    request: &BrowserServiceTransportAttempt,
    beichen_controlled: bool,
) -> Result<crate::browser_service::BrowserServiceAuthenticatedCaller, String> {
    let correlation_ref = browser_service_operation(&request.attempt_ref)?;
    let generation = BrowserServiceGeneration::new(request.generation)
        .map_err(|_| "browser_service.authenticated_caller_invalid".to_owned())?;
    crate::browser_service::BrowserServiceAuthenticatedCaller::from_local_adapter(
        BrowserServiceCallerAuthorityRef {
            authority_namespace: if beichen_controlled {
                "llm.workbench.beichen.browser_service"
            } else {
                "llm.workbench.browser_service"
            }
            .to_owned(),
            subject_ref: browser_service_subject(&request.execution_id),
            correlation_ref,
            generation,
        },
    )
    .map_err(str::to_owned)
}

fn browser_service_attempt_payload(record: &BrowserServiceAttemptRecord) -> serde_json::Value {
    serde_json::json!({
        "state": if record.rejected_before_dispatch { "rejected_before_dispatch" } else { "completed" },
        "response": record.response,
        "attachments": record.attachments.iter().map(|item| serde_json::json!({
            "attachment_ref": item.attachment_ref,
            "media_type": item.media_type,
            "sha256": item.sha256,
            "size_bytes": item.bytes.len(),
        })).collect::<Vec<_>>(),
    })
}

fn browser_service_preflight_response(code: &str) -> serde_json::Value {
    serde_json::json!({"outcome": {"status": "failed", "error": {"code": code, "retryable": false}}})
}

fn parse_browser_service_attempt(
    value: &serde_json::Value,
) -> Result<BrowserServiceTransportAttempt, String> {
    let request: BrowserServiceTransportAttempt = serde_json::from_value(value.clone())
        .map_err(|_| "llm.workbench.browser_service_request_invalid".to_owned())?;
    let browser = request.package_id == BROWSER_SERVICE_PACKAGE_ID
        && request.package_version == BROWSER_SERVICE_PACKAGE_VERSION
        && request.package_digest == BROWSER_SERVICE_PACKAGE_DIGEST
        && crate::browser_service::STANDARD_TOOL_HANDLER_REFS
            .contains(&request.handler_ref.as_str());
    let beichen_target = request.package_id == BEICHEN_TARGET_PACKAGE_ID
        && request.package_version == BEICHEN_TARGET_PACKAGE_VERSION
        && request.package_digest == BEICHEN_TARGET_PACKAGE_DIGEST
        && matches!(
            request.handler_ref.as_str(),
            "beichen_target.read" | "beichen_target.write"
        );
    if request.schema_version != "1.0"
        || !request.valid_dispatch_contract()
        || !(browser || beichen_target)
        || request.host_operation != BROWSER_SERVICE_HOST_OPERATION
        || request.timeout_ms == 0
        || request.step_id.is_empty()
        || ![&request.controller_request_sha256, &request.request_sha256].iter()
            .all(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err("llm.workbench.browser_service_request_invalid".to_owned());
    }
    Ok(request)
}

fn workbench_browser_sequence_assessment(
    app: &AppHandle,
    person_id: &str,
    scope: Option<&crate::browser_service::ConversationBrowserScope>,
    witness: &ManagedSidecarRuntimeWitness,
    attempt: Option<&BrowserServiceTransportAttempt>,
    expected_revision: Option<u64>,
    engineering: bool,
    catalog_gateway: Option<&str>,
) -> Result<serde_json::Value, String> {
    use yichen_managed_sidecar::ManagedSidecarSequenceOperation::McpOffer;

    const UNAVAILABLE: &str = "llm.workbench.browser_sequence_unavailable";
    let identity = app.state::<crate::auth::DesktopIdentityState>();
    let authenticated = identity.authenticated_interconnect_scope()?
        .filter(|scope| scope.native.owner_person_id == person_id).ok_or(UNAVAILABLE)?;
    let current = || -> Result<(), String> {
        if !witness.is_current() {
            return Err(UNAVAILABLE.to_owned());
        }
        identity.check_interconnect_scope(&authenticated)?;
        if let Some(scope) = scope {
            scope.check_live(&identity)?;
        }
        Ok(())
    };
    current()?;
    let (package_id, package_digest) = if engineering {
        ("workbench.engineering", "")
    } else {
        (BROWSER_SERVICE_PACKAGE_ID, BROWSER_SERVICE_PACKAGE_DIGEST)
    };
    let payload = serde_json::json!({"tool_group": {
        "owner_person_id": person_id, "subject_id": authenticated.native.native_principal_id,
        "workspace_id": authenticated.native.personal_workspace_id, "identity_epoch": authenticated.epoch,
        "workbench_worker_generation": witness.worker_generation(),
        "scope": scope.map(crate::browser_service::ConversationBrowserScope::view_key),
        "package_id": package_id, "package_sha256": package_digest,
        "execution_id": attempt.map(|value| value.execution_id.as_str()),
        "attempt_ref": attempt.map(|value| value.attempt_ref.as_str()),
        "expected_revision": expected_revision,
    }});
    let result = if let Some(gateway_id) = catalog_gateway.filter(|_| scope.is_some()
        && attempt.is_none() && expected_revision.is_none()) {
        conversation_transport::read_sequence_catalog(app, person_id,
            if engineering { "engineering" } else { "browser" }, gateway_id,
            Duration::from_millis(500), payload, || current().is_ok() && witness.is_current()).map_err(|_| UNAVAILABLE)?
    } else {
        let beichen = app.state::<crate::beichen::DesktopBeichenState>();
        let port = beichen.workbench_sequence_port(person_id).ok_or(UNAVAILABLE)?;
        let result = port.request(McpOffer, payload, Duration::from_millis(500)).map_err(|_| UNAVAILABLE)?;
        current()?;
        if !port.is_current() { return Err(UNAVAILABLE.to_owned()); }
        result
    };
    if result["state"] != "current"
        || result["availability_revision"].as_u64().is_none() {
        return Err(UNAVAILABLE.to_owned());
    }
    Ok(result)
}

pub(crate) fn publish_workbench_group_observation(
    app: &AppHandle,
    person_id: &str,
    observation: serde_json::Value,
) {
    use yichen_managed_sidecar::ManagedSidecarSequenceOperation::McpOffer;

    if let Some(port) = app.state::<crate::beichen::DesktopBeichenState>().workbench_sequence_port(person_id) {
        let _ = port.request(McpOffer, serde_json::json!({"tool_group_observation": {
            "owner_person_id": person_id, "observation": observation,
        }}), Duration::from_millis(40));
    }
}

pub(crate) fn browser_sequence_outcome(response: &serde_json::Value) -> &'static str {
    let terminal = &response["outcome"];
    if matches!(terminal["error"]["code"].as_str(), Some(
        "browser_service.operation_in_progress" | "browser_service.previous_attempt_outcome_unknown"
    )) {
        return "unknown";
    }
    match (terminal["status"].as_str(), terminal["data"]["context"]["disposition"].as_str()) {
        (Some("succeeded"), Some("succeeded")) => "succeeded",
        (Some("succeeded"), Some("outcome_unknown")) => "unknown",
        (Some("succeeded"), Some("cancelled")) => "cancelled",
        (Some("succeeded"), Some(_)) | (Some("failed"), _) => "failed",
        _ => "unknown",
    }
}

fn dispatch_browser_service_host_request(
    app: &AppHandle,
    person_id: &str,
    attempts: &BrowserServiceAttemptRegistry,
    target_attempts: &BeichenTargetAttemptRegistry,
    host_request: &SidecarHostRequest,
    witness: Option<&ManagedSidecarRuntimeWitness>,
    scoped: bool,
) -> Result<serde_json::Value, String> {
    if host_request.operation == crate::browser::local_document::model::WORKBENCH_HOST_OPERATION {
        return crate::browser::local_document::model::workbench_callback(app, person_id,
            witness.ok_or("browser.document_scope_denied")?, host_request).map_err(str::to_owned);
    }
    let route = if scoped { CONVERSATION_BROWSER_HOST_ROUTE } else { BROWSER_SERVICE_HOST_ROUTE };
    if host_request.parent_request_id != route || host_request.operation != BROWSER_SERVICE_HOST_OPERATION
    {
        return Err("llm.workbench.browser_service_route_invalid".to_owned());
    }
    let identity = app.state::<crate::auth::DesktopIdentityState>();
    let host = app.state::<crate::browser_service::BrowserServiceHost>();
    let scope: Option<crate::browser_service::ConversationBrowserScope> = match (
        scoped, host_request.payload.get("conversation_scope"),
    ) {
        (true, Some(raw)) => {
            if ["beichen_controlled", "public_execution_ref", "external_task_ref"]
                .iter().any(|field| host_request.payload.get(field).is_some())
            {
                return Err("llm.workbench.browser_service_route_invalid".to_owned());
            }
            let scope: crate::browser_service::ConversationBrowserScope =
                serde_json::from_value(raw.clone())
                    .map_err(|_| "browser_service.conversation_scope_invalid".to_owned())?;
            if scope.owner_person_id() != person_id {
                return Err("browser_service.conversation_scope_invalid".to_owned());
            }
            Some(scope)
        }
        (false, None) => None,
        _ => return Err("llm.workbench.browser_service_route_invalid".to_owned()),
    };
    let check_scoped = || -> Result<(), String> {
        if let Some(scope) = &scope {
            if witness.is_none_or(|worker| !worker.is_current()) {
                return Err("llm.workbench.worker_generation_changed".to_owned());
            }
            scope.check_live(&identity).map_err(str::to_owned)?;
        }
        Ok(())
    };
    check_scoped()?;
    let _scoped_activity = scope.as_ref().map(|scope| host.begin_conversation_browser(scope))
        .transpose().map_err(str::to_owned)?;
    let check_execution = |execution_id: &str| -> Result<(), String> {
        if execution_id.starts_with("interactive-") != scoped {
            return Err("llm.workbench.browser_service_attempt_scope_mismatch".to_owned());
        }
        Ok(())
    };
    let matches_record = |record: &BrowserServiceAttemptRecord| {
        record.person_id == person_id && record.conversation_scope == scope
    };
    let kind = host_request
        .payload
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?;
    match kind {
        "sequence_visibility" => {
            let fields = host_request.payload.as_object().ok_or("llm.workbench.browser_sequence_unavailable")?;
            let engineering = scoped && fields.get("kind_group").is_some_and(|value| value == "engineering");
            if fields.len() != (if scoped { 2 } else { 1 }) + usize::from(engineering) {
                return Err("llm.workbench.browser_sequence_unavailable".to_owned());
            }
            workbench_browser_sequence_assessment(app, person_id, scope.as_ref(),
                witness.ok_or("llm.workbench.browser_sequence_unavailable")?, None, None, engineering,
                Some(&host_request.gateway_request_id))
        }
        "sequence_engineering_observation" | "sequence_workbench_control_observation" if scoped => {
            let fields = host_request.payload.as_object().ok_or("llm.workbench.browser_service_request_invalid")?;
            let Some(observation) = fields.get("observation").filter(|value| value.is_object()) else {
                return Err("llm.workbench.browser_service_request_invalid".to_owned());
            };
            let package = observation["package_id"].as_str();
            let allowed = match kind {
                "sequence_engineering_observation" => package == Some("workbench.engineering"),
                _ => matches!(package, Some("workbench.tools.schedule" | "yichen.workbench.use_guide"
                    | "beichen.tools.workbench_control")),
            };
            if fields.len() != 3 || !allowed || observation["execution_harness"] != "workbench"
                || !observation["execution_id"].as_str().is_some_and(|id| id.starts_with("interactive-") && id.len() <= 192)
                || serde_json::to_vec(observation).map_or(true, |data| data.len() > 4096) {
                return Err("llm.workbench.browser_service_request_invalid".to_owned());
            }
            publish_workbench_group_observation(app, person_id, observation.clone());
            Ok(serde_json::json!({"state": "observed"}))
        }
        "release_execution" if !scoped => {
            let execution_id = host_request
                .payload
                .get("execution_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?;
            check_execution(execution_id)?;
            let released =
                release_browser_service_execution(app, person_id, attempts, execution_id)?;
            target_attempts
                .lock()
                .map_err(|_| "llm.workbench.beichen_target_unavailable".to_owned())?
                .retain(|(record_execution, _), record| {
                    record_execution != execution_id || record.person_id != person_id
                });
            Ok(serde_json::json!({"released": released}))
        }
        "attempt" => {
            let request = parse_browser_service_attempt(
                host_request
                    .payload
                    .get("request")
                    .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?,
            )?;
            check_execution(&request.execution_id)?;
            if scoped && (request.package_id != BROWSER_SERVICE_PACKAGE_ID
                || request.current_owner_epoch.is_none()
                || request.handler_ref == "browser_service.extract")
            {
                return Err("browser_service.conversation_capability_denied".to_owned());
            }
            if identity
                .authenticated_person_id()
                .map_err(str::to_owned)?
                .as_deref()
                != Some(person_id)
            {
                return Err("llm.workbench.identity_changed".to_owned());
            }
            let current_identity = request.current_identity();
            if request.package_id == BEICHEN_TARGET_PACKAGE_ID {
                return dispatch_beichen_target_attempt(
                    app,
                    person_id,
                    target_attempts,
                    host_request,
                    request,
                );
            }
            if request.operation != "execute" {
                let registry = attempts
                    .lock()
                    .map_err(|_| "llm.workbench.browser_service_unavailable".to_owned())?;
                return match registry
                    .get(&(request.execution_id.clone(), request.attempt_ref.clone()))
                    .filter(|record| matches_record(record))
                {
                    Some(record) if record.current_identity != current_identity => {
                        Err("llm.workbench.browser_service_attempt_scope_mismatch".to_owned())
                    }
                    Some(record) => Ok(browser_service_attempt_payload(record)),
                    None => Ok(serde_json::json!({"state": "absent"})),
                };
            }
            if let Some(existing) = attempts
                .lock()
                .map_err(|_| "llm.workbench.browser_service_unavailable".to_owned())?
                .get(&(request.execution_id.clone(), request.attempt_ref.clone()))
                .filter(|record| matches_record(record))
                .map(|record| {
                    if record.current_identity != current_identity {
                        Err("llm.workbench.browser_service_attempt_scope_mismatch".to_owned())
                    } else {
                        Ok(browser_service_attempt_payload(record))
                    }
                })
            {
                return existing;
            }
            check_scoped()?;
            if identity
                .authenticated_person_id()
                .map_err(str::to_owned)?
                .as_deref()
                != Some(person_id)
            {
                return Err("llm.workbench.identity_changed".to_owned());
            }
            let mode = app.state::<crate::mode::DesktopModeState>();
            // A delegated Beichen task still executes in Workbench. Its
            // provenance cannot put new effects in the native Beichen pool.
            let visibility = (|| {
                let revision = host_request.payload.get("sequence_visibility_revision").and_then(|value| value.as_u64())
                    .ok_or("llm.workbench.browser_sequence_unavailable")?;
                workbench_browser_sequence_assessment(app, person_id, scope.as_ref(),
                    witness.ok_or("llm.workbench.browser_sequence_unavailable")?, Some(&request), Some(revision), false, None)
            })();
            if let Err(error) = &visibility {
                if !scoped {
                    return Err(error.clone());
                }
            }
            let caller = match &scope {
                Some(scope) => crate::browser_service::BrowserServiceAuthenticatedCaller::from_conversation_adapter(
                    scope.clone(), browser_service_operation(&request.attempt_ref)?,
                ).map_err(str::to_owned)?,
                None => browser_service_caller(&request, false)?,
            };
            let mut owner = caller.claim().clone();
            let trace = TraceContext::root(
                request.controller_request_sha256[..32].to_owned(),
                request.controller_request_sha256[32..48].to_owned(),
            )
            .map_err(|_| "llm.workbench.browser_service_request_invalid".to_owned())?;
            let command_id = format!("browser-{}", &request.request_sha256[..32]);
            let observation = serde_json::json!({"package_id": BROWSER_SERVICE_PACKAGE_ID,
                "version_sha256": BROWSER_SERVICE_PACKAGE_DIGEST, "execution_id": request.execution_id,
                "attempt_ref": request.attempt_ref, "execution_harness": "workbench"});
            let publish = |phase, outcome, elapsed_ms, artifacts: Vec<String>| {
                let mut fact = observation.clone();
                fact["phase"] = serde_json::json!(phase);
                fact["outcome"] = serde_json::json!(outcome);
                fact["elapsed_ms"] = serde_json::json!(elapsed_ms);
                fact["artifact_refs"] = serde_json::json!(artifacts);
                publish_workbench_group_observation(app, person_id, fact);
            };
            publish("start", None::<&str>, None::<u64>, Vec::new());
            let started = Instant::now();
            let idempotency_key = request.browser_idempotency_key();
            let result = if visibility.is_ok() { Some(tauri::async_runtime::block_on(host.invoke_standard_tool_with_stage(
                app,
                &identity,
                &mode,
                caller,
                crate::browser_service::BrowserServiceToolInvocation {
                    handler_ref: request.handler_ref,
                    arguments: request.arguments,
                    trace,
                    command_id,
                    idempotency_key: Some(idempotency_key),
                },
            ))) } else { None };
            let elapsed = u64::try_from(started.elapsed().as_millis()).ok();
            use crate::browser_service::BrowserServiceToolFailure::BeforeDispatch;
            let (operation, response, artifacts, rejected_before_dispatch) = match result {
                Some(Ok(output)) => {
                    let outcome = browser_sequence_outcome(&output.response);
                    let artifacts = output.artifacts.iter().take(16)
                        .map(|item| item.receipt.artifact_ref.as_str().to_owned()).collect();
                    publish("terminal", Some(outcome), elapsed, artifacts);
                    if !output.artifact_egress_failures.is_empty() {
                        return Err(output.artifact_egress_failures[0].code.to_owned());
                    }
                    (output.operation, output.response, output.artifacts, false)
                }
                Some(Err(BeforeDispatch(code))) if scoped => {
                    publish("terminal", Some("failed"), elapsed, Vec::new());
                    (owner.correlation_ref.clone(), browser_service_preflight_response(code), Vec::new(), true)
                }
                Some(Err(error)) => {
                    publish("terminal", Some("unknown"), elapsed, Vec::new());
                    return Err(error.code().to_owned());
                }
                None => {
                    publish("terminal", Some("failed"), elapsed, Vec::new());
                    let code = visibility.err().ok_or("llm.workbench.browser_sequence_unavailable")?;
                    (owner.correlation_ref.clone(), browser_service_preflight_response(&code), Vec::new(), true)
                }
            };
            check_scoped()?;
            owner.correlation_ref = operation.clone();
            let record = BrowserServiceAttemptRecord {
                person_id: person_id.to_owned(),
                conversation_scope: scope.clone(),
                completed_at: Instant::now(),
                current_identity,
                rejected_before_dispatch,
                response,
                operation,
                owner,
                attachments: artifacts
                    .into_iter()
                    .map(|item| BrowserServiceAttemptAttachment {
                        attachment_ref: item.receipt.artifact_ref.as_str().to_owned(),
                        media_type: item.media_type,
                        sha256: format!("{:x}", Sha256::digest(&item.bytes)),
                        bytes: item.bytes,
                        receipt: item.receipt,
                    })
                    .collect(),
            };
            let payload = browser_service_attempt_payload(&record);
            if scoped && record.response["outcome"]["error"]["code"] == "browser_service.operation_in_progress" {
                return Ok(payload); // Not a terminal receipt; an exact later read may settle it.
            }
            let mut registry = attempts.lock()
                .map_err(|_| "llm.workbench.browser_service_unavailable".to_owned())?;
            if scoped {
                registry.retain(|_, item| item.conversation_scope.is_none()
                    || item.completed_at.elapsed() < SCOPED_BROWSER_RECEIPT_TTL);
                let (count, bytes) = registry.values().filter(|item| item.conversation_scope.is_some())
                    .fold((0, 0_usize), |(count, bytes), item| (count + 1, bytes.saturating_add(
                        item.attachments.iter().map(|asset| asset.bytes.len()).sum(),
                    )));
                if count >= MAX_SCOPED_BROWSER_RECEIPTS
                    || bytes.saturating_add(record.attachments.iter().map(|asset| asset.bytes.len()).sum())
                        > MAX_SCOPED_BROWSER_ATTACHMENT_BYTES
                {
                    return Err("llm.workbench.browser_service_receipt_capacity".to_owned());
                }
            }
            registry.insert((request.execution_id, request.attempt_ref), record);
            Ok(payload)
        }
        "attachment_chunk" => {
            let execution_id = host_request
                .payload
                .get("execution_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?;
            check_execution(execution_id)?;
            let attempt_ref = host_request
                .payload
                .get("attempt_ref")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?;
            let attachment_ref = host_request
                .payload
                .get("attachment_ref")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?;
            let offset = host_request
                .payload
                .get("offset")
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?;
            let length = host_request
                .payload
                .get("length")
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .filter(|value| *value > 0 && *value <= 384 * 1024)
                .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?;
            let registry = attempts
                .lock()
                .map_err(|_| "llm.workbench.browser_service_unavailable".to_owned())?;
            let attachment = registry
                .get(&(execution_id.to_owned(), attempt_ref.to_owned()))
                .filter(|record| matches_record(record))
                .and_then(|record| {
                    record
                        .attachments
                        .iter()
                        .find(|item| item.attachment_ref == attachment_ref)
                })
                .ok_or_else(|| "llm.workbench.browser_service_attachment_unavailable".to_owned())?;
            let end = offset
                .checked_add(length)
                .filter(|end| *end <= attachment.bytes.len())
                .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?;
            check_scoped()?;
            Ok(serde_json::json!({"data_base64": BASE64.encode(&attachment.bytes[offset..end])}))
        }
        "ack" => {
            let execution_id = host_request
                .payload
                .get("execution_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?;
            check_execution(execution_id)?;
            let ack = host_request
                .payload
                .get("ack")
                .and_then(serde_json::Value::as_object)
                .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?;
            let attempt_ref = ack
                .get("attempt_ref")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?;
            let commit_refs = ack
                .get("commits")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?
                .iter()
                .map(|item| {
                    item.get("attachment_ref")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| "llm.workbench.browser_service_request_invalid".to_owned())?;
            let (operation, receipts) = {
                let registry = attempts
                    .lock()
                    .map_err(|_| "llm.workbench.browser_service_unavailable".to_owned())?;
                let record = registry
                    .get(&(execution_id.to_owned(), attempt_ref.to_owned()))
                    .filter(|record| matches_record(record))
                    .ok_or_else(|| {
                        "llm.workbench.browser_service_attachment_unavailable".to_owned()
                    })?;
                let mut expected = record
                    .attachments
                    .iter()
                    .map(|item| item.attachment_ref.clone())
                    .collect::<Vec<_>>();
                expected.sort();
                if commit_refs != expected {
                    return Err("llm.workbench.browser_service_ack_invalid".to_owned());
                }
                (
                    record.operation.clone(),
                    record
                        .attachments
                        .iter()
                        .map(|item| item.receipt.clone())
                        .collect::<Vec<_>>(),
                )
            };
            check_scoped()?;
            let mode = app.state::<crate::mode::DesktopModeState>();
            host.acknowledge_standard_tool_artifacts(&identity, &mode, operation, &receipts)
                .map_err(str::to_owned)?;
            if let Some(record) = attempts
                .lock()
                .map_err(|_| "llm.workbench.browser_service_unavailable".to_owned())?
                .get_mut(&(execution_id.to_owned(), attempt_ref.to_owned()))
                .filter(|record| matches_record(record))
            {
                record.attachments.clear();
            }
            Ok(serde_json::json!({"acknowledged": true}))
        }
        _ => Err("llm.workbench.browser_service_request_invalid".to_owned()),
    }
}

fn dispatch_beichen_target_attempt(
    app: &AppHandle,
    person_id: &str,
    attempts: &BeichenTargetAttemptRegistry,
    host_request: &SidecarHostRequest,
    request: BrowserServiceTransportAttempt,
) -> Result<serde_json::Value, String> {
    let key = (request.execution_id.clone(), request.attempt_ref.clone());
    let current_identity = request.current_identity();
    let identity = app.state::<crate::auth::DesktopIdentityState>();
    if identity
        .authenticated_person_id()
        .map_err(str::to_owned)?
        .as_deref()
        != Some(person_id)
    {
        return Err("llm.workbench.identity_changed".to_owned());
    }
    let public_execution_ref = host_request
        .payload
        .get("public_execution_ref")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "llm.workbench.beichen_target_request_invalid".to_owned())?;
    let external_task_ref = host_request
        .payload
        .get("external_task_ref")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "llm.workbench.beichen_target_request_invalid".to_owned())?;
    let beichen = app.state::<crate::beichen::DesktopBeichenState>();
    let mut delivery =
        crate::beichen_workbench_delivery::DeliveryStore::open(&beichen.workbench_delivery_path())
            .map_err(str::to_owned)?;
    let binding = delivery
        .bind_execution_reference_for_external(person_id, public_execution_ref, external_task_ref)
        .map_err(str::to_owned)?;
    if let Some(existing) = attempts
        .lock()
        .map_err(|_| "llm.workbench.beichen_target_unavailable".to_owned())?
        .get(&key)
        .filter(|record| record.person_id == person_id)
        .cloned()
    {
        if existing.current_identity != current_identity {
            return Err("llm.workbench.beichen_target_attempt_scope_mismatch".to_owned());
        }
        return Ok(serde_json::json!({
            "state": "completed",
            "response": existing.response,
            "attachments": [],
        }));
    }
    if request.operation != "execute" {
        return Ok(serde_json::json!({"state": "absent"}));
    }
    let target_ref = request
        .arguments
        .get("target_ref")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "llm.workbench.beichen_target_request_invalid".to_owned())?;
    let assets = app.state::<crate::workbench_assets::DesktopWorkbenchAssetState>();
    let result = match request.handler_ref.as_str() {
        "beichen_target.read" => {
            let offset = request
                .arguments
                .get("offset")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| "llm.workbench.beichen_target_request_invalid".to_owned())?;
            let max_bytes = request
                .arguments
                .get("max_bytes")
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| "llm.workbench.beichen_target_request_invalid".to_owned())?;
            if binding.request.business_target_ref.as_deref() == Some(target_ref) {
                assets.read_beichen_file_target(
                    person_id,
                    &binding.workspace_id,
                    target_ref,
                    offset,
                    max_bytes,
                )
            } else {
                let prepared = delivery
                    .get_prepared_submission(
                        person_id,
                        &binding.workspace_id,
                        &binding.local_task_id,
                    )
                    .map_err(str::to_owned)?
                    .ok_or_else(|| "llm.workbench.beichen_target_not_bound".to_owned())?;
                let input = prepared
                    .inputs
                    .iter()
                    .find(|input| input.public_ref == target_ref)
                    .ok_or_else(|| "llm.workbench.beichen_target_scope_mismatch".to_owned())?;
                let owner =
                    crate::workbench_gateway::AuthorizedWorkbenchCallerScope::module_instance(
                        person_id,
                        "module.llm_workbench",
                        &binding.workspace_id,
                        "beichen-primary",
                    )
                    .map_err(str::to_owned)?;
                assets.read_beichen_task_input(
                    &owner,
                    &binding.request.call_id,
                    input,
                    offset,
                    max_bytes,
                )
            }
        }
        "beichen_target.write" => {
            if binding.request.business_target_ref.as_deref() != Some(target_ref) {
                return Err("llm.workbench.beichen_target_scope_mismatch".to_owned());
            }
            let expected_sha256 = request
                .arguments
                .get("expected_sha256")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "llm.workbench.beichen_target_request_invalid".to_owned())?;
            let content = request
                .arguments
                .get("content")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "llm.workbench.beichen_target_request_invalid".to_owned())?;
            assets.write_beichen_file_target(
                person_id,
                &binding.workspace_id,
                target_ref,
                expected_sha256,
                content,
            )
        }
        _ => Err("llm.workbench.beichen_target_request_invalid"),
    };
    let response = match result {
        Ok(result) => serde_json::json!({
            "outcome": {"status": "succeeded"},
            "result": result,
        }),
        Err(code) => serde_json::json!({
            "outcome": {
                "status": "failed",
                "error": {"code": code, "message": code, "retryable": false},
            },
        }),
    };
    attempts
        .lock()
        .map_err(|_| "llm.workbench.beichen_target_unavailable".to_owned())?
        .insert(
            key,
            BeichenTargetAttemptRecord {
                person_id: person_id.to_owned(),
                current_identity,
                response: response.clone(),
            },
        );
    Ok(serde_json::json!({
        "state": "completed",
        "response": response,
        "attachments": [],
    }))
}

fn release_browser_service_execution(
    app: &AppHandle,
    person_id: &str,
    attempts: &BrowserServiceAttemptRegistry,
    execution_id: &str,
) -> Result<usize, String> {
    let owners = {
        let registry = attempts
            .lock()
            .map_err(|_| "llm.workbench.browser_service_unavailable".to_owned())?;
        let mut owners = BTreeMap::new();
        for ((record_execution_id, _), record) in registry.iter() {
            if record_execution_id == execution_id && record.person_id == person_id
                && record.conversation_scope.is_none()
            {
                owners.insert(
                    (
                        record.owner.subject_ref.clone(),
                        record.owner.generation.get(),
                    ),
                    record.owner.clone(),
                );
            }
        }
        owners.into_values().collect::<Vec<_>>()
    };
    let identity = app.state::<crate::auth::DesktopIdentityState>();
    let mode = app.state::<crate::mode::DesktopModeState>();
    let host = app.state::<crate::browser_service::BrowserServiceHost>();
    let mut released = 0usize;
    for owner in owners {
        let caller =
            crate::browser_service::BrowserServiceAuthenticatedCaller::from_local_adapter(owner)
                .map_err(str::to_owned)?;
        released += tauri::async_runtime::block_on(
            host.release_standard_tool_owner(app, &identity, &mode, caller),
        )
        .map_err(str::to_owned)?;
    }
    attempts
        .lock()
        .map_err(|_| "llm.workbench.browser_service_unavailable".to_owned())?
        .retain(|(record_execution_id, _), record| {
            record_execution_id != execution_id || record.person_id != person_id
                || record.conversation_scope.is_some()
        });
    Ok(released)
}

type ActiveJobExchangeRegistry = Mutex<BTreeMap<(String, String), Vec<Arc<AtomicBool>>>>;
type ActiveRunExchangeRegistry = Mutex<BTreeMap<String, Vec<Arc<AtomicBool>>>>;

type WorkbenchActivityResult =
    Result<(yichen_contracts::WorkbenchTaskActivityCounts, bool), &'static str>;

/// Ordinary acquisitions register intent before waiting. Observers never queue
/// on this mutex, and release a protocol read when any ordinary owner arrives.
struct WorkbenchPriorityMutex<T> {
    mutex: Mutex<T>,
    normal_requests: AtomicUsize,
}

struct WorkbenchBusinessIntent<'a>(&'a AtomicUsize);

impl Drop for WorkbenchBusinessIntent<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct WorkbenchPriorityGuard<'a, T> {
    guard: MutexGuard<'a, T>,
    _intent: WorkbenchBusinessIntent<'a>,
}

impl<T> std::ops::Deref for WorkbenchPriorityGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<T> std::ops::DerefMut for WorkbenchPriorityGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<T> WorkbenchPriorityMutex<T> {
    fn new(value: T) -> Self {
        Self {
            mutex: Mutex::new(value),
            normal_requests: AtomicUsize::new(0),
        }
    }

    fn business_intent(&self) -> WorkbenchBusinessIntent<'_> {
        self.normal_requests.fetch_add(1, Ordering::AcqRel);
        WorkbenchBusinessIntent(&self.normal_requests)
    }

    fn business_pending(&self) -> bool {
        self.normal_requests.load(Ordering::Acquire) != 0
    }

    fn lock(&self) -> LockResult<WorkbenchPriorityGuard<'_, T>> {
        let intent = self.business_intent();
        match self.mutex.lock() {
            Ok(guard) => Ok(WorkbenchPriorityGuard {
                guard,
                _intent: intent,
            }),
            Err(error) => Err(PoisonError::new(WorkbenchPriorityGuard {
                guard: error.into_inner(),
                _intent: intent,
            })),
        }
    }

    fn try_lock(
        &self,
    ) -> Result<WorkbenchPriorityGuard<'_, T>, TryLockError<WorkbenchPriorityGuard<'_, T>>> {
        let intent = self.business_intent();
        match self.mutex.try_lock() {
            Ok(guard) => Ok(WorkbenchPriorityGuard {
                guard,
                _intent: intent,
            }),
            Err(TryLockError::WouldBlock) => Err(TryLockError::WouldBlock),
            Err(TryLockError::Poisoned(error)) => Err(TryLockError::Poisoned(PoisonError::new(
                WorkbenchPriorityGuard {
                    guard: error.into_inner(),
                    _intent: intent,
                },
            ))),
        }
    }

    fn try_observe_lock(&self) -> Result<MutexGuard<'_, T>, TryLockError<MutexGuard<'_, T>>> {
        if self.business_pending() {
            return Err(TryLockError::WouldBlock);
        }
        let guard = self.mutex.try_lock()?;
        if self.business_pending() {
            return Err(TryLockError::WouldBlock);
        }
        Ok(guard)
    }
}

#[derive(serde::Deserialize)]
struct ActivityTaskList {
    schema_version: String,
    operation: String,
    tasks: Vec<ActivityTask>,
    next_cursor: Option<String>,
}

#[derive(serde::Deserialize)]
struct ActivityTask {
    execution_ref: String,
    lifecycle_state: String,
}

fn task_activity_counts(value: serde_json::Value) -> WorkbenchActivityResult {
    let list: ActivityTaskList =
        serde_json::from_value(value).map_err(|_| "system_activity.workbench_response_invalid")?;
    if list.schema_version != "2.0"
        || list.operation != "llm.control.observation.task.list.result"
        || list.tasks.len() > 200
        || list
            .next_cursor
            .as_ref()
            .is_some_and(|cursor| cursor.is_empty() || list.tasks.is_empty())
    {
        return Err("system_activity.workbench_response_invalid");
    }
    let mut counts = yichen_contracts::WorkbenchTaskActivityCounts::default();
    let mut seen = std::collections::HashSet::new();
    for task in list.tasks {
        if !task.execution_ref.starts_with("task:") || !seen.insert(task.execution_ref) {
            return Err("system_activity.workbench_response_invalid");
        }
        match task.lifecycle_state.as_str() {
            "queued" => counts.queued += 1,
            "active" => counts.active += 1,
            "waiting_for_beichen" => counts.waiting += 1,
            "cancelling" => counts.cancelling += 1,
            "finalizing" => counts.finalizing += 1,
            // A task may finish between filtering and projection.
            "terminal" => {}
            _ => return Err("system_activity.workbench_response_invalid"),
        }
    }
    Ok((counts, list.next_cursor.is_some()))
}

fn unconfigured_workbench_is_idle(value: serde_json::Value) -> bool {
    #[derive(serde::Deserialize)]
    struct Health {
        protocol: String,
        status: String,
        chat: Chat,
        ocr: Ocr,
    }
    #[derive(serde::Deserialize)]
    struct Chat {
        status: String,
        diagnostic_code: String,
    }
    #[derive(serde::Deserialize)]
    struct Ocr {
        status: String,
        active_tasks: u32,
    }

    serde_json::from_value::<Health>(value).is_ok_and(|health| {
        health.protocol == LLM_WORKBENCH_RUNTIME_PROTOCOL
            && health.status == "ready"
            && health.chat.status == "unconfigured"
            && health.chat.diagnostic_code == "llm.workbench.chat_unconfigured"
            && health.ocr.status == "healthy"
            && health.ocr.active_tasks == 0
    })
}

/// Private durable callback route for a long-running Workbench task. It is
/// intentionally scoped to desktop internals: the public `llm.run.*` contract
/// never exposes sidecar request IDs or a host gateway handle.
pub(crate) type LlmWorkbenchBackgroundHostRequestHandler =
    Arc<dyn Fn(&SidecarHostRequest) -> Result<serde_json::Value, String> + Send + Sync + 'static>;

#[derive(Default)]
struct NativeTaskDocking {
    tool_loan: Option<serde_json::Value>,
    component_plugin_link: Option<serde_json::Value>,
    sequence_skill_scope: Option<crate::beichen_workbench_delivery::BeichenTaskSkillScope>,
}

fn scoped_task_envelope(
    caller_scope: serde_json::Value,
    task: serde_json::Value,
    docking: NativeTaskDocking,
) -> serde_json::Value {
    let mut payload = serde_json::json!({"caller_scope": caller_scope, "task": task});
    if let Some(loan) = docking.tool_loan {
        payload["tool_loan"] = loan;
    }
    if let Some(link) = docking.component_plugin_link {
        payload["component_plugin_link"] = link;
    }
    if let Some(scope) = docking.sequence_skill_scope {
        payload["sequence_skill_scope"] = serde_json::json!(scope);
    }
    payload
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LlmWorkbenchBackgroundHostRoute {
    parent_request_id: String,
}

#[cfg(test)]
impl LlmWorkbenchBackgroundHostRoute {
    pub(crate) fn synthetic_for_test(parent_request_id: &str) -> Self {
        Self {
            parent_request_id: parent_request_id.to_owned(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct DesktopLlmWorkbenchRuntimeBridge {
    inner: Arc<WorkbenchPriorityMutex<LlmWorkbenchDesktopInner>>,
    browser_service_app: Arc<Mutex<Option<AppHandle>>>,
    request_sequence: Arc<AtomicU64>,
    diagnostic_capture: WorkbenchDiagnosticCapture,
    active_job_exchanges: Arc<ActiveJobExchangeRegistry>,
    active_run_exchanges: Arc<ActiveRunExchangeRegistry>,
}

#[derive(Clone)]
pub(crate) struct ActorScopedLlmWorkbenchOcrPort {
    runtime: DesktopLlmWorkbenchRuntimeBridge,
    actor_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LlmWorkbenchReadiness {
    pub person_id: String,
    pub manager_instance_ref: String,
    pub available: bool,
}

impl LlmWorkbenchReadiness {
    fn from_phase(person_id: &str, manager_instance_ref: &str, phase: ProcessPhase) -> Self {
        Self {
            person_id: person_id.to_owned(),
            manager_instance_ref: manager_instance_ref.to_owned(),
            available: phase == ProcessPhase::Running,
        }
    }
}

pub struct DesktopLlmWorkbenchState {
    data_root: DataRootLayout,
    runtime_override: Option<PathBuf>,
    inner: Arc<WorkbenchPriorityMutex<LlmWorkbenchDesktopInner>>,
    shutting_down: AtomicBool,
    request_sequence: Arc<AtomicU64>,
    diagnostic_capture: WorkbenchDiagnosticCapture,
    active_job_exchanges: Arc<ActiveJobExchangeRegistry>,
    active_run_exchanges: Arc<ActiveRunExchangeRegistry>,
    browser_service_app: Arc<Mutex<Option<AppHandle>>>,
    readiness_edges: Mutex<readiness_edges::ReadinessEdges>,
    channel_state: OnceLock<Arc<crate::channel_state::ChannelStateCoordinator>>,
    background_host_wakeup: OnceLock<std::sync::mpsc::SyncSender<()>>,
    furnace_session: Mutex<Option<Arc<furnace_transport::WorkbenchFurnaceSession>>>,
    browser_service_attempts: BrowserServiceAttemptRegistry,
    beichen_target_attempts: BeichenTargetAttemptRegistry,
    beichen_reloads: Mutex<VecDeque<conversation_transport::BeichenWorkbenchReload>>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum LlmWorkbenchChildModelSelectionPolicy {
    MainAgentChoice,
    ControllerPreferredOrder,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) enum LlmWorkbenchDisplayLanguage {
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en")]
    En,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LlmWorkbenchRoleModelDefaultsPatch {
    #[serde(default)]
    pub chat: Option<String>,
    #[serde(default)]
    pub vision: Option<String>,
    #[serde(default)]
    pub embedding: Option<String>,
    #[serde(default)]
    pub rerank: Option<String>,
    #[serde(default)]
    pub image_generation: Option<String>,
    #[serde(default)]
    pub video_generation: Option<String>,
    #[serde(default)]
    pub speech_to_text: Option<String>,
    #[serde(default)]
    pub text_to_speech: Option<String>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LlmWorkbenchControlSettingsPatch {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable_setting"
    )]
    pub default_main_model_ref: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable_setting"
    )]
    pub default_approval_model_ref: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_setting"
    )]
    pub role_default_model_refs: Option<LlmWorkbenchRoleModelDefaultsPatch>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_setting"
    )]
    pub allowed_child_model_refs: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_setting"
    )]
    pub child_model_selection_policy: Option<LlmWorkbenchChildModelSelectionPolicy>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_setting"
    )]
    pub default_reasoning_option_ref: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_setting"
    )]
    pub active_main_slots: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_setting"
    )]
    pub child_slots_per_main: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_setting"
    )]
    pub compression_target_tokens: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_setting"
    )]
    pub agent_name_display_locale: Option<LlmWorkbenchDisplayLanguage>,
}

fn deserialize_nullable_setting<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // Omission is a no-op; an explicit null clears the optional model binding.
    <Option<String> as serde::Deserialize>::deserialize(deserializer).map(Some)
}

fn deserialize_present_setting<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LlmWorkbenchControlSnapshotPayload {}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LlmWorkbenchControlApplyPayload {
    pub expected_settings_revision: u64,
    pub patch: LlmWorkbenchControlSettingsPatch,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "mutation_kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum LlmWorkbenchProviderMutation {
    PutChannel {
        channel: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential_action: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_credential_generation: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential_value: Option<String>,
    },
    SetEnabled {
        channel_id: String,
        enabled: bool,
    },
    RemoveChannel {
        channel_id: String,
    },
    SetCredential {
        channel_id: String,
        expected_credential_generation: u64,
        credential_value: String,
    },
    ClearCredential {
        channel_id: String,
        expected_credential_generation: u64,
    },
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LlmWorkbenchProviderApplyPayload {
    pub expected_revision: u64,
    pub mutation: LlmWorkbenchProviderMutation,
    #[serde(default)]
    pub caller_idempotency_key: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LlmWorkbenchProviderTestPayload {
    pub channel_id: String,
    pub model_id: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "mutation_kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum LlmWorkbenchWebManagementMutation {
    ReplacePolicy {
        backend: LlmWorkbenchWebBackend,
        default_limit: u64,
        default_region: String,
        default_safesearch: LlmWorkbenchWebSafeSearch,
        default_time_range: Option<LlmWorkbenchWebTimeRange>,
        request_timeout_seconds: f64,
    },
    SetCredential {
        expected_credential_generation: u64,
        credential_value: String,
    },
    ClearCredential {
        expected_credential_generation: u64,
    },
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LlmWorkbenchWebBackend {
    LocalNoApi,
    DeepseekApi,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LlmWorkbenchWebSafeSearch {
    Off,
    Moderate,
    Strict,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LlmWorkbenchWebTimeRange {
    Day,
    Week,
    Month,
    Year,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LlmWorkbenchWebManagementApplyPayload {
    pub expected_revision: u64,
    pub mutation: LlmWorkbenchWebManagementMutation,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LlmWorkbenchTaskListPayload {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifecycle_states: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terminal_dispositions: Vec<String>,
    #[serde(default = "default_workbench_task_list_limit")]
    pub limit: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

fn default_workbench_task_list_limit() -> u64 {
    50
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LlmWorkbenchTaskGetPayload {
    pub execution_ref: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LlmWorkbenchTaskTranscriptPayload {
    pub execution_ref: String,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default = "default_workbench_task_list_limit")]
    pub limit: u64,
}

struct ActiveJobExchangeGuard {
    registry: Arc<ActiveJobExchangeRegistry>,
    key: (String, String),
    cancellation: Arc<AtomicBool>,
}

struct ActiveRunExchangeGuard {
    registry: Arc<ActiveRunExchangeRegistry>,
    run_id: String,
    cancellation: Arc<AtomicBool>,
}

impl Drop for ActiveJobExchangeGuard {
    fn drop(&mut self) {
        let Ok(mut registry) = self.registry.lock() else {
            return;
        };
        let Some(tokens) = registry.get_mut(&self.key) else {
            return;
        };
        tokens.retain(|token| !Arc::ptr_eq(token, &self.cancellation));
        if tokens.is_empty() {
            registry.remove(&self.key);
        }
    }
}

impl Drop for ActiveRunExchangeGuard {
    fn drop(&mut self) {
        let Ok(mut registry) = self.registry.lock() else {
            return;
        };
        let Some(tokens) = registry.get_mut(&self.run_id) else {
            return;
        };
        tokens.retain(|token| !Arc::ptr_eq(token, &self.cancellation));
        if tokens.is_empty() {
            registry.remove(&self.run_id);
        }
    }
}

fn interrupt_job_exchanges(registry: &ActiveJobExchangeRegistry, job_ref: &LlmToolboxJobRef) {
    let Ok(registry) = registry.lock() else {
        return;
    };
    if let Some(tokens) = registry.get(&(job_ref.job_id.clone(), job_ref.step_id.clone())) {
        for token in tokens {
            token.store(true, Ordering::Release);
        }
    }
}

fn interrupt_all_job_exchanges(registry: &ActiveJobExchangeRegistry) {
    let Ok(registry) = registry.lock() else {
        return;
    };
    for token in registry.values().flatten() {
        token.store(true, Ordering::Release);
    }
}

fn interrupt_run_exchanges(registry: &ActiveRunExchangeRegistry, run_id: &str) {
    let Ok(registry) = registry.lock() else {
        return;
    };
    if let Some(tokens) = registry.get(run_id) {
        for token in tokens {
            token.store(true, Ordering::Release);
        }
    }
}

fn interrupt_all_run_exchanges(registry: &ActiveRunExchangeRegistry) {
    let Ok(registry) = registry.lock() else {
        return;
    };
    for token in registry.values().flatten() {
        token.store(true, Ordering::Release);
    }
}

fn workbench_exit_json(exit: &ExitObservation) -> serde_json::Value {
    serde_json::json!({
        "cause": format!("{:?}", exit.cause),
        "exit_code": exit.exit_code,
        "diagnostic_code": exit.diagnostic_code,
        "observed_at_unix_ms": exit.observed_at_ms,
    })
}

fn workbench_process_diagnostic_json(diag: &ManagedSidecarProcessDiagnostic) -> serde_json::Value {
    serde_json::json!({
        "exit_code": diag.exit_code,
        "stderr_total_bytes": diag.stderr_total_bytes,
        "stderr_truncated": diag.stderr_truncated,
        "stderr_tail": diag.stderr_tail,
        "stderr_kind": diag.stderr_kind,
        "error_code": diag.error_code,
        "stage": diag.stage,
        "exception_type": diag.exception_type,
        "frame_owner": diag.frame_owner,
        "frame_function": diag.frame_function,
        "frame_line": diag.frame_line,
        "errno": diag.errno,
        "winerror": diag.winerror,
        "sqlite_errorcode": diag.sqlite_errorcode,
        "sqlite_errorname": diag.sqlite_errorname,
        "start_component": diag.start_component,
    })
}

fn workbench_recovery_envelope_json(
    diagnostic: &ManagedSidecarRecoveryEnvelopeDiagnostic,
) -> serde_json::Value {
    serde_json::json!({
        "schema": "workbench.recovery-envelope-check.v1",
        "stage": diagnostic.stage,
        "reason": diagnostic.reason,
        "live_execution_count": diagnostic.live_execution_count,
        "execution_ordinal": diagnostic.execution_ordinal,
        "open_prepared_step_count": diagnostic.open_prepared_step_count,
        "envelope_parse_valid": diagnostic.envelope_parse_valid,
        "envelope_type_valid": diagnostic.envelope_type_valid,
        "execution_id_matches": diagnostic.execution_id_matches,
        "management_registry_sha256_matches": diagnostic.management_registry_sha256_matches,
        "descriptor_count": diagnostic.descriptor_count,
        "descriptor_match_count": diagnostic.descriptor_match_count,
        "descriptor_missing_count": diagnostic.descriptor_missing_count,
        "descriptor_mismatch_count": diagnostic.descriptor_mismatch_count,
        "current_catalog_descriptor_count": diagnostic.current_catalog_descriptor_count,
        "health_only_mismatch_count": diagnostic.health_only_mismatch_count,
        "health_checked_at_only_mismatch_count": diagnostic.health_checked_at_only_mismatch_count,
        "descriptor_non_health_mismatch_count": diagnostic.descriptor_non_health_mismatch_count,
        "registry_hash_only_unattributed": diagnostic.registry_hash_only_unattributed,
        "failing_execution_alias": diagnostic.failing_execution_alias,
        "durable_registry_sha256_prefix": diagnostic.durable_registry_sha256_prefix,
        "current_registry_sha256_prefix": diagnostic.current_registry_sha256_prefix,
    })
}

fn workbench_failure_observation_json(
    observation: &ManagedSidecarFailureObservation,
) -> serde_json::Value {
    let diagnostic = observation.process_diagnostic.as_ref();
    serde_json::json!({
        "worker_generation": observation.worker_generation,
        "cause": format!("{:?}", observation.cause),
        "exit_code": observation.exit_code,
        "diagnostic_code": observation.diagnostic_code,
        "observed_at_unix_ms": observation.observed_at_unix_ms,
        "process_diagnostic": diagnostic.map(|diag| serde_json::json!({
            "exit_code": diag.exit_code,
            "stderr_kind": diag.stderr_kind,
            "error_code": diag.error_code,
            "stage": diag.stage,
            "exception_type": diag.exception_type,
            "frame_owner": diag.frame_owner,
            "frame_function": diag.frame_function,
            "frame_line": diag.frame_line,
            "errno": diag.errno,
            "winerror": diag.winerror,
            "sqlite_errorcode": diag.sqlite_errorcode,
            "sqlite_errorname": diag.sqlite_errorname,
            "start_component": diag.start_component,
        })),
        "recovery_envelope": observation.recovery_envelope.as_ref().map(
            workbench_recovery_envelope_json
        ),
    })
}

impl DesktopLlmWorkbenchState {
    pub fn new(data_root: DataRootLayout) -> Self {
        let runtime_override =
            std::env::var_os("YICHEN_LLM_WORKBENCH_RUNTIME_ROOT").map(PathBuf::from);
        Self::with_runtime_override(data_root, runtime_override)
    }

    fn with_runtime_override(data_root: DataRootLayout, runtime_override: Option<PathBuf>) -> Self {
        let diagnostic_capture = WorkbenchDiagnosticCapture::from_environment(&data_root);
        Self {
            data_root,
            runtime_override,
            inner: Arc::new(WorkbenchPriorityMutex::new(LlmWorkbenchDesktopInner {
                active: None,
                diagnostic_code: None,
                last_exit_records: VecDeque::new(),
            })),
            shutting_down: AtomicBool::new(false),
            request_sequence: Arc::new(AtomicU64::new(1)),
            diagnostic_capture,
            active_job_exchanges: Arc::new(Mutex::new(BTreeMap::new())),
            active_run_exchanges: Arc::new(Mutex::new(BTreeMap::new())),
            browser_service_app: Arc::new(Mutex::new(None)),
            readiness_edges: Mutex::new(readiness_edges::ReadinessEdges::default()),
            channel_state: OnceLock::new(),
            background_host_wakeup: OnceLock::new(),
            furnace_session: Mutex::new(None),
            browser_service_attempts: Arc::new(Mutex::new(BTreeMap::new())),
            beichen_target_attempts: Arc::new(Mutex::new(BTreeMap::new())),
            beichen_reloads: Mutex::new(VecDeque::new()),
        }
    }

    pub(crate) fn attach_background_host_wakeup(&self, sender: std::sync::mpsc::SyncSender<()>) {
        self.background_host_wakeup.set(sender).expect("workbench background wakeup attached once");
    }

    /// Installs the one Desktop-owned BrowserService route used by the managed
    /// Workbench sidecar. It carries only a process-local AppHandle; model JSON
    /// never receives identity, profile, or host authority.
    pub(crate) fn attach_browser_service(&self, app: AppHandle) -> Result<(), &'static str> {
        let mut slot = self
            .browser_service_app
            .lock()
            .map_err(|_| "llm.workbench.browser_service_unavailable")?;
        *slot = Some(app);
        Ok(())
    }

    pub(crate) fn runtime_bridge(&self) -> DesktopLlmWorkbenchRuntimeBridge {
        DesktopLlmWorkbenchRuntimeBridge {
            inner: Arc::clone(&self.inner),
            browser_service_app: Arc::clone(&self.browser_service_app),
            request_sequence: Arc::clone(&self.request_sequence),
            diagnostic_capture: self.diagnostic_capture.clone(),
            active_job_exchanges: Arc::clone(&self.active_job_exchanges),
            active_run_exchanges: Arc::clone(&self.active_run_exchanges),
        }
    }

    pub(crate) fn attach_channel_state(
        &self,
        coordinator: Arc<crate::channel_state::ChannelStateCoordinator>,
    ) -> Result<(), &'static str> {
        self.channel_state.set(coordinator).map_err(|_| "channels.host_state_unavailable")
    }

    fn bind_channel_recipient(&self, active: &ActiveLlmWorkbench) -> Result<(), &'static str> {
        if let Some(coordinator) = self.channel_state.get()
            && let Some(port) = active.manager.channel_state_port()
        {
            // Registration only queues the current state. It never waits on
            // the pipe while the ordinary Workbench manager is borrowed.
            coordinator.bind_workbench(&active.person_id, port)?;
        }
        Ok(())
    }

    pub(crate) fn task_activity(
        &self,
        trace: TraceContext,
    ) -> (Option<bool>, WorkbenchActivityResult) {
        let mut inner = match self.inner.try_observe_lock() {
            Ok(inner) => inner,
            Err(TryLockError::WouldBlock) => return (None, Err("system_activity.workbench_busy")),
            Err(TryLockError::Poisoned(_)) => {
                return (None, Err("system_activity.workbench_unavailable"));
            }
        };
        let Some(active) = inner.active.as_mut() else {
            return (
                Some(false),
                Ok((
                    yichen_contracts::WorkbenchTaskActivityCounts::default(),
                    false,
                )),
            );
        };
        let snapshot = active.manager.snapshot();
        if snapshot.operating_system_pid.is_none() {
            return (
                Some(false),
                Ok((
                    yichen_contracts::WorkbenchTaskActivityCounts::default(),
                    false,
                )),
            );
        }
        if snapshot.phase != ProcessPhase::Running {
            return (Some(false), Err("system_activity.workbench_not_ready"));
        }
        let response = active
            .manager
            .observe_readonly_request(
                format!(
                    "llm-workbench-activity-{}",
                    self.request_sequence.fetch_add(1, Ordering::Relaxed)
                ),
                "llm.observation.task.list".to_owned(),
                trace.clone(),
                serde_json::json!({
                    "schema_version": "2.0",
                    "operation": "llm.observation.task.list",
                    "lifecycle_states": ["queued", "active", "waiting_for_beichen", "cancelling", "finalizing"],
                    "limit": 200,
                }),
                Duration::from_millis(150),
                || self.inner.business_pending(),
            );
        // NoChat has settings/OCR but no task host. Only a fresh health proof
        // can distinguish that legal state from a failed task observation.
        if matches!(&response, Err(error) if error.kind() == ManagedSidecarErrorKind::RequestFailed)
            && active.manager.snapshot().phase == ProcessPhase::Running
        {
            let health = active.manager.observe_readonly_request(
                format!(
                    "llm-workbench-activity-health-{}",
                    self.request_sequence.fetch_add(1, Ordering::Relaxed)
                ),
                "system.health".to_owned(),
                trace,
                serde_json::json!({}),
                Duration::from_millis(150),
                || self.inner.business_pending(),
            );
            if health.is_ok_and(unconfigured_workbench_is_idle) {
                return (
                    Some(true),
                    Ok((
                        yichen_contracts::WorkbenchTaskActivityCounts::default(),
                        false,
                    )),
                );
            }
        }
        let result = response
            .map_err(|error| match error.kind() {
                ManagedSidecarErrorKind::RequestCancelled => "system_activity.workbench_busy",
                ManagedSidecarErrorKind::ProtocolTimedOut => "system_activity.workbench_timeout",
                ManagedSidecarErrorKind::ProtocolDisconnected
                | ManagedSidecarErrorKind::NotRunning => "system_activity.workbench_disconnected",
                ManagedSidecarErrorKind::RuntimeNotReady => "system_activity.workbench_not_ready",
                ManagedSidecarErrorKind::RequestFailed => {
                    "system_activity.workbench_request_failed"
                }
                _ => "system_activity.workbench_protocol_failed",
            })
            .and_then(task_activity_counts);
        (Some(true), result)
    }

    #[cfg(test)]
    pub fn activate_person(&self, person_id: &str) -> Result<(), &'static str> {
        self.activate_person_for_startup(person_id)?.retry_error.map_or(Ok(()), Err)
    }

    pub(crate) fn activate_person_for_startup(
        &self,
        person_id: &str,
    ) -> Result<WorkbenchStartupActivation, &'static str> {
        if !valid_person_id(person_id) {
            return Err("llm.workbench.person_id_invalid");
        }
        if self.channel_state.get().is_none() {
            return Err("llm.workbench.channels.unavailable");
        }
        let mut mutex_capture = WorkbenchMutexCapture::new(
            &self.diagnostic_capture,
            self.request_sequence.fetch_add(1, Ordering::Relaxed),
            "runtime_activation",
            true,
        );
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "llm.workbench.state_unavailable")?;
        mutex_capture.acquired();
        if inner
            .active
            .as_ref()
            .is_some_and(|active| active.person_id == person_id)
        {
            let (result, activation, process_changed) = {
                let active = inner
                    .active
                    .as_mut()
                    .ok_or("llm.workbench.state_unavailable")?;
                let previous_pid = active.manager.snapshot().operating_system_pid;
                active
                    .manager
                    .set_diagnostic_caller_sequence(mutex_capture.request_sequence);
                let start_result = active
                    .manager
                    .start()
                    .map(|_| ())
                    .map_err(|error| map_error(&error));
                let current_pid = active.manager.snapshot().operating_system_pid;
                let process_changed = previous_pid != current_pid;
                let result = start_result.and_then(|_| self.bind_worker_services(active));
                let activation = WorkbenchStartupActivation::from_attempt(
                    &active.manager_instance_ref, active.manager.snapshot(), result,
                );
                (result, activation, process_changed)
            };
            inner.diagnostic_code = result.as_ref().err().copied();
            self.publish_readiness(inner.active.as_ref());
            drop(inner);
            drop(mutex_capture);
            if process_changed {
                interrupt_all_job_exchanges(&self.active_job_exchanges);
                interrupt_all_run_exchanges(&self.active_run_exchanges);
                self.release_browser_service_owners();
            }
            return activation;
        }
        interrupt_all_job_exchanges(&self.active_job_exchanges);
        interrupt_all_run_exchanges(&self.active_run_exchanges);
        self.release_browser_service_owners();
        if let Some(previous) = inner.active.as_mut() {
            conversation_transport::close_schedule_authority(previous);
            let stop = previous.manager.stop(StopReason::UserRequest);
            if let Err(error) = stop {
                let code = map_error(&error);
                inner.diagnostic_code = Some(code);
                return Err(code);
            }
            if previous.manager.snapshot().phase != ProcessPhase::Stopped {
                inner.diagnostic_code = Some("llm.workbench.shutdown_failed");
                return Err("llm.workbench.shutdown_failed");
            }
        }
        inner.active.take();

        let runtime = self.runtime_root();
        let data = self
            .data_root
            .directory(DataDirectory::LlmWorkbenchSidecar)
            .join(person_id);
        let profile = ManagedSidecarProfile::new(
            LLM_WORKBENCH_PROCESS_ID,
            LLM_WORKBENCH_SESSION_TOKEN_ENVIRONMENT,
            LLM_WORKBENCH_RUNTIME_PROTOCOL,
            "llm.workbench",
        )
        .and_then(|profile| profile.with_legacy_startup_retry_limit(3))
        // OCR's existing 120-second probe keeps its own budget; allow another
        // 60 seconds for credential preparation without extending hello/health.
        .and_then(|profile| profile.with_staged_runtime_startup(MANAGED_SIDECAR_REQUEST_TIMEOUT))
        .map_err(|error| map_error(&error))?;
        let ocr_runtime_root = self.data_root.program_root().join("runtime/ocr-runtime");
        if !ocr_runtime_root.is_dir() {
            return Err("llm.workbench.ocr_runtime_unavailable");
        }
        let config = ManagedSidecarConfig::new(
            profile,
            runtime.join("llm-workbench-sidecar.exe"),
            runtime.join("_internal"),
            data,
        )
        .and_then(|config| config.with_startup_option("--ocr-runtime-root", &ocr_runtime_root))
        .map_err(|error| map_error(&error))?;
        let channels = crate::channel_catalog::paths(&self.data_root, person_id)?;
        let config = config.with_channel_state_control()
            .with_startup_option("--channel-config-root", &channels.models)
            .and_then(|config| config.with_startup_option("--search-channel-config", &channels.search))
            .and_then(|config| config.with_startup_option("--channel-permit-root", &channels.permits))
            .map_err(|error| map_error(&error))?;
        let config = if cfg!(windows) {
            config.with_workbench_sequence_gate().and_then(ManagedSidecarConfig::with_furnace_control)
                .map_err(|error| map_error(&error))?
        } else {
            config
        };
        let mut manager = ManagedSidecarManager::new(config).map_err(|error| map_error(&error))?;
        if let Some(wakeup) = self.background_host_wakeup.get() {
            manager.set_background_host_request_wakeup(wakeup.clone());
        }
        let diagnostic_capture = self.diagnostic_capture.clone();
        if diagnostic_capture.active.is_some() {
            manager.set_diagnostic_observer(move |event| diagnostic_capture.record(event));
        }
        manager.set_diagnostic_caller_sequence(mutex_capture.request_sequence);
        let manager_instance_ref = crate::ipc::random_hex(16)?;
        let start = manager
            .start()
            .map(|_| ())
            .map_err(|error| map_error(&error));
        let mut active = ActiveLlmWorkbench {
            person_id: person_id.to_owned(),
            manager_instance_ref,
            manager,
            fixed_routes: FixedRouteBinding::default(),
            private_tool_routes: BTreeMap::new(),
            schedule_poll: None,
            beichen_control: None,
            schedule_effect_route: None,
        };
        let start = start.and_then(|_| self.bind_worker_services(&mut active));
        let activation = WorkbenchStartupActivation::from_attempt(
            &active.manager_instance_ref, active.manager.snapshot(), start,
        );
        inner.diagnostic_code = start.as_ref().err().copied();
        inner.active = Some(active);
        self.publish_readiness(inner.active.as_ref());
        activation
    }

    fn bind_worker_services(&self, active: &mut ActiveLlmWorkbench) -> Result<(), &'static str> {
        let person_id = active.person_id.clone();
        self.register_furnace_route(active, &person_id)?;
        self.bind_channel_recipient(active)?;
        let generation = active.manager.worker_generation();
        let phase = active.manager.snapshot().phase;
        active.fixed_routes.bind(generation, phase, || {
            let mut routes = FixedHostRoutes { manager: &mut active.manager, added: Vec::new() };
            self.register_fixed_host_routes(&mut routes, &person_id, &active.manager_instance_ref)?;
            routes.commit();
            Ok(())
        })
    }

    fn register_fixed_host_routes(
        &self, routes: &mut FixedHostRoutes<'_>, person_id: &str, manager_ref: &str,
    ) -> Result<(), &'static str> {
        let witness = routes.manager.worker_generation_witness();
        if !witness.is_current() { return Err("llm.workbench.not_ready"); }
        let handler = self.browser_service_handler_for(
            person_id, Some(witness.clone()), false,
        )?;
        routes.ordinary(
                BROWSER_SERVICE_HOST_ROUTE,
                move |request| handler(request),
            )
            .map_err(|_| "llm.workbench.browser_service_unavailable")?;
        let scoped_handler = self.browser_service_handler_for(
            person_id, Some(witness), true,
        )?;
        routes.conversation(
            CONVERSATION_BROWSER_HOST_ROUTE, move |request| scoped_handler(request),
        ).map_err(|_| "llm.workbench.browser_service_unavailable")?;
        self.register_workbench_sequence_route(routes, person_id, manager_ref)?;
        let input_handler = self.beichen_input_handler(person_id)?;
        routes.ordinary(
                BEICHEN_INPUT_HOST_ROUTE,
                move |request| input_handler(request),
            )
            .map_err(|_| "llm.workbench.beichen_input_unavailable")?;
        let component_input_handler = self.component_input_handler(person_id)?;
        routes.ordinary(
                COMPONENT_INPUT_HOST_ROUTE,
                move |request| component_input_handler(request),
            )
            .map_err(|_| "llm.workbench.component_input_unavailable")?;
        self.register_conversation_route(routes, person_id)
    }

    fn register_furnace_route(&self, active: &mut ActiveLlmWorkbench, person_id: &str) -> Result<(), &'static str> {
        let Some(gate) = active.manager.furnace_port() else { return Ok(()); };
        if self.furnace_session.lock().map_err(|_| "llm.workbench.channels.unavailable")?
            .as_ref().is_some_and(|session| session.matches(&gate))
        {
            return Ok(());
        }
        let app = self.browser_service_app.lock().map_err(|_| "llm.workbench.channels.unavailable")?
            .clone().ok_or("llm.workbench.channels.unavailable")?;
        let session = Arc::new(furnace_transport::WorkbenchFurnaceSession::new(person_id.to_owned(),
            active.manager.worker_generation_witness(), gate));
        let callback = Arc::clone(&session);
        active.manager.register_furnace_host_request_handler(move |request| callback.workbench_callback(&app, request))
            .map_err(|error| map_error(&error))?;
        *self.furnace_session.lock().map_err(|_| "llm.workbench.channels.unavailable")? = Some(session);
        Ok(())
    }

    fn browser_service_handler(
        &self,
        person_id: &str,
        witness: ManagedSidecarRuntimeWitness,
    ) -> Result<LlmWorkbenchBackgroundHostRequestHandler, &'static str> {
        self.browser_service_handler_for(person_id, Some(witness), false)
    }

    fn browser_service_handler_for(
        &self,
        person_id: &str,
        witness: Option<ManagedSidecarRuntimeWitness>,
        scoped: bool,
    ) -> Result<LlmWorkbenchBackgroundHostRequestHandler, &'static str> {
        let app = self
            .browser_service_app
            .lock()
            .map_err(|_| "llm.workbench.browser_service_unavailable")?
            .clone()
            .ok_or("llm.workbench.browser_service_unavailable")?;
        let person_id = person_id.to_owned();
        let attempts = Arc::clone(&self.browser_service_attempts);
        let target_attempts = Arc::clone(&self.beichen_target_attempts);
        Ok(Arc::new(move |request| {
            dispatch_browser_service_host_request(
                &app,
                &person_id,
                &attempts,
                &target_attempts,
                request,
                witness.as_ref(),
                scoped,
            )
        }))
    }

    fn beichen_input_handler(
        &self,
        person_id: &str,
    ) -> Result<LlmWorkbenchBackgroundHostRequestHandler, &'static str> {
        let app = self
            .browser_service_app
            .lock()
            .map_err(|_| "llm.workbench.beichen_input_unavailable")?
            .clone()
            .ok_or("llm.workbench.beichen_input_unavailable")?;
        let person_id = person_id.to_owned();
        Ok(Arc::new(move |request| {
            dispatch_beichen_input_host_request(&app, &person_id, request)
        }))
    }

    fn component_input_handler(
        &self,
        person_id: &str,
    ) -> Result<LlmWorkbenchBackgroundHostRequestHandler, &'static str> {
        let app = self
            .browser_service_app
            .lock()
            .map_err(|_| "llm.workbench.component_input_unavailable")?
            .clone()
            .ok_or("llm.workbench.component_input_unavailable")?;
        let person_id = person_id.to_owned();
        Ok(Arc::new(move |request| {
            dispatch_component_input_host_request(&app, &person_id, request)
        }))
    }

    fn release_browser_service_owners(&self) {
        if let Ok(mut attempts) = self.beichen_target_attempts.lock() {
            attempts.clear();
        }
        let owners = {
            let Ok(mut attempts) = self.browser_service_attempts.lock() else {
                return;
            };
            let mut owners = BTreeMap::new();
            for record in attempts.values().filter(|record| record.conversation_scope.is_none()) {
                owners.insert(record.owner.subject_ref.clone(), record.owner.clone());
            }
            attempts.clear();
            owners.into_values().collect::<Vec<_>>()
        };
        let Some(app) = self
            .browser_service_app
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
        else {
            return;
        };
        let identity = app.state::<crate::auth::DesktopIdentityState>();
        let mode = app.state::<crate::mode::DesktopModeState>();
        let host = app.state::<crate::browser_service::BrowserServiceHost>();
        for owner in owners {
            let Ok(caller) = crate::browser_service::BrowserServiceAuthenticatedCaller::from_local_adapter(
                owner,
            ) else { continue; };
            let _ = tauri::async_runtime::block_on(
                host.release_standard_tool_owner(&app, &identity, &mode, caller),
            );
        }
    }

    pub(crate) fn forget_conversation_browser_receipts(
        &self,
        scope: &crate::browser_service::ConversationBrowserScope,
    ) -> Result<(), &'static str> {
        self.browser_service_attempts.lock()
            .map_err(|_| "llm.workbench.browser_service_unavailable")?
            .retain(|_, record| record.conversation_scope.as_ref() != Some(scope));
        Ok(())
    }

    /// Verifies the authenticated runtime owner without starting, restarting,
    /// or interrupting the Workbench process.
    pub(crate) fn ensure_person_active(&self, person_id: &str) -> Result<(), &'static str> {
        if !valid_person_id(person_id) {
            return Err("llm.workbench.person_id_invalid");
        }
        let inner = self
            .inner
            .lock()
            .map_err(|_| "llm.workbench.state_unavailable")?;
        let active = inner
            .active
            .as_ref()
            .ok_or("llm.workbench.runtime_unavailable")?;
        if active.person_id != person_id {
            return Err("llm.workbench.identity_changed");
        }
        if active.manager.snapshot().phase == ProcessPhase::Starting {
            return Err("llm.workbench.not_ready");
        }
        if active.manager.snapshot().phase != ProcessPhase::Running {
            return Err("llm.workbench.runtime_unavailable");
        }
        active.fixed_routes.outcome(active.manager.worker_generation()).unwrap_or(Err("llm.workbench.not_ready"))
    }

    pub fn deactivate(&self, reason: StopReason) -> Result<(), &'static str> {
        interrupt_all_job_exchanges(&self.active_job_exchanges);
        interrupt_all_run_exchanges(&self.active_run_exchanges);
        self.release_browser_service_owners();
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "llm.workbench.state_unavailable")?;
        let Some(active) = inner.active.as_mut() else {
            return Ok(());
        };
        conversation_transport::close_schedule_authority(active);
        if let Err(error) = active.manager.stop(reason) {
            let code = map_error(&error);
            inner.diagnostic_code = Some(code);
            self.publish_readiness(inner.active.as_ref());
            return Err(code);
        }
        if active.manager.snapshot().phase != ProcessPhase::Stopped {
            inner.diagnostic_code = Some("llm.workbench.shutdown_failed");
            return Err("llm.workbench.shutdown_failed");
        }
        inner.active.take();
        inner.diagnostic_code = None;
        self.publish_readiness(None);
        Ok(())
    }

    // Only the existing managed owner publishes edges. Running is the same
    // post-health gate used by component task dispatch, not Beichen readiness.
    fn publish_readiness(&self, active: Option<&ActiveLlmWorkbench>) {
        let Ok(app) = self.browser_service_app.lock() else {
            return;
        };
        let Some(app) = app.as_ref() else {
            return;
        };
        let Ok(mut edges) = self.readiness_edges.lock() else {
            return;
        };
        let observed = active.map(|active| {
            let snapshot = active.manager.snapshot();
            readiness_edges::ManagedReadiness {
                person_id: active.person_id.clone(),
                manager_instance_ref: active.manager_instance_ref.clone(),
                process_id: snapshot.operating_system_pid,
                available: snapshot.phase == ProcessPhase::Running && active.fixed_routes_ready()
                    && !self.shutting_down.load(Ordering::Acquire),
            }
        });
        if let Some(edge) = edges.observe(observed) {
            let _ = app.emit(
                "llm-workbench:readiness-changed",
                serde_json::json!({
                    "schema_version": 1, "person_id": edge.state.person_id,
                    "manager_instance_ref": edge.state.manager_instance_ref,
                    "revision": edge.revision, "generation": edge.generation,
                    "available": edge.state.available,
                }),
            );
        }
    }

    /// A nonblocking projection of managed readiness, never a startup or RPC probe.
    pub(crate) fn readiness(&self, person_id: &str) -> Option<LlmWorkbenchReadiness> {
        let inner = self.inner.try_lock().ok()?;
        let Some(active) = inner.active.as_ref() else {
            return Some(LlmWorkbenchReadiness::from_phase(
                person_id,
                "",
                ProcessPhase::Stopped,
            ));
        };
        let mut readiness = LlmWorkbenchReadiness::from_phase(
            &active.person_id,
            &active.manager_instance_ref,
            active.manager.snapshot().phase,
        );
        readiness.available &= active.fixed_routes_ready();
        Some(readiness)
    }

    /// Reads only the existing owner and its last validated health; never starts or probes it.
    pub(crate) fn published_startup_observation(
        &self,
        person_id: &str,
        manager_instance_ref: &str,
    ) -> Option<WorkbenchStartupObservation> {
        let inner = self.inner.try_lock().ok()?;
        let Some(active) = inner.active.as_ref().filter(|active| {
            active.person_id == person_id && active.manager_instance_ref == manager_instance_ref
        }) else {
            return Some(WorkbenchStartupObservation::Stopped);
        };
        if self.is_shutting_down() {
            return Some(WorkbenchStartupObservation::Stopped);
        }
        WorkbenchStartupObservation::from_manager(
            &active.manager,
            active.fixed_routes.outcome(active.manager.worker_generation()),
            inner.diagnostic_code,
        )
    }

    pub fn maintain(&self) -> Result<(), &'static str> {
        let mut mutex_capture = WorkbenchMutexCapture::new(
            &self.diagnostic_capture,
            self.request_sequence.fetch_add(1, Ordering::Relaxed),
            "runtime_maintenance",
            true,
        );
        let mut inner = match self.inner.try_lock() {
            Ok(inner) => inner,
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(TryLockError::Poisoned(_)) => {
                return Err("llm.workbench.state_unavailable");
            }
        };
        mutex_capture.acquired();
        let Some(active) = inner.active.as_mut() else {
            return Ok(());
        };
        active
            .manager
            .set_diagnostic_caller_sequence(mutex_capture.request_sequence);
        let maintained = active.manager.maintain().map_err(|error| map_error(&error));
        let binding = self.bind_worker_services(active);
        let drain = maintained.and_then(|_| {
            active.manager.drain_background_host_requests().map(|_| ()).map_err(|error| map_error(&error))
        });
        let result = drain.and(binding);
        let snapshot = active.manager.snapshot();
        let exit_record = snapshot.last_exit.as_ref().map(|exit| {
            let mut record = workbench_exit_json(exit);
            if let Some(diag) = active.manager.last_process_diagnostic() {
                record["process_diagnostic"] = workbench_process_diagnostic_json(diag);
            }
            record
        });
        inner.diagnostic_code = result.as_ref().err().copied();
        if let Some(record) = exit_record {
            let duplicate = inner
                .last_exit_records
                .front()
                .and_then(|existing| existing.get("observed_at_unix_ms"))
                .zip(record.get("observed_at_unix_ms"))
                .is_some_and(|(left, right)| left == right);
            if !duplicate {
                inner.last_exit_records.push_front(record);
                while inner.last_exit_records.len() > MAX_RETAINED_WORKBENCH_EXIT_RECORDS {
                    inner.last_exit_records.pop_back();
                }
            }
        }
        self.publish_readiness(inner.active.as_ref());
        result
    }

    /// A notification is only a reason to drain the existing owner-bound routes.
    /// Never wait behind an interactive request or run the full maintenance cycle.
    pub(crate) fn drain_notified_background_requests(&self, person_id: &str) -> bool {
        let mut inner = match self.inner.try_observe_lock() {
            Ok(inner) => inner,
            Err(TryLockError::WouldBlock) => return false,
            Err(TryLockError::Poisoned(_)) => return true,
        };
        if let Some(active) = inner.active.as_mut().filter(|active| active.person_id == person_id) {
            if !self.is_shutting_down() && active.manager.snapshot().phase == ProcessPhase::Running
                && active.fixed_routes.outcome(active.manager.worker_generation()).is_some() {
                // On failure, normal maintenance owns process diagnostics and recovery.
                let _ = active.manager.drain_background_host_requests();
            }
        }
        true
    }

    /// Read-only sidecar process diagnostics for one active person.
    ///
    /// Exposed through the agent bridge so a managed restart is explainable:
    /// it carries the previous process exit cause/code and the captured stderr
    /// tail (including a Python traceback when one was printed).
    pub fn process_diagnostics(&self, person_id: &str) -> Result<serde_json::Value, &'static str> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "llm.workbench.state_unavailable")?;
        let Some(active) = inner.active.as_ref() else {
            return Ok(serde_json::json!({ "active": false }));
        };
        if active.person_id != person_id {
            return Err("llm.workbench.identity_changed");
        }
        let snapshot = active.manager.snapshot();
        let diagnostic = active.manager.last_process_diagnostic();
        let managed_failure_history = active
            .manager
            .failure_history()
            .iter()
            .map(workbench_failure_observation_json)
            .collect::<Vec<_>>();
        Ok(serde_json::json!({
            "active": true,
            "person_id": person_id,
            "pid": snapshot.operating_system_pid,
            "phase": format!("{:?}", snapshot.phase),
            "health": format!("{:?}", snapshot.health),
            "desired": format!("{:?}", snapshot.desired),
            "restart_attempts_in_window": snapshot.restart_attempts_in_window,
            "next_restart_at_unix_ms": snapshot.next_restart_at_ms,
            "last_exit": snapshot.last_exit.as_ref().map(workbench_exit_json),
            "process_diagnostic": diagnostic.map(workbench_process_diagnostic_json),
            "last_exit_process_diagnostic": inner.last_exit_records.front(),
            "crash_history": inner.last_exit_records.iter().cloned().collect::<Vec<_>>(),
            "managed_failure_history": managed_failure_history,
        }))
    }

    /// Reads opt-in test diagnostics without taking the Workbench business
    /// mutex. The authenticated bridge owns caller authorization; this surface
    /// contains process/request phase metadata only.
    pub fn independent_process_diagnostics(&self) -> serde_json::Value {
        self.diagnostic_capture.snapshot()
    }

    pub(crate) fn control_snapshot(
        &self,
        person_id: &str,
        trace: TraceContext,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request(
            person_id,
            "llm.control.snapshot",
            trace,
            serde_json::json!({
                "schema_version": "2.0",
                "operation": "llm.control.snapshot",
            }),
        )
    }

    pub(crate) fn observe_control_snapshot(
        &self,
        person_id: &str,
        trace: TraceContext,
    ) -> Result<serde_json::Value, &'static str> {
        let mut inner = self.inner.try_observe_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "system_job_status.workbench_busy",
            TryLockError::Poisoned(_) => "llm.workbench.state_unavailable",
        })?;
        let active = inner
            .active
            .as_mut()
            .ok_or("llm.workbench.runtime_unavailable")?;
        if active.person_id != person_id {
            return Err("llm.workbench.identity_changed");
        }
        active
            .manager
            .observe_readonly_request(
                format!(
                    "llm-workbench-status-{}",
                    self.request_sequence.fetch_add(1, Ordering::Relaxed)
                ),
                "llm.control.snapshot".to_owned(),
                trace,
                serde_json::json!({"schema_version": "2.0", "operation": "llm.control.snapshot"}),
                Duration::from_millis(150),
                || self.inner.business_pending(),
            )
            .map_err(|error| match error.kind() {
                ManagedSidecarErrorKind::RequestCancelled => "system_job_status.workbench_busy",
                ManagedSidecarErrorKind::ProtocolTimedOut => "system_job_status.workbench_timeout",
                _ => map_error(&error),
            })
    }

    pub(crate) fn control_apply(
        &self,
        person_id: &str,
        trace: TraceContext,
        caller_idempotency_key: String,
        payload: LlmWorkbenchControlApplyPayload,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request(
            person_id,
            "llm.control.apply",
            trace,
            serde_json::json!({
                "schema_version": "2.0",
                "operation": "llm.control.apply",
                "caller_idempotency_key": caller_idempotency_key,
                "expected_settings_revision": payload.expected_settings_revision,
                "patch": payload.patch,
            }),
        )
    }

    pub(crate) fn control_task_cancel(
        &self,
        person_id: &str,
        trace: TraceContext,
        caller_idempotency_key: String,
        execution_ref: &str,
        reason: &str,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request(
            person_id,
            "llm.control.task.cancel",
            trace,
            serde_json::json!({
                "schema_version": "2.0",
                "operation": "llm.control.task.cancel",
                "caller_idempotency_key": caller_idempotency_key,
                "execution_ref": execution_ref,
                "reason": reason,
            }),
        )
    }

    pub(crate) fn diagnostics_capture(
        &self,
        person_id: &str,
        trace: TraceContext,
        window_ms: u32,
        profile_mode: &str,
        execution_ref: Option<&str>,
    ) -> Result<serde_json::Value, &'static str> {
        let maximum = if profile_mode == "first-party-stacks" {
            900_000
        } else {
            1_800_000
        };
        if !(1..=maximum).contains(&window_ms) {
            return Err("llm.workbench.timing_window_invalid");
        }
        if !matches!(profile_mode, "timing" | "first-party-stacks") {
            return Err("llm.workbench.timing_profile_invalid");
        }
        self.standard_request(
            person_id,
            "llm.observation.task.timing.capture",
            trace,
            serde_json::json!({
                "schema_version": "2.0",
                "operation": "llm.observation.task.timing.capture",
                "action": if execution_ref.is_some() { "arm-task" } else { "arm-next-task" },
                "window_ms": window_ms,
                "profile_mode": profile_mode,
                "execution_ref": execution_ref,
            }),
        )
    }

    pub(crate) fn task_timing_diagnostics(
        &self,
        person_id: &str,
        trace: TraceContext,
        execution_ref: &str,
    ) -> Result<serde_json::Value, &'static str> {
        self.task_diagnostics(
            person_id,
            trace,
            execution_ref,
            "llm.observation.task.timing.get",
        )
    }

    pub(crate) fn task_failure_diagnostics(
        &self,
        person_id: &str,
        trace: TraceContext,
        execution_ref: &str,
    ) -> Result<serde_json::Value, &'static str> {
        self.task_diagnostics(
            person_id,
            trace,
            execution_ref,
            "llm.observation.task.failures.get",
        )
    }

    fn task_diagnostics(
        &self,
        person_id: &str,
        trace: TraceContext,
        execution_ref: &str,
        operation: &str,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request(
            person_id,
            operation,
            trace,
            serde_json::json!({
                "schema_version": "2.0",
                "operation": operation,
                "view": "task-state",
                "execution_ref": execution_ref,
                "limit": 50,
            }),
        )
    }

    pub(crate) fn request_failure_diagnostics(
        &self,
        person_id: &str,
        trace: TraceContext,
        limit: u16,
    ) -> Result<serde_json::Value, &'static str> {
        if !(1..=8).contains(&limit) {
            return Err("llm.workbench.request_invalid");
        }
        self.standard_request(
            person_id,
            "llm.observation.request.failures",
            trace,
            serde_json::json!({
                "schema_version": "2.0",
                "operation": "llm.observation.request.failures",
                "limit": limit,
            }),
        )
    }

    pub(crate) fn provider_management_snapshot(
        &self,
        person_id: &str,
        trace: TraceContext,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request(
            person_id,
            "llm.management.providers.snapshot",
            trace,
            serde_json::json!({
                "schema_version": "2.0",
                "operation": "llm.management.providers.snapshot",
            }),
        )
    }

    pub(crate) fn channel_cache_status(&self, person_id: &str, trace: TraceContext) -> Result<serde_json::Value, &'static str> {
        let operation = "llm.management.channel_cache.status";
        self.standard_request(person_id, operation, trace, channel_cache_sidecar_payload(operation))
    }

    pub(crate) fn channel_cache_refresh(&self, person_id: &str, trace: TraceContext) -> Result<serde_json::Value, &'static str> {
        let operation = "llm.management.channel_cache.refresh";
        self.standard_request(person_id, operation, trace, channel_cache_sidecar_payload(operation))
    }

    pub(crate) fn child_model_notes(
        &self,
        person_id: &str,
        operation: &str,
        trace: TraceContext,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request(person_id, operation, trace, payload)
    }

    pub(crate) fn managed_catalog_snapshot(
        &self,
        person_id: &str,
        trace: TraceContext,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request(
            person_id,
            "llm.management.catalog.snapshot",
            trace,
            serde_json::json!({
                "schema_version": "2.0",
                "operation": "llm.management.catalog.snapshot",
            }),
        )
    }

    pub(crate) fn web_management_snapshot(
        &self,
        person_id: &str,
        trace: TraceContext,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request(
            person_id,
            "llm.management.web.snapshot",
            trace,
            serde_json::json!({
                "schema_version": "1.0",
                "operation": "llm.management.web.snapshot",
            }),
        )
    }

    pub(crate) fn ocr_settings_snapshot(
        &self,
        person_id: &str,
        trace: TraceContext,
    ) -> Result<LlmWorkbenchOcrSettingsSnapshot, &'static str> {
        let value = self.standard_request(
            person_id,
            LLM_WORKBENCH_OCR_SETTINGS_GET_OPERATION,
            trace,
            serde_json::json!({}),
        )?;
        let snapshot: LlmWorkbenchOcrSettingsSnapshot =
            serde_json::from_value(value).map_err(|_| "llm.workbench.response_invalid")?;
        snapshot
            .validate()
            .map_err(|_| "llm.workbench.response_invalid")?;
        Ok(snapshot)
    }

    pub(crate) fn ocr_settings_update(
        &self,
        person_id: &str,
        trace: TraceContext,
        payload: LlmWorkbenchOcrSettingsUpdateRequest,
    ) -> Result<LlmWorkbenchOcrSettingsSnapshot, &'static str> {
        payload
            .validate()
            .map_err(|_| "llm.workbench.request_invalid")?;
        let value = self.standard_request(
            person_id,
            LLM_WORKBENCH_OCR_SETTINGS_UPDATE_OPERATION,
            trace,
            serde_json::to_value(payload).map_err(|_| "llm.workbench.request_invalid")?,
        )?;
        let snapshot: LlmWorkbenchOcrSettingsSnapshot =
            serde_json::from_value(value).map_err(|_| "llm.workbench.response_invalid")?;
        snapshot
            .validate()
            .map_err(|_| "llm.workbench.response_invalid")?;
        Ok(snapshot)
    }

    pub(crate) fn ocr_catalog_snapshot(
        &self,
        person_id: &str,
        trace: TraceContext,
    ) -> Result<LlmWorkbenchOcrCatalogSnapshot, &'static str> {
        let request = LlmWorkbenchOcrCatalogRequest {
            checked_at_unix_ms: None,
        };
        let value = self.standard_request(
            person_id,
            LLM_WORKBENCH_OCR_CATALOG_OPERATION,
            trace,
            serde_json::to_value(request).map_err(|_| "llm.workbench.request_invalid")?,
        )?;
        let snapshot: LlmWorkbenchOcrCatalogSnapshot =
            serde_json::from_value(value).map_err(|_| "llm.workbench.response_invalid")?;
        snapshot
            .validate()
            .map_err(|_| "llm.workbench.response_invalid")?;
        Ok(snapshot)
    }

    pub(crate) fn ocr_default(
        &self,
        person_id: &str,
        trace: TraceContext,
        model_id: Option<String>,
    ) -> Result<serde_json::Value, &'static str> {
        let payload = model_id.map_or_else(|| serde_json::json!({}), |id| serde_json::json!({"model_id": id}));
        self.standard_request(person_id, "desktop.llm_workbench.ocr_default", trace, payload)
    }

    pub(crate) fn ocr_policy_update(
        &self,
        person_id: &str,
        trace: TraceContext,
        payload: LlmWorkbenchOcrPolicyUpdateRequest,
    ) -> Result<LlmWorkbenchOcrModelDescriptor, &'static str> {
        payload
            .validate()
            .map_err(|_| "llm.workbench.request_invalid")?;
        let value = self.standard_request(
            person_id,
            LLM_WORKBENCH_OCR_POLICY_UPDATE_OPERATION,
            trace,
            serde_json::to_value(payload).map_err(|_| "llm.workbench.request_invalid")?,
        )?;
        let descriptor: LlmWorkbenchOcrModelDescriptor =
            serde_json::from_value(value).map_err(|_| "llm.workbench.response_invalid")?;
        descriptor
            .validate()
            .map_err(|_| "llm.workbench.response_invalid")?;
        Ok(descriptor)
    }

    pub(crate) fn task_list(
        &self,
        person_id: &str,
        trace: TraceContext,
        payload: LlmWorkbenchTaskListPayload,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request(
            person_id,
            "llm.observation.task.list",
            trace,
            serde_json::json!({
                "schema_version": "2.0",
                "operation": "llm.observation.task.list",
                "lifecycle_states": payload.lifecycle_states,
                "terminal_dispositions": payload.terminal_dispositions,
                "limit": payload.limit,
                "cursor": payload.cursor,
            }),
        )
    }

    pub(crate) fn task_get(
        &self,
        person_id: &str,
        trace: TraceContext,
        payload: LlmWorkbenchTaskGetPayload,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request(
            person_id,
            "llm.observation.task.get",
            trace,
            serde_json::json!({
                "schema_version": "2.0",
                "operation": "llm.observation.task.get",
                "execution_ref": payload.execution_ref,
            }),
        )
    }

    pub(crate) fn task_transcript(
        &self,
        person_id: &str,
        trace: TraceContext,
        payload: LlmWorkbenchTaskTranscriptPayload,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request(
            person_id,
            "llm.observation.task.transcript",
            trace,
            serde_json::json!({
                "schema_version": "2.0",
                "operation": "llm.observation.task.transcript",
                "execution_ref": payload.execution_ref,
                "cursor": payload.cursor,
                "limit": payload.limit,
            }),
        )
    }

    /// U49 private typed registration over the existing authenticated manager
    /// transport. No UI, remote, Component or generic operation entry exposes it.
    fn register_module_grant_locked(
        &self,
        active: &mut ActiveLlmWorkbench,
        identity: &crate::auth::DesktopIdentityState,
        grant: &crate::module_llm_workbench::AuthorizedModuleWorkbenchScope,
        operation: crate::module_llm_workbench::ModuleWorkbenchTaskOperation,
        trace: &TraceContext,
        task_type_id: Option<&str>,
    ) -> Result<serde_json::Value, &'static str> {
        grant.ensure_current(identity, operation, task_type_id)?;
        if active.person_id != grant.person_id() {
            return Err("llm.workbench.identity_changed");
        }
        if active.manager.snapshot().phase != ProcessPhase::Running {
            return Err("llm.workbench.runtime_unavailable");
        }
        let current = active.task_runtime_instance_ref();
        let credential = grant.with_native_session_grant(&current, || {
            let response = active.manager.execute_request(
                format!("llm-workbench-module-grant-{}", self.request_sequence.fetch_add(1, Ordering::Relaxed)),
                "module.llm_workbench.grant.register".to_owned(), trace.clone(),
                serde_json::json!({"schema_version": "1.0", "scope": grant.registration_payload()}),
                &AtomicBool::new(false), |_| {}).map_err(|error| map_error(&error))?;
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Registration { schema_version: String, scope_ref: String, grant_ref: String }
            let receipt: Registration = serde_json::from_value(response).map_err(|_| "llm.workbench.response_invalid")?;
            if receipt.schema_version != "1.0" || receipt.scope_ref != grant.scope_ref()
                || !receipt.grant_ref.strip_prefix("module-grant:").is_some_and(|value|
                    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))) {
                return Err("llm.workbench.response_invalid");
            }
            grant.ensure_current(identity, operation, task_type_id)?;
            if active.task_runtime_instance_ref() != grant.runtime_instance_ref() {
                return Err("llm.workbench.module_session_changed");
            }
            Ok(receipt.grant_ref)
        })?;
        let mut scope =
            serde_json::json!({"scope_ref": grant.scope_ref(), "grant_ref": credential});
        if let Some(value) = task_type_id {
            scope["task_type_id"] = serde_json::json!(value);
        }
        Ok(scope)
    }

    /// Cleanup has no registration/Task retry path. The scope-local preparation
    /// borrow precedes the existing manager lock, matching prepare's lock order.
    pub(crate) fn release_module_grant(
        &self,
        identity: &crate::auth::DesktopIdentityState,
        grant: &crate::module_llm_workbench::AuthorizedModuleWorkbenchScope,
    ) -> Result<bool, &'static str> {
        let Some(_preparation) = grant.try_release_window()? else {
            return Ok(false);
        };
        grant.authorize_cleanup(identity)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "llm.workbench.state_unavailable")?;
        let active = inner
            .active
            .as_mut()
            .ok_or("llm.workbench.runtime_unavailable")?;
        if active.person_id != grant.person_id() {
            return Err("llm.workbench.identity_changed");
        }
        if active.task_runtime_instance_ref() != grant.runtime_instance_ref() {
            return Err("llm.workbench.module_session_changed");
        }
        grant.authorize_cleanup(identity)?;
        let Some(scope) = grant.cleanup_scope()? else {
            grant.finish_release()?;
            return Ok(true);
        };
        if active.manager.snapshot().phase != ProcessPhase::Running {
            return Err("llm.workbench.runtime_unavailable");
        }
        let response = active.manager.execute_request(
            format!("llm-workbench-module-release-{}", self.request_sequence.fetch_add(1, Ordering::Relaxed)),
            "module.llm_workbench.grant.release".to_owned(), crate::ipc::fresh_trace()?,
            serde_json::json!({"caller_scope": scope, "loan_refs": grant.prepared_loan_refs()?}),
            &AtomicBool::new(false), |_| {}).map_err(|error| map_error(&error))?;
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Release {
            schema_version: String,
            scope_ref: String,
            released: bool,
        }
        let receipt: Release =
            serde_json::from_value(response).map_err(|_| "llm.workbench.response_invalid")?;
        if receipt.schema_version != "1.0" || receipt.scope_ref != grant.scope_ref() {
            return Err("llm.workbench.response_invalid");
        }
        if receipt.released {
            grant.finish_release()?;
            active.reap_retired_private_tool_routes();
        }
        Ok(receipt.released)
    }

    pub(crate) fn module_task_request(
        &self,
        identity: &crate::auth::DesktopIdentityState,
        grant: &crate::module_llm_workbench::AuthorizedModuleWorkbenchScope,
        operation: crate::module_llm_workbench::ModuleWorkbenchTaskOperation,
        trace: TraceContext,
        task: serde_json::Value,
        task_type_id: Option<&str>,
    ) -> Result<serde_json::Value, &'static str> {
        if task.get("operation").and_then(serde_json::Value::as_str)
            != Some(operation.standard_operation())
        {
            return Err("llm.workbench.request_invalid");
        }
        grant.authorize(identity, operation, task_type_id)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "llm.workbench.state_unavailable")?;
        let active = inner
            .active
            .as_mut()
            .ok_or("llm.workbench.runtime_unavailable")?;
        let browser = self.browser_service_handler(grant.person_id(), active.manager.worker_generation_witness())?;
        let scope = self.register_module_grant_locked(
            active,
            identity,
            grant,
            operation,
            &trace,
            task_type_id,
        )?;
        let result = active
            .manager
            .execute_request_with_host_gateway(
                format!(
                    "llm-workbench-module-task-{}",
                    self.request_sequence.fetch_add(1, Ordering::Relaxed)
                ),
                workbench_sidecar_operation(operation.sidecar_operation()).to_owned(),
                trace,
                scoped_task_envelope(scope, task, NativeTaskDocking::default()),
                &AtomicBool::new(false),
                (|_| {}, move |request| browser(request)),
            )
            .map_err(|error| map_error(&error));
        drop(inner);
        let value = result?;
        grant
            .authorize(identity, operation, task_type_id)
            .map_err(|error| {
                if operation == crate::module_llm_workbench::ModuleWorkbenchTaskOperation::Submit {
                    "llm.workbench.private_tool.outcome_unknown"
                } else {
                    error
                }
            })?;
        Ok(value)
    }

    pub(crate) fn prepare_module_private_tools(
        &self,
        identity: &crate::auth::DesktopIdentityState,
        grant: &crate::module_llm_workbench::AuthorizedModuleWorkbenchScope,
        trace: TraceContext,
        task_type_id: Option<&str>,
    ) -> Result<crate::private_tool_runtime::PreparedPrivateToolPackages, &'static str> {
        use crate::module_llm_workbench::ModuleWorkbenchTaskOperation as Operation;
        grant.authorize(identity, Operation::Submit, task_type_id)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "llm.workbench.state_unavailable")?;
        let active = inner
            .active
            .as_mut()
            .ok_or("llm.workbench.runtime_unavailable")?;
        let scope = self.register_module_grant_locked(
            active,
            identity,
            grant,
            Operation::Submit,
            &trace,
            task_type_id,
        )?;
        let response = active
            .manager
            .execute_request(
                format!(
                    "llm-workbench-module-prepare-{}",
                    self.request_sequence.fetch_add(1, Ordering::Relaxed)
                ),
                "module.llm_workbench.private_tools.prepare".to_owned(),
                trace,
                serde_json::json!({"caller_scope": scope}),
                &AtomicBool::new(false),
                |_| {},
            )
            .map_err(|error| map_error(&error))?;
        drop(inner);
        grant.authorize(identity, Operation::Submit, task_type_id)?;
        crate::private_tool_runtime::PreparedPrivateToolPackages::from_sidecar_response(response)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn module_task_request_with_private_tools(
        &self,
        app: &AppHandle,
        state: &crate::private_tool_runtime::DesktopPrivateToolState,
        grant: &crate::module_llm_workbench::AuthorizedModuleWorkbenchScope,
        loan_id: &str,
        trace: TraceContext,
        task: serde_json::Value,
        task_type_id: Option<&str>,
    ) -> Result<serde_json::Value, &'static str> {
        use crate::module_llm_workbench::{
            MODULE_TASK_PORT_REF, ModuleWorkbenchTaskOperation as Operation,
        };
        use crate::private_tool_host::PRIVATE_TOOL_CALL_EVENT;
        use crate::private_tool_runtime::REJECTED_BEFORE_ADOPTION;
        if task.get("operation").and_then(serde_json::Value::as_str) != Some("llm.task.submit")
            || task
                .get("task_port_ref")
                .and_then(serde_json::Value::as_str)
                != Some(MODULE_TASK_PORT_REF)
        {
            return Err("llm.workbench.request_invalid");
        }
        let caller_key = task
            .get("caller_idempotency_key")
            .and_then(serde_json::Value::as_str)
            .ok_or("llm.workbench.request_invalid")?;
        let identity = app.state::<crate::auth::DesktopIdentityState>();
        let caller = grant.native_private_caller(&identity, task_type_id)?;
        let request_id = format!(
            "llm-workbench-private-module-{}",
            self.request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "llm.workbench.state_unavailable")?;
        let active = inner
            .active
            .as_mut()
            .ok_or("llm.workbench.runtime_unavailable")?;
        let browser = self.browser_service_handler(grant.person_id(), active.manager.worker_generation_witness())?;
        let scope = self.register_module_grant_locked(
            active,
            &identity,
            grant,
            Operation::Submit,
            &trace,
            task_type_id,
        )?;
        active.reap_retired_private_tool_routes();
        let submission = state.begin_submission(
            &caller,
            loan_id,
            &request_id,
            MODULE_TASK_PORT_REF,
            caller_key,
        )?;
        if let Err(error) = submission.bind_original_task(&task) {
            let _ = submission.abort_before_dispatch();
            return Err(error);
        }
        let tool_loan = match submission.tool_loan() {
            Ok(value) => value,
            Err(error) => {
                let _ = submission.abort_before_dispatch();
                return Err(error);
            }
        };
        let sequence_mcp = (|| {
            let Some(selector) = grant.sequence_mcp_selector(task_type_id)? else { return Ok(None) };
            let task_type = task_type_id.ok_or("llm.workbench.sequence.mcp_denied")?;
            let binding = submission.sequence_mcp_binding()?;
            use sequence_transport::NativeSequenceMcpBroker;
            app.state::<NativeSequenceMcpBroker>().verify_task_selector(
                app, grant, task_type, &selector, binding, &tool_loan,
            )?;
            submission.bind_installed_native_sequence_mcp(binding, &selector.resource_sha256)?;
            Ok::<_, &'static str>(Some((selector, task_type.to_owned())))
        })();
        let sequence_mcp = match sequence_mcp {
            Ok(value) => value,
            Err(error) => {
                let _ = submission.abort_before_dispatch();
                return Err(error);
            }
        };
        let sequence_skill = match grant.sequence_skill_selector(task_type_id) {
            Ok(value) => value,
            Err(error) => {
                let _ = submission.abort_before_dispatch();
                return Err(error);
            }
        };
        let route = submission.parent_request_id();
        let handler: LlmWorkbenchBackgroundHostRequestHandler = {
            let submission = submission.clone();
            let app = app.clone();
            let grant = grant.clone();
            let task_type_id = task_type_id.map(str::to_owned);
            Arc::new(move |request| {
                if request.payload["kind"].as_str().is_some_and(|kind| kind.starts_with("sequence_skill_")) {
                    let identity = app.state::<crate::auth::DesktopIdentityState>();
                    grant.authorize(&identity, Operation::Submit, task_type_id.as_deref()).map_err(str::to_owned)?;
                    let selector = sequence_skill.as_ref().ok_or(sequence_transport::SKILL_DENIED.to_owned())?;
                    let exact = serde_json::to_value(selector).map_err(|_| sequence_transport::SKILL_DENIED.to_owned())?;
                    return submission.host_sequence_skill(&request.parent_request_id, &request.operation,
                        request.payload.clone(), &exact, |action, fields| {
                            let result = sequence_transport::skill_dispatch(
                                &app, grant.person_id(), grant.sequence_mcp_task_scope(), action, fields,
                            )?;
                            grant.authorize(&identity, Operation::Submit, task_type_id.as_deref())?;
                            Ok(result)
                        }).map_err(str::to_owned);
                }
                if request.payload["kind"] == "sequence_monitoring" {
                    let (selector, task_type) = sequence_mcp.as_ref()
                        .ok_or_else(|| "llm.workbench.sequence.mcp_denied".to_owned())?;
                    submission.check_sequence_monitoring_read(
                        &request.parent_request_id, &request.operation, request.payload.clone(),
                    ).map_err(str::to_owned)?;
                    return app.state::<sequence_transport::NativeSequenceMcpBroker>()
                        .task_monitoring_alerts(&app, &grant, task_type, selector)
                        .map_err(str::to_owned);
                }
                if matches!(request.payload["kind"].as_str(), Some("attempt" | "vision_input_receipts")) {
                    grant
                        .authorize(
                            &app.state::<crate::auth::DesktopIdentityState>(),
                            Operation::Submit,
                            task_type_id.as_deref(),
                        )
                        .map_err(str::to_owned)?;
                }
                let emit = |call: &crate::private_tool_host::PrivateToolCall| {
                    app.emit_to("main", PRIVATE_TOOL_CALL_EVENT, call)
                        .map_err(|_| "llm.workbench.private_tool.delivery_unknown".to_owned())
                };
                let result = if let Some((selector, task_type)) = &sequence_mcp {
                    submission.host_call_with_native_sequence_mcp(
                        &request.parent_request_id, &request.operation, request.payload.clone(), emit, |attempt| {
                            app.state::<sequence_transport::NativeSequenceMcpBroker>().dispatch_task(
                                &app, grant.clone(), task_type.clone(), selector.clone(), attempt,
                            )
                        },
                    )
                } else {
                    submission.host_call(&request.parent_request_id, &request.operation, request.payload.clone(), emit)
                };
                if result.as_ref().is_ok_and(|value| {
                    value.get("released") == Some(&serde_json::Value::Bool(true))
                }) {
                    let _ = app.emit_to(
                        "main",
                        crate::private_tool_runtime::LOAN_CHANGED_EVENT,
                        serde_json::json!({"loan_id": submission.loan_id()}),
                    );
                }
                result.map_err(str::to_owned)
            })
        };
        if active
            .manager
            .register_private_task_tool_host_request_handler(route.clone(), {
                let handler = Arc::clone(&handler);
                move |request| handler(request)
            })
            .is_err()
        {
            let _ = submission.abort_before_dispatch();
            return Err("llm.workbench.private_tool.unavailable");
        }
        active
            .private_tool_routes
            .insert(route.clone(), submission.clone());
        if let Err(error) = submission.mark_dispatch_started() {
            active.reap_retired_private_tool_routes();
            return Err(error);
        }
        let result = active.manager.execute_request_with_host_gateway(
            request_id.clone(),
            "module.llm_workbench.task.submit".to_owned(),
            trace,
            scoped_task_envelope(scope, task, NativeTaskDocking {
                tool_loan: Some(tool_loan), ..NativeTaskDocking::default()
            }),
            &AtomicBool::new(false),
            (
                |_| {},
                move |request: &SidecarHostRequest| {
                    if request.parent_request_id == route {
                        handler(request)
                    } else {
                        browser(request)
                    }
                },
            ),
        );
        if let Ok(value) = &result {
            submission.observe_original_submit_response(value)?;
        }
        if let Err(error) = &result
            && error.failure_code() == Some(REJECTED_BEFORE_ADOPTION)
            && submission
                .rejected_before_adoption(&request_id, REJECTED_BEFORE_ADOPTION)
                .is_ok()
        {
            let _ = app.emit_to(
                "main",
                crate::private_tool_runtime::LOAN_CHANGED_EVENT,
                serde_json::json!({"loan_id": submission.loan_id()}),
            );
        }
        active.reap_retired_private_tool_routes();
        drop(inner);
        if grant
            .authorize(&identity, Operation::Submit, task_type_id)
            .is_err()
        {
            return Err("llm.workbench.private_tool.outcome_unknown");
        }
        result.map_err(|error| map_error(&error))
    }

    pub(crate) fn component_task_request(
        &self,
        person_id: &str,
        component_id: &str,
        instance_id: &str,
        operation: &str,
        trace: TraceContext,
        task: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        self.component_task_request_with_binding(
            person_id,
            component_id,
            instance_id,
            operation,
            trace,
            task,
            None,
        )
    }

    pub(crate) fn component_task_request_with_binding(
        &self,
        person_id: &str,
        component_id: &str,
        instance_id: &str,
        operation: &str,
        trace: TraceContext,
        task: serde_json::Value,
        producer_binding: Option<yichen_contracts::StandardTaskProducerBinding>,
    ) -> Result<serde_json::Value, &'static str> {
        let mut caller_scope = serde_json::json!({
            "person_id": person_id, "component_id": component_id, "instance_id": instance_id,
        });
        if let Some(binding) = producer_binding {
            binding
                .validate()
                .map_err(|_| "component.task_binding_invalid")?;
            caller_scope["native_principal_id"] = serde_json::json!(&binding.principal_id);
            caller_scope["workspace_id"] = serde_json::json!(&binding.workspace_id);
            caller_scope["producer_binding"] =
                serde_json::to_value(binding).map_err(|_| "component.task_binding_invalid")?;
        }
        self.standard_request(person_id, operation, trace,
            scoped_task_envelope(caller_scope, task, NativeTaskDocking::default()))
    }

    pub(crate) fn inspiration_task_request(
        &self, person_id: &str, component_id: &str, instance_id: &str, trace: TraceContext,
        task: serde_json::Value, producer_binding: Option<yichen_contracts::StandardTaskProducerBinding>,
        component_plugin_link: serde_json::Value, session: &NativeWorkbenchSession,
    ) -> Result<serde_json::Value, &'static str> {
        if component_id != crate::inspiration_owner::COMPONENT_ID { return Err("inspiration.execution_not_owned"); }
        session.require_current()?;
        let binding = producer_binding.ok_or("component.task_binding_invalid")?;
        binding.validate().map_err(|_| "component.task_binding_invalid")?;
        let caller_scope = private_component_caller_scope(person_id, component_id, instance_id, Some(binding))?;
        let result = self.standard_request_for_instance(person_id, "component.llm_workbench.task.submit", trace,
            scoped_task_envelope(caller_scope, task, NativeTaskDocking {
                component_plugin_link: Some(component_plugin_link), ..NativeTaskDocking::default()
            }), Some(session.runtime_instance_ref()));
        session.require_current()?;
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn component_task_request_for_session(
        &self,
        person_id: &str,
        component_id: &str,
        instance_id: &str,
        operation: &str,
        trace: TraceContext,
        task: serde_json::Value,
        producer_binding: Option<yichen_contracts::StandardTaskProducerBinding>,
        session: &NativeWorkbenchSession,
    ) -> Result<serde_json::Value, &'static str> {
        session.require_current()?;
        let caller_scope =
            private_component_caller_scope(person_id, component_id, instance_id, producer_binding)?;
        let result = self.standard_request_for_instance(
            person_id,
            operation,
            trace,
            scoped_task_envelope(caller_scope, task, NativeTaskDocking::default()),
            Some(session.runtime_instance_ref()),
        );
        session.require_current()?;
        result
    }

    pub(crate) fn prepare_component_private_tools(
        &self,
        person_id: &str,
        component_id: &str,
        instance_id: &str,
        trace: TraceContext,
        declaration: serde_json::Value,
        producer_binding: Option<yichen_contracts::StandardTaskProducerBinding>,
        session: &NativeWorkbenchSession,
    ) -> Result<crate::private_tool_runtime::PreparedPrivateToolPackages, &'static str> {
        session.require_current()?;
        let caller_scope =
            private_component_caller_scope(person_id, component_id, instance_id, producer_binding)?;
        let response = self.standard_request_for_instance(
            person_id,
            "component.llm_workbench.private_tools.prepare",
            trace,
            serde_json::json!({"caller_scope": caller_scope, "declaration": declaration}),
            Some(session.runtime_instance_ref()),
        )?;
        session.require_current()?;
        crate::private_tool_runtime::PreparedPrivateToolPackages::from_sidecar_response(response)
    }

    pub(crate) fn reconcile_component_private_tool_retirement(
        &self,
        person_id: &str,
        caller: &crate::private_tool_host::NativeCallerScope,
        producer_binding: Option<yichen_contracts::StandardTaskProducerBinding>,
        loan_id: &str,
        execution_ref: &str,
        session: Option<&NativeWorkbenchSession>,
    ) -> Result<(), &'static str> {
        if let Some(session) = session {
            session.require_current()?;
        }
        let (owner, component_id, instance_id) = caller.component_route()?;
        if owner != person_id {
            return Err("llm.workbench.private_tool.scope_mismatch");
        }
        let caller_scope =
            private_component_caller_scope(person_id, component_id, instance_id, producer_binding)?;
        let response = self.standard_request_for_instance(
            person_id,
            "component.llm_workbench.private_tools.retirement.reconcile",
            crate::ipc::fresh_trace()?,
            serde_json::json!({"caller_scope": caller_scope, "loan_id": loan_id,
                "execution_ref": execution_ref}),
            session.map(NativeWorkbenchSession::runtime_instance_ref),
        )?;
        if response
            .get("schema_version")
            .and_then(serde_json::Value::as_str)
            != Some("1.0")
            || response.get("loan_id").and_then(serde_json::Value::as_str) != Some(loan_id)
            || response
                .get("execution_ref")
                .and_then(serde_json::Value::as_str)
                != Some(execution_ref)
        {
            return Err("llm.workbench.response_invalid");
        }
        if response
            .get("released")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
        {
            return Err("llm.workbench.private_tool.retirement_pending");
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn component_task_request_with_private_tools(
        &self,
        app: &AppHandle,
        state: &crate::private_tool_runtime::DesktopPrivateToolState,
        components: &crate::component_host::DesktopComponentState,
        submission_scope: &crate::component_host::ComponentToolLoanScope,
        scope: &crate::auth::AuthenticatedInterconnectScope,
        caller: &crate::private_tool_runtime::AuthorizedPrivateToolCaller,
        loan_id: &str,
        person_id: &str,
        component_id: &str,
        instance_id: &str,
        trace: TraceContext,
        task: serde_json::Value,
        producer_binding: Option<yichen_contracts::StandardTaskProducerBinding>,
        component_plugin_link: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, &'static str> {
        use crate::private_tool_host::PRIVATE_TOOL_CALL_EVENT;
        use crate::private_tool_runtime::REJECTED_BEFORE_ADOPTION;

        let task_port_ref = task
            .get("task_port_ref")
            .and_then(serde_json::Value::as_str)
            .ok_or("llm.workbench.request_invalid")?;
        let caller_key = task
            .get("caller_idempotency_key")
            .and_then(serde_json::Value::as_str)
            .ok_or("llm.workbench.request_invalid")?;
        if task.get("operation").and_then(serde_json::Value::as_str) != Some("llm.task.submit")
            || (component_plugin_link.is_some() && component_id != crate::inspiration_owner::COMPONENT_ID)
        {
            return Err("llm.workbench.request_invalid");
        }
        let caller_scope =
            private_component_caller_scope(person_id, component_id, instance_id, producer_binding)?;
        let request_id = format!(
            "llm-workbench-private-component-{}",
            self.request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "llm.workbench.state_unavailable")?;
        let active = inner
            .active
            .as_mut()
            .ok_or("llm.workbench.runtime_unavailable")?;
        let browser_handler = self.browser_service_handler(person_id, active.manager.worker_generation_witness())?;
        if active.person_id != person_id {
            return Err("llm.workbench.identity_changed");
        }
        if scope.native.owner_person_id != person_id {
            return Err("llm.workbench.identity_changed");
        }
        app.state::<crate::auth::DesktopIdentityState>()
            .with_current_interconnect_scope(scope, |_| Ok(()))?;
        components.with_borrowed_standard_tool_scope(submission_scope, || Ok(()))?;
        if active.manager.snapshot().phase != ProcessPhase::Running {
            return Err("llm.workbench.runtime_unavailable");
        }
        state.require_submission_session(caller, loan_id, &active.task_runtime_instance_ref())?;
        active.reap_retired_private_tool_routes();
        let submission =
            state.begin_submission(caller, loan_id, &request_id, task_port_ref, caller_key)?;
        if let Err(error) = submission.bind_original_task(&task) {
            let _ = submission.abort_before_dispatch();
            return Err(error);
        }
        let tool_loan = match submission.tool_loan() {
            Ok(loan) => loan,
            Err(error) => {
                let _ = submission.abort_before_dispatch();
                return Err(error);
            }
        };
        let route = submission.parent_request_id();
        let handler: LlmWorkbenchBackgroundHostRequestHandler = {
            let submission = submission.clone();
            let app = app.clone();
            let scope = scope.clone();
            let submission_scope = submission_scope.clone();
            Arc::new(move |request| {
                if matches!(request.payload["kind"].as_str(), Some("attempt" | "vision_input_receipts")) {
                    app.state::<crate::auth::DesktopIdentityState>()
                        .with_current_interconnect_scope(&scope, |_| Ok(()))
                        .map_err(str::to_owned)?;
                    app.state::<crate::component_host::DesktopComponentState>()
                        .with_borrowed_standard_tool_scope(&submission_scope, || Ok(()))
                        .map_err(str::to_owned)?;
                }
                let result = submission.host_call(
                    &request.parent_request_id,
                    &request.operation,
                    request.payload.clone(),
                    |call| {
                        app.emit_to("main", PRIVATE_TOOL_CALL_EVENT, call)
                            .map_err(|_| "llm.workbench.private_tool.delivery_unknown".to_owned())
                    },
                );
                if result.as_ref().is_ok_and(|value| {
                    value.get("released") == Some(&serde_json::Value::Bool(true))
                }) {
                    let _ = app.emit_to(
                        "main",
                        crate::private_tool_runtime::LOAN_CHANGED_EVENT,
                        serde_json::json!({"loan_id": submission.loan_id()}),
                    );
                }
                result.map_err(str::to_owned)
            })
        };
        if active
            .manager
            .register_private_task_tool_host_request_handler(route.clone(), {
                let handler = Arc::clone(&handler);
                move |request| handler(request)
            })
            .is_err()
        {
            let _ = submission.abort_before_dispatch();
            return Err("llm.workbench.private_tool.unavailable");
        }
        active
            .private_tool_routes
            .insert(route.clone(), submission.clone());
        if let Err(error) = components.with_borrowed_task_submit_scope(submission_scope, || {
            submission.mark_dispatch_started()
        }) {
            let _ = submission.abort_before_dispatch();
            active.reap_retired_private_tool_routes();
            return Err(error);
        }
        let result = active.manager.execute_request_with_host_gateway(
            request_id.clone(),
            "component.llm_workbench.task.submit".to_owned(),
            trace,
            scoped_task_envelope(caller_scope, task, NativeTaskDocking {
                tool_loan: Some(tool_loan), component_plugin_link, ..NativeTaskDocking::default()
            }),
            &AtomicBool::new(false),
            (
                |_| {},
                move |request: &SidecarHostRequest| {
                    if request.parent_request_id == route {
                        handler(request)
                    } else {
                        browser_handler(request)
                    }
                },
            ),
        );
        if let Ok(value) = &result {
            submission.observe_original_submit_response(value)?;
        }
        let rejected_before_adoption = if result.as_ref().err().is_some_and(|error|
            error.failure_code() == Some(REJECTED_BEFORE_ADOPTION)) {
            // This return belongs to our exact execute_request request ID.
            // Never select a loan from an invalid sidecar body or generic error.
            if submission
                .rejected_before_adoption(&request_id, REJECTED_BEFORE_ADOPTION)
                .is_ok()
            {
                let _ = app.emit_to(
                    "main",
                    crate::private_tool_runtime::LOAN_CHANGED_EVENT,
                    serde_json::json!({"loan_id": submission.loan_id()}),
                );
                true
            } else {
                false
            }
        } else { false };
        active.reap_retired_private_tool_routes();
        if app
            .state::<crate::auth::DesktopIdentityState>()
            .with_current_interconnect_scope(scope, |_| Ok(()))
            .is_err()
        {
            return Err("llm.workbench.private_tool.outcome_unknown");
        }
        if rejected_before_adoption && component_id == crate::inspiration_owner::COMPONENT_ID {
            return Err(REJECTED_BEFORE_ADOPTION);
        }
        result.map_err(|error| map_error(&error))
    }

    pub(crate) fn remote_component_task_request(
        &self,
        identity: &crate::auth::DesktopIdentityState,
        scope: &crate::remote_component_task_scope::PreparedRemoteComponentTaskScope,
        operation: crate::remote_component_task_scope::RemoteComponentTaskOperation,
        trace: TraceContext,
        task: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        if task
            .get("schema_version")
            .and_then(serde_json::Value::as_str)
            != Some("2.0")
            || task.get("operation").and_then(serde_json::Value::as_str)
                != Some(operation.standard_operation())
        {
            return Err("llm.workbench.request_invalid");
        }
        let payload = serde_json::json!({ "caller_scope": scope.caller_wire(), "task": task });
        let request_id = format!(
            "llm-workbench-remote-component-{}",
            self.request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let run_request = |inner: &mut LlmWorkbenchDesktopInner| {
            let active = inner.active.as_mut().ok_or(if operation.is_readonly() {
                "standard_task.owner_not_ready"
            } else {
                "llm.workbench.runtime_unavailable"
            })?;
            if active.person_id != scope.host_owner_person_id() {
                return Err("llm.workbench.identity_changed");
            }
            let verify_native = || -> Result<(), &'static str> {
                let native = identity
                    .authenticated_native_identity_context()?
                    .ok_or("llm.workbench.identity_changed")?;
                if !scope.matches_native(&native) {
                    return Err("llm.workbench.identity_changed");
                }
                Ok(())
            };
            // Recheck after acquiring the original owner lock, not just before a
            // queued call. A late response cannot cross a changed source either.
            verify_native()?;
            let result = if operation.is_readonly() {
                active
                    .manager
                    .observe_readonly_request(
                        request_id,
                        operation.sidecar_operation().to_owned(),
                        trace,
                        payload,
                        Duration::from_millis(150),
                        || self.inner.business_pending(),
                    )
                    .map_err(|error| match error.kind() {
                        ManagedSidecarErrorKind::RequestCancelled
                        | ManagedSidecarErrorKind::ProtocolTimedOut => "standard_task.owner_busy",
                        ManagedSidecarErrorKind::RuntimeNotReady
                        | ManagedSidecarErrorKind::NotRunning => "standard_task.owner_not_ready",
                        _ => map_error(&error),
                    })
            } else {
                // No owner foreground browser callback travels on this finite member
                // path. The original remote-port tool envelope also excludes those tools.
                active
                    .manager
                    .execute_request(
                        request_id,
                        operation.sidecar_operation().to_owned(),
                        trace,
                        payload,
                        &AtomicBool::new(false),
                        |_| {},
                    )
                    .map_err(|_| "remote.mutation_effect_uncertain")
            };
            if let Err(error) = verify_native() {
                return Err(if operation.is_readonly() {
                    error
                } else {
                    "remote.mutation_effect_uncertain"
                });
            }
            result
        };
        if operation.is_readonly() {
            let mut inner = self.inner.try_observe_lock().map_err(|error| match error {
                TryLockError::WouldBlock => "standard_task.owner_busy",
                TryLockError::Poisoned(_) => "standard_task.owner_unavailable",
            })?;
            run_request(&mut inner)
        } else {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| "llm.workbench.state_unavailable")?;
            run_request(&mut inner)
        }
    }

    pub(crate) fn local_task_projection_request(
        &self,
        owner_person_id: &str,
        principal_id: &str,
        workspace_id: &str,
        operation: &str,
        task: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        if !matches!(
            operation,
            "local.standard_task.list"
                | "local.standard_task.get"
                | "local.standard_task.control"
                | "local.standard_task.report"
        ) {
            return Err("standard_task.request_invalid");
        }
        let payload = serde_json::json!({
            "caller_scope": { "owner_person_id": owner_person_id, "principal_id": principal_id,
                "workspace_id": workspace_id, "source_id": workspace_id },
            "task": task,
        });
        let trace = crate::ipc::fresh_trace()?;
        if operation == "local.standard_task.control" {
            return self.standard_request(owner_person_id, operation, trace, payload);
        }
        let mut inner = self.inner.try_observe_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "standard_task.owner_busy",
            TryLockError::Poisoned(_) => "standard_task.owner_unavailable",
        })?;
        let active = inner
            .active
            .as_mut()
            .ok_or("standard_task.owner_not_ready")?;
        if active.person_id != owner_person_id {
            return Err("standard_task.owner_denied");
        }
        active
            .manager
            .observe_readonly_request(
                format!(
                    "llm-workbench-task-view-{}",
                    self.request_sequence.fetch_add(1, Ordering::Relaxed)
                ),
                operation.to_owned(),
                trace,
                payload,
                Duration::from_millis(150),
                || self.inner.business_pending(),
            )
            .map_err(|error| match error.kind() {
                ManagedSidecarErrorKind::RequestCancelled
                | ManagedSidecarErrorKind::ProtocolTimedOut => "standard_task.owner_busy",
                ManagedSidecarErrorKind::RuntimeNotReady | ManagedSidecarErrorKind::NotRunning => {
                    "standard_task.owner_not_ready"
                }
                _ => map_error(&error),
            })
    }

    fn standard_request(
        &self,
        person_id: &str,
        operation: &str,
        trace: TraceContext,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request_for_instance(person_id, operation, trace, payload, None)
    }

    fn standard_request_for_instance(
        &self,
        person_id: &str,
        operation: &str,
        trace: TraceContext,
        payload: serde_json::Value,
        expected_runtime_instance_ref: Option<&str>,
    ) -> Result<serde_json::Value, &'static str> {
        let support_trace_id = trace.trace_id.clone();
        let support_operation =
            crate::diagnostics::support_log::WorkbenchOperation::from_request(operation, &payload);
        let support_native_operation =
            crate::diagnostics::support_log::WorkbenchOperation::native_operation(operation, &payload);
        let history_window = support_native_operation == "conversation.framework.session.history.read";
        let support_conversation_events = support_native_operation == "llm.interactive.events.read"
            || (history_window
                && matches!(payload.pointer("/payload/mode").and_then(serde_json::Value::as_str), Some("current" | "follow")));
        let support_interactive = support_native_operation.starts_with("llm.interactive.") || history_window;
        let request_sequence = self.request_sequence.fetch_add(1, Ordering::Relaxed);
        let request_id = format!("llm-workbench-control-{}", request_sequence);
        let operation_class = desktop_diagnostic_operation_class(operation);
        let started_at = Instant::now();
        let mut support_sidecar_error = None;
        self.diagnostic_capture.desktop_phase(
            request_sequence,
            operation_class,
            "request_started",
            started_at,
            None,
            None,
        );
        let result = (|| {
            let cancellation = AtomicBool::new(false);
            self.diagnostic_capture.desktop_phase(
                request_sequence,
                operation_class,
                "inner_lock_wait_started",
                started_at,
                None,
                None,
            );
            let mut mutex_capture = WorkbenchMutexCapture::new(
                &self.diagnostic_capture,
                request_sequence,
                operation_class,
                false,
            );
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| "llm.workbench.state_unavailable")?;
            mutex_capture.acquired();
            let active = inner
                .active
                .as_mut()
                .ok_or("llm.workbench.runtime_unavailable")?;
            let browser_handler = self.browser_service_handler(person_id, active.manager.worker_generation_witness())?;
            if active.person_id != person_id {
                return Err("llm.workbench.identity_changed");
            }
            if expected_runtime_instance_ref
                .is_some_and(|expected| expected != active.task_runtime_instance_ref())
            {
                return Err("llm.workbench.task_interrupted_by_restart");
            }
            if active.manager.snapshot().phase == ProcessPhase::Starting {
                return Err("llm.workbench.not_ready");
            }
            if active.manager.snapshot().phase != ProcessPhase::Running {
                return Err("llm.workbench.runtime_unavailable");
            }
            let immediate_handler = Arc::clone(&browser_handler);
            self.diagnostic_capture.desktop_phase(
                request_sequence,
                operation_class,
                "protocol_dispatch_started",
                started_at,
                None,
                None,
            );
            // Retired private loans have no callable capability. Remove only
            // their exact routes here, outside any manager callback.
            active.reap_retired_private_tool_routes();
            let conversation_operation = (operation == "host.conversation.invoke")
                .then(|| payload.get("operation").and_then(serde_json::Value::as_str))
                .flatten();
            let is_directory_receipt = conversation_operation
                == Some(crate::conversation_workbench::DIRECTORY_MUTATION_RECEIPT);
            let is_session_branch = conversation_operation == Some(crate::conversation_workbench::SESSION_BRANCH);
            let is_attachment_select = conversation_operation == Some(crate::conversation_attachment_ingress::WORKBENCH_SELECT);
            let is_design_settings_save = conversation_operation == Some("conversation.framework.design.settings.save");
            let is_design_session_create = conversation_operation == Some("conversation.framework.design.sessions.create");
            let is_design_material = conversation_operation.is_some_and(crate::conversation_workbench::is_design_material_operation);
            let is_turn_admission = matches!(conversation_operation,
                Some("llm.interactive.turn.start" | "llm.interactive.turn.queue"));
            let attachment_submission = attachment_admission::AttachmentSubmission::for_native_command(
                conversation_operation,
                payload.pointer("/payload/attachment_ids")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|ids| !ids.is_empty()),
            );
            let is_inspiration_submit = operation == "component.llm_workbench.task.submit"
                && payload.get("component_plugin_link").is_some();
            active
                .manager
                .set_diagnostic_caller_sequence(request_sequence);
            active
                .manager
                .execute_request_with_host_gateway(
                    request_id,
                    workbench_sidecar_operation(operation).to_owned(),
                    trace,
                    payload,
                    &cancellation,
                    (|_| {}, move |request| immediate_handler(request)),
                )
                .map_err(|error| {
                    if support_interactive {
                        support_sidecar_error = error.failure_code().and_then(workbench_interactive_support_code);
                    }
                    if is_inspiration_submit && error.failure_code() == Some("inspiration.plugin_plan_unavailable") {
                        return "inspiration.plugin_plan_unavailable";
                    }
                    (operation == "host.conversation.invoke")
                        .then(|| error.failure_code().and_then(|code| {
                            if let Some(rejected) = attachment_submission.rejection(
                                error.kind() == ManagedSidecarErrorKind::RequestFailed, code,
                            ) {
                                return Some(rejected);
                            }
                            if is_turn_admission && code == "llm.interactive.outcome_unknown" {
                                // The previous turn is unresolved; this new request was not admitted.
                                return Some("llm.interactive.outcome_unknown");
                            }
                            if is_turn_admission && code == "llm.interactive.turn_busy" {
                                return Some("llm.interactive.turn_busy");
                            }
                            if code == "llm.interactive.continuation_pending" {
                                return Some("llm.interactive.continuation_pending");
                            }
                            if is_design_settings_save && code == "conversation.framework.settings_conflict" {
                                return Some("conversation.framework.settings_conflict");
                            }
                            if is_design_session_create && code == "conversation.framework.design_session_limit" {
                                return Some("conversation.framework.design_session_limit");
                            }
                            if is_session_branch {
                                if let Some(branch_code) = crate::conversation_workbench::branch_failure_code(code) {
                                    return Some(branch_code);
                                }
                            }
                            crate::conversation_workbench::plugin_failure_code(code)
                                .or_else(|| crate::conversation_workbench::permission_failure_code(code))
                                .or_else(|| crate::conversation_workbench::schedule_failure_code(code))
                                .or_else(|| crate::conversation_workbench::directory_receipt_failure_code(is_directory_receipt, code))
                                .or_else(|| crate::conversation_workbench::design_material_failure_code(is_design_material, code))
                                .or_else(|| crate::conversation_attachment_ingress::workbench_selection_failure_code(is_attachment_select, code))
                                .or_else(|| crate::conversation_workbench::voice_failure_code(code))
                                .or_else(|| crate::conversation_workbench::compaction_preference_failure_code(code))
                                .or_else(|| crate::conversation_workbench::control_failure_code(code))
                        }))
                        .flatten()
                        .unwrap_or_else(|| map_error(&error))
                })
        })();
        self.diagnostic_capture.desktop_phase(
            request_sequence,
            operation_class,
            "request_finished",
            started_at,
            Some(if result.is_ok() {
                "succeeded"
            } else {
                "failed"
            }),
            result.as_ref().err().copied(),
        );
        if let Some(log) = crate::diagnostics::support_log::process_workbench_log() {
            if support_conversation_events {
                if let Ok(events) = &result {
                    log.record_workbench_conversation_events(&support_trace_id, events);
                }
            }
            let support_error = support_sidecar_error.map(Err);
            log.record_workbench_request(
                support_operation,
                &support_trace_id,
                started_at.elapsed(),
                support_error.as_ref().unwrap_or(&result),
            );
        }
        result
    }

    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        let _ = self.deactivate(StopReason::ApplicationShutdown);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    #[allow(
        dead_code,
        reason = "Retained legacy host route-catalog adapter; current production entrypoints do not request this view."
    )]
    pub fn llm_channels(
        &self,
        trace: &TraceContext,
    ) -> Result<LlmChannelListResult, Box<ErrorEnvelope>> {
        self.runtime_bridge().llm_channels(trace)
    }

    pub(crate) fn route_catalog_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmToolboxRouteCatalogRequest,
    ) -> Result<LlmToolboxRouteCatalogSnapshot, Box<ErrorEnvelope>> {
        self.runtime_bridge()
            .route_catalog_for_actor(actor_id, trace, request)
    }

    #[allow(
        dead_code,
        reason = "Retained actor-scoped run-list compatibility adapter; the reconciliation caller is not a current production entrypoint."
    )]
    pub(crate) fn list_runs_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunListRequest,
    ) -> Result<LlmWorkbenchRunListResult, Box<ErrorEnvelope>> {
        self.runtime_bridge()
            .list_runs_for_actor(actor_id, trace, request)
    }

    // Stable host ports stay actor-pinned and are not exposed as direct UI commands.
    #[allow(dead_code)]
    pub(crate) fn submit_run_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunSubmitRequest,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        self.runtime_bridge()
            .submit_run_for_actor(actor_id, trace, request)
    }

    #[allow(dead_code)]
    pub(crate) fn get_run_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunReference,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        self.runtime_bridge()
            .get_run_for_actor(actor_id, trace, request)
    }

    #[allow(dead_code)]
    pub(crate) fn cancel_run_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunReference,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        self.runtime_bridge()
            .cancel_run_for_actor(actor_id, trace, request)
    }

    pub(crate) fn runtime_root(&self) -> PathBuf {
        self.runtime_override.clone().unwrap_or_else(|| {
            self.data_root
                .program_root()
                .join("runtime/llm-workbench-sidecar")
        })
    }
}

fn private_component_caller_scope(
    person_id: &str,
    component_id: &str,
    instance_id: &str,
    producer_binding: Option<yichen_contracts::StandardTaskProducerBinding>,
) -> Result<serde_json::Value, &'static str> {
    let mut caller = serde_json::json!({"person_id": person_id,
        "component_id": component_id, "instance_id": instance_id});
    if let Some(binding) = producer_binding {
        binding
            .validate()
            .map_err(|_| "component.task_binding_invalid")?;
        caller["native_principal_id"] = serde_json::json!(&binding.principal_id);
        caller["workspace_id"] = serde_json::json!(&binding.workspace_id);
        caller["producer_binding"] =
            serde_json::to_value(binding).map_err(|_| "component.task_binding_invalid")?;
    }
    Ok(caller)
}

#[derive(Clone, Copy)]
pub(crate) struct BeichenTaskCallerScope<'a> {
    person_id: &'a str,
    workspace_id: &'a str,
    instance_id: &'a str,
}

impl<'a> BeichenTaskCallerScope<'a> {
    pub(crate) const fn new(
        person_id: &'a str,
        workspace_id: &'a str,
        instance_id: &'a str,
    ) -> Self {
        Self {
            person_id,
            workspace_id,
            instance_id,
        }
    }

    fn wire(self) -> serde_json::Value {
        serde_json::json!({"person_id": self.person_id, "workspace_id": self.workspace_id,
            "instance_id": self.instance_id})
    }
}

impl DesktopLlmWorkbenchRuntimeBridge {
    pub(crate) fn prepared_beichen_task_skill_identity(
        &self, person: &str, workspace: &str,
    ) -> Option<crate::beichen_workbench_delivery::PreparedTaskSkillIdentity> {
        let app = self.browser_service_app.lock().ok()?.clone()?;
        let scope = app.state::<crate::auth::DesktopIdentityState>()
            .try_authenticated_interconnect_scope().ok()??;
        if scope.native.owner_person_id != person || scope.native.personal_workspace_id != workspace {
            return None;
        }
        Some(crate::beichen_workbench_delivery::PreparedTaskSkillIdentity {
            subject_id: scope.native.native_principal_id,
            identity_epoch: scope.epoch,
        })
    }

    pub(crate) fn capture_native_session(
        &self,
        scope: &crate::auth::AuthenticatedInterconnectScope,
        trace: &TraceContext,
    ) -> Result<NativeWorkbenchSession, Box<ErrorEnvelope>> {
        let inner = self.inner.try_lock().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            )
        })?;
        let active = inner.active.as_ref().ok_or_else(|| {
            port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            )
        })?;
        if active.person_id != scope.native.owner_person_id {
            return Err(port_error(
                trace,
                "llm.workbench.identity_changed",
                Retryability::Never,
            ));
        }
        let witness = active.manager.worker_generation_witness();
        if active.manager.snapshot().phase != ProcessPhase::Running || !witness.is_current() {
            return Err(port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            ));
        }
        Ok(NativeWorkbenchSession::from_active(
            scope,
            active.task_runtime_instance_ref(),
            witness,
        ))
    }

    pub(crate) fn task_runtime_instance_ref(
        &self,
        person_id: &str,
        trace: &TraceContext,
    ) -> Result<String, Box<ErrorEnvelope>> {
        let inner = self.inner.try_lock().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            )
        })?;
        let active = inner.active.as_ref().ok_or_else(|| {
            port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            )
        })?;
        if active.person_id != person_id {
            return Err(port_error(
                trace,
                "llm.workbench.identity_changed",
                Retryability::Never,
            ));
        }
        Ok(active.task_runtime_instance_ref())
    }

    /// Calls the Beichen-only V2 Task facade after the desktop has bound the
    /// authenticated person, workspace and stable Beichen instance.
    pub(crate) fn beichen_task_request(
        &self,
        caller: BeichenTaskCallerScope<'_>,
        operation: &str,
        trace: &TraceContext,
        task: serde_json::Value,
        deadline: Instant,
        expected_runtime_instance_ref: Option<&str>,
        sequence_skill_scope: Option<crate::beichen_workbench_delivery::BeichenTaskSkillScope>,
        native_draft: Option<&NativeBeichenTaskDraft>,
    ) -> Result<serde_json::Value, Box<ErrorEnvelope>> {
        if !matches!(
            operation,
            "beichen.llm_workbench.task.submit"
                | "beichen.llm_workbench.task.get"
                | "beichen.llm_workbench.task.list"
                | "beichen.llm_workbench.task.cancel"
                | "beichen.llm_workbench.task.terminal-report.pull"
                | "beichen.llm_workbench.task.terminal-report.ack"
        ) || caller.person_id.is_empty()
            || caller.workspace_id.is_empty()
            || caller.instance_id.is_empty()
        {
            return Err(port_error(
                trace,
                "llm.workbench.request_invalid",
                Retryability::Never,
            ));
        }
        if let Some(scope) = &sequence_skill_scope {
            if operation != "beichen.llm_workbench.task.submit"
                || scope.owner_person_id != caller.person_id || scope.workspace_id != caller.workspace_id
                || Some(scope.workbench_worker.as_str()) != expected_runtime_instance_ref
            {
                return Err(port_error(trace, "llm.workbench.request_invalid", Retryability::Never));
            }
        }
        if let Some(draft) = native_draft {
            if operation != "beichen.llm_workbench.task.submit" {
                return Err(port_error(trace, "llm.workbench.request_invalid", Retryability::Never));
            }
            return self.submit_native_beichen_task_draft(
                caller, trace, task, deadline, expected_runtime_instance_ref, sequence_skill_scope, draft,
            );
        }
        let payload = scoped_task_envelope(caller.wire(), task, NativeTaskDocking {
            sequence_skill_scope, ..NativeTaskDocking::default()
        });
        self.exchange_for_instance_until(
            Some(caller.person_id),
            operation,
            trace,
            &payload,
            &AtomicBool::new(false),
            deadline,
            expected_runtime_instance_ref,
        )
    }

    /// Resource structure owns a module Task port, never a legacy Run profile.
    pub(crate) fn resource_structure_task_request(
        &self,
        person_id: &str,
        workspace_id: &str,
        session: &NativeWorkbenchSession,
        trace: &TraceContext,
        operation: &str,
        task: serde_json::Value,
        deadline: Instant,
    ) -> Result<serde_json::Value, Box<ErrorEnvelope>> {
        if !matches!(
            operation,
            "llm.task.submit"
                | "llm.task.get"
                | "llm.task.list"
                | "llm.task.cancel"
                | "llm.task.terminal-report.pull"
                | "llm.task.terminal-report.ack"
        ) || person_id.is_empty()
            || workspace_id.is_empty()
            || task.get("operation").and_then(serde_json::Value::as_str) != Some(operation)
        {
            return Err(port_error(
                trace,
                "llm.workbench.request_invalid",
                Retryability::Never,
            ));
        }
        session.require_current().map_err(|code| port_error(trace, code, Retryability::Never))?;
        self.exchange_for_instance_until(
            Some(person_id),
            &format!(
                "resource.llm_workbench.{}",
                operation.trim_start_matches("llm.")
            ),
            trace,
            &serde_json::json!({
                "caller_scope": {"person_id": person_id, "workspace_id": workspace_id,
                    "instance_id": "resource-structure"},
                "task": task,
            }),
            &AtomicBool::new(false),
            deadline,
            Some(session.runtime_instance_ref()),
        )
    }

    pub(crate) fn register_resource_structure_task_route(
        &self,
        person_id: &str,
        external_task_ref: &str,
        session: &NativeWorkbenchSession,
        handler: LlmWorkbenchBackgroundHostRequestHandler,
        trace: &TraceContext,
    ) -> Result<LlmWorkbenchBackgroundHostRoute, Box<ErrorEnvelope>> {
        if person_id.is_empty()
            || !external_task_ref
                .strip_prefix("structure_task_")
                .is_some_and(|suffix| {
                    suffix.len() == 32
                        && suffix
                            .bytes()
                            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                })
        {
            return Err(port_error(
                trace,
                "llm.workbench.request_invalid",
                Retryability::Never,
            ));
        }
        let mut inner = self.inner.lock().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            )
        })?;
        let active = inner
            .active
            .as_mut()
            .filter(|active| active.person_id == person_id)
            .ok_or_else(|| {
                port_error(trace, "llm.workbench.identity_changed", Retryability::Never)
            })?;
        session.require_current().map_err(|code| port_error(trace, code, Retryability::Never))?;
        if active.task_runtime_instance_ref() != session.runtime_instance_ref() {
            return Err(port_error(trace, "llm.workbench.task_interrupted_by_restart", Retryability::Never));
        }
        let parent_request_id = format!("llm-workbench-resource-structure:{external_task_ref}");
        // This exact route is a renewable local lease. Replace it while the
        // manager lock is held so the previous capability cannot survive a
        // token rotation and no wildcard dispatcher is introduced.
        active
            .manager
            .unregister_background_host_request_handler(&parent_request_id);
        let original_session = session.clone();
        active
            .manager
            .register_background_host_request_handler(parent_request_id.clone(), move |request| {
                original_session.require_current().map_err(str::to_owned)?;
                handler(request)
            })
            .map_err(|error| request_port_error(trace, &error))?;
        Ok(LlmWorkbenchBackgroundHostRoute { parent_request_id })
    }

    /// Component calls use the same private envelope but retain their own
    /// separately registered origin and empty managed-tool set.
    #[allow(
        dead_code,
        reason = "Retained component-scoped runtime adapter; the current component entrypoint uses the state-level adapter."
    )]
    pub(crate) fn component_task_request(
        &self,
        person_id: &str,
        component_id: &str,
        instance_id: &str,
        operation: &str,
        trace: TraceContext,
        task: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        self.exchange(
            Some(person_id),
            operation,
            &trace,
            &serde_json::json!({
                "caller_scope": {
                    "person_id": person_id,
                    "component_id": component_id,
                    "instance_id": instance_id,
                },
                "task": task,
            }),
        )
        .map_err(|_| "llm.workbench.runtime_unavailable")
    }

    /// Polls a component task after Desktop has already authenticated its
    /// caller scope. Status reads cannot invoke tools, so the background
    /// reconciler does not need the foreground host gateway.
    pub(crate) fn component_task_status_request(
        &self,
        person_id: &str,
        component_id: &str,
        instance_id: &str,
        operation: &str,
        trace: TraceContext,
        task: serde_json::Value,
        inspiration_session: Option<&NativeWorkbenchSession>,
    ) -> Result<serde_json::Value, &'static str> {
        let payload = serde_json::json!({"caller_scope": {"person_id": person_id, "component_id": component_id,
            "instance_id": instance_id}, "task": task});
        let result = if let Some(session) = inspiration_session {
            if component_id != crate::inspiration_owner::COMPONENT_ID {
                return Err("inspiration.execution_not_owned");
            }
            session.require_current()?;
            let result = self.exchange_for_instance_until(Some(person_id), operation, &trace, &payload,
                &AtomicBool::new(false), Instant::now() + Duration::from_secs(30), Some(session.runtime_instance_ref()));
            session.require_current()?;
            result
        } else {
            self.exchange(Some(person_id), operation, &trace, &payload)
        };
        result.map_err(|_| "llm.workbench.runtime_unavailable")
    }

    /// Original retained input cleanup only. Its captured caller may observe
    /// the old task after a view closes, but cannot issue a new effect.
    pub(crate) fn remote_component_task_status_request(
        &self,
        scope: &crate::remote_component_task_scope::PreparedRemoteComponentTaskScope,
        trace: TraceContext,
        execution_ref: &str,
    ) -> Result<serde_json::Value, &'static str> {
        use crate::remote_component_task_scope::RemoteComponentTaskOperation as Operation;
        let mut inner = self
            .inner
            .try_observe_lock()
            .map_err(|_| "standard_task.owner_busy")?;
        let active = inner
            .active
            .as_mut()
            .ok_or("standard_task.owner_not_ready")?;
        if active.person_id != scope.host_owner_person_id() {
            return Err("llm.workbench.identity_changed");
        }
        active.manager.observe_readonly_request(
            format!("llm-workbench-remote-input-observer-{}", self.request_sequence.fetch_add(1, Ordering::Relaxed)),
            Operation::Get.sidecar_operation().to_owned(), trace, serde_json::json!({ "caller_scope": scope.caller_wire(),
                "task": { "schema_version": "2.0", "operation": "llm.task.get", "execution_ref": execution_ref } }),
            Duration::from_millis(150), || self.inner.business_pending(),
        ).map_err(|error| map_error(&error))
    }

    pub(crate) fn ocr_port_for_actor(
        &self,
        actor_id: impl Into<String>,
    ) -> ActorScopedLlmWorkbenchOcrPort {
        ActorScopedLlmWorkbenchOcrPort {
            runtime: self.clone(),
            actor_id: actor_id.into(),
        }
    }

    #[allow(
        dead_code,
        reason = "Retained legacy runtime host route-catalog adapter; no current production caller is wired."
    )]
    pub(crate) fn llm_channels(
        &self,
        trace: &TraceContext,
    ) -> Result<LlmChannelListResult, Box<ErrorEnvelope>> {
        let payload = serde_json::to_value(LlmChannelListRequest {})
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let request_id = format!(
            "llm-workbench-host-{}",
            self.request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let cancellation = AtomicBool::new(false);
        let mut inner = self.inner.lock().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            )
        })?;
        let active = inner.active.as_mut().ok_or_else(|| {
            port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            )
        })?;
        let value = active
            .manager
            .execute_request(
                request_id,
                LLM_CHANNEL_LIST_OPERATION.to_owned(),
                trace.clone(),
                payload,
                &cancellation,
                |_| {},
            )
            .map_err(|error| request_port_error(trace, &error))?;
        let result: LlmChannelListResult = serde_json::from_value(value).map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    fn exchange<Request, Response>(
        &self,
        actor_id: Option<&str>,
        operation: &str,
        trace: &TraceContext,
        request: &Request,
    ) -> Result<Response, Box<ErrorEnvelope>>
    where
        Request: serde::Serialize,
        Response: serde::de::DeserializeOwned,
    {
        let cancellation = AtomicBool::new(false);
        self.exchange_with_cancellation(actor_id, operation, trace, request, &cancellation)
    }

    fn exchange_job<Request, Response>(
        &self,
        actor_id: Option<&str>,
        operation: &str,
        trace: &TraceContext,
        request: &Request,
        job_id: &str,
        step_id: &str,
    ) -> Result<Response, Box<ErrorEnvelope>>
    where
        Request: serde::Serialize,
        Response: serde::de::DeserializeOwned,
    {
        let cancellation = Arc::new(AtomicBool::new(false));
        let key = (job_id.to_owned(), step_id.to_owned());
        {
            let mut registry = self.active_job_exchanges.lock().map_err(|_| {
                port_error(
                    trace,
                    "llm.workbench.runtime_unavailable",
                    Retryability::Automatic,
                )
            })?;
            registry
                .entry(key.clone())
                .or_default()
                .push(Arc::clone(&cancellation));
        }
        let _guard = ActiveJobExchangeGuard {
            registry: Arc::clone(&self.active_job_exchanges),
            key,
            cancellation: Arc::clone(&cancellation),
        };
        self.exchange_with_cancellation(actor_id, operation, trace, request, cancellation.as_ref())
    }

    pub(crate) fn interrupt_job_exchanges(&self, job_ref: &LlmToolboxJobRef) {
        interrupt_job_exchanges(&self.active_job_exchanges, job_ref);
    }

    fn begin_run_exchange(
        &self,
        trace: &TraceContext,
        run_id: &str,
    ) -> Result<(Arc<AtomicBool>, ActiveRunExchangeGuard), Box<ErrorEnvelope>> {
        let cancellation = Arc::new(AtomicBool::new(false));
        {
            let mut registry = self.active_run_exchanges.lock().map_err(|_| {
                port_error(
                    trace,
                    "llm.workbench.runtime_unavailable",
                    Retryability::Automatic,
                )
            })?;
            registry
                .entry(run_id.to_owned())
                .or_default()
                .push(Arc::clone(&cancellation));
        }
        let guard = ActiveRunExchangeGuard {
            registry: Arc::clone(&self.active_run_exchanges),
            run_id: run_id.to_owned(),
            cancellation: Arc::clone(&cancellation),
        };
        Ok((cancellation, guard))
    }

    pub(crate) fn interrupt_run_exchanges(&self, run_id: &str) {
        interrupt_run_exchanges(&self.active_run_exchanges, run_id);
    }

    fn exchange_with_cancellation<Request, Response>(
        &self,
        actor_id: Option<&str>,
        operation: &str,
        trace: &TraceContext,
        request: &Request,
        cancellation: &AtomicBool,
    ) -> Result<Response, Box<ErrorEnvelope>>
    where
        Request: serde::Serialize,
        Response: serde::de::DeserializeOwned,
    {
        let request_sequence = self.request_sequence.fetch_add(1, Ordering::Relaxed);
        let operation_class = desktop_diagnostic_operation_class(operation);
        let started_at = Instant::now();
        self.diagnostic_capture.desktop_phase(
            request_sequence,
            operation_class,
            "request_started",
            started_at,
            None,
            None,
        );
        let result = (|| {
            let payload = serde_json::to_value(request).map_err(|_| {
                port_error(trace, "llm.workbench.request_invalid", Retryability::Never)
            })?;
            let request_id = format!("llm-workbench-host-{}", request_sequence);
            self.diagnostic_capture.desktop_phase(
                request_sequence,
                operation_class,
                "inner_lock_wait_started",
                started_at,
                None,
                None,
            );
            let mut mutex_capture = WorkbenchMutexCapture::new(
                &self.diagnostic_capture,
                request_sequence,
                operation_class,
                false,
            );
            let mut inner = self.inner.lock().map_err(|_| {
                port_error(
                    trace,
                    "llm.workbench.runtime_unavailable",
                    Retryability::Automatic,
                )
            })?;
            mutex_capture.acquired();
            let active = inner.active.as_mut().ok_or_else(|| {
                port_error(
                    trace,
                    "llm.workbench.runtime_unavailable",
                    Retryability::Automatic,
                )
            })?;
            if actor_id.is_some_and(|actor_id| active.person_id != actor_id) {
                return Err(port_error(
                    trace,
                    "llm.workbench.identity_changed",
                    Retryability::Never,
                ));
            }
            self.diagnostic_capture.desktop_phase(
                request_sequence,
                operation_class,
                "protocol_dispatch_started",
                started_at,
                None,
                None,
            );
            active
                .manager
                .set_diagnostic_caller_sequence(request_sequence);
            let value = active
                .manager
                .execute_request(
                    request_id,
                    workbench_sidecar_operation(operation).to_owned(),
                    trace.clone(),
                    payload,
                    cancellation,
                    |_| {},
                )
                .map_err(|error| request_port_error(trace, &error))?;
            serde_json::from_value(value).map_err(|_| {
                port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
            })
        })();
        self.diagnostic_capture.desktop_phase(
            request_sequence,
            operation_class,
            "request_finished",
            started_at,
            Some(if result.is_ok() {
                "succeeded"
            } else {
                "failed"
            }),
            result.as_ref().err().map(|error| error.code.as_str()),
        );
        result
    }

    fn exchange_with_cancellation_until<Request, Response>(
        &self,
        actor_id: Option<&str>,
        operation: &str,
        trace: &TraceContext,
        request: &Request,
        cancellation: &AtomicBool,
        deadline: Instant,
    ) -> Result<Response, Box<ErrorEnvelope>>
    where
        Request: serde::Serialize,
        Response: serde::de::DeserializeOwned,
    {
        self.exchange_for_instance_until(
            actor_id,
            operation,
            trace,
            request,
            cancellation,
            deadline,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn exchange_for_instance_until<Request, Response>(
        &self,
        actor_id: Option<&str>,
        operation: &str,
        trace: &TraceContext,
        request: &Request,
        cancellation: &AtomicBool,
        deadline: Instant,
        expected_runtime_instance_ref: Option<&str>,
    ) -> Result<Response, Box<ErrorEnvelope>>
    where
        Request: serde::Serialize,
        Response: serde::de::DeserializeOwned,
    {
        let request_sequence = self.request_sequence.fetch_add(1, Ordering::Relaxed);
        let operation_class = desktop_diagnostic_operation_class(operation);
        let started_at = Instant::now();
        self.diagnostic_capture.desktop_phase(
            request_sequence,
            operation_class,
            "request_started",
            started_at,
            None,
            None,
        );
        let result = (|| {
            let payload = serde_json::to_value(request).map_err(|_| {
                port_error(trace, "llm.workbench.request_invalid", Retryability::Never)
            })?;
            let request_id = format!("llm-workbench-host-{}", request_sequence);
            self.diagnostic_capture.desktop_phase(
                request_sequence,
                operation_class,
                "inner_lock_wait_started",
                started_at,
                None,
                None,
            );
            let mut mutex_capture = WorkbenchMutexCapture::new(
                &self.diagnostic_capture,
                request_sequence,
                operation_class,
                false,
            );
            let _priority = self.inner.business_intent();
            let mut inner = loop {
                if cancellation.load(Ordering::Acquire) {
                    return Err(port_error(
                        trace,
                        "llm.workbench.request_cancelled",
                        Retryability::Never,
                    ));
                }
                let Some(remaining) = remaining_until(deadline) else {
                    return Err(port_error(
                        trace,
                        "llm.workbench.request_timed_out",
                        Retryability::Automatic,
                    ));
                };
                match self.inner.try_lock() {
                    Ok(inner) => break inner,
                    Err(TryLockError::WouldBlock) => {
                        std::thread::sleep(remaining.min(LLM_WORKBENCH_LOCK_POLL_INTERVAL));
                    }
                    Err(TryLockError::Poisoned(_)) => {
                        return Err(port_error(
                            trace,
                            "llm.workbench.runtime_unavailable",
                            Retryability::Automatic,
                        ));
                    }
                }
            };
            mutex_capture.acquired();
            let active = inner.active.as_mut().ok_or_else(|| {
                port_error(
                    trace,
                    "llm.workbench.runtime_unavailable",
                    Retryability::Automatic,
                )
            })?;
            if actor_id.is_some_and(|actor_id| active.person_id != actor_id) {
                return Err(port_error(
                    trace,
                    "llm.workbench.identity_changed",
                    Retryability::Never,
                ));
            }
            // The same lock guards the incarnation check and dispatch; a
            // restarted worker cannot accept a durable retry from its predecessor.
            if expected_runtime_instance_ref
                .is_some_and(|expected| expected != active.task_runtime_instance_ref())
            {
                return Err(port_error(
                    trace,
                    "llm.workbench.task_interrupted_by_restart",
                    Retryability::Never,
                ));
            }
            let request_timeout = remaining_until(deadline).ok_or_else(|| {
                port_error(
                    trace,
                    "llm.workbench.request_timed_out",
                    Retryability::Automatic,
                )
            })?;
            self.diagnostic_capture.desktop_phase(
                request_sequence,
                operation_class,
                "protocol_dispatch_started",
                started_at,
                None,
                None,
            );
            active
                .manager
                .set_diagnostic_caller_sequence(request_sequence);
            let value = active
                .manager
                .execute_request_with_timeout(
                    request_id,
                    workbench_sidecar_operation(operation).to_owned(),
                    trace.clone(),
                    payload,
                    request_timeout,
                    cancellation,
                    |_| {},
                )
                .map_err(|error| request_port_error(trace, &error))?;
            serde_json::from_value(value).map_err(|_| {
                port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
            })
        })();
        self.diagnostic_capture.desktop_phase(
            request_sequence,
            operation_class,
            "request_finished",
            started_at,
            Some(if result.is_ok() {
                "succeeded"
            } else {
                "failed"
            }),
            result.as_ref().err().map(|error| error.code.as_str()),
        );
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn web_search_exchange_until<Request, Response>(
        &self,
        actor_id: &str,
        operation: &str,
        trace: &TraceContext,
        request: &Request,
        cancellation: &AtomicBool,
        deadline: Instant,
        search_id: &str,
        query_sha256: &str,
        started_at: Instant,
    ) -> Result<Response, Box<ErrorEnvelope>>
    where
        Request: serde::Serialize,
        Response: serde::de::DeserializeOwned,
    {
        trace_resource_index_e2e_web_search(
            "web_search_start",
            search_id,
            query_sha256,
            operation,
            started_at,
            None,
        );
        match self.exchange_with_cancellation_until(
            Some(actor_id),
            operation,
            trace,
            request,
            cancellation,
            deadline,
        ) {
            Ok(result) => {
                trace_resource_index_e2e_web_search(
                    "web_search_terminal",
                    search_id,
                    query_sha256,
                    operation,
                    started_at,
                    None,
                );
                Ok(result)
            }
            Err(error) => {
                let event = if error.code.contains("timed_out") || error.code.ends_with(".timeout")
                {
                    "web_search_timeout"
                } else {
                    "web_search_error"
                };
                trace_resource_index_e2e_web_search(
                    event,
                    search_id,
                    query_sha256,
                    operation,
                    started_at,
                    Some(&error.code),
                );
                Err(error)
            }
        }
    }

    pub(crate) fn web_search_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWebSearchRequest,
        cancellation: &AtomicBool,
    ) -> Result<LlmWebSearchResult, Box<ErrorEnvelope>> {
        self.web_search_for_actor_with_timeout(
            actor_id,
            trace,
            request,
            cancellation,
            LLM_WEB_SEARCH_TICKET_TIMEOUT,
        )
    }

    fn web_search_for_actor_with_timeout(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWebSearchRequest,
        cancellation: &AtomicBool,
        ticket_timeout: Duration,
    ) -> Result<LlmWebSearchResult, Box<ErrorEnvelope>> {
        request.validate().map_err(|_| {
            port_error(trace, "llm.web_search.request_invalid", Retryability::Never)
        })?;
        if cancellation.load(Ordering::Acquire) {
            return Err(port_error(
                trace,
                "llm.web_search.cancelled",
                Retryability::Never,
            ));
        }
        let started_at = Instant::now();
        let deadline = started_at
            .checked_add(ticket_timeout)
            .ok_or_else(|| port_error(trace, "llm.web_search.timeout", Retryability::Automatic))?;
        let search_id = format!(
            "llm-web-search-{}",
            self.request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let query_sha256 = web_search_query_sha256(&request.query);
        let start = LlmWebSearchTicketStartRequest {
            search_id: &search_id,
            request,
        };
        let started: LlmWebSearchTicketState = match self.web_search_exchange_until(
            actor_id,
            LLM_WEB_SEARCH_START_OPERATION,
            trace,
            &start,
            cancellation,
            deadline,
            &search_id,
            &query_sha256,
            started_at,
        ) {
            Ok(started) => started,
            Err(error) => {
                // The sidecar may have registered the ticket before the start
                // response was cancelled or lost, so every uncertain start is
                // followed by an idempotent best-effort cancellation.
                self.cancel_web_search_ticket(
                    actor_id,
                    trace,
                    &search_id,
                    &query_sha256,
                    started_at,
                );
                return Err(normalize_web_search_exchange_error(
                    trace,
                    error,
                    cancellation,
                    deadline,
                ));
            }
        };
        if started.search_id != search_id
            || !matches!(started.state.as_str(), "pending" | "succeeded" | "failed")
            || started.result.is_some()
        {
            trace_resource_index_e2e_web_search(
                "web_search_error",
                &search_id,
                &query_sha256,
                LLM_WEB_SEARCH_START_OPERATION,
                started_at,
                Some("llm.web_search.response_invalid"),
            );
            self.cancel_web_search_ticket(actor_id, trace, &search_id, &query_sha256, started_at);
            return Err(port_error(
                trace,
                "llm.web_search.response_invalid",
                Retryability::Never,
            ));
        }

        let mut poll_interval = LLM_WEB_SEARCH_INITIAL_POLL_INTERVAL;
        loop {
            if cancellation.load(Ordering::Acquire) {
                trace_resource_index_e2e_web_search(
                    "web_search_error",
                    &search_id,
                    &query_sha256,
                    LLM_WEB_SEARCH_CANCEL_OPERATION,
                    started_at,
                    Some("llm.web_search.cancelled"),
                );
                self.cancel_web_search_ticket(
                    actor_id,
                    trace,
                    &search_id,
                    &query_sha256,
                    started_at,
                );
                return Err(port_error(
                    trace,
                    "llm.web_search.cancelled",
                    Retryability::Never,
                ));
            }
            if Instant::now() >= deadline {
                trace_resource_index_e2e_web_search(
                    "web_search_timeout",
                    &search_id,
                    &query_sha256,
                    LLM_WEB_SEARCH_POLL_OPERATION,
                    started_at,
                    Some("llm.web_search.timeout"),
                );
                self.cancel_web_search_ticket(
                    actor_id,
                    trace,
                    &search_id,
                    &query_sha256,
                    started_at,
                );
                return Err(port_error(
                    trace,
                    "llm.web_search.timeout",
                    Retryability::Automatic,
                ));
            }
            let ticket = LlmWebSearchTicketRequest {
                search_id: &search_id,
            };
            let polled: LlmWebSearchTicketState = match self.web_search_exchange_until(
                actor_id,
                LLM_WEB_SEARCH_POLL_OPERATION,
                trace,
                &ticket,
                cancellation,
                deadline,
                &search_id,
                &query_sha256,
                started_at,
            ) {
                Ok(polled) => polled,
                Err(error) => {
                    self.cancel_web_search_ticket(
                        actor_id,
                        trace,
                        &search_id,
                        &query_sha256,
                        started_at,
                    );
                    return Err(normalize_web_search_exchange_error(
                        trace,
                        error,
                        cancellation,
                        deadline,
                    ));
                }
            };
            if polled.search_id != search_id {
                trace_resource_index_e2e_web_search(
                    "web_search_error",
                    &search_id,
                    &query_sha256,
                    LLM_WEB_SEARCH_POLL_OPERATION,
                    started_at,
                    Some("llm.web_search.response_invalid"),
                );
                self.cancel_web_search_ticket(
                    actor_id,
                    trace,
                    &search_id,
                    &query_sha256,
                    started_at,
                );
                return Err(port_error(
                    trace,
                    "llm.web_search.response_invalid",
                    Retryability::Never,
                ));
            }
            match polled.state.as_str() {
                "pending" if polled.result.is_none() => {
                    let Some(remaining) = remaining_until(deadline) else {
                        trace_resource_index_e2e_web_search(
                            "web_search_timeout",
                            &search_id,
                            &query_sha256,
                            LLM_WEB_SEARCH_POLL_OPERATION,
                            started_at,
                            Some("llm.web_search.timeout"),
                        );
                        self.cancel_web_search_ticket(
                            actor_id,
                            trace,
                            &search_id,
                            &query_sha256,
                            started_at,
                        );
                        return Err(port_error(
                            trace,
                            "llm.web_search.timeout",
                            Retryability::Automatic,
                        ));
                    };
                    std::thread::sleep(poll_interval.min(remaining));
                    poll_interval = next_web_search_poll_interval(poll_interval);
                }
                "succeeded" => {
                    let Some(result) = polled.result else {
                        trace_resource_index_e2e_web_search(
                            "web_search_error",
                            &search_id,
                            &query_sha256,
                            LLM_WEB_SEARCH_POLL_OPERATION,
                            started_at,
                            Some("llm.web_search.response_invalid"),
                        );
                        self.cancel_web_search_ticket(
                            actor_id,
                            trace,
                            &search_id,
                            &query_sha256,
                            started_at,
                        );
                        return Err(port_error(
                            trace,
                            "llm.web_search.response_invalid",
                            Retryability::Never,
                        ));
                    };
                    if result.validate().is_err() {
                        trace_resource_index_e2e_web_search(
                            "web_search_error",
                            &search_id,
                            &query_sha256,
                            LLM_WEB_SEARCH_POLL_OPERATION,
                            started_at,
                            Some("llm.web_search.response_invalid"),
                        );
                        self.cancel_web_search_ticket(
                            actor_id,
                            trace,
                            &search_id,
                            &query_sha256,
                            started_at,
                        );
                        return Err(port_error(
                            trace,
                            "llm.web_search.response_invalid",
                            Retryability::Never,
                        ));
                    }
                    return Ok(result);
                }
                _ => {
                    trace_resource_index_e2e_web_search(
                        "web_search_error",
                        &search_id,
                        &query_sha256,
                        LLM_WEB_SEARCH_POLL_OPERATION,
                        started_at,
                        Some("llm.web_search.response_invalid"),
                    );
                    self.cancel_web_search_ticket(
                        actor_id,
                        trace,
                        &search_id,
                        &query_sha256,
                        started_at,
                    );
                    return Err(port_error(
                        trace,
                        "llm.web_search.response_invalid",
                        Retryability::Never,
                    ));
                }
            }
        }
    }

    fn cancel_web_search_ticket(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        search_id: &str,
        query_sha256: &str,
        started_at: Instant,
    ) {
        let cleanup_deadline = web_search_cleanup_deadline();
        let request = LlmWebSearchTicketRequest { search_id };
        let cancellation = AtomicBool::new(false);
        let result = self.web_search_exchange_until::<_, LlmWebSearchTicketCancellation>(
            actor_id,
            LLM_WEB_SEARCH_CANCEL_OPERATION,
            trace,
            &request,
            &cancellation,
            cleanup_deadline,
            search_id,
            query_sha256,
            started_at,
        );
        if let Ok(result) = result
            && (result.search_id != search_id || !result.accepted)
        {
            trace_resource_index_e2e_web_search(
                "web_search_error",
                search_id,
                query_sha256,
                LLM_WEB_SEARCH_CANCEL_OPERATION,
                started_at,
                Some("llm.web_search.response_invalid"),
            );
        }
    }

    pub(crate) fn submit_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<LlmToolboxSubmission, Box<ErrorEnvelope>> {
        request
            .validate_external()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        trace_resource_index_e2e_submit(actor_id, request);
        let result: LlmToolboxSubmission = self.exchange_job(
            Some(actor_id),
            LLM_TOOLBOX_SUBMIT_OPERATION,
            trace,
            request,
            &request.job_id,
            &request.step_id,
        )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    /// Trusted desktop gateway entry used only after the public request was
    /// validated and host asset handles were resolved into a private manifest.
    pub(crate) fn submit_host_resolved_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmToolboxSubmitRequest,
        origin: &serde_json::Value,
    ) -> Result<LlmToolboxSubmission, Box<ErrorEnvelope>> {
        let mut payload = serde_json::to_value(request)
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        payload
            .as_object_mut()
            .ok_or_else(|| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?
            .insert(WORKBENCH_ORIGIN_FIELD.to_owned(), origin.clone());
        let result: LlmToolboxSubmission = self.exchange_job(
            Some(actor_id),
            LLM_TOOLBOX_SUBMIT_OPERATION,
            trace,
            &payload,
            &request.job_id,
            &request.step_id,
        )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    pub(crate) fn route_catalog_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmToolboxRouteCatalogRequest,
    ) -> Result<LlmToolboxRouteCatalogSnapshot, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let result: LlmToolboxRouteCatalogSnapshot = self.exchange(
            Some(actor_id),
            LLM_TOOLBOX_ROUTE_CATALOG_OPERATION,
            trace,
            request,
        )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    pub fn submit_run_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunSubmitRequest,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        self.submit_run_for_actor_with_origin(
            actor_id,
            trace,
            request,
            &serde_json::json!({
                "kind": "workbench",
                "source_id": "llm_workbench",
                "display_label": "LLM 工作台",
            }),
        )
    }

    pub(crate) fn submit_run_for_actor_with_origin(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunSubmitRequest,
        origin: &serde_json::Value,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        request.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        let mut payload = serde_json::to_value(request).map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        payload
            .as_object_mut()
            .ok_or_else(|| {
                port_error(
                    trace,
                    "llm.workbench.run_request_invalid",
                    Retryability::Never,
                )
            })?
            .insert(WORKBENCH_ORIGIN_FIELD.to_owned(), origin.clone());
        let (cancellation, _exchange_guard) = self.begin_run_exchange(trace, &request.run_id)?;
        let result: LlmWorkbenchRunSnapshot = self.exchange_with_cancellation(
            Some(actor_id),
            LLM_WORKBENCH_RUN_SUBMIT_OPERATION,
            trace,
            &payload,
            cancellation.as_ref(),
        )?;
        result.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_response_invalid",
                Retryability::Never,
            )
        })?;
        Ok(result)
    }

    #[allow(
        dead_code,
        reason = "Retained actor-pinned host managed-run compatibility adapter; the run API is deferred."
    )]
    pub(crate) fn submit_run_host_resolved_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunSubmitRequest,
        resolved_asset_bindings: &serde_json::Value,
        origin: &serde_json::Value,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        request.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        if !resolved_asset_bindings.is_array() {
            return Err(port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            ));
        }
        let mut payload = serde_json::to_value(request).map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        payload
            .as_object_mut()
            .ok_or_else(|| {
                port_error(
                    trace,
                    "llm.workbench.run_request_invalid",
                    Retryability::Never,
                )
            })?
            .insert(
                LLM_TOOLBOX_RESOLVED_ASSET_BINDINGS_KEY.to_owned(),
                resolved_asset_bindings.clone(),
            );
        payload
            .as_object_mut()
            .expect("run submit payload was checked as an object")
            .insert(WORKBENCH_ORIGIN_FIELD.to_owned(), origin.clone());
        let (cancellation, _exchange_guard) = self.begin_run_exchange(trace, &request.run_id)?;
        let result: LlmWorkbenchRunSnapshot = self.exchange_with_cancellation(
            Some(actor_id),
            LLM_WORKBENCH_RUN_SUBMIT_OPERATION,
            trace,
            &payload,
            cancellation.as_ref(),
        )?;
        result.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_response_invalid",
                Retryability::Never,
            )
        })?;
        Ok(result)
    }

    /// Stage 1-only submit path. The protected context is serialized into the
    /// authenticated sidecar request but remains outside the public run
    /// contract, public snapshot, provider input and desktop logs.
    pub(crate) fn submit_stage1_run_with_background_host_route_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunSubmitRequest,
        context: &ResourceStage1ToolContext,
        handler: LlmWorkbenchBackgroundHostRequestHandler,
    ) -> Result<(LlmWorkbenchRunSnapshot, LlmWorkbenchBackgroundHostRoute), Box<ErrorEnvelope>>
    {
        request.validate_stage1_direct().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        context.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        if context.public_run_id != request.run_id {
            return Err(port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            ));
        }
        let mut payload = serde_json::to_value(request).map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        let object = payload.as_object_mut().ok_or_else(|| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        object.insert(
            TOOL_PACKAGE_HOST_CONTEXT_FIELD.to_owned(),
            serde_json::to_value(context)
                .map(|protected_context| {
                    serde_json::json!({
                        "protected_context": protected_context,
                        "exposure_scopes": [
                            format!(
                                "resource.stage1.{}",
                                match context.stage {
                                    ResourceStage1RunBindingStage::Boundary => "boundary",
                                    ResourceStage1RunBindingStage::Research => "research",
                                    ResourceStage1RunBindingStage::Verification => "verification",
                                }
                            )
                        ],
                    })
                })
                .map_err(|_| {
                    port_error(
                        trace,
                        "llm.workbench.run_request_invalid",
                        Retryability::Never,
                    )
                })?,
        );
        insert_trusted_workbench_origin(
            object,
            "resource_stage",
            "resource_stage1",
            "资源管理器：第一阶段索引",
        );
        self.run_operation_with_background_host_route_for_actor(
            actor_id,
            LLM_WORKBENCH_RUN_SUBMIT_OPERATION,
            trace,
            payload,
            &request.run_id,
            handler,
        )
    }

    /// Submits one fresh Stage 2 tool-package run and registers the exact
    /// protected context as the host gateway authority for that run.
    pub(crate) fn submit_stage2_run_with_background_host_route_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunSubmitRequest,
        context: &ResourceStage2ToolTrustedContext,
        handler: LlmWorkbenchBackgroundHostRequestHandler,
    ) -> Result<(LlmWorkbenchRunSnapshot, LlmWorkbenchBackgroundHostRoute), Box<ErrorEnvelope>>
    {
        request.validate_stage2_direct().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        context.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        if context.run_id != request.run_id || context.owner_id != actor_id {
            return Err(port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            ));
        }
        let baidu_baike_configured =
            crate::baidu_baike_credentials::baidu_baike_credential_configured_for_owner(
                &context.owner_id,
            );
        let mut payload = serde_json::to_value(request).map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        let object = payload.as_object_mut().ok_or_else(|| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        object.insert(
            TOOL_PACKAGE_HOST_CONTEXT_FIELD.to_owned(),
            serde_json::to_value(serde_json::json!({
                "protected_context": context,
                "exposure_scopes": resource_stage2_exposure_scopes(context, baidu_baike_configured),
            }))
            .map_err(|_| {
                port_error(
                    trace,
                    "llm.workbench.run_request_invalid",
                    Retryability::Never,
                )
            })?,
        );
        insert_trusted_workbench_origin(
            object,
            "resource_stage",
            "resource_stage2",
            "资源管理器：第二阶段索引",
        );
        self.run_operation_with_background_host_route_for_actor(
            actor_id,
            LLM_WORKBENCH_RUN_SUBMIT_OPERATION,
            trace,
            payload,
            &request.run_id,
            handler,
        )
    }

    /// Submits one Stage 3 semantic-authoring or verification run. The exact
    /// package digest and the complete host-only authority context are checked
    /// before the sidecar receives the request.
    pub(crate) fn submit_stage3_run_with_background_host_route_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunSubmitRequest,
        context: &ResourceStage3ToolTrustedContext,
        handler: LlmWorkbenchBackgroundHostRequestHandler,
    ) -> Result<(LlmWorkbenchRunSnapshot, LlmWorkbenchBackgroundHostRoute), Box<ErrorEnvelope>>
    {
        let payload = stage3_tool_package_submit_payload(request, context).map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        self.run_operation_with_background_host_route_for_actor(
            actor_id,
            LLM_WORKBENCH_RUN_SUBMIT_OPERATION,
            trace,
            payload,
            &request.run_id,
            handler,
        )
    }

    /// Recreates a missing Stage 3 Workbench run from one already-persisted
    /// frozen session. Unlike ordinary submission, this private recovery path
    /// accepts an installed legacy package only when the complete session,
    /// request and host-only context binding match exactly.
    pub(crate) fn resubmit_frozen_stage3_run_with_background_host_route_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunSubmitRequest,
        context: &ResourceStage3ToolTrustedContext,
        session: &ResourceStage3Session,
        handler: LlmWorkbenchBackgroundHostRequestHandler,
    ) -> Result<(LlmWorkbenchRunSnapshot, LlmWorkbenchBackgroundHostRoute), Box<ErrorEnvelope>>
    {
        if actor_id != session.owner_id {
            return Err(port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            ));
        }
        let payload = frozen_stage3_tool_package_submit_payload(request, context, session)
            .map_err(|_| {
                port_error(
                    trace,
                    "llm.workbench.run_request_invalid",
                    Retryability::Never,
                )
            })?;
        self.run_operation_with_background_host_route_for_actor(
            actor_id,
            LLM_WORKBENCH_RUN_SUBMIT_OPERATION,
            trace,
            payload,
            &request.run_id,
            handler,
        )
    }

    pub(crate) fn recover_stage3_run_with_background_host_route_for_actor(
        &self,
        actor_id: &str,
        operation: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunReference,
        handler: LlmWorkbenchBackgroundHostRequestHandler,
    ) -> Result<(LlmWorkbenchRunSnapshot, LlmWorkbenchBackgroundHostRoute), Box<ErrorEnvelope>>
    {
        self.recover_stage1_run_with_background_host_route_for_actor(
            actor_id, operation, trace, request, handler,
        )
    }

    /// Rebinds a persisted Stage 1 private context to the current desktop
    /// request, then performs `llm.run.get` or `llm.run.cancel` without a new
    /// submit. The returned route is retained only while the run is active.
    pub(crate) fn recover_stage1_run_with_background_host_route_for_actor(
        &self,
        actor_id: &str,
        operation: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunReference,
        handler: LlmWorkbenchBackgroundHostRequestHandler,
    ) -> Result<(LlmWorkbenchRunSnapshot, LlmWorkbenchBackgroundHostRoute), Box<ErrorEnvelope>>
    {
        if !matches!(
            operation,
            LLM_WORKBENCH_RUN_GET_OPERATION | LLM_WORKBENCH_RUN_CANCEL_OPERATION
        ) {
            return Err(port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            ));
        }
        request.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        let payload = serde_json::to_value(request).map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        self.run_operation_with_background_host_route_for_actor(
            actor_id,
            operation,
            trace,
            payload,
            &request.run_id,
            handler,
        )
    }

    fn run_operation_with_background_host_route_for_actor(
        &self,
        actor_id: &str,
        operation: &str,
        trace: &TraceContext,
        payload: serde_json::Value,
        expected_run_id: &str,
        handler: LlmWorkbenchBackgroundHostRequestHandler,
    ) -> Result<(LlmWorkbenchRunSnapshot, LlmWorkbenchBackgroundHostRoute), Box<ErrorEnvelope>>
    {
        let parent_request_id = format!(
            "llm-workbench-host-{}",
            self.request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let route = LlmWorkbenchBackgroundHostRoute {
            parent_request_id: parent_request_id.clone(),
        };
        let (cancellation, _exchange_guard) = self.begin_run_exchange(trace, expected_run_id)?;
        let mut inner = self.inner.lock().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            )
        })?;
        let active = inner.active.as_mut().ok_or_else(|| {
            port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            )
        })?;
        if active.person_id != actor_id {
            return Err(port_error(
                trace,
                "llm.workbench.identity_changed",
                Retryability::Never,
            ));
        }
        active
            .manager
            .register_background_host_request_handler(parent_request_id.clone(), {
                let handler = Arc::clone(&handler);
                move |host_request| handler(host_request)
            })
            .map_err(|error| request_port_error(trace, &error))?;

        // The task is allowed to invoke a fixed tool before its submit response
        // returns. Feed that first request through the same protected handler;
        // later requests are dispatched by the manager's background drain.
        let immediate_handler = Arc::clone(&handler);
        let result = active.manager.execute_request_with_host_gateway(
            parent_request_id.clone(),
            workbench_sidecar_operation(operation).to_owned(),
            trace.clone(),
            payload,
            cancellation.as_ref(),
            (|_| {}, move |host_request| immediate_handler(host_request)),
        );
        let value = match result {
            Ok(value) => value,
            Err(error) => {
                active
                    .manager
                    .unregister_background_host_request_handler(&route.parent_request_id);
                return Err(request_port_error(trace, &error));
            }
        };
        let snapshot: LlmWorkbenchRunSnapshot = match serde_json::from_value(value) {
            Ok(snapshot) => snapshot,
            Err(_) => {
                active
                    .manager
                    .unregister_background_host_request_handler(&route.parent_request_id);
                return Err(port_error(
                    trace,
                    "llm.workbench.run_response_invalid",
                    Retryability::Never,
                ));
            }
        };
        if snapshot.validate().is_err() || snapshot.run_id != expected_run_id {
            active
                .manager
                .unregister_background_host_request_handler(&route.parent_request_id);
            return Err(port_error(
                trace,
                "llm.workbench.run_response_invalid",
                Retryability::Never,
            ));
        }
        Ok((snapshot, route))
    }

    /// Releases an internal long-task host route once its binding has reached
    /// a terminal state. It is intentionally idempotent so process restart,
    /// cancellation and a normal completion race cannot retain an authority.
    pub(crate) fn unregister_background_host_route_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        route: &LlmWorkbenchBackgroundHostRoute,
    ) -> Result<bool, Box<ErrorEnvelope>> {
        let mut inner = self.inner.lock().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            )
        })?;
        let Some(active) = inner.active.as_mut() else {
            return Ok(false);
        };
        if active.person_id != actor_id {
            return Ok(false);
        }
        Ok(active
            .manager
            .unregister_background_host_request_handler(&route.parent_request_id))
    }

    /// Returns the current sidecar process identity for one active actor.
    ///
    /// Long-running fixed-tool routes are process-local. A direct Stage 1
    /// adapter records this value alongside its in-memory authority and treats
    /// a changed or missing process as a lost authority, instead of attempting
    /// to reuse a token after the sidecar has restarted. This stays private to
    /// the desktop bridge and is not part of `llm.run.*`.
    pub(crate) fn sidecar_process_id_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
    ) -> Result<Option<u32>, Box<ErrorEnvelope>> {
        let inner = self.inner.lock().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            )
        })?;
        let Some(active) = inner.active.as_ref() else {
            return Ok(None);
        };
        if active.person_id != actor_id {
            return Ok(None);
        }
        Ok(active.manager.snapshot().operating_system_pid)
    }

    pub fn get_run_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunReference,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        self.run_reference_operation_for_actor(
            actor_id,
            LLM_WORKBENCH_RUN_GET_OPERATION,
            trace,
            request,
        )
    }

    pub(crate) fn get_run_for_actor_until(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunReference,
        deadline: Instant,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        request.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        let result: LlmWorkbenchRunSnapshot = self.exchange_with_cancellation_until(
            Some(actor_id),
            LLM_WORKBENCH_RUN_GET_OPERATION,
            trace,
            request,
            &AtomicBool::new(false),
            deadline,
        )?;
        result.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_response_invalid",
                Retryability::Never,
            )
        })?;
        if result.run_id != request.run_id {
            return Err(port_error(
                trace,
                "llm.workbench.run_response_invalid",
                Retryability::Never,
            ));
        }
        Ok(result)
    }

    pub fn list_runs_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunListRequest,
    ) -> Result<LlmWorkbenchRunListResult, Box<ErrorEnvelope>> {
        request.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_list_request_invalid",
                Retryability::Never,
            )
        })?;
        let result: LlmWorkbenchRunListResult = self.exchange(
            Some(actor_id),
            LLM_WORKBENCH_RUN_LIST_OPERATION,
            trace,
            request,
        )?;
        result.validate(request.limit).map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_list_response_invalid",
                Retryability::Never,
            )
        })?;
        Ok(result)
    }

    pub fn cancel_run_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunReference,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        self.run_reference_operation_for_actor(
            actor_id,
            LLM_WORKBENCH_RUN_CANCEL_OPERATION,
            trace,
            request,
        )
    }

    pub(crate) fn cancel_run_for_actor_until(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunReference,
        deadline: Instant,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        request.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        let result: LlmWorkbenchRunSnapshot = self.exchange_with_cancellation_until(
            Some(actor_id),
            LLM_WORKBENCH_RUN_CANCEL_OPERATION,
            trace,
            request,
            &AtomicBool::new(false),
            deadline,
        )?;
        result.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_response_invalid",
                Retryability::Never,
            )
        })?;
        if result.run_id != request.run_id {
            return Err(port_error(
                trace,
                "llm.workbench.run_response_invalid",
                Retryability::Never,
            ));
        }
        Ok(result)
    }

    fn run_reference_operation_for_actor(
        &self,
        actor_id: &str,
        operation: &str,
        trace: &TraceContext,
        request: &LlmWorkbenchRunReference,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        request.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_request_invalid",
                Retryability::Never,
            )
        })?;
        let result: LlmWorkbenchRunSnapshot =
            self.exchange(Some(actor_id), operation, trace, request)?;
        result.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.run_response_invalid",
                Retryability::Never,
            )
        })?;
        if result.run_id != request.run_id {
            return Err(port_error(
                trace,
                "llm.workbench.run_response_invalid",
                Retryability::Never,
            ));
        }
        Ok(result)
    }

    pub(crate) fn resolve_route_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmToolboxRouteRequest,
    ) -> Result<LlmToolboxRoute, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let result: LlmToolboxRoute = self.exchange(
            Some(actor_id),
            LLM_TOOLBOX_RESOLVE_ROUTE_OPERATION,
            trace,
            request,
        )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    pub(crate) fn poll_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        let result = self.job_operation_for_actor(
            actor_id,
            LLM_TOOLBOX_POLL_OPERATION,
            trace,
            job_ref,
            true,
        )?;
        trace_resource_index_e2e_result("poll_result", actor_id, &result);
        Ok(result)
    }

    /// Returns the trusted sidecar payload before the host converts private
    /// `_resolved_artifacts` into public opaque artifact handles.
    pub(crate) fn poll_host_resolved_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        job_ref
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.job_ref_invalid", Retryability::Never))?;
        self.exchange_job(
            Some(actor_id),
            LLM_TOOLBOX_POLL_OPERATION,
            trace,
            job_ref,
            &job_ref.job_id,
            &job_ref.step_id,
        )
    }

    pub(crate) fn cancel_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        self.cancel_for_actor_with_timeout(actor_id, trace, job_ref, LLM_JOB_CANCEL_TIMEOUT)
    }

    pub(crate) fn cancel_host_resolved_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        job_ref
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.job_ref_invalid", Retryability::Never))?;
        self.interrupt_job_exchanges(job_ref);
        let cancellation = AtomicBool::new(false);
        self.exchange_with_cancellation_until(
            Some(actor_id),
            LLM_TOOLBOX_CANCEL_OPERATION,
            trace,
            job_ref,
            &cancellation,
            Instant::now() + LLM_JOB_CANCEL_TIMEOUT,
        )
    }

    pub(crate) fn release_research_session_for_actor(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        request: &LlmToolboxReleaseSessionRequest,
    ) -> Result<LlmToolboxReleaseSessionResult, Box<ErrorEnvelope>> {
        request.validate().map_err(|_| {
            port_error(
                trace,
                "llm.workbench.release_session_request_invalid",
                Retryability::Never,
            )
        })?;
        let result: LlmToolboxReleaseSessionResult = self.exchange(
            Some(actor_id),
            LLM_TOOLBOX_RELEASE_SESSION_OPERATION,
            trace,
            request,
        )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        if result.job_id != request.job_id {
            return Err(port_error(
                trace,
                "llm.workbench.response_invalid",
                Retryability::Never,
            ));
        }
        Ok(result)
    }

    fn cancel_for_actor_with_timeout(
        &self,
        actor_id: &str,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
        timeout: Duration,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        let result = self.cancel_job_with_timeout(Some(actor_id), trace, job_ref, timeout)?;
        trace_resource_index_e2e_result("cancel_result", actor_id, &result);
        Ok(result)
    }

    fn cancel_job_with_timeout(
        &self,
        actor_id: Option<&str>,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
        timeout: Duration,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        job_ref
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.job_ref_invalid", Retryability::Never))?;
        self.interrupt_job_exchanges(job_ref);
        let cancellation = AtomicBool::new(false);
        let result: LlmToolboxPollResult = self.exchange_with_cancellation_until(
            actor_id,
            LLM_TOOLBOX_CANCEL_OPERATION,
            trace,
            job_ref,
            &cancellation,
            Instant::now() + timeout,
        )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    fn job_operation_for_actor(
        &self,
        actor_id: &str,
        operation: &str,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
        track_exchange: bool,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        job_ref
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.job_ref_invalid", Retryability::Never))?;
        let result: LlmToolboxPollResult = if track_exchange {
            self.exchange_job(
                Some(actor_id),
                operation,
                trace,
                job_ref,
                &job_ref.job_id,
                &job_ref.step_id,
            )?
        } else {
            self.exchange(Some(actor_id), operation, trace, job_ref)?
        };
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }
}

impl LlmWorkbenchOcrPort for ActorScopedLlmWorkbenchOcrPort {
    fn ocr_catalog(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrCatalogRequest,
    ) -> Result<LlmWorkbenchOcrCatalogSnapshot, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let cancellation = AtomicBool::new(false);
        let result: LlmWorkbenchOcrCatalogSnapshot =
            self.runtime.exchange_with_cancellation_until(
                Some(&self.actor_id),
                LLM_WORKBENCH_OCR_CATALOG_OPERATION,
                trace,
                request,
                &cancellation,
                // A cold PP-OCR capability probe imports the packaged Paddle
                // runtime and has a bounded 120-second model-owned budget.
                // Managed sidecar requests remain capped at 180 seconds.
                Instant::now() + Duration::from_secs(135),
            )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    fn ocr_task_start(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrTaskStartRequest,
    ) -> Result<LlmWorkbenchOcrTaskSnapshot, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let cancellation = AtomicBool::new(false);
        let result: LlmWorkbenchOcrTaskSnapshot = self.runtime.exchange_with_cancellation_until(
            Some(&self.actor_id),
            LLM_WORKBENCH_OCR_TASK_START_OPERATION,
            trace,
            request,
            &cancellation,
            Instant::now() + Duration::from_secs(60),
        )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    fn ocr_task_status(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrTaskReference,
    ) -> Result<LlmWorkbenchOcrTaskSnapshot, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let cancellation = AtomicBool::new(false);
        let result: LlmWorkbenchOcrTaskSnapshot = self.runtime.exchange_with_cancellation_until(
            Some(&self.actor_id),
            LLM_WORKBENCH_OCR_TASK_STATUS_OPERATION,
            trace,
            request,
            &cancellation,
            Instant::now() + Duration::from_secs(30),
        )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    fn ocr_task_list(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrTaskListRequest,
    ) -> Result<LlmWorkbenchOcrTaskListSnapshot, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let cancellation = AtomicBool::new(false);
        let result: LlmWorkbenchOcrTaskListSnapshot =
            self.runtime.exchange_with_cancellation_until(
                Some(&self.actor_id),
                LLM_WORKBENCH_OCR_TASK_LIST_OPERATION,
                trace,
                request,
                &cancellation,
                Instant::now() + Duration::from_secs(30),
            )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    fn ocr_task_cancel(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrTaskCancelRequest,
    ) -> Result<LlmWorkbenchOcrTaskSnapshot, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let cancellation = AtomicBool::new(false);
        let result: LlmWorkbenchOcrTaskSnapshot = self.runtime.exchange_with_cancellation_until(
            Some(&self.actor_id),
            LLM_WORKBENCH_OCR_TASK_CANCEL_OPERATION,
            trace,
            request,
            &cancellation,
            Instant::now() + Duration::from_secs(30),
        )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    fn ocr_task_result(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrTaskReference,
    ) -> Result<LlmWorkbenchOcrExecutionResult, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let cancellation = AtomicBool::new(false);
        let result: LlmWorkbenchOcrExecutionResult =
            self.runtime.exchange_with_cancellation_until(
                Some(&self.actor_id),
                LLM_WORKBENCH_OCR_TASK_RESULT_OPERATION,
                trace,
                request,
                &cancellation,
                Instant::now() + Duration::from_secs(30),
            )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    fn ocr_policy_update(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrPolicyUpdateRequest,
    ) -> Result<LlmWorkbenchOcrModelDescriptor, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let cancellation = AtomicBool::new(false);
        let result: LlmWorkbenchOcrModelDescriptor =
            self.runtime.exchange_with_cancellation_until(
                Some(&self.actor_id),
                LLM_WORKBENCH_OCR_POLICY_UPDATE_OPERATION,
                trace,
                request,
                &cancellation,
                Instant::now() + Duration::from_secs(30),
            )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }
}

impl LlmRuntimePort for DesktopLlmWorkbenchState {
    fn resolve_route(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxRouteRequest,
    ) -> Result<LlmToolboxRoute, Box<ErrorEnvelope>> {
        self.runtime_bridge().resolve_route(trace, request)
    }

    fn submit(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<LlmToolboxSubmission, Box<ErrorEnvelope>> {
        self.runtime_bridge().submit(trace, request)
    }

    fn poll(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        self.runtime_bridge().poll(trace, job_ref)
    }

    fn cancel(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        self.runtime_bridge().cancel(trace, job_ref)
    }
}

impl LlmRouteCatalogPort for DesktopLlmWorkbenchState {
    fn route_catalog(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxRouteCatalogRequest,
    ) -> Result<LlmToolboxRouteCatalogSnapshot, Box<ErrorEnvelope>> {
        self.runtime_bridge().route_catalog(trace, request)
    }
}

impl LlmRuntimePort for DesktopLlmWorkbenchRuntimeBridge {
    fn resolve_route(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxRouteRequest,
    ) -> Result<LlmToolboxRoute, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let result: LlmToolboxRoute =
            self.exchange(None, LLM_TOOLBOX_RESOLVE_ROUTE_OPERATION, trace, request)?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    fn submit(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<LlmToolboxSubmission, Box<ErrorEnvelope>> {
        request
            .validate_external()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let result: LlmToolboxSubmission = self.exchange_job(
            None,
            LLM_TOOLBOX_SUBMIT_OPERATION,
            trace,
            request,
            &request.job_id,
            &request.step_id,
        )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    fn poll(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        let result: LlmToolboxPollResult = self.exchange_job(
            None,
            LLM_TOOLBOX_POLL_OPERATION,
            trace,
            job_ref,
            &job_ref.job_id,
            &job_ref.step_id,
        )?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }

    fn cancel(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        self.cancel_job_with_timeout(None, trace, job_ref, LLM_JOB_CANCEL_TIMEOUT)
    }
}

impl LlmRouteCatalogPort for DesktopLlmWorkbenchRuntimeBridge {
    fn route_catalog(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxRouteCatalogRequest,
    ) -> Result<LlmToolboxRouteCatalogSnapshot, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| port_error(trace, "llm.workbench.request_invalid", Retryability::Never))?;
        let result: LlmToolboxRouteCatalogSnapshot =
            self.exchange(None, LLM_TOOLBOX_ROUTE_CATALOG_OPERATION, trace, request)?;
        result.validate().map_err(|_| {
            port_error(trace, "llm.workbench.response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }
}

impl Drop for DesktopLlmWorkbenchState {
    fn drop(&mut self) {
        interrupt_all_job_exchanges(&self.active_job_exchanges);
        interrupt_all_run_exchanges(&self.active_run_exchanges);
        if let Ok(mut inner) = self.inner.lock()
            && let Some(active) = inner.active.as_mut()
            && active.manager.snapshot().phase != ProcessPhase::Stopped
        {
            let _ = active.manager.stop(StopReason::ApplicationShutdown);
        }
    }
}

fn valid_person_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && value.bytes().any(|byte| byte != b'0')
}

fn channel_cache_sidecar_payload(operation: &str) -> serde_json::Value {
    serde_json::json!({"schema_version": "2.0", "operation": operation})
}

fn map_error(error: &ManagedSidecarError) -> &'static str {
    if let Some(code) = error
        .failure_code()
        .and_then(provider_management_failure_code)
    {
        return code;
    }
    match error.kind() {
        ManagedSidecarErrorKind::InvalidProfile => "llm.workbench.profile_invalid",
        ManagedSidecarErrorKind::InvalidPath => "llm.workbench.path_invalid",
        ManagedSidecarErrorKind::InvalidStartupArgument => "llm.workbench.startup_argument_invalid",
        ManagedSidecarErrorKind::InvalidHostRequestRoute => "llm.workbench.host_route_invalid",
        ManagedSidecarErrorKind::HostRequestRouteAlreadyRegistered => {
            "llm.workbench.host_route_duplicate"
        }
        ManagedSidecarErrorKind::HostRequestRouteLimitExceeded => "llm.workbench.host_route_limit",
        ManagedSidecarErrorKind::RuntimeUnavailable => "llm.workbench.runtime_unavailable",
        ManagedSidecarErrorKind::DataRootUnavailable => "llm.workbench.data_root_unavailable",
        ManagedSidecarErrorKind::RandomUnavailable => "llm.workbench.random_unavailable",
        ManagedSidecarErrorKind::StartupFailed => "llm.workbench.startup_failed",
        ManagedSidecarErrorKind::ProcessContainmentFailed => {
            "llm.workbench.process_containment_failed"
        }
        ManagedSidecarErrorKind::NotRunning => "llm.workbench.not_running",
        ManagedSidecarErrorKind::AuthenticationFailed => "llm.workbench.authentication_failed",
        ManagedSidecarErrorKind::ProtocolFailed => "llm.workbench.protocol_failed",
        ManagedSidecarErrorKind::ProtocolTimedOut
        | ManagedSidecarErrorKind::HealthCheckTimedOut => "llm.workbench.protocol_timed_out",
        ManagedSidecarErrorKind::ProtocolDisconnected => "llm.workbench.protocol_disconnected",
        ManagedSidecarErrorKind::ProtocolFrameTooLarge => "llm.workbench.protocol_frame_too_large",
        ManagedSidecarErrorKind::HealthCheckFailed => "llm.workbench.health_failed",
        ManagedSidecarErrorKind::BootstrapProtocolMismatch => {
            "llm.workbench.bootstrap_protocol_mismatch"
        }
        ManagedSidecarErrorKind::BootstrapStateInvalid => "llm.workbench.bootstrap_state_invalid",
        ManagedSidecarErrorKind::BootstrapControlUnavailable => {
            "llm.workbench.bootstrap_control_unavailable"
        }
        ManagedSidecarErrorKind::BootstrapControlInvalidState => {
            "llm.workbench.bootstrap_control_invalid_state"
        }
        ManagedSidecarErrorKind::BootstrapControlRejected => {
            "llm.workbench.bootstrap_control_rejected"
        }
        ManagedSidecarErrorKind::BootstrapControlProtocolInvalid => {
            "llm.workbench.bootstrap_control_protocol_invalid"
        }
        ManagedSidecarErrorKind::ReservedOperation => "llm.workbench.protocol_failed",
        ManagedSidecarErrorKind::RuntimeNotReady => "llm.workbench.not_ready",
        ManagedSidecarErrorKind::RequestCancelled => "llm.workbench.request_cancelled",
        ManagedSidecarErrorKind::RequestFailed => "llm.workbench.request_failed",
        ManagedSidecarErrorKind::RequestTimedOut => "llm.workbench.request_timed_out",
        ManagedSidecarErrorKind::ShutdownFailed => "llm.workbench.shutdown_failed",
        ManagedSidecarErrorKind::ShutdownTimedOut => "llm.workbench.shutdown_timed_out",
        ManagedSidecarErrorKind::ProcessIdMismatch => "llm.workbench.process_id_mismatch",
    }
}

fn workbench_interactive_support_code(code: &str) -> Option<&'static str> {
    const CODES: &[&str] = &[
        "llm.interactive.request_invalid", "llm.interactive.authority_unavailable", "llm.interactive.scope_denied",
        "llm.interactive.runtime_unavailable", "llm.interactive.operation_failed", "llm.interactive.model_unavailable",
        "llm.interactive.context_unconfirmed",
    ];
    CODES.iter().copied().find(|known| *known == code)
}

pub(crate) fn provider_management_failure_code(code: &str) -> Option<&'static str> {
    const MANAGEMENT_DETAIL_CODES: &[&str] = &[
        "llm.workbench.chat_unconfigured",
        "llm.workbench.channels.cancelled",
        "llm.workbench.channels.recovering",
        "llm.workbench.channels.unavailable",
        "llm.workbench.channels.refresh_changed",
        "llm.workbench.channels.revoked",
        "llm.workbench.channels.state_unavailable",
        "llm.workbench.request_invalid",
        "llm.workbench.operation_failed",
        "llm.workbench.operation_forbidden",
        "llm.workbench.runtime_not_started",
        "llm.workbench.providers.models_required",
        "llm.workbench.providers.model_invalid",
        "llm.workbench.providers.models_duplicate",
        "llm.workbench.providers.base_url_invalid",
        "llm.workbench.providers.base_url_insecure",
        "llm.workbench.providers.adapter_unsupported",
        "llm.workbench.providers.authentication_invalid",
        "llm.workbench.providers.concurrency_invalid",
        "llm.workbench.providers.channel_invalid",
        "llm.workbench.providers.credential_invalid",
        "llm.workbench.providers.credential_required",
        "llm.workbench.providers.credential_not_supported",
        "llm.workbench.providers.auth_kind_immutable",
        "llm.workbench.providers.system_managed",
        "llm.workbench.providers.channel_not_found",
        "llm.workbench.providers.receipt_capacity_exhausted",
        "llm.workbench.web.persisted_rebuild_failed",
        "llm.workbench.web.request_invalid",
        "llm.workbench.ocr.request_invalid",
        "llm.workbench.ocr.store_unavailable",
        "llm.workbench.ocr.policy_store_unavailable",
        "llm.workbench.ocr.model_snapshot_unavailable",
        "llm.workbench.ocr.runtime_not_started",
        "llm.workbench.ocr.model_unavailable",
        "llm.workbench.ocr.model_preparing",
        "llm.workbench.ocr.probe_required",
        "llm.workbench.ocr.worker_unavailable",
        "llm.workbench.ocr.probe_response_invalid",
        "llm.workbench.ocr.probe_identity_mismatch",
        "llm.workbench.ocr.model_snapshot_changed",
        "llm.workbench.ocr.probe_failed",
        "llm.workbench.ocr.operation_failed",
    ];
    if let Some(known) = MANAGEMENT_DETAIL_CODES.iter().find(|known| **known == code) {
        return Some(*known);
    }
    match code {
        "llm.workbench.providers.request_invalid" => {
            Some("llm.workbench.providers.request_invalid")
        }
        "llm.workbench.providers.unavailable" => Some("llm.workbench.providers.unavailable"),
        "llm.workbench.providers.active_tasks" => Some("llm.workbench.providers.active_tasks"),
        "llm.workbench.providers.revision_conflict" => {
            Some("llm.workbench.providers.revision_conflict")
        }
        "llm.workbench.providers.credential_conflict" => {
            Some("llm.workbench.providers.credential_conflict")
        }
        "llm.workbench.providers.idempotency_conflict" => {
            Some("llm.workbench.providers.idempotency_conflict")
        }
        "llm.workbench.providers.settings_conflict" => {
            Some("llm.workbench.providers.settings_conflict")
        }
        "llm.workbench.providers.nonchat_unsupported" => {
            Some("llm.workbench.providers.nonchat_unsupported")
        }
        "llm.workbench.providers.partial_commit" => Some("llm.workbench.providers.partial_commit"),
        "llm.workbench.providers.rebuild_failed" => Some("llm.workbench.providers.rebuild_failed"),
        "llm.workbench.providers.operation_failed" => {
            Some("llm.workbench.providers.operation_failed")
        }
        "llm.workbench.settings.request_invalid" => Some("llm.workbench.settings.request_invalid"),
        "llm.workbench.child_model_notes.conflict" => Some("llm.workbench.child_model_notes.conflict"),
        "llm.workbench.child_model_notes.unavailable" => Some("llm.workbench.child_model_notes.unavailable"),
        "llm.workbench.child_model_notes.request_invalid" => Some("llm.workbench.child_model_notes.request_invalid"),
        "llm.workbench.web.unavailable" => Some("llm.workbench.web.unavailable"),
        "llm.workbench.web.active_tasks" => Some("llm.workbench.web.active_tasks"),
        "llm.workbench.web.settings_conflict" => Some("llm.workbench.web.settings_conflict"),
        "llm.workbench.web.credential_conflict" => Some("llm.workbench.web.credential_conflict"),
        "llm.workbench.web.credential_not_supported" => {
            Some("llm.workbench.web.credential_not_supported")
        }
        "llm.workbench.web.apply_failed" => Some("llm.workbench.web.apply_failed"),
        "llm.workbench.web.rebuild_failed" => Some("llm.workbench.web.rebuild_failed"),
        "llm.workbench.ocr.settings_conflict" => Some("llm.workbench.ocr.settings_conflict"),
        "llm.workbench.ocr.policy_conflict" => Some("llm.workbench.ocr.policy_conflict"),
        "llm.workbench.ocr.model_unknown" => Some("llm.workbench.ocr.model_unknown"),
        _ => None,
    }
}

fn request_port_error(trace: &TraceContext, error: &ManagedSidecarError) -> Box<ErrorEnvelope> {
    if let Some(code) = error.failure_code() {
        return port_error_with_retry_after(
            trace,
            code,
            if error.failure_retryable() == Some(true) {
                workbench_retryability(code)
            } else {
                Retryability::Never
            },
            error.failure_retry_after_ms(),
        );
    }
    port_error(trace, map_error(error), Retryability::Automatic)
}

fn workbench_retryability(code: &str) -> Retryability {
    if matches!(
        code,
        "llm.workbench.default_route_unavailable"
            | "llm.workbench.default_route_invalid"
            | "llm.workbench.channel_unavailable"
            | "llm.workbench.channel_credential_missing"
            | "llm.workbench.model_unavailable"
            | "llm.workbench.model_operation_unavailable"
            | "llm.workbench.capability_unavailable"
            | "llm.workbench.route_definition_changed"
            | "llm.workbench.route_catalog_too_large"
            | "llm.local.runtime_missing"
            | "llm.local.runtime_integrity_failed"
            | "llm.local.manifest_invalid"
            | "llm.local.model_missing"
            | "llm.local.model_integrity_failed"
            | "llm.local.model_unknown"
    ) {
        Retryability::AfterCondition
    } else {
        Retryability::Automatic
    }
}

fn stage3_tool_package_submit_payload(
    request: &LlmWorkbenchRunSubmitRequest,
    context: &ResourceStage3ToolTrustedContext,
) -> Result<serde_json::Value, ()> {
    request.validate_stage3_direct().map_err(|_| ())?;
    context.validate().map_err(|_| ())?;
    if context.run_id != request.run_id {
        return Err(());
    }
    encode_stage3_tool_package_submit_payload(request, context)
}

fn frozen_stage3_tool_package_submit_payload(
    request: &LlmWorkbenchRunSubmitRequest,
    context: &ResourceStage3ToolTrustedContext,
    session: &ResourceStage3Session,
) -> Result<serde_json::Value, ()> {
    session.validate().map_err(|_| ())?;
    context.validate().map_err(|_| ())?;
    let frozen_ref =
        yichen_resource::stage3_tool_service::stage3_tool_package_ref_for_frozen_session(session)
            .map_err(|_| ())?;
    if request.tool_packages.len() != 1
        || request.tool_packages.first() != Some(&frozen_ref)
        || context.run_id != request.run_id
        || context.owner_id != session.owner_id
        || context.session_id != session.session_id
        || context.resource_id != session.resource_id
        || context.generation != session.generation
        || context.source_fence_sha256 != session.source.source_fence_sha256
        || context.tool_package_sha256 != session.tool_package_sha256
        || !matches!(
            (context.mode, session.state),
            (
                ResourceStage3ToolMode::SemanticAuthoring,
                ResourceStage3SessionState::Analyzing
            ) | (
                ResourceStage3ToolMode::Verification,
                ResourceStage3SessionState::Validating
            )
        )
    {
        return Err(());
    }

    // Validate every non-package invariant through the ordinary current-only
    // contract. The original frozen reference is restored for serialization
    // only after it has matched the persisted session exactly above.
    let mut current_shape = request.clone();
    current_shape.tool_packages =
        vec![yichen_resource::stage3_tool_service::stage3_tool_package_ref()];
    current_shape.validate_stage3_direct().map_err(|_| ())?;
    encode_stage3_tool_package_submit_payload(request, context)
}

fn encode_stage3_tool_package_submit_payload(
    request: &LlmWorkbenchRunSubmitRequest,
    context: &ResourceStage3ToolTrustedContext,
) -> Result<serde_json::Value, ()> {
    let mut payload = serde_json::to_value(request).map_err(|_| ())?;
    let object = payload.as_object_mut().ok_or(())?;
    object.insert(
        TOOL_PACKAGE_HOST_CONTEXT_FIELD.to_owned(),
        serde_json::json!({
            "protected_context": context,
            "exposure_scopes": ["resource.stage3"],
        }),
    );
    insert_trusted_workbench_origin(
        object,
        "resource_stage",
        "resource_stage3",
        "资源管理器：数据库索引",
    );
    Ok(payload)
}

fn insert_trusted_workbench_origin(
    payload: &mut serde_json::Map<String, serde_json::Value>,
    kind: &str,
    source_id: &str,
    display_label: &str,
) {
    payload.insert(
        WORKBENCH_ORIGIN_FIELD.to_owned(),
        serde_json::json!({
            "kind": kind,
            "source_id": source_id,
            "display_label": display_label,
        }),
    );
}

fn port_error(trace: &TraceContext, code: &str, retryability: Retryability) -> Box<ErrorEnvelope> {
    port_error_with_retry_after(trace, code, retryability, None)
}

fn port_error_with_retry_after(
    trace: &TraceContext,
    code: &str,
    retryability: Retryability,
    retry_after_ms: Option<u64>,
) -> Box<ErrorEnvelope> {
    let mut error = ErrorEnvelope::new(
        code,
        if matches!(
            retryability,
            Retryability::Automatic | Retryability::AfterCondition
        ) {
            ErrorCategory::DependencyUnavailable
        } else {
            ErrorCategory::Internal
        },
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Error,
        trace.trace_id.clone(),
    )
    .expect("validated workbench error contract is valid");
    if let Some(retry_after_ms) = retry_after_ms.and_then(|value| i64::try_from(value).ok()) {
        error.safe_params.insert(
            "retry_after_ms".to_owned(),
            SafeValue::Integer(retry_after_ms),
        );
        error
            .validate()
            .expect("sidecar retry hint remains a valid safe parameter");
    }
    Box::new(error)
}

fn resource_stage2_exposure_scopes(
    context: &ResourceStage2ToolTrustedContext,
    baidu_baike_configured: bool,
) -> Vec<&'static str> {
    let mut scopes = vec!["resource.stage2"];
    match context.node_id.as_deref() {
        Some("encyclopedia") => {
            scopes.push("resource.stage2.encyclopedia");
            scopes.push("resource.stage2.full_page");
            if baidu_baike_configured {
                scopes.push("resource.stage2.baidu_baike");
            }
        }
        Some("comment-review" | "field-text_academic_assessment") => {
            scopes.push("resource.stage2.full_page");
        }
        _ => {}
    }
    scopes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_cache_sidecar_payload_carries_the_exact_native_operation() {
        for operation in ["llm.management.channel_cache.status", "llm.management.channel_cache.refresh"] {
            assert_eq!(channel_cache_sidecar_payload(operation), serde_json::json!({
                "schema_version": "2.0",
                "operation": operation,
            }));
        }
    }

    #[test]
    fn capability_readiness_requires_running_not_preparing() {
        for phase in [ProcessPhase::Starting, ProcessPhase::Stopped] {
            assert!(!LlmWorkbenchReadiness::from_phase("person-a", "runtime-a", phase).available);
        }
        let ready =
            LlmWorkbenchReadiness::from_phase("person-a", "runtime-a", ProcessPhase::Running);
        assert!(ready.available);
        assert_eq!(ready.person_id, "person-a");
        assert_eq!(ready.manager_instance_ref, "runtime-a");
        let (root, state) = empty_state();
        let absent = state
            .readiness("person-a")
            .expect("absence is an observation");
        assert!(!absent.available);
        assert_eq!(absent.person_id, "person-a");
        let lock = state
            .inner
            .lock()
            .expect("lock the workbench state in the test");
        assert!(state.readiness("person-a").is_none(), "busy is not absence");
        drop(lock);
        drop(state);
        std::fs::remove_dir_all(root).expect("remove the isolated workbench test root");
    }

    const RESOURCE_INDEX_E2E_TRACE_TEST_OUTPUT_ENVIRONMENT: &str =
        "YICHEN_RESOURCE_INDEX_E2E_TRACE_TEST_OUTPUT";

    fn empty_state() -> (PathBuf, DesktopLlmWorkbenchState) {
        let root = std::env::temp_dir().join(format!(
            "yichen-llm-workbench-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("root");
        let executable = root.join("yichen.exe");
        std::fs::write(&executable, b"test").expect("executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.join("data"))).expect("data layout");
        let state = DesktopLlmWorkbenchState::with_runtime_override(
            layout,
            Some(root.join("workbench-runtime")),
        );
        (root, state)
    }

    fn test_trace_context() -> TraceContext {
        TraceContext {
            trace_id: "1".repeat(32),
            span_id: "2".repeat(16),
            parent_span_id: None,
        }
    }

    #[test]
    fn fixed_routes_bind_once_when_each_worker_is_ready() {
        let mut binding = FixedRouteBinding::default();
        let mut attempts = Vec::new();
        for (generation, phase) in [
            (1, ProcessPhase::Starting), (1, ProcessPhase::Running), (1, ProcessPhase::Running),
            (1, ProcessPhase::RestartBackoff), (2, ProcessPhase::Starting),
        ] {
            binding.bind(generation, phase, || { attempts.push(generation); Ok(()) }).unwrap();
        }
        assert_eq!(attempts, [1]);
        assert_eq!(binding.outcome(2), None, "an earlier worker cannot qualify its replacement");
        let failed = Err("conversation.framework.host_unavailable");
        assert_eq!(binding.bind(2, ProcessPhase::Running, || { attempts.push(2); failed }), failed);
        assert_eq!(binding.outcome(2), Some(failed));
        assert_eq!(binding.bind(2, ProcessPhase::Running, || panic!("duplicate fixed routes")), failed);
        binding.bind(3, ProcessPhase::Running, || { attempts.push(3); Ok(()) }).unwrap();
        assert_eq!(attempts, [1, 2, 3]);
        assert_eq!(binding.outcome(2), None);
        assert_eq!(binding.outcome(3), Some(Ok(())));
    }

    #[test]
    fn fixed_route_batch_rolls_back_only_its_new_handlers() {
        let (root, _state) = empty_state();
        let runtime = root.join("worker-fixture");
        std::fs::create_dir_all(runtime.join("_internal")).unwrap();
        let executable = runtime.join("fixture.exe");
        std::fs::write(&executable, b"not executed").unwrap();
        let profile = ManagedSidecarProfile::new(LLM_WORKBENCH_PROCESS_ID, LLM_WORKBENCH_SESSION_TOKEN_ENVIRONMENT,
            LLM_WORKBENCH_RUNTIME_PROTOCOL, "llm.workbench").unwrap();
        let config = ManagedSidecarConfig::new(profile, executable, runtime.join("_internal"), root.join("worker-data")).unwrap();
        let mut manager = ManagedSidecarManager::new(config).unwrap();
        const PICKER: &str = crate::conversation_workbench::ATTACHMENT_PICKER_ROUTE;
        const NATIVE: &str = crate::conversation_workbench::NATIVE_ROUTE;
        manager.register_background_host_request_handler(NATIVE, |_| Ok(serde_json::json!({}))).unwrap();
        manager.register_private_task_tool_host_request_handler("test-loan".into(), |_| Ok(serde_json::json!({}))).unwrap();
        {
            let mut batch = FixedHostRoutes { manager: &mut manager, added: Vec::new() };
            batch.conversation(PICKER, |_| Ok(serde_json::json!({}))).unwrap();
            assert!(batch.ordinary(NATIVE, |_| Ok(serde_json::json!({}))).is_err());
        }
        assert!(!manager.unregister_background_host_request_handler(PICKER));
        assert!(manager.unregister_background_host_request_handler(NATIVE));
        assert!(manager.unregister_background_host_request_handler("test-loan"));
        {
            let mut batch = FixedHostRoutes { manager: &mut manager, added: Vec::new() };
            batch.conversation(PICKER, |_| Ok(serde_json::json!({}))).unwrap();
            batch.ordinary(NATIVE, |_| Ok(serde_json::json!({}))).unwrap();
            batch.commit();
        }
        assert!(manager.unregister_background_host_request_handler(PICKER));
        assert!(manager.unregister_background_host_request_handler(NATIVE));
        drop(manager);
        drop(_state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn r21_task_retry_is_fenced_before_dispatch_on_manager_or_generation_change() {
        let (root, state) = empty_state();
        let runtime_root = root.join("worker-fixture");
        std::fs::create_dir_all(runtime_root.join("_internal")).expect("expected a value in test r21 task retry is fenced before dispatch on manager or generation change");
        let executable = runtime_root.join("fixture.exe");
        std::fs::write(&executable, b"not executed").expect("expected a value in test r21 task retry is fenced before dispatch on manager or generation change");
        let profile = ManagedSidecarProfile::new(
            LLM_WORKBENCH_PROCESS_ID,
            LLM_WORKBENCH_SESSION_TOKEN_ENVIRONMENT,
            LLM_WORKBENCH_RUNTIME_PROTOCOL,
            "llm.workbench",
        )
        .expect("expected a value in test r21 task retry is fenced before dispatch on manager or generation change");
        let config = ManagedSidecarConfig::new(
            profile,
            executable,
            runtime_root.join("_internal"),
            root.join("worker-data"),
        )
        .expect("expected a value in test r21 task retry is fenced before dispatch on manager or generation change");
        state.inner.lock().expect("expected a value in test r21 task retry is fenced before dispatch on manager or generation change").active = Some(ActiveLlmWorkbench {
            person_id: "person-a".to_owned(),
            manager_instance_ref: "new-manager".to_owned(),
            fixed_routes: FixedRouteBinding::default(),
            manager: ManagedSidecarManager::new(config).expect("expected a value in test r21 task retry is fenced before dispatch on manager or generation change"),
            private_tool_routes: BTreeMap::new(),
            schedule_poll: None,
            beichen_control: None,
            schedule_effect_route: None,
        });
        let runtime = state.runtime_bridge();
        assert_eq!(
            runtime
                .task_runtime_instance_ref("person-a", &test_trace_context())
                .expect("expected a value in test r21 task retry is fenced before dispatch on manager or generation change"),
            "new-manager:0"
        );
        for stale in ["old-manager:0", "new-manager:1"] {
            let error = runtime
                .beichen_task_request(
                    BeichenTaskCallerScope::new("person-a", "workspace-a", "beichen"),
                    "beichen.llm_workbench.task.submit",
                    &test_trace_context(),
                    serde_json::json!({}),
                    Instant::now() + Duration::from_secs(1),
                    Some(stale),
                    None,
                    None,
                )
                .expect_err("expected an error in test r21 task retry is fenced before dispatch on manager or generation change");
            assert_eq!(error.code, "llm.workbench.task_interrupted_by_restart");
            assert_eq!(error.retryability, Retryability::Never);
        }
        assert_eq!(
            runtime
                .task_runtime_instance_ref("person-b", &test_trace_context())
                .expect_err("expected an error in test r21 task retry is fenced before dispatch on manager or generation change")
                .code,
            "llm.workbench.identity_changed"
        );
        drop(runtime);
        drop(state);
        std::fs::remove_dir_all(root).expect("expected a value in test r21 task retry is fenced before dispatch on manager or generation change");
    }

    #[test]
    fn r21_mutex_observation_distinguishes_holder_waiter_and_late_release() {
        let mut state = WorkbenchCaptureState::default();
        let event = |sequence, phase| {
            serde_json::json!({
                "observed_at_unix_ms":100,
                "event":{"source":"desktop","request_sequence":sequence,
                    "operation_class":"llm_task","phase":phase,"lock_wait_ms":7},
            })
        };
        update_workbench_capture_state(&mut state, &event(1, "inner_lock_acquired"));
        update_workbench_capture_state(&mut state, &event(2, "inner_lock_wait_started"));
        assert_eq!(state.mutex_holder.as_ref().expect("expected a value in test r21 mutex observation distinguishes holder waiter and late release")["request_sequence"], 1);
        update_workbench_capture_state(&mut state, &event(1, "protocol_dispatch_started"));
        assert_eq!(
            state.mutex_holder.as_ref().expect("expected a value in test r21 mutex observation distinguishes holder waiter and late release")["phase"],
            "protocol_dispatch_started"
        );
        update_workbench_capture_state(&mut state, &event(2, "inner_lock_acquired"));
        update_workbench_capture_state(&mut state, &event(1, "inner_lock_released"));
        assert_eq!(state.mutex_holder.as_ref().expect("expected a value in test r21 mutex observation distinguishes holder waiter and late release")["request_sequence"], 2);
        update_workbench_capture_state(&mut state, &event(2, "inner_lock_released"));
        assert!(state.mutex_holder.is_none());
        update_workbench_capture_state(
            &mut state,
            &serde_json::json!({
                "event":{"source":"managed_sidecar","request_sequence":9,"phase":"health_started"}
            }),
        );
        update_workbench_capture_state(
            &mut state,
            &serde_json::json!({
                "event":{"source":"managed_sidecar","request_sequence":9,"phase":"health_finished"}
            }),
        );
        assert!(!state.active_requests.contains_key("managed_sidecar:9"));
    }

    #[test]
    fn terminal_report_envelopes_validate_without_rewriting_v2_payloads() {
        for prefix in [
            "llm.task",
            "component.llm_workbench.task",
            "beichen.llm_workbench.task",
            "resource.llm_workbench.task",
        ] {
            for action in ["pull", "ack"] {
                let operation = format!("{prefix}.terminal-report.{action}");
                let payload = serde_json::json!({
                    "operation": format!("llm.task.terminal-report.{action}"),
                    "execution_ref": format!("task:{}", "a".repeat(64)),
                });
                let mut request = yichen_contracts::SidecarRequest {
                    protocol_version: yichen_contracts::SIDECAR_PROTOCOL_VERSION,
                    request_id: "terminal-report-transport-test".to_owned(),
                    operation: operation.clone(),
                    trace: test_trace_context(),
                    payload: payload.clone(),
                    max_output_bytes: 4096,
                };
                assert!(
                    request.validate().is_err(),
                    "old envelope must reproduce the defect"
                );
                request.operation = workbench_sidecar_operation(&operation).to_owned();
                let frame = yichen_contracts::SidecarInboundFrame::Request(request);
                frame.validate().expect("transport envelope");
                let encoded = serde_json::to_value(frame).expect("NDJSON frame body");
                assert_eq!(
                    encoded["operation"],
                    format!("{prefix}.terminal_report.{action}")
                );
                assert_eq!(encoded["payload"], payload);
            }
        }
        for unchanged in [
            "llm.task.get",
            "llm.control.snapshot",
            "unknown.terminal-report.pull",
        ] {
            assert_eq!(workbench_sidecar_operation(unchanged), unchanged);
        }
    }

    #[test]
    fn browser_service_caller_keeps_direct_execution_and_attempt_refs() {
        let request = BrowserServiceTransportAttempt {
            schema_version: "1.0".to_owned(),
            operation: "execute".to_owned(),
            package_id: BROWSER_SERVICE_PACKAGE_ID.to_owned(),
            package_version: BROWSER_SERVICE_PACKAGE_VERSION,
            package_digest: BROWSER_SERVICE_PACKAGE_DIGEST.to_owned(),
            handler_ref: "browser_service.acquire".to_owned(),
            host_operation: BROWSER_SERVICE_HOST_OPERATION.to_owned(),
            attempt_ref: "attempt-browser-1".to_owned(),
            idempotency_key: "browser-idempotency-1".to_owned(),
            effect_receipt_ref: Some("browser-effect-1".to_owned()),
            current_owner_epoch: None,
            arguments: serde_json::json!({"intent": "structured_reading"}),
            execution_id: "task-browser-1".to_owned(),
            generation: 1,
            step_id: "step-browser-1".to_owned(),
            controller_request_sha256: "a".repeat(64),
            timeout_ms: 120_000,
            request_sha256: "b".repeat(64),
        };

        let caller = browser_service_caller(&request, false).expect("caller");

        assert_eq!(caller.claim().subject_ref, "task-browser-1");
        assert_eq!(caller.claim().correlation_ref.as_str(), "attempt-browser-1");
        assert_eq!(
            caller.claim().authority_namespace,
            "llm.workbench.browser_service"
        );
        let controlled = browser_service_caller(&request, true).expect("trusted Beichen caller");
        assert_eq!(
            controlled.claim().authority_namespace,
            "llm.workbench.beichen.browser_service"
        );
    }

    fn stage2_context_for_node(node_id: &str) -> ResourceStage2ToolTrustedContext {
        ResourceStage2ToolTrustedContext {
            owner_id: "owner-1".to_owned(),
            run_id: "run-1".to_owned(),
            mode: yichen_contracts::ResourceStage2ToolBindingMode::Information,
            session_id: Some("session-1".to_owned()),
            node_id: Some(node_id.to_owned()),
            authoring_target: None,
            authoring_target_id: None,
            generation: Some(1),
            expires_at_unix_ms: 2,
        }
    }

    #[test]
    fn stage2_research_scopes_follow_the_trusted_node() {
        assert_eq!(
            resource_stage2_exposure_scopes(&stage2_context_for_node("encyclopedia"), false),
            [
                "resource.stage2",
                "resource.stage2.encyclopedia",
                "resource.stage2.full_page",
            ]
        );
        assert_eq!(
            resource_stage2_exposure_scopes(&stage2_context_for_node("encyclopedia"), true),
            [
                "resource.stage2",
                "resource.stage2.encyclopedia",
                "resource.stage2.full_page",
                "resource.stage2.baidu_baike",
            ]
        );
        assert_eq!(
            resource_stage2_exposure_scopes(&stage2_context_for_node("comment-review"), true),
            ["resource.stage2", "resource.stage2.full_page"]
        );
        assert_eq!(
            resource_stage2_exposure_scopes(&stage2_context_for_node("tags"), true),
            ["resource.stage2"]
        );
    }

    #[test]
    fn toolbox_runtime_port_rejects_caller_scheduling_before_sidecar_exchange() {
        let (root, state) = empty_state();
        let bridge = state.runtime_bridge();
        let mut request = resource_index_e2e_trace_submit_request();
        request.parameters["timeout_ms"] = serde_json::json!(120_000);

        let error = LlmRuntimePort::submit(&bridge, &test_trace_context(), &request)
            .expect_err("caller scheduling must be rejected at the actual runtime port");
        assert_eq!(error.code, "llm.workbench.request_invalid");
        assert_eq!(error.retryability, Retryability::Never);
        drop(state);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stage3_submit_payload_requires_exact_package_and_matching_protected_run() {
        let mut request = LlmWorkbenchRunSubmitRequest {
            schema_version: yichen_contracts::LLM_WORKBENCH_RUN_SCHEMA_VERSION.to_owned(),
            run_id: "stage3-run-1".to_owned(),
            goal: "Author evidence-bound Stage 3 semantic records".to_owned(),
            execution_profile: Default::default(),
            context: None,
            task_files: Vec::new(),
            asset_bindings: Vec::new(),
            channel_id: None,
            model_id: None,
            definition_fingerprint: None,
            required_capabilities: vec!["resource_stage3_knowledge".to_owned()],
            parameters: serde_json::json!({"tool_budget": 256}),
            tool_packages: vec![yichen_contracts::LlmWorkbenchToolPackageRef {
                package_id: yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
                package_version: yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
                package_digest: yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned(),
            }],
        };
        let mut context = ResourceStage3ToolTrustedContext {
            owner_id: "owner-1".to_owned(),
            run_id: request.run_id.clone(),
            draft_id: "draft-1".to_owned(),
            session_id: "session-1".to_owned(),
            resource_id: 1,
            generation: 1,
            mode: yichen_contracts::ResourceStage3ToolMode::SemanticAuthoring,
            source_fence_sha256: "a".repeat(64),
            tool_package_sha256: yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned(),
            bound_ocr_experiment_id: None,
            bound_ocr_source_sha256: None,
            expires_at_unix_ms: 100,
        };
        let payload = stage3_tool_package_submit_payload(&request, &context).expect("payload");
        let protected = payload
            .get(TOOL_PACKAGE_HOST_CONTEXT_FIELD)
            .and_then(|value| value.get("protected_context"))
            .expect("protected context");
        assert_eq!(
            protected.get("run_id").and_then(|value| value.as_str()),
            Some("stage3-run-1")
        );
        assert_eq!(
            payload
                .get(TOOL_PACKAGE_HOST_CONTEXT_FIELD)
                .and_then(|value| value.get("exposure_scopes"))
                .and_then(|value| value.as_array())
                .and_then(|values| values.first())
                .and_then(|value| value.as_str()),
            Some("resource.stage3")
        );
        assert_eq!(
            payload.get(WORKBENCH_ORIGIN_FIELD),
            Some(&serde_json::json!({
                "kind": "resource_stage",
                "source_id": "resource_stage3",
                "display_label": "资源管理器：数据库索引",
            }))
        );

        context.run_id = "stage3-run-attacker".to_owned();
        assert!(stage3_tool_package_submit_payload(&request, &context).is_err());
        context.run_id = request.run_id.clone();
        request.tool_packages[0].package_digest = "f".repeat(64);
        assert!(stage3_tool_package_submit_payload(&request, &context).is_err());
    }

    fn frozen_stage3_submit_fixture(
        legacy_v1: bool,
    ) -> (
        LlmWorkbenchRunSubmitRequest,
        ResourceStage3Session,
        ResourceStage3ToolTrustedContext,
    ) {
        let mut source = yichen_contracts::ResourceStage3SourceRef {
            owner_id: "owner-1".to_owned(),
            workspace_id: None,
            entry_id: "entry-1".to_owned(),
            resource_id: 1,
            subject: yichen_contracts::ResourceStage3Subject::Resource,
            credential_revision: 1,
            boundary_kind: yichen_contracts::ResourceBoundaryKind::SingleFile,
            primary_entry_ref: "book.txt".to_owned(),
            controlled_file_reference_id: "controlled-1".to_owned(),
            content_scope: yichen_contracts::ResourceStage3ContentScope::WholeFile,
            byte_length: 5,
            modified_at_unix_ms: 1,
            content_sha256: "a".repeat(64),
            encoding: yichen_contracts::ResourceStage3SourceEncoding::Utf8,
            decoder_version: yichen_contracts::RESOURCE_STAGE3_DECODER_VERSION.to_owned(),
            source_fence_sha256: String::new(),
        };
        source.source_fence_sha256 = source.canonical_fence_sha256().expect("source fence");
        let (package_version, package_digest) = if legacy_v1 {
            (
                yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION,
                yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST,
            )
        } else {
            (
                yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
                yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST,
            )
        };
        let session = ResourceStage3Session {
            session_id: "session-1".to_owned(),
            owner_id: source.owner_id.clone(),
            workspace_id: None,
            resource_id: source.resource_id,
            generation: 1,
            source,
            parser_binding: None,
            read_pipeline: yichen_contracts::ResourceStage3PipelineBinding {
                pipeline_id: "stage3.read.direct_text".to_owned(),
                pipeline_version: 1,
                pipeline_sha256: "b".repeat(64),
            },
            rag_pipeline: Some(yichen_contracts::ResourceStage3PipelineBinding {
                pipeline_id: "stage3.rag.deterministic_baseline".to_owned(),
                pipeline_version: 1,
                pipeline_sha256: "c".repeat(64),
            }),
            prompt_bundle_sha256: "d".repeat(64),
            tool_package_id: yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
            tool_package_version: package_version.to_string(),
            tool_package_sha256: package_digest.to_owned(),
            state: ResourceStage3SessionState::Analyzing,
            operation_ordinal: 1,
            revision: 1,
            last_error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        };
        let context = yichen_resource::stage3_tool_service::prepare_stage3_tool_trusted_context(
            &session,
            yichen_resource::stage3_tool_service::PrepareStage3ToolContextRequest {
                run_id: "stage3-run-frozen".to_owned(),
                draft_id: "draft-frozen".to_owned(),
                mode: ResourceStage3ToolMode::SemanticAuthoring,
                bound_ocr_experiment_id: None,
                bound_ocr_source_sha256: None,
                expires_at_unix_ms: 100,
            },
        )
        .expect("trusted context");
        let request = LlmWorkbenchRunSubmitRequest {
            schema_version: yichen_contracts::LLM_WORKBENCH_RUN_SCHEMA_VERSION.to_owned(),
            run_id: context.run_id.clone(),
            goal: "Resume the frozen Stage 3 task".to_owned(),
            execution_profile: Default::default(),
            context: None,
            task_files: Vec::new(),
            asset_bindings: Vec::new(),
            channel_id: None,
            model_id: None,
            definition_fingerprint: None,
            required_capabilities: vec!["resource_stage3_knowledge".to_owned()],
            parameters: serde_json::json!({"tool_budget": 256}),
            tool_packages: vec![yichen_contracts::LlmWorkbenchToolPackageRef {
                package_id: session.tool_package_id.clone(),
                package_version,
                package_digest: session.tool_package_sha256.clone(),
            }],
        };
        (request, session, context)
    }

    #[test]
    fn frozen_stage3_v1_recovery_is_exact_and_does_not_relax_new_submit() {
        let (legacy_request, legacy_session, legacy_context) = frozen_stage3_submit_fixture(true);
        assert!(legacy_request.validate_stage3_direct().is_err());
        assert!(stage3_tool_package_submit_payload(&legacy_request, &legacy_context).is_err());

        let payload = frozen_stage3_tool_package_submit_payload(
            &legacy_request,
            &legacy_context,
            &legacy_session,
        )
        .expect("frozen v1 recovery payload");
        assert_eq!(
            payload["tool_packages"][0],
            serde_json::json!({
                "package_id": yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_ID,
                "package_version": yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION,
                "package_digest": yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST,
            })
        );

        let mut mismatched_request = legacy_request.clone();
        mismatched_request.tool_packages[0].package_digest =
            yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned();
        assert!(
            frozen_stage3_tool_package_submit_payload(
                &mismatched_request,
                &legacy_context,
                &legacy_session,
            )
            .is_err()
        );

        let mut mismatched_context = legacy_context.clone();
        mismatched_context.tool_package_sha256 =
            yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned();
        assert!(
            frozen_stage3_tool_package_submit_payload(
                &legacy_request,
                &mismatched_context,
                &legacy_session,
            )
            .is_err()
        );

        let (current_request, current_session, current_context) =
            frozen_stage3_submit_fixture(false);
        assert!(stage3_tool_package_submit_payload(&current_request, &current_context).is_ok());
        assert!(
            frozen_stage3_tool_package_submit_payload(
                &current_request,
                &current_context,
                &current_session,
            )
            .is_ok()
        );
    }

    fn test_web_search_request() -> LlmWebSearchRequest {
        LlmWebSearchRequest {
            query: "CPU-Z official version".to_owned(),
            limit: Some(8),
            region: Some("cn-zh".to_owned()),
            safesearch: None,
            time_range: None,
        }
    }

    fn resource_index_e2e_trace_test_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "yichen-resource-index-e2e-trace-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("trace test root");
        root
    }

    fn resource_index_e2e_trace_probe_command(trace_path: &Path) -> std::process::Command {
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("current test executable"));
        command
            .arg("resource_index_e2e_trace_subprocess_probe")
            .arg("--nocapture")
            .arg("--test-threads=1")
            .env(RESOURCE_INDEX_E2E_TRACE_TEST_OUTPUT_ENVIRONMENT, trace_path);
        command
    }

    fn resource_index_e2e_trace_submit_request() -> LlmToolboxSubmitRequest {
        LlmToolboxSubmitRequest {
            job_id: "resource-index-run-e2e".to_owned(),
            step_id: "attempt-1-staged-qplan-batch-001".to_owned(),
            channel_id: Some("ollama".to_owned()),
            model_id: Some("qwen3.5:9b-q8_0".to_owned()),
            definition_fingerprint: Some("a".repeat(64)),
            operation: yichen_contracts::LlmToolboxOperation::Chat,
            required_capabilities: Vec::new(),
            input: serde_json::json!({
                "messages": [
                    {
                        "role": "system",
                        "content": "E2E system prompt with the complete contract"
                    },
                    {
                        "role": "user",
                        "content": "{\"task\":\"plan_stage1_fact_queries_batch\"}"
                    }
                ]
            }),
            parameters: serde_json::json!({
                "max_tokens": 8192,
                "temperature": 0,
                "response_format": "json_object",
                "provider_options": {"think": false}
            }),
        }
    }

    #[test]
    fn resource_index_e2e_trace_subprocess_probe() {
        let Some(trace_path) =
            std::env::var_os(RESOURCE_INDEX_E2E_TRACE_TEST_OUTPUT_ENVIRONMENT).map(PathBuf::from)
        else {
            return;
        };
        let request = resource_index_e2e_trace_submit_request();
        request.validate().expect("valid traced submit request");
        trace_resource_index_e2e_submit("resource-index-actor-e2e", &request);
        let mut unrelated_request = request.clone();
        unrelated_request.job_id = "llm-channel-job-e2e".to_owned();
        unrelated_request.step_id = "llm-channel-step-e2e".to_owned();
        unrelated_request
            .validate()
            .expect("valid unrelated actor request");
        trace_resource_index_e2e_submit("resource-index-actor-e2e", &unrelated_request);

        let pending = LlmToolboxPollResult {
            job_id: request.job_id.clone(),
            step_id: request.step_id.clone(),
            state: LlmToolboxPollState::Pending,
            output: None,
            error: None,
            provider_interrupted: None,
            resources_released: None,
            cancellation_diagnostic: None,
        };
        pending.validate().expect("valid pending poll");
        trace_resource_index_e2e_result("poll_result", "resource-index-actor-e2e", &pending);

        let succeeded = LlmToolboxPollResult {
            job_id: request.job_id.clone(),
            step_id: request.step_id.clone(),
            state: LlmToolboxPollState::Succeeded,
            output: Some(serde_json::json!({
                "data": {
                    "text": "{\"schema_id\":\"yichen.resource.fact_query_plan\"}",
                    "finish_reason": "stop"
                },
                "usage": {"input_tokens": 101, "output_tokens": 17}
            })),
            error: None,
            provider_interrupted: None,
            resources_released: None,
            cancellation_diagnostic: None,
        };
        succeeded.validate().expect("valid succeeded poll");
        trace_resource_index_e2e_result("poll_result", "resource-index-actor-e2e", &succeeded);

        let mut unit_request = request.clone();
        unit_request.job_id = "resource-unit-e2e".to_owned();
        unit_request.step_id = "attempt-1-staged-identity-gate".to_owned();
        unit_request
            .validate()
            .expect("valid resource-unit submit request");
        trace_resource_index_e2e_submit("resource-index-actor-e2e", &unit_request);
        let unit_succeeded = LlmToolboxPollResult {
            job_id: unit_request.job_id,
            step_id: unit_request.step_id,
            state: LlmToolboxPollState::Succeeded,
            output: Some(serde_json::json!({
                "data": {
                    "text": "{\"decision\":\"searchable\",\"reason\":\"identity is distinguishable\"}",
                    "finish_reason": "stop"
                },
                "usage": {"input_tokens": 89, "output_tokens": 13}
            })),
            error: None,
            provider_interrupted: None,
            resources_released: None,
            cancellation_diagnostic: None,
        };
        unit_succeeded
            .validate()
            .expect("valid resource-unit succeeded poll");
        trace_resource_index_e2e_result("poll_result", "resource-index-actor-e2e", &unit_succeeded);

        let cancelled = LlmToolboxPollResult {
            job_id: request.job_id,
            step_id: request.step_id,
            state: LlmToolboxPollState::Cancelled,
            output: None,
            error: None,
            provider_interrupted: Some(true),
            resources_released: Some(true),
            cancellation_diagnostic: Some("llm.ollama_abort_and_unload_completed".to_owned()),
        };
        cancelled.validate().expect("valid cancelled poll");
        trace_resource_index_e2e_result("cancel_result", "resource-index-actor-e2e", &cancelled);
        let sensitive_query = "CPU-Z private query marker";
        let query_sha256 = web_search_query_sha256(sensitive_query);
        trace_resource_index_e2e_web_search(
            "web_search_start",
            "llm-web-search-e2e",
            &query_sha256,
            LLM_WEB_SEARCH_START_OPERATION,
            Instant::now(),
            None,
        );

        if std::env::var_os(RESOURCE_INDEX_E2E_TRACE_PATH_ENVIRONMENT).is_some() {
            assert!(
                trace_path.is_file(),
                "the opt-in trace path must receive the probe records"
            );
        }
    }

    #[test]
    fn resource_index_e2e_trace_is_closed_without_explicit_path() {
        let root = resource_index_e2e_trace_test_root("closed");
        let trace_path = root.join("resource-index-e2e.jsonl");
        let status = resource_index_e2e_trace_probe_command(&trace_path)
            .env_remove(RESOURCE_INDEX_E2E_TRACE_PATH_ENVIRONMENT)
            .status()
            .expect("run trace subprocess");
        assert!(status.success());
        assert!(!trace_path.exists());
        std::fs::remove_dir_all(root).expect("remove trace test root");
    }

    #[test]
    fn resource_index_e2e_trace_records_prompts_outputs_and_release_receipts() {
        let root = resource_index_e2e_trace_test_root("enabled");
        let trace_path = root.join("resource-index-e2e.jsonl");
        let status = resource_index_e2e_trace_probe_command(&trace_path)
            .env(RESOURCE_INDEX_E2E_TRACE_PATH_ENVIRONMENT, &trace_path)
            .status()
            .expect("run trace subprocess");
        assert!(status.success());

        let contents = std::fs::read_to_string(&trace_path).expect("trace JSONL");
        assert!(!contents.contains("api_key"));
        assert!(
            !contents.contains("CPU-Z private query marker"),
            "the E2E trace must never record the complete search query"
        );
        let records = contents
            .lines()
            .map(|line| {
                assert!(line.len().saturating_add(1) <= RESOURCE_INDEX_E2E_TRACE_MAX_LINE_BYTES);
                serde_json::from_str::<serde_json::Value>(line).expect("valid trace JSON line")
            })
            .collect::<Vec<_>>();
        assert_eq!(
            records.len(),
            6,
            "pending polls and unrelated actor jobs must not be recorded"
        );

        let submit = &records[0];
        assert_eq!(submit["schema_version"], 1);
        assert_eq!(submit["event"], "submit_request");
        assert_eq!(submit["actor_id"], "resource-index-actor-e2e");
        assert_eq!(submit["job_id"], "resource-index-run-e2e");
        assert_eq!(
            submit["request"]["input"]["messages"][0]["content"],
            "E2E system prompt with the complete contract"
        );
        assert_eq!(
            submit["request"]["input"]["messages"][1]["content"],
            "{\"task\":\"plan_stage1_fact_queries_batch\"}"
        );
        assert_eq!(submit["request"]["parameters"]["max_tokens"], 8192);
        assert_eq!(
            submit["request"]["parameters"]["provider_options"]["think"],
            false
        );
        assert!(submit["timestamp_unix_ms"].as_u64().is_some());

        let succeeded = &records[1];
        assert_eq!(succeeded["event"], "poll_result");
        assert_eq!(succeeded["result"]["state"], "succeeded");
        assert_eq!(
            succeeded["result"]["output"]["data"]["text"],
            "{\"schema_id\":\"yichen.resource.fact_query_plan\"}"
        );
        assert_eq!(succeeded["result"]["output"]["usage"]["output_tokens"], 17);

        let unit_submit = &records[2];
        assert_eq!(unit_submit["event"], "submit_request");
        assert_eq!(unit_submit["job_id"], "resource-unit-e2e");
        assert_eq!(unit_submit["step_id"], "attempt-1-staged-identity-gate");
        assert_eq!(
            unit_submit["request"]["input"]["messages"][0]["content"],
            "E2E system prompt with the complete contract"
        );

        let unit_succeeded = &records[3];
        assert_eq!(unit_succeeded["event"], "poll_result");
        assert_eq!(unit_succeeded["result"]["job_id"], "resource-unit-e2e");
        assert_eq!(unit_succeeded["result"]["state"], "succeeded");
        assert_eq!(
            unit_succeeded["result"]["output"]["data"]["text"],
            "{\"decision\":\"searchable\",\"reason\":\"identity is distinguishable\"}"
        );

        let cancelled = &records[4];
        assert_eq!(cancelled["event"], "cancel_result");
        assert_eq!(cancelled["result"]["state"], "cancelled");
        assert_eq!(cancelled["result"]["provider_interrupted"], true);
        assert_eq!(cancelled["result"]["resources_released"], true);
        assert_eq!(
            cancelled["result"]["cancellation_diagnostic"],
            "llm.ollama_abort_and_unload_completed"
        );

        let web_search = &records[5];
        assert_eq!(web_search["event"], "web_search_start");
        assert_eq!(web_search["search_id"], "llm-web-search-e2e");
        assert_eq!(
            web_search["query_sha256"],
            web_search_query_sha256("CPU-Z private query marker")
        );
        assert_eq!(web_search["operation"], LLM_WEB_SEARCH_START_OPERATION);
        assert!(web_search.get("query").is_none());
        assert!(web_search.get("error").is_none());

        std::fs::remove_dir_all(root).expect("remove trace test root");
    }

    #[test]
    fn sidecar_retry_hint_is_exposed_as_safe_error_metadata() {
        let trace = TraceContext {
            trace_id: "1".repeat(32),
            span_id: "2".repeat(16),
            parent_span_id: None,
        };
        let error = port_error_with_retry_after(
            &trace,
            "llm.web_search.rate_limited",
            Retryability::Automatic,
            Some(900_000),
        );
        assert_eq!(
            error.safe_params.get("retry_after_ms"),
            Some(&SafeValue::Integer(900_000))
        );
        error.validate().expect("valid public retry metadata");
    }

    #[test]
    fn asynchronous_search_polling_reaches_a_bounded_steady_rate() {
        let mut interval = LLM_WEB_SEARCH_INITIAL_POLL_INTERVAL;
        let mut observed = Vec::new();
        for _ in 0..6 {
            observed.push(interval);
            interval = next_web_search_poll_interval(interval);
        }
        assert_eq!(
            observed,
            [
                Duration::from_millis(100),
                Duration::from_millis(200),
                Duration::from_millis(400),
                Duration::from_millis(500),
                Duration::from_millis(500),
                Duration::from_millis(500),
            ]
        );
        assert!(
            LLM_WEB_SEARCH_MAX_POLL_INTERVAL < Duration::from_secs(1),
            "operator cancellation must be observed within one steady poll interval"
        );
    }

    #[test]
    fn web_search_wall_clock_bounds_a_blocked_workbench_exchange() {
        let (root, state) = empty_state();
        let runtime = state.runtime_bridge();
        let inner = Arc::clone(&runtime.inner);
        let (locked_tx, locked_rx) = std::sync::mpsc::sync_channel(1);
        let holder = std::thread::spawn(move || {
            let _guard = inner.lock().expect("workbench lock");
            locked_tx.send(()).expect("announce held lock");
            std::thread::sleep(Duration::from_millis(1_000));
        });
        locked_rx.recv().expect("wait for held workbench lock");
        let cancellation = AtomicBool::new(false);
        let started_at = Instant::now();

        let error = runtime
            .web_search_for_actor_with_timeout(
                "resource-index-actor-e2e",
                &test_trace_context(),
                &test_web_search_request(),
                &cancellation,
                Duration::from_millis(40),
            )
            .expect_err("the blocked search exchange must time out");
        let elapsed = started_at.elapsed();

        assert_eq!(error.code, "llm.web_search.timeout");
        assert!(
            elapsed < Duration::from_millis(750),
            "the search exchange escaped its outer deadline and cleanup grace: {elapsed:?}"
        );
        holder.join().expect("release workbench lock");
        drop(runtime);
        drop(state);
        std::fs::remove_dir_all(root).expect("remove temp root");
    }

    #[test]
    fn independent_capture_reports_a_request_waiting_on_the_business_mutex() {
        let (root, mut state) = empty_state();
        let capture_session = "0123456789abcdef".to_owned();
        let deadline = workbench_capture_timestamp_unix_ms().saturating_add(60_000);
        let capture =
            WorkbenchDiagnosticCapture::start(&state.data_root, capture_session.clone(), deadline);
        state.diagnostic_capture = capture.clone();
        let runtime = state.runtime_bridge();
        let inner = Arc::clone(&runtime.inner);
        let (locked_tx, locked_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        let holder = std::thread::spawn(move || {
            let _guard = inner.lock().expect("workbench lock");
            locked_tx.send(()).expect("announce held lock");
            release_rx.recv().expect("release held lock");
        });
        locked_rx.recv().expect("wait for held workbench lock");

        let request_runtime = runtime.clone();
        let request = std::thread::spawn(move || {
            request_runtime.exchange_with_cancellation_until::<_, serde_json::Value>(
                None,
                "beichen.llm_workbench.task.get",
                &test_trace_context(),
                &serde_json::json!({}),
                &AtomicBool::new(false),
                Instant::now() + Duration::from_millis(500),
            )
        });

        let mut observed_wait = false;
        for _ in 0..50 {
            let snapshot = state.independent_process_diagnostics();
            observed_wait = snapshot["active_requests"]
                .as_array()
                .is_some_and(|requests| {
                    requests.iter().any(|record| {
                        record["event"]["source"] == "desktop"
                            && record["event"]["phase"] == "inner_lock_wait_started"
                    })
                });
            if observed_wait {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            observed_wait,
            "independent snapshot missed the held-lock wait"
        );

        let path = workbench_diagnostic_capture_directory(&state.data_root)
            .join(format!("llm-workbench-{capture_session}.jsonl"));
        let mut file_observed_wait = false;
        for _ in 0..50 {
            file_observed_wait = std::fs::read_to_string(&path)
                .ok()
                .is_some_and(|contents| contents.contains("inner_lock_wait_started"));
            if file_observed_wait {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            file_observed_wait,
            "out-of-band JSONL missed the held-lock wait"
        );

        release_tx.send(()).expect("release workbench lock");
        holder.join().expect("lock holder");
        assert!(request.join().expect("request thread").is_err());
        drop(runtime);
        drop(capture);
        drop(state);
        std::thread::sleep(Duration::from_millis(20));
        std::fs::remove_dir_all(root).expect("remove temp root");
    }

    #[test]
    fn diagnostic_capture_writer_is_bounded_and_leaves_a_terminal_receipt() {
        let (root, state) = empty_state();
        let capture_session = "fedcba9876543210".to_owned();
        let deadline = workbench_capture_timestamp_unix_ms().saturating_add(60_000);
        let capture = WorkbenchDiagnosticCapture::start_with_writer_limits(
            &state.data_root,
            capture_session.clone(),
            deadline,
            4 * 1024,
            3,
        );
        for sequence in 1..=3 {
            capture.desktop_phase(
                sequence,
                "other",
                "request_started",
                Instant::now(),
                None,
                None,
            );
        }

        let path = workbench_diagnostic_capture_directory(&state.data_root)
            .join(format!("llm-workbench-{capture_session}.jsonl"));
        let mut contents = String::new();
        for _ in 0..100 {
            contents = std::fs::read_to_string(&path).unwrap_or_default();
            if contents.contains("file_limit_reached") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            contents.contains("file_limit_reached"),
            "bounded writer did not retain its terminal reason"
        );
        assert!(
            std::fs::metadata(&path).expect("capture metadata").len() <= 4 * 1024,
            "bounded writer exceeded its hard file limit"
        );
        assert!(
            capture.snapshot()["writer_dropped_events"]
                .as_u64()
                .is_some_and(|count| count >= 1),
            "bounded writer did not account for the rejected event"
        );

        drop(capture);
        drop(state);
        std::fs::remove_dir_all(root).expect("remove temp root");
    }

    #[test]
    fn diagnostic_capture_writer_stops_at_the_capture_deadline() {
        let (root, state) = empty_state();
        let capture_session = "abcdef0123456789".to_owned();
        let deadline = workbench_capture_timestamp_unix_ms().saturating_add(40);
        let capture =
            WorkbenchDiagnosticCapture::start(&state.data_root, capture_session.clone(), deadline);
        let path = workbench_diagnostic_capture_directory(&state.data_root)
            .join(format!("llm-workbench-{capture_session}.jsonl"));

        let mut contents = String::new();
        for _ in 0..100 {
            contents = std::fs::read_to_string(&path).unwrap_or_default();
            if capture.snapshot()["writer_closed"] == true && contents.contains("deadline_reached")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(capture.snapshot()["writer_closed"], true);
        assert!(
            contents.contains("deadline_reached"),
            "deadline shutdown did not leave a terminal receipt"
        );

        drop(capture);
        drop(state);
        std::fs::remove_dir_all(root).expect("remove temp root");
    }

    #[test]
    fn expired_outer_search_still_attempts_one_bounded_ticket_cleanup() {
        let (root, state) = empty_state();
        let runtime = state.runtime_bridge();
        let inner = Arc::clone(&runtime.inner);
        let (locked_tx, locked_rx) = std::sync::mpsc::sync_channel(1);
        let holder = std::thread::spawn(move || {
            let _guard = inner.lock().expect("workbench lock");
            locked_tx.send(()).expect("announce held lock");
            std::thread::sleep(Duration::from_millis(800));
        });
        locked_rx.recv().expect("wait for held workbench lock");
        let expired_outer_deadline = Instant::now() - Duration::from_millis(1);
        assert!(remaining_until(expired_outer_deadline).is_none());
        let request_sequence_before = runtime.request_sequence.load(Ordering::Acquire);
        let started_at = Instant::now();

        runtime.cancel_web_search_ticket(
            "resource-index-actor-e2e",
            &test_trace_context(),
            "llm-web-search-expired-e2e",
            &web_search_query_sha256("bounded cleanup"),
            started_at,
        );
        let elapsed = started_at.elapsed();

        assert_eq!(
            runtime.request_sequence.load(Ordering::Acquire),
            request_sequence_before + 1,
            "expired outer work must still issue one cleanup exchange"
        );
        assert!(
            elapsed < Duration::from_millis(600),
            "ticket cleanup exceeded its independent fixed grace: {elapsed:?}"
        );
        holder.join().expect("release workbench lock");
        drop(runtime);
        drop(state);
        std::fs::remove_dir_all(root).expect("remove temp root");
    }

    #[test]
    fn job_cancel_is_bounded_when_an_unrelated_exchange_holds_the_runtime_lock() {
        let (root, state) = empty_state();
        let runtime = state.runtime_bridge();
        let inner = Arc::clone(&runtime.inner);
        let (locked_tx, locked_rx) = std::sync::mpsc::sync_channel(1);
        let holder = std::thread::spawn(move || {
            let _guard = inner.lock().expect("workbench lock");
            locked_tx.send(()).expect("announce held lock");
            std::thread::sleep(Duration::from_millis(500));
        });
        locked_rx.recv().expect("wait for held workbench lock");
        let started_at = Instant::now();

        let error = runtime
            .cancel_for_actor_with_timeout(
                "resource-index-actor-e2e",
                &test_trace_context(),
                &LlmToolboxJobRef {
                    job_id: "resource-index-run-cancel-bounded".to_owned(),
                    step_id: "attempt-1".to_owned(),
                },
                Duration::from_millis(40),
            )
            .expect_err("the blocked cancel exchange must time out");
        let elapsed = started_at.elapsed();

        assert_eq!(error.code, "llm.workbench.request_timed_out");
        assert!(
            elapsed < Duration::from_millis(300),
            "job cancel escaped its control-plane deadline: {elapsed:?}"
        );
        holder.join().expect("release workbench lock");
        drop(runtime);
        drop(state);
        std::fs::remove_dir_all(root).expect("remove temp root");
    }

    #[test]
    fn cancelling_a_job_interrupts_only_its_active_sidecar_exchanges() {
        let registry = Mutex::new(BTreeMap::new());
        let first = Arc::new(AtomicBool::new(false));
        let second = Arc::new(AtomicBool::new(false));
        registry.lock().expect("registry").insert(
            ("job-a".to_owned(), "step-a".to_owned()),
            vec![Arc::clone(&first)],
        );
        registry.lock().expect("registry").insert(
            ("job-b".to_owned(), "step-b".to_owned()),
            vec![Arc::clone(&second)],
        );

        interrupt_job_exchanges(
            &registry,
            &LlmToolboxJobRef {
                job_id: "job-a".to_owned(),
                step_id: "step-a".to_owned(),
            },
        );

        assert!(first.load(Ordering::Acquire));
        assert!(!second.load(Ordering::Acquire));
        interrupt_all_job_exchanges(&registry);
        assert!(second.load(Ordering::Acquire));
    }

    #[test]
    fn cancelling_a_run_interrupts_only_its_active_sidecar_exchanges() {
        let registry = Mutex::new(BTreeMap::new());
        let first = Arc::new(AtomicBool::new(false));
        let second = Arc::new(AtomicBool::new(false));
        registry
            .lock()
            .expect("registry")
            .insert("run-a".to_owned(), vec![Arc::clone(&first)]);
        registry
            .lock()
            .expect("registry")
            .insert("run-b".to_owned(), vec![Arc::clone(&second)]);

        interrupt_run_exchanges(&registry, "run-a");

        assert!(first.load(Ordering::Acquire));
        assert!(!second.load(Ordering::Acquire));
        interrupt_all_run_exchanges(&registry);
        assert!(second.load(Ordering::Acquire));
    }

    #[test]
    fn task_activity_does_not_start_a_worker_and_busy_is_not_idle() {
        let (root, state) = empty_state();
        let trace = || {
            TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace")
        };
        assert_eq!(
            state.task_activity(trace()),
            (
                Some(false),
                Ok((
                    yichen_contracts::WorkbenchTaskActivityCounts::default(),
                    false
                ))
            )
        );
        let inner = state.inner.lock().expect("hold runtime lock");
        assert!(inner.active.is_none());
        let started = Instant::now();
        assert_eq!(
            state.task_activity(trace()),
            (None, Err("system_activity.workbench_busy"))
        );
        assert!(started.elapsed() < Duration::from_millis(50));
        drop(inner);
        drop(state);
        std::fs::remove_dir_all(root).expect("remove temp root");
    }

    fn task_activity_unconfigured_health() -> serde_json::Value {
        serde_json::json!({
            "protocol": LLM_WORKBENCH_RUNTIME_PROTOCOL,
            "status": "ready",
            "chat": {
                "status": "unconfigured",
                "diagnostic_code": "llm.workbench.chat_unconfigured",
            },
            "ocr": {"status": "healthy", "active_tasks": 0},
        })
    }

    #[test]
    fn task_activity_nochat_health_requires_complete_idle_proof() {
        let health = task_activity_unconfigured_health();
        assert!(unconfigured_workbench_is_idle(health.clone()));
        for (pointer, value) in [
            ("/protocol", serde_json::json!("other-protocol")),
            ("/status", serde_json::json!("failed")),
            ("/chat/status", serde_json::json!("configured")),
            (
                "/chat/diagnostic_code",
                serde_json::json!("llm.workbench.bootstrap_failed"),
            ),
            ("/ocr/status", serde_json::json!("unhealthy")),
            ("/ocr/active_tasks", serde_json::json!(1)),
            ("/ocr/active_tasks", serde_json::json!(-1)),
            ("/ocr/active_tasks", serde_json::json!(0.0)),
            ("/ocr/active_tasks", serde_json::json!("0")),
            ("/ocr/active_tasks", serde_json::json!(false)),
            ("/ocr/active_tasks", serde_json::json!(u64::MAX)),
        ] {
            let mut invalid = health.clone();
            *invalid.pointer_mut(pointer).expect("health field") = value;
            assert!(!unconfigured_workbench_is_idle(invalid), "{pointer}");
        }
        for pointer in [
            "/protocol",
            "/status",
            "/chat",
            "/chat/status",
            "/chat/diagnostic_code",
            "/ocr",
            "/ocr/status",
            "/ocr/active_tasks",
        ] {
            let mut invalid = health.clone();
            *invalid.pointer_mut(pointer).expect("health field") = serde_json::Value::Null;
            assert!(!unconfigured_workbench_is_idle(invalid), "{pointer}");
        }
        let mut configured = health.clone();
        configured.as_object_mut().expect("health object").remove("chat");
        assert!(!unconfigured_workbench_is_idle(configured));
        let mut missing = health;
        missing["ocr"]
            .as_object_mut()
            .expect("ocr object")
            .remove("active_tasks");
        assert!(!unconfigured_workbench_is_idle(missing));
        assert!(!unconfigured_workbench_is_idle(serde_json::json!({})));
    }

    #[cfg(windows)]
    #[test]
    fn task_activity_nochat_ready_allows_exit_plan_without_hiding_busy_or_failed_reads() {
        use yichen_contracts::{
            CommandEnvelope, CommandOutcome, DesktopExitPlanRequest, SIDECAR_PROTOCOL_VERSION,
            SidecarHelloAccepted, SidecarOutboundFrame,
        };

        let (root, state) = empty_state();
        let runtime = root.join("activity-fixture");
        let resources = runtime.join("_internal");
        std::fs::create_dir_all(&resources).expect("fixture resources");
        let response_path = runtime.join("response.json");
        let requests_path = runtime.join("requests.txt");
        let write_response = |health, health_failure, task_list| {
            std::fs::write(
                &response_path,
                serde_json::to_vec(&serde_json::json!({
                    "health": health, "health_failure": health_failure, "task_list": task_list,
                }))
                .expect("fixture response JSON"),
            )
            .expect("write fixture response");
        };
        let idle_health = task_activity_unconfigured_health();
        write_response(idle_health.clone(), false, serde_json::Value::Null);
        let accepted = serde_json::to_string(&SidecarOutboundFrame::HelloAccepted(
            SidecarHelloAccepted::current(),
        ))
        .expect("hello acceptance");
        // This is an authenticated protocol fixture, not an AI host or model.
        let script = format!(
            r#"$ErrorActionPreference = 'Stop'
while ($null -ne ($line = [Console]::In.ReadLine())) {{
  $frame = $line | ConvertFrom-Json
  if ($frame.type -eq 'hello') {{
    if ($frame.session_token -ne $env:YICHEN_LLM_WORKBENCH_SESSION_TOKEN) {{ exit 23 }}
    [Console]::Out.WriteLine('{accepted}')
  }} elseif ($frame.type -eq 'request') {{
    [IO.File]::AppendAllText("$PSScriptRoot\requests.txt", $frame.operation + [Environment]::NewLine)
    $response = Get-Content -Raw -LiteralPath "$PSScriptRoot\response.json" | ConvertFrom-Json
    $failure = $false
    if ($frame.operation -eq 'system.health') {{
      $failure = $response.health_failure
      $payload = $response.health
    }} elseif ($frame.operation -eq 'llm.observation.task.list') {{
      $failure = $null -eq $response.task_list
      $payload = $response.task_list
    }} elseif ($frame.operation -eq 'llm.control.snapshot') {{
      $payload = @{{ schema_version='2.0'; operation='llm.control.snapshot.result'; model_settings=@{{default_main_model_ref=$null}} }}
    }} else {{ exit 24 }}
    if ($failure) {{
      $reply = @{{ type='failure'; protocol_version={SIDECAR_PROTOCOL_VERSION}; request_id=$frame.request_id; sequence=1; code='llm.workbench.operation_failed'; retryable=$false }}
    }} else {{
      $reply = @{{ type='result'; protocol_version={SIDECAR_PROTOCOL_VERSION}; request_id=$frame.request_id; sequence=1; payload=$payload }}
    }}
    [Console]::Out.WriteLine(($reply | ConvertTo-Json -Depth 32 -Compress))
  }} elseif ($frame.type -eq 'shutdown') {{ break }}
}}
"#
        );
        std::fs::write(runtime.join("fixture.ps1"), script).expect("fixture script");
        let executable = runtime.join("fixture.cmd");
        std::fs::write(&executable, "@echo off\r\npwsh.exe -NoLogo -NoProfile -NonInteractive -File \"%~dp0fixture.ps1\"\r\n")
            .expect("fixture launcher");
        let profile = ManagedSidecarProfile::new(
            LLM_WORKBENCH_PROCESS_ID,
            LLM_WORKBENCH_SESSION_TOKEN_ENVIRONMENT,
            LLM_WORKBENCH_RUNTIME_PROTOCOL,
            "llm.workbench",
        )
        .expect("workbench profile");
        let config = ManagedSidecarConfig::new(
            profile,
            executable,
            resources,
            root.join("worker-data"),
        )
        .expect("managed fixture config");
        let mut manager = ManagedSidecarManager::new(config).expect("managed fixture");
        manager.start().expect("authenticated ready fixture");
        assert_eq!(manager.snapshot().phase, ProcessPhase::Running);
        state.inner.lock().expect("install fixture").active = Some(ActiveLlmWorkbench {
            person_id: "person-a".to_owned(),
            manager_instance_ref: "activity-fixture".to_owned(),
            fixed_routes: FixedRouteBinding::default(),
            manager,
            private_tool_routes: BTreeMap::new(),
            schedule_poll: None,
            beichen_control: None,
            schedule_effect_route: None,
        });
        let management = state
            .observe_control_snapshot("person-a", test_trace_context())
            .expect("NoChat management remains ready");
        assert_eq!(management["operation"], "llm.control.snapshot.result");
        assert!(management["model_settings"]["default_main_model_ref"].is_null());

        let beichen = crate::beichen::DesktopBeichenState::new(state.data_root.clone());
        let lifecycle =
            crate::lifecycle::DesktopLifecycleState::new(&state.data_root).expect("lifecycle");
        let plan_request = |id| {
            CommandEnvelope::new(
                test_trace_context(),
                id,
                "desktop.exit_plan",
                DesktopExitPlanRequest {},
            )
            .expect("plan request")
        };
        let collect = |now| {
            crate::system_job_status::collect_activity(now, test_trace_context(), &beichen, &state)
        };
        let response = lifecycle
            .handle_exit_plan(plan_request("nochat-exit-plan"), collect)
            .expect("plan response");
        let CommandOutcome::Succeeded { data: plan } = response.outcome else {
            panic!("strict NoChat idle health must permit an exit plan");
        };
        assert_eq!(plan.activity.workbench_running, Some(true));
        assert_eq!(
            plan.activity.workbench_tasks,
            Some(yichen_contracts::WorkbenchTaskActivityCounts::default())
        );
        assert!(!plan.activity.workbench_tasks_has_more);
        assert!(plan.activity.errors.is_empty());
        assert!(
            !lifecycle.exit_approved(),
            "the fixture must not confirm or execute shutdown"
        );

        let mut busy_health = idle_health.clone();
        busy_health["ocr"]["active_tasks"] = serde_json::json!(1);
        for (health, health_failure) in [
            (busy_health, false),
            (idle_health.clone(), true),
            (serde_json::json!({}), false),
        ] {
            write_response(health, health_failure, serde_json::Value::Null);
            let response = lifecycle
                .handle_exit_plan(plan_request("nochat-rejected-plan"), collect)
                .expect("rejected plan response");
            let CommandOutcome::Failed { error } = response.outcome else {
                panic!("busy, failed, or incomplete health cannot permit an exit plan");
            };
            assert_eq!(error.code, "system_activity.workbench_request_failed");
        }

        let task_list = serde_json::json!({
            "schema_version": "2.0", "operation": "llm.control.observation.task.list.result",
            "tasks": [{"execution_ref": "task:queued", "lifecycle_state": "queued"},
                {"execution_ref": "task:active", "lifecycle_state": "active"}],
            "next_cursor": "cursor:next",
        });
        let mut configured_health = idle_health.clone();
        configured_health.as_object_mut().expect("health object").remove("chat");
        write_response(configured_health, false, task_list);
        assert_eq!(
            state.task_activity(test_trace_context()),
            (Some(true), Ok((
                yichen_contracts::WorkbenchTaskActivityCounts {
                    queued: 1,
                    active: 1,
                    ..yichen_contracts::WorkbenchTaskActivityCounts::default()
                },
                true,
            )))
        );
        write_response(idle_health, false, serde_json::json!({"tasks": []}));
        assert_eq!(
            state.task_activity(test_trace_context()),
            (Some(true), Err("system_activity.workbench_response_invalid")),
            "a malformed successful list must not use the NoChat fallback"
        );
        assert_eq!(
            std::fs::read_to_string(requests_path)
                .expect("correlated request log")
                .lines()
                .collect::<Vec<_>>(),
            vec![
                "system.health", "llm.control.snapshot",
                "llm.observation.task.list", "system.health",
                "llm.observation.task.list", "system.health",
                "llm.observation.task.list", "system.health",
                "llm.observation.task.list", "system.health",
                "llm.observation.task.list", "llm.observation.task.list",
            ]
        );
        state
            .inner
            .lock()
            .expect("stop fixture")
            .active
            .as_mut()
            .expect("active fixture")
            .manager
            .stop(StopReason::UserRequest)
            .expect("normal fixture shutdown");
        drop(lifecycle);
        drop(beichen);
        drop(state);
        std::fs::remove_dir_all(root).expect("remove isolated activity fixture");
    }

    #[test]
    fn local_task_reads_yield_to_the_real_business_lock_and_leave_other_registered_owners_readable()
    {
        use yichen_contracts::{
            StandardTaskAction, StandardTaskControlRequest, StandardTaskListRequest,
            StandardTaskProjection, StandardTaskReference, StandardTaskTypeDeclaration,
        };
        use yichen_jobs::{
            LocalTaskOwnerScope, StandardTaskOwnerAdapter, StandardTaskProviderError,
            StandardTaskProviderPage, StandardTaskProviderRegistration,
            StandardTaskProviderRegistry,
        };

        struct TestOwner {
            workbench: Option<Arc<DesktopLlmWorkbenchState>>,
            reads: Arc<std::sync::atomic::AtomicUsize>,
        }
        impl StandardTaskOwnerAdapter for TestOwner {
            fn supported_actions(&self) -> &[StandardTaskAction] {
                &[]
            }
            fn list(
                &self,
                scope: &LocalTaskOwnerScope,
                _provider: &StandardTaskProviderRegistration,
                request: &StandardTaskListRequest,
            ) -> Result<StandardTaskProviderPage, StandardTaskProviderError> {
                if let Some(state) = &self.workbench {
                    assert_eq!(
                        state.local_task_projection_request(
                            "native-person",
                            &scope.principal_id,
                            &scope.workspace_id,
                            "local.standard_task.list",
                            serde_json::to_value(request).expect("request")
                        ),
                        Err("standard_task.owner_busy")
                    );
                    return Err(StandardTaskProviderError::OwnerBusy);
                }
                self.reads.fetch_add(1, Ordering::SeqCst);
                Ok(StandardTaskProviderPage {
                    tasks: Vec::new(),
                    has_more: false,
                })
            }
            fn get(
                &self,
                _: &LocalTaskOwnerScope,
                _: &StandardTaskReference,
            ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
                Err(StandardTaskProviderError::TaskNotFound)
            }
            fn control(
                &self,
                _: &LocalTaskOwnerScope,
                _: &StandardTaskControlRequest,
            ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
                Err(StandardTaskProviderError::ActionUnavailable)
            }
        }

        let (root, state) = empty_state();
        let state = Arc::new(state);
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let registry = StandardTaskProviderRegistry::default();
        let scope = LocalTaskOwnerScope {
            principal_id: "native-owner".to_owned(),
            workspace_id: "personal-source".to_owned(),
        };
        let inner = state.inner.lock().expect("original long business holder");
        let started = Instant::now();
        for operation in [
            "local.standard_task.list",
            "local.standard_task.get",
            "local.standard_task.report",
        ] {
            assert_eq!(
                state.local_task_projection_request(
                    "native-person",
                    &scope.principal_id,
                    &scope.workspace_id,
                    operation,
                    serde_json::json!({})
                ),
                Err("standard_task.owner_busy")
            );
        }
        let mut providers = Vec::new();
        for (provider_id, workbench) in [
            ("a.workbench", Some(Arc::clone(&state))),
            ("b.resource", None),
            ("c.postgres", None),
        ] {
            let adapter_id = format!("{provider_id}.test");
            registry
                .install_adapter(
                    &adapter_id,
                    Arc::new(TestOwner {
                        workbench,
                        reads: Arc::clone(&reads),
                    }),
                )
                .expect("finite test owner");
            providers.push(StandardTaskProviderRegistration {
                provider_id: provider_id.to_owned(),
                display_name: "test".to_owned(),
                task_types: vec![StandardTaskTypeDeclaration {
                    type_id: format!("{provider_id}.task"),
                    type_version: 1,
                    owner_adapter: adapter_id,
                    display_name: "test".to_owned(),
                    actions: Vec::new(),
                }],
            });
        }
        registry
            .replace_providers(providers)
            .expect("legal registered test sources");
        let result = registry
            .list(
                &scope,
                &StandardTaskListRequest {
                    schema_version: 1,
                    provider_id: None,
                    type_id: None,
                    limit: 20,
                },
            )
            .expect("single busy source is local");
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        assert_eq!(
            result
                .providers
                .iter()
                .filter(|source| source.available)
                .count(),
            2
        );
        assert_eq!(
            result.providers[0].error_code.as_deref(),
            Some("standard_task.owner_busy")
        );
        assert!(started.elapsed() < Duration::from_millis(100));
        assert!(inner.active.is_none());
        drop(inner);
        for operation in [
            "local.standard_task.list",
            "local.standard_task.get",
            "local.standard_task.report",
        ] {
            assert_eq!(
                state.local_task_projection_request(
                    "native-person",
                    &scope.principal_id,
                    &scope.workspace_id,
                    operation,
                    serde_json::json!({})
                ),
                Err("standard_task.owner_not_ready")
            );
        }
        assert_eq!(
            state.local_task_projection_request(
                "native-person",
                &scope.principal_id,
                &scope.workspace_id,
                "local.standard_task.submit",
                serde_json::json!({})
            ),
            Err("standard_task.request_invalid")
        );
        drop(registry);
        drop(state);
        std::fs::remove_dir_all(root).expect("remove owned empty-state fixture");
    }

    #[test]
    fn remote_task_passive_reads_yield_without_owner_browser_callback_or_runtime_activation() {
        use crate::remote_component_task_scope::{
            PreparedRemoteComponentTaskScope, RemoteComponentTaskOperation as Operation,
        };
        use yichen_identity::{
            ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError, SecretBytes,
        };
        struct UnusedSecrets;
        impl ProtectedSecretStore for UnusedSecrets {
            fn store_new(
                &self,
                _: &ProtectedSecretRef,
                _: &SecretBytes,
            ) -> Result<(), ProtectedSecretStoreError> {
                panic!("passive task observation must not write credentials")
            }
            fn load(
                &self,
                _: &ProtectedSecretRef,
            ) -> Result<SecretBytes, ProtectedSecretStoreError> {
                panic!("passive task observation must not load credentials")
            }
            fn delete(&self, _: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
                panic!("passive task observation must not delete credentials")
            }
        }
        let (native, owner, producer) = crate::remote_component_task_scope::tests::fixture();
        let scope = PreparedRemoteComponentTaskScope::prepare(
            &native,
            &owner,
            "current-instance",
            producer,
        )
        .expect("captured scope");
        let (root, state) = empty_state();
        let identity = crate::auth::DesktopIdentityState::new_with_secret_store_for_test(
            state.data_root.clone(),
            "a".repeat(64),
            Box::new(UnusedSecrets),
        );
        let inner = state.inner.lock().expect("held original business lock");
        for operation in [
            Operation::Get,
            Operation::List,
            Operation::ReportPull,
            Operation::AdmissionStatus,
        ] {
            let task = serde_json::json!({ "schema_version": "2.0", "operation": operation.standard_operation() });
            assert_eq!(
                state.remote_component_task_request(
                    &identity,
                    &scope,
                    operation,
                    crate::ipc::fresh_trace().expect("trace"),
                    task
                ),
                Err("standard_task.owner_busy")
            );
        }
        assert!(inner.active.is_none());
        assert!(
            state
                .browser_service_app
                .lock()
                .expect("no App callback")
                .is_none()
        );
        drop(inner);
        for operation in [
            Operation::Get,
            Operation::List,
            Operation::ReportPull,
            Operation::AdmissionStatus,
        ] {
            let task = serde_json::json!({ "schema_version": "2.0", "operation": operation.standard_operation() });
            assert_eq!(
                state.remote_component_task_request(
                    &identity,
                    &scope,
                    operation,
                    crate::ipc::fresh_trace().expect("trace"),
                    task
                ),
                Err("standard_task.owner_not_ready")
            );
        }
        assert_eq!(state.remote_component_task_request(&identity, &scope, Operation::Get, crate::ipc::fresh_trace().expect("trace"),
            serde_json::json!({ "schema_version": "2.0", "operation": "llm.control.task.cancel" })),
            Err("llm.workbench.request_invalid"));
        drop(state);
        std::fs::remove_dir_all(root).expect("remove owned empty-state fixture");
    }

    #[test]
    fn workbench_observation_priority_includes_waiters_and_does_not_queue_observers() {
        let mutex = Arc::new(WorkbenchPriorityMutex::new(0usize));
        let observed = mutex.try_observe_lock().expect("idle observation");
        let business_mutex = Arc::clone(&mutex);
        let business = thread::spawn(move || {
            let mut state = business_mutex.lock().expect("business acquisition");
            *state += 1;
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        while !mutex.business_pending() && Instant::now() < deadline {
            thread::yield_now();
        }
        assert!(
            mutex.business_pending(),
            "waiting business is visible before it owns the lock"
        );
        assert!(matches!(
            mutex.try_observe_lock(),
            Err(TryLockError::WouldBlock)
        ));
        drop(observed);
        business.join().expect("business completed");
        assert!(!mutex.business_pending());
        assert_eq!(*mutex.try_observe_lock().expect("fresh observation"), 1);
        let intent = mutex.business_intent();
        assert!(matches!(
            mutex.try_observe_lock(),
            Err(TryLockError::WouldBlock)
        ));
        drop(intent);
        assert!(mutex.try_observe_lock().is_ok());
    }

    #[test]
    fn task_activity_counts_preserve_lifecycle_and_pagination() {
        let states = [
            "queued",
            "active",
            "waiting_for_beichen",
            "cancelling",
            "finalizing",
            "terminal",
        ];
        let value = serde_json::json!({
            "schema_version": "2.0", "operation": "llm.control.observation.task.list.result",
            "tasks": states.iter().enumerate().map(|(index, state)| serde_json::json!({
                "execution_ref": format!("task:{index}"), "lifecycle_state": state,
            })).collect::<Vec<_>>(),
            "next_cursor": "cursor:next",
        });
        assert_eq!(
            task_activity_counts(value),
            Ok((
                yichen_contracts::WorkbenchTaskActivityCounts {
                    queued: 1,
                    active: 1,
                    waiting: 1,
                    cancelling: 1,
                    finalizing: 1,
                },
                true
            ))
        );
        assert_eq!(
            task_activity_counts(serde_json::json!({ "tasks": [] })),
            Err("system_activity.workbench_response_invalid")
        );
    }

    #[test]
    fn control_settings_patch_is_a_bounded_v2_payload_without_a_caller_grant() {
        let value = serde_json::to_value(LlmWorkbenchControlSettingsPatch {
            default_main_model_ref: Some(Some("model:primary".to_owned())),
            active_main_slots: Some(2),
            compression_target_tokens: Some(256_000),
            ..LlmWorkbenchControlSettingsPatch::default()
        })
        .expect("serialize control patch");

        assert_eq!(value["default_main_model_ref"], "model:primary");
        assert_eq!(value["active_main_slots"], 2);
        assert_eq!(value["compression_target_tokens"], 256_000);
        assert!(value.get("caller_grant").is_none());
        assert!(value.get("role_default_model_refs").is_none());
    }

    #[test]
    fn control_settings_patch_keeps_unconfigured_role_defaults_explicit() {
        let value = serde_json::to_value(LlmWorkbenchControlSettingsPatch {
            default_main_model_ref: Some(Some("model:primary".to_owned())),
            role_default_model_refs: Some(LlmWorkbenchRoleModelDefaultsPatch {
                chat: Some("model:primary".to_owned()),
                ..LlmWorkbenchRoleModelDefaultsPatch::default()
            }),
            ..LlmWorkbenchControlSettingsPatch::default()
        })
        .expect("serialize role defaults patch");

        assert_eq!(value["role_default_model_refs"]["chat"], "model:primary");
        assert_eq!(
            value["role_default_model_refs"]["vision"],
            serde_json::Value::Null
        );
        assert_eq!(
            value["role_default_model_refs"]["text_to_speech"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn control_settings_patch_preserves_omitted_null_and_bound_main_model() {
        for expected in [
            serde_json::json!({"agent_name_display_locale": "en"}),
            serde_json::json!({"default_main_model_ref": null}),
            serde_json::json!({"default_main_model_ref": "model:primary"}),
        ] {
            let patch: LlmWorkbenchControlSettingsPatch =
                serde_json::from_value(expected.clone()).expect("valid partial patch");
            assert_eq!(
                serde_json::to_value(patch).expect("forward patch"),
                expected
            );
        }
        assert!(
            serde_json::from_value::<LlmWorkbenchControlSettingsPatch>(
                serde_json::json!({"default_main_model_ref": 42})
            )
            .is_err()
        );
    }

    #[test]
    fn control_settings_apply_passes_default_and_child_permissions_with_nullable_reviewer() {
        let base = serde_json::json!({
            "default_main_model_ref": "model:primary",
            "role_default_model_refs": {
                "chat": "model:primary", "vision": null, "embedding": null, "rerank": null,
                "image_generation": null, "video_generation": null,
                "speech_to_text": null, "text_to_speech": null,
            },
            "allowed_child_model_refs": ["model:primary"],
        });
        for reviewer in [
            None,
            Some(serde_json::Value::Null),
            Some(serde_json::json!("model:reviewer")),
        ] {
            let mut patch = base.clone();
            if let Some(reviewer) = reviewer {
                patch["default_approval_model_ref"] = reviewer;
            }
            let decoded =
                serde_json::from_value::<LlmWorkbenchControlApplyPayload>(serde_json::json!({
                    "expected_settings_revision": 1,
                    "patch": patch.clone(),
                }))
                .expect("accept the model settings payload at the desktop boundary");
            assert_eq!(decoded.expected_settings_revision, 1);
            assert_eq!(
                serde_json::to_value(decoded.patch).expect("forward patch"),
                patch
            );
        }
        for (field, value) in [
            ("default_approval_model_ref", serde_json::json!(42)),
            ("caller_grant", serde_json::json!({})),
        ] {
            let mut patch = base.clone();
            patch[field] = value;
            assert!(serde_json::from_value::<LlmWorkbenchControlSettingsPatch>(patch).is_err());
        }
    }

    #[test]
    fn control_settings_patch_rejects_explicit_null_for_nonnullable_fields() {
        for field in [
            "role_default_model_refs",
            "allowed_child_model_refs",
            "child_model_selection_policy",
            "default_reasoning_option_ref",
            "active_main_slots",
            "child_slots_per_main",
            "compression_target_tokens",
            "agent_name_display_locale",
        ] {
            let mut payload = serde_json::json!({"default_main_model_ref": "model:primary"});
            payload[field] = serde_json::Value::Null;
            assert!(
                serde_json::from_value::<LlmWorkbenchControlSettingsPatch>(payload).is_err(),
                "explicit null must not become omission: {field}"
            );
        }
    }

    #[test]
    fn provider_test_payload_only_accepts_configured_model_selectors() {
        let payload = serde_json::json!({"channel_id": "fixture", "model_id": "fixture-model"});
        assert!(serde_json::from_value::<LlmWorkbenchProviderTestPayload>(payload.clone()).is_ok());
        for field in ["person_id", "caller_scope", "data_root", "credential_value", "endpoint", "prompt"] {
            let mut forged = payload.clone();
            forged[field] = serde_json::json!("forged");
            assert!(serde_json::from_value::<LlmWorkbenchProviderTestPayload>(forged).is_err());
        }
        assert!(serde_json::from_value::<LlmWorkbenchProviderTestPayload>(serde_json::json!({
            "channel_id": "fixture", "model_id": null,
        })).is_err());
    }

    #[test]
    fn provider_management_payload_cannot_choose_an_identity_or_credential_owner() {
        let payload = serde_json::json!({
            "expected_revision": 3,
            "mutation": {
                "mutation_kind": "set_credential",
                "channel_id": "test-channel",
                "expected_credential_generation": 2,
                "credential_value": "test-only-key",
            },
        });
        assert!(
            serde_json::from_value::<LlmWorkbenchProviderApplyPayload>(payload.clone()).is_ok()
        );
        for field in ["person_id", "caller_scope", "data_root"] {
            let mut forged = payload.clone();
            forged[field] = serde_json::json!("forged");
            assert!(serde_json::from_value::<LlmWorkbenchProviderApplyPayload>(forged).is_err());
        }
        let mut forged = payload;
        forged["mutation"]["credential_ref"] = serde_json::json!("foreign-credential");
        assert!(serde_json::from_value::<LlmWorkbenchProviderApplyPayload>(forged).is_err());
        assert_eq!(
            provider_management_failure_code("llm.workbench.providers.active_tasks"),
            Some("llm.workbench.providers.active_tasks")
        );
        assert_eq!(
            provider_management_failure_code("private error: secret-value"),
            None
        );
    }

    #[test]
    fn provider_channel_save_forwards_credential_intent_and_retry_identity() {
        let mutation = serde_json::json!({
            "mutation_kind": "put_channel", "channel": {"channel_id": "fixture"},
            "credential_action": "set", "expected_credential_generation": 0,
            "credential_value": "fixture-only-key",
        });
        let payload: LlmWorkbenchProviderApplyPayload = serde_json::from_value(serde_json::json!({
            "expected_revision": 3, "caller_idempotency_key": "retry-fixture", "mutation": mutation,
        }))
        .expect("coordinated channel save");
        assert_eq!(
            payload.caller_idempotency_key.as_deref(),
            Some("retry-fixture")
        );
        assert_eq!(
            serde_json::to_value(payload.mutation).expect("serialize business mutation"),
            mutation
        );
    }

    #[test]
    fn provider_management_detail_codes_survive_without_echoing_unknown_values() {
        for code in [
            "llm.workbench.chat_unconfigured",
            "llm.workbench.providers.models_required",
            "llm.workbench.providers.model_invalid",
            "llm.workbench.providers.base_url_insecure",
            "llm.workbench.providers.auth_kind_immutable",
            "llm.workbench.providers.receipt_capacity_exhausted",
            "llm.workbench.web.persisted_rebuild_failed",
            "llm.workbench.ocr.policy_store_unavailable",
            "llm.workbench.request_invalid",
        ] {
            assert_eq!(provider_management_failure_code(code), Some(code));
        }
        for unknown in [
            "llm.workbench.chat_unconfigured.extra",
            "llm.workbench.chat_unconfigured?key=private",
            "llm.workbench.providers.private_key",
            "llm.workbench.providers.models_required?key=private",
            "private input value",
        ] {
            assert_eq!(provider_management_failure_code(unknown), None);
        }
    }

    #[test]
    fn settings_management_payloads_cannot_choose_identity_or_operation() {
        let web = serde_json::json!({
            "expected_revision": 3,
            "mutation": {
                "mutation_kind": "replace_policy",
                "backend": "local_no_api",
                "default_limit": 8,
                "default_region": "cn-zh",
                "default_safesearch": "moderate",
                "default_time_range": null,
                "request_timeout_seconds": 15,
            },
        });
        assert!(
            serde_json::from_value::<LlmWorkbenchWebManagementApplyPayload>(web.clone()).is_ok()
        );
        for field in ["person_id", "caller_scope", "operation", "credential_ref"] {
            let mut forged = web.clone();
            forged[field] = serde_json::json!("forged");
            assert!(
                serde_json::from_value::<LlmWorkbenchWebManagementApplyPayload>(forged).is_err()
            );
        }
        for field in ["person_id", "operation", "credential_ref"] {
            let mut forged = web.clone();
            forged["mutation"][field] = serde_json::json!("forged");
            assert!(
                serde_json::from_value::<LlmWorkbenchWebManagementApplyPayload>(forged).is_err()
            );
        }

        let ocr = serde_json::json!({"expected_revision": 2, "enabled": false});
        assert!(
            serde_json::from_value::<LlmWorkbenchOcrSettingsUpdateRequest>(ocr.clone()).is_ok()
        );
        for field in ["person_id", "caller_scope", "operation", "data_root"] {
            let mut forged = ocr.clone();
            forged[field] = serde_json::json!("forged");
            assert!(
                serde_json::from_value::<LlmWorkbenchOcrSettingsUpdateRequest>(forged).is_err()
            );
        }
    }

    #[test]
    fn transcript_payload_cannot_choose_an_identity_or_artifact() {
        let payload = serde_json::json!({"execution_ref": format!("task:{}", "a".repeat(64))});
        let parsed = serde_json::from_value::<LlmWorkbenchTaskTranscriptPayload>(payload.clone())
            .expect("valid transcript request");
        assert_eq!(parsed.limit, 50);
        assert!(parsed.cursor.is_none());
        for field in [
            "person_id",
            "caller_scope",
            "data_root",
            "artifact_ref",
            "include_private",
        ] {
            let mut forged = payload.clone();
            forged[field] = serde_json::json!("forged");
            assert!(serde_json::from_value::<LlmWorkbenchTaskTranscriptPayload>(forged).is_err());
        }
    }

    #[test]
    fn workbench_runtime_uses_its_own_program_and_data_roots() {
        let root = std::env::temp_dir().join(format!(
            "yichen-llm-workbench-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("root");
        let executable = root.join("yichen.exe");
        std::fs::write(&executable, b"test").expect("executable");
        let data = root.join("data");
        let layout = DataRootLayout::initialize(&executable, Some(&data)).expect("layout");
        let runtime = root.join("workbench-runtime");
        let state =
            DesktopLlmWorkbenchState::with_runtime_override(layout.clone(), Some(runtime.clone()));
        assert_eq!(state.runtime_root(), runtime);
        assert!(
            layout
                .directory(DataDirectory::LlmWorkbenchSidecar)
                .ends_with("sidecars/llm-workbench")
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }
}
