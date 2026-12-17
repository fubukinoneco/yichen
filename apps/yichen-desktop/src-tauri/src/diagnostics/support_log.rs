use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Days, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use yichen_contracts::{YichenDiagnosticCode, YichenDiagnosticRecord, YichenDiagnosticResult};

use super::{configure_no_follow, metadata_is_link_or_reparse};

const SCHEMA_VERSION: u16 = 1;
const NAME_SUFFIX: &str = ".jsonl";
const KEEP_DAYS: u64 = 7;
const MAX_RECORD_BYTES: usize = 2 * 1024;
const MAX_DAY_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PENDING_BEICHEN_FAILURES: usize = 64;
const BEICHEN_SLOT_WARNING_INTERVAL: Duration = Duration::from_secs(30);
pub(super) const BEICHEN_ORDINARY_SLOTS_EXHAUSTED: &str = "beichen.ordinary_request_slots_exhausted";
const PERIODIC_FAILURE_REPORT_INTERVAL: Duration = Duration::from_secs(5 * 60);

const LOG_UNAVAILABLE: &str = "yichen.support_log_unavailable";
const LOG_UNSAFE: &str = "yichen.support_log_path_unsafe";
const LOG_UNOWNED: &str = "yichen.support_log_file_unrecognized";
const LOG_CAPPED: &str = "yichen.support_log_day_limit_reached";
const RETENTION_INCOMPLETE: &str = "yichen.support_log_retention_incomplete";
static PROCESS_LOG: OnceLock<DesktopSupportLog> = OnceLock::new();
static PROCESS_WORKBENCH_LOG: OnceLock<DesktopSupportLog> = OnceLock::new();

pub(crate) fn register_process_log(log: DesktopSupportLog) {
    let _ = PROCESS_LOG.set(log);
}

pub(crate) fn process_log() -> Option<&'static DesktopSupportLog> {
    PROCESS_LOG.get()
}

fn beichen_request_operation_name_allowed(operation: &str) -> bool {
    crate::beichen::is_framework_background_operation(operation)
        || crate::beichen::is_formal_background_operation(operation)
        || yichen_managed_sidecar::beichen_ordinary_diagnostic_operation_allowed(operation)
}

fn beichen_request_operation_class_allowed(operation: &str) -> bool {
    matches!(
        operation,
        "health" | "beichen_task" | "component_task" | "resource_task" | "llm_task"
            | "llm_run" | "llm_control" | "repair_control" | "other"
    )
}

pub(super) fn beichen_request_operation_allowed(operation: &str) -> bool {
    operation == "system.health"
        || beichen_request_operation_name_allowed(operation)
        || beichen_request_operation_class_allowed(operation)
}

pub(super) fn beichen_request_error_kind_allowed(kind: &str) -> bool {
    matches!(
        kind,
        "request_timed_out" | "health_check_timed_out" | "health_check_failed"
            | "protocol_timed_out" | "protocol_disconnected" | "protocol_failed"
            | "protocol_frame_too_large" | "not_running" | "process_containment_failed"
            | "process_id_mismatch" | "authentication_failed" | "random_unavailable"
            | "bootstrap_protocol_mismatch" | "bootstrap_state_invalid"
            | "bootstrap_control_protocol_invalid" | "shutdown_failed" | "shutdown_timed_out"
    )
}

pub(crate) fn register_process_workbench_log(log: DesktopSupportLog) {
    let _ = PROCESS_WORKBENCH_LOG.set(log);
}

pub(crate) fn process_workbench_log() -> Option<&'static DesktopSupportLog> {
    PROCESS_WORKBENCH_LOG.get()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SupportLogDomain {
    Framework,
    Workbench,
}

impl SupportLogDomain {
    fn directory_name(self) -> &'static str {
        match self {
            Self::Framework => "yichen",
            Self::Workbench => "llm_workbench",
        }
    }

    fn source(self) -> &'static str {
        match self {
            Self::Framework => "yichen_desktop",
            Self::Workbench => "llm_workbench",
        }
    }

    fn name_prefix(self) -> &'static str {
        match self {
            Self::Framework => "yichen-support-",
            Self::Workbench => "workbench-support-",
        }
    }
}

#[derive(Clone)]
pub(crate) struct DesktopSupportLog(Arc<SupportLog>);

struct SupportLog {
    domain: SupportLogDomain,
    directory: PathBuf,
    state: Mutex<LogState>,
    beichen_failures: Mutex<PendingBeichenRequestFailures>,
    catalog_reads: Mutex<VecDeque<CatalogReadEvidence>>,
}

struct CatalogReadEvidence {
    observed_at: DateTime<Utc>,
    resource: &'static str,
    gateway_request_id: Option<String>,
    phase: &'static str,
    resolve_busy: u32,
    mailbox_busy: u32,
    elapsed_ms: u64,
    outcome: &'static str,
    availability_revision: Option<u64>,
}

#[derive(Default)]
struct PendingBeichenRequestFailures {
    events: VecDeque<BeichenRequestFailureEvidence>,
    last_slot_warning_at: Option<Instant>,
}

struct BeichenRequestFailureEvidence {
    observed_at: DateTime<Utc>,
    phase: &'static str,
    operation: String,
    worker_generation: u64,
    request_sequence: u64,
    elapsed_ms: u64,
    request_timeout_ms: Option<u64>,
    outcome: Option<&'static str>,
    error_kind: Option<String>,
}

#[derive(Default)]
struct LogState {
    retention_day: Option<NaiveDate>,
    capped_day: Option<NaiveDate>,
    write_warning: Option<&'static str>,
    retention_warning: Option<&'static str>,
    workbench_event_ids: VecDeque<String>,
    beichen_observed_at: HashMap<(&'static str, &'static str), Instant>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LifecycleOperation {
    DataRootReady,
    StartupReady,
    StartupFailed,
    ExitReady,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SchedulerOperation {
    ResourceIndex,
    PlanningArchive,
    FrameworkJobPause,
    FrameworkJobResume,
    FrameworkJobCancel,
    BeichenSelfIdentity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SchedulerOutcome {
    Advanced,
    Completed,
    Deferred,
    Failed,
    Recovered,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BrowserOpenCaller {
    Personal,
    BrowserService,
    BeichenControlled,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BrowserOpenStage {
    ServiceStorage,
    ProfileStorage,
    ProfilePreflight,
    NativeDispatch,
    NativeCreate,
    ControllerAttestation,
    RequestGuard,
    InitialNavigation,
}

#[derive(Serialize)]
pub(crate) struct BrowserOpenFailure<'a> {
    pub caller: BrowserOpenCaller,
    pub stage: BrowserOpenStage,
    pub error_code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_version: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_os_error: Option<i32>,
}

struct PeriodicFailure {
    code: &'static str,
    last_reported: Instant,
    unreported_repeats: u64,
}

/// Only for a single recurring owner check. Do not group distinct job attempts.
pub(crate) struct PeriodicSchedulerObserver<S> {
    scope: Option<S>,
    failure: Option<PeriodicFailure>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PeriodicSchedulerObservation {
    error_code: Option<&'static str>,
    previous_error_code: Option<&'static str>,
    repeated_failures: u64,
    changed: bool,
}

impl<S: Eq> PeriodicSchedulerObserver<S> {
    pub(crate) const fn new() -> Self {
        Self {
            scope: None,
            failure: None,
        }
    }

    pub(crate) fn observe(
        &mut self,
        scope: S,
        checked: Option<Result<bool, &'static str>>,
        now: Instant,
    ) -> Option<PeriodicSchedulerObservation> {
        if self.scope.as_ref() != Some(&scope) {
            self.scope = Some(scope);
            self.failure = None;
        }
        match checked? {
            Ok(changed) => {
                let previous = self.failure.take();
                if !changed && previous.is_none() {
                    return None;
                }
                Some(PeriodicSchedulerObservation {
                    error_code: None,
                    previous_error_code: previous.as_ref().map(|failure| failure.code),
                    repeated_failures: previous.map_or(0, |failure| failure.unreported_repeats),
                    changed,
                })
            }
            Err(code) => {
                if let Some(failure) = self.failure.as_mut().filter(|failure| failure.code == code)
                {
                    failure.unreported_repeats = failure.unreported_repeats.saturating_add(1);
                    if now.saturating_duration_since(failure.last_reported)
                        < PERIODIC_FAILURE_REPORT_INTERVAL
                    {
                        return None;
                    }
                    failure.last_reported = now;
                    return Some(PeriodicSchedulerObservation {
                        error_code: Some(code),
                        previous_error_code: None,
                        repeated_failures: std::mem::take(&mut failure.unreported_repeats),
                        changed: false,
                    });
                }
                let previous = self.failure.replace(PeriodicFailure {
                    code,
                    last_reported: now,
                    unreported_repeats: 0,
                });
                Some(PeriodicSchedulerObservation {
                    error_code: Some(code),
                    previous_error_code: previous.as_ref().map(|failure| failure.code),
                    repeated_failures: previous.map_or(0, |failure| failure.unreported_repeats),
                    changed: false,
                })
            }
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum GatewayOperation {
    ToolSearch,
    ToolDescribe,
    ToolPrepare,
    ToolInvoke,
    ToolTask,
    BusinessQuery,
    BusinessGet,
    BusinessMutate,
    Cognition,
    FormalTask,
    Delivery,
    Other,
}

impl GatewayOperation {
    fn from_host_operation(operation: &str) -> Self {
        use yichen_contracts::{
            YICHEN_TOOL_GATEWAY_DESCRIBE_OPERATION, YICHEN_TOOL_GATEWAY_INVOKE_OPERATION,
            YICHEN_TOOL_GATEWAY_PREPARE_OPERATION, YICHEN_TOOL_GATEWAY_SEARCH_OPERATION,
            YICHEN_TOOL_GATEWAY_TASK_OPERATION,
        };
        match operation {
            YICHEN_TOOL_GATEWAY_SEARCH_OPERATION => Self::ToolSearch,
            YICHEN_TOOL_GATEWAY_DESCRIBE_OPERATION => Self::ToolDescribe,
            YICHEN_TOOL_GATEWAY_PREPARE_OPERATION => Self::ToolPrepare,
            YICHEN_TOOL_GATEWAY_INVOKE_OPERATION => Self::ToolInvoke,
            YICHEN_TOOL_GATEWAY_TASK_OPERATION => Self::ToolTask,
            "xingshi.business.query" => Self::BusinessQuery,
            "xingshi.business.get" => Self::BusinessGet,
            "xingshi.business.mutate" => Self::BusinessMutate,
            "xingshi.formal.poll" => Self::Other,
            value if value.starts_with("xingshi.cognition.") => Self::Cognition,
            value if value.starts_with("xingshi.formal.") => Self::FormalTask,
            "yichen.outbound.desktop_publish" | "yichen.conversation.desktop_response_publish" => {
                Self::Delivery
            }
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkbenchOperation {
    TaskSubmit,
    TaskRead,
    TaskCancel,
    TaskDeliveryAck,
    ConversationTurn,
    ConversationControl,
    ConversationRead,
    Approval,
    PluginMutation,
    Settings,
    Other,
}

impl WorkbenchOperation {
    pub(crate) fn native_operation<'a>(outer_operation: &'a str, payload: &'a Value) -> &'a str {
        if outer_operation == "host.conversation.invoke" {
            payload.get("operation").and_then(Value::as_str).unwrap_or("")
        } else {
            outer_operation
        }
    }

    /// Produces an owned label; request data is not retained.
    pub(crate) fn from_request(outer_operation: &str, payload: &Value) -> Self {
        if outer_operation == "host.conversation.invoke" {
            return Self::from_operation(Self::native_operation(outer_operation, payload));
        }
        if let Some(outer_task) = Self::from_task_wrapper(outer_operation) {
            return payload
                .get("task")
                .and_then(|task| task.get("operation"))
                .and_then(Value::as_str)
                .map_or(outer_task, |operation| {
                    Self::from_task_operation(operation).unwrap_or(Self::Other)
                });
        }
        Self::from_operation(outer_operation)
    }

    fn from_task_wrapper(operation: &str) -> Option<Self> {
        [
            "component.llm_workbench.task.",
            "module.llm_workbench.task.",
            "beichen.llm_workbench.task.",
            "resource.llm_workbench.task.",
        ]
        .into_iter()
        .find_map(|prefix| operation.strip_prefix(prefix))
        .and_then(Self::from_task_suffix)
    }

    fn from_task_operation(operation: &str) -> Option<Self> {
        operation
            .strip_prefix("llm.task.")
            .and_then(Self::from_task_suffix)
            .or_else(|| Self::from_task_wrapper(operation))
    }

    fn from_task_suffix(operation: &str) -> Option<Self> {
        match operation {
            "submit" => Some(Self::TaskSubmit),
            "get" | "list" | "terminal-report.pull" | "terminal_report.pull" => {
                Some(Self::TaskRead)
            }
            "cancel" => Some(Self::TaskCancel),
            "terminal-report.ack" | "terminal_report.ack" => Some(Self::TaskDeliveryAck),
            _ => None,
        }
    }

    fn from_operation(operation: &str) -> Self {
        use yichen_contracts::{
            LLM_CHANNEL_LIST_OPERATION, LLM_TOOLBOX_CANCEL_OPERATION, LLM_TOOLBOX_POLL_OPERATION,
            LLM_TOOLBOX_RELEASE_SESSION_OPERATION, LLM_TOOLBOX_RESOLVE_ROUTE_OPERATION,
            LLM_TOOLBOX_ROUTE_CATALOG_OPERATION, LLM_TOOLBOX_SUBMIT_OPERATION,
            LLM_WORKBENCH_OCR_CATALOG_OPERATION, LLM_WORKBENCH_OCR_POLICY_UPDATE_OPERATION,
            LLM_WORKBENCH_OCR_SETTINGS_GET_OPERATION, LLM_WORKBENCH_OCR_SETTINGS_UPDATE_OPERATION,
            LLM_WORKBENCH_OCR_TASK_CANCEL_OPERATION, LLM_WORKBENCH_OCR_TASK_LIST_OPERATION,
            LLM_WORKBENCH_OCR_TASK_RESULT_OPERATION, LLM_WORKBENCH_OCR_TASK_START_OPERATION,
            LLM_WORKBENCH_OCR_TASK_STATUS_OPERATION, LLM_WORKBENCH_RUN_CANCEL_OPERATION,
            LLM_WORKBENCH_RUN_GET_OPERATION, LLM_WORKBENCH_RUN_LIST_OPERATION,
            LLM_WORKBENCH_RUN_SUBMIT_OPERATION,
        };
        if let Some(operation) = Self::from_task_operation(operation) {
            return operation;
        }
        match operation {
            LLM_TOOLBOX_SUBMIT_OPERATION
            | LLM_WORKBENCH_RUN_SUBMIT_OPERATION
            | LLM_WORKBENCH_OCR_TASK_START_OPERATION
            | "llm.web_search.start" => Self::TaskSubmit,
            LLM_TOOLBOX_CANCEL_OPERATION
            | LLM_WORKBENCH_RUN_CANCEL_OPERATION
            | LLM_WORKBENCH_OCR_TASK_CANCEL_OPERATION
            | "llm.web_search.cancel" => Self::TaskCancel,
            LLM_CHANNEL_LIST_OPERATION
            | LLM_TOOLBOX_POLL_OPERATION
            | LLM_TOOLBOX_RESOLVE_ROUTE_OPERATION
            | LLM_TOOLBOX_ROUTE_CATALOG_OPERATION
            | LLM_WORKBENCH_RUN_GET_OPERATION
            | LLM_WORKBENCH_RUN_LIST_OPERATION
            | LLM_WORKBENCH_OCR_CATALOG_OPERATION
            | LLM_WORKBENCH_OCR_SETTINGS_GET_OPERATION
            | LLM_WORKBENCH_OCR_TASK_LIST_OPERATION
            | LLM_WORKBENCH_OCR_TASK_RESULT_OPERATION
            | LLM_WORKBENCH_OCR_TASK_STATUS_OPERATION
            | "llm.web_search.poll" => Self::TaskRead,
            "llm.interactive.turn.start"
            | "llm.interactive.turn.queue"
            | "llm.interactive.queue.start" => Self::ConversationTurn,
            LLM_TOOLBOX_RELEASE_SESSION_OPERATION
            | "llm.interactive.turn.steer"
            | "llm.interactive.turn.interrupt"
            | "llm.interactive.context.compact"
            | "llm.interactive.queue.update"
            | "llm.interactive.queue.remove"
            | "llm.interactive.queue.reorder"
            | "llm.interactive.voice.stage_chunk"
            | "llm.interactive.voice.transcribe"
            | "llm.interactive.voice.discard"
            | "llm.interactive.voice.speak"
            | "conversation.framework.project.directory.select"
            | "conversation.framework.project.directory.update"
            | "conversation.framework.project.create"
            | "conversation.framework.project.rename"
            | "conversation.framework.project.delete"
            | "conversation.framework.session.create"
            | "conversation.framework.session.rename"
            | "conversation.framework.session.delete"
            | "conversation.framework.attachment.select"
            | "conversation.framework.attachment.add"
            | "conversation.framework.attachment.remove"
            | "conversation.framework.engineering.backup.export" => Self::ConversationControl,
            "llm.interactive.model_options"
            | "llm.interactive.events.read"
            | "llm.interactive.queue.list"
            | "llm.interactive.queue.receipt"
            | "llm.interactive.context.receipt"
            | "llm.interactive.voice.status"
            | "conversation.framework.project.list"
            | "conversation.framework.project.usage"
            | "conversation.framework.session.list"
            | "conversation.framework.session.link.copy"
            | "conversation.framework.session.link.resolve"
            | "conversation.framework.session.sidebar"
            | "conversation.framework.session.history.read"
            | "conversation.framework.agent.view"
            | "conversation.framework.plugin.list"
            | "conversation.framework.plugin.import.preview"
            | "conversation.framework.plugin.page"
            | "conversation.framework.plugin.interactive.session"
            | "conversation.framework.plugin.selection.read"
            | "conversation.framework.plugin.mutation.receipt"
            | "conversation.framework.plugin.mcp.list"
            | "conversation.framework.plugin.mcp.probe"
            | "conversation.framework.sequence.preferences.get"
            | "conversation.framework.compaction.preferences.get"
            | "conversation.framework.permissions.get"
            | "conversation.framework.permissions.defaults"
            | "conversation.framework.session.directories.list"
            | "conversation.framework.attachment.list"
            | "conversation.framework.attachment.preview"
            | "conversation.framework.engineering.backups.list"
            | "conversation.framework.engineering.command.status" => Self::ConversationRead,
            "conversation.framework.approval.resolve" => Self::Approval,
            "conversation.framework.plugin.import.commit"
            | "conversation.framework.plugin.enable"
            | "conversation.framework.plugin.remove"
            | "conversation.framework.plugin.interactive.open"
            | "conversation.framework.plugin.interactive.update"
            | "conversation.framework.plugin.interactive.close"
            | "conversation.framework.plugin.selection.update"
            | "conversation.framework.plugin.mcp.commit"
            | "conversation.framework.plugin.mcp.revoke" => Self::PluginMutation,
            LLM_WORKBENCH_OCR_POLICY_UPDATE_OPERATION
            | LLM_WORKBENCH_OCR_SETTINGS_UPDATE_OPERATION
            | "conversation.framework.session.policy.update"
            | "conversation.framework.sequence.preferences.set"
            | "conversation.framework.compaction.preferences.set"
            | "conversation.framework.permissions.set"
            | "conversation.framework.session.directories.revoke" => Self::Settings,
            _ => Self::Other,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum SupportEvent<'a> {
    Lifecycle {
        operation: LifecycleOperation,
        #[serde(skip_serializing_if = "Option::is_none")]
        release_slot: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        elapsed_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_code: Option<&'a str>,
    },
    Component {
        code: YichenDiagnosticCode,
        outcome: YichenDiagnosticResult,
        #[serde(skip_serializing_if = "Option::is_none")]
        trace_id: Option<&'a str>,
    },
    HostGateway {
        operation: GatewayOperation,
        bridge_outcome: &'static str,
        elapsed_ms: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        trace_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        gateway_request_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        business_disposition: Option<&'static str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_code: Option<&'a str>,
    },
    WorkbenchRequest {
        operation: WorkbenchOperation,
        request_outcome: &'static str,
        elapsed_ms: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        trace_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        turn_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_code: Option<&'a str>,
    },
    WorkbenchCatalogRead {
        resource: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        gateway_request_id: Option<&'a str>,
        phase: &'static str,
        resolve_busy: u32,
        mailbox_busy: u32,
        elapsed_ms: u64,
        outcome: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        availability_revision: Option<u64>,
    },
    WorkbenchConversationObservation {
        turn_id: &'a str,
        stage: &'static str,
        outcome: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        argument_checks: Option<&'a Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        trace_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_code: Option<&'a str>,
    },
    BeichenConversationObservation {
        stage: &'static str,
        reason: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        trace_id: Option<&'a str>,
    },
    BeichenRequestFailure {
        phase: &'a str,
        operation: &'a str,
        worker_generation: u64,
        request_sequence: u64,
        elapsed_ms: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        request_timeout_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        outcome: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_kind: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_code: Option<&'static str>,
    },
    Scheduler {
        operation: SchedulerOperation,
        outcome: SchedulerOutcome,
        elapsed_ms: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        trace_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_code: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        previous_error_code: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        repeated_failures: Option<u64>,
    },
    BrowserOpenFailed(BrowserOpenFailure<'a>),
    CaptureLimitReached,
}

#[derive(Serialize)]
struct SupportRecord<'a> {
    schema_version: u16,
    source: &'static str,
    recorded_at_unix_ms: i64,
    version: &'static str,
    process_id: u32,
    #[serde(flatten)]
    event: SupportEvent<'a>,
}

impl DesktopSupportLog {
    pub(crate) fn new(logs_directory: &Path) -> Self {
        Self::for_domain(logs_directory, SupportLogDomain::Framework)
    }

    /// Requires a securely prepared `logs_directory/llm_workbench` parent.
    pub(crate) fn new_workbench(logs_directory: &Path) -> Self {
        Self::for_domain(logs_directory, SupportLogDomain::Workbench)
    }

    fn for_domain(logs_directory: &Path, domain: SupportLogDomain) -> Self {
        Self(Arc::new(SupportLog {
            domain,
            directory: logs_directory.join(domain.directory_name()).join("support"),
            state: Mutex::new(LogState::default()),
            beichen_failures: Mutex::new(PendingBeichenRequestFailures::default()),
            catalog_reads: Mutex::new(VecDeque::new()),
        }))
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.0.directory
    }

    pub(crate) fn warning_code(&self) -> Option<&'static str> {
        let Ok(state) = self.0.state.lock() else {
            return Some(LOG_UNAVAILABLE);
        };
        state.write_warning.or(state.retention_warning)
    }

    pub(crate) fn record_catalog_read(&self, resource: &'static str, gateway_id: &str,
        phase: &'static str, resolve_busy: u32, mailbox_busy: u32, elapsed: Duration,
        result: &Result<Value, yichen_managed_sidecar::ManagedSidecarSequenceError>) {
        use yichen_managed_sidecar::ManagedSidecarSequenceError as Error;
        if self.0.domain != SupportLogDomain::Workbench
            || !matches!(resource, "control.schedule" | "control.guide" | "control.conversation" | "browser" | "engineering" | "mcp")
            || !matches!(phase, "scope" | "resolve" | "worker" | "mailbox" | "return") {
            return;
        }
        let outcome = match result {
            Err(Error::Busy) => "busy",
            Err(Error::Unavailable) => "unavailable",
            Err(Error::InvalidRequest) => "invalid_request",
            Err(Error::OutcomeUnknown) => "outcome_unknown",
            Ok(value) => match value.get("state").and_then(Value::as_str) {
                Some("current") => "current", Some("available") => "available",
                Some("unavailable") => "business_unavailable", Some("busy") => "business_busy",
                Some("rejected") => "business_rejected", _ => "returned",
            },
        };
        let revision_field = if resource.starts_with("control.") { "revision" } else { "availability_revision" };
        // A directory return is deadline-bound. Never hold it behind log I/O or retention.
        let Ok(mut pending) = self.0.catalog_reads.try_lock() else { return };
        if pending.len() == 256 { pending.pop_front(); }
        pending.push_back(CatalogReadEvidence { observed_at: Utc::now(), resource,
            gateway_request_id: Some(gateway_id).filter(|id| id.strip_prefix("gateway-")
                .is_some_and(|suffix| lower_hex(suffix, 32))).map(str::to_owned),
            phase, resolve_busy, mailbox_busy, elapsed_ms: elapsed_ms(elapsed), outcome,
            availability_revision: result.as_ref().ok().and_then(|value| value.get(revision_field))
                .and_then(Value::as_u64),
        });
    }

    pub(crate) fn record_lifecycle(
        &self,
        operation: LifecycleOperation,
        release_slot: Option<&str>,
        elapsed: Option<Duration>,
        error_code: Option<&'static str>,
    ) {
        self.record(SupportEvent::Lifecycle {
            operation,
            release_slot: release_slot.filter(|value| lower_hex(value, 16) || lower_hex(value, 64)),
            elapsed_ms: elapsed.map(elapsed_ms),
            error_code: error_code.filter(|value| stable_error_code(value)),
        });
    }

    pub(crate) fn record_browser_open_failure(&self, failure: BrowserOpenFailure<'_>) {
        if !stable_error_code(failure.error_code) {
            return;
        }
        self.record(SupportEvent::BrowserOpenFailed(BrowserOpenFailure {
            trace_id: failure.trace_id.filter(|value| lower_hex(value, 32)),
            runtime_version: failure.runtime_version.filter(|value| {
                value.len() <= 23
                    && value.split('.').count() == 4
                    && value.split('.').all(|part| {
                        !part.is_empty() && part.len() <= 5 && part.bytes().all(|byte| byte.is_ascii_digit())
                    })
            }),
            native_code: failure.native_code.filter(|value| {
                value.len() <= 64 && value.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                })
            }),
            ..failure
        }));
    }

    pub(super) fn record_component(&self, record: &YichenDiagnosticRecord) {
        self.record(SupportEvent::Component {
            code: record.code,
            outcome: record.result,
            trace_id: record
                .trace_id
                .as_deref()
                .filter(|value| lower_hex(value, 32)),
        });
    }

    pub(crate) fn record_host_gateway(
        &self,
        operation: &str,
        request_id: &str,
        trace_id: &str,
        elapsed: Duration,
        result: &Result<Value, &'static str>,
    ) {
        let operation = GatewayOperation::from_host_operation(operation);
        if matches!(operation, GatewayOperation::Other) && result.is_ok() {
            return;
        }
        let business_disposition = if matches!(operation, GatewayOperation::BusinessMutate) {
            result.as_ref().ok().and_then(|value| {
                match value.get("disposition").and_then(Value::as_str) {
                    Some("created") => Some("created"),
                    Some("updated") => Some("updated"),
                    Some("unchanged") => Some("unchanged"),
                    Some("deleted") => Some("deleted"),
                    Some("retired") => Some("retired"),
                    Some("membership_attached") => Some("membership_attached"),
                    Some("membership_updated") => Some("membership_updated"),
                    Some("membership_detached") => Some("membership_detached"),
                    _ => None,
                }
            })
        } else {
            None
        };
        self.record(SupportEvent::HostGateway {
            operation,
            bridge_outcome: if result.is_ok() {
                "returned"
            } else {
                "rejected"
            },
            elapsed_ms: elapsed_ms(elapsed),
            trace_id: Some(trace_id).filter(|value| lower_hex(value, 32)),
            gateway_request_id: Some(request_id).filter(|value| {
                value
                    .strip_prefix("gateway-")
                    .is_some_and(|suffix| lower_hex(suffix, 32))
            }),
            business_disposition,
            error_code: result
                .as_ref()
                .err()
                .copied()
                .filter(|value| stable_error_code(value)),
        });
    }

    /// Records a request return/rejection, never task completion or business success.
    pub(crate) fn record_workbench_request(
        &self,
        operation: WorkbenchOperation,
        trace_id: &str,
        elapsed: Duration,
        result: &Result<Value, &'static str>,
    ) {
        if self.0.domain != SupportLogDomain::Workbench {
            return;
        }
        if result.is_ok()
            && matches!(
                operation,
                WorkbenchOperation::TaskRead
                    | WorkbenchOperation::ConversationRead
                    | WorkbenchOperation::Other
            )
        {
            return;
        }
        self.record(SupportEvent::WorkbenchRequest {
            operation,
            request_outcome: if result.is_ok() { "returned" } else { "rejected" },
            elapsed_ms: elapsed_ms(elapsed),
            trace_id: Some(trace_id).filter(|value| lower_hex(value, 32)),
            turn_id: if matches!(operation, WorkbenchOperation::ConversationTurn) {
                result.as_ref().ok().and_then(|value| value.get("turn_id")).and_then(Value::as_str)
                    .filter(|value| lower_hex(value, 32))
            } else { None },
            error_code: result
                .as_ref()
                .err()
                .copied()
                .filter(|value| stable_error_code(value)),
        });
    }

    /// Observe the original durable events, not another copy of the transcript.
    pub(crate) fn record_workbench_conversation_events(&self, trace_id: &str, result: &Value) {
        if self.0.domain != SupportLogDomain::Workbench { return; }
        let Some(events) = result.get("events").and_then(Value::as_array) else { return; };
        if events.len() > 100 { return; }
        for event in events {
            let Some(event_id) = event.get("event_id").and_then(Value::as_str).filter(|value| lower_hex(value, 32)) else { continue; };
            let payload = &event["payload"];
            let Some(turn_id) = payload.get("turn_id").and_then(Value::as_str).filter(|value| lower_hex(value, 32)) else { continue; };
            let code = payload.get("code").or_else(|| payload.get("reason_code")).or_else(|| payload.get("diagnostic_code"))
                .and_then(Value::as_str).filter(|value| known_workbench_observation_code(value));
            let (stage, outcome) = match (event.get("kind").and_then(Value::as_str), payload.get("state").and_then(Value::as_str)) {
                (Some("turn.state"), Some("completed")) => ("terminal", "completed"),
                (Some("turn.state"), Some("failed")) => ("terminal", "failed"),
                (Some("turn.state"), Some("interrupted")) => ("terminal", "interrupted"),
                (Some("turn.state"), Some("unknown")) => ("terminal", "unknown"),
                (Some("turn.state"), Some("waiting_model")) if code.is_some_and(|value|
                    value == "llm.interactive.tool_arguments_repairing" || value.starts_with("llm.interactive.reply_repairing.")) => ("repair", "repairing"),
                (Some("tool.state"), Some("completed")) => ("tool", "completed"),
                (Some("tool.state"), Some("failed")) => ("tool", "failed"),
                (Some("tool.state"), Some("denied")) => ("tool", "denied"),
                (Some("tool.state"), Some("unknown")) => ("tool", "unknown"),
                _ => continue,
            };
            let Ok(mut state) = self.0.state.lock() else { return; };
            if state.workbench_event_ids.iter().any(|id| id == event_id) { continue; }
            if state.workbench_event_ids.len() == 2048 { state.workbench_event_ids.pop_front(); }
            state.workbench_event_ids.push_back(event_id.to_owned());
            drop(state);
            self.record(SupportEvent::WorkbenchConversationObservation {
                turn_id, stage, outcome, trace_id: Some(trace_id).filter(|value| lower_hex(value, 32)), error_code: code,
                argument_checks: payload.get("argument_checks")
                    .filter(|checks| stage == "terminal" && valid_argument_checks(checks)),
            });
        }
    }

    pub(crate) fn record_beichen_observation(&self, stage: &'static str, reason: &'static str, trace_id: Option<&str>) {
        if self.0.domain != SupportLogDomain::Framework || !beichen_observation_allowed(stage, reason) { return; }
        let now = Instant::now();
        let Ok(mut state) = self.0.state.try_lock() else { return; };
        if state.beichen_observed_at.get(&(stage, reason)).is_some_and(|last| now.duration_since(*last) < Duration::from_secs(5)) { return; }
        state.beichen_observed_at.insert((stage, reason), now);
        let _ = self.record_locked(&mut state, Utc::now(), SupportEvent::BeichenConversationObservation {
            stage, reason, trace_id: trace_id.filter(|value| lower_hex(value, 32)),
        });
    }

    pub(crate) fn record_beichen_request_failure(&self, event: &Value) {
        if self.0.domain != SupportLogDomain::Framework {
            return;
        }
        let (phase, outcome) = match (
            event.get("phase").and_then(Value::as_str),
            event.get("outcome").and_then(Value::as_str),
        ) {
            (Some("background_response_deadline"), _) => ("background_response_deadline", None),
            (Some("ordinary_response_deadline"), _) => ("ordinary_response_deadline", None),
            (Some("ordinary_unresolved_limit"), _) => ("ordinary_unresolved_limit", None),
            (Some("health_finished"), Some("failed")) => ("health_finished", None),
            (Some("ordinary_revalidation_finished"), Some("succeeded")) => {
                ("ordinary_revalidation_finished", Some("succeeded"))
            }
            (Some("ordinary_revalidation_finished"), Some("failed")) => {
                ("ordinary_revalidation_finished", Some("failed"))
            }
            _ => return,
        };
        let operation = match phase {
            "health_finished" => Some("system.health"),
            _ => event
                .get("operation")
                .and_then(Value::as_str)
                .filter(|name| beichen_request_operation_name_allowed(name))
                .or_else(|| event.get("operation_class").and_then(Value::as_str)
                    .filter(|name| beichen_request_operation_class_allowed(name))),
        };
        let (Some(operation), Some(worker_generation), Some(request_sequence), Some(elapsed_ms)) = (
            operation,
            event.get("worker_generation").and_then(Value::as_u64),
            event.get("request_sequence").and_then(Value::as_u64),
            event.get("elapsed_ms").and_then(Value::as_u64),
        ) else { return };
        // The pipe owner must never wait for log retention or disk I/O.
        let Ok(mut pending) = self.0.beichen_failures.try_lock() else { return };
        if phase == "ordinary_unresolved_limit" {
            let now = Instant::now();
            if pending.last_slot_warning_at.is_some_and(|last| now.duration_since(last) < BEICHEN_SLOT_WARNING_INTERVAL) {
                return;
            }
            pending.last_slot_warning_at = Some(now);
        }
        if pending.events.len() == MAX_PENDING_BEICHEN_FAILURES {
            pending.events.pop_front();
        }
        pending.events.push_back(BeichenRequestFailureEvidence {
            observed_at: Utc::now(),
            phase,
            operation: operation.to_owned(),
            worker_generation,
            request_sequence,
            elapsed_ms,
            request_timeout_ms: event.get("request_timeout_ms").and_then(Value::as_u64),
            outcome,
            error_kind: event
                .get("error_kind")
                .and_then(Value::as_str)
                .filter(|kind| outcome != Some("succeeded") && beichen_request_error_kind_allowed(kind))
                .map(str::to_owned),
        });
    }

    pub(crate) fn record_scheduler(
        &self,
        operation: SchedulerOperation,
        outcome: SchedulerOutcome,
        started: Instant,
        trace_id: Option<&str>,
        error_code: Option<&str>,
    ) {
        self.record(SupportEvent::Scheduler {
            operation,
            outcome,
            elapsed_ms: elapsed_ms(started.elapsed()),
            trace_id: trace_id.filter(|value| lower_hex(value, 32)),
            error_code: error_code.filter(|value| stable_error_code(value)),
            previous_error_code: None,
            repeated_failures: None,
        });
    }

    pub(crate) fn record_periodic_scheduler(
        &self,
        operation: SchedulerOperation,
        started: Instant,
        observation: PeriodicSchedulerObservation,
    ) {
        let outcome = if observation.error_code.is_some() {
            match operation {
                SchedulerOperation::BeichenSelfIdentity => SchedulerOutcome::Deferred,
                _ => SchedulerOutcome::Failed,
            }
        } else if observation.changed {
            SchedulerOutcome::Completed
        } else {
            SchedulerOutcome::Recovered
        };
        self.record(SupportEvent::Scheduler {
            operation,
            outcome,
            elapsed_ms: elapsed_ms(started.elapsed()),
            trace_id: None,
            error_code: observation
                .error_code
                .filter(|value| stable_error_code(value)),
            previous_error_code: observation
                .previous_error_code
                .filter(|value| stable_error_code(value)),
            repeated_failures: (observation.repeated_failures != 0)
                .then_some(observation.repeated_failures),
        });
    }

    pub(crate) fn maintain_retention(&self) {
        // Use the existing maintenance tick without waiting for an event writer.
        if let Ok(mut state) = self.0.state.try_lock() {
            let failures = self.0.beichen_failures.try_lock().ok()
                .map(|mut pending| std::mem::take(&mut pending.events)).unwrap_or_default();
            for failure in failures {
                let _ = self.record_locked(&mut state, failure.observed_at, SupportEvent::BeichenRequestFailure {
                    phase: failure.phase,
                    operation: &failure.operation,
                    worker_generation: failure.worker_generation,
                    request_sequence: failure.request_sequence,
                    elapsed_ms: failure.elapsed_ms,
                    request_timeout_ms: failure.request_timeout_ms,
                    outcome: failure.outcome,
                    error_kind: failure.error_kind.as_deref(),
                    error_code: (failure.phase == "ordinary_unresolved_limit").then_some(BEICHEN_ORDINARY_SLOTS_EXHAUSTED),
                });
            }
            let reads = self.0.catalog_reads.try_lock().ok()
                .map(|mut pending| std::mem::take(&mut *pending)).unwrap_or_default();
            for read in reads {
                let _ = self.record_locked(&mut state, read.observed_at, SupportEvent::WorkbenchCatalogRead {
                    resource: read.resource, gateway_request_id: read.gateway_request_id.as_deref(),
                    phase: read.phase, resolve_busy: read.resolve_busy, mailbox_busy: read.mailbox_busy,
                    elapsed_ms: read.elapsed_ms, outcome: read.outcome, availability_revision: read.availability_revision,
                });
            }
            self.maintain_retention_at(&mut state, Utc::now().date_naive());
        }
    }

    fn record(&self, event: SupportEvent<'_>) {
        let _ = self.record_at(Utc::now(), event);
    }

    fn record_at(&self, now: DateTime<Utc>, event: SupportEvent<'_>) -> Result<(), &'static str> {
        let mut state = self.0.state.lock().map_err(|_| LOG_UNAVAILABLE)?;
        self.record_locked(&mut state, now, event)
    }

    fn record_locked(&self, state: &mut LogState, now: DateTime<Utc>, event: SupportEvent<'_>) -> Result<(), &'static str> {
        let date = now.date_naive();
        let result = self.append(state, now, event);
        if let Err(code) = result {
            report_warning(&mut state.write_warning, Some(code));
        }
        self.maintain_retention_at(state, date);
        result
    }

    fn append(
        &self,
        state: &mut LogState,
        now: DateTime<Utc>,
        event: SupportEvent<'_>,
    ) -> Result<(), &'static str> {
        let date = now.date_naive();
        if state.capped_day == Some(date) {
            return Err(LOG_CAPPED);
        }
        let path = self.directory();
        let _directory = ensure_support_directory(path)?;
        let mut file = open_support_file(&path.join(day_file_name(self.0.domain, date)), true)?;
        let size = file.metadata().map_err(|_| LOG_UNAVAILABLE)?.len();
        if size != 0 && !owned_log_file(self.0.domain, &mut file, date) {
            return Err(LOG_UNOWNED);
        }
        let bytes = encode_record(self.0.domain, now, event)?;
        // Reserve space for a typed truncation marker, not a false success count.
        if size.saturating_add(bytes.len() as u64 + 1) > MAX_DAY_BYTES - MAX_RECORD_BYTES as u64 {
            if size < MAX_DAY_BYTES - MAX_RECORD_BYTES as u64 {
                append_line(
                    &mut file,
                    size,
                    &encode_record(self.0.domain, now, SupportEvent::CaptureLimitReached)?,
                )?;
            }
            state.capped_day = Some(date);
            return Err(LOG_CAPPED);
        }
        append_line(&mut file, size, &bytes)
    }

    fn maintain_retention_at(&self, state: &mut LogState, date: NaiveDate) {
        if state.retention_day == Some(date) {
            return;
        }
        match checked_log_directory(self.directory()) {
            Ok(directory) => {
                state.retention_day = Some(date);
                report_warning(
                    &mut state.retention_warning,
                    prune_expired(self.0.domain, &directory, date).err(),
                );
            }
            Err(LogDirectoryError::Missing) => {
                state.retention_day = Some(date);
                report_warning(&mut state.retention_warning, None);
            }
            Err(error) => {
                state.retention_day = Some(date);
                report_warning(&mut state.retention_warning, Some(error.code()));
            }
        }
    }
}

fn elapsed_ms(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

pub(super) fn beichen_observation_allowed(stage: &str, reason: &str) -> bool {
    match stage {
        "beichen.conversation_history_busy" => matches!(reason,
            "admission_busy" | "profile_transition_busy" | "owner_state_busy" | "worker_lock_busy"
            | "worker_observation_protocol_timeout" | "worker_observation_request_timeout"
            | "worker_observation_cancelled" | "post_reply_yield"),
        "agent.conversation_diagnostics_response_invalid" => matches!(reason,
            "projection_schema" | "header_invariant" | "lookup_invariant" | "failure_invariant"
            | "tools_invariant" | "browser_invariant" | "b3_invariant" | "projection_serialize"),
        _ => false,
    }
}

// Local support log only. Never serialize arbitrary model keys or a raw schema path.
fn valid_argument_checks(value: &Value) -> bool {
    let Some(map) = value.as_object().filter(|m| m.len() == 2) else { return false };
    let Some(counts) = map.get("counts").and_then(Value::as_object) else { return false };
    let Some(issues) = map.get("issues").and_then(Value::as_array) else { return false };
    let group = |s: &str| matches!(s, "notes_export" | "notes_page" | "notes_other" | "window_note" | "engineering" | "other");
    let count = |v: &Value| v.as_u64().is_some_and(|n| n <= 64);
    !counts.is_empty() && counts.iter().all(|(key, vals)| group(key) &&
        vals.as_array().is_some_and(|a| a.len() == 4 && a.iter().all(count))) &&
        issues.len() <= 6 && issues.iter().all(|entry| {
            let Some(row) = entry.as_array().filter(|a| a.len() == 4) else { return false };
            row[0].as_str().is_some_and(|name| counts.contains_key(name)) &&
            matches!(row[1].as_str(), Some("title" | "output_path" | "format" | "blocks" | "kind" |
                "level" | "runs" | "text" | "style" | "label" | "rows" | "header_rows" | "column_weights" |
                "items" | "marker" | "indent" | "rowspan" | "colspan" | "review_items" | "location" |
                "source" | "sources" | "path" | "page" | "box" | "attachment_id" | "tool_refs" |
                "note" | "action" | "command" | "root" | "other")) &&
            matches!(row[2].as_str(), Some("array" | "object" | "string" | "integer" | "boolean" |
                "required" | "additionalProperties" | "oneOf" | "enum" | "const" | "type" |
                "constraint" | "size" | "json" | "schema")) && count(&row[3])
        })
}

pub(super) fn known_workbench_observation_code(code: &str) -> bool {
    matches!(code,
        "llm.request_invalid" | "llm.provider_response_failed" | "llm.provider_result_unknown"
        | "llm.workbench.channels.revoked" | "llm.workbench.channels.unavailable"
        | "llm.workbench.runtime_unavailable" | "llm.interactive.context_unconfirmed"
        | "llm.interactive.context_limit_reached" | "llm.interactive.response_invalid"
        | "llm.interactive.response_invalid.multiple_calls" | "llm.interactive.response_invalid.call_envelope"
        | "llm.interactive.response_invalid.call_identity" | "llm.interactive.response_invalid.unexpected_native_call"
        | "llm.interactive.response_invalid.json_envelope" | "llm.interactive.response_invalid.unlisted_tool"
        | "llm.interactive.response_invalid.tool_arguments_json" | "llm.interactive.response_invalid.tool_arguments_schema"
        | "llm.interactive.response_invalid.empty_reply" | "llm.interactive.response_incomplete"
        | "llm.interactive.final_reply_missing" | "llm.interactive.provider_protocol_unavailable"
        | "llm.interactive.tool_call_repeated" | "llm.interactive.sequence_catalog_changed"
        | "llm.interactive.reply_repairing.multiple_calls" | "llm.interactive.reply_repairing.json_envelope"
        | "llm.interactive.reply_repairing.empty_reply" | "llm.interactive.tool_arguments_repairing"
        | "llm.interactive.request_invalid" | "llm.interactive.authority_unavailable"
        | "llm.interactive.scope_denied" | "llm.interactive.runtime_unavailable"
        | "llm.interactive.operation_failed" | "llm.interactive.model_unavailable"
        | "conversation.framework.schedule_not_found" | "conversation.framework.schedule_source_denied"
        | "tool_projection_failed" | "tool_adapter_failed"
        | "policy_denied" | "approval_denied" | "approval_expired" | "approval_invalidated"
        | "protected_path" | "backup_required" | "plugin_policy_denied")
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn stable_error_code(value: &str) -> bool {
    value.len() <= 96
        && value.contains('.')
        && value.split('.').all(|part| {
            part.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
}

fn report_warning(current: &mut Option<&'static str>, next: Option<&'static str>) {
    if *current != next {
        if let Some(code) = next {
            eprintln!("YICHEN-SUPPORT-LOG-WARNING:{code}");
        }
        *current = next;
    }
}

fn encode_record(
    domain: SupportLogDomain,
    now: DateTime<Utc>,
    event: SupportEvent<'_>,
) -> Result<Vec<u8>, &'static str> {
    let mut bytes = serde_json::to_vec(&SupportRecord {
        schema_version: SCHEMA_VERSION,
        source: domain.source(),
        recorded_at_unix_ms: now.timestamp_millis(),
        version: env!("CARGO_PKG_VERSION"),
        process_id: std::process::id(),
        event,
    })
    .map_err(|_| LOG_UNAVAILABLE)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(LOG_UNAVAILABLE);
    }
    Ok(bytes)
}

fn day_file_name(domain: SupportLogDomain, date: NaiveDate) -> String {
    format!("{}{date}{NAME_SUFFIX}", domain.name_prefix())
}

fn day_from_name(domain: SupportLogDomain, name: &str) -> Option<NaiveDate> {
    let part = name.strip_prefix(domain.name_prefix())?.strip_suffix(NAME_SUFFIX)?;
    let date = NaiveDate::parse_from_str(part, "%Y-%m-%d").ok()?;
    (day_file_name(domain, date) == name).then_some(date)
}

#[derive(Deserialize)]
struct RecordOwner {
    schema_version: u16,
    source: String,
    recorded_at_unix_ms: i64,
}

fn owned_log_file(domain: SupportLogDomain, file: &mut File, date: NaiveDate) -> bool {
    if file.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    let mut line = Vec::new();
    let mut reader = BufReader::new(file.take(MAX_RECORD_BYTES as u64));
    if reader.read_until(b'\n', &mut line).is_err() || !line.ends_with(b"\n") {
        return false;
    }
    serde_json::from_slice::<RecordOwner>(&line).is_ok_and(|owner| {
        owner.schema_version == SCHEMA_VERSION
            && owner.source == domain.source()
            && DateTime::from_timestamp_millis(owner.recorded_at_unix_ms)
                .is_some_and(|time| time.date_naive() == date)
    })
}

fn append_line(file: &mut File, size: u64, bytes: &[u8]) -> Result<(), &'static str> {
    if size != 0 {
        let mut tail = [0];
        file.seek(SeekFrom::End(-1))
            .and_then(|_| file.read_exact(&mut tail))
            .map_err(|_| LOG_UNAVAILABLE)?;
        if tail[0] != b'\n' {
            // Separate a torn last line from the next complete observation.
            file.write_all(b"\n").map_err(|_| LOG_UNAVAILABLE)?;
        }
    }
    file.write_all(bytes).map_err(|_| LOG_UNAVAILABLE)
}

pub(super) fn open_support_file(path: &Path, append: bool) -> Result<File, &'static str> {
    let mut options = OpenOptions::new();
    options.read(true);
    if append {
        options.append(true).create(true);
    }
    configure_no_follow(&mut options);
    let file = options.open(path).map_err(|_| LOG_UNAVAILABLE)?;
    let metadata = file.metadata().map_err(|_| LOG_UNAVAILABLE)?;
    if !metadata.is_file() || metadata_is_link_or_reparse(&metadata) {
        return Err(LOG_UNSAFE);
    }
    #[cfg(windows)]
    if winapi_util::file::information(&file)
        .map_err(|_| LOG_UNAVAILABLE)?
        .number_of_links()
        != 1
    {
        return Err(LOG_UNSAFE);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(LOG_UNSAFE);
        }
    }
    Ok(file)
}

fn prune_expired(
    domain: SupportLogDomain,
    directory: &CheckedLogDirectory,
    today: NaiveDate,
) -> Result<(), &'static str> {
    let earliest = today
        .checked_sub_days(Days::new(KEEP_DAYS - 1))
        .ok_or(RETENTION_INCOMPLETE)?;
    let mut incomplete = false;
    for entry in fs::read_dir(&directory.path).map_err(|_| RETENTION_INCOMPLETE)? {
        let Ok(entry) = entry else {
            incomplete = true;
            continue;
        };
        let Some(date) = entry
            .file_name()
            .to_str()
            .and_then(|name| day_from_name(domain, name))
        else {
            continue;
        };
        if date >= earliest {
            continue;
        }
        let path = entry.path();
        let owned = open_support_file(&path, false)
            .is_ok_and(|mut file| owned_log_file(domain, &mut file, date));
        if !owned || fs::remove_file(&path).is_err() {
            incomplete = true;
        }
    }
    if incomplete {
        Err(RETENTION_INCOMPLETE)
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LogDirectoryError {
    Missing,
    Unsafe,
    Unavailable,
}

impl LogDirectoryError {
    fn code(self) -> &'static str {
        match self {
            Self::Missing | Self::Unavailable => LOG_UNAVAILABLE,
            Self::Unsafe => LOG_UNSAFE,
        }
    }
}

pub(super) struct CheckedLogDirectory {
    pub(super) path: PathBuf,
    #[cfg(windows)]
    _path_guards: Vec<File>,
}

fn directory_error(error: io::Error) -> LogDirectoryError {
    if error.kind() == io::ErrorKind::NotFound {
        LogDirectoryError::Missing
    } else {
        LogDirectoryError::Unavailable
    }
}

pub(super) fn checked_log_directory(path: &Path) -> Result<CheckedLogDirectory, LogDirectoryError> {
    if !path.is_absolute() {
        return Err(LogDirectoryError::Unsafe);
    }
    let mut current = PathBuf::new();
    #[cfg(windows)]
    let mut path_guards = Vec::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match component {
            Component::Prefix(_) | Component::RootDir => continue,
            Component::Normal(_) => {}
            _ => return Err(LogDirectoryError::Unsafe),
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Keep each qualified directory from being replaced during this operation.
            let handle = OpenOptions::new()
                .access_mode(0x80)
                .share_mode(0x1 | 0x2)
                .custom_flags(0x0200_0000 | 0x0020_0000)
                .open(&current)
                .map_err(directory_error)?;
            let metadata = handle.metadata().map_err(directory_error)?;
            if metadata_is_link_or_reparse(&metadata) || !metadata.is_dir() {
                return Err(LogDirectoryError::Unsafe);
            }
            path_guards.push(handle);
        }
        #[cfg(not(windows))]
        {
            let metadata = fs::symlink_metadata(&current).map_err(directory_error)?;
            if metadata_is_link_or_reparse(&metadata) || !metadata.is_dir() {
                return Err(LogDirectoryError::Unsafe);
            }
        }
    }
    Ok(CheckedLogDirectory {
        path: current.canonicalize().map_err(directory_error)?,
        #[cfg(windows)]
        _path_guards: path_guards,
    })
}

fn ensure_support_directory(path: &Path) -> Result<CheckedLogDirectory, &'static str> {
    match checked_log_directory(path) {
        Ok(directory) => return Ok(directory),
        Err(LogDirectoryError::Missing) => {}
        Err(error) => return Err(error.code()),
    }
    let parent = path.parent().ok_or(LOG_UNSAFE)?;
    let _parent = checked_log_directory(parent).map_err(LogDirectoryError::code)?;
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(LOG_UNAVAILABLE),
    }
    checked_log_directory(path).map_err(LogDirectoryError::code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    #[test]
    fn native_workbench_event_observation_matches_the_authenticated_wrapper() {
        let payload = json!({
            "operation": "llm.interactive.events.read",
            "payload": { "text": "not a log field" }
        });
        for outer in ["llm.interactive.events.read", "host.conversation.invoke"] {
            assert_eq!(
                WorkbenchOperation::native_operation(outer, &payload),
                "llm.interactive.events.read"
            );
            assert_eq!(
                WorkbenchOperation::from_request(outer, &payload),
                WorkbenchOperation::ConversationRead
            );
        }
        assert_eq!(
            WorkbenchOperation::native_operation("unrelated.operation", &payload),
            "unrelated.operation"
        );
        assert_eq!(
            WorkbenchOperation::from_request("host.conversation.invoke", &json!({
                "operation": "conversation.framework.project.directory.update",
                "payload": { "selection_receipts": ["not a log field"] }
            })),
            WorkbenchOperation::ConversationControl
        );
    }

    struct TestLogs(PathBuf);

    impl TestLogs {
        fn new() -> Self {
            let temp = std::env::temp_dir()
                .canonicalize()
                .expect("fixture temp root");
            let path = temp.join(format!(
                "yichen-support-log-{}",
                crate::ipc::random_hex(12).unwrap()
            ));
            fs::create_dir(&path).expect("owned fixture");
            fs::create_dir(path.join("yichen")).expect("host log owner");
            fs::create_dir(path.join("llm_workbench")).expect("workbench log owner");
            Self(path)
        }
    }

    impl Drop for TestLogs {
        fn drop(&mut self) {
            if self.0.canonicalize().is_ok_and(|path| path == self.0) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    fn day(day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, day, 11, 0, 0)
            .single()
            .unwrap()
    }

    fn lifecycle() -> SupportEvent<'static> {
        SupportEvent::Lifecycle {
            operation: LifecycleOperation::StartupReady,
            release_slot: None,
            elapsed_ms: Some(1),
            error_code: None,
        }
    }

    fn read_support_rows(log: &DesktopSupportLog) -> String {
        let mut paths = fs::read_dir(log.directory())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        paths.sort();
        paths
            .into_iter()
            .map(|path| fs::read_to_string(path).unwrap())
            .collect::<Vec<_>>()
            .join("")
    }

    #[test]
    fn workbench_classifies_known_operations_and_expected_envelopes() {
        for prefix in [
            "llm.task.",
            "component.llm_workbench.task.",
            "module.llm_workbench.task.",
            "beichen.llm_workbench.task.",
            "resource.llm_workbench.task.",
        ] {
            for (suffix, expected) in [
                ("submit", WorkbenchOperation::TaskSubmit),
                ("get", WorkbenchOperation::TaskRead),
                ("list", WorkbenchOperation::TaskRead),
                ("cancel", WorkbenchOperation::TaskCancel),
                ("terminal-report.pull", WorkbenchOperation::TaskRead),
                ("terminal_report.pull", WorkbenchOperation::TaskRead),
                ("terminal-report.ack", WorkbenchOperation::TaskDeliveryAck),
                ("terminal_report.ack", WorkbenchOperation::TaskDeliveryAck),
            ] {
                let outer = format!("{prefix}{suffix}");
                let payload = json!({"task":{"operation":format!("llm.task.{suffix}")}});
                assert_eq!(WorkbenchOperation::from_request(&outer, &payload), expected);
                assert_eq!(WorkbenchOperation::from_request(&outer, &Value::Null), expected);
            }
        }
        assert_eq!(
            WorkbenchOperation::from_request(
                "component.llm_workbench.task.submit",
                &json!({"task":{"operation":"llm.task.get"},
                    "operation":"llm.interactive.turn.start"}),
            ),
            WorkbenchOperation::TaskRead,
        );
        assert_eq!(
            WorkbenchOperation::from_request(
                "llm.task.submit",
                &json!({"task":{"operation":"SYNTHETIC_UNKNOWN_OPERATION"}}),
            ),
            WorkbenchOperation::TaskSubmit,
        );
        for (operation, expected) in [
            ("llm.interactive.turn.start", WorkbenchOperation::ConversationTurn),
            ("llm.interactive.turn.queue", WorkbenchOperation::ConversationTurn),
            ("llm.interactive.turn.interrupt", WorkbenchOperation::ConversationControl),
            ("llm.interactive.events.read", WorkbenchOperation::ConversationRead),
            ("conversation.framework.approval.resolve", WorkbenchOperation::Approval),
            ("conversation.framework.plugin.import.commit", WorkbenchOperation::PluginMutation),
            ("conversation.framework.permissions.set", WorkbenchOperation::Settings),
        ] {
            assert_eq!(
                WorkbenchOperation::from_request(
                    "host.conversation.invoke",
                    &json!({"operation":operation,"prompt":"SYNTHETIC_REQUEST_MARKER"}),
                ),
                expected,
            );
        }
        let payload = json!({"operation":"llm.interactive.turn.start",
            "task":{"operation":"llm.task.submit"}});
        for outer in [
            "SYNTHETIC_UNKNOWN_OPERATION",
            "component.llm_workbench.task.submit?SYNTHETIC_OPERATION_MARKER",
        ] {
            assert_eq!(
                WorkbenchOperation::from_request(outer, &payload),
                WorkbenchOperation::Other,
            );
        }
        assert_eq!(
            WorkbenchOperation::from_request(
                "host.conversation.invoke",
                &json!({"task":{"operation":"llm.task.submit"}}),
            ),
            WorkbenchOperation::Other,
        );
    }

    #[test]
    fn workbench_skips_successful_reads_and_unknowns_but_retains_failed_polls() {
        let fixture = TestLogs::new();
        let log = DesktopSupportLog::new_workbench(&fixture.0);
        let trace_id = "b".repeat(32);
        let returned: Result<Value, &'static str> =
            Ok(json!({"snapshot":"SYNTHETIC_RESULT_MARKER"}));
        for (outer, payload) in [
            ("llm.task.get", Value::Null),
            (
                "component.llm_workbench.task.terminal-report.pull",
                json!({"task":{"operation":"llm.task.terminal-report.pull"}}),
            ),
            (yichen_contracts::LLM_TOOLBOX_POLL_OPERATION, Value::Null),
            (yichen_contracts::LLM_WORKBENCH_OCR_TASK_STATUS_OPERATION, Value::Null),
            ("host.conversation.invoke", json!({"operation":"llm.interactive.events.read"})),
            (
                "host.conversation.invoke",
                json!({"operation":"conversation.framework.permissions.get"}),
            ),
            ("SYNTHETIC_UNKNOWN_OPERATION", Value::Null),
        ] {
            log.record_workbench_request(
                WorkbenchOperation::from_request(outer, &payload),
                &trace_id,
                Duration::from_millis(1),
                &returned,
            );
        }
        assert!(!log.directory().exists());

        let rejected: Result<Value, &'static str> = Err("llm.workbench.runtime_unavailable");
        log.record_workbench_request(
            WorkbenchOperation::from_request(
                "component.llm_workbench.task.terminal-report.pull",
                &json!({"task":{"operation":"llm.task.terminal-report.pull"}}),
            ),
            &trace_id,
            Duration::from_millis(9),
            &rejected,
        );
        let rows = read_support_rows(&log);
        let records: Vec<Value> = rows
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["operation"], "task_read");
        assert_eq!(records[0]["request_outcome"], "rejected");
        assert_eq!(records[0]["error_code"], "llm.workbench.runtime_unavailable");
        assert_eq!(records[0]["trace_id"], trace_id);
        assert_eq!(records[0]["elapsed_ms"], 9);
        assert!(!rows.contains("SYNTHETIC_"));
        assert!(rows.lines().all(|line| line.len() + 1 <= MAX_RECORD_BYTES));
    }

    #[test]
    fn workbench_catalog_read_projection_does_not_export_catalog_or_identity() {
        let fixture = TestLogs::new();
        let framework = DesktopSupportLog::new(&fixture.0);
        let workbench = DesktopSupportLog::new_workbench(&fixture.0);
        let reply = Ok(json!({"state":"current", "availability_revision":7,
            "catalog":{"person_id":"SYNTHETIC_SECRET"}}));
        let gateway = format!("gateway-{}", "a".repeat(32));
        for log in [&framework, &workbench] {
            log.record_catalog_read("browser", &gateway, "return", 1, 2, Duration::from_millis(30), &reply);
        }
        assert!(!framework.directory().exists());
        assert!(!workbench.directory().exists());
        workbench.record_catalog_read("control.guide", "SYNTHETIC_SECRET", "return", 0, 0,
            Duration::from_millis(10), &Ok(json!({"state":"current", "revision":3, "content":"SYNTHETIC_SECRET"})));
        workbench.maintain_retention();
        let rows = read_support_rows(&workbench);
        assert!(!rows.contains("SYNTHETIC_SECRET"));
        let mut records = rows.lines().map(|line| serde_json::from_str::<Value>(line).unwrap());
        let row = records.next().unwrap();
        assert_eq!(row["event"], "workbench_catalog_read");
        assert_eq!(row["gateway_request_id"], gateway);
        assert_eq!(row["availability_revision"], 7);
        assert_eq!(row["resolve_busy"], 1);
        assert_eq!(row["mailbox_busy"], 2);
        let control = records.next().unwrap();
        assert_eq!(control["resource"], "control.guide");
        assert_eq!(control["availability_revision"], 3);
        assert!(control.get("gateway_request_id").is_none());
        assert!(records.next().is_none());
    }

    #[test]
    fn workbench_request_projection_is_domain_scoped_and_never_logs_content() {
        let fixture = TestLogs::new();
        let framework = DesktopSupportLog::new(&fixture.0);
        let workbench = DesktopSupportLog::new_workbench(&fixture.0);
        let payload = json!({
            "operation":"llm.interactive.turn.start",
            "prompt":"SYNTHETIC_REQUEST_MARKER",
            "arguments":{"credential":"SYNTHETIC_ARGUMENT_MARKER"},
            "person_id":"SYNTHETIC_IDENTITY_MARKER",
            "path":"SYNTHETIC_PATH_MARKER"
        });
        let operation = WorkbenchOperation::from_request("host.conversation.invoke", &payload);
        let returned: Result<Value, &'static str> = Ok(json!({
            "state":"completed", "model_output":"SYNTHETIC_RESULT_MARKER"
        }));
        let malicious_payload = json!({"operation":format!(
            "llm.interactive.turn.start?{}",
            "SYNTHETIC_OPERATION_MARKER".repeat(MAX_RECORD_BYTES)
        )});
        let unknown =
            WorkbenchOperation::from_request("host.conversation.invoke", &malicious_payload);
        assert_eq!(unknown, WorkbenchOperation::Other);
        const LONG_CODE: &str = concat!(
            "llm.workbench.",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        let rejected: Result<Value, &'static str> =
            Err("llm.workbench.failed?SYNTHETIC_ERROR_MARKER");
        let overlong: Result<Value, &'static str> = Err(LONG_CODE);
        let trace_id = "a".repeat(32);
        let overlong_trace = "b".repeat(33);
        for log in [&framework, &workbench] {
            log.record_workbench_request(operation, &trace_id, Duration::from_millis(7), &returned);
            log.record_workbench_request(unknown, &trace_id, Duration::ZERO, &returned);
            log.record_workbench_request(
                unknown,
                "SYNTHETIC_TRACE_MARKER/path",
                Duration::ZERO,
                &rejected,
            );
            log.record_workbench_request(unknown, &overlong_trace, Duration::MAX, &overlong);
        }
        assert!(!framework.directory().exists());
        assert_eq!(framework.warning_code(), None);
        assert_eq!(
            workbench.directory(),
            fixture.0.join("llm_workbench").join("support").as_path(),
        );
        let rows = read_support_rows(&workbench);
        let records: Vec<Value> = rows
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 3);
        for record in &records {
            assert_eq!(record["source"], "llm_workbench");
            assert_eq!(record["event"], "workbench_request");
            assert!(record.get("outcome").is_none());
            assert!(record.get("payload").is_none());
            assert!(record.get("result").is_none());
        }
        assert_eq!(records[0]["operation"], "conversation_turn");
        assert_eq!(records[0]["request_outcome"], "returned");
        assert_eq!(records[0]["trace_id"], trace_id);
        assert_eq!(records[0]["elapsed_ms"], 7);
        assert!(records[0].get("error_code").is_none());
        for record in &records[1..] {
            assert_eq!(record["operation"], "other");
            assert_eq!(record["request_outcome"], "rejected");
            assert!(record.get("error_code").is_none());
            assert!(record.get("trace_id").is_none());
        }
        assert_eq!(records[2]["elapsed_ms"], u64::MAX);
        assert!(rows.lines().all(|line| line.len() + 1 <= MAX_RECORD_BYTES));
        assert!(!rows.contains("SYNTHETIC_"));
        assert!(!rows.contains("completed"));
        assert!(!rows.contains(LONG_CODE));
        assert_eq!(workbench.warning_code(), None);
    }

    #[test]
    fn harness_observations_capture_outcomes_without_polling_noise_or_conversation_content() {
        let fixture = TestLogs::new();
        let framework = DesktopSupportLog::new(&fixture.0);
        let workbench = DesktopSupportLog::new_workbench(&fixture.0);
        let turn_id = "a".repeat(32);
        let trace_id = "b".repeat(32);
        let events = json!({"events": [
            {"kind":"item.completed", "event_id":"0".repeat(32), "payload":{"turn_id":turn_id, "text":"PRIVATE-TEXT"}},
            {"kind":"turn.state", "event_id":"1".repeat(32), "payload":{"turn_id":turn_id, "state":"waiting_model"}},
            {"kind":"turn.state", "event_id":"2".repeat(32), "payload":{"turn_id":turn_id, "state":"waiting_model",
                "code":"llm.interactive.reply_repairing.multiple_calls"}},
            {"kind":"tool.state", "event_id":"3".repeat(32), "payload":{"turn_id":turn_id, "state":"failed",
                "diagnostic_code":"conversation.framework.schedule_not_found", "arguments":"PRIVATE-ARGUMENTS"}},
            {"kind":"turn.state", "event_id":"4".repeat(32), "payload":{"turn_id":turn_id, "state":"failed",
                "argument_checks":{"counts":{"notes_export":[0,1,0,1]},"issues":[["notes_export","output_path","required",2]]},
                "code":"PRIVATE-CODE"}},
            {"kind":"turn.state", "event_id":"5".repeat(32), "payload":{"turn_id":"c".repeat(32), "state":"failed",
                "argument_checks":{"counts":{"other":[0,1,0,0]},"issues":[["other","PRIVATE-PATH","required",1]]},
                "code":"llm.interactive.response_invalid.tool_arguments_json", "arguments":"PRIVATE-ARGUMENTS"}},
        ]});
        workbench.record_workbench_conversation_events(&trace_id, &events);
        workbench.record_workbench_conversation_events(&trace_id, &events);
        let text = read_support_rows(&workbench);
        let rows: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["stage"], "repair");
        assert_eq!(rows[1]["error_code"], "conversation.framework.schedule_not_found");
        assert_eq!(rows[2]["stage"], "terminal");
        assert_eq!(rows[2]["outcome"], "failed");
        assert_eq!(rows[2]["argument_checks"]["counts"]["notes_export"], json!([0,1,0,1]));
        assert!(rows[3].get("argument_checks").is_none());
        assert_eq!(rows[3]["error_code"], "llm.interactive.response_invalid.tool_arguments_json");
        assert!(!text.contains("PRIVATE-"));

        for _ in 0..3 {
            framework.record_beichen_observation("beichen.conversation_history_busy", "owner_state_busy", Some(&trace_id));
        }
        framework.record_beichen_observation("agent.conversation_diagnostics_response_invalid", "projection_schema", None);
        framework.record_beichen_observation("beichen.conversation_history_busy", "PRIVATE-MESSAGE", None);
        let text = read_support_rows(&framework);
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains("owner_state_busy") && text.contains("projection_schema"));
        assert!(!text.contains("PRIVATE-"));
    }

    #[test]
    fn bc01_beichen_request_failure_keeps_phase_and_approved_operation_without_payload() {
        let fixture = TestLogs::new();
        let log = DesktopSupportLog::new(&fixture.0);
        let mut background = json!({
            "phase": "background_response_deadline", "operation": "framework.responses.claim",
            "worker_generation": 3, "request_sequence": 7, "request_timeout_ms": 5000,
            "elapsed_ms": 5004, "payload": "PRIVATE-PAYLOAD"
        });
        let held = log.0.state.lock().unwrap();
        log.record_beichen_request_failure(&background);
        background["operation"] = json!("PRIVATE-OPERATION");
        log.record_beichen_request_failure(&background);
        log.record_beichen_request_failure(&json!({
            "phase": "health_finished", "outcome": "failed", "worker_generation": 3,
            "request_sequence": 8, "elapsed_ms": 8001
        }));
        drop(held);
        log.maintain_retention();
        let text = read_support_rows(&log);
        let rows: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["event"], "beichen_request_failure");
        assert_eq!(rows[0]["operation"], "framework.responses.claim");
        assert_eq!(rows[0]["request_timeout_ms"], 5000);
        assert_eq!(rows[1]["operation"], "system.health");
        assert!(!text.contains("PRIVATE-"));
    }

    #[test]
    fn bc01_beichen_ordinary_timeout_and_health_revalidation_are_distinct_and_correlated() {
        let fixture = TestLogs::new();
        let log = DesktopSupportLog::new(&fixture.0);
        let mut request = json!({
            "phase": "ordinary_response_deadline", "operation": "settings.prompt.read", "operation_class": "other",
            "worker_generation": 3, "request_sequence": 51, "request_timeout_ms": 5000,
            "elapsed_ms": 5004, "error_kind": "request_timed_out", "outcome": "failed",
            "request_id": "private.sentinel", "payload": {"prompt": "private.sentinel"},
        });
        log.record_beichen_request_failure(&request);
        request["phase"] = json!("ordinary_revalidation_finished");
        request["error_kind"] = json!("protocol_disconnected");
        log.record_beichen_request_failure(&request);

        request["request_sequence"] = json!(52);
        request["phase"] = json!("ordinary_response_deadline");
        request["operation"] = json!("settings.work_mode.switch");
        request["error_kind"] = json!("private.sentinel");
        log.record_beichen_request_failure(&request);

        request["phase"] = json!("ordinary_revalidation_finished");
        request["outcome"] = json!("succeeded");
        request["error_kind"] = json!("protocol_disconnected");
        log.record_beichen_request_failure(&request);
        request["outcome"] = json!("private.sentinel");
        log.record_beichen_request_failure(&request);

        request["phase"] = json!("ordinary_response_deadline");
        request["request_sequence"] = json!(53);
        request["operation"] = json!("framework.live_poll");
        log.record_beichen_request_failure(&request);

        log.maintain_retention();
        let text = read_support_rows(&log);
        let rows: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0]["phase"], "ordinary_response_deadline");
        assert_eq!(rows[0]["operation"], "settings.prompt.read");
        assert_eq!(rows[0]["error_kind"], "request_timed_out");
        assert_eq!(rows[1]["phase"], "ordinary_revalidation_finished");
        assert_eq!(rows[1]["outcome"], "failed");
        assert_eq!(rows[1]["error_kind"], "protocol_disconnected");
        for key in ["worker_generation", "request_sequence", "request_timeout_ms", "operation"] {
            assert_eq!(rows[1][key], rows[0][key]);
        }
        assert_eq!(rows[2]["operation"], "other");
        assert!(rows[2].get("error_kind").is_none());
        assert_eq!(rows[3]["outcome"], "succeeded");
        assert!(rows[3].get("error_kind").is_none());
        assert_eq!(rows[4]["operation"], "framework.live_poll");
        assert!(!text.contains("private.sentinel"));
        assert!(!text.contains("settings.work_mode.switch"));
    }

    #[test]
    fn bc01_beichen_ordinary_slot_pressure_is_safe_and_rate_limited_across_flushes() {
        let fixture = TestLogs::new();
        let log = DesktopSupportLog::new(&fixture.0);
        let mut pressure = json!({
            "phase": "ordinary_unresolved_limit", "operation": "settings.work_mode.switch",
            "operation_class": "other", "worker_generation": 3, "request_sequence": 55,
            "elapsed_ms": 0, "payload": "private.sentinel",
        });
        log.record_beichen_request_failure(&pressure);
        log.maintain_retention();
        pressure["request_sequence"] = json!(56);
        log.record_beichen_request_failure(&pressure);
        log.maintain_retention();
        let text = read_support_rows(&log);
        let row: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(row["phase"], "ordinary_unresolved_limit");
        assert_eq!(row["error_code"], BEICHEN_ORDINARY_SLOTS_EXHAUSTED);
        assert_eq!(row["request_sequence"], 55);
        assert_eq!(row["operation"], "other");
        assert!(!text.contains("private.sentinel"));
        assert!(!text.contains("settings.work_mode.switch"));
    }

    #[test]
    fn workbench_request_unavailable_parent_never_falls_back_to_framework() {
        let fixture = TestLogs::new();
        let parent = fixture.0.join("llm_workbench");
        fs::remove_dir(&parent).unwrap();
        let log = DesktopSupportLog::new_workbench(&fixture.0);
        log.record_workbench_request(
            WorkbenchOperation::TaskSubmit,
            "0123456789abcdef0123456789abcdef",
            Duration::ZERO,
            &Ok(json!({})),
        );
        assert_eq!(log.warning_code(), Some(LOG_UNAVAILABLE));
        assert!(!parent.exists());
        assert!(!log.directory().exists());
        assert!(!fixture.0.join("yichen").join("support").exists());
    }

    #[test]
    fn same_day_domains_keep_distinct_directories_files_and_sources() {
        let fixture = TestLogs::new();
        let framework = DesktopSupportLog::new(&fixture.0);
        let workbench = DesktopSupportLog::new_workbench(&fixture.0);
        assert_eq!(framework.0.domain, SupportLogDomain::Framework);
        assert_eq!(workbench.0.domain, SupportLogDomain::Workbench);
        for (log, directory, name, source) in [
            (
                &framework,
                fixture.0.join("yichen").join("support"),
                "yichen-support-2026-11-01.jsonl",
                "yichen_desktop",
            ),
            (
                &workbench,
                fixture.0.join("llm_workbench").join("support"),
                "workbench-support-2026-11-01.jsonl",
                "llm_workbench",
            ),
        ] {
            assert_eq!(log.directory(), directory.as_path());
            assert!(!log.directory().exists());
            for _ in 0..2 {
                log.record_at(day(1), lifecycle()).unwrap();
            }
            let lines = fs::read_to_string(log.directory().join(name)).unwrap();
            let records: Vec<Value> = lines
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(records.len(), 2);
            for record in records {
                assert_eq!(record["schema_version"], 1);
                assert_eq!(record["source"], source);
                assert_eq!(record["recorded_at_unix_ms"], day(1).timestamp_millis());
                assert_eq!(record["version"], env!("CARGO_PKG_VERSION"));
                assert_eq!(record["process_id"], std::process::id());
                assert_eq!(record["event"], "lifecycle");
                assert_eq!(record["operation"], "startup_ready");
                assert_eq!(record["elapsed_ms"], 1);
            }
            assert_eq!(fs::read_dir(log.directory()).unwrap().count(), 1);
            assert_eq!(log.warning_code(), None);
        }
    }

    #[test]
    fn workbench_requires_its_existing_parent_directory() {
        let fixture = TestLogs::new();
        let parent = fixture.0.join("llm_workbench");
        fs::remove_dir(&parent).unwrap();
        let log = DesktopSupportLog::new_workbench(&fixture.0);
        assert!(!parent.exists());
        assert_eq!(log.record_at(day(1), lifecycle()), Err(LOG_UNAVAILABLE));
        assert_eq!(log.warning_code(), Some(LOG_UNAVAILABLE));
        assert!(!parent.exists());
    }

    #[test]
    fn each_domain_rejects_foreign_source_before_append() {
        let fixture = TestLogs::new();
        for (log, foreign_domain) in [
            (
                DesktopSupportLog::new(&fixture.0),
                SupportLogDomain::Workbench,
            ),
            (
                DesktopSupportLog::new_workbench(&fixture.0),
                SupportLogDomain::Framework,
            ),
        ] {
            fs::create_dir(log.directory()).unwrap();
            let member = log
                .directory()
                .join(day_file_name(log.0.domain, day(1).date_naive()));
            let bytes = encode_record(foreign_domain, day(1), lifecycle()).unwrap();
            fs::write(&member, &bytes).unwrap();
            assert_eq!(log.record_at(day(1), lifecycle()), Err(LOG_UNOWNED));
            assert_eq!(log.warning_code(), Some(LOG_UNOWNED));
            assert_eq!(fs::read(&member).unwrap(), bytes);
        }
    }

    #[test]
    fn each_domain_retention_requires_its_own_prefix_and_source() {
        let fixture = TestLogs::new();
        for (log, foreign_domain) in [
            (
                DesktopSupportLog::new(&fixture.0),
                SupportLogDomain::Workbench,
            ),
            (
                DesktopSupportLog::new_workbench(&fixture.0),
                SupportLogDomain::Framework,
            ),
        ] {
            let domain = log.0.domain;
            log.record_at(day(1), lifecycle()).unwrap();
            log.record_at(day(4), lifecycle()).unwrap();
            let expired = log.directory().join(day_file_name(domain, day(1).date_naive()));
            let retained = log.directory().join(day_file_name(domain, day(4).date_naive()));
            let foreign_source = log.directory().join(day_file_name(domain, day(2).date_naive()));
            let foreign_source_bytes = encode_record(foreign_domain, day(2), lifecycle()).unwrap();
            fs::write(&foreign_source, &foreign_source_bytes).unwrap();
            // A foreign prefix is not ours, even when its first record has our source.
            let foreign_prefix = log
                .directory()
                .join(day_file_name(foreign_domain, day(3).date_naive()));
            let foreign_prefix_bytes = encode_record(domain, day(3), lifecycle()).unwrap();
            fs::write(&foreign_prefix, &foreign_prefix_bytes).unwrap();

            log.maintain_retention_at(&mut log.0.state.lock().unwrap(), day(10).date_naive());
            assert!(!expired.exists());
            assert!(retained.is_file());
            assert_eq!(fs::read(&foreign_source).unwrap(), foreign_source_bytes);
            assert_eq!(fs::read(&foreign_prefix).unwrap(), foreign_prefix_bytes);
            assert_eq!(log.warning_code(), Some(RETENTION_INCOMPLETE));

            fs::remove_file(&foreign_source).unwrap();
            log.maintain_retention_at(&mut log.0.state.lock().unwrap(), day(11).date_naive());
            assert!(!retained.exists());
            assert_eq!(fs::read(&foreign_prefix).unwrap(), foreign_prefix_bytes);
            assert_eq!(log.warning_code(), None);
        }
    }

    #[test]
    fn browser_open_support_event_preserves_only_stage_and_safe_codes() {
        let fixture = TestLogs::new();
        let log = DesktopSupportLog::new(&fixture.0);
        let today = Utc::now().date_naive();
        let trace_id = "a".repeat(32);
        log.record_browser_open_failure(BrowserOpenFailure {
            caller: BrowserOpenCaller::BrowserService,
            stage: BrowserOpenStage::ProfileStorage,
            error_code: "browser.storage_unavailable",
            trace_id: Some(&trace_id),
            runtime_version: Some("157.0.4341.24"),
            native_code: Some("access_denied"),
            raw_os_error: Some(5),
        });
        log.record_browser_open_failure(BrowserOpenFailure {
            caller: BrowserOpenCaller::Personal,
            stage: BrowserOpenStage::NativeCreate,
            error_code: "browser.surface_create_failed",
            trace_id: Some("C:/private/path"),
            runtime_version: Some("C:/private/path"),
            native_code: Some("https://private.example"),
            raw_os_error: None,
        });
        let lines =
            fs::read_to_string(log.directory().join(day_file_name(log.0.domain, today))).unwrap();
        let events: Vec<Value> = lines.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["event"], "browser_open_failed");
        assert_eq!(events[0]["stage"], "profile_storage");
        assert_eq!(events[0]["trace_id"], trace_id);
        assert_eq!(events[0]["runtime_version"], "157.0.4341.24");
        assert_eq!(events[0]["raw_os_error"], 5);
        assert_eq!(events[0]["native_code"], "access_denied");
        assert_eq!(events[1]["stage"], "native_create");
        assert!(!lines.contains("private"));
    }

    #[test]
    fn periodic_scheduler_observer_bounds_only_same_scope_same_error() {
        let mut observer = PeriodicSchedulerObserver::new();
        let now = Instant::now();
        let retry = |secs| now + Duration::from_secs(secs);
        let unavailable = Err("planning.storage_unavailable");
        assert!(observer.observe("owner-a", Some(Ok(false)), now).is_none());
        let first = observer.observe("owner-a", Some(unavailable), now).unwrap();
        assert_eq!(first.error_code, unavailable.err());
        assert_eq!(first.repeated_failures, 0);
        assert!(
            observer
                .observe("owner-a", Some(unavailable), retry(60))
                .is_none()
        );
        assert!(observer.observe("owner-a", None, retry(120)).is_none());
        let summary = observer
            .observe("owner-a", Some(unavailable), retry(300))
            .unwrap();
        assert_eq!(summary.error_code, unavailable.err());
        assert_eq!(summary.repeated_failures, 2);
        assert!(
            observer
                .observe("owner-a", Some(unavailable), retry(360))
                .is_none()
        );
        let changed_error = observer
            .observe("owner-a", Some(Err("planning.scope_invalid")), retry(361))
            .unwrap();
        assert_eq!(changed_error.previous_error_code, unavailable.err());
        assert_eq!(changed_error.repeated_failures, 1);
        let next_owner = observer
            .observe("owner-b", Some(Err("planning.scope_invalid")), retry(362))
            .unwrap();
        assert_eq!(next_owner.previous_error_code, None);
        assert_eq!(next_owner.repeated_failures, 0);
        let recovered = observer
            .observe("owner-b", Some(Ok(false)), retry(363))
            .unwrap();
        assert_eq!(
            recovered.previous_error_code,
            Some("planning.scope_invalid")
        );
        assert!(!recovered.changed);
        assert!(
            observer
                .observe("owner-b", Some(Ok(false)), retry(364))
                .is_none()
        );
    }

    #[test]
    fn periodic_scheduler_log_never_labels_idle_recovery_as_completed_work() {
        let fixture = TestLogs::new();
        let log = DesktopSupportLog::new(&fixture.0);
        let mut observer = PeriodicSchedulerObserver::new();
        let now = Instant::now();
        let first = observer
            .observe("owner", Some(Err("planning.storage_unavailable")), now)
            .unwrap();
        log.record_periodic_scheduler(SchedulerOperation::PlanningArchive, now, first);
        let recovered = observer.observe("owner", Some(Ok(false)), now).unwrap();
        log.record_periodic_scheduler(SchedulerOperation::PlanningArchive, now, recovered);
        for _ in 0..2 {
            let changed = observer.observe("owner", Some(Ok(true)), now).unwrap();
            log.record_periodic_scheduler(SchedulerOperation::PlanningArchive, now, changed);
        }
        let mut records = Vec::new();
        for entry in fs::read_dir(log.directory()).unwrap() {
            let contents = fs::read_to_string(entry.unwrap().path()).unwrap();
            records.extend(
                contents
                    .lines()
                    .map(|line| serde_json::from_str::<Value>(line).unwrap()),
            );
        }
        let outcomes: Vec<_> = records
            .iter()
            .map(|record| record["outcome"].as_str().unwrap())
            .collect();
        assert_eq!(outcomes, ["failed", "recovered", "completed", "completed"]);
        assert_eq!(
            records[1]["previous_error_code"],
            "planning.storage_unavailable"
        );
        assert!(!records[1].as_object().unwrap().contains_key("scope"));
    }

    #[test]
    fn midnight_rollover_and_idle_retention_delete_only_recognized_old_logs() {
        let fixture = TestLogs::new();
        let log = DesktopSupportLog::new(&fixture.0);
        for number in 1..=7 {
            log.record_at(day(number), lifecycle()).unwrap();
        }
        let first = log.directory().join(day_file_name(log.0.domain, day(1).date_naive()));
        let second = log.directory().join(day_file_name(log.0.domain, day(2).date_naive()));
        assert!(first.is_file());
        let foreign = log.directory().join("yichen-support-2026-10-31.jsonl");
        let other_owner = log.directory().join("full_trace.sqlite3");
        fs::write(&foreign, b"foreign file").unwrap();
        fs::write(&other_owner, b"never managed by this writer").unwrap();
        log.maintain_retention_at(&mut log.0.state.lock().unwrap(), day(8).date_naive());
        assert!(!first.exists());
        assert!(second.is_file());
        assert_eq!(fs::read(&foreign).unwrap(), b"foreign file");
        assert!(other_owner.exists());
        assert_eq!(log.warning_code(), Some(RETENTION_INCOMPLETE));
        log.record_at(day(8), lifecycle()).unwrap();
        assert!(
            log.directory()
                .join(day_file_name(log.0.domain, day(8).date_naive()))
                .is_file()
        );
    }

    #[test]
    fn gateway_projection_preserves_opaque_ids_and_never_serializes_payload() {
        let fixture = TestLogs::new();
        let log = DesktopSupportLog::new(&fixture.0);
        let gateway_id = format!("gateway-{}", "a".repeat(32));
        let trace_id = "b".repeat(32);
        log.record_host_gateway(
            "xingshi.business.mutate",
            &gateway_id,
            &trace_id,
            Duration::from_millis(3),
            &Ok(json!({"disposition": "unchanged", "other": "sensitive business content"})),
        );
        log.record_host_gateway(
            "other.private_payload",
            "arbitrary/private/id",
            "A:/private-path",
            Duration::ZERO,
            &Err("beichen.failure?token=private"),
        );
        let rows = fs::read_dir(log.directory())
            .unwrap()
            .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect::<Vec<_>>()
            .join("");
        let records: Vec<Value> = rows
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let successful = records
            .iter()
            .find(|record| record["operation"] == "business_mutate")
            .unwrap();
        assert_eq!(successful["business_disposition"], "unchanged");
        assert_eq!(successful["bridge_outcome"], "returned");
        assert_eq!(successful["gateway_request_id"], gateway_id);
        assert_eq!(successful["trace_id"], trace_id);
        assert_eq!(successful["elapsed_ms"], 3);
        let failed = records
            .iter()
            .find(|record| record["operation"] == "other")
            .unwrap();
        assert_eq!(failed["bridge_outcome"], "rejected");
        assert!(failed.get("error_code").is_none());
        assert!(failed.get("trace_id").is_none());
        assert!(!rows.contains("private"));
        assert!(!rows.contains("sensitive business content"));
    }

    #[test]
    fn blocked_writer_reports_gap_without_creating_or_touching_foreign_file() {
        let fixture = TestLogs::new();
        let log = DesktopSupportLog::new(&fixture.0);
        fs::create_dir(log.directory()).unwrap();
        let date = day(1).date_naive();
        let member = log.directory().join(day_file_name(log.0.domain, date));
        fs::write(&member, b"not managed").unwrap();
        assert_eq!(log.record_at(day(1), lifecycle()), Err(LOG_UNOWNED));
        assert_eq!(log.warning_code(), Some(LOG_UNOWNED));
        assert_eq!(fs::read(&member).unwrap(), b"not managed");
        log.record_at(day(2), lifecycle()).unwrap();
        assert_eq!(log.warning_code(), Some(LOG_UNOWNED));
    }

    #[test]
    fn hard_linked_member_is_never_appended_or_retired() {
        let fixture = TestLogs::new();
        let log = DesktopSupportLog::new(&fixture.0);
        fs::create_dir(log.directory()).unwrap();
        let victim = fixture.0.join("separate-file");
        let bytes = encode_record(log.0.domain, day(1), lifecycle()).unwrap();
        fs::write(&victim, &bytes).unwrap();
        let alias = log.directory().join(day_file_name(log.0.domain, day(1).date_naive()));
        fs::hard_link(&victim, &alias).unwrap();
        assert_eq!(log.record_at(day(1), lifecycle()), Err(LOG_UNSAFE));
        log.maintain_retention_at(&mut log.0.state.lock().unwrap(), day(8).date_naive());
        assert!(alias.exists());
        assert_eq!(fs::read(&victim).unwrap(), bytes);
    }
}

