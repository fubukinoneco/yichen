use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, TryLockError, Weak};
use std::time::{Duration, Instant};

#[path = "beichen_workbench_runtime.rs"]
mod workbench_runtime;

#[path = "beichen_migration_gateway.rs"]
mod migration_gateway;
pub(crate) use migration_gateway::{NativeMigrationAuthority, XingshiMigrationHostGateway};

#[path = "beichen_resource_knowledge.rs"]
mod resource_knowledge;

#[path = "beichen_bound_owner_governance.rs"]
mod bound_owner_governance;

#[path = "beichen_autonomous_tools.rs"]
mod autonomous_tools;
pub(crate) use autonomous_tools::AutonomousToolInvocation;

#[cfg(test)]
#[path = "beichen_migration_fixture.rs"]
mod migration_fixture;

#[cfg(test)]
#[path = "beichen_formal_supervisor_admission_tests.rs"]
mod supervisor_shutdown_regression;

#[cfg(test)]
#[path = "xingshi_business_mutation_tests.rs"]
mod xingshi_business_mutation_tests;

#[cfg(all(test, windows))]
#[path = "beichen_frontend_cold_tests.rs"]
mod frontend_cold_regression;

use base64ct::{Base64, Encoding};
use chrono::{SecondsFormat, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_beichen_sidecar::{
    BeichenMaintenanceOutcome, BeichenReadiness, BeichenSidecarConfig, BeichenSidecarErrorKind,
    BeichenSidecarManager, BeichenStartOutcome, BeichenStopOutcome, BeichenStreamEvent,
};
use yichen_contracts::{
    BEICHEN_CONVERSATION_HISTORY_LIST_OPERATION, BEICHEN_CONVERSATION_HISTORY_MESSAGES_OPERATION,
    BEICHEN_FRONTEND_EMBED_OPERATION, BEICHEN_LLM_ROLE_STATUS_OPERATION,
    BeichenConversationHistoryListRequest, BeichenConversationHistoryListResult,
    BeichenConversationHistoryMessagesRequest, BeichenConversationHistoryMessagesResult,
    BeichenFrontendEmbedInfo, BeichenLlmRoleStatus, BeichenLlmRoleStatusRequest, ErrorCategory,
    ErrorEnvelope, ErrorSeverity, Retryability, TraceContext, XINGSHI_NODE_EXECUTION_OPERATION,
    XingshiNodeExecutionRequest, XingshiNodeExecutionResult,
    YICHEN_TOOL_GATEWAY_DESCRIBE_OPERATION, YICHEN_TOOL_GATEWAY_INVOKE_OPERATION,
    YICHEN_TOOL_GATEWAY_PREPARE_OPERATION, YICHEN_TOOL_GATEWAY_SEARCH_OPERATION,
    YICHEN_TOOL_GATEWAY_TASK_OPERATION, YichenToolAuditRecord, YichenToolCallResult,
    YichenToolCatalogSnapshot, YichenToolDisclosure, YichenToolGatewayDescribeRequest,
    YichenToolGatewayInvokeRequest, YichenToolGatewayPreparation, YichenToolGatewayPrepareRequest,
    YichenToolGatewaySearchRequest, YichenToolGatewaySearchResult, YichenToolGatewayTaskRequest,
    YichenToolIdentityKind, YichenToolWorkspaceScope,
};
use yichen_managed_sidecar::{ManagedSidecarProcessDiagnostic, ManagedSidecarReadiness};
use yichen_runtime::{
    DataDirectory, DataRootLayout, ExitCause, ProcessHealth, ProcessPhase, StopReason,
};
use yichen_standard_tools::system_file_picker_asset_ingress_package;
use yichen_tool_executor::{SystemToolClock, ToolAuditWriteError, YichenToolAuditPort};
use yichen_tool_gateway::{
    EmptyTaskQueryPort, ToolGatewayError, ToolGatewayErrorKind, YichenToolGateway,
};
use yichen_tool_registry::{YichenToolCallerPrincipal, YichenToolVisibilityContext};

use crate::agent_bridge::DesktopVisionControlState;
use crate::agent_control_tools::{
    agent_control_tool_handlers, agent_control_tool_package, apply_framework_capture_visibility,
    computer_use_tool_handlers,
};
use crate::ai_avatar_control::AiAvatarControlState;
use crate::beichen_conversation_queue::{
    BeichenConversationAdmission, DurableAdmission, DurableConversationRecord,
};
use crate::beichen_visible_text::{
    VISIBLE_TEXT_OPT_IN, VisibleTextSnapshot, VisibleTextStream, is_visible_text_frame,
};
use crate::beichen_recovery::{
    BeichenCrashErrorBootstrap, BeichenCrashErrorLastExit, BeichenCrashErrorProcessDiagnostic,
    BeichenCrashErrorRecord, BeichenIncidentState, BeichenIncidentSummary,
    BeichenProfileWriterLease, BeichenRecoveryAttemptGuard, BeichenRecoveryAttemptReceipt,
    BeichenRecoveryAttemptRequest, BeichenRecoveryCheck, BeichenRecoveryCheckState,
    BeichenRecoveryCoordinator, BeichenRecoveryDirectoryStatus, BeichenRecoveryOwnerReceiptRef,
    PreparedBeichenGeneration, PreparedBeichenRepairShell,
    beichen_recovery_directory_status_from_checks,
};
use crate::browser_service::yichen_tools::{
    BEICHEN_BROWSER_ACQUIRE_TOOL, BEICHEN_BROWSER_PRESENT_TOOL, BEICHEN_BROWSER_TOOL_PREFIX, NativeBeichenBrowserRun, native_beichen_browser_principal,
    native_beichen_document_available, with_native_beichen_browser,
    yichen_tool_handlers as browser_tool_handlers, yichen_tool_package as browser_tool_package,
};
use crate::browser::local_document::model as document_model;
use crate::capability_registry::{
    CAPABILITY_REGISTRY_PROMPT_OPERATION, CapabilityRegistryPromptProjection,
    ScopedCapabilityRegistryPromptSnapshot,
};
use crate::cognition_chain_diagnostics::{
    CognitionChainCaptureArmReceipt, CognitionChainCaptureTarget, CognitionChainDiagnostics,
    CognitionChainEvidenceProjection, ObservationScope, RecoveryFinishedObservation,
};
use crate::component_commands::{ComponentCommandPublisher, ComponentInstanceCommandService};
use crate::component_content::ComponentContentService;
use crate::component_tools::{ComponentPatchPublisher, component_tool_handlers};
use crate::ipc;
use crate::resource_tools::resource_tool_handlers;
use crate::workbench_tools::{
    WORKBENCH_PROVIDER_MODULE, WorkbenchToolService, capability_registry_tool_package,
    tool_handlers as workbench_tool_handlers, workbench_tool_package,
};
use crate::xingshi_formal::{
    SidecarFormalArtifactDescriptor, SidecarFormalBindingResult,
    SidecarFormalFailureDiagnosticRequest, SidecarFormalJobRef, SidecarFormalPollResult,
    SidecarFormalSubmitRequest, SidecarFormalSubmitResult, XingshiBusinessQueryRequest,
    XingshiCognitionAuditRequest, XingshiCognitionContextRequest, XingshiCognitionContextResult,
    XingshiFormalFailureDiagnosticProjection, XingshiOnlineOperationGuard,
    XingshiOnlineOperationTracker, XingshiReflectionDraftSubmitRequest,
    XingshiReflectionPrepareReceipt, XingshiReflectionPrepareRequest,
    XingshiReflectionSubmitResponse, XingshiReflectionTargetReceipt,
    XingshiReflectionTargetRequest, XingshiReflectionTaskPreviewReceipt,
    XingshiReflectionTaskPreviewRequest,
};
use yichen_instance_runtime::InstanceRuntime;
use yichen_xingshi_runtime::{
    BusinessMutationRequest, CreateGovernanceProposalRequest, ExternalCoreAdminStatus,
    FormalMemoryRecallSourcePath, FormalPrepareRequest, FormalPrepareResponse, GovernanceApplyCommand,
    GovernanceProposalKind, GovernanceProposalState, GovernanceVoteDecision, HardPermission, PostgresGovernanceStore,
    PostgresXingshiFormalStore, RecordGovernanceApplyReceiptRequest, RuntimeBusinessGetRequest,
    RuntimeBusinessQueryRequest, RuntimeCognitionAuditRequest, RuntimeCognitionChunkRequest,
    RuntimeIdentityLookup, RuntimeIdentityResolveRequest, RuntimeReadRequest, XingshiFormalErrorKind,
};

const MAX_TOOL_AUDIT_RECORDS: usize = 4_096;
const BEICHEN_BOOTSTRAP_POLL_INTERVAL: Duration = Duration::from_millis(250);
const BEICHEN_RECOVERY_RETRY_BASE: Duration = Duration::from_secs(2);
const BEICHEN_RECOVERY_RETRY_MAX: Duration = Duration::from_secs(60);
const BEICHEN_RECOVERY_CONTROL_WAIT_BUDGET: Duration = Duration::from_secs(60);
pub(crate) const BEICHEN_DESKTOP_SHUTDOWN_BUDGET: Duration = Duration::from_secs(60);
const BEICHEN_TERMINAL_DELIVERY_MARGIN: Duration = Duration::from_secs(5);
const BEICHEN_READ_DIAGNOSTIC_MANAGER_WAIT_BUDGET: Duration = Duration::from_millis(250);
const BEICHEN_PROJECT_NAVIGATION_LOCK_WAIT_BUDGET: Duration = Duration::from_millis(250);
const BEICHEN_PROJECT_NAVIGATION_OPERATION: &str = "host.beichen.sequence.project_navigation";
const MAX_BEICHEN_CRASH_STDERR_BYTES: usize = 16 * 1024;
const BEICHEN_CONVERSATION_QUEUE_CAPACITY: usize = 64;
const DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID: &str = "yichen.desktop.history.v1";
const XINGSHI_FORMAL_PREPARE_OPERATION: &str = "xingshi.formal.prepare";
const XINGSHI_FORMAL_BINDING_OPERATION: &str = "xingshi.formal.binding";
const BEICHEN_SELF_IDENTITY_NAME_OPERATION: &str = "beichen.self_identity.display_name";
const XINGSHI_FORMAL_SUBMIT_OPERATION: &str = "xingshi.formal.submit";
const XINGSHI_FORMAL_POLL_OPERATION: &str = "xingshi.formal.poll";
const XINGSHI_FORMAL_FAILURE_DIAGNOSTIC_OPERATION: &str = "xingshi.formal.failure_diagnostic";
const XINGSHI_FORMAL_CANCEL_OPERATION: &str = "xingshi.formal.cancel";
const XINGSHI_FORMAL_REFLECTION_TARGET_OPERATION: &str = "xingshi.formal.reflection.target";
const XINGSHI_FORMAL_REFLECTION_TASK_PREVIEW_OPERATION: &str =
    "xingshi.formal.reflection.task_preview";
const XINGSHI_FORMAL_REFLECTION_PREPARE_OPERATION: &str = "xingshi.formal.reflection.prepare";
const XINGSHI_FORMAL_REFLECTION_SUBMIT_DRAFT_OPERATION: &str =
    "xingshi.formal.reflection.submit_draft";
const XINGSHI_FORMAL_ARTIFACT_PUT_CHUNK_OPERATION: &str = "xingshi.formal.artifact.put_chunk";
const XINGSHI_FORMAL_ARTIFACT_SEAL_OPERATION: &str = "xingshi.formal.artifact.seal";
const XINGSHI_FORMAL_ARTIFACT_READ_CHUNK_OPERATION: &str = "xingshi.formal.artifact.read_chunk";
const XINGSHI_FORMAL_ARTIFACT_CHUNK_BYTES: usize = 24_576;
const MAX_XINGSHI_FORMAL_HOST_AUTHORITIES: usize = 128;
const XINGSHI_COGNITION_CONTEXT_OPERATION: &str = "xingshi.cognition.context";
const XINGSHI_IDENTITY_RESOLVE_OPERATION: &str = "xingshi.identity.resolve";
const BEICHEN_GOVERNANCE_PROJECT_OPERATION: &str = "beichen.governance.project";
const BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION: &str = "beichen.governance.authorize_current";
const BEICHEN_GOVERNANCE_PROPOSAL_DESIGN_OPERATION: &str = "beichen.governance.proposal.design";
const BEICHEN_GOVERNANCE_PROPOSAL_VIEW_OPERATION: &str = "beichen.governance.proposal.view";
const BEICHEN_GOVERNANCE_PROPOSAL_VOTE_OPERATION: &str = "beichen.governance.proposal.vote_beichen";
const BEICHEN_GOVERNANCE_CONTENT_APPLY_OPERATION: &str = "governance.content_apply";
const BEICHEN_GOVERNANCE_CONTENT_FREEZE_OPERATION: &str = "governance.content_freeze";
const BEICHEN_GOVERNANCE_CONTENT_READ_OPERATION: &str = "governance.content_read";
const BEICHEN_GOVERNANCE_CONTENT_APPLY_RECEIPT_OPERATION: &str =
    "beichen.governance.content_apply_receipt";
const XINGSHI_COGNITION_GET_OPERATION: &str = "xingshi.cognition.get";
const XINGSHI_BUSINESS_QUERY_OPERATION: &str = "xingshi.business.query";
const XINGSHI_BUSINESS_GET_OPERATION: &str = "xingshi.business.get";
const XINGSHI_BUSINESS_MUTATE_OPERATION: &str = "xingshi.business.mutate";
const XINGSHI_KNOWLEDGE_LIST_OPERATION: &str = "xingshi.knowledge.list";
const XINGSHI_KNOWLEDGE_READ_OPERATION: &str = "xingshi.knowledge.read";
const XINGSHI_KNOWLEDGE_WRITE_OPERATION: &str = "xingshi.knowledge.write";
const XINGSHI_KNOWLEDGE_INTERNALIZE_OPERATION: &str = "xingshi.knowledge.internalize";
const XINGSHI_COGNITION_AUDIT_OPERATION: &str = "xingshi.cognition.audit";
const XINGSHI_FORMAL_RUN_ONCE_OPERATION: &str = "xingshi.formal.run_once";
const XINGSHI_FORMAL_RESTORE_ROW_OPERATION: &str = "xingshi.formal.restore_row";
const XINGSHI_FORMAL_BASIC_STORE_PROBE_OPERATION: &str = "xingshi.formal.basic_store.probe";
const XINGSHI_FORMAL_BASIC_STORE_RECOVER_OPERATION: &str = "xingshi.formal.basic_store.recover";
const XINGSHI_FORMAL_TASK_BOUND_COGNITION_PREPARE_OPERATION: &str =
    "xingshi.formal.task_bound.cognition.prepare";
const XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION: &str = "xingshi.organizer.activity.record";
const XINGSHI_FORMAL_HEALTH_UPDATE_OPERATION: &str = "xingshi.formal.health.update";
const XINGSHI_FORMAL_TIME_LOCK_OPERATION: &str = "xingshi.formal.time.lock";
const BEICHEN_BACKGROUND_REQUEST_BUDGET: Duration = Duration::from_secs(5);

pub(crate) fn is_framework_background_operation(operation: &str) -> bool {
    matches!(
        operation,
        "framework.responses.claim"
            | "framework.responses.settle"
            | "framework.pdi.responses.claim"
            | "framework.pdi.responses.settle"
            | "framework.data_chart.maintain"
            | "framework.media_retention.read"
            | "framework.settings.read"
    )
}

pub(crate) fn is_formal_background_operation(operation: &str) -> bool {
    matches!(
        operation,
        XINGSHI_FORMAL_BINDING_OPERATION
            | XINGSHI_FORMAL_TIME_RESOLVE_OPERATION
            | XINGSHI_FORMAL_TIME_LOCK_OPERATION
            | XINGSHI_FORMAL_TIME_RECOVER_FROM_HISTORY_OPERATION
            | XINGSHI_FORMAL_HEALTH_UPDATE_OPERATION
            | crate::xingshi_notice::XINGSHI_NOTICE_OPERATION
    )
}
const XINGSHI_FORMAL_TIME_RECOVER_FROM_HISTORY_OPERATION: &str =
    "xingshi.formal.time.recover_from_history";
const XINGSHI_FORMAL_TIME_RESOLVE_OPERATION: &str = "xingshi.formal.time.resolve";
const XINGSHI_FORMAL_TIME_UPDATE_OPERATION: &str = "xingshi.formal.time.update";
const XINGSHI_FORMAL_NOTEBOOK_BACKUP_OPERATION: &str = "xingshi.formal.notebook_backup";
const DESKTOP_OUTBOUND_PUBLISH_OPERATION: &str = "yichen.outbound.desktop_publish";
const DESKTOP_RESPONSE_PUBLISH_OPERATION: &str = "yichen.conversation.desktop_response_publish";
const MAX_DESKTOP_OUTBOUND_TEXT_CHARS: usize = 16_000;
const CONNECTOR_INGRESS_HOST_INSTALL_OPERATION: &str = "beichen.connector_ingress_host.install";
const CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION: &str =
    "beichen.connector_ingress_host.authority_issue";
const CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION: &str =
    "beichen.connector_ingress_host.authority_bind";
const CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION: &str =
    "beichen.connector_ingress_host.authority_release";
const CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION: &str =
    "beichen.connector_ingress_host.gateway_dispatch";
pub(crate) const CONNECTOR_INGRESS_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION: &str =
    "beichen.connector_ingress_host.governance_authorize_beichen";
const WORKBENCH_TERMINAL_HOST_AUTHORITY_TTL: Duration = Duration::from_secs(600);
const CONNECTOR_INGRESS_HOST_AUTHORITY_TTL: Duration = Duration::from_secs(600);
const MAX_CONNECTOR_INGRESS_HOST_AUTHORITIES: usize = 1_024;
const BEICHEN_CONVERSATION_LEDGER_FILE: &str = "desktop_conversation_ingress.json";
static BEICHEN_CRASH_ERROR_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum XingshiFormalComponentStatus {
    Healthy,
    Degraded,
    Failed,
    Starting,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalHealthUpdateRequest {
    pub schema_version: u32,
    pub reporter_id: String,
    pub observed_at_unix_ms: u64,
    pub ttl_seconds: u32,
    pub runtime_ready: bool,
    pub worker_alive: bool,
    pub scheduler_alive: bool,
    pub postgres_ready: bool,
    pub analysis_ready: bool,
    pub backup_ready: bool,
    pub analysis_tasks_ready: bool,
    pub runtime_status: XingshiFormalComponentStatus,
    pub worker_status: XingshiFormalComponentStatus,
    pub scheduler_status: XingshiFormalComponentStatus,
    pub postgres_status: XingshiFormalComponentStatus,
    pub analysis_status: XingshiFormalComponentStatus,
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug_channel: Option<XingshiFormalDebugChannelRequest>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct XingshiFormalDebugChannelRequest {
    pub schema_version: u32,
    pub applied_revision: Option<u64>,
    pub events: Vec<XingshiFormalDebugEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct XingshiFormalDebugEvent {
    pub stage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalDebugSettings {
    pub schema_version: u32,
    pub settings_revision: u64,
    pub details_enabled: bool,
}

fn parse_xingshi_formal_debug_settings(
    value: Option<serde_json::Value>,
) -> Option<XingshiFormalDebugSettings> {
    let settings: XingshiFormalDebugSettings = serde_json::from_value(value?).ok()?;
    (settings.schema_version == 1).then_some(settings)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalTimeUpdateRequest {
    pub schema_version: u32,
    pub timezone_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalTimeResult {
    pub schema_version: u32,
    pub timezone_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalTimeRecoveryResult {
    pub schema_version: u32,
    pub timezone_name: String,
    pub locked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalNotebookBackupRequest {
    pub schema_version: u32,
    pub run_id: String,
    pub workspace_id: String,
    pub period_key: String,
    pub postgres_manifest_sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum XingshiFormalNotebookBackupStatus {
    Completed,
    Noop,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalNotebookBackupResponse {
    pub schema_version: u32,
    pub run_id: String,
    pub workspace_id: String,
    pub period_key: String,
    pub postgres_manifest_sha256: String,
    pub verified: bool,
    pub status: XingshiFormalNotebookBackupStatus,
    pub target_id: String,
    pub from_change_seq: u64,
    pub to_change_seq: u64,
    pub entry_count: u64,
    pub chain_sha256: String,
    pub segment_count: u64,
    pub segment_file: Option<String>,
    pub segment_sha256: Option<String>,
    pub manifest_file: Option<String>,
    pub manifest_sha256: Option<String>,
    pub receipt_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct XingshiFormalSidecarFailure {
    pub code: String,
    pub retryable: bool,
    pub retry_after_ms: Option<u64>,
    stable_code: &'static str,
}

impl XingshiFormalSidecarFailure {
    fn local(code: &'static str) -> Self {
        Self {
            code: code.to_owned(),
            retryable: false,
            retry_after_ms: None,
            stable_code: code,
        }
    }

    fn from_sidecar(error: &yichen_beichen_sidecar::BeichenSidecarError) -> Self {
        let stable_code = map_xingshi_formal_error(error);
        let retryable = error.failure_retryable().unwrap_or(matches!(
            error.kind(),
            BeichenSidecarErrorKind::NotRunning
                | BeichenSidecarErrorKind::ProtocolFailed
                | BeichenSidecarErrorKind::ProtocolTimedOut
                | BeichenSidecarErrorKind::ProtocolDisconnected
                | BeichenSidecarErrorKind::RequestTimedOut
        ));
        Self {
            code: error.failure_code().unwrap_or(stable_code).to_owned(),
            retryable,
            retry_after_ms: error.failure_retry_after_ms(),
            stable_code,
        }
    }

    const fn stable_code(&self) -> &'static str {
        self.stable_code
    }

    fn not_running() -> Self {
        Self {
            code: "beichen.not_running".to_owned(),
            retryable: true,
            retry_after_ms: Some(30_000),
            stable_code: "beichen.not_running",
        }
    }
}

fn validate_xingshi_formal_active_state(
    owner_bound: bool,
    active_present: bool,
    active_matches_owner: bool,
    active_repair_mode: bool,
) -> Result<(), XingshiFormalSidecarFailure> {
    if !owner_bound {
        return Err(XingshiFormalSidecarFailure::local(
            "beichen.identity_not_bound",
        ));
    }
    if !active_present || !active_matches_owner || active_repair_mode {
        return Err(XingshiFormalSidecarFailure::not_running());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum XingshiFormalAggregateStatus {
    Healthy,
    Degraded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct XingshiFormalComponentStatusMap {
    runtime: XingshiFormalComponentStatus,
    worker: XingshiFormalComponentStatus,
    scheduler: XingshiFormalComponentStatus,
    postgres: XingshiFormalComponentStatus,
    analysis: XingshiFormalComponentStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct XingshiFormalReportedHealth {
    status: XingshiFormalAggregateStatus,
    runtime_ready: bool,
    worker_alive: bool,
    scheduler_alive: bool,
    postgres_ready: bool,
    analysis_ready: bool,
    backup_ready: bool,
    analysis_tasks_ready: bool,
    binding_status: String,
    completion_semantics: String,
    message: Option<String>,
    reporter_id: String,
    observed_at_unix_ms: u64,
    received_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    ttl_seconds: u32,
    stale: bool,
    component_status: XingshiFormalComponentStatusMap,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct XingshiFormalHealthUpdateResponse {
    schema_version: u32,
    accepted: bool,
    reporter_id: String,
    observed_at_unix_ms: u64,
    received_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    health: XingshiFormalReportedHealth,
    #[serde(default)]
    debug_channel: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct XingshiFormalArtifactReadChunkResult {
    schema_version: u32,
    artifact_ref: String,
    artifact_kind: String,
    artifact_sha256: String,
    total_bytes: u64,
    content_type: String,
    chunk_start_byte: u64,
    chunk_end_byte_exclusive: u64,
    chunk_base64: String,
    #[serde(default, rename = "chunk_sha256")]
    _chunk_sha256: Option<String>,
    next_start_byte: Option<u64>,
}

fn externalize_formal_submit_materials(
    mut payload: Value,
    mut upload: impl FnMut(&str, &Value) -> Result<SidecarFormalArtifactDescriptor, XingshiFormalSidecarFailure>,
) -> Result<Value, XingshiFormalSidecarFailure> {
    for (field, artifact_kind) in [
        ("business_source_bundle", "submit_business_source_bundle"),
        ("reflection_evidence_bundle", "reflection_evidence_bundle"),
        ("formal_table_rows", "formal_table_rows"),
        ("relationship_subjects", "relationship_subjects"),
    ] {
        let value = payload.as_object_mut()
            .ok_or_else(|| XingshiFormalSidecarFailure::local("xingshi.formal_request_invalid"))?
            .remove(field);
        if let Some(value) = value && !value.is_null() {
            if matches!(artifact_kind, "formal_table_rows" | "relationship_subjects") {
                yichen_xingshi_runtime::formal_target_artifact_json_size(&value)
                    .map_err(|error| XingshiFormalSidecarFailure::local(error.diagnostic_code()))?;
            }
            let descriptor = upload(artifact_kind, &value)?;
            payload.as_object_mut()
                .ok_or_else(|| XingshiFormalSidecarFailure::local("xingshi.formal_request_invalid"))?
                .insert(format!("{field}_artifact"), serde_json::to_value(descriptor)
                    .map_err(|_| XingshiFormalSidecarFailure::local("xingshi.formal_request_invalid"))?);
        }
    }
    Ok(payload)
}

#[derive(Default)]
struct BoundedToolAudit {
    records: VecDeque<YichenToolAuditRecord>,
}

impl YichenToolAuditPort for BoundedToolAudit {
    fn append(&mut self, record: YichenToolAuditRecord) -> Result<(), ToolAuditWriteError> {
        if record.validate().is_err() {
            return Err(ToolAuditWriteError);
        }
        if self.records.len() == MAX_TOOL_AUDIT_RECORDS {
            self.records.pop_front();
        }
        self.records.push_back(record);
        Ok(())
    }
}

struct DesktopToolGateway {
    inner: YichenToolGateway<BoundedToolAudit, SystemToolClock, EmptyTaskQueryPort>,
    avatar_control: AiAvatarControlState,
    meme_snapshot_app: Option<Arc<Mutex<Option<tauri::AppHandle>>>>,
}

impl DesktopToolGateway {
    fn new(audit: BoundedToolAudit, clock: SystemToolClock, tasks: EmptyTaskQueryPort) -> Self {
        Self {
            inner: YichenToolGateway::new(audit, clock, tasks),
            avatar_control: AiAvatarControlState::default(),
            meme_snapshot_app: None,
        }
    }

    fn with_avatar_control(mut self, avatar_control: AiAvatarControlState) -> Self {
        self.avatar_control = avatar_control;
        self
    }

    fn runtime_visibility(
        &self,
        context: &YichenToolVisibilityContext,
    ) -> YichenToolVisibilityContext {
        let mut current = context.clone();
        apply_framework_capture_visibility(&mut current);
        self.avatar_control.apply_visibility(&mut current);
        crate::beichen_computer_use::apply_visibility(&mut current);
        let document_available = native_beichen_document_available(&current);
        document_model::beichen_visibility(&mut current, document_available);
        current
    }

    fn visible_catalog(
        &self,
        context: &YichenToolVisibilityContext,
    ) -> Result<YichenToolCatalogSnapshot, ToolGatewayError> {
        self.inner
            .visible_catalog(&self.runtime_visibility(context))
    }

    fn search(
        &self,
        context: &YichenToolVisibilityContext,
        request: &YichenToolGatewaySearchRequest,
    ) -> Result<YichenToolGatewaySearchResult, ToolGatewayError> {
        self.inner
            .search(&self.runtime_visibility(context), request)
    }

    fn describe(
        &mut self,
        context: &YichenToolVisibilityContext,
        request: &YichenToolGatewayDescribeRequest,
    ) -> Result<YichenToolDisclosure, ToolGatewayError> {
        let current = self.runtime_visibility(context);
        self.inner.describe(&current, request)
    }

    fn prepare(
        &mut self,
        context: &YichenToolVisibilityContext,
        request: &YichenToolGatewayPrepareRequest,
        trace_id: &str,
    ) -> Result<YichenToolGatewayPreparation, ToolGatewayError> {
        let current = self.runtime_visibility(context);
        self.inner.prepare(&current, request, trace_id)
    }

    fn invoke(
        &mut self,
        context: &YichenToolVisibilityContext,
        request: &YichenToolGatewayInvokeRequest,
        trace_id: &str,
    ) -> Result<YichenToolCallResult, ToolGatewayError> {
        let current = self.runtime_visibility(context);
        self.inner.invoke(&current, request, trace_id)
    }
}

impl std::ops::Deref for DesktopToolGateway {
    type Target = YichenToolGateway<BoundedToolAudit, SystemToolClock, EmptyTaskQueryPort>;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl std::ops::DerefMut for DesktopToolGateway {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}
type DesktopOutboundSink =
    Arc<dyn Fn(&str, &str, &str, &str) -> Result<String, &'static str> + Send + Sync + 'static>;
type WorkbenchTerminalHostRequestHandler = Arc<
    dyn Fn(&yichen_contracts::SidecarHostRequest) -> Result<Value, String> + Send + Sync + 'static,
>;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DesktopOutboundPublishRequest {
    intent_id: String,
    session_id: String,
    text: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DesktopResponsePublishRequest {
    response_id: String,
    session_id: String,
    text: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct DesktopOutboundNotification {
    pub delivery_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
    pub session_id: String,
    pub text: String,
}

struct ActiveBeichen {
    person_id: String,
    identity_epoch: u64,
    worker_generation: u64,
    repair_mode: bool,
    manager: Arc<Mutex<BeichenSidecarManager>>,
    frontend_embed_info: Option<(u32, BeichenFrontendEmbedInfo)>,
    recovery: BeichenRecoveryCoordinator,
    _writer_lease: BeichenProfileWriterLease,
    prepared_generation: Option<PreparedBeichenGeneration>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DesiredBeichenOwner {
    person_id: String,
    identity_epoch: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DesktopBeichenLifecycle {
    Inactive,
    IdentityTransition,
    PreparingGeneration,
    StartingCore,
    LoadingNormal,
    NormalReady,
    StartingRepair,
    RepairReady,
    Failed,
    Stopping,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DesktopBeichenWorkerMode {
    Normal,
    Repair,
}

impl DesktopBeichenWorkerMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Repair => "repair",
        }
    }
}

impl DesktopBeichenLifecycle {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Inactive => "inactive",
            Self::IdentityTransition => "identity_transition",
            Self::PreparingGeneration => "preparing_generation",
            Self::StartingCore => "starting_core",
            Self::LoadingNormal => "loading_normal",
            Self::NormalReady => "normal_ready",
            Self::StartingRepair => "starting_repair",
            Self::RepairReady => "repair_ready",
            Self::Failed => "failed",
            Self::Stopping => "stopping",
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn beichen_crash_error_record(
    person_id: &str,
    identity_epoch: u64,
    desktop_worker_generation: u64,
    desktop_lifecycle: DesktopBeichenLifecycle,
    repair_mode: bool,
    managed_worker_generation: u64,
    managed_phase: ProcessPhase,
    managed_readiness: ManagedSidecarReadiness,
    failure_code: &str,
    last_exit: Option<&yichen_runtime::ExitObservation>,
    process_diagnostic: Option<&ManagedSidecarProcessDiagnostic>,
    bootstrap_stage: Option<&str>,
    bootstrap_component: Option<&str>,
    bootstrap_progress_sequence: Option<u64>,
    supervised_stage: Option<&str>,
    supervised_progress_sequence: Option<u64>,
) -> BeichenCrashErrorRecord {
    let recorded_at_unix_ms = unix_ms();
    let sequence = BEICHEN_CRASH_ERROR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    BeichenCrashErrorRecord {
        schema_version: 1,
        error_id: format!(
            "beichen-crash-{recorded_at_unix_ms:x}-{:x}-{sequence:x}",
            std::process::id()
        ),
        recorded_at_unix_ms,
        person_id: person_id.to_owned(),
        identity_epoch,
        desktop_worker_generation,
        desktop_lifecycle: desktop_lifecycle.as_str().to_owned(),
        worker_mode: if repair_mode { "repair" } else { "normal" }.to_owned(),
        managed_worker_generation,
        managed_phase: process_phase_name(managed_phase).to_owned(),
        managed_readiness: managed_readiness_name(managed_readiness).to_owned(),
        failure_code: failure_code.to_owned(),
        last_exit: last_exit.map(|exit| BeichenCrashErrorLastExit {
            cause: exit_cause_name(exit.cause).to_owned(),
            exit_code: exit.exit_code,
            observed_at_unix_ms: exit.observed_at_ms,
            diagnostic_code: exit.diagnostic_code.clone(),
        }),
        process_diagnostic: process_diagnostic.map(|diagnostic| {
            let stderr_was_locally_truncated = diagnostic
                .stderr_tail
                .as_ref()
                .is_some_and(|value| value.len() > MAX_BEICHEN_CRASH_STDERR_BYTES);
            BeichenCrashErrorProcessDiagnostic {
                exit_code: diagnostic.exit_code,
                stderr_total_bytes: diagnostic.stderr_total_bytes,
                stderr_truncated: diagnostic.stderr_truncated || stderr_was_locally_truncated,
                stderr_tail: diagnostic
                    .stderr_tail
                    .as_deref()
                    .map(|value| bounded_utf8_tail(value, MAX_BEICHEN_CRASH_STDERR_BYTES)),
                stderr_kind: diagnostic.stderr_kind.clone(),
                error_code: diagnostic.error_code.clone(),
                stage: diagnostic.stage.clone(),
                exception_type: diagnostic.exception_type.clone(),
                errno: diagnostic.errno,
                winerror: diagnostic.winerror,
                sqlite_errorcode: diagnostic.sqlite_errorcode,
                sqlite_errorname: diagnostic.sqlite_errorname.clone(),
                start_component: diagnostic.start_component.clone(),
            }
        }),
        bootstrap: BeichenCrashErrorBootstrap {
            stage: bootstrap_stage.map(str::to_owned),
            component: bootstrap_component.map(str::to_owned),
            progress_sequence: bootstrap_progress_sequence,
            supervised_stage: supervised_stage.map(str::to_owned),
            supervised_progress_sequence,
        },
    }
}

fn bounded_utf8_tail(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut start = value.len().saturating_sub(max_bytes);
    while start < value.len() && !value.is_char_boundary(start) {
        start += 1;
    }
    value[start..].to_owned()
}

const fn process_phase_name(phase: ProcessPhase) -> &'static str {
    match phase {
        ProcessPhase::Stopped => "stopped",
        ProcessPhase::Starting => "starting",
        ProcessPhase::Running => "running",
        ProcessPhase::Stopping => "stopping",
        ProcessPhase::RestartBackoff => "restart_backoff",
        ProcessPhase::RestartExhausted => "restart_exhausted",
    }
}

const fn managed_readiness_name(readiness: ManagedSidecarReadiness) -> &'static str {
    match readiness {
        ManagedSidecarReadiness::Stopped => "stopped",
        ManagedSidecarReadiness::Starting => "starting",
        ManagedSidecarReadiness::CoreReady => "core_ready",
        ManagedSidecarReadiness::Loading => "loading",
        ManagedSidecarReadiness::AwaitingEffectsGrant => "awaiting_effects_grant",
        ManagedSidecarReadiness::Activating => "activating",
        ManagedSidecarReadiness::RuntimeReady => "runtime_ready",
        ManagedSidecarReadiness::Failed => "failed",
        ManagedSidecarReadiness::Stopping => "stopping",
    }
}

const fn exit_cause_name(cause: ExitCause) -> &'static str {
    match cause {
        ExitCause::Clean => "clean",
        ExitCause::ExitCode => "exit_code",
        ExitCause::Terminated => "terminated",
        ExitCause::SpawnFailed => "spawn_failed",
        ExitCause::HealthFailed => "health_failed",
        ExitCause::Lost => "lost",
    }
}

#[derive(Clone, Debug)]
struct CachedBeichenFrontend {
    person_id: String,
    identity_epoch: u64,
    worker_generation: u64,
    pid: u32,
    info: BeichenFrontendEmbedInfo,
}

#[derive(Clone, Debug, Default)]
struct BeichenFailureContext {
    component: Option<String>,
    logical_path: Option<String>,
}

#[derive(Serialize)]
struct ConversationDiagnosticsReadRequest<'a> {
    schema_version: u8,
    request_id: &'a str,
    flow: &'a str,
    current_owner_person_id: &'a str,
    current_workspace_id: &'a str,
    current_worker_generation: u64,
}

#[derive(Serialize)]
struct ConversationTraceReadRequest<'a> {
    #[serde(flatten)]
    diagnostics: ConversationDiagnosticsReadRequest<'a>,
    category: &'a str,
    cursor: Option<&'a str>,
}

#[derive(Clone)]
struct BeichenCancellationLease {
    person_id: String,
    identity_epoch: u64,
    worker_generation: u64,
    repair_mode: bool,
    manager: Arc<Mutex<BeichenSidecarManager>>,
    cancellation: Arc<AtomicBool>,
    kind: BeichenOperationKind,
    admitted_at: Instant,
}

#[derive(Clone, Copy)]
enum BeichenOperationKind {
    Conversation,
    Private,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrivateOperationAdmissionError {
    Busy(&'static str),
    Rejected(&'static str),
}

struct SequenceMonitoringWorker {
    identity_epoch: u64,
    generation: u64,
    manager: Arc<Mutex<BeichenSidecarManager>>,
}

impl PrivateOperationAdmissionError {
    fn code(self) -> &'static str {
        match self {
            Self::Busy(_) => "beichen.operation_busy",
            Self::Rejected(code) => code,
        }
    }
}

impl From<&'static str> for PrivateOperationAdmissionError {
    fn from(code: &'static str) -> Self {
        Self::Rejected(code)
    }
}

impl BeichenOperationKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Private => "private",
        }
    }
}

impl BeichenCancellationLease {
    fn matches_worker(&self, active: &ActiveBeichen) -> bool {
        self.person_id == active.person_id
            && self.identity_epoch == active.identity_epoch
            && self.worker_generation == active.worker_generation
            && self.repair_mode == active.repair_mode
            && Arc::ptr_eq(&self.manager, &active.manager)
    }
}

type BeichenCancellationGuard<'a> =
    std::sync::MutexGuard<'a, HashMap<String, BeichenCancellationLease>>;
type PreparedConversationLease<'a> = (BeichenCancellationGuard<'a>, BeichenCancellationLease);

pub struct BeichenConversationRunInput {
    pub request_id: String,
    pub trace: TraceContext,
    pub payload: serde_json::Value,
    pub visibility: Option<YichenToolVisibilityContext>,
    pub cancellation: Arc<AtomicBool>,
}

pub(crate) type BeichenLocalAttachmentGateway = Arc<dyn Fn(&yichen_contracts::SidecarHostRequest)
    -> Result<Value, &'static str> + Send + Sync>;

pub(crate) struct RecoveredConversation<'a> {
    state: &'a DesktopBeichenState,
    record: Option<DurableConversationRecord>,
    cancellation: Arc<AtomicBool>,
}

struct ConversationOperationGuard<'a> {
    state: &'a DesktopBeichenState,
    request_id: &'a str,
    cancellation: &'a Arc<AtomicBool>,
    committed: bool,
}

fn run_conversation_panic_boundary<T>(
    operation: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation))
        .unwrap_or_else(|_| Err("beichen.request_failed".to_owned()))
}

fn logical_conversation_stream_event(
    mut event: BeichenStreamEvent,
    next_sequence: &mut u32,
) -> BeichenStreamEvent {
    // Poll RPCs restart their wire sequence, but UI replay spans the whole request.
    event.sequence = *next_sequence;
    *next_sequence = next_sequence.saturating_add(1);
    event
}

impl ConversationOperationGuard<'_> {
    fn commit(&mut self) {
        self.state
            .release_conversation_lease(self.request_id, self.cancellation, true);
        self.committed = true;
    }
}

impl Drop for ConversationOperationGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            // Release the in-memory FIFO owner while retaining any durable
            // ingress record. A request without a published terminal result
            // must be replayable instead of being silently acknowledged.
            self.state
                .release_conversation_lease(self.request_id, self.cancellation, false);
        }
    }
}

impl RecoveredConversation<'_> {
    pub(crate) fn record(&self) -> &DurableConversationRecord {
        self.record.as_ref().expect("recovery record is present")
    }

    pub(crate) fn commit(mut self) -> (DurableConversationRecord, Arc<AtomicBool>) {
        (
            self.record.take().expect("recovery record is present"),
            self.cancellation.clone(),
        )
    }
}

impl Drop for RecoveredConversation<'_> {
    fn drop(&mut self) {
        if let Some(record) = &self.record {
            self.state
                .release_conversation_lease(&record.request_id, &self.cancellation, false);
        }
    }
}

struct WorkbenchTerminalHostAuthority {
    expires_at: Instant,
    desktop_publish_consumed: Arc<AtomicBool>,
}

#[derive(Clone)]
struct TrustedDesktopRouteScope {
    owner_id: String,
    principal_id: String,
    workspace_id: String,
    session_id: String,
    worker_generation: u64,
}

fn bind_native_host_scope(
    mut payload: Value,
    scope: &TrustedDesktopRouteScope,
    host_command_operator: bool,
    vision_observer: bool,
) -> Result<Value, &'static str> {
    let payload_object = payload
        .as_object_mut()
        .ok_or("beichen.conversation_request_invalid")?;
    payload_object.remove(VISIBLE_TEXT_OPT_IN);
    let supplied_principal = payload_object
        .remove("native_principal_id")
        .and_then(|value| value.as_str().map(str::to_owned));
    if payload_object.get("actor_id").and_then(Value::as_str) != Some(&scope.owner_id)
        || supplied_principal.as_deref() != Some(&scope.principal_id)
        || !valid_native_principal_id(&scope.principal_id)
        || payload_object.get("workspace_id").and_then(Value::as_str) != Some(&scope.workspace_id)
        || payload_object.get("session_id").and_then(Value::as_str) != Some(&scope.session_id)
        || scope.worker_generation == 0
        || (host_command_operator && vision_observer)
    {
        return Err("beichen.conversation_request_invalid");
    }
    let mut trusted = json!({
        "owner_id": scope.owner_id,
        "principal_id": scope.principal_id,
        "workspace_id": scope.workspace_id,
        "desktop_session_id": scope.session_id,
        "desktop_worker_generation": scope.worker_generation,
    });
    if host_command_operator {
        trusted["host_command_operator"] = Value::Bool(true);
    }
    if vision_observer {
        trusted["vision_observer"] = Value::Bool(true);
    }
    payload_object.insert("beichen_trusted_host_scope".to_owned(), trusted);
    Ok(payload)
}

#[derive(Clone)]
struct ConnectorIngressHostAuthority {
    event_id: String,
    run_id: Option<String>,
    trusted_context: TrustedCognitionContext,
    workspace_id: String,
    trusted_desktop_outbound_context: Option<TrustedCognitionContext>,
    internal_notice_owner_scope: Option<ConnectorIngressOwnerScope>,
    migration_scope: Option<crate::xingshi_migration_admission::MigrationHostScope>,
    trace_id: String,
    expires_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConnectorIngressOwnerScope {
    owner: DesiredBeichenOwner,
    worker_generation: u64,
}

fn connector_ingress_current_owner_scope(
    inner: &Mutex<BeichenDesktopInner>,
    owner: &DesiredBeichenOwner,
    worker_generation: u64,
) -> Result<Option<ConnectorIngressOwnerScope>, &'static str> {
    let inner = inner.lock().map_err(|_| "beichen.state_unavailable")?;
    Ok((inner.desired_owner.as_ref() == Some(owner)
        && owner.identity_epoch > 0
        && worker_generation > 0
        && inner.active.as_ref().is_some_and(|active| {
            DesktopBeichenState::active_matches_owner(active, owner)
                && active.worker_generation == worker_generation
                && !active.repair_mode
        }))
    .then(|| ConnectorIngressOwnerScope {
        owner: owner.clone(),
        worker_generation,
    }))
}

struct CachedBeichenLlmRoleStatus {
    person_id: String,
    pid: u32,
    status: BeichenLlmRoleStatus,
}

struct BeichenDesktopInner {
    active: Option<ActiveBeichen>,
    desired_owner: Option<DesiredBeichenOwner>,
    next_identity_epoch: u64,
    next_worker_generation: u64,
    lifecycle: DesktopBeichenLifecycle,
    incident: Option<BeichenIncidentSummary>,
    diagnostic_code: Option<String>,
    bootstrap_stage: Option<String>,
    bootstrap_component: Option<String>,
    bootstrap_progress_sequence: Option<u64>,
    last_worker_mode: DesktopBeichenWorkerMode,
    recovery_retry_count: u32,
    next_recovery_attempt_at: Option<Instant>,
    cleanup_retry_count: u32,
    next_cleanup_attempt_at: Option<Instant>,
}

#[derive(Clone)]
struct XingshiCognitionReaderBinding {
    authenticated_person_id: String,
    personal_workspace_id: String,
    database_workspace_id: String,
    reader: Arc<PostgresXingshiFormalStore>,
    governance: Option<Arc<PostgresGovernanceStore>>,
    offline_recovery_active: Arc<AtomicBool>,
    online_operations: Arc<XingshiOnlineOperationTracker>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DesktopBeichenProcessPresence {
    pub phase: ProcessPhase,
    pub health: ProcessHealth,
    pub conversation_active: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct DesktopBeichenRuntimeStatus {
    pub phase: String,
    pub person_id: Option<String>,
    pub identity_epoch: Option<u64>,
    pub worker_generation: Option<u64>,
    pub worker_mode: String,
    pub diagnostic_code: Option<String>,
    pub incident: Option<BeichenIncidentSummary>,
    pub bootstrap_stage: Option<String>,
    pub bootstrap_component: Option<String>,
    pub bootstrap_progress_sequence: Option<u64>,
    pub retryable: bool,
    pub recovery_directory: BeichenRecoveryDirectoryStatus,
    pub recovery_attempt: Option<BeichenRecoveryAttemptReceipt>,
}

pub(crate) struct DesktopBeichenRecoveryAttemptLease {
    recovery: BeichenRecoveryCoordinator,
    writer_lease: BeichenProfileWriterLease,
    receipt: BeichenRecoveryAttemptReceipt,
}

impl DesktopBeichenRecoveryAttemptLease {
    fn guard(&self) -> BeichenRecoveryAttemptGuard {
        BeichenRecoveryAttemptGuard {
            attempt_id: self.receipt.attempt_id.clone(),
            generation_ref: self.receipt.generation_ref.clone(),
            expected_revision: self.receipt.revision,
        }
    }

    pub(crate) fn record_owner_receipt_and_close(
        &mut self,
        owner_receipt: BeichenRecoveryOwnerReceiptRef,
    ) -> Result<(), &'static str> {
        self.receipt = self
            .recovery
            .record_recovery_owner_receipt(&self.writer_lease, &self.guard(), &owner_receipt)
            .map_err(|error| error.code())?;
        self.receipt = self
            .recovery
            .close_recovery_attempt(&self.writer_lease, &self.guard())
            .map_err(|error| error.code())?;
        Ok(())
    }

    pub(crate) fn wait_for_beichen(&mut self) -> Result<(), &'static str> {
        self.receipt = self
            .recovery
            .upgrade_recovery_attempt_to_beichen(&self.writer_lease, &self.guard())
            .map_err(|error| error.code())?;
        Ok(())
    }

    pub(crate) fn wait_for_human(&mut self) -> Result<(), &'static str> {
        self.receipt = self
            .recovery
            .require_manual_recovery(&self.writer_lease, &self.guard())
            .map_err(|error| error.code())?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn receipt(&self) -> &BeichenRecoveryAttemptReceipt {
        &self.receipt
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct GovernanceContentApplyResult {
    pub proposal_id: String,
    pub executor_kind: String,
    pub applied: bool,
    pub owner_receipt_sha256: String,
    #[serde(default)]
    pub failure_code: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GovernanceContentFreezeRequest {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_mode_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_mode_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_mode_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basic_persona: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GovernanceContentFreezeResult {
    pub candidate_ref: String,
    pub candidate_sha256: String,
    pub candidate_byte_length: u64,
    pub base_revision: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GovernanceContentReadRequest {
    pub candidate_ref: String,
    pub candidate_sha256: String,
    pub candidate_byte_length: u64,
}

pub(crate) struct DesktopToolServices {
    pub app: Arc<Mutex<Option<tauri::AppHandle>>>,
    pub resource_service: yichen_resource::ResourceToolService,
    pub component_instances: yichen_components::ComponentInstanceManager,
    pub instance_runtime: InstanceRuntime,
    pub component_content: ComponentContentService,
    pub component_commands: ComponentInstanceCommandService,
    pub patch_publisher: ComponentPatchPublisher,
    pub command_publisher: ComponentCommandPublisher,
}

type FormalMemoryReadSync =
    Arc<dyn Fn(&str, &str, &TraceContext) -> Result<(), String> + Send + Sync>;

fn formal_memory_read_starts(operation: &str, payload: &Value) -> bool {
    operation == XINGSHI_BUSINESS_QUERY_OPERATION
        && matches!(
            payload.get("dataset").and_then(Value::as_str),
            Some("formal_memory_context" | "formal_memory" | "formal_memory_dialogue")
        )
        && payload.get("cursor").is_none_or(Value::is_null)
        && payload.get("offset").and_then(Value::as_u64).unwrap_or(0) == 0
}

fn synchronize_formal_memory_read(
    synchronize: &Mutex<Option<FormalMemoryReadSync>>,
    person_id: &str,
    parent_request_id: &str,
    trace: &TraceContext,
    operation: &str,
    payload: &Value,
) -> Result<(), String> {
    if formal_memory_read_starts(operation, payload) {
        let synchronize = synchronize
            .lock()
            .map_err(|_| "beichen.state_unavailable".to_owned())?
            .clone();
        if let Some(synchronize) = synchronize {
            synchronize(person_id, parent_request_id, trace)?;
        }
    }
    Ok(())
}

pub struct DesktopBeichenState {
    data_root: DataRootLayout,
    runtime_override: Option<PathBuf>,
    dependency_snapshot: Option<String>,
    startup_dependency_capture: Option<crate::dependencies::StartupDependencyCapture>,
    channel_state: OnceLock<Arc<crate::channel_state::ChannelStateCoordinator>>,
    channel_worker_observer: Mutex<Option<yichen_managed_sidecar::ManagedSidecarRuntimeSubscription>>,
    sequence_worker: Mutex<Option<(crate::channel_state::ChannelOwner, yichen_managed_sidecar::ManagedSidecarSequencePort)>>,
    furnace_worker: Mutex<Option<(crate::channel_state::ChannelOwner, String, yichen_managed_sidecar::ManagedSidecarFurnacePort)>>,
    sequence_host: OnceLock<tauri::AppHandle>,
    inner: Arc<Mutex<BeichenDesktopInner>>,
    activation_lock: Mutex<()>,
    profile_transition: RwLock<()>,
    frontend_cache: Mutex<Option<CachedBeichenFrontend>>,
    llm_role_status_cache: Mutex<Option<CachedBeichenLlmRoleStatus>>,
    cancellations: Mutex<HashMap<String, BeichenCancellationLease>>,
    conversation_admission: BeichenConversationAdmission,
    native_session_admission: Mutex<()>,
    conversation_terminal_publication: Mutex<()>,
    native_conversation_reset_sink: Mutex<Option<NativeConversationResetSink>>,
    reset_terminal_cancellations: Mutex<Vec<Weak<AtomicBool>>>,
    observation_business_waiters: AtomicU64,
    tool_gateway: Arc<Mutex<DesktopToolGateway>>,
    ai_avatar_control: AiAvatarControlState,
    vision_control: DesktopVisionControlState,
    personal_tool_permissions: Arc<Mutex<BTreeSet<String>>>,
    personal_visible_provider_modules: Arc<Mutex<HashMap<String, BTreeSet<String>>>>,
    workbench_tools: Mutex<Option<WorkbenchToolService>>,
    workbench_inbox_next_check: Mutex<Instant>,
    workbench_delivery_diagnostics:
        crate::beichen_workbench_delivery_diagnostics::WorkbenchDeliveryDiagnostics,
    desktop_outbound_sink: Arc<Mutex<Option<DesktopOutboundSink>>>,
    activity_cache: Arc<Mutex<crate::beichen_activity::ActivityCache>>,
    activity_sink: Arc<Mutex<Option<Arc<dyn Fn() -> Result<(), &'static str> + Send + Sync>>>>,
    live_body_sink: Arc<
        Mutex<
            Option<
                Arc<
                    dyn Fn(
                            yichen_contracts::BeichenConversationLiveBodyEvent,
                        ) -> Result<(), &'static str>
                        + Send
                        + Sync,
                >,
            >,
        >,
    >,
    capability_registry_prompt: Arc<Mutex<Option<CapabilityRegistryPromptProjection>>>,
    xingshi_cognition_reader: Arc<Mutex<Option<XingshiCognitionReaderBinding>>>,
    formal_memory_read_sync: Arc<Mutex<Option<FormalMemoryReadSync>>>,
    xingshi_formal_gateway: Arc<Mutex<Option<Arc<dyn XingshiFormalHostGateway>>>>,
    xingshi_migration_gateway: Arc<Mutex<Option<Arc<dyn XingshiMigrationHostGateway>>>>,
    shutting_down: AtomicBool,
    sidecar_pid: AtomicU64,
    llm_request_sequence: Arc<AtomicU64>,
    workbench_delivery_store_path: PathBuf,
    workbench_terminal_host_authorities: Mutex<HashMap<String, WorkbenchTerminalHostAuthority>>,
    xingshi_formal_host_authorities: Mutex<HashMap<String, String>>,
    resource_knowledge_host_authorities: Mutex<HashMap<String, Arc<resource_knowledge::KnowledgeHostAuthority>>>,
    connector_ingress_host_authorities: Arc<Mutex<HashMap<String, ConnectorIngressHostAuthority>>>,
    current_desktop_outbound_scope: Arc<Mutex<Option<TrustedDesktopRouteScope>>>,
    cognition_chain_diagnostics: Arc<CognitionChainDiagnostics>,
}

type NativeConversationResetSink =
    Arc<dyn Fn(&DurableConversationRecord) -> Result<(), &'static str> + Send + Sync>;

#[derive(Debug, PartialEq, Eq)]
enum PassiveOwnerObservationError {
    Busy(&'static str),
    Failed(&'static str),
}

struct BeichenBusinessIntent<'a>(&'a AtomicU64);

impl<'a> BeichenBusinessIntent<'a> {
    fn new(waiters: &'a AtomicU64) -> Self {
        waiters.fetch_add(1, Ordering::AcqRel);
        Self(waiters)
    }
}

impl Drop for BeichenBusinessIntent<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn decode_llm_role_status_observation(value: Value) -> Result<BeichenLlmRoleStatus, &'static str> {
    let invalid = "beichen.response_invalid";
    let status: BeichenLlmRoleStatus = serde_json::from_value(value).map_err(|_| invalid)?;
    let valid_time = |value: &str| chrono::DateTime::parse_from_rfc3339(value).is_ok();
    let valid_optional_time = |value: &Option<String>| value.as_deref().is_none_or(&valid_time);
    let role_names = [
        "primary_chat",
        "vision",
        "tts",
        "stt",
        "embedding",
        "rerank",
    ];
    let operations = [
        "chat",
        "image_understanding",
        "text_to_speech",
        "speech_to_text",
        "embedding",
        "rerank",
    ];
    let availability = [
        "unconfigured",
        "disabled",
        "unavailable",
        "credential_missing",
        "channel_disabled",
        "ready",
    ];
    // These values are emitted by ModelRoleStatus.snapshot/LLMCoreRuntime.health_snapshot.
    if status.schema_version != "1.0"
        || !valid_time(&status.captured_at)
        || !matches!(
            status.runtime.status.as_str(),
            "healthy" | "degraded" | "stopped" | "unavailable"
        )
        || !matches!(status.activity.state.as_str(), "idle" | "running")
        || status
            .activity
            .role
            .as_deref()
            .is_some_and(|role| !role_names.contains(&role))
        || status
            .activity
            .operation
            .as_deref()
            .is_some_and(|operation| !operations.contains(&operation))
        || !valid_optional_time(&status.activity.started_at)
        || [
            &status.roles.primary_chat,
            &status.roles.vision,
            &status.roles.tts,
            &status.roles.stt,
            &status.roles.embedding,
            &status.roles.rerank,
        ]
        .iter()
        .any(|role| {
            !availability.contains(&role.availability.as_str())
                || !valid_optional_time(&role.last_invoked_at)
                || !valid_optional_time(&role.last_succeeded_at)
                || !valid_optional_time(&role.last_failed_at)
        })
    {
        return Err(invalid);
    }
    Ok(status)
}

pub trait XingshiNodeRuntimePort {
    fn execute_xingshi_node(
        &self,
        trace: &TraceContext,
        request: &XingshiNodeExecutionRequest,
    ) -> Result<XingshiNodeExecutionResult, Box<ErrorEnvelope>>;
}

pub(crate) trait XingshiFormalHostGateway: Send + Sync {
    fn local_scope_epoch(&self, _actor_id: &str, _workspace_id: &str) -> Result<String, &'static str> {
        Err("xingshi.repair.gateway_unavailable")
    }

    fn backup_reference(&self, _actor_id: &str, _workspace_id: &str, _payload: Value) -> Result<Value, &'static str> {
        Err("xingshi.backup.gateway_unavailable")
    }

    fn repair_owner(&self, _actor_id: &str, _workspace_id: &str, _payload: Value) -> Result<Value, &'static str> {
        Err("xingshi.repair.gateway_unavailable")
    }

    fn repair_host_request(&self, _binding: &NativeRepairHostBinding, _request: &yichen_contracts::SidecarHostRequest) -> Result<Value, &'static str> {
        Err("xingshi.repair.gateway_unavailable")
    }
    fn recovery_workspace_scope(&self, _actor_id: &str) -> Result<String, &'static str> {
        Err("beichen.connector_ingress_authority_scope_unavailable")
    }

    fn run_once(
        &self,
        invocation_id: &str,
        actor_id: &str,
        workspace_id: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str>;

    fn record_organizer_activity(
        &self,
        _invocation_id: &str,
        _actor_id: &str,
        _workspace_id: &str,
        _payload: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        Err("xingshi.organizer_activity_gateway_unavailable")
    }

    fn restore_backup_row(
        &self,
        _actor_id: &str,
        _workspace_id: &str,
        _payload: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        Err("xingshi.formal.row_restore_unavailable")
    }

    fn probe_basic_store(
        &self,
        _invocation_id: &str,
        _actor_id: &str,
        _workspace_id: &str,
        _payload: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        Err("xingshi.formal.basic_store.probe_unavailable")
    }

    fn recover_basic_store(
        &self,
        _invocation_id: &str,
        _actor_id: &str,
        _workspace_id: &str,
        _payload: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        Err("xingshi.formal.basic_store.recover_unavailable")
    }

    fn prepare_task_bound_cognition(
        &self,
        _invocation_id: &str,
        _actor_id: &str,
        _workspace_id: &str,
        _payload: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        Err("xingshi.formal.task_bound_cognition_unavailable")
    }
}

/// Constructed only by the current Desktop conversation owner. It is never
/// deserialized from a model, backup, channel role, or sidecar request.
pub(crate) struct NativeRepairHostBinding {
    pub(crate) owner_id: String,
    pub(crate) workspace_id: String,
    pub(crate) native_epoch: String,
    pub(crate) identity_epoch: u64,
    pub(crate) worker_generation: u64,
    pub(crate) incident_id: String,
    pub(crate) session_id: String,
    pub(crate) operation_id: String,
}

#[derive(Clone, Debug)]
struct TrustedFormalTaskHostContext {
    formal_run_id: String,
    formal_step_id: String,
    source_manifest_sha256: String,
    task_kind: String,
}

impl TrustedFormalTaskHostContext {
    fn from_submit(request: &SidecarFormalSubmitRequest) -> Self {
        Self {
            formal_run_id: request.run_id.clone(),
            formal_step_id: request.step_id.clone(),
            source_manifest_sha256: request.source_manifest_sha256.clone(),
            task_kind: request.task_kind.clone(),
        }
    }

    fn validate_cognition_prepare(&self, payload: &Value) -> Result<(), &'static str> {
        let object = payload
            .as_object()
            .ok_or("xingshi.formal.task_bound_cognition_invalid_request")?;
        if self.task_kind != "daily_cognition_and_temporary_knowledge"
            || self.formal_step_id != "03-daily-cognition-and-temporary-knowledge"
            || object.get("schema_version").and_then(Value::as_u64) != Some(1)
            || object.get("formal_run_id").and_then(Value::as_str)
                != Some(self.formal_run_id.as_str())
            || object.get("formal_step_id").and_then(Value::as_str)
                != Some(self.formal_step_id.as_str())
            || object.get("source_manifest_sha256").and_then(Value::as_str)
                != Some(self.source_manifest_sha256.as_str())
        {
            return Err("xingshi.formal.task_bound_cognition_scope_mismatch");
        }
        Ok(())
    }
}

impl DesktopBeichenState {
    pub(crate) fn validate_repair_host_binding(&self, binding: &NativeRepairHostBinding) -> Result<(), &'static str> {
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        if inner.lifecycle != DesktopBeichenLifecycle::RepairReady
            || !inner.desired_owner.as_ref().is_some_and(|owner| owner.person_id == binding.owner_id && owner.identity_epoch == binding.identity_epoch)
            || !inner.active.as_ref().is_some_and(|active| active.repair_mode && active.person_id == binding.owner_id
                && active.identity_epoch == binding.identity_epoch && active.worker_generation == binding.worker_generation)
            || !inner.incident.as_ref().is_some_and(|incident| incident.person_id == binding.owner_id && incident.incident_id == binding.incident_id)
            || binding.session_id.is_empty() || binding.operation_id.is_empty()
        { return Err("xingshi.repair.scope_changed"); }
        Ok(())
    }

    pub(crate) fn local_repair_mode(&self, owner_id: &str) -> Result<bool, &'static str> {
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        Ok(inner.lifecycle == DesktopBeichenLifecycle::RepairReady && inner.active.as_ref().is_some_and(|active| active.repair_mode && active.person_id == owner_id))
    }

    pub fn new(data_root: DataRootLayout) -> Self {
        let runtime_override = std::env::var_os("YICHEN_BEICHEN_RUNTIME_ROOT").map(PathBuf::from);
        Self::with_runtime_override(data_root, runtime_override)
    }

    pub fn data_root(&self) -> &DataRootLayout {
        &self.data_root
    }

    pub(crate) fn with_dependency_snapshot(mut self, snapshot: Option<String>) -> Self {
        self.dependency_snapshot = snapshot;
        self.startup_dependency_capture = None;
        self
    }

    pub(crate) fn with_startup_dependency_capture(mut self, capture: crate::dependencies::StartupDependencyCapture) -> Self {
        self.startup_dependency_capture = Some(capture);
        self
    }

    fn dependency_snapshot_for_backend(&self) -> Option<String> {
        self.startup_dependency_capture.as_ref().map_or_else(
            || self.dependency_snapshot.clone(), |capture| capture.for_backend())
    }

    pub(crate) fn attach_channel_state(
        &self,
        coordinator: Arc<crate::channel_state::ChannelStateCoordinator>,
    ) -> Result<(), &'static str> {
        self.channel_state.set(coordinator).map_err(|_| "channels.host_state_unavailable")
    }

    fn fence_channel_worker(&self, owner: &crate::channel_state::ChannelOwner, recovering: bool, timeout: Duration) -> Result<(), &'static str> {
        if let Ok(mut slot) = self.sequence_worker.lock()
            && slot.as_ref().is_some_and(|(bound, _)| bound == owner)
            && let Some((_, port)) = slot.take()
        {
            port.revoke();
        }
        if let Ok(mut slot) = self.furnace_worker.lock()
            && slot.as_ref().is_some_and(|(bound, _, _)| bound == owner)
            && let Some((_, _, port)) = slot.take()
        {
            port.revoke();
        }
        self.channel_state.get().map_or(Ok(()), |state| state.fence_current(owner, recovering, timeout))
    }

    fn revoke_sequence_worker(&self) {
        if let Ok(mut slot) = self.sequence_worker.lock()
            && let Some((_, port)) = slot.take()
        {
            port.revoke();
        }
        if let Ok(mut slot) = self.furnace_worker.lock()
            && let Some((_, _, port)) = slot.take()
        {
            port.revoke();
        }
    }

    pub(crate) fn workbench_furnace_port(&self, person_id: &str, native_epoch: &str)
        -> Option<(crate::channel_state::ChannelOwner, yichen_managed_sidecar::ManagedSidecarFurnacePort)> {
        if self.shutting_down.load(Ordering::Acquire) {
            return None;
        }
        let slot = self.furnace_worker.lock().ok()?;
        slot.as_ref().filter(|(owner, epoch, port)| {
            owner.person_id == person_id && epoch == native_epoch && port.is_current()
        }).map(|(owner, _, port)| (owner.clone(), port.clone()))
    }

    pub(crate) fn workbench_sequence_port(
        &self, person_id: &str,
    ) -> Option<yichen_managed_sidecar::ManagedSidecarSequencePort> {
        self.resolve_workbench_sequence_port(person_id, true).ok()
    }

    pub(crate) fn workbench_catalog_sequence_port(
        &self, person_id: &str,
    ) -> Result<yichen_managed_sidecar::ManagedSidecarSequencePort, yichen_managed_sidecar::ManagedSidecarSequenceError> {
        self.resolve_workbench_sequence_port(person_id, false)
    }

    fn resolve_workbench_sequence_port(
        &self, person_id: &str, wait_for_slot: bool,
    ) -> Result<yichen_managed_sidecar::ManagedSidecarSequencePort, yichen_managed_sidecar::ManagedSidecarSequenceError> {
        use yichen_managed_sidecar::ManagedSidecarSequenceError as Error;
        let inner = self.inner.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => Error::Busy,
            TryLockError::Poisoned(_) => Error::Unavailable,
        })?;
        let desired = inner.desired_owner.as_ref().ok_or(Error::Unavailable)?;
        if self.shutting_down.load(Ordering::Acquire)
            || !matches!(inner.lifecycle, DesktopBeichenLifecycle::LoadingNormal | DesktopBeichenLifecycle::NormalReady)
            || desired.person_id != person_id
        {
            return Err(Error::Unavailable);
        }
        let slot = if wait_for_slot {
            self.sequence_worker.lock().map_err(|_| Error::Unavailable)?
        } else {
            self.sequence_worker.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => Error::Busy,
                TryLockError::Poisoned(_) => Error::Unavailable,
            })?
        };
        slot.as_ref().filter(|(bound, port)| bound.person_id == person_id
            && bound.identity_epoch == desired.identity_epoch
            && match inner.active.as_ref() {
                Some(active) => !active.repair_mode && bound.worker_generation == active.worker_generation
                    && Self::active_matches_owner(active, desired),
                None => inner.lifecycle == DesktopBeichenLifecycle::LoadingNormal
                    && bound.worker_generation == inner.next_worker_generation.saturating_sub(1),
            } && port.is_current())
            .map(|(_, port)| port.clone()).ok_or(Error::Unavailable)
    }

    pub(crate) fn check_workbench_task_skill_scope(
        &self, scope: &crate::beichen_workbench_delivery::BeichenTaskSkillScope, settlement_only: bool,
    ) -> bool {
        crate::beichen_workbench_delivery::DeliveryStore::check_prepared_skill_scope(
            &self.workbench_delivery_store_path, scope, settlement_only,
        )
    }

    pub(crate) fn attach_sequence_host(&self, app: tauri::AppHandle) -> Result<(), &'static str> {
        self.sequence_host.set(app).map_err(|_| "beichen.sequence.host_unavailable")
    }

    /// Authorize the signed-in human at the native control panel, never a remote
    /// conversation participant, the workspace owner by name, or Beichen itself.
    pub(crate) fn computer_use_native_core_authority(
        &self, scope: &crate::auth::AuthenticatedInterconnectScope,
    ) -> Result<u64, &'static str> {
        const DENIED: &str = "computer_use.native_core_approval_required";
        let (store, governance, workspace, _operation) = governance_reader_binding(
            &self.xingshi_cognition_reader, &scope.native.owner_person_id,
            Some(&scope.native.personal_workspace_id),
        )?;
        let lookup = RuntimeIdentityResolveRequest {
            workspace_id: workspace.clone(),
            ingress_domain: yichen_xingshi_runtime::YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
            stable_endpoint: yichen_xingshi_runtime::BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
            channel_account_id: scope.native.native_principal_id.clone(),
        };
        let person = store.resolve_runtime_identity(&lookup).map_err(map_governance_storage_error)?
            .ok_or(DENIED)?.person_id;
        let record = governance.get_external_core_admin(&person).map_err(map_governance_storage_error)?
            .ok_or(DENIED)?;
        if record.status != ExternalCoreAdminStatus::Active
            || record.credential_state != yichen_xingshi_runtime::GovernanceCredentialState::Ready {
            return Err(DENIED);
        }
        let mut revision = None;
        for permission in [HardPermission::RestrictedDataAccess, HardPermission::WorkspaceWrite, HardPermission::AutomationManage] {
            let decision = governance.authorize_person_effect(&workspace, &person, permission)
                .map_err(map_governance_storage_error)?;
            if !decision.allowed || decision.group_id != yichen_xingshi_runtime::CORE_ADMIN_GROUP_ID
                || revision.is_some_and(|previous| previous != decision.governance_revision) {
                return Err(DENIED);
            }
            revision = Some(decision.governance_revision);
        }
        revision.ok_or(DENIED)
    }

    /// A genuine Beichen Core grant is distinct from both human Core authority
    /// and the general tool auto-approval preference.
    #[cfg(windows)]
    pub(crate) fn computer_use_beichen_core_authority(
        &self, scope: &crate::auth::AuthenticatedInterconnectScope,
    ) -> Result<Option<u64>, &'static str> {
        let (_, governance, _, _operation) = governance_reader_binding(
            &self.xingshi_cognition_reader, &scope.native.owner_person_id,
            Some(&scope.native.personal_workspace_id),
        )?;
        let mut revision = None;
        let mut allowed = true;
        for permission in [HardPermission::RestrictedDataAccess, HardPermission::WorkspaceWrite, HardPermission::AutomationManage] {
            let decision = governance.authorize_beichen_effect(permission).map_err(map_governance_storage_error)?;
            if decision.group_id != yichen_xingshi_runtime::CORE_ADMIN_GROUP_ID
                || revision.is_some_and(|current| current != decision.governance_revision) {
                return Err("computer_use.authorization_changed");
            }
            revision = Some(decision.governance_revision);
            allowed &= decision.allowed;
        }
        let delegated = governance.tool_auto_approve().map_err(map_governance_storage_error)?;
        Ok(revision.filter(|_| allowed && delegated))
    }

    #[cfg(windows)]
    pub(crate) fn computer_use_beichen_capture_authority(
        &self, scope: &crate::auth::AuthenticatedInterconnectScope,
    ) -> Result<Option<u64>, &'static str> {
        let (_, governance, _, _operation) = governance_reader_binding(
            &self.xingshi_cognition_reader, &scope.native.owner_person_id,
            Some(&scope.native.personal_workspace_id),
        )?;
        let decision = governance.authorize_beichen_effect(HardPermission::RestrictedDataAccess)
            .map_err(map_governance_storage_error)?;
        let delegated = governance.tool_auto_approve().map_err(map_governance_storage_error)?;
        Ok((delegated && decision.allowed && decision.group_id == yichen_xingshi_runtime::CORE_ADMIN_GROUP_ID)
            .then_some(decision.governance_revision))
    }

    pub(crate) fn sequence_repository_request(&self, scope: &crate::auth::AuthenticatedInterconnectScope,
        payload: Value) -> Result<Value, &'static str> {
        self.native_sequence_owner_request(scope, payload, "host.beichen.sequence.repository_delivery", "native-sequence-archive-",
            "mod_store.sequence_owner_unavailable", "mod_store.sequence_owner_unconfirmed", None)
    }

    pub(crate) fn project_navigation_request(&self, identity: &crate::auth::DesktopIdentityState, scope: &crate::auth::AuthenticatedInterconnectScope,
        mut payload: Value) -> Result<Value, &'static str> {
        let action = payload["action"].as_str();
        let write = matches!(action, Some("register" | "withdraw" | "bound_register" | "bound_withdraw"));
        if action.is_some_and(|action| action.starts_with("bound_")) {
            payload["subject_id"] = json!(scope.native.native_principal_id);
        }
        self.native_sequence_owner_request(scope, payload, BEICHEN_PROJECT_NAVIGATION_OPERATION, "private-project-navigation-",
            "conversation.framework.project_plugin_skill_unavailable", "conversation.framework.project_plugin_skill_unavailable", write.then_some(identity))
    }

    fn native_sequence_owner_request(&self, scope: &crate::auth::AuthenticatedInterconnectScope,
        mut payload: Value, operation: &'static str, prefix: &'static str, unavailable: &'static str,
        unconfirmed: &'static str, commit_identity: Option<&crate::auth::DesktopIdentityState>) -> Result<Value, &'static str> {
        // Project Skill stage/receipt calls can wait briefly on the blocking
        // worker; repository transfers retain their nonblocking admission.
        let lock_deadline = || (operation == BEICHEN_PROJECT_NAVIGATION_OPERATION)
            .then(|| Instant::now() + BEICHEN_PROJECT_NAVIGATION_LOCK_WAIT_BUDGET);
        let lock_inner = |deadline| match deadline {
            Some(deadline) => lock_beichen_mutex_until(&self.inner, deadline, unavailable).map_err(|_| unavailable),
            None => self.inner.try_lock().map_err(|_| unavailable),
        };
        let prepare_deadline = lock_deadline();
        let (owner, desktop_generation, manager) = {
            let inner = lock_inner(prepare_deadline)?;
            let owner = inner.desired_owner.as_ref().filter(|owner| owner.person_id == scope.native.owner_person_id)
                .ok_or(unavailable)?;
            let active = inner.active.as_ref().filter(|active| inner.lifecycle == DesktopBeichenLifecycle::NormalReady
                && !active.repair_mode && Self::active_matches_owner(active, owner)).ok_or(unavailable)?;
            (owner.clone(), active.worker_generation, Arc::clone(&active.manager))
        };
        let mut guard = match prepare_deadline {
            Some(deadline) => lock_beichen_manager_until(&manager, deadline, unavailable).map_err(|_| unavailable),
            None => manager.try_lock().map_err(|_| unavailable),
        }?;
        let still_current = |deadline| {
            lock_inner(deadline).is_ok_and(|inner| inner.lifecycle == DesktopBeichenLifecycle::NormalReady
                && inner.desired_owner.as_ref() == Some(&owner)
                && inner.active.as_ref().is_some_and(|active| active.worker_generation == desktop_generation
                    && !active.repair_mode && Arc::ptr_eq(&active.manager, &manager)))
        };
        if !still_current(prepare_deadline) || guard.readiness() != BeichenReadiness::RuntimeReady { return Err(unavailable); }
        let object = payload.as_object_mut().ok_or("mod_store.owned_archive_invalid")?;
        object.insert("owner_person_id".to_owned(), json!(scope.native.owner_person_id));
        object.insert("workspace_id".to_owned(), json!(scope.native.personal_workspace_id));
        object.insert("identity_epoch".to_owned(), json!(scope.epoch));
        // The owner validates its own bootstrap generation, not the desktop publication counter.
        object.insert("worker_generation".to_owned(), json!(guard.worker_generation()));
        let id = format!("{prefix}{}", crate::ipc::random_hex(16)?);
        let trace = crate::ipc::fresh_trace()?;
        let result = if let Some(identity) = commit_identity {
            // No activation, model or reverse host call here. The attached owner
            // rejects late commit admission even if this IPC's reply is lost.
            let deadline = unix_ms().checked_add(3000).ok_or(unavailable)?;
            object.insert("commit_deadline_unix_ms".to_owned(), json!(deadline));
            let _epoch = identity.enter_interconnect_commit(scope)?;
            guard.execute_request_with_timeout(id, operation.to_owned(), trace, payload, Duration::from_secs(4),
                &AtomicBool::new(false), |_| {})
        } else {
            guard.execute_request(id, operation.to_owned(), trace, payload, &AtomicBool::new(false), |_| {})
        };
        drop(guard);
        if !still_current(lock_deadline()) { return Err(unavailable); }
        result.map_err(|_| unconfirmed)
    }

    fn with_runtime_override(data_root: DataRootLayout, runtime_override: Option<PathBuf>) -> Self {
        let workbench_delivery_store_path = data_root
            .data_root()
            .join("runtime_state")
            .join("beichen_hub")
            .join("workbench_deliveries.sqlite3");
        let conversation_ledger = data_root
            .data_root()
            .join("runtime_state")
            .join("beichen_hub")
            .join(BEICHEN_CONVERSATION_LEDGER_FILE);
        let inner = Arc::new(Mutex::new(BeichenDesktopInner {
            active: None,
            desired_owner: None,
            next_identity_epoch: 1,
            next_worker_generation: 1,
            lifecycle: DesktopBeichenLifecycle::Inactive,
            incident: None,
            diagnostic_code: None,
            bootstrap_stage: None,
            bootstrap_component: None,
            bootstrap_progress_sequence: None,
            last_worker_mode: DesktopBeichenWorkerMode::Normal,
            recovery_retry_count: 0,
            next_recovery_attempt_at: None,
            cleanup_retry_count: 0,
            next_cleanup_attempt_at: None,
        }));
        let llm_request_sequence = Arc::new(AtomicU64::new(1));
        let ai_avatar_control = AiAvatarControlState::default();
        let vision_control = DesktopVisionControlState::default();
        Self {
            data_root,
            runtime_override,
            dependency_snapshot: None,
            startup_dependency_capture: None,
            channel_state: OnceLock::new(),
            channel_worker_observer: Mutex::new(None),
            sequence_worker: Mutex::new(None),
            furnace_worker: Mutex::new(None),
            sequence_host: OnceLock::new(),
            inner,
            activation_lock: Mutex::new(()),
            profile_transition: RwLock::new(()),
            frontend_cache: Mutex::new(None),
            llm_role_status_cache: Mutex::new(None),
            cancellations: Mutex::new(HashMap::new()),
            conversation_admission: BeichenConversationAdmission::new_persistent(
                BEICHEN_CONVERSATION_QUEUE_CAPACITY,
                conversation_ledger,
            ),
            native_session_admission: Mutex::new(()),
            conversation_terminal_publication: Mutex::new(()),
            native_conversation_reset_sink: Mutex::new(None),
            reset_terminal_cancellations: Mutex::new(Vec::new()),
            observation_business_waiters: AtomicU64::new(0),
            tool_gateway: Arc::new(Mutex::new(
                DesktopToolGateway::new(
                    BoundedToolAudit::default(),
                    SystemToolClock,
                    EmptyTaskQueryPort,
                )
                .with_avatar_control(ai_avatar_control.clone()),
            )),
            ai_avatar_control,
            vision_control,
            personal_tool_permissions: Arc::new(Mutex::new(BTreeSet::new())),
            personal_visible_provider_modules: Arc::new(Mutex::new(HashMap::new())),
            workbench_tools: Mutex::new(None),
            workbench_inbox_next_check: Mutex::new(Instant::now()),
            workbench_delivery_diagnostics:
                crate::beichen_workbench_delivery_diagnostics::WorkbenchDeliveryDiagnostics::default(
                ),
            desktop_outbound_sink: Arc::new(Mutex::new(None)),
            activity_cache: Arc::new(Mutex::new(crate::beichen_activity::ActivityCache::default())),
            activity_sink: Arc::new(Mutex::new(None)),
            live_body_sink: Arc::new(Mutex::new(None)),
            capability_registry_prompt: Arc::new(Mutex::new(None)),
            xingshi_cognition_reader: Arc::new(Mutex::new(None)),
            formal_memory_read_sync: Arc::new(Mutex::new(None)),
            xingshi_formal_gateway: Arc::new(Mutex::new(None)),
            xingshi_migration_gateway: Arc::new(Mutex::new(None)),
            shutting_down: AtomicBool::new(false),
            sidecar_pid: AtomicU64::new(0),
            llm_request_sequence,
            workbench_delivery_store_path,
            workbench_terminal_host_authorities: Mutex::new(HashMap::new()),
            xingshi_formal_host_authorities: Mutex::new(HashMap::new()),
            resource_knowledge_host_authorities: Mutex::new(HashMap::new()),
            connector_ingress_host_authorities: Arc::new(Mutex::new(HashMap::new())),
            current_desktop_outbound_scope: Arc::new(Mutex::new(None)),
            cognition_chain_diagnostics: Arc::new(CognitionChainDiagnostics::default()),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_runtime_root(data_root: DataRootLayout, runtime_root: PathBuf) -> Self {
        Self::with_runtime_override(data_root, Some(runtime_root))
    }

    pub(crate) fn ai_avatar_control(&self) -> AiAvatarControlState {
        self.ai_avatar_control.clone()
    }

    pub(crate) fn vision_control(&self) -> DesktopVisionControlState {
        self.vision_control.clone()
    }

    pub(crate) fn attach_formal_memory_read_sync(
        &self,
        synchronize: impl Fn(&str, &str, &TraceContext) -> Result<(), String> + Send + Sync + 'static,
    ) -> Result<(), &'static str> {
        *self
            .formal_memory_read_sync
            .lock()
            .map_err(|_| "beichen.state_unavailable")? = Some(Arc::new(synchronize));
        Ok(())
    }

    pub(crate) fn attach_native_conversation_reset_sink(
        &self,
        publish: impl Fn(&DurableConversationRecord) -> Result<(), &'static str>
        + Send
        + Sync
        + 'static,
    ) -> Result<(), &'static str> {
        *self
            .native_conversation_reset_sink
            .lock()
            .map_err(|_| "beichen.state_unavailable")? = Some(Arc::new(publish));
        Ok(())
    }

    #[cfg(test)]
    pub fn install_resource_tools(
        &self,
        service: yichen_resource::ResourceToolService,
    ) -> Result<(), &'static str> {
        let mut gateway = self
            .tool_gateway
            .lock()
            .map_err(|_| "yichen.tool_gateway_unavailable")?;
        gateway
            .replace_packages(vec![yichen_resource::resource_tool_package()])
            .map_err(|_| "yichen.resource_tool_package_invalid")?;
        for (tool_id, handler) in resource_tool_handlers(service) {
            gateway
                .register_handler(tool_id, handler)
                .map_err(|_| "yichen.resource_tool_handler_invalid")?;
        }
        Ok(())
    }

    pub fn attach_workbench_tools(
        &self,
        service: WorkbenchToolService,
    ) -> Result<(), &'static str> {
        let mut current = self
            .workbench_tools
            .lock()
            .map_err(|_| "yichen.workbench_tool_state_unavailable")?;
        if current.is_some() {
            return Err("yichen.workbench_tool_runtime_already_attached");
        }
        service.set_delivery_store(self.workbench_delivery_path())?;
        if let Some(projection) = self
            .capability_registry_prompt
            .lock()
            .map_err(|_| "yichen.capability_registry_state_unavailable")?
            .clone()
        {
            service.set_registry_prompt(projection)?;
        }
        *current = Some(service);
        Ok(())
    }

    pub(crate) fn attach_activity_sink<F>(&self, sink: F) -> Result<(), &'static str>
    where
        F: Fn() -> Result<(), &'static str> + Send + Sync + 'static,
    {
        *self
            .activity_sink
            .lock()
            .map_err(|_| "beichen.state_unavailable")? = Some(Arc::new(sink));
        Ok(())
    }

    pub(crate) fn attach_live_body_sink<F>(&self, sink: F) -> Result<(), &'static str>
    where
        F: Fn(yichen_contracts::BeichenConversationLiveBodyEvent) -> Result<(), &'static str>
            + Send
            + Sync
            + 'static,
    {
        *self
            .live_body_sink
            .lock()
            .map_err(|_| "beichen.state_unavailable")? = Some(Arc::new(sink));
        Ok(())
    }

    pub(crate) fn conversation_live_ready(
        &self,
        trace: TraceContext,
        owner_id: &str,
        workspace_id: &str,
        request: &yichen_contracts::BeichenConversationLiveReadyRequest,
    ) -> Result<yichen_contracts::BeichenConversationLiveReady, &'static str> {
        if [&request.session_id, &request.subscription_id]
            .iter()
            .any(|value| {
                value.is_empty() || value.len() > 128 || value.chars().any(char::is_control)
            })
        {
            return Err("beichen.live_request_invalid");
        }
        let (stream_id, sequence) = self.live_barrier(trace, owner_id)?;
        Ok(yichen_contracts::BeichenConversationLiveReady {
            owner_id: owner_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            session_id: request.session_id.clone(),
            subscription_id: request.subscription_id.clone(),
            stream_id,
            sequence,
        })
    }

    fn live_barrier(
        &self,
        trace: TraceContext,
        owner_id: &str,
    ) -> Result<(String, u64), &'static str> {
        let _profile = self
            .profile_transition
            .try_read()
            .map_err(|_| "beichen.live_busy")?;
        let (owner, generation, manager) = {
            let inner = self.inner.try_lock().map_err(|_| "beichen.live_busy")?;
            let owner = inner.desired_owner.as_ref().ok_or("beichen.not_ready")?;
            let active = inner.active.as_ref().ok_or("beichen.not_ready")?;
            if owner.person_id != owner_id
                || !Self::active_matches_owner(active, owner)
                || active.repair_mode
            {
                return Err("beichen.identity_owner_mismatch");
            }
            (
                owner.clone(),
                active.worker_generation,
                active.manager.clone(),
            )
        };
        let stream_id = self
            .activity_cache
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .stream_for(owner_id)
            .ok_or("beichen.not_ready")?;
        let value = manager
            .try_lock()
            .map_err(|_| "beichen.live_busy")?
            .execute_request(
                format!("live-ready-{}", trace.span_id),
                "conversation.live_barrier".to_owned(),
                trace,
                json!({}),
                &AtomicBool::new(false),
                |_| {},
            )
            .map_err(|error| map_error(&error))?;
        self.ensure_owner_is_current(&owner)?;
        let inner = self.inner.try_lock().map_err(|_| "beichen.live_busy")?;
        if !inner.active.as_ref().is_some_and(|active| {
            active.worker_generation == generation && Arc::ptr_eq(&active.manager, &manager)
        }) {
            return Err("beichen.live_scope_changed");
        }
        let sequence = value
            .get("sequence")
            .and_then(Value::as_u64)
            .ok_or("beichen.live_response_invalid")?;
        Ok((stream_id, sequence))
    }

    pub(crate) fn activity_snapshot(
        &self,
        owner_id: &str,
        workspace_id: &str,
    ) -> Result<Option<yichen_contracts::BeichenActivitySnapshot>, &'static str> {
        self.activity_cache
            .lock()
            .map_err(|_| "beichen.state_unavailable")
            .map(|cache| cache.snapshot(owner_id, workspace_id))
    }

    pub(crate) fn attach_desktop_outbound_sink<F>(&self, sink: F) -> Result<(), &'static str>
    where
        F: Fn(&str, &str, &str, &str) -> Result<String, &'static str> + Send + Sync + 'static,
    {
        let mut current = self
            .desktop_outbound_sink
            .lock()
            .map_err(|_| "beichen.outbound.desktop_unavailable")?;
        if current.is_some() {
            return Err("beichen.outbound.desktop_already_attached");
        }
        *current = Some(Arc::new(sink));
        Ok(())
    }

    pub fn attach_xingshi_cognition_reader(
        &self,
        authenticated_person_id: String,
        personal_workspace_id: String,
        database_workspace_id: String,
        reader: Arc<PostgresXingshiFormalStore>,
        offline_recovery_active: Arc<AtomicBool>,
        online_operations: Arc<XingshiOnlineOperationTracker>,
    ) -> Result<(), &'static str> {
        *self
            .xingshi_cognition_reader
            .lock()
            .map_err(|_| "xingshi.cognition.read_state_unavailable")? =
            Some(XingshiCognitionReaderBinding {
                authenticated_person_id,
                personal_workspace_id,
                database_workspace_id,
                reader,
                governance: None,
                offline_recovery_active,
                online_operations,
            });
        Ok(())
    }

    pub fn attach_xingshi_governance_store(
        &self,
        governance: Arc<PostgresGovernanceStore>,
    ) -> Result<(), &'static str> {
        let mut binding = self
            .xingshi_cognition_reader
            .lock()
            .map_err(|_| "beichen.governance.unavailable")?;
        let binding = binding
            .as_mut()
            .ok_or("beichen.governance.xingshi_unavailable")?;
        binding.governance = Some(governance);
        Ok(())
    }

    pub fn detach_xingshi_cognition_reader(&self) {
        if let Ok(mut reader) = self.xingshi_cognition_reader.lock() {
            *reader = None;
        }
    }

    pub(crate) fn attach_xingshi_formal_gateway(
        &self,
        gateway: Arc<dyn XingshiFormalHostGateway>,
    ) -> Result<(), &'static str> {
        *self
            .xingshi_formal_gateway
            .lock()
            .map_err(|_| "xingshi.formal.gateway_unavailable")? = Some(gateway);
        Ok(())
    }

    pub(crate) fn detach_xingshi_formal_gateway(&self) {
        if let Ok(mut gateway) = self.xingshi_formal_gateway.lock() {
            *gateway = None;
        }
    }

    pub(crate) fn install_desktop_tools(
        &self,
        services: DesktopToolServices,
    ) -> Result<(), &'static str> {
        let DesktopToolServices {
            app,
            resource_service,
            component_instances,
            instance_runtime,
            component_content,
            component_commands,
            patch_publisher,
            command_publisher,
        } = services;
        let component_packages = yichen_components::component_tool_packages()
            .map_err(|_| "yichen.component_tool_package_invalid")?;
        let runtime_bindings = yichen_components::component_content_tool_runtime_bindings()
            .map_err(|_| "yichen.component_tool_binding_invalid")?;
        let mut personal_permissions = personal_component_permissions(&component_packages);
        personal_permissions.insert("filesystem.user_selected.read".to_owned());
        component_commands.install_publisher(command_publisher)?;
        let component_handlers = component_tool_handlers(
            &component_packages,
            &runtime_bindings,
            component_instances,
            instance_runtime,
            component_content,
            component_commands,
            patch_publisher,
        )?;
        let packages = desktop_base_tool_packages()?;
        let mut next_gateway = DesktopToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        )
        .with_avatar_control(self.ai_avatar_control.clone());
        next_gateway.meme_snapshot_app = Some(Arc::clone(&app));
        next_gateway
            .replace_packages(packages)
            .map_err(|_| "yichen.desktop_tool_packages_invalid")?;
        for (tool_id, handler) in resource_tool_handlers(resource_service) {
            next_gateway
                .register_handler(tool_id, handler)
                .map_err(|_| "yichen.resource_tool_handler_invalid")?;
        }
        for (tool_id, handler) in component_handlers {
            next_gateway
                .register_handler(tool_id, handler)
                .map_err(|_| "yichen.component_tool_handler_invalid")?;
        }
        if let Some(service) = self
            .workbench_tools
            .lock()
            .map_err(|_| "yichen.workbench_tool_state_unavailable")?
            .clone()
        {
            service.set_ai_avatar_control(Arc::clone(&app), self.ai_avatar_control.clone())?;
            for (tool_id, handler) in workbench_tool_handlers(service) {
                next_gateway
                    .register_handler(tool_id, handler)
                    .map_err(|_| "yichen.workbench_tool_handler_invalid")?;
            }
        }
        for (tool_id, handler) in agent_control_tool_handlers(
            self.data_root
                .directory(DataDirectory::System)
                .join("agent-bridge"),
        ) {
            next_gateway
                .register_handler(tool_id, handler)
                .map_err(|_| "yichen.agent_control_tool_handler_invalid")?;
        }
        for (tool_id, handler) in computer_use_tool_handlers() {
            next_gateway
                .register_handler(tool_id, handler)
                .map_err(|_| "yichen.computer_use_tool_handler_invalid")?;
        }
        for (tool_id, handler) in crate::ai_avatar_control::tool_handlers(
            Arc::clone(&app),
            self.ai_avatar_control.clone(),
        ) {
            next_gateway
                .register_handler(tool_id, handler)
                .map_err(|_| "ai_avatar.control.handler_invalid")?;
        }
        for (tool_id, handler) in crate::planning::tools::handlers(Arc::clone(&app)) {
            next_gateway
                .register_handler(tool_id, handler)
                .map_err(|_| "planning.tool_handler_invalid")?;
        }
        for (tool_id, handler) in browser_tool_handlers(app)? {
            next_gateway
                .register_handler(tool_id, handler)
                .map_err(|_| "yichen.browser_tool_handler_invalid")?;
        }
        for (tool_id, handler) in document_model::beichen_handlers() {
            next_gateway.register_handler(tool_id, handler)
                .map_err(|_| "yichen.browser_tool_handler_invalid")?;
        }
        let mut permissions = self
            .personal_tool_permissions
            .lock()
            .map_err(|_| "yichen.tool_permissions_unavailable")?;
        let mut gateway = self
            .tool_gateway
            .lock()
            .map_err(|_| "yichen.tool_gateway_unavailable")?;
        *gateway = next_gateway;
        *permissions = personal_permissions;
        Ok(())
    }

    pub fn personal_tool_visibility(
        &self,
        person_id: &str,
        workspace_id: Option<&str>,
    ) -> Result<YichenToolVisibilityContext, &'static str> {
        let granted_permissions = self
            .personal_tool_permissions
            .lock()
            .map_err(|_| "yichen.tool_permissions_unavailable")?
            .clone();
        let visible_provider_modules = self
            .personal_visible_provider_modules
            .lock()
            .map_err(|_| "yichen.tool_visibility_unavailable")?
            .get(person_id)
            .cloned();
        let mut visibility = personal_tool_visibility_with_permissions(
            person_id,
            workspace_id,
            granted_permissions,
            visible_provider_modules,
        );
        self.ai_avatar_control.apply_visibility(&mut visibility);
        Ok(visibility)
    }

    pub(crate) fn live_tool_catalog_diagnostics(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<Value, &'static str> {
        let _profile = match self.profile_transition.try_read() {
            Ok(profile) => profile,
            Err(_) => return Ok(unavailable_tool_catalog_diagnostics()),
        };
        let owner = match self.inner.try_lock() {
            Ok(inner) => inner.desired_owner.clone(),
            Err(TryLockError::WouldBlock) => return Ok(unavailable_tool_catalog_diagnostics()),
            Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
        }
        .ok_or("beichen.identity_not_bound")?;
        if owner.person_id != person_id {
            return Err("beichen.identity_changed");
        }
        let granted_permissions = match self.personal_tool_permissions.try_lock() {
            Ok(permissions) => permissions.clone(),
            Err(TryLockError::WouldBlock) => return Ok(unavailable_tool_catalog_diagnostics()),
            Err(TryLockError::Poisoned(_)) => return Err("yichen.tool_permissions_unavailable"),
        };
        let visible_provider_modules = match self.personal_visible_provider_modules.try_lock() {
            Ok(modules) => modules.get(person_id).cloned(),
            Err(TryLockError::WouldBlock) => return Ok(unavailable_tool_catalog_diagnostics()),
            Err(TryLockError::Poisoned(_)) => return Err("yichen.tool_visibility_unavailable"),
        };
        let mut visibility = personal_tool_visibility_with_permissions(
            person_id,
            Some(workspace_id),
            granted_permissions,
            visible_provider_modules,
        );
        self.ai_avatar_control.apply_visibility(&mut visibility);
        let visibility_mode = if visibility.visible_provider_modules.is_some() {
            "allowlist"
        } else {
            "all"
        };
        let visible_provider_module_count = visibility
            .visible_provider_modules
            .as_ref()
            .map_or(0, BTreeSet::len);
        let gateway = match self.tool_gateway.try_lock() {
            Ok(gateway) => gateway,
            Err(TryLockError::WouldBlock) => return Ok(unavailable_tool_catalog_diagnostics()),
            Err(TryLockError::Poisoned(_)) => return Err("yichen.tool_gateway_unavailable"),
        };
        let catalog = gateway
            .visible_catalog(&visibility)
            .map_err(|_| "yichen.tool_gateway_registry_rejected")?;
        Ok(json!({
            "availability": "available",
            "generation": catalog.catalog.generation,
            "catalog_hash": catalog.catalog.catalog_hash,
            "workspace_scope": visibility.workspace_scope,
            "identity_kind": visibility.identity_kind,
            "visibility_mode": visibility_mode,
            "visible_provider_module_count": visible_provider_module_count,
            "visible_package_count": catalog.packages.len(),
            "visible_tool_count": catalog.tools.len(),
            "error_code": null,
        }))
    }

    pub fn set_personal_visible_provider_modules(
        &self,
        person_id: &str,
        visible_provider_modules: Option<BTreeSet<String>>,
    ) -> Result<(), &'static str> {
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        let mut visibility = self
            .personal_visible_provider_modules
            .lock()
            .map_err(|_| "yichen.tool_visibility_unavailable")?;
        let revokes_computer_use = visible_provider_modules.as_ref()
            .is_some_and(|modules| !modules.contains(crate::beichen_computer_use::PROVIDER));
        match visible_provider_modules {
            Some(modules) => {
                visibility.insert(person_id.to_owned(), modules);
            }
            None => {
                visibility.remove(person_id);
            }
        }
        drop(visibility);
        if revokes_computer_use {
            self.vision_control.computer_use.invalidate("computer_use.provider_hidden");
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn computer_use_runtime_is_current(
        &self, person_id: &str, worker_generation: u64,
    ) -> Result<bool, &'static str> {
        let inner = self.inner.try_lock().map_err(|_| "beichen.state_unavailable")?;
        let normal = inner.lifecycle == DesktopBeichenLifecycle::NormalReady
            && inner.desired_owner.as_ref().zip(inner.active.as_ref()).is_some_and(|(owner, active)| {
                owner.person_id == person_id && active.person_id == person_id
                    && owner.identity_epoch == active.identity_epoch && !active.repair_mode
                    && active.worker_generation == worker_generation
            });
        drop(inner);
        if !normal { return Ok(false); }
        self.personal_visible_provider_modules.try_lock().map(|visibility| {
            visibility.get(person_id).is_none_or(|modules| modules.contains(crate::beichen_computer_use::PROVIDER))
        }).map_err(|_| "yichen.tool_visibility_unavailable")
    }

    pub fn bind_person(&self, person_id: &str) -> Result<u64, &'static str> {
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        // Identity changes must wait for every in-flight canonical-profile read.
        // The guard is dropped before activation acquires its longer write lease.
        let _profile_transition = self.acquire_profile_transition_until(
            Instant::now() + BEICHEN_DESKTOP_SHUTDOWN_BUDGET,
            "beichen.shutdown_timed_out",
        )?;
        let (identity_epoch, changed) = {
            let mut inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            if let Some(owner) = inner.desired_owner.as_ref()
                && owner.person_id == person_id
            {
                (owner.identity_epoch, false)
            } else {
                let identity_epoch = inner.next_identity_epoch;
                inner.next_identity_epoch = inner.next_identity_epoch.saturating_add(1).max(1);
                inner.desired_owner = Some(DesiredBeichenOwner {
                    person_id: person_id.to_owned(),
                    identity_epoch,
                });
                inner.lifecycle = DesktopBeichenLifecycle::IdentityTransition;
                inner.diagnostic_code = None;
                inner.bootstrap_stage = None;
                inner.bootstrap_component = None;
                inner.bootstrap_progress_sequence = None;
                inner.last_worker_mode = DesktopBeichenWorkerMode::Normal;
                inner.recovery_retry_count = 0;
                inner.next_recovery_attempt_at = None;
                inner.cleanup_retry_count = 0;
                inner.next_cleanup_attempt_at = None;
                (identity_epoch, true)
            }
        };
        if changed {
            self.revoke_sequence_worker();
            if let Some(state) = self.channel_state.get()
                && let Err(code) = state.identity(Some(person_id), identity_epoch)
            {
                eprintln!("beichen.channel_identity_fence:{code}");
            }
            self.cancel_all_operations();
            self.clear_llm_role_status_cache();
            if let Ok(mut cache) = self.frontend_cache.lock() {
                *cache = None;
            }
        }
        Ok(identity_epoch)
    }

    pub(crate) fn unbind_person_until(&self, deadline: Instant) -> Result<(), &'static str> {
        self.cancel_all_operations();
        self.clear_llm_role_status_cache();
        if let Ok(mut cache) = self.frontend_cache.lock() {
            *cache = None;
        }
        let _profile_transition = self.acquire_profile_transition_until(deadline, "beichen.shutdown_timed_out")?;
        let epoch = {
            let mut inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            let epoch = inner.next_identity_epoch;
            inner.next_identity_epoch = inner.next_identity_epoch.saturating_add(1).max(1);
            inner.desired_owner = None;
            inner.lifecycle = DesktopBeichenLifecycle::Stopping;
            inner.recovery_retry_count = 0;
            inner.next_recovery_attempt_at = None;
            inner.cleanup_retry_count = 0;
            inner.next_cleanup_attempt_at = None;
            epoch
        };
        self.revoke_sequence_worker();
        if let Some(state) = self.channel_state.get()
            && let Err(code) = state.identity(None, epoch)
        {
            eprintln!("beichen.channel_identity_fence:{code}");
        }
        Ok(())
    }

    pub(crate) fn runtime_status_for_person(
        &self,
        person_id: &str,
    ) -> Result<DesktopBeichenRuntimeStatus, &'static str> {
        self.runtime_status_for_person_with_owner_checks(person_id, &[])
    }

    pub(crate) fn runtime_status_for_person_with_owner_checks(
        &self,
        person_id: &str,
        owner_checks: &[BeichenRecoveryCheck<'_>],
    ) -> Result<DesktopBeichenRuntimeStatus, &'static str> {
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        let owner = inner.desired_owner.as_ref();
        if owner.is_some_and(|owner| owner.person_id != person_id) {
            return Err("beichen.identity_owner_mismatch");
        }
        let active = inner.active.as_ref().filter(|active| {
            owner.is_some_and(|owner| {
                active.person_id == owner.person_id && active.identity_epoch == owner.identity_epoch
            })
        });
        let lifecycle_unit_id = if inner
            .incident
            .as_ref()
            .and_then(|incident| incident.component.as_deref())
            == Some("sidecar_core")
        {
            Some("lifecycle_runtime_artifacts")
        } else if inner.incident.is_some()
            || inner.diagnostic_code.is_some()
            || inner.lifecycle == DesktopBeichenLifecycle::Failed
        {
            Some("profile_generation")
        } else {
            None
        };
        let mut recovery_checks = if let Some(unit_id) = lifecycle_unit_id {
            vec![BeichenRecoveryCheck {
                unit_id,
                state: BeichenRecoveryCheckState::NeedsAttention,
            }]
        } else {
            vec![
                BeichenRecoveryCheck {
                    unit_id: "profile_generation",
                    state: BeichenRecoveryCheckState::Healthy,
                },
                BeichenRecoveryCheck {
                    unit_id: "lifecycle_runtime_artifacts",
                    state: BeichenRecoveryCheckState::Healthy,
                },
            ]
        };
        recovery_checks.extend_from_slice(owner_checks);
        let selection_reason = if lifecycle_unit_id.is_some() {
            Some("desktop_lifecycle_attention")
        } else if owner_checks
            .iter()
            .any(|check| check.state == BeichenRecoveryCheckState::NeedsAttention)
        {
            Some("owner_probe_attention")
        } else {
            None
        };
        let recovery_directory =
            beichen_recovery_directory_status_from_checks(&recovery_checks, selection_reason)
                .map_err(|error| error.code())?;
        let recovery_attempt = match active {
            Some(active) => active.recovery.current_recovery_attempt(),
            None => BeichenRecoveryCoordinator::new(&self.data_root, person_id)
                .and_then(|recovery| recovery.current_recovery_attempt()),
        }
        .map_err(|error| error.code())?;
        Ok(DesktopBeichenRuntimeStatus {
            phase: inner.lifecycle.as_str().to_owned(),
            person_id: owner.map(|owner| owner.person_id.clone()),
            identity_epoch: owner.map(|owner| owner.identity_epoch),
            worker_generation: active.map(|active| active.worker_generation),
            worker_mode: active
                .map(|active| {
                    if active.repair_mode {
                        DesktopBeichenWorkerMode::Repair
                    } else {
                        DesktopBeichenWorkerMode::Normal
                    }
                })
                .unwrap_or(inner.last_worker_mode)
                .as_str()
                .to_owned(),
            diagnostic_code: inner.diagnostic_code.clone(),
            incident: inner
                .incident
                .as_ref()
                .filter(|incident| incident.person_id == person_id)
                .cloned(),
            bootstrap_stage: inner.bootstrap_stage.clone(),
            bootstrap_component: inner.bootstrap_component.clone(),
            bootstrap_progress_sequence: inner.bootstrap_progress_sequence,
            retryable: matches!(
                inner.lifecycle,
                DesktopBeichenLifecycle::IdentityTransition
                    | DesktopBeichenLifecycle::PreparingGeneration
                    | DesktopBeichenLifecycle::StartingCore
                    | DesktopBeichenLifecycle::LoadingNormal
                    | DesktopBeichenLifecycle::StartingRepair
                    | DesktopBeichenLifecycle::Failed
            ),
            recovery_directory,
            recovery_attempt,
        })
    }

    fn cancel_all_operations(&self) {
        if let Ok(mut cache) = self.activity_cache.lock() {
            cache.clear();
        }
        if let Ok(cancellations) = self.cancellations.lock() {
            for lease in cancellations.values() {
                lease.cancellation.store(true, Ordering::Release);
            }
        }
        self.ai_avatar_control.cancel_pending();
        let _ = self.vision_control.clear();
        self.conversation_admission.notify_cancellation();
    }

    fn reset_native_conversations_for_reload(
        &self,
        owner: &DesiredBeichenOwner,
    ) -> Result<(), &'static str> {
        let _publication = self
            .conversation_terminal_publication
            .lock()
            .map_err(|_| "beichen.state_unavailable")?;
        self.ensure_owner_is_current(owner)?;
        let publish = self
            .native_conversation_reset_sink
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .clone();
        let mut cancellations = self
            .cancellations
            .lock()
            .map_err(|_| "beichen.state_unavailable")?;
        let reset = cancellations
            .iter()
            .filter(|(_, lease)| {
                lease.person_id == owner.person_id
                    && lease.identity_epoch == owner.identity_epoch
                    && !lease.repair_mode
                    && matches!(lease.kind, BeichenOperationKind::Conversation)
            })
            .map(|(request_id, lease)| (request_id.clone(), lease.cancellation.clone()))
            .collect::<Vec<_>>();
        for (_, cancellation) in &reset {
            cancellation.store(true, Ordering::Release);
        }
        self.ai_avatar_control.notify_cancellation();
        let mut reset_terminals = self
            .reset_terminal_cancellations
            .lock()
            .map_err(|_| "beichen.state_unavailable")?;
        let durable_cancelled_ids = self.conversation_admission.reset_native_owner_for_reload(
            &owner.person_id,
            &reset.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
            |record| {
                publish
                    .as_ref()
                    .ok_or("beichen.native_conversation_reset_sink_unavailable")?(
                    record
                )
            },
        )?;
        // Weak tokens last only while the old consumer exists. They suppress
        // late terminal publication even if the UI has already ACKed the reset.
        reset_terminals.retain(|token| token.strong_count() > 0);
        for (request_id, cancellation) in reset {
            cancellations.remove(&request_id);
            if durable_cancelled_ids.contains(&request_id) {
                reset_terminals.push(Arc::downgrade(&cancellation));
            }
        }
        if let Ok(mut scope) = self.current_desktop_outbound_scope.lock() {
            *scope = None;
        }
        Ok(())
    }

    fn retire_unleased_native_conversations(
        &self,
        owner: &DesiredBeichenOwner,
    ) -> Result<(), &'static str> {
        let _publication = self.conversation_terminal_publication.lock()
            .map_err(|_| "beichen.state_unavailable")?;
        self.ensure_owner_is_current(owner)?;
        let publish = self.native_conversation_reset_sink.lock()
            .map_err(|_| "beichen.state_unavailable")?.clone();
        // The durable Rust FIFO does not record whether a request crossed the
        // model/tool dispatch boundary. Never turn an unleased old record into a
        // new native Run. Settle it before the replacement accepts ingress.
        self.conversation_admission.retire_unleased_native_owner(&owner.person_id, |record| {
            publish.as_ref().ok_or("beichen.native_conversation_reset_sink_unavailable")?(record)
        })
    }

    fn desired_owner(&self) -> Result<DesiredBeichenOwner, &'static str> {
        self.inner
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .desired_owner
            .clone()
            .ok_or("beichen.identity_not_bound")
    }

    fn active_matches_owner(active: &ActiveBeichen, owner: &DesiredBeichenOwner) -> bool {
        active.person_id == owner.person_id && active.identity_epoch == owner.identity_epoch
    }

    fn active_matches_published_state(
        inner: &BeichenDesktopInner,
        active: &ActiveBeichen,
        force_normal_attempt: bool,
    ) -> bool {
        if force_normal_attempt {
            return false;
        }
        if active.repair_mode {
            return inner.lifecycle == DesktopBeichenLifecycle::RepairReady
                && inner.last_worker_mode == DesktopBeichenWorkerMode::Repair
                && inner.incident.as_ref().is_some_and(|incident| {
                    incident.person_id == active.person_id
                        && incident.state == BeichenIncidentState::RepairReady
                });
        }
        if inner.lifecycle != DesktopBeichenLifecycle::NormalReady
            || inner.last_worker_mode != DesktopBeichenWorkerMode::Normal
        {
            return false;
        }
        match inner.incident.as_ref() {
            None => true,
            // Normal service remains valid while only the already-committed
            // repair-shell cleanup is pending. Every other unresolved incident
            // must force the old runtime through isolation and recovery.
            Some(incident) => {
                inner.diagnostic_code.as_deref() == Some("beichen.recovery_cleanup_pending")
                    && incident.person_id == active.person_id
                    && incident.diagnostic_code == "beichen.recovery_cleanup_pending"
            }
        }
    }

    fn acquire_activation_fence_until(
        &self,
        deadline: Instant,
        timeout_code: &'static str,
    ) -> Result<std::sync::MutexGuard<'_, ()>, &'static str> {
        loop {
            match self.activation_lock.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(TryLockError::WouldBlock) => return Err(timeout_code),
            }
        }
    }

    fn acquire_profile_transition_until(
        &self,
        deadline: Instant,
        timeout_code: &'static str,
    ) -> Result<std::sync::RwLockWriteGuard<'_, ()>, &'static str> {
        loop {
            match self.profile_transition.try_write() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(TryLockError::WouldBlock) => return Err(timeout_code),
            }
        }
    }

    fn record_profile_drain_failure(&self, code: &'static str) {
        let target = self.inner.lock().ok().and_then(|inner| {
            if let Some(active) = inner.active.as_ref() {
                return Some((
                    DesiredBeichenOwner {
                        person_id: active.person_id.clone(),
                        identity_epoch: active.identity_epoch,
                    },
                    Some((active.worker_generation, active.manager.clone())),
                    active.recovery.clone(),
                ));
            }
            let owner = inner.desired_owner.clone()?;
            let recovery =
                BeichenRecoveryCoordinator::new(&self.data_root, &owner.person_id).ok()?;
            Some((owner, None, recovery))
        });
        let Some((owner, active_fence, recovery)) = target else {
            return;
        };
        let incident = recovery
            .record_framework_failure(code, Some("profile_transition_drain"), None)
            .ok();
        if let Ok(mut inner) = self.inner.lock() {
            let still_current = match active_fence.as_ref() {
                Some((worker_generation, manager)) => inner.active.as_ref().is_some_and(|active| {
                    active.person_id == owner.person_id
                        && active.identity_epoch == owner.identity_epoch
                        && active.worker_generation == *worker_generation
                        && Arc::ptr_eq(&active.manager, manager)
                }),
                None => inner.active.is_none() && inner.desired_owner.as_ref() == Some(&owner),
            };
            if still_current {
                inner.lifecycle = DesktopBeichenLifecycle::Failed;
                inner.diagnostic_code = Some(code.to_owned());
                if incident.is_some() {
                    inner.incident = incident;
                }
                inner.recovery_retry_count = inner.recovery_retry_count.saturating_add(1);
                inner.next_recovery_attempt_at =
                    Some(Instant::now() + recovery_retry_delay(inner.recovery_retry_count));
            }
        }
    }

    pub fn activate_person(&self, person_id: &str) -> Result<(), &'static str> {
        self.activate_person_internal(person_id, false, None, None)
    }

    pub(crate) fn activate_person_with_shared_ready(
        &self,
        person_id: &str,
        on_native_reset_complete: Option<&dyn Fn() -> Result<(), &'static str>>,
        on_shared_ready: &mut dyn FnMut(u64),
    ) -> Result<(), &'static str> {
        self.activate_person_internal(
            person_id, on_native_reset_complete.is_some(), Some(on_shared_ready), on_native_reset_complete,
        )
    }

    pub(crate) fn published_startup_lifecycle(&self, person_id: &str) -> Option<DesktopBeichenLifecycle> {
        let inner = self.inner.try_lock().ok()?;
        let owner = inner.desired_owner.as_ref().filter(|owner| owner.person_id == person_id)?;
        if matches!(inner.lifecycle, DesktopBeichenLifecycle::NormalReady | DesktopBeichenLifecycle::RepairReady)
            && !inner.active.as_ref().is_some_and(|active| {
                Self::active_matches_owner(active, owner)
                    && active.repair_mode == (inner.lifecycle == DesktopBeichenLifecycle::RepairReady)
            })
        {
            return None;
        }
        Some(inner.lifecycle)
    }

    pub(crate) fn published_normal_worker_generation(&self, person_id: &str) -> Option<u64> {
        let inner = self.inner.try_lock().ok()?;
        let owner = inner.desired_owner.as_ref().filter(|owner| owner.person_id == person_id)?;
        let active = inner.active.as_ref()?;
        (inner.lifecycle == DesktopBeichenLifecycle::NormalReady
            && !self.shutting_down.load(Ordering::Acquire)
            && Self::active_matches_owner(active, owner)
            && !active.repair_mode)
            .then_some(active.worker_generation)
    }

    /// Confirms that the currently published normal worker belongs to this
    /// person without acquiring lifecycle authority. Passive consumers use
    /// this instead of activation so contention or a transient readiness
    /// failure cannot cancel work, replace the process, or create a generation.
    pub(crate) fn ensure_person_ready(&self, person_id: &str) -> Result<(), &'static str> {
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        let owner = inner
            .desired_owner
            .as_ref()
            .ok_or("beichen.identity_not_bound")?;
        let active = inner.active.as_ref().ok_or("beichen.not_ready")?;
        if owner.person_id != person_id
            || active.person_id != person_id
            || active.identity_epoch != owner.identity_epoch
            || active.repair_mode
            || inner.lifecycle != DesktopBeichenLifecycle::NormalReady
        {
            return Err("beichen.not_ready");
        }
        match active_manager_is_reusable(&active.manager)? {
            true => Ok(()),
            false => Err("beichen.not_ready"),
        }
    }

    pub(crate) fn try_normal_profile_read(
        &self,
        person_id: &str,
    ) -> Result<std::sync::RwLockReadGuard<'_, ()>, &'static str> {
        let guard = self
            .profile_transition
            .try_read()
            .map_err(|error| match error {
                TryLockError::WouldBlock => "beichen.profile_transition",
                TryLockError::Poisoned(_) => "beichen.state_unavailable",
            })?;
        self.validate_normal_profile_reader(person_id)?;
        Ok(guard)
    }

    #[cfg(windows)]
    pub(crate) fn try_local_save_profile_read(
        &self,
        person_id: &str,
    ) -> Result<std::sync::RwLockReadGuard<'_, ()>, &'static str> {
        let guard = self.profile_transition.try_read().map_err(|error| match error {
            TryLockError::WouldBlock => "beichen.profile_transition",
            TryLockError::Poisoned(_) => "beichen.state_unavailable",
        })?;
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        let inner = self.inner.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "beichen.profile_transition",
            TryLockError::Poisoned(_) => "beichen.state_unavailable",
        })?;
        Self::validate_normal_profile_owner(&inner, person_id)?;
        Ok(guard)
    }

    pub(crate) fn normal_profile_read(
        &self,
        person_id: &str,
    ) -> Result<std::sync::RwLockReadGuard<'_, ()>, &'static str> {
        let guard = self
            .profile_transition
            .read()
            .map_err(|_| "beichen.state_unavailable")?;
        self.validate_normal_profile_reader(person_id)?;
        Ok(guard)
    }

    pub(crate) fn profile_exclusive_for_identity_cleanup(
        &self,
        deadline: Instant,
    ) -> Result<std::sync::RwLockWriteGuard<'_, ()>, &'static str> {
        let _priority = BeichenBusinessIntent::new(&self.observation_business_waiters);
        let guard = self.acquire_profile_transition_until(deadline, "beichen.shutdown_timed_out")?;
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        if inner.desired_owner.is_some() || inner.active.is_some() {
            return Err("identity.runtime_transition");
        }
        drop(inner);
        Ok(guard)
    }

    fn validate_normal_profile_reader(&self, person_id: &str) -> Result<(), &'static str> {
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        Self::validate_normal_profile_owner(&inner, person_id)
    }

    fn validate_normal_profile_owner(inner: &BeichenDesktopInner, person_id: &str) -> Result<(), &'static str> {
        let owner = inner
            .desired_owner
            .as_ref()
            .ok_or("beichen.identity_not_bound")?;
        let active = inner.active.as_ref().ok_or("beichen.not_ready")?;
        if inner.lifecycle != DesktopBeichenLifecycle::NormalReady
            || owner.person_id != person_id
            || active.person_id != person_id
            || active.identity_epoch != owner.identity_epoch
            || active.repair_mode
        {
            return Err("beichen.not_ready");
        }
        Ok(())
    }

    fn activate_person_internal(
        &self,
        person_id: &str,
        force_normal_attempt: bool,
        on_shared_ready: Option<&mut dyn FnMut(u64)>,
        on_native_reset_complete: Option<&dyn Fn() -> Result<(), &'static str>>,
    ) -> Result<(), &'static str> {
        let _priority = BeichenBusinessIntent::new(&self.observation_business_waiters);
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("beichen.shutting_down");
        }
        let identity_epoch = self.bind_person(person_id)?;
        let owner = DesiredBeichenOwner {
            person_id: person_id.to_owned(),
            identity_epoch,
        };
        let _activation = self
            .activation_lock
            .lock()
            .map_err(|_| "beichen.state_unavailable")?;
        let _profile_transition = self
            .profile_transition
            .write()
            .map_err(|_| "beichen.state_unavailable")?;
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("beichen.shutting_down");
        }
        self.activate_owner_fenced(person_id, owner, force_normal_attempt, on_shared_ready, on_native_reset_complete)
    }

    // The caller owns activation_lock followed by the profile write lock for
    // this entire transition. Maintenance uses this entry after fencing the
    // failed worker so shutdown cannot commit between isolation and recovery.
    fn activate_owner_fenced(
        &self,
        person_id: &str,
        owner: DesiredBeichenOwner,
        force_normal_attempt: bool,
        on_shared_ready: Option<&mut dyn FnMut(u64)>,
        on_native_reset_complete: Option<&dyn Fn() -> Result<(), &'static str>>,
    ) -> Result<(), &'static str> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("beichen.shutting_down");
        }
        let (previous, desktop_worker_generation) = {
            let mut inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            if inner.desired_owner.as_ref() != Some(&owner) {
                return Err("identity.runtime_transition");
            }
            if let Some(active) = inner.active.as_ref().filter(|active| {
                Self::active_matches_owner(active, &owner)
                    && Self::active_matches_published_state(&inner, active, force_normal_attempt)
            }) {
                if active_manager_is_reusable(&active.manager)? {
                    let shared_generation = (!active.repair_mode).then_some(active.worker_generation);
                    drop(inner);
                    if let (Some(notify), Some(generation)) = (on_shared_ready, shared_generation) {
                        notify(generation);
                    }
                    return Ok(());
                }
            }
            let previous = inner.active.take();
            let generation = inner.next_worker_generation;
            inner.next_worker_generation = inner.next_worker_generation.saturating_add(1).max(1);
            inner.lifecycle = DesktopBeichenLifecycle::PreparingGeneration;
            inner.diagnostic_code = None;
            inner.bootstrap_stage = None;
            inner.bootstrap_component = None;
            inner.bootstrap_progress_sequence = None;
            inner.next_recovery_attempt_at = None;
            (previous, generation)
        };
        self.revoke_sequence_worker();
        let channel_fence = self.channel_state.get().map_or(Ok(()), |state| {
            state.begin_recovery(crate::channel_state::ChannelOwner {
                person_id: owner.person_id.clone(), identity_epoch: owner.identity_epoch,
                worker_generation: desktop_worker_generation,
            })
        });
        // Page insight is an optional cache. A poisoned cache must not strand
        // the lifecycle after the new worker generation has been allocated.

        self.cancel_all_operations();
        self.clear_llm_role_status_cache();
        if let Ok(mut cache) = self.frontend_cache.lock() {
            *cache = None;
        }
        self.record_sidecar_pid(None);
        if let Some(previous) = previous {
            let stop_deadline = Instant::now() + BEICHEN_DESKTOP_SHUTDOWN_BUDGET;
            let stop_failure = match lock_beichen_manager_until(
                &previous.manager,
                stop_deadline,
                "beichen.restart_stop_timed_out",
            ) {
                Ok(mut manager) => match stop_deadline.checked_duration_since(Instant::now()) {
                    Some(remaining) if !remaining.is_zero() => {
                        match manager.stop_with_timeout(StopReason::UserRequest, remaining) {
                            Ok(BeichenStopOutcome::Forced) => Some("beichen.restart_stop_forced"),
                            Ok(
                                BeichenStopOutcome::Stopped | BeichenStopOutcome::AlreadyStopped,
                            ) => None,
                            Err(error) => Some(map_error(&error)),
                        }
                    }
                    _ => Some("beichen.restart_stop_timed_out"),
                },
                Err(code) => Some(code),
            };
            if let Some(stop_code) = stop_failure {
                let incident = if let Some(prepared) = previous.prepared_generation.as_ref() {
                    previous
                        .recovery
                        .record_start_failure(
                            &previous._writer_lease,
                            prepared,
                            stop_code,
                            Some("sidecar_shutdown"),
                            None,
                        )
                        .or_else(|_| {
                            previous.recovery.record_framework_failure(
                                stop_code,
                                Some("sidecar_shutdown"),
                                None,
                            )
                        })
                } else {
                    previous.recovery.record_framework_failure(
                        stop_code,
                        Some("sidecar_shutdown"),
                        None,
                    )
                };
                let (reported_code, visible_incident) = match incident {
                    Ok(incident) => (
                        stop_code,
                        (incident.person_id == owner.person_id).then_some(incident),
                    ),
                    Err(error) => (error.code(), None),
                };
                self.record_activation_failure(&owner, reported_code, visible_incident);
                return Err(reported_code);
            }
        }
        if let Err(code) = channel_fence {
            self.record_activation_failure(&owner, code, None);
            return Err(code);
        }
        self.ensure_owner_is_current(&owner)?;
        let reset_native_conversations = force_normal_attempt
            || self
                .conversation_admission
                .pending_native_owner_reset(&owner.person_id)
                .map_err(|code| {
                    self.record_activation_failure(&owner, code, None);
                    code
                })?;
        let native_ingress_ready = if reset_native_conversations {
            self.reset_native_conversations_for_reload(&owner).and_then(|()| {
                on_native_reset_complete.map_or(Ok(()), |complete| complete())
            })
        } else {
            self.retire_unleased_native_conversations(&owner)
        };
        if let Err(code) = native_ingress_ready {
            self.record_activation_failure(&owner, code, None);
            return Err(code);
        }

        let recovery =
            BeichenRecoveryCoordinator::new(&self.data_root, person_id).map_err(|error| {
                self.record_activation_failure(&owner, error.code(), None);
                error.code()
            })?;

        let mut manager = match self.start_normal_core(&owner, recovery.canonical_root()) {
            Ok(manager) => manager,
            Err(diagnostic_code) => {
                let writer_lease = recovery.acquire_writer_lease().map_err(|error| {
                    self.record_activation_failure(&owner, error.code(), None);
                    error.code()
                })?;
                let mut incident = match recovery.record_framework_failure(
                    &diagnostic_code,
                    Some("sidecar_core"),
                    None,
                ) {
                    Ok(incident) => incident,
                    Err(error) => {
                        self.record_activation_failure(&owner, error.code(), None);
                        return Err(error.code());
                    }
                };
                self.record_activation_failure(&owner, &diagnostic_code, Some(incident.clone()));
                return self.start_repair_worker(
                    &owner,
                    desktop_worker_generation,
                    recovery,
                    writer_lease,
                    &mut incident,
                );
            }
        };
        if let Err(code) = self.set_lifecycle(
            &owner,
            DesktopBeichenLifecycle::PreparingGeneration,
            None,
            None,
        ) {
            let _ = manager.stop(StopReason::UserRequest);
            self.record_sidecar_pid(None);
            return Err(code);
        }
        self.record_bootstrap_snapshot(&owner, &manager);
        let writer_lease = match recovery.acquire_writer_lease() {
            Ok(writer_lease) => writer_lease,
            Err(error) => {
                let _ = manager.stop(StopReason::DependencyUnavailable);
                self.record_sidecar_pid(None);
                self.record_activation_failure(&owner, error.code(), None);
                return Err(error.code());
            }
        };
        if !force_normal_attempt {
            match recovery.recover_startup_state(&writer_lease) {
                Ok(Some(mut incident))
                    if incident.state
                        != crate::beichen_recovery::BeichenIncidentState::Resolved =>
                {
                    let _ = manager.stop(StopReason::DependencyUnavailable);
                    self.record_sidecar_pid(None);
                    return self.start_repair_worker(
                        &owner,
                        desktop_worker_generation,
                        recovery,
                        writer_lease,
                        &mut incident,
                    );
                }
                Ok(_) => {}
                Err(error) => {
                    let _ = manager.stop(StopReason::DependencyUnavailable);
                    self.record_sidecar_pid(None);
                    let mut incident = match recovery.record_framework_failure(
                        error.code(),
                        Some("incident_control"),
                        None,
                    ) {
                        Ok(incident) => incident,
                        Err(record_error) => {
                            self.record_activation_failure(&owner, record_error.code(), None);
                            return Err(record_error.code());
                        }
                    };
                    self.record_activation_failure(&owner, error.code(), Some(incident.clone()));
                    return self.start_repair_worker(
                        &owner,
                        desktop_worker_generation,
                        recovery,
                        writer_lease,
                        &mut incident,
                    );
                }
            }
        }
        let prepared = match recovery.prepare_normal_generation(&writer_lease) {
            Ok(prepared) => prepared,
            Err(error) => {
                let _ = manager.stop(StopReason::DependencyUnavailable);
                self.record_sidecar_pid(None);
                let mut incident = match recovery.record_framework_failure(
                    error.code(),
                    Some("generation_transaction"),
                    None,
                ) {
                    Ok(incident) => incident,
                    Err(record_error) => {
                        self.record_activation_failure(&owner, record_error.code(), None);
                        return Err(record_error.code());
                    }
                };
                self.record_activation_failure(&owner, error.code(), Some(incident.clone()));
                return self.start_repair_worker(
                    &owner,
                    desktop_worker_generation,
                    recovery,
                    writer_lease,
                    &mut incident,
                );
            }
        };
        if let Err(code) = self.ensure_owner_is_current(&owner) {
            self.cancel_pregrant_normal_start(manager, &recovery, &writer_lease)?;
            return Err(code);
        }
        self.start_normal_worker(
            &owner,
            desktop_worker_generation,
            recovery,
            writer_lease,
            manager,
            prepared,
            reset_native_conversations,
            on_shared_ready,
        )
    }

    fn start_normal_core(
        &self,
        owner: &DesiredBeichenOwner,
        canonical_root: &std::path::Path,
    ) -> Result<BeichenSidecarManager, String> {
        self.set_lifecycle(owner, DesktopBeichenLifecycle::StartingCore, None, None)
            .map_err(str::to_owned)?;
        let runtime = self.runtime_root();
        let config = BeichenSidecarConfig::new(
            runtime.join("beichen-sidecar.exe"),
            runtime.join("_internal"),
            canonical_root.to_path_buf(),
        )
        .map_err(|error| map_error(&error).to_owned())?;
        let project_catalog = self.data_root.directory(DataDirectory::LlmWorkbenchSidecar)
            .join(&owner.person_id).join("conversation_framework");
        let config = config.with_project_skill_catalog(&project_catalog)
            .map_err(|error| map_error(&error).to_owned())?;
        let config = if self.channel_state.get().is_some() {
            let channels = crate::channel_catalog::paths(&self.data_root, &owner.person_id)
                .map_err(str::to_owned)?;
            config.with_channel_permit_root(&channels.permits).map_err(|error| map_error(&error).to_owned())?
        } else { config };
        let config = if let Some(model_asset_root) = self.furnace_model_asset_root()? {
            config.with_model_asset_root(&model_asset_root)
                .map_err(|_| "beichen.model_asset_root_invalid".to_owned())?
        } else {
            config
        };
        let ocr_runtime_root = self.data_root.program_root().join("runtime/ocr-runtime");
        let config = if Self::model_asset_root_present(&ocr_runtime_root).map_err(|_| "beichen.ocr_runtime_root_invalid")? {
            config.with_ocr_runtime_root(&ocr_runtime_root)
                .map_err(|_| "beichen.ocr_runtime_root_invalid".to_owned())?
        } else { config };
        let config = if let Some(snapshot) = self.dependency_snapshot_for_backend() {
            config.with_dependency_snapshot(&snapshot).map_err(|error| map_error(&error).to_owned())?
        } else { config };
        let config = if cfg!(windows) {
            config.with_external_sequence_port().and_then(BeichenSidecarConfig::with_workbench_furnace_port)
                .map_err(|error| map_error(&error).to_owned())?
        } else {
            config
        };
        let mut manager =
            BeichenSidecarManager::new(config).map_err(|error| map_error(&error).to_owned())?;
        if let Some(log) = crate::diagnostics::support_log::process_log() {
            manager.set_diagnostic_observer(move |event| log.record_beichen_request_failure(&event));
        }
        match manager.start() {
            Ok(BeichenStartOutcome::CoreStarted | BeichenStartOutcome::AlreadyRunning) => {}
            Ok(BeichenStartOutcome::Started) => {
                let _ = manager.stop(StopReason::DependencyUnavailable);
                return Err("beichen.bootstrap_state_invalid".to_owned());
            }
            Err(error) => {
                let code = retained_manager_diagnostic(&manager, map_error(&error));
                let _ = manager.stop(StopReason::DependencyUnavailable);
                return Err(code);
            }
        }
        self.record_sidecar_pid(manager.snapshot().operating_system_pid);
        self.record_bootstrap_snapshot(owner, &manager);
        Ok(manager)
    }

    fn furnace_model_asset_root(&self) -> Result<Option<PathBuf>, String> {
        let program = self.data_root.program_root();
        let manifest_path = program.join("yichen-release-manifest.json");
        if cfg!(windows) && manifest_path.try_exists().map_err(|_| "beichen.model_asset_root_invalid")? {
            let release = yichen_maintenance::manifest::PortableRelease::read(program)?;
            if release.has_detached_builtin_models() {
                let executable = std::env::current_exe().map_err(|_| "beichen.model_asset_root_invalid")?;
                let startup = yichen_maintenance::activation::resolve_startup(
                    &executable, Some(self.data_root.data_root()),
                )?;
                if startup.resource_root != program {
                    return Err("beichen.model_asset_root_invalid".into());
                }
                return Ok(Some(startup.installation_root.join(yichen_runtime::BUILTIN_MODEL_DIRECTORY)));
            }
        }
        let legacy = program.join("runtime/model-assets");
        Ok(Self::model_asset_root_present(&legacy).map_err(str::to_owned)?.then_some(legacy))
    }

    // Omit only a genuinely missing suffix; never follow a link to decide presence.
    pub(crate) fn model_asset_root_present(path: &Path) -> Result<bool, &'static str> {
        const INVALID: &str = "beichen.model_asset_root_invalid";
        let spelling = path.as_os_str().to_string_lossy();
        if !path.is_absolute()
            || spelling.contains('\0')
            || spelling.split(['/', '\\']).any(|part| matches!(part, "." | ".."))
        {
            return Err(INVALID);
        }
        let mut missing = false;
        for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let metadata = match std::fs::symlink_metadata(ancestor) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    missing = true;
                    continue;
                }
                Err(_) => return Err(INVALID),
            };
            if missing || !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(INVALID);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                // FILE_ATTRIBUTE_REPARSE_POINT also covers junctions.
                if metadata.file_attributes() & 0x400 != 0 {
                    return Err(INVALID);
                }
            }
        }
        Ok(!missing)
    }

    fn cancel_pregrant_normal_start(
        &self,
        mut manager: BeichenSidecarManager,
        recovery: &BeichenRecoveryCoordinator,
        writer_lease: &BeichenProfileWriterLease,
    ) -> Result<(), &'static str> {
        let _ = manager.stop(StopReason::UserRequest);
        drop(manager);
        self.record_sidecar_pid(None);
        recovery
            .recover_interrupted_transactions(writer_lease)
            .map_err(|error| error.code())
    }

    #[allow(clippy::too_many_arguments)]
    fn start_normal_worker(
        &self,
        owner: &DesiredBeichenOwner,
        desktop_worker_generation: u64,
        recovery: BeichenRecoveryCoordinator,
        writer_lease: BeichenProfileWriterLease,
        mut manager: BeichenSidecarManager,
        mut prepared: PreparedBeichenGeneration,
        reset_native_conversations: bool,
        on_shared_ready: Option<&mut dyn FnMut(u64)>,
    ) -> Result<(), &'static str> {
        self.record_sidecar_pid(manager.snapshot().operating_system_pid);
        if let Err(code) = self.ensure_owner_is_current(owner) {
            self.cancel_pregrant_normal_start(manager, &recovery, &writer_lease)?;
            return Err(code);
        }
        let control_generation = manager.worker_generation();
        let begin_load = manager.begin_load_with_native_owner(
            prepared.transaction_id.clone(),
            prepared.candidate_receipt_sha256.clone(),
            &owner.person_id,
            reset_native_conversations,
        );
        if let Err(error) = begin_load {
            let code = retained_manager_diagnostic(&manager, map_error(&error));
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return self.normal_start_failed(
                owner,
                desktop_worker_generation,
                recovery,
                writer_lease,
                prepared,
                &code,
                manager_failure_context(&manager, Some("bootstrap_begin_load")),
            );
        }
        if manager.worker_generation() != control_generation {
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return self.normal_start_failed(
                owner,
                desktop_worker_generation,
                recovery,
                writer_lease,
                prepared,
                "beichen.bootstrap_binding_mismatch",
                BeichenFailureContext {
                    component: Some("bootstrap_begin_load".to_owned()),
                    logical_path: None,
                },
            );
        }
        if let Err(code) =
            self.set_lifecycle(owner, DesktopBeichenLifecycle::LoadingNormal, None, None)
        {
            self.cancel_pregrant_normal_start(manager, &recovery, &writer_lease)?;
            return Err(code);
        }
        if let Err(code) = self.await_manager_readiness(
            owner,
            &mut manager,
            BeichenReadiness::AwaitingEffectsGrant,
        ) {
            let diagnostic = retained_manager_diagnostic(&manager, code);
            if code == "identity.runtime_transition" {
                self.cancel_pregrant_normal_start(manager, &recovery, &writer_lease)?;
                return Err(code);
            }
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return self.normal_start_failed(
                owner,
                desktop_worker_generation,
                recovery,
                writer_lease,
                prepared,
                &diagnostic,
                manager_failure_context(&manager, Some("runtime_prepare")),
            );
        }

        if let Err(code) = self.ensure_owner_is_current(owner) {
            self.cancel_pregrant_normal_start(manager, &recovery, &writer_lease)?;
            return Err(code);
        }
        let effects_receipt = match recovery.record_effects_granted(&writer_lease, &mut prepared) {
            Ok(receipt) => receipt,
            Err(error) => {
                let _ = manager.stop(StopReason::DependencyUnavailable);
                return self.normal_start_failed(
                    owner,
                    desktop_worker_generation,
                    recovery,
                    writer_lease,
                    prepared,
                    error.code(),
                    BeichenFailureContext {
                        component: Some("effects_receipt".to_owned()),
                        logical_path: None,
                    },
                );
            }
        };
        if let Err(error) = manager.grant_effects(effects_receipt) {
            let code = retained_manager_diagnostic(&manager, map_error(&error));
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return self.normal_start_failed(
                owner,
                desktop_worker_generation,
                recovery,
                writer_lease,
                prepared,
                &code,
                manager_failure_context(&manager, Some("effects_activation")),
            );
        }
        if let Err(code) = self
            .publish_shared_services_before_cognition(
                owner, desktop_worker_generation, &mut manager, on_shared_ready,
            )
            .and_then(|()| self.await_manager_readiness(owner, &mut manager, BeichenReadiness::RuntimeReady))
        {
            let diagnostic = retained_manager_diagnostic(&manager, code);
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return self.normal_start_failed(
                owner,
                desktop_worker_generation,
                recovery,
                writer_lease,
                prepared,
                &diagnostic,
                manager_failure_context(&manager, Some("effects_activation")),
            );
        }
        if let Err(code) =
            self.install_connector_ingress_host(owner, desktop_worker_generation, &mut manager)
        {
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return self.normal_start_failed(
                owner,
                desktop_worker_generation,
                recovery,
                writer_lease,
                prepared,
                &code,
                BeichenFailureContext {
                    component: Some("connector_ingress_host".to_owned()),
                    logical_path: None,
                },
            );
        }
        let resolved_incident_id = match recovery.record_normal_ready(&writer_lease, &prepared) {
            Ok(incident_id) => incident_id,
            Err(error) => {
                let _ = manager.stop(StopReason::DependencyUnavailable);
                return self.normal_start_failed(
                    owner,
                    desktop_worker_generation,
                    recovery,
                    writer_lease,
                    prepared,
                    error.code(),
                    BeichenFailureContext {
                        component: Some("normal_ready_receipt".to_owned()),
                        logical_path: None,
                    },
                );
            }
        };
        if reset_native_conversations
            && let Err(code) = self
                .conversation_admission
                .complete_native_owner_reset(&owner.person_id)
        {
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return self.normal_start_failed(
                owner,
                desktop_worker_generation,
                recovery,
                writer_lease,
                prepared,
                code,
                BeichenFailureContext {
                    component: Some("native_conversation_reset_receipt".to_owned()),
                    logical_path: None,
                },
            );
        }

        let pid = match manager.snapshot().operating_system_pid {
            Some(pid) => pid,
            None => {
                let _ = manager.stop(StopReason::DependencyUnavailable);
                return self.normal_start_failed(
                    owner,
                    desktop_worker_generation,
                    recovery,
                    writer_lease,
                    prepared,
                    "beichen.not_running",
                    manager_failure_context(&manager, Some("normal_ready_process")),
                );
            }
        };
        // The listener already started behind the effects grant. Cache its
        // private address before business can contend for the shared manager.
        // A metadata timeout must not stop the worker or prevent readiness.
        let frontend_embed_info = prewarm_frontend_embed_info(&mut manager, pid);
        self.publish_active(
            owner,
            ActiveBeichen {
                person_id: owner.person_id.clone(),
                identity_epoch: owner.identity_epoch,
                worker_generation: desktop_worker_generation,
                repair_mode: false,
                manager: Arc::new(Mutex::new(manager)),
                frontend_embed_info,
                recovery: recovery.clone(),
                _writer_lease: writer_lease,
                prepared_generation: Some(prepared),
            },
            DesktopBeichenLifecycle::NormalReady,
            None,
            None,
        )?;
        self.record_sidecar_pid(Some(pid));
        if recovery
            .cleanup_after_stable_normal(resolved_incident_id.as_deref())
            .is_err()
        {
            let code = "beichen.recovery_cleanup_pending";
            let cleanup_incident = recovery
                .record_framework_failure(code, Some("recovery_cleanup"), None)
                .ok();
            if let Ok(mut inner) = self.inner.lock()
                && inner.desired_owner.as_ref() == Some(owner)
                && inner
                    .active
                    .as_ref()
                    .is_some_and(|active| Self::active_matches_owner(active, owner))
            {
                inner.diagnostic_code = Some(code.to_owned());
                if cleanup_incident.is_some() {
                    inner.incident = cleanup_incident;
                }
                inner.cleanup_retry_count = 1;
                inner.next_cleanup_attempt_at =
                    Some(Instant::now() + recovery_retry_delay(inner.cleanup_retry_count));
            }
        }
        Ok(())
    }

    fn publish_shared_services_before_cognition(
        &self,
        owner: &DesiredBeichenOwner,
        worker_generation: u64,
        manager: &mut BeichenSidecarManager,
        on_shared_ready: Option<&mut dyn FnMut(u64)>,
    ) -> Result<(), &'static str> {
        self.await_manager_state(owner, manager, |manager| {
            manager.shared_services_ready() || manager.readiness() == BeichenReadiness::RuntimeReady
        })?;
        self.publish_shared_services(owner, worker_generation, manager)?;
        // Publication releases the state lock before the native recipient is scheduled.
        if manager.shared_services_ready() && let Some(notify) = on_shared_ready {
            notify(worker_generation);
        }
        Ok(())
    }

    fn publish_shared_services(
        &self,
        owner: &DesiredBeichenOwner,
        worker_generation: u64,
        manager: &mut BeichenSidecarManager,
    ) -> Result<(), &'static str> {
        if !manager.shared_services_ready() {
            // A legacy health reply can still describe cognition, but it is
            // not proof of a separately prepared shared-service owner.
            return Ok(());
        }
        let binding = crate::channel_state::ChannelOwner {
            person_id: owner.person_id.clone(), identity_epoch: owner.identity_epoch, worker_generation,
        };
        let channel = self.channel_state.get();
        let worker = manager.worker_generation_witness();
        let grants = if let Some(state) = channel {
            let state_for_route = Arc::clone(state);
            let owner_for_route = binding.clone();
            let worker_for_route = worker.clone();
            manager.register_channel_owner_host_request_handler(move |request| {
                if !worker_for_route.is_current() {
                    return Err("channels.host_state_stale".to_owned());
                }
                state_for_route.owner_request(&owner_for_route, request)
            }).map_err(|error| map_error(&error))?;
            Some(Self::read_channel_owner_grants(manager)?)
        } else {
            None
        };
        let sequence_port = manager.external_sequence_port();
        let furnace = if let (Some(app), Some(port)) = (self.sequence_host.get(), manager.furnace_port()) {
            use tauri::Manager;
            let native = app.state::<crate::auth::DesktopIdentityState>().authenticated_interconnect_scope()?
                .filter(|scope| scope.native.owner_person_id == owner.person_id)
                .ok_or("identity.runtime_transition")?;
            let app = app.clone();
            let furnace_owner = binding.clone();
            let executor = port.clone();
            manager.register_furnace_host_request_handler(move |request| {
                crate::llm_workbench::furnace_transport::beichen_effect_checkpoint(&app, &furnace_owner, &executor, request)
            }).map_err(|error| map_error(&error))?;
            Some((native.epoch, port))
        } else { None };
        if let (Some(app), Some(executor)) = (self.sequence_host.get(), sequence_port.as_ref()) {
            use crate::llm_workbench::sequence_transport::NativeSequenceMcpBroker;
            use tauri::Manager;
            let app = app.clone();
            let executor = executor.clone();
            manager.register_workbench_mcp_effect_gate(move |request| {
                app.state::<NativeSequenceMcpBroker>().checkpoint(&app, request, &executor)
            }).map_err(|error| map_error(&error))?;
        }
        if let (Some(app), Some(executor)) = (self.sequence_host.get(), sequence_port.as_ref()) {
            let app = app.clone();
            let executor = executor.clone();
            let person = owner.person_id.clone();
            let reader = Arc::clone(&self.xingshi_cognition_reader);
            manager.register_conversation_host_request_handler("beichen-sequence-edit-authority".to_owned(), move |request| {
                if !executor.is_current() {
                    return Err("beichen.sequence.edit_denied".to_owned());
                }
                let result = dispatch_sequence_edit_issuer(&app, &reader, &person, request)
                    .map_err(str::to_owned)?;
                if !executor.is_current() {
                    return Err("beichen.sequence.edit_denied".to_owned());
                }
                Ok(result)
            }).map_err(|error| map_error(&error))?;
        }
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        if self.shutting_down.load(Ordering::Acquire) || inner.desired_owner.as_ref() != Some(owner)
            || inner.lifecycle != DesktopBeichenLifecycle::LoadingNormal || inner.active.is_some()
            || inner.next_worker_generation.saturating_sub(1) != worker_generation
            || !worker.is_current()
        {
            return Err("identity.runtime_transition");
        }
        if let Some((epoch, port)) = furnace {
            *self.furnace_worker.lock().map_err(|_| "channels.host_state_unavailable")? = Some((binding.clone(), epoch, port));
        }
        if let (Some(state), Some(grants)) = (channel, grants) {
            let state_for_exit = Arc::clone(state);
            let owner_for_exit = binding.clone();
            let observer = worker.subscribe_invalidation(move || {
                let _ = state_for_exit.signal_fence_current(&owner_for_exit, true);
            });
            *self.channel_worker_observer.lock().map_err(|_| "channels.host_state_unavailable")? = Some(observer);
            state.shared_ready(&binding, grants)?;
        }
        if let Some(port) = sequence_port.filter(|port| port.is_current()) {
            let mut slot = self.sequence_worker.lock().map_err(|_| "beichen.state_unavailable")?;
            debug_assert!(slot.is_none());
            *slot = Some((binding, port));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn normal_start_failed(
        &self,
        owner: &DesiredBeichenOwner,
        desktop_worker_generation: u64,
        recovery: BeichenRecoveryCoordinator,
        writer_lease: BeichenProfileWriterLease,
        prepared: PreparedBeichenGeneration,
        diagnostic_code: &str,
        context: BeichenFailureContext,
    ) -> Result<(), &'static str> {
        let binding = crate::channel_state::ChannelOwner {
            person_id: owner.person_id.clone(), identity_epoch: owner.identity_epoch,
            worker_generation: desktop_worker_generation,
        };
        let _ = self.fence_channel_worker(&binding, true, Duration::from_millis(1_800));
        self.record_sidecar_pid(None);
        let fallback = stable_diagnostic(diagnostic_code);
        let mut incident = match recovery
            .record_start_failure(
                &writer_lease,
                &prepared,
                diagnostic_code,
                context.component.as_deref(),
                context.logical_path.as_deref(),
            )
            .or_else(|_| {
                recovery.record_framework_failure(
                    fallback,
                    context.component.as_deref(),
                    context.logical_path.as_deref(),
                )
            }) {
            Ok(incident) => incident,
            Err(_) => {
                self.record_activation_failure(owner, fallback, None);
                return Err(fallback);
            }
        };
        self.record_activation_failure(owner, diagnostic_code, Some(incident.clone()));
        self.start_repair_worker(
            owner,
            desktop_worker_generation,
            recovery,
            writer_lease,
            &mut incident,
        )
    }

    fn start_repair_worker(
        &self,
        owner: &DesiredBeichenOwner,
        desktop_worker_generation: u64,
        recovery: BeichenRecoveryCoordinator,
        writer_lease: BeichenProfileWriterLease,
        incident: &mut BeichenIncidentSummary,
    ) -> Result<(), &'static str> {
        self.ensure_owner_is_current(owner)?;
        self.set_lifecycle(
            owner,
            DesktopBeichenLifecycle::StartingRepair,
            Some(incident.diagnostic_code.clone()),
            Some(incident.clone()),
        )?;
        let prepared = recovery
            .prepare_repair_shell(&writer_lease, incident)
            .map_err(|error| {
                self.record_activation_failure(owner, error.code(), Some(incident.clone()));
                error.code()
            })?;
        self.start_prepared_repair_worker(
            owner,
            desktop_worker_generation,
            recovery,
            writer_lease,
            incident.clone(),
            prepared,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_prepared_repair_worker(
        &self,
        owner: &DesiredBeichenOwner,
        desktop_worker_generation: u64,
        recovery: BeichenRecoveryCoordinator,
        writer_lease: BeichenProfileWriterLease,
        incident: BeichenIncidentSummary,
        prepared: PreparedBeichenRepairShell,
    ) -> Result<(), &'static str> {
        let fail = |code: &'static str| {
            self.record_activation_failure(owner, code, Some(incident.clone()));
            code
        };
        let runtime = self.runtime_root();
        let config = BeichenSidecarConfig::new_repair(
            runtime.join("beichen-sidecar.exe"),
            runtime.join("_internal"),
            prepared.root.clone(),
            incident.incident_id.clone(),
        )
        .map_err(|error| fail(map_error(&error)))?;
        let config = if let Some(snapshot) = self.dependency_snapshot_for_backend() {
            config.with_dependency_snapshot(&snapshot).map_err(|error| fail(map_error(&error)))?
        } else { config };
        let mut manager =
            BeichenSidecarManager::new(config).map_err(|error| fail(map_error(&error)))?;
        match manager.start() {
            Ok(BeichenStartOutcome::CoreStarted | BeichenStartOutcome::AlreadyRunning) => {}
            Ok(BeichenStartOutcome::Started) => {
                let _ = manager.stop(StopReason::DependencyUnavailable);
                return Err(fail("beichen.bootstrap_state_invalid"));
            }
            Err(error) => {
                let code = map_error(&error);
                let _ = manager.stop(StopReason::DependencyUnavailable);
                return Err(fail(code));
            }
        }
        self.record_sidecar_pid(manager.snapshot().operating_system_pid);
        let control_generation = manager.worker_generation();
        if let Err(error) = manager.begin_load(
            prepared.repair_generation.clone(),
            prepared.marker_receipt_sha256.clone(),
        ) {
            let code = map_error(&error);
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return Err(fail(code));
        }
        if manager.worker_generation() != control_generation {
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return Err(fail("beichen.bootstrap_binding_mismatch"));
        }
        if let Err(code) = self.await_manager_readiness(
            owner,
            &mut manager,
            BeichenReadiness::AwaitingEffectsGrant,
        ) {
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return Err(fail(code));
        }
        let effects_receipt = match recovery.record_repair_effects_granted(&prepared) {
            Ok(receipt) => receipt,
            Err(error) => {
                let _ = manager.stop(StopReason::DependencyUnavailable);
                return Err(fail(error.code()));
            }
        };
        if let Err(error) = manager.grant_effects(effects_receipt) {
            let code = map_error(&error);
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return Err(fail(code));
        }
        if let Err(code) =
            self.await_manager_readiness(owner, &mut manager, BeichenReadiness::RuntimeReady)
        {
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return Err(fail(code));
        }
        let Some(pid) = manager.snapshot().operating_system_pid else {
            let _ = manager.stop(StopReason::DependencyUnavailable);
            return Err(fail("beichen.not_running"));
        };
        let incident = match recovery.record_repair_ready(&incident) {
            Ok(incident) => incident,
            Err(error) => {
                let _ = manager.stop(StopReason::DependencyUnavailable);
                return Err(fail(error.code()));
            }
        };
        self.publish_active(
            owner,
            ActiveBeichen {
                person_id: owner.person_id.clone(),
                identity_epoch: owner.identity_epoch,
                worker_generation: desktop_worker_generation,
                repair_mode: true,
                manager: Arc::new(Mutex::new(manager)),
                frontend_embed_info: None,
                recovery,
                _writer_lease: writer_lease,
                prepared_generation: None,
            },
            DesktopBeichenLifecycle::RepairReady,
            Some(incident.diagnostic_code.clone()),
            Some(incident),
        )?;
        self.record_sidecar_pid(Some(pid));
        Ok(())
    }

    fn await_manager_readiness(
        &self,
        owner: &DesiredBeichenOwner,
        manager: &mut BeichenSidecarManager,
        expected: BeichenReadiness,
    ) -> Result<(), &'static str> {
        self.await_manager_state(owner, manager, |manager| manager.readiness() == expected)
    }

    fn await_manager_state(
        &self,
        owner: &DesiredBeichenOwner,
        manager: &mut BeichenSidecarManager,
        reached: impl Fn(&BeichenSidecarManager) -> bool,
    ) -> Result<(), &'static str> {
        loop {
            self.ensure_owner_is_current(owner)?;
            if self.shutting_down.load(Ordering::Acquire) {
                return Err("beichen.shutting_down");
            }
            self.record_bootstrap_snapshot(owner, manager);
            if reached(manager) {
                return Ok(());
            }
            if matches!(
                manager.readiness(),
                BeichenReadiness::Stopped | BeichenReadiness::Failed | BeichenReadiness::Stopping
            ) {
                return Err("beichen.health_failed");
            }
            match manager.maintain().map_err(|error| map_error(&error))? {
                BeichenMaintenanceOutcome::WorkerIsolated
                | BeichenMaintenanceOutcome::RestartScheduled
                | BeichenMaintenanceOutcome::RestartExhausted => {
                    return Err("beichen.runtime_isolated");
                }
                BeichenMaintenanceOutcome::NoAction
                | BeichenMaintenanceOutcome::StallProbeRequired
                | BeichenMaintenanceOutcome::LoadingCancellationRequested
                | BeichenMaintenanceOutcome::Restarted => {}
            }
            if manager.shared_services_ready() {
                manager.drain_background_host_requests().map_err(|error| map_error(&error))?;
            }
            self.record_bootstrap_snapshot(owner, manager);
            std::thread::sleep(BEICHEN_BOOTSTRAP_POLL_INTERVAL);
        }
    }

    fn record_bootstrap_snapshot(
        &self,
        owner: &DesiredBeichenOwner,
        manager: &BeichenSidecarManager,
    ) {
        let snapshot = manager.health_snapshot();
        if let Ok(mut inner) = self.inner.lock()
            && inner.desired_owner.as_ref() == Some(owner)
        {
            inner.bootstrap_stage = snapshot.and_then(|snapshot| snapshot.stage.clone());
            inner.bootstrap_component = snapshot
                .and_then(|snapshot| snapshot.payload.get("component_name"))
                .and_then(Value::as_str)
                .filter(|value| value.len() <= 128)
                .map(str::to_owned);
            inner.bootstrap_progress_sequence =
                snapshot.and_then(|snapshot| snapshot.progress_sequence);
        }
    }

    fn ensure_owner_is_current(&self, owner: &DesiredBeichenOwner) -> Result<(), &'static str> {
        if self.desired_owner()? == *owner {
            Ok(())
        } else {
            Err("identity.runtime_transition")
        }
    }

    fn set_lifecycle(
        &self,
        owner: &DesiredBeichenOwner,
        lifecycle: DesktopBeichenLifecycle,
        diagnostic_code: Option<String>,
        incident: Option<BeichenIncidentSummary>,
    ) -> Result<(), &'static str> {
        let mut inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        if inner.desired_owner.as_ref() != Some(owner) {
            return Err("identity.runtime_transition");
        }
        inner.lifecycle = lifecycle;
        match lifecycle {
            DesktopBeichenLifecycle::StartingRepair | DesktopBeichenLifecycle::RepairReady => {
                inner.last_worker_mode = DesktopBeichenWorkerMode::Repair;
            }
            DesktopBeichenLifecycle::PreparingGeneration
            | DesktopBeichenLifecycle::StartingCore
            | DesktopBeichenLifecycle::LoadingNormal
            | DesktopBeichenLifecycle::NormalReady => {
                inner.last_worker_mode = DesktopBeichenWorkerMode::Normal;
            }
            DesktopBeichenLifecycle::Inactive
            | DesktopBeichenLifecycle::IdentityTransition
            | DesktopBeichenLifecycle::Failed
            | DesktopBeichenLifecycle::Stopping => {}
        }
        inner.diagnostic_code = diagnostic_code;
        if incident.is_some() {
            inner.incident = incident;
        }
        Ok(())
    }

    fn record_activation_failure(
        &self,
        owner: &DesiredBeichenOwner,
        diagnostic_code: &str,
        incident: Option<BeichenIncidentSummary>,
    ) {
        if let Ok(mut inner) = self.inner.lock()
            && inner.desired_owner.as_ref() == Some(owner)
        {
            inner.lifecycle = DesktopBeichenLifecycle::Failed;
            inner.diagnostic_code = Some(diagnostic_code.to_owned());
            if incident.is_some() {
                inner.incident = incident;
            }
            inner.recovery_retry_count = inner.recovery_retry_count.saturating_add(1);
            inner.next_recovery_attempt_at =
                Some(Instant::now() + recovery_retry_delay(inner.recovery_retry_count));
        }
    }

    fn publish_active(
        &self,
        owner: &DesiredBeichenOwner,
        active: ActiveBeichen,
        lifecycle: DesktopBeichenLifecycle,
        diagnostic_code: Option<String>,
        incident: Option<BeichenIncidentSummary>,
    ) -> Result<(), &'static str> {
        let mut inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        if inner.desired_owner.as_ref() != Some(owner) {
            drop(inner);
            let deadline = Instant::now() + BEICHEN_DESKTOP_SHUTDOWN_BUDGET;
            let stop_result = lock_beichen_manager_until(
                &active.manager,
                deadline,
                "beichen.stale_owner_shutdown_timed_out",
            )
            .and_then(|mut manager| {
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .filter(|remaining| !remaining.is_zero())
                    .ok_or("beichen.stale_owner_shutdown_timed_out")?;
                manager
                    .stop_with_timeout(StopReason::UserRequest, remaining)
                    .map_err(|error| map_error(&error))
            });
            let failure = match stop_result {
                Ok(BeichenStopOutcome::Stopped | BeichenStopOutcome::AlreadyStopped) => None,
                Ok(BeichenStopOutcome::Forced) => Some("beichen.stale_owner_shutdown_forced"),
                Err(code) => Some(code),
            };
            if let Some(code) = failure {
                let incident = active
                    .recovery
                    .record_framework_failure(code, Some("stale_owner_shutdown"), None)
                    .ok();
                self.record_activation_failure(owner, code, incident);
                return Err(code);
            }
            return Err("identity.runtime_transition");
        }
        self.workbench_terminal_host_authorities
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .clear();
        self.xingshi_formal_host_authorities
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .clear();
        self.resource_knowledge_host_authorities
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .clear();
        self.connector_ingress_host_authorities
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .clear();
        *self
            .current_desktop_outbound_scope
            .lock()
            .map_err(|_| "beichen.state_unavailable")? = None;
        self.cache_frontend_for_active(&active);
        inner.active = Some(active);
        inner.lifecycle = lifecycle;
        inner.last_worker_mode = if inner
            .active
            .as_ref()
            .is_some_and(|active| active.repair_mode)
        {
            DesktopBeichenWorkerMode::Repair
        } else {
            DesktopBeichenWorkerMode::Normal
        };
        inner.diagnostic_code = diagnostic_code;
        inner.incident = incident;
        inner.recovery_retry_count = 0;
        inner.next_recovery_attempt_at = None;
        inner.cleanup_retry_count = 0;
        inner.next_cleanup_attempt_at = None;
        Ok(())
    }

    pub fn pause_for_offline_recovery(
        &self,
        timeout: Duration,
    ) -> Result<Option<String>, &'static str> {
        if timeout < Duration::from_millis(100) {
            return Err("beichen.offline_pause_timeout_invalid");
        }
        let deadline = Instant::now() + timeout;
        let _activation =
            self.acquire_activation_fence_until(deadline, "beichen.offline_pause_timed_out")?;
        self.cancel_all_operations();
        self.detach_xingshi_cognition_reader();
        // Keep the stateless gateway; recovery and current-owner checks must
        // remain reachable while the data-bearing reader is detached.
        let _profile_transition = match self
            .acquire_profile_transition_until(deadline, "beichen.offline_pause_timed_out")
        {
            Ok(guard) => guard,
            Err(code) => {
                self.record_profile_drain_failure(code);
                return Err(code);
            }
        };

        let mut inner = loop {
            match self.inner.try_lock() {
                Ok(inner) => break inner,
                Err(TryLockError::Poisoned(_)) => {
                    return Err("beichen.state_unavailable");
                }
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(TryLockError::WouldBlock) => {
                    return Err("beichen.offline_pause_timed_out");
                }
            }
        };
        if inner.active.is_none() {
            let channel_owner = inner.desired_owner.clone();
            inner.lifecycle = DesktopBeichenLifecycle::Inactive;
            inner.recovery_retry_count = 0;
            inner.next_recovery_attempt_at = None;
            drop(inner);
            if let (Some(state), Some(owner)) = (self.channel_state.get(), channel_owner) {
                state.fence_offline(&owner.person_id, owner.identity_epoch, deadline.saturating_duration_since(Instant::now()))?;
            }
            self.record_sidecar_pid(None);
            self.clear_llm_role_status_cache();
            if let Ok(mut cache) = self.frontend_cache.lock() {
                *cache = None;
            }
            return Ok(None);
        }
        if self.channel_state.get().is_some() {
            let current = inner.active.as_ref().ok_or("beichen.state_unavailable")?;
            let owner = crate::channel_state::ChannelOwner {
                person_id: current.person_id.clone(), identity_epoch: current.identity_epoch,
                worker_generation: current.worker_generation,
            };
            drop(inner);
            self.fence_channel_worker(&owner, true, deadline.saturating_duration_since(Instant::now()))?;
            inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        }
        let previous_lifecycle = inner.lifecycle;
        let active = inner.active.take();
        inner.lifecycle = DesktopBeichenLifecycle::Stopping;
        inner.recovery_retry_count = 0;
        inner.next_recovery_attempt_at = None;
        drop(inner);
        self.record_sidecar_pid(None);
        self.clear_llm_role_status_cache();
        if let Ok(mut cache) = self.frontend_cache.lock() {
            *cache = None;
        }
        let active = active.ok_or("beichen.state_unavailable")?;
        let person_id = active.person_id.clone();
        let active_manager = Arc::clone(&active.manager);
        let mut manager = match lock_beichen_manager_until(
            &active_manager,
            deadline,
            "beichen.offline_pause_timed_out",
        ) {
            Ok(manager) => manager,
            Err(code) => {
                if let Ok(mut inner) = self.inner.lock()
                    && inner.active.is_none()
                    && inner.desired_owner.as_ref().is_some_and(|owner| {
                        active.person_id == owner.person_id
                            && active.identity_epoch == owner.identity_epoch
                    })
                {
                    inner.lifecycle = previous_lifecycle;
                    inner.active = Some(active);
                }
                return Err(code);
            }
        };
        let remaining = match deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
        {
            Some(remaining) => remaining,
            None => {
                drop(manager);
                if let Ok(mut inner) = self.inner.lock()
                    && inner.active.is_none()
                {
                    inner.lifecycle = previous_lifecycle;
                    inner.active = Some(active);
                }
                return Err("beichen.offline_pause_timed_out");
            }
        };
        let outcome = match manager.stop_with_timeout(StopReason::DependencyUnavailable, remaining)
        {
            Ok(outcome) => outcome,
            Err(error) => {
                let code = if error.kind() == BeichenSidecarErrorKind::ShutdownTimedOut {
                    "beichen.offline_pause_timed_out"
                } else {
                    "beichen.offline_pause_forced"
                };
                let incident = active
                    .recovery
                    .record_framework_failure(code, Some("sidecar_shutdown"), None)
                    .ok();
                let retained_pid = manager.snapshot().operating_system_pid;
                drop(manager);
                if let Ok(mut inner) = self.inner.lock() {
                    inner.lifecycle = DesktopBeichenLifecycle::Failed;
                    inner.diagnostic_code = Some(code.to_owned());
                    if incident.is_some() {
                        inner.incident = incident;
                    }
                    if inner.active.is_none()
                        && inner.desired_owner.as_ref().is_some_and(|owner| {
                            active.person_id == owner.person_id
                                && active.identity_epoch == owner.identity_epoch
                        })
                    {
                        inner.active = Some(active);
                    }
                }
                self.record_sidecar_pid(retained_pid);
                return Err(code);
            }
        };
        drop(manager);
        if outcome == BeichenStopOutcome::Forced {
            let code = "beichen.offline_pause_forced";
            let incident = active
                .recovery
                .record_framework_failure(code, Some("sidecar_shutdown"), None)
                .ok();
            if let Ok(mut inner) = self.inner.lock() {
                inner.lifecycle = DesktopBeichenLifecycle::Failed;
                inner.diagnostic_code = Some(code.to_owned());
                if incident.is_some() {
                    inner.incident = incident;
                }
            }
            // Only the explicit, already-fenced offline recovery flow may
            // continue after the owned worker has been forcibly reaped. The
            // persisted incident ensures the next activation enters repair.
            return Ok(Some(person_id));
        }
        if let Ok(mut inner) = self.inner.lock() {
            inner.lifecycle = DesktopBeichenLifecycle::Inactive;
            inner.diagnostic_code = None;
        }
        Ok(Some(person_id))
    }

    pub(crate) fn begin_paused_recovery_attempt(
        &self,
        person_id: &str,
        request: BeichenRecoveryAttemptRequest,
    ) -> Result<DesktopBeichenRecoveryAttemptLease, &'static str> {
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        {
            let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            if inner.active.is_some() {
                return Err("beichen.recovery_attempt_worker_active");
            }
            let owner = inner
                .desired_owner
                .as_ref()
                .ok_or("beichen.identity_not_bound")?;
            if owner.person_id != person_id {
                return Err("beichen.identity_owner_mismatch");
            }
        }
        let recovery = BeichenRecoveryCoordinator::new(&self.data_root, person_id)
            .map_err(|error| error.code())?;
        let writer_lease = recovery
            .acquire_writer_lease()
            .map_err(|error| error.code())?;
        {
            let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            if inner.active.is_some()
                || inner
                    .desired_owner
                    .as_ref()
                    .is_none_or(|owner| owner.person_id != person_id)
            {
                return Err("beichen.recovery_attempt_worker_active");
            }
        }
        let receipt = recovery
            .open_or_resume_recovery_attempt(&writer_lease, &request)
            .map_err(|error| error.code())?;
        Ok(DesktopBeichenRecoveryAttemptLease {
            recovery,
            writer_lease,
            receipt,
        })
    }

    pub fn deactivate(&self, reason: StopReason) -> Result<(), &'static str> {
        let deadline = Instant::now() + BEICHEN_DESKTOP_SHUTDOWN_BUDGET;
        self.deactivate_until(reason, deadline)
    }

    pub(crate) fn deactivate_until(&self, reason: StopReason, deadline: Instant) -> Result<(), &'static str> {
        let _priority = BeichenBusinessIntent::new(&self.observation_business_waiters);
        let _activation =
            self.acquire_activation_fence_until(deadline, "beichen.shutdown_timed_out")?;
        self.cancel_all_operations();
        let _profile_transition =
            match self.acquire_profile_transition_until(deadline, "beichen.shutdown_timed_out") {
                Ok(guard) => guard,
                Err(code) => {
                    self.record_profile_drain_failure(code);
                    return Err(code);
                }
            };
        let mut inner = loop {
            match self.inner.try_lock() {
                Ok(inner) => break inner,
                Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(TryLockError::WouldBlock) => return Err("beichen.shutdown_timed_out"),
            }
        };
        inner.lifecycle = DesktopBeichenLifecycle::Stopping;
        inner.recovery_retry_count = 0;
        inner.next_recovery_attempt_at = None;
        let mut active = inner.active.take();
        if active.is_none() {
            inner.lifecycle = DesktopBeichenLifecycle::Inactive;
            inner.diagnostic_code = None;
        }
        drop(inner);
        if let Some(worker) = active.as_ref() {
            let owner = crate::channel_state::ChannelOwner {
                person_id: worker.person_id.clone(), identity_epoch: worker.identity_epoch,
                worker_generation: worker.worker_generation,
            };
            let _ = self.fence_channel_worker(&owner, false, deadline.saturating_duration_since(Instant::now()));
        }
        self.record_sidecar_pid(None);
        self.clear_llm_role_status_cache();
        if let Ok(mut cache) = self.frontend_cache.lock() {
            *cache = None;
        }
        let Some(active) = active.take() else {
            return Ok(());
        };
        let active_manager = Arc::clone(&active.manager);
        let mut manager = match lock_beichen_manager_until(
            &active_manager,
            deadline,
            "beichen.shutdown_timed_out",
        ) {
            Ok(manager) => manager,
            Err(code) => {
                let incident = active
                    .recovery
                    .record_framework_failure(code, Some("sidecar_shutdown"), None)
                    .ok();
                if let Ok(mut inner) = self.inner.lock() {
                    inner.lifecycle = DesktopBeichenLifecycle::Failed;
                    inner.diagnostic_code = Some(code.to_owned());
                    if incident.is_some() {
                        inner.incident = incident;
                    }
                    if reason != StopReason::ApplicationShutdown && inner.active.is_none() {
                        inner.active = Some(active);
                    }
                }
                return Err(code);
            }
        };
        let remaining = match deadline.checked_duration_since(Instant::now()) {
            Some(remaining) if !remaining.is_zero() => remaining,
            _ => {
                drop(manager);
                let code = "beichen.shutdown_timed_out";
                let incident = active
                    .recovery
                    .record_framework_failure(code, Some("sidecar_shutdown"), None)
                    .ok();
                if let Ok(mut inner) = self.inner.lock() {
                    inner.lifecycle = DesktopBeichenLifecycle::Failed;
                    inner.diagnostic_code = Some(code.to_owned());
                    if incident.is_some() {
                        inner.incident = incident;
                    }
                    if reason != StopReason::ApplicationShutdown && inner.active.is_none() {
                        inner.active = Some(active);
                    }
                }
                return Err(code);
            }
        };
        let outcome = match manager.stop_with_timeout(reason, remaining) {
            Ok(outcome) => outcome,
            Err(error) => {
                let code = map_error(&error);
                let incident = active
                    .recovery
                    .record_framework_failure(code, Some("sidecar_shutdown"), None)
                    .ok();
                let retained_pid = manager.snapshot().operating_system_pid;
                drop(manager);
                if let Ok(mut inner) = self.inner.lock() {
                    inner.lifecycle = DesktopBeichenLifecycle::Failed;
                    inner.diagnostic_code = Some(code.to_owned());
                    if incident.is_some() {
                        inner.incident = incident;
                    }
                    inner.recovery_retry_count = 0;
                    inner.next_recovery_attempt_at = None;
                    if reason != StopReason::ApplicationShutdown && inner.active.is_none() {
                        inner.active = Some(active);
                    }
                }
                if reason != StopReason::ApplicationShutdown {
                    self.record_sidecar_pid(retained_pid);
                }
                return Err(code);
            }
        };
        drop(manager);
        let forced = outcome == BeichenStopOutcome::Forced;
        if forced {
            let incident = active
                .recovery
                .record_framework_failure("beichen.shutdown_forced", Some("sidecar_shutdown"), None)
                .ok();
            if let Ok(mut inner) = self.inner.lock() {
                inner.lifecycle = DesktopBeichenLifecycle::Failed;
                inner.diagnostic_code = Some("beichen.shutdown_forced".to_owned());
                if incident.is_some() {
                    inner.incident = incident;
                }
                inner.recovery_retry_count = 0;
                inner.next_recovery_attempt_at = None;
            }
            return Err("beichen.shutdown_forced");
        }
        if let Ok(mut inner) = self.inner.lock() {
            inner.lifecycle = DesktopBeichenLifecycle::Inactive;
            inner.diagnostic_code = None;
            inner.recovery_retry_count = 0;
            inner.next_recovery_attempt_at = None;
        }
        Ok(())
    }

    pub fn maintain(&self) -> Result<(), &'static str> {
        self.retry_pending_cleanup_if_due()?;
        let mut inner = match self.inner.try_lock() {
            Ok(inner) => inner,
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
        };
        if inner.active.is_none() {
            let retry_fence = (!self.shutting_down.load(Ordering::Acquire)
                && inner.lifecycle == DesktopBeichenLifecycle::Failed
                && inner
                    .next_recovery_attempt_at
                    .is_some_and(|deadline| Instant::now() >= deadline))
            .then(|| {
                inner.desired_owner.clone().map(|owner| {
                    (
                        owner,
                        inner.recovery_retry_count,
                        inner.diagnostic_code.clone(),
                        inner
                            .incident
                            .as_ref()
                            .map(|incident| incident.incident_id.clone()),
                    )
                })
            })
            .flatten();
            drop(inner);
            let Some((owner, retry_count, diagnostic_code, incident_id)) = retry_fence else {
                return Ok(());
            };

            let _activation = match self.activation_lock.try_lock() {
                Ok(guard) => guard,
                Err(TryLockError::WouldBlock) => return Ok(()),
                Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
            };
            let _profile_transition = match self.profile_transition.try_write() {
                Ok(guard) => guard,
                Err(TryLockError::WouldBlock) => return Ok(()),
                Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
            };
            if self.shutting_down.load(Ordering::Acquire) {
                return Ok(());
            }
            let mut inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            let retry_is_current = inner.active.is_none()
                && inner.desired_owner.as_ref() == Some(&owner)
                && inner.lifecycle == DesktopBeichenLifecycle::Failed
                && inner.recovery_retry_count == retry_count
                && inner.diagnostic_code == diagnostic_code
                && inner
                    .incident
                    .as_ref()
                    .map(|incident| &incident.incident_id)
                    == incident_id.as_ref()
                && inner
                    .next_recovery_attempt_at
                    .is_some_and(|deadline| Instant::now() >= deadline);
            if !retry_is_current {
                return Ok(());
            }
            inner.next_recovery_attempt_at = None;
            drop(inner);
            let person_id = owner.person_id.clone();
            return match self.activate_owner_fenced(&person_id, owner, false, None, None) {
                Err("beichen.shutting_down" | "identity.runtime_transition") => Ok(()),
                result => result,
            };
        }
        let supervisor_failure = (inner.lifecycle == DesktopBeichenLifecycle::Failed).then(|| {
            inner
                .diagnostic_code
                .clone()
                .unwrap_or_else(|| "beichen.health_failed".to_owned())
        });
        if supervisor_failure.is_some()
            && inner
                .next_recovery_attempt_at
                .is_some_and(|deadline| Instant::now() < deadline)
        {
            // A supervisor failure remains authoritative even if the child is
            // still responding. Wait for the bounded recovery slot without
            // letting health polling erase the durable incident.
            return Ok(());
        }
        let lifecycle_at_failure = inner.lifecycle;
        let bootstrap_stage_at_failure = inner.bootstrap_stage.clone();
        let bootstrap_component_at_failure = inner.bootstrap_component.clone();
        let bootstrap_progress_at_failure = inner.bootstrap_progress_sequence;
        let (
            result,
            current_pid,
            invalidate_frontend_cache,
            diagnostic,
            must_recover,
            failure_context,
            crash_error,
        ) = {
            let active = inner.active.as_mut().ok_or("beichen.state_unavailable")?;
            let mut manager = match active.manager.try_lock() {
                Ok(manager) => manager,
                Err(TryLockError::WouldBlock) => return Ok(()),
                Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
            };
            let result = manager
                .maintain()
                .and_then(|outcome| manager.drain_background_host_requests().map(|_| outcome));
            self.reap_workbench_terminal_host_authorities(&mut manager)?;
            self.reap_resource_knowledge_host_authorities(&mut manager)?;
            self.reap_connector_ingress_host_authorities()?;
            let current_pid = manager.snapshot().operating_system_pid;
            let invalidate_frontend_cache = if active
                .frontend_embed_info
                .as_ref()
                .is_some_and(|(pid, _)| Some(*pid) != current_pid)
            {
                active.frontend_embed_info = None;
                true
            } else {
                false
            };
            let must_recover = supervisor_failure.is_some()
                || result.as_ref().is_ok_and(|outcome| {
                    matches!(
                        outcome,
                        BeichenMaintenanceOutcome::WorkerIsolated
                            | BeichenMaintenanceOutcome::RestartScheduled
                            | BeichenMaintenanceOutcome::RestartExhausted
                    )
                })
                || (result.is_err()
                    && matches!(
                        manager.readiness(),
                        BeichenReadiness::Stopped | BeichenReadiness::Failed
                    ));
            let diagnostic = supervisor_failure.clone().or_else(|| {
                let last_exit_code = must_recover
                    .then(|| manager.snapshot().last_exit.as_ref())
                    .flatten()
                    .and_then(|exit| exit.diagnostic_code.as_deref());
                runtime_supervision_diagnostic(
                    last_exit_code,
                    result.as_ref().err().map(map_error),
                    manager.health_snapshot().and_then(|snapshot| snapshot.diagnostic_code.as_deref()),
                )
                .map(str::to_owned)
            });
            let failure_context = if supervisor_failure.is_some() {
                BeichenFailureContext {
                    component: Some("supervisor_failure".to_owned()),
                    logical_path: None,
                }
            } else if must_recover {
                manager_failure_context(&manager, Some("runtime_supervision"))
            } else {
                BeichenFailureContext::default()
            };
            let crash_error = must_recover.then(|| {
                let process = manager.snapshot();
                let supervision = manager.supervision_snapshot();
                let failure_code = diagnostic.as_deref().unwrap_or("beichen.runtime_isolated");
                (
                    active.recovery.clone(),
                    beichen_crash_error_record(
                        &active.person_id,
                        active.identity_epoch,
                        active.worker_generation,
                        lifecycle_at_failure,
                        active.repair_mode,
                        manager.worker_generation(),
                        process.phase,
                        manager.readiness(),
                        failure_code,
                        process.last_exit.as_ref(),
                        manager.last_process_diagnostic(),
                        bootstrap_stage_at_failure.as_deref(),
                        bootstrap_component_at_failure.as_deref(),
                        bootstrap_progress_at_failure,
                        supervision.stage.as_deref(),
                        supervision.progress_sequence,
                    ),
                )
            });
            (
                result,
                current_pid,
                invalidate_frontend_cache,
                diagnostic,
                must_recover,
                failure_context,
                crash_error,
            )
        };
        self.record_sidecar_pid(current_pid);
        if let Some((recovery, crash_error)) = crash_error
            && let Err(error) = recovery.append_crash_error(&crash_error)
        {
            eprintln!("beichen.crash_error_log_write_failed: {}", error.code());
        }
        if !must_recover {
            if inner.diagnostic_code.as_deref() != Some("beichen.recovery_cleanup_pending") {
                inner.diagnostic_code = diagnostic;
            }
            drop(inner);
            if invalidate_frontend_cache && let Ok(mut cache) = self.frontend_cache.lock() {
                *cache = None;
            }
            return result.map(|_| ()).map_err(|error| map_error(&error));
        }

        let recovery_fence = {
            let active = inner.active.as_ref().ok_or("beichen.state_unavailable")?;
            (
                DesiredBeichenOwner {
                    person_id: active.person_id.clone(),
                    identity_epoch: active.identity_epoch,
                },
                active.worker_generation,
                active.repair_mode,
                active.manager.clone(),
                inner.lifecycle,
            )
        };
        let mut failure_code = diagnostic.unwrap_or_else(|| "beichen.runtime_isolated".to_owned());
        drop(inner);
        let channel_owner = crate::channel_state::ChannelOwner {
            person_id: recovery_fence.0.person_id.clone(), identity_epoch: recovery_fence.0.identity_epoch,
            worker_generation: recovery_fence.1,
        };
        let _ = self.fence_channel_worker(&channel_owner, true, Duration::from_millis(1_800));

        let _activation = match self.activation_lock.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
        };
        let _profile_transition = match self.profile_transition.try_write() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
        };
        if self.shutting_down.load(Ordering::Acquire) {
            return Ok(());
        }

        let (owner, worker_generation, repair_mode, manager_fence, expected_lifecycle) =
            recovery_fence;
        let mut inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        let transition_is_current = inner.desired_owner.as_ref() == Some(&owner)
            && inner.lifecycle == expected_lifecycle
            && inner.active.as_ref().is_some_and(|active| {
                Self::active_matches_owner(active, &owner)
                    && active.worker_generation == worker_generation
                    && active.repair_mode == repair_mode
                    && Arc::ptr_eq(&active.manager, &manager_fence)
            });
        if !transition_is_current {
            return Ok(());
        }
        let failed = inner.active.take().ok_or("beichen.state_unavailable")?;
        if let Ok(mut cache) = self.activity_cache.lock() {
            cache.clear();
        }
        let incident_result = if let Some(prepared) = failed.prepared_generation.as_ref() {
            failed
                .recovery
                .record_start_failure(
                    &failed._writer_lease,
                    prepared,
                    &failure_code,
                    failure_context.component.as_deref(),
                    failure_context.logical_path.as_deref(),
                )
                .or_else(|_| {
                    failed.recovery.record_framework_failure(
                        &failure_code,
                        failure_context.component.as_deref(),
                        failure_context.logical_path.as_deref(),
                    )
                })
                .map(Some)
        } else {
            failed.recovery.current_incident()
        };
        let (incident, recovery_blocked) = match incident_result {
            Ok(incident) => (incident, None),
            Err(error) => {
                failure_code = error.code().to_owned();
                (None, Some(error.code()))
            }
        };
        inner.lifecycle = DesktopBeichenLifecycle::Failed;
        inner.diagnostic_code = Some(failure_code);
        if incident.is_some() {
            inner.incident = incident;
        }
        drop(inner);
        if invalidate_frontend_cache && let Ok(mut cache) = self.frontend_cache.lock() {
            *cache = None;
        }
        if let Ok(mut manager) = failed.manager.lock() {
            let _ = manager.stop(StopReason::DependencyUnavailable);
        }
        drop(failed);
        self.record_sidecar_pid(None);
        if let Some(code) = recovery_blocked {
            return Err(code);
        }
        if self.shutting_down.load(Ordering::Acquire) {
            return Ok(());
        }
        let person_id = owner.person_id.clone();
        match self.activate_owner_fenced(&person_id, owner, false, None, None) {
            Err("beichen.shutting_down" | "identity.runtime_transition") => Ok(()),
            result => result,
        }
    }

    pub(crate) fn active_workbench_tasks(&self, person_id: &str) -> Result<Value, &'static str> {
        crate::beichen_workbench_delivery::DeliveryStore::open(&self.workbench_delivery_path())?
            .active_projection(person_id)
    }

    fn reap_workbench_terminal_host_authorities(
        &self,
        manager: &mut BeichenSidecarManager,
    ) -> Result<(), &'static str> {
        let mut authorities = self
            .workbench_terminal_host_authorities
            .lock()
            .map_err(|_| "beichen.state_unavailable")?;
        let now = Instant::now();
        let expired = authorities
            .iter()
            .filter(|(_, authority)| {
                now >= authority.expires_at
                    || authority.desktop_publish_consumed.load(Ordering::Acquire)
            })
            .map(|(request_id, _)| request_id.clone())
            .collect::<Vec<_>>();
        for request_id in expired {
            manager.unregister_background_host_request_handler(&request_id);
            authorities.remove(&request_id);
        }
        Ok(())
    }

    fn reap_connector_ingress_host_authorities(&self) -> Result<(), &'static str> {
        let now = Instant::now();
        self.connector_ingress_host_authorities
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .retain(|_, authority| authority.expires_at > now);
        Ok(())
    }

    fn install_connector_ingress_host(
        &self,
        owner: &DesiredBeichenOwner,
        worker_generation: u64,
        manager: &mut BeichenSidecarManager,
    ) -> Result<(), String> {
        if manager.readiness() != BeichenReadiness::RuntimeReady {
            return Err("beichen.bootstrap_state_invalid".to_owned());
        }
        self.connector_ingress_host_authorities
            .lock()
            .map_err(|_| "beichen.state_unavailable".to_owned())?
            .clear();
        let trace = ipc::fresh_trace().map_err(|_| "beichen.clock_unavailable".to_owned())?;
        let parent_request_id = format!("connector-ingress-{}", trace.span_id);
        self.activity_cache
            .lock()
            .map_err(|_| "beichen.state_unavailable".to_owned())?
            .configure(&owner.person_id, &parent_request_id);
        let activity_cache = Arc::clone(&self.activity_cache);
        let activity_sink = Arc::clone(&self.activity_sink);
        let live_body_sink = Arc::clone(&self.live_body_sink);
        let install_request_id = format!("connector-ingress-install-{}", trace.trace_id);
        let person_id = owner.person_id.clone();
        let broker_owner = owner.clone();
        let owner_state = Arc::clone(&self.inner);
        let tool_gateway = Arc::clone(&self.tool_gateway);
        let granted_permissions = Arc::clone(&self.personal_tool_permissions);
        let visible_provider_modules = Arc::clone(&self.personal_visible_provider_modules);
        let authorities = Arc::clone(&self.connector_ingress_host_authorities);
        let current_desktop_outbound_scope = Arc::clone(&self.current_desktop_outbound_scope);
        let cognition_reader = Arc::clone(&self.xingshi_cognition_reader);
        let cognition_chain_diagnostics = Arc::clone(&self.cognition_chain_diagnostics);
        let formal_gateway = Arc::clone(&self.xingshi_formal_gateway);
        let migration_gateway = Arc::clone(&self.xingshi_migration_gateway);
        let desktop_outbound_sink = Arc::clone(&self.desktop_outbound_sink);
        let registry_prompt = Arc::clone(&self.capability_registry_prompt);
        let delivery_store_path = self.workbench_delivery_store_path.clone();
        let read_sync = Arc::clone(&self.formal_memory_read_sync);
        let read_trace = trace.clone();
        let snapshot_parent = parent_request_id.clone();
        let governance_app = self.sequence_host.get().cloned();
        let governance_worker = manager.worker_generation_witness();
        let autonomous_host = governance_app.as_ref().and_then(|app| {
            autonomous_tools::AutonomousToolHost::capture(app, &person_id, governance_worker.clone(),
                manager.external_sequence_port()?, Arc::clone(&cognition_reader))
        });
        manager
            .register_conversation_host_request_handler(parent_request_id.clone(), move |request| {
                if request.operation == autonomous_tools::OPERATION {
                    if !connector_ingress_current_owner_scope(&owner_state, &broker_owner, worker_generation)
                        .is_ok_and(|scope| scope.is_some())
                    {
                        return Err(autonomous_tools::DENIED.to_owned());
                    }
                    return autonomous_host.as_ref().ok_or(autonomous_tools::DENIED)?
                        .dispatch(&snapshot_parent, request).map_err(str::to_owned);
                }
                if request.operation == bound_owner_governance::OPERATION {
                    let app = governance_app.as_ref().ok_or(bound_owner_governance::UNAVAILABLE)?;
                    return bound_owner_governance::read(app, &cognition_reader, &person_id, &snapshot_parent, request,
                        || governance_worker.is_current() && connector_ingress_current_owner_scope(
                            &owner_state, &broker_owner, worker_generation).is_ok_and(|scope| scope.is_some()))
                        .map_err(str::to_owned);
                }
                if request.operation == "beichen.conversation.live_publish" {
                    let body: yichen_contracts::ConversationLiveBody =
                        serde_json::from_value(request.payload.clone())
                            .map_err(|_| "beichen.live_body_invalid".to_owned())?;
                    body.validate()
                        .map_err(|_| "beichen.live_body_invalid".to_owned())?;
                    if activity_cache
                        .lock()
                        .map_err(|_| "beichen.state_unavailable".to_owned())?
                        .stream_for(&person_id)
                        .as_deref()
                        != Some(request.parent_request_id.as_str())
                    {
                        return Err("beichen.live_scope_mismatch".to_owned());
                    }
                    if let Some(sink) = live_body_sink.lock().ok().and_then(|sink| sink.clone()) {
                        let _ = sink(yichen_contracts::BeichenConversationLiveBodyEvent {
                            owner_id: person_id.clone(),
                            stream_id: request.parent_request_id.clone(),
                            body,
                        });
                    }
                    return Ok(json!({"accepted": true}));
                }
                if request.operation == "beichen.activity.publish" {
                    let changed = activity_cache
                        .lock()
                        .map_err(|_| "beichen.state_unavailable".to_owned())?
                        .publish(
                            &request.parent_request_id,
                            request.payload.clone(),
                            ipc::unix_time_ms().map_err(str::to_owned)?,
                        )
                        .map_err(str::to_owned)?;
                    if changed {
                        let sink = activity_sink.lock().ok().and_then(|sink| sink.clone());
                        if let Some(sink) = sink {
                            let _ = sink();
                        }
                    }
                    return Ok(json!({"accepted": true}));
                }
                let internal_notice_owner_scope = connector_ingress_current_owner_scope(
                    &owner_state,
                    &broker_owner,
                    worker_generation,
                )
                .map_err(str::to_owned)?;
                if request.operation == "beichen.memes.snapshot.query" {
                    if request.parent_request_id != snapshot_parent { return Err("beichen.memes.snapshot_scope_invalid".to_owned()); }
                    return dispatch_meme_snapshot_request(&tool_gateway, &person_id, request, true).map_err(str::to_owned);
                }
                if request.operation == "beichen.data_chart.generated.query" {
                    if request.parent_request_id != snapshot_parent { return Err("beichen.data_chart.generated_scope_invalid".to_owned()); }
                    return dispatch_generated_chart_request(&tool_gateway, &person_id, request, true).map_err(str::to_owned);
                }
                migration_gateway::dispatch_connector_ingress_with_migration(
                    &tool_gateway,
                    &granted_permissions,
                    &visible_provider_modules,
                    &authorities,
                    &current_desktop_outbound_scope,
                    &cognition_reader,
                    &cognition_chain_diagnostics,
                    &formal_gateway,
                    &migration_gateway,
                    &desktop_outbound_sink,
                    &person_id,
                    internal_notice_owner_scope.as_ref(),
                    || {
                        registry_prompt
                            .lock()
                            .ok()
                            .and_then(|prompt| prompt.clone())
                    },
                    &delivery_store_path,
                    request,
                    Some(&|inner_request, authority| {
                        use crate::browser_service::public_read;
                        if inner_request.operation == public_read::MEDIA_POLICY_OPERATION {
                            let is_current = || governance_worker.is_current()
                                && connector_ingress_current_owner_scope(&owner_state, &broker_owner, worker_generation)
                                    .is_ok_and(|scope| scope.is_some());
                            if request.parent_request_id != snapshot_parent || !is_current() {
                                return Err(public_read::SCOPE_DENIED);
                            }
                            let app = governance_app.as_ref().ok_or(public_read::SCOPE_DENIED)?;
                            let result = connector_public_media_policy(app, &person_id, authority, inner_request)?;
                            return is_current().then_some(Some(result)).ok_or(public_read::SCOPE_DENIED);
                        }
                        synchronize_formal_memory_read(
                            &read_sync,
                            &person_id,
                            &request.parent_request_id,
                            &read_trace,
                            &inner_request.operation,
                            &inner_request.payload,
                        )
                        .map_err(|_| "xingshi.business.unavailable")?;
                        Ok(None)
                    }),
                )
                .map_err(str::to_owned)
            })
            .map_err(|error| map_error(&error).to_owned())?;
        let cancellation = AtomicBool::new(false);
        let response = manager
            .execute_request(
                install_request_id,
                CONNECTOR_INGRESS_HOST_INSTALL_OPERATION.to_owned(),
                trace,
                json!({"parent_request_id": parent_request_id}),
                &cancellation,
                |_| {},
            )
            .map_err(|error| map_error(&error).to_owned());
        match response {
            Ok(value) if value.get("installed").and_then(Value::as_bool) == Some(true) => Ok(()),
            Ok(_) => {
                manager.unregister_background_host_request_handler(&parent_request_id);
                Err("beichen.connector_ingress_host_invalid".to_owned())
            }
            Err(code) => {
                manager.unregister_background_host_request_handler(&parent_request_id);
                Err(code)
            }
        }
    }

    fn retry_pending_cleanup_if_due(&self) -> Result<(), &'static str> {
        let pending = {
            let mut inner = match self.inner.try_lock() {
                Ok(inner) => inner,
                Err(TryLockError::WouldBlock) => return Ok(()),
                Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
            };
            if inner.lifecycle != DesktopBeichenLifecycle::NormalReady
                || inner.diagnostic_code.as_deref() != Some("beichen.recovery_cleanup_pending")
                || inner
                    .next_cleanup_attempt_at
                    .is_some_and(|deadline| Instant::now() < deadline)
            {
                return Ok(());
            }
            let active = inner.active.as_ref().ok_or("beichen.state_unavailable")?;
            let pending = (
                active.person_id.clone(),
                active.identity_epoch,
                active.worker_generation,
                active.recovery.clone(),
                inner
                    .incident
                    .as_ref()
                    .map(|incident| incident.incident_id.clone()),
            );
            inner.cleanup_retry_count = inner.cleanup_retry_count.saturating_add(1);
            inner.next_cleanup_attempt_at =
                Some(Instant::now() + recovery_retry_delay(inner.cleanup_retry_count));
            pending
        };
        let (person_id, identity_epoch, worker_generation, recovery, incident_id) = pending;
        let _profile = match self.try_normal_profile_read(&person_id) {
            Ok(profile) => profile,
            Err("beichen.profile_transition" | "beichen.not_ready") => return Ok(()),
            Err(code) => return Err(code),
        };
        {
            let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            let active_matches = inner.active.as_ref().is_some_and(|active| {
                active.person_id == person_id
                    && active.identity_epoch == identity_epoch
                    && active.worker_generation == worker_generation
                    && !active.repair_mode
            });
            let incident_matches = match incident_id.as_deref() {
                Some(expected) => inner.incident.as_ref().is_some_and(|incident| {
                    incident.person_id == person_id
                        && incident.incident_id == expected
                        && incident.diagnostic_code == "beichen.recovery_cleanup_pending"
                }),
                None => inner.incident.is_none(),
            };
            if inner.lifecycle != DesktopBeichenLifecycle::NormalReady
                || inner.diagnostic_code.as_deref() != Some("beichen.recovery_cleanup_pending")
                || !active_matches
                || !incident_matches
            {
                return Ok(());
            }
        }
        if recovery
            .cleanup_after_stable_normal(incident_id.as_deref())
            .is_err()
        {
            return Ok(());
        }
        let mut inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        if inner.active.as_ref().is_some_and(|active| {
            active.person_id == person_id
                && active.identity_epoch == identity_epoch
                && active.worker_generation == worker_generation
                && !active.repair_mode
        }) {
            inner.diagnostic_code = None;
            if incident_id.as_deref()
                == inner
                    .incident
                    .as_ref()
                    .map(|incident| incident.incident_id.as_str())
            {
                inner.incident = None;
            }
            inner.cleanup_retry_count = 0;
            inner.next_cleanup_attempt_at = None;
        }
        Ok(())
    }

    /// Reads only the desktop supervisor and in-flight request bookkeeping. It
    /// does not contact, start, maintain, or otherwise mutate the sidecar.
    pub(crate) fn process_presence_snapshot(
        &self,
    ) -> Result<Option<DesktopBeichenProcessPresence>, &'static str> {
        let (phase, health) = match self.inner.try_lock() {
            Ok(inner) => match inner.active.as_ref() {
                Some(active) => match active.manager.try_lock() {
                    Ok(manager) => {
                        let snapshot = manager.snapshot();
                        (snapshot.phase, snapshot.health)
                    }
                    Err(TryLockError::WouldBlock) => return Ok(None),
                    Err(TryLockError::Poisoned(_)) => {
                        return Err("beichen.state_unavailable");
                    }
                },
                None => (ProcessPhase::Stopped, ProcessHealth::NotApplicable),
            },
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
        };
        let conversation_active = match self.cancellations.try_lock() {
            Ok(cancellations) => !cancellations.is_empty(),
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
        };
        Ok(Some(DesktopBeichenProcessPresence {
            phase,
            health,
            conversation_active,
        }))
    }

    pub fn begin_conversation(
        &self,
        request_id: &str,
        person_id: &str,
        repair_mode: bool,
    ) -> Result<Arc<AtomicBool>, &'static str> {
        self.enqueue_conversation(request_id, person_id, repair_mode, None)
    }

    pub(crate) fn begin_vision_poll_conversation(
        &self,
        request_id: &str,
        person_id: &str,
        expected_generation: u64,
    ) -> Result<Arc<AtomicBool>, &'static str> {
        self.enqueue_conversation(request_id, person_id, false, Some(expected_generation))
    }

    fn enqueue_conversation(
        &self,
        request_id: &str,
        person_id: &str,
        repair_mode: bool,
        expected_generation: Option<u64>,
    ) -> Result<Arc<AtomicBool>, &'static str> {
        let (mut cancellations, lease) =
            self.prepare_conversation_lease(request_id, person_id, repair_mode)?;
        if expected_generation.is_some_and(|generation| lease.worker_generation != generation) {
            return Err("vision_control.session_ended");
        }
        let cancellation = lease.cancellation.clone();
        self.conversation_admission.enqueue(request_id)?;
        if cancellations.insert(request_id.to_owned(), lease).is_some() {
            self.conversation_admission.finish(request_id);
            return Err("beichen.request_duplicate");
        }
        Ok(cancellation)
    }

    pub(crate) fn validate_native_attachment_session(
        &self, person_id: &str, workspace_id: &str, session_id: &str, trace: TraceContext,
    ) -> Result<(), &'static str> {
        let _profile = self.native_session_profile(person_id)?;
        let result = self.exchange_native_session(person_id, workspace_id, "conversation.session_admit",
            trace, json!({"session_id": session_id}))?;
        if result != json!({"admitted": true}) { return Err("beichen.conversation_session_response_invalid"); }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_native_session_conversation(
        &self,
        request_id: &str,
        person_id: &str,
        source_workspace_id: &str,
        trace: TraceContext,
        payload: &Value,
        created_at_unix_ms: u64,
        durable: bool,
    ) -> Result<(Option<Arc<AtomicBool>>, DurableAdmission), &'static str> {
        let session_id = payload.get("session_id").and_then(Value::as_str)
            .ok_or("beichen.conversation_session_invalid")?;
        if payload.get("workspace_id").and_then(Value::as_str) != Some(source_workspace_id)
            || payload.get("actor_id").and_then(Value::as_str) != Some(person_id)
        {
            return Err("beichen.conversation_session_denied");
        }
        let _profile = self.native_session_profile(person_id)?;
        let _admission = self.try_native_session_admission()?;
        if durable {
            match self.conversation_admission.reconcile_durable(request_id, person_id, false, payload) {
                Ok(admission) => return Ok((None, admission)),
                Err("beichen.request_not_found") => {}
                Err(code) => return Err(code),
            }
        }
        let result = self.exchange_native_session(
            person_id, source_workspace_id, "conversation.session_admit", trace.clone(),
            json!({"session_id": session_id}),
        )?;
        if result != json!({"admitted": true}) {
            return Err("beichen.conversation_session_response_invalid");
        }
        // Closing uses the same gate. Once the FIFO accepts this immutable
        // payload, execution/recovery must not re-admit it against newer state.
        if durable {
            self.begin_durable_conversation(
                request_id, person_id, false, trace, payload.clone(), created_at_unix_ms,
            )
        } else {
            self.begin_conversation(request_id, person_id, false)
                .map(|cancellation| (Some(cancellation), DurableAdmission::Enqueued))
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn begin_durable_conversation(
        &self,
        request_id: &str,
        person_id: &str,
        repair_mode: bool,
        trace: TraceContext,
        payload: Value,
        created_at_unix_ms: u64,
    ) -> Result<(Option<Arc<AtomicBool>>, DurableAdmission), &'static str> {
        let (mut cancellations, lease) =
            match self.prepare_conversation_lease(request_id, person_id, repair_mode) {
                Ok(prepared) => prepared,
                Err("beichen.request_duplicate") => {
                    let admission = self.conversation_admission.reconcile_durable(
                        request_id,
                        person_id,
                        repair_mode,
                        &payload,
                    )?;
                    return Ok((None, admission));
                }
                Err(code) => return Err(code),
            };
        let record = DurableConversationRecord {
            request_id: request_id.to_owned(),
            person_id: person_id.to_owned(),
            identity_epoch: lease.identity_epoch,
            worker_generation: lease.worker_generation,
            repair_mode,
            trace,
            payload,
            created_at_unix_ms,
        };
        let cancellation = lease.cancellation.clone();
        let admission = self.conversation_admission.enqueue_durable(&record)?;
        if admission == DurableAdmission::Existing {
            return Ok((None, admission));
        }
        if cancellations.insert(request_id.to_owned(), lease).is_some() {
            self.conversation_admission.finish(request_id);
            return Err("beichen.request_duplicate");
        }
        Ok((Some(cancellation), admission))
    }

    pub(crate) fn recover_repair_conversations(
        &self,
        person_id: &str,
    ) -> Result<(Vec<RecoveredConversation<'_>>, bool), &'static str> {
        self.prepare_recovered_conversations(|| self.conversation_admission.recover_repair(person_id))
    }

    #[cfg(test)]
    fn recover_durable_conversations(
        &self,
    ) -> Result<(Vec<RecoveredConversation<'_>>, bool), &'static str> {
        self.prepare_recovered_conversations(|| self.conversation_admission.recover())
    }

    fn prepare_recovered_conversations(
        &self,
        load_records: impl FnOnce() -> Result<Vec<DurableConversationRecord>, &'static str>,
    ) -> Result<(Vec<RecoveredConversation<'_>>, bool), &'static str> {
        let mut recovered = Vec::new();
        let mut complete = true;
        let mut notices = Vec::new();
        let batch = (|| {
            // Ingress and native reset take cancellations before the FIFO, too.
            // Keep unleased recovery slots from being replaced until this batch
            // is prepared or rolled back. Prepared leases drop outside this lock.
            let _priority = BeichenBusinessIntent::new(&self.observation_business_waiters);
            let mut cancellations = self
                .cancellations
                .lock()
                .map_err(|_| "beichen.state_unavailable")?;
            let mut records = load_records()?.into_iter();
            while let Some(mut record) = records.next() {
                let prepared = self
                    .conversation_lease_under_admission(
                        &cancellations,
                        &record.request_id,
                        &record.person_id,
                        record.repair_mode,
                    )
                    .and_then(|lease| {
                        if record.identity_epoch != 0
                            && record.identity_epoch != lease.identity_epoch
                        {
                            return Err("beichen.request_owner_mismatch");
                        }
                        Ok(lease)
                    });
                match prepared {
                    Ok(lease) => {
                        // A process generation is ephemeral. The same authenticated
                        // owner can resume in a new generation after restart.
                        record.identity_epoch = lease.identity_epoch;
                        record.worker_generation = lease.worker_generation;
                        let cancellation = lease.cancellation.clone();
                        let previous = cancellations.insert(record.request_id.clone(), lease);
                        debug_assert!(previous.is_none());
                        recovered.push(RecoveredConversation {
                            state: self,
                            record: Some(record),
                            cancellation,
                        });
                    }
                    Err(code @ "beichen.request_owner_mismatch") => {
                        if let Err(error) = self
                            .conversation_admission
                            .quarantine(&record.request_id, code)
                        {
                            for unleased in std::iter::once(record).chain(records) {
                                self.conversation_admission
                                    .defer_recovered(&unleased.request_id);
                            }
                            return Err(error);
                        }
                        notices.push(("QUARANTINED", record.request_id, code));
                    }
                    Err(code) => {
                        complete = false;
                        self.conversation_admission.defer_recovered(&record.request_id);
                        notices.push(("DEFERRED", record.request_id, code));
                    }
                }
            }
            Ok(())
        })();
        for (status, request_id, code) in notices {
            eprintln!("YICHEN-BEICHEN-CONVERSATION-RECOVERY-{status}:{request_id}:{code}");
        }
        batch?;
        Ok((recovered, complete))
    }

    fn release_conversation_lease(
        &self,
        request_id: &str,
        cancellation: &Arc<AtomicBool>,
        committed: bool,
    ) {
        let mut cancellations = match self.cancellations.lock() {
            Ok(cancellations) => cancellations,
            Err(poisoned) => {
                self.cancellations.clear_poison();
                poisoned.into_inner()
            }
        };
        if cancellations
            .get(request_id)
            .is_none_or(|lease| !Arc::ptr_eq(&lease.cancellation, cancellation))
        {
            return;
        }
        cancellations.remove(request_id);
        if committed {
            self.conversation_admission.finish(request_id);
        } else {
            self.conversation_admission.defer_recovered(request_id);
        }
    }

    fn prepare_conversation_lease<'a>(
        &'a self,
        request_id: &str,
        person_id: &str,
        repair_mode: bool,
    ) -> Result<PreparedConversationLease<'a>, &'static str> {
        let _priority = BeichenBusinessIntent::new(&self.observation_business_waiters);
        let cancellations = self
            .cancellations
            .lock()
            .map_err(|_| "beichen.state_unavailable")?;
        let lease = self.conversation_lease_under_admission(
            &cancellations,
            request_id,
            person_id,
            repair_mode,
        )?;
        Ok((cancellations, lease))
    }

    fn conversation_lease_under_admission(
        &self,
        cancellations: &BeichenCancellationGuard<'_>,
        request_id: &str,
        person_id: &str,
        repair_mode: bool,
    ) -> Result<BeichenCancellationLease, &'static str> {
        if cancellations.contains_key(request_id) {
            return Err("beichen.request_duplicate");
        }
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        let owner = inner
            .desired_owner
            .as_ref()
            .filter(|owner| owner.person_id == person_id)
            .ok_or("beichen.identity_owner_mismatch")?;
        if (repair_mode && inner.lifecycle != DesktopBeichenLifecycle::RepairReady)
            || (!repair_mode && inner.lifecycle != DesktopBeichenLifecycle::NormalReady)
        {
            return Err("beichen.not_ready");
        }
        let active = inner
            .active
            .as_ref()
            .filter(|active| {
                Self::active_matches_owner(active, owner) && active.repair_mode == repair_mode
            })
            .ok_or("beichen.not_ready")?;
        let manager = active.manager.clone();
        match manager.try_lock() {
            Ok(manager) if manager.readiness() != BeichenReadiness::RuntimeReady => {
                return Err("beichen.not_ready");
            }
            Ok(_) | Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
        }
        Ok(BeichenCancellationLease {
            person_id: owner.person_id.clone(),
            identity_epoch: owner.identity_epoch,
            worker_generation: active.worker_generation,
            repair_mode,
            manager,
            cancellation: Arc::new(AtomicBool::new(false)),
            kind: BeichenOperationKind::Conversation,
            admitted_at: Instant::now(),
        })
    }

    fn begin_private_operation(
        &self,
        request_id: &str,
        person_id: &str,
        repair_mode: bool,
    ) -> Result<Arc<AtomicBool>, &'static str> {
        self.begin_private_operation_with_state_policy(request_id, person_id, repair_mode, false, None)
            .map_err(PrivateOperationAdmissionError::code)
    }

    fn try_begin_private_operation(
        &self,
        request_id: &str,
        person_id: &str,
        repair_mode: bool,
    ) -> Result<Arc<AtomicBool>, &'static str> {
        self.begin_private_operation_with_state_policy(request_id, person_id, repair_mode, true, None)
            .map_err(PrivateOperationAdmissionError::code)
    }

    fn begin_private_operation_with_state_policy(
        &self,
        request_id: &str,
        person_id: &str,
        repair_mode: bool,
        fail_fast_on_state_contention: bool,
        expected_worker: Option<&SequenceMonitoringWorker>,
    ) -> Result<Arc<AtomicBool>, PrivateOperationAdmissionError> {
        let _priority = BeichenBusinessIntent::new(&self.observation_business_waiters);
        let mut cancellations = if expected_worker.is_some() {
            self.cancellations.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => PrivateOperationAdmissionError::Busy("beichen.admission.cancellation_registry_mutex"),
                TryLockError::Poisoned(_) => "beichen.state_unavailable".into(),
            })?
        } else {
            self.cancellations.lock().map_err(|_| "beichen.state_unavailable")?
        };
        let inner = if fail_fast_on_state_contention {
            self.inner.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => PrivateOperationAdmissionError::Busy("beichen.admission.desktop_state_mutex"),
                TryLockError::Poisoned(_) => "beichen.state_unavailable".into(),
            })?
        } else {
            self.inner.lock().map_err(|_| "beichen.state_unavailable")?
        };
        let owner = inner
            .desired_owner
            .as_ref()
            .filter(|owner| owner.person_id == person_id)
            .ok_or("beichen.identity_owner_mismatch")?;
        if (repair_mode && inner.lifecycle != DesktopBeichenLifecycle::RepairReady)
            || (!repair_mode && inner.lifecycle != DesktopBeichenLifecycle::NormalReady)
        {
            return Err((if repair_mode {
                "beichen.repair_mode_required"
            } else {
                "beichen.not_ready"
            }).into());
        }
        let active = inner
            .active
            .as_ref()
            .filter(|active| {
                Self::active_matches_owner(active, owner) && active.repair_mode == repair_mode
            })
            .ok_or(if repair_mode {
                "beichen.repair_mode_required"
            } else {
                "beichen.not_ready"
            })?;
        if expected_worker.is_some_and(|worker| {
            worker.identity_epoch != owner.identity_epoch
                || worker.generation != active.worker_generation
                || !Arc::ptr_eq(&worker.manager, &active.manager)
        }) {
            return Err("beichen.request_owner_mismatch".into());
        }
        // Late completions still own their map entries, but only work for the
        // published worker can block this worker's exclusive operations.
        if cancellations.values().any(|lease| lease.matches_worker(active)) {
            return Err(PrivateOperationAdmissionError::Busy("beichen.admission.matching_live_lease"));
        }
        if cancellations.contains_key(request_id) {
            return Err("beichen.request_duplicate".into());
        }
        let manager = active.manager.clone();
        if manager
            .try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => PrivateOperationAdmissionError::Busy("beichen.admission.sidecar_manager_mutex"),
                TryLockError::Poisoned(_) => "beichen.state_unavailable".into(),
            })?
            .readiness()
            != BeichenReadiness::RuntimeReady
        {
            return Err((if repair_mode {
                "beichen.repair_mode_required"
            } else {
                "beichen.not_ready"
            }).into());
        }
        let cancellation = Arc::new(AtomicBool::new(false));
        cancellations.insert(
            request_id.to_owned(),
            BeichenCancellationLease {
                person_id: owner.person_id.clone(),
                identity_epoch: owner.identity_epoch,
                worker_generation: active.worker_generation,
                repair_mode,
                manager,
                cancellation: cancellation.clone(),
                kind: BeichenOperationKind::Private,
                admitted_at: Instant::now(),
            },
        );
        Ok(cancellation)
    }

    fn begin_sequence_monitoring_snapshot(
        &self,
        request_id: &str,
        person_id: &str,
        worker: &SequenceMonitoringWorker,
        trace: &TraceContext,
    ) -> Result<Arc<AtomicBool>, &'static str> {
        const ADMISSION_WINDOW: Duration = Duration::from_millis(150);
        const RETRY_INTERVAL: Duration = Duration::from_millis(15);
        let started = Instant::now();
        let deadline = started + ADMISSION_WINDOW;
        let mut reported = None;
        loop {
            let attempt = self.begin_private_operation_with_state_policy(
                request_id, person_id, false, true, Some(worker),
            );
            let Err(PrivateOperationAdmissionError::Busy(reason)) = attempt else {
                return attempt.map_err(PrivateOperationAdmissionError::code);
            };
            if reported != Some(reason) {
                crate::interconnect_debug::record_correlated(
                    "beichen.sequence.monitoring.admission_busy",
                    Some(reason),
                    started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
                    None, None, Some(&trace.trace_id), None,
                );
                reported = Some(reason);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("beichen.operation_busy");
            }
            // No operation lease, state lock or sidecar request exists while waiting.
            std::thread::sleep(remaining.min(RETRY_INTERVAL));
            if Instant::now() >= deadline {
                return Err("beichen.operation_busy");
            }
        }
    }

    fn operation_lease(
        &self,
        request_id: &str,
        cancellation: &Arc<AtomicBool>,
    ) -> Result<BeichenCancellationLease, &'static str> {
        let cancellations = self
            .cancellations
            .lock()
            .map_err(|_| "beichen.state_unavailable")?;
        let lease = cancellations
            .get(request_id)
            .ok_or("beichen.request_not_found")?;
        if !Arc::ptr_eq(&lease.cancellation, cancellation) {
            return Err("beichen.request_owner_mismatch");
        }
        Ok(lease.clone())
    }

    fn operation_owner_is_current(
        &self,
        lease: &BeichenCancellationLease,
    ) -> Result<(), &'static str> {
        if lease.cancellation.load(Ordering::Acquire) {
            return Err("beichen.request_cancelled");
        }
        self.operation_identity_is_current(lease)
    }

    fn operation_identity_is_current(
        &self,
        lease: &BeichenCancellationLease,
    ) -> Result<(), &'static str> {
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        let owner = inner
            .desired_owner
            .as_ref()
            .ok_or("beichen.request_owner_mismatch")?;
        let active = inner
            .active
            .as_ref()
            .ok_or("beichen.request_owner_mismatch")?;
        if owner.person_id != lease.person_id
            || owner.identity_epoch != lease.identity_epoch
            || !lease.matches_worker(active)
        {
            return Err("beichen.request_owner_mismatch");
        }
        Ok(())
    }

    fn finish_operation(&self, request_id: &str, cancellation: &Arc<AtomicBool>) {
        self.release_conversation_lease(request_id, cancellation, true);
    }

    pub fn run_conversation(
        &self,
        input: BeichenConversationRunInput,
        on_admitted: impl FnOnce(),
        on_event: impl FnMut(BeichenStreamEvent),
        on_terminal: impl FnOnce(&Result<serde_json::Value, String>) -> Result<(), &'static str>,
    ) -> Result<serde_json::Value, String> {
        self.run_conversation_with_local_attachments(input, None, None, false, None,
            on_admitted, on_event, |_| {}, on_terminal)
    }

    #[expect(clippy::too_many_arguments, reason = "Share the managed conversation lifecycle without sharing IPC authority")]
    pub(crate) fn run_conversation_with_local_attachments(
        &self,
        input: BeichenConversationRunInput,
        local_attachments: Option<BeichenLocalAttachmentGateway>,
        native_browser_identity: Option<(tauri::AppHandle, crate::auth::AuthenticatedInterconnectScope)>,
        host_command_operator: bool,
        vision_poll: Option<(tauri::AppHandle, crate::vision_poll::VisionPollRunBinding)>,
        on_admitted: impl FnOnce(),
        mut on_event: impl FnMut(BeichenStreamEvent),
        mut on_visible_text: impl FnMut(VisibleTextSnapshot),
        on_terminal: impl FnOnce(&Result<serde_json::Value, String>) -> Result<(), &'static str>,
    ) -> Result<serde_json::Value, String> {
        let BeichenConversationRunInput {
            request_id,
            trace,
            payload,
            visibility,
            cancellation,
        } = input;
        let mut operation = ConversationOperationGuard {
            state: self,
            request_id: &request_id,
            cancellation: &cancellation,
            committed: false,
        };
        let _avatar_run = vision_poll.is_none()
            .then(|| self.ai_avatar_control.bind_run(&trace.trace_id, &cancellation))
            .transpose().map_err(str::to_owned)?;
        let mut next_event_sequence = 0;
        let mut emit_current_event = |event: BeichenStreamEvent| {
            if !cancellation.load(Ordering::Acquire) && !is_visible_text_frame(&event.payload) {
                on_event(logical_conversation_stream_event(
                    event,
                    &mut next_event_sequence,
                ));
            }
        };
        let result = run_conversation_panic_boundary(|| -> Result<serde_json::Value, String> {
            if cancellation.load(Ordering::Acquire) {
                return Err("beichen.request_cancelled".to_owned());
            }
            let lease = self.operation_lease(&request_id, &cancellation)?;
            if let Some((app, observer)) = &vision_poll {
                if host_command_operator || native_browser_identity.is_some() || local_attachments.is_some()
                    || lease.repair_mode || observer.generation() != lease.worker_generation
                {
                    return Err("vision_control.poll_scope_invalid".to_owned());
                }
                observer.check_current(app)?;
            }
            let mut on_admitted = Some(on_admitted);
            let actor_external_id = payload
                .get("actor_id")
                .and_then(Value::as_str)
                .ok_or("beichen.conversation_request_invalid")?
                .to_owned();
            if actor_external_id != lease.person_id {
                return Err("beichen.identity_owner_mismatch".to_owned());
            }
            self.operation_owner_is_current(&lease)?;
            if lease
                .manager
                .lock()
                .map_err(|_| "beichen.state_unavailable")?
                .readiness()
                != BeichenReadiness::RuntimeReady
            {
                return Err("beichen.not_ready".to_owned());
            }
            // Catch while the guard is still in scope. This makes a panic from
            // the sidecar event callback an ordinary return from this block,
            // so dropping the manager guard does not poison the shared worker.
            let response = run_conversation_panic_boundary(|| {
                if lease.repair_mode {
                    self.conversation_admission
                        .wait_for_turn(&request_id, cancellation.as_ref())?;
                    if let Some(admitted) = on_admitted.take() {
                        admitted();
                    }
                    if visibility.is_some() {
                        return Err("beichen.repair_mode_restricted".to_owned());
                    }
                    let workspace_id = payload.get("workspace_id").and_then(Value::as_str)
                        .filter(|value| !value.is_empty()).ok_or("xingshi.repair.scope_unavailable")?.to_owned();
                    let session_id = payload.get("session_id").and_then(Value::as_str)
                        .filter(|value| !value.is_empty()).ok_or("xingshi.repair.scope_unavailable")?.to_owned();
                    let formal = self.xingshi_formal_gateway.lock().map_err(|_| "xingshi.repair.gateway_unavailable")?
                        .clone().ok_or("xingshi.repair.gateway_unavailable")?;
                    let native_epoch = formal.local_scope_epoch(&lease.person_id, &workspace_id)?;
                    let incident_id = self.inner.lock().map_err(|_| "beichen.state_unavailable")?.incident.as_ref()
                        .map(|incident|incident.incident_id.clone()).ok_or("xingshi.repair.incident_unavailable")?;
                    let binding = NativeRepairHostBinding { owner_id:lease.person_id.clone(),workspace_id,native_epoch,
                        identity_epoch:lease.identity_epoch,worker_generation:lease.worker_generation,incident_id,
                        session_id,operation_id:request_id.clone() };
                    self.validate_repair_host_binding(&binding)?;
                    let mut manager = lease.manager.lock().map_err(|_| "beichen.state_unavailable")?;
                    manager
                        .execute_request_with_host_gateway(
                            request_id.clone(),
                            "conversation.send".to_owned(),
                            trace,
                            payload,
                            cancellation.as_ref(),
                            (&mut emit_current_event, |host_request| {
                                self.validate_repair_host_binding(&binding).map_err(str::to_owned)?;
                                if host_request.parent_request_id != binding.operation_id
                                    || !matches!(host_request.operation.as_str(), "xingshi.backup.reference" | "xingshi.repair.owner") {
                                    return Err("xingshi.repair.operation_denied".to_owned());
                                }
                                let result = formal.repair_host_request(&binding, host_request).map_err(str::to_owned)?;
                                self.validate_repair_host_binding(&binding).map_err(str::to_owned)?;
                                Ok(result)
                            }),
                        )
                        .map_err(|error| stable_request_error_code(&error))
                } else {
                    let visibility = visibility
                        .as_ref()
                        .ok_or("beichen.conversation_request_invalid")?;
                    let native_principal_id = payload
                        .get("native_principal_id")
                        .and_then(Value::as_str)
                        .filter(|value| valid_native_principal_id(value))
                        .ok_or("beichen.conversation_request_invalid".to_owned())?
                        .to_owned();
                    let computer_use_origin = crate::beichen_computer_use::NativeRunOrigin::from_local_conversation(
                        &payload,
                        host_command_operator && vision_poll.is_none()
                            && crate::beichen_computer_use::available_to_native_conversation(visibility),
                    );
                    let trusted_cognition_context = TrustedCognitionContext::new(
                        "native.interaction.main".to_owned(),
                        "native-default".to_owned(),
                        native_principal_id.clone(),
                        payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .ok_or("beichen.conversation_request_invalid")?
                            .to_owned(),
                    );
                    let desktop_scope = TrustedDesktopRouteScope {
                        owner_id: actor_external_id,
                        principal_id: native_principal_id,
                        workspace_id: visibility.workspace_id.clone(),
                        session_id: trusted_cognition_context.session_id.clone(),
                        worker_generation: lease.worker_generation,
                    };
                    let mut payload = bind_native_host_scope(
                        payload, &desktop_scope, host_command_operator, vision_poll.is_some(),
                    ).map_err(str::to_owned)?;
                    // Only the authenticated main-renderer send opts in. This
                    // flag is not part of IPC requests or persisted ingress.
                    let stream_visible_text = host_command_operator && native_browser_identity.is_some()
                        && vision_poll.is_none()
                        && payload.pointer("/interaction_response/decision").and_then(Value::as_str) != Some("cancelled");
                    if stream_visible_text {
                        payload[VISIBLE_TEXT_OPT_IN] = Value::Bool(true);
                    }
                    payload
                        .as_object_mut()
                        .ok_or("beichen.conversation_request_invalid".to_owned())?
                        .insert(
                            "history_workspace_id".to_owned(),
                            Value::String(DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID.to_owned()),
                        );
                    // Connector ingress uses this fallback for the ordinary desktop conversation.
                    // An observer's alert has its own per-request scope below.
                    if vision_poll.is_none() {
                        *self
                            .current_desktop_outbound_scope
                            .lock()
                            .map_err(|_| "beichen.state_unavailable".to_owned())? =
                            Some(desktop_scope.clone());
                    }
                    let trace_id = trace.trace_id.clone();
                    let gateway = Arc::clone(&self.tool_gateway);
                    let reader = Arc::clone(&self.xingshi_cognition_reader);
                    let diagnostics = Arc::clone(&self.cognition_chain_diagnostics);
                    let formal = Arc::clone(&self.xingshi_formal_gateway);
                    let outbound = Arc::clone(&self.desktop_outbound_sink);
                    let registry = Arc::clone(&self.capability_registry_prompt);
                    let delivery_path = self.workbench_delivery_store_path.clone();
                    let visibility = visibility.clone();
                    let sync = Arc::clone(&self.formal_memory_read_sync);
                    let person_id = lease.person_id.clone();
                    let authority_id = request_id.clone();
                    let authority_trace = trace.clone();
                    let rpc_cancelled = AtomicBool::new(false);
                    if let Some((app, identity)) = native_browser_identity.as_ref() {
                        use tauri::Manager;
                        app.state::<crate::auth::DesktopIdentityState>()
                            .check_interconnect_scope(identity).map_err(str::to_owned)?;
                    }
                    let retire_browser_run;
                    let mut retire_computer_use: Option<crate::beichen_computer_use::RunRetirement>;
                    let submitted = {
                        let mut manager = lease
                            .manager
                            .lock()
                            .map_err(|_| "beichen.state_unavailable")?;
                        if let Some((app, observer)) = &vision_poll {
                            observer.check_current(app)?;
                        }
                        let (native_browser, retirement) = native_browser_identity.as_ref().map(|(app, identity)| {
                            if identity.native.owner_person_id != desktop_scope.owner_id
                                || identity.native.native_principal_id != desktop_scope.principal_id
                                || identity.native.personal_workspace_id != desktop_scope.workspace_id
                            {
                                return Err("browser_service.beichen_conversation_scope_required");
                            }
                            NativeBeichenBrowserRun::new(
                                app.clone(), identity.clone(), &desktop_scope.session_id, desktop_scope.worker_generation,
                                request_id.clone(), manager.worker_generation_witness(), Arc::clone(&cancellation),
                            )
                        }).transpose().map_err(str::to_owned)?.unzip();
                        retire_browser_run = retirement;
                        let control_identity = native_browser_identity.clone();
                        let control_witness = manager.worker_generation_witness();
                        let control_cancelled = Arc::clone(&cancellation);
                        let control_session = desktop_scope.session_id.clone();
                        let outbound_observer = vision_poll.clone();
                        let observer_outbound_scope = outbound_observer.as_ref().map(|_| TrustedCognitionContext::new(
                            "native.interaction.main".to_owned(), "native-default".to_owned(),
                            desktop_scope.owner_id.clone(), desktop_scope.session_id.clone(),
                        ));
                        let (computer_use, retirement) = control_identity.as_ref()
                            .zip(computer_use_origin)
                            .and_then(|((app, identity), origin)| crate::beichen_computer_use::NativeRun::bind(
                                app.clone(), identity.clone(), &control_session, desktop_scope.worker_generation,
                                &request_id, manager.worker_generation_witness(), Arc::clone(&cancellation), origin,
                            )).unzip();
                        retire_computer_use = retirement;
                        manager
                            .register_conversation_host_request_handler(
                                request_id.clone(),
                                move |host_request| {
                                    if host_request.parent_request_id != authority_id {
                                        return Err("beichen.host_request_scope_mismatch".to_owned());
                                    }
                                    if let Some((app, observer)) = &outbound_observer {
                                        let current_worker = || control_witness.is_current()
                                            && !control_cancelled.load(Ordering::Acquire);
                                        match host_request.operation.as_str() {
                                            DESKTOP_OUTBOUND_PUBLISH_OPERATION => {
                                                return observer.with_current(app, || {
                                                    if !current_worker() {
                                                        return Err("vision_control.session_ended");
                                                    }
                                                    publish_desktop_outbound(&outbound, &visibility,
                                                        observer_outbound_scope.as_ref(), &trace_id, &host_request.payload)
                                                }).map_err(str::to_owned);
                                            }
                                            // Prompt identity and permission projection are read-only
                                            // and still validated below against the exact parent scope.
                                            XINGSHI_IDENTITY_RESOLVE_OPERATION | BEICHEN_GOVERNANCE_PROJECT_OPERATION => {
                                                if !current_worker() {
                                                    return Err("vision_control.session_ended".to_owned());
                                                }
                                                observer.check_current(app).map_err(str::to_owned)?;
                                            }
                                            _ => return Err("vision_control.poll_host_operation_denied".to_owned()),
                                        }
                                    }
                                    if host_request.operation == "beichen.engineering.host_command_operator" {
                                        use tauri::Manager;
                                        let allowed = host_command_operator && host_request.payload == json!({})
                                            && control_identity.as_ref().is_some_and(|(app, identity)| {
                                                app.state::<crate::auth::DesktopIdentityState>()
                                                    .check_interconnect_scope(identity).is_ok()
                                            })
                                            && control_witness.is_current()
                                            && !control_cancelled.load(Ordering::Acquire);
                                        return Ok(json!({"allowed": allowed}));
                                    }
                                    if host_request.operation == "beichen.project_skill.files" {
                                        use tauri::Manager;
                                        let (app, identity) = control_identity.as_ref().ok_or("project_skill.denied")?;
                                        return app.state::<crate::llm_workbench::DesktopLlmWorkbenchState>()
                                            .beichen_project_skill_read(app, identity, &control_witness, &control_cancelled,
                                                host_request.payload.clone()).map_err(str::to_owned);
                                    }
                                    if host_request.operation == crate::llm_workbench::BEICHEN_CONTROL_GATEWAY {
                                        use tauri::Manager;
                                        let (app, identity) = control_identity.as_ref()
                                            .ok_or("conversation.framework.beichen_control_denied")?;
                                        let core_reader = Arc::clone(&reader);
                                        let core_context = trusted_cognition_context.clone();
                                        let core_person = identity.native.owner_person_id.clone();
                                        let core_workspace = identity.native.personal_workspace_id.clone();
                                        return app.state::<crate::llm_workbench::DesktopLlmWorkbenchState>()
                                            .beichen_conversation_control(app, identity, &control_witness,
                                                Arc::clone(&control_cancelled), &control_session, host_command_operator,
                                                &delivery_path, host_request.payload.clone(),
                                                move |proof, reload| host_command_operator && workbench_core_approval_is_current(
                                                    &core_reader, &core_person, &core_workspace, &core_context, proof, reload))
                                            .map_err(str::to_owned);
                                    }
                                    if matches!(host_request.operation.as_str(), "beichen.browser.document.status" | "beichen.browser.document.offer_receipt"
                                        | "beichen.browser.document.stage" | "beichen.browser.document.commit") {
                                        return native_browser.as_ref().ok_or("browser.document_scope_denied".to_owned())?
                                            .local_document_offer(host_request).map_err(str::to_owned);
                                    }
                                    if host_request.operation == crate::browser_service::public_read::OPERATION {
                                        return native_browser.as_ref().ok_or(crate::browser_service::public_read::SCOPE_DENIED)?
                                            .local_public_read(host_request, host_command_operator).map_err(str::to_owned);
                                    }
                                    if host_request.operation == crate::browser_service::public_read::POLICY_OPERATION {
                                        return native_browser.as_ref().ok_or(crate::browser_service::public_read::SCOPE_DENIED)?
                                            .local_public_read_policy(host_request, host_command_operator).map_err(str::to_owned);
                                    }
                                    if host_request.operation == crate::browser_service::public_read::MEDIA_POLICY_OPERATION {
                                        return native_browser.as_ref().ok_or(crate::browser_service::public_read::SCOPE_DENIED)?
                                            .local_public_media_policy(host_request, host_command_operator).map_err(str::to_owned);
                                    }
                                    if host_request.operation == "beichen.local_attachment.read_note_range" {
                                        if control_cancelled.load(Ordering::Acquire) || !control_witness.is_current() {
                                            return Err("beichen.attachment_unavailable".to_owned());
                                        }
                                        let read = local_attachments.as_ref().ok_or("beichen.attachment_unavailable")?;
                                        let result = read(host_request).map_err(str::to_owned)?;
                                        if control_cancelled.load(Ordering::Acquire) || !control_witness.is_current() {
                                            return Err("beichen.attachment_unavailable".to_owned());
                                        }
                                        return Ok(result);
                                    }
                                    if matches!(host_request.operation.as_str(),
                                        "beichen.local_attachment.describe" | "beichen.local_attachment.read_text") {
                                        let read = local_attachments.as_ref().ok_or_else(|| "beichen.attachment_unavailable".to_owned())?;
                                        return read(host_request).map_err(str::to_owned);
                                    }
                                    synchronize_formal_memory_read(
                                        &sync,
                                        &person_id,
                                        &authority_id,
                                        &authority_trace,
                                        &host_request.operation,
                                        &host_request.payload,
                                    )?;
                                    crate::beichen_computer_use::with_native_run(computer_use.as_ref(), ||
                                        with_native_beichen_browser(native_browser.as_ref(), || dispatch_host_gateway(
                                        &gateway,
                                        &reader,
                                        diagnostics.as_ref(),
                                        &formal,
                                        &outbound,
                                        &visibility,
                                        Some(&trusted_cognition_context),
                                        Some(&trusted_cognition_context),
                                        &|| registry.lock().ok().and_then(|value| value.clone()),
                                        &trace_id,
                                        &delivery_path,
                                        host_request,
                                    )))
                                    .map_err(str::to_owned)
                                },
                            )
                            .map_err(|error| stable_request_error_code(&error))?;
                        manager
                            .execute_request(
                                request_id.clone(),
                                "conversation.submit".to_owned(),
                                trace.clone(),
                                payload,
                                &rpc_cancelled,
                                &mut emit_current_event,
                            )
                            .map_err(|error| stable_request_error_code(&error))
                    };
                    let mut visible_text = stream_visible_text.then(|| VisibleTextStream::new(&request_id));
                    let mut pending_native_input = None;
                    let mut duplicate_run = false;
                    let result = (|| {
                        let submitted = submitted?;
                        if submitted.get("run_id").and_then(Value::as_str).is_none()
                            && submitted.get("status").and_then(Value::as_str) != Some("preparing")
                        {
                            return Ok(submitted);
                        }
                        if submitted["duplicate"] == true { visible_text = None; duplicate_run = true; }
                        if let Some(stream) = &mut visible_text { stream.bind_run(&submitted); }
                        let mut sequence = 0_u64;
                        loop {
                            // Cancellation belongs to this Run, not the shared transport.
                            self.operation_identity_is_current(&lease)?;
                            if let Some((app, observer)) = &vision_poll
                                && observer.check_current(app).is_err()
                            {
                                cancellation.store(true, Ordering::Release);
                            }
                            sequence += 1;
                            let mut events = Vec::new();
                            let result = {
                                let mut manager = lease
                                    .manager
                                    .lock()
                                    .map_err(|_| "beichen.state_unavailable")?;
                                manager.execute_request(format!("{request_id}:poll:{sequence}"),
                                    "conversation.poll".to_owned(), trace.clone(),
                                    json!({"request_id": request_id, "cancelled": cancellation.load(Ordering::Acquire)}),
                                    &rpc_cancelled, |event| events.push(event))
                                    .map_err(|error| stable_request_error_code(&error))?
                            };
                            self.operation_identity_is_current(&lease)?;
                            let preparing =
                                result.get("status").and_then(Value::as_str) == Some("preparing");
                            let pending = preparing
                                || result.get("status").and_then(Value::as_str) == Some("pending");
                            let queued = result.get("current_status").and_then(Value::as_str)
                                == Some("queued");
                            if result["duplicate"] == true { visible_text = None; duplicate_run = true; }
                            if let Some(stream) = &mut visible_text { stream.bind_run(&result); }
                            if !preparing
                                && !queued
                                && result.get("run_id").and_then(Value::as_str).is_some()
                            {
                                if let Some(admitted) = on_admitted.take() {
                                    admitted();
                                }
                            }
                            let project_visible = pending && !preparing && !queued && !cancellation.load(Ordering::Acquire);
                            for event in events {
                                if is_visible_text_frame(&event.payload) {
                                    if project_visible && event.event == yichen_contracts::SidecarStreamEventKind::Delta
                                        && let Some(stream) = &mut visible_text
                                    {
                                        stream.accept(event.payload);
                                    }
                                    continue;
                                }
                                if event.event == yichen_contracts::SidecarStreamEventKind::Delta
                                    && event.payload["kind"] == "text"
                                    && let Some(text) = event.payload["text"].as_str()
                                    && let Some(stream) = &mut visible_text
                                {
                                    stream.confirmed_text(text);
                                }
                                if retire_computer_use.is_some() && !duplicate_run
                                    && event.event == yichen_contracts::SidecarStreamEventKind::Status
                                    && event.payload["kind"] == "input_request"
                                {
                                    pending_native_input = crate::sidecar_conversation_interaction(&event.payload).ok();
                                }
                                emit_current_event(event);
                            }
                            if project_visible && !cancellation.load(Ordering::Acquire)
                                && let Some(stream) = &mut visible_text
                            {
                                if let Some(snapshot) = stream.take_snapshot() {
                                    on_visible_text(snapshot);
                                }
                            }
                            if !pending {
                                return Ok(result);
                            }
                            std::thread::sleep(std::time::Duration::from_millis(50));
                        }
                    })();
                    // A cancelled or broken transport can prevent the sidecar
                    // reset frame from arriving. Remove its draft independently
                    // of the terminal inbox while the local authority is current.
                    if (cancellation.load(Ordering::Acquire) || !result.as_ref().is_ok_and(|value|
                        value["status"] == "completed" && value["completion_reason"] != "later_same_path_input"))
                        && let Some(stream) = &mut visible_text
                    {
                        stream.invalidate();
                        if let Some(snapshot) = stream.take_snapshot() { on_visible_text(snapshot); }
                    }
                    // A managed callback may still hold a clone after route removal.
                    if let (Ok(value), Some(retirement)) = (&result, retire_computer_use.as_mut()) {
                        if value["status"] == "completed" {
                            retirement.complete();
                        } else if !duplicate_run && value["status"] == "waiting_for_interaction"
                            && let Some(interaction) = pending_native_input
                            && value["run_id"].as_str() == Some(interaction.run_id.as_str())
                        {
                            // Native outbox delivery supplies the original wait. The sidecar
                            // still checks the pending interaction before accepting any answer.
                            retirement.park_for_input(interaction);
                        }
                    }
                    drop(retire_computer_use);
                    drop(retire_browser_run);
                    if let Ok(mut manager) = lease.manager.lock() {
                        manager.unregister_background_host_request_handler(&request_id);
                    }
                    result
                }
            });
            self.operation_owner_is_current(&lease)?;
            response
        });
        let _publication = self
            .conversation_terminal_publication
            .lock()
            .map_err(|_| "beichen.state_unavailable".to_owned())?;
        let result = if cancellation.load(Ordering::Acquire) {
            Err("beichen.request_cancelled".to_owned())
        } else {
            result
        };
        let reset_published = self
            .reset_terminal_cancellations
            .lock()
            .map_err(|_| "beichen.state_unavailable".to_owned())?
            .iter()
            .filter_map(Weak::upgrade)
            .any(|token| Arc::ptr_eq(&token, &cancellation));
        if reset_published {
            operation.commit();
            return result;
        }
        // Commit durable ingress only after terminal publication succeeds.
        // A callback panic must not unwind through the operation guard.
        let published =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_terminal(&result)))
                .ok()
                .and_then(Result::ok)
                .is_some();
        if published {
            operation.commit();
        }
        result
    }

    pub fn cancel_conversation(
        &self,
        request_id: &str,
        person_id: &str,
    ) -> Result<bool, &'static str> {
        let cancellation = {
            let cancellations = self
                .cancellations
                .lock()
                .map_err(|_| "beichen.state_unavailable")?;
            let Some(cancellation) = cancellations.get(request_id) else {
                return Ok(false);
            };
            (
                cancellation.person_id.clone(),
                cancellation.identity_epoch,
                cancellation.cancellation.clone(),
            )
        };
        let owner = self.desired_owner()?;
        if cancellation.0 != person_id
            || cancellation.0 != owner.person_id
            || cancellation.1 != owner.identity_epoch
        {
            return Err("beichen.request_owner_mismatch");
        }
        cancellation.2.store(true, Ordering::Release);
        self.ai_avatar_control.notify_cancellation();
        self.conversation_admission.notify_cancellation();
        Ok(true)
    }

    #[allow(dead_code)]
    pub fn restart(&self) -> Result<u32, &'static str> {
        let owner = self.desired_owner()?;
        self.restart_for_person(&owner.person_id)
    }

    pub fn restart_for_person(&self, person_id: &str) -> Result<u32, &'static str> {
        self.activate_person_internal(person_id, true, None, None)?;
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        let owner = inner
            .desired_owner
            .as_ref()
            .filter(|owner| owner.person_id == person_id)
            .ok_or("beichen.identity_owner_mismatch")?;
        let active = inner
            .active
            .as_ref()
            .filter(|active| Self::active_matches_owner(active, owner) && !active.repair_mode)
            .ok_or("beichen.not_ready")?;
        let manager = active
            .manager
            .try_lock()
            .map_err(|_| "beichen.operation_busy")?;
        if manager.readiness() != BeichenReadiness::RuntimeReady {
            return Err("beichen.not_ready");
        }
        manager
            .snapshot()
            .operating_system_pid
            .ok_or("beichen.not_running")
    }

    fn recovery_for_manual_repair(
        &self,
        inner: &BeichenDesktopInner,
        owner: &DesiredBeichenOwner,
    ) -> Result<BeichenRecoveryCoordinator, &'static str> {
        match inner.active.as_ref() {
            Some(active) => {
                let _manager = active
                    .manager
                    .try_lock()
                    .map_err(|_| "beichen.operation_busy")?;
                if Self::active_matches_owner(active, owner) {
                    Ok(active.recovery.clone())
                } else {
                    BeichenRecoveryCoordinator::new(&self.data_root, &owner.person_id)
                        .map_err(|error| error.code())
                }
            }
            None => BeichenRecoveryCoordinator::new(&self.data_root, &owner.person_id)
                .map_err(|error| error.code()),
        }
    }

    pub fn enter_repair_for_person(&self, person_id: &str) -> Result<u32, &'static str> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("beichen.shutting_down");
        }
        let identity_epoch = self.bind_person(person_id)?;
        let owner = DesiredBeichenOwner {
            person_id: person_id.to_owned(),
            identity_epoch,
        };
        let _activation = self
            .activation_lock
            .try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => "beichen.operation_busy",
                TryLockError::Poisoned(_) => "beichen.state_unavailable",
            })?;
        let _profile_transition =
            self.profile_transition
                .try_write()
                .map_err(|error| match error {
                    TryLockError::WouldBlock => "beichen.operation_busy",
                    TryLockError::Poisoned(_) => "beichen.state_unavailable",
                })?;
        self.ensure_owner_is_current(&owner)?;

        let recovery = {
            let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            if let Some(active) = inner.active.as_ref().filter(|active| {
                Self::active_matches_owner(active, &owner)
                    && active.repair_mode
                    && inner.lifecycle == DesktopBeichenLifecycle::RepairReady
            }) {
                let manager = active
                    .manager
                    .try_lock()
                    .map_err(|_| "beichen.operation_busy")?;
                if manager.readiness() != BeichenReadiness::RuntimeReady {
                    return Err("beichen.not_ready");
                }
                return manager
                    .snapshot()
                    .operating_system_pid
                    .ok_or("beichen.not_running");
            }
            if inner.lifecycle == DesktopBeichenLifecycle::NormalReady
                && let Some(active) = inner.active.as_ref().filter(|active| {
                    Self::active_matches_owner(active, &owner) && !active.repair_mode
                })
                && active_manager_is_reusable(&active.manager)?
            {
                return Err("beichen.repair_not_allowed");
            }
            self.recovery_for_manual_repair(&inner, &owner)?
        };
        let incident = recovery
            .record_framework_failure(
                "beichen.manual_repair_requested",
                Some("manual_repair_control"),
                None,
            )
            .map_err(|error| error.code())?;
        {
            let mut inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            if inner.desired_owner.as_ref() != Some(&owner) {
                return Err("identity.runtime_transition");
            }
            inner.incident = Some(incident);
            inner.diagnostic_code = Some("beichen.manual_repair_requested".to_owned());
        }
        self.activate_owner_fenced(person_id, owner.clone(), false, None, None)?;
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        let active = inner
            .active
            .as_ref()
            .filter(|active| {
                Self::active_matches_owner(active, &owner)
                    && active.repair_mode
                    && inner.lifecycle == DesktopBeichenLifecycle::RepairReady
            })
            .ok_or("beichen.not_ready")?;
        let manager = active
            .manager
            .try_lock()
            .map_err(|_| "beichen.operation_busy")?;
        manager
            .snapshot()
            .operating_system_pid
            .ok_or("beichen.not_running")
    }

    pub fn repair_channel_control(
        &self,
        person_id: &str,
        payload: Value,
    ) -> Result<Value, &'static str> {
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        let request_id = format!(
            "repair-channel-{}",
            self.llm_request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let cancellation = self.begin_private_operation(&request_id, person_id, true)?;
        let result = (|| {
            let lease = self.operation_lease(&request_id, &cancellation)?;
            self.operation_owner_is_current(&lease)?;
            let mut manager = lease
                .manager
                .lock()
                .map_err(|_| "beichen.state_unavailable")?;
            if manager.readiness() != BeichenReadiness::RuntimeReady {
                return Err("beichen.repair_mode_required");
            }
            let response = manager
                .repair_channel_control(payload, cancellation.as_ref())
                .map_err(|error| map_error(&error));
            drop(manager);
            self.operation_owner_is_current(&lease)?;
            response
        })();
        self.finish_operation(&request_id, &cancellation);
        result
    }

    fn cache_frontend_for_active(&self, active: &ActiveBeichen) {
        if let Ok(mut cache) = self.frontend_cache.lock() {
            *cache = active
                .frontend_embed_info
                .as_ref()
                .map(|(pid, info)| CachedBeichenFrontend {
                    person_id: active.person_id.clone(),
                    identity_epoch: active.identity_epoch,
                    worker_generation: active.worker_generation,
                    pid: *pid,
                    info: info.clone(),
                });
        }
    }

    pub fn frontend_embed_info(
        &self,
        person_id: &str,
        request_id: String,
        trace: TraceContext,
        force: bool,
    ) -> Result<BeichenFrontendEmbedInfo, &'static str> {
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        // No user operation is cancelled or queued here. Keep the owner
        // generation stable while checking its token-authenticated listener.
        let _profile = self.profile_transition.try_read().map_err(|error| match error {
            TryLockError::WouldBlock => "beichen.not_ready",
            TryLockError::Poisoned(_) => "beichen.state_unavailable",
        })?;
        if !force {
            match self.validated_cached_frontend_embed_info(person_id) {
                Ok(info) if frontend_loopback_reachable(&info) => return Ok(info),
                Ok(_) | Err("beichen.frontend_unavailable") => {}
                Err(code) => return Err(code),
            }
        }
        let frontend_trace_id = trace
            .safe_log_fields()
            .ok()
            .map(|fields| fields.trace_id.to_owned());
        let started = Instant::now();
        let result = (|| {
            let (owner, generation, manager) = {
                let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
                let owner = inner.desired_owner.as_ref()
                    .filter(|owner| owner.person_id == person_id)
                    .ok_or("beichen.identity_owner_mismatch")?;
                let active = inner.active.as_ref()
                    .filter(|active| {
                        inner.lifecycle == DesktopBeichenLifecycle::NormalReady
                            && Self::active_matches_owner(active, owner)
                            && !active.repair_mode
                    })
                    .ok_or("beichen.not_ready")?;
                (owner.clone(), active.worker_generation, active.manager.clone())
            };
            let (current_pid, info) = {
                let mut worker = match manager.try_lock() {
                    Ok(worker) => worker,
                    Err(TryLockError::WouldBlock) => {
                        if let Some(trace_id) = &frontend_trace_id {
                            self.record_frontend_manager_contention(trace_id, generation, &manager);
                        }
                        return Err("beichen.operation_busy");
                    }
                    Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
                };
                if worker.readiness() != BeichenReadiness::RuntimeReady {
                    return Err("beichen.not_ready");
                }
                let pid = worker.snapshot().operating_system_pid.ok_or("beichen.not_running")?;
                let info = request_frontend_embed_info(&mut worker, request_id, trace)?;
                (pid, info)
            };
            if !frontend_loopback_reachable(&info) {
                return Err("beichen.frontend_unavailable");
            }

            let mut inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            if inner.desired_owner.as_ref() != Some(&owner)
                || inner.lifecycle != DesktopBeichenLifecycle::NormalReady
                || self.sidecar_pid.load(Ordering::Acquire) != u64::from(current_pid)
            {
                return Err("beichen.request_owner_mismatch");
            }
            let active = inner
                .active
                .as_mut()
                .filter(|active| {
                    Self::active_matches_owner(active, &owner)
                        && active.worker_generation == generation
                        && !active.repair_mode
                        && Arc::ptr_eq(&active.manager, &manager)
                })
                .ok_or("beichen.request_owner_mismatch")?;
            active.frontend_embed_info = Some((current_pid, info.clone()));
            self.cache_frontend_for_active(active);
            Ok(info)
        })();
        if let Some(trace_id) = &frontend_trace_id {
            let outcome = result.as_ref().map(|_| "ok").unwrap_or_else(|code| *code);
            eprintln!(
                "beichen.frontend_read trace_id={trace_id} phase=finished outcome={outcome} elapsed_ms={}",
                started.elapsed().as_millis()
            );
        }
        result
    }

    fn record_frontend_manager_contention(
        &self,
        trace_id: &str,
        generation: u64,
        manager: &Arc<Mutex<BeichenSidecarManager>>,
    ) {
        // This is a concurrent lease observation, not attribution of the mutex holder.
        let matching_lease = self.cancellations.try_lock().ok().and_then(|cancellations| {
            cancellations.values()
                .filter(|lease| {
                    lease.worker_generation == generation && Arc::ptr_eq(&lease.manager, manager)
                })
                .min_by_key(|lease| lease.admitted_at)
                .map(|lease| (lease.kind.as_str(), lease.admitted_at.elapsed().as_millis()))
        });
        let (lease_kind, lease_age_ms) = matching_lease.unwrap_or(("unobserved", 0));
        eprintln!(
            "beichen.frontend_admission trace_id={trace_id} reason=manager_contended generation={generation} concurrent_lease_kind={lease_kind} concurrent_lease_age_ms={lease_age_ms}"
        );
    }

    pub fn terminal_frontend_embed_info(
        &self,
        person_id: &str,
    ) -> Result<BeichenFrontendEmbedInfo, &'static str> {
        self.validated_cached_frontend_embed_info(person_id)
    }

    fn validated_cached_frontend_embed_info(
        &self,
        person_id: &str,
    ) -> Result<BeichenFrontendEmbedInfo, &'static str> {
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        let cached = self
            .frontend_cache
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .clone()
            .ok_or("beichen.frontend_unavailable")?;
        if cached.person_id != person_id
            || self.sidecar_pid.load(Ordering::Acquire) != u64::from(cached.pid)
        {
            return Err("beichen.frontend_unavailable");
        }
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        let owner_matches = inner.desired_owner.as_ref().is_some_and(|owner| {
            owner.person_id == cached.person_id && owner.identity_epoch == cached.identity_epoch
        });
        let runtime_matches = inner.active.as_ref().is_some_and(|active| {
            active.person_id == cached.person_id
                && active.identity_epoch == cached.identity_epoch
                && active.worker_generation == cached.worker_generation
                && !active.repair_mode
        });
        if inner.lifecycle != DesktopBeichenLifecycle::NormalReady
            || !owner_matches
            || !runtime_matches
        {
            return Err("beichen.frontend_unavailable");
        }
        Ok(cached.info)
    }

    pub(crate) fn native_conversation_session(
        &self,
        person_id: &str,
        source_workspace_id: &str,
        operation: &str,
        trace: TraceContext,
        request: Value,
    ) -> Result<Value, &'static str> {
        let _profile = self.native_session_profile(person_id)?;
        let _admission = self.try_native_session_admission()?;
        self.exchange_native_session(person_id, source_workspace_id, operation, trace, request)
    }

    pub(crate) fn with_native_message_attachment<T>(
        &self, person_id: &str, workspace_id: &str, trace: TraceContext, request: Value,
        effect: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let _profile = self.native_session_profile(person_id)?;
        let _admission = self.try_native_session_admission()?;
        let result = self.exchange_native_session(
            person_id, workspace_id, "conversation.session_attachment_admit", trace, request,
        )?;
        if result != json!({"admitted": true}) {
            return Err("beichen.conversation_session_denied");
        }
        effect()
    }

    fn native_session_profile(
        &self,
        person_id: &str,
    ) -> Result<std::sync::RwLockReadGuard<'_, ()>, &'static str> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("beichen.conversation_session_source_unavailable");
        }
        self.try_normal_profile_read(person_id)
            .map_err(|_| "beichen.conversation_session_source_unavailable")
    }

    fn try_native_session_admission(&self) -> Result<std::sync::MutexGuard<'_, ()>, &'static str> {
        self.native_session_admission.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "beichen.conversation_session_busy",
            TryLockError::Poisoned(_) => "beichen.conversation_session_source_unavailable",
        })
    }

    fn exchange_native_session(
        &self,
        person_id: &str,
        source_workspace_id: &str,
        operation: &str,
        trace: TraceContext,
        request: Value,
    ) -> Result<Value, &'static str> {
        self.exchange_owned_session_request(person_id, operation, trace, |worker_generation| {
            json!({"actor_id": person_id, "source_workspace_id": source_workspace_id,
                   "worker_generation": worker_generation, "request": request})
        })
    }

    fn exchange_owned_session_request(
        &self,
        person_id: &str,
        operation: &str,
        trace: TraceContext,
        payload: impl FnOnce(u64) -> Value,
    ) -> Result<Value, &'static str> {
        const SOURCE_UNAVAILABLE: &str = "beichen.conversation_session_source_unavailable";
        const SIDECAR_FAILURE_CODES: &[&str] = &[
            "beichen.conversation_session_invalid", "beichen.conversation_session_denied",
            "beichen.conversation_session_not_found", "beichen.conversation_session_closed",
            "beichen.conversation_session_revision_conflict",
            "beichen.conversation_session_mutation_conflict", SOURCE_UNAVAILABLE,
            "framework.session_invalid", "framework.session_denied", "framework.session_not_found",
            "framework.session_closed", "framework.session_revision_conflict",
            "framework.session_mutation_conflict",
        ];
        let manager = {
            let inner = self.inner.lock().map_err(|_| SOURCE_UNAVAILABLE)?;
            let owner = inner.desired_owner.as_ref().ok_or(SOURCE_UNAVAILABLE)?;
            if owner.person_id != person_id {
                return Err("beichen.conversation_session_denied");
            }
            let active = inner.active.as_ref().filter(|active| {
                !active.repair_mode && Self::active_matches_owner(active, owner)
            }).ok_or(SOURCE_UNAVAILABLE)?;
            active.manager.clone()
        };
        let wait_until = Instant::now() + Duration::from_millis(200);
        let mut manager = loop {
            match manager.try_lock() {
                Ok(manager) => break manager,
                Err(TryLockError::WouldBlock) if Instant::now() < wait_until => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(TryLockError::WouldBlock) => return Err("beichen.conversation_session_busy"),
                Err(TryLockError::Poisoned(_)) => return Err(SOURCE_UNAVAILABLE),
            }
        };
        let worker_generation = manager.worker_generation();
        let pending = manager.submit_conversation_session_request(
            operation, trace, payload(worker_generation),
        ).map_err(|_| SOURCE_UNAVAILABLE)?;
        let deadline = Instant::now() + Duration::from_millis(200);
        loop {
            match manager.poll_library_request(&pending) {
                Ok(Some(value)) => return Ok(value),
                Ok(None) if Instant::now() < deadline => {}
                Ok(None) => {
                    manager.retire_library_request(pending);
                    return Err("beichen.conversation_session_result_unknown");
                }
                Err(error) => {
                    manager.retire_library_request(pending);
                    return Err(SIDECAR_FAILURE_CODES.iter().copied()
                        .find(|code| error.failure_code() == Some(*code)).unwrap_or(SOURCE_UNAVAILABLE));
                }
            }
        }
    }

    pub fn conversation_history_list(
        &self,
        trace: TraceContext,
        actor_id: &str,
        request: &BeichenConversationHistoryListRequest,
    ) -> Result<BeichenConversationHistoryListResult, &'static str> {
        request
            .validate()
            .map_err(|_| "beichen.conversation_history_query_invalid")?;
        let value = self.exchange_conversation_history(
            BEICHEN_CONVERSATION_HISTORY_LIST_OPERATION,
            trace,
            actor_id,
            serde_json::json!({
                "workspace_id": DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
                "actor_id": actor_id,
                "cursor": request.cursor,
            }),
        )?;
        let result: BeichenConversationHistoryListResult = serde_json::from_value(value)
            .map_err(|_| "beichen.conversation_history_response_invalid")?;
        result
            .validate()
            .map_err(|_| "beichen.conversation_history_response_invalid")?;
        Ok(result)
    }

    pub fn conversation_history_messages(
        &self,
        trace: TraceContext,
        actor_id: &str,
        request: &BeichenConversationHistoryMessagesRequest,
    ) -> Result<BeichenConversationHistoryMessagesResult, &'static str> {
        request
            .validate()
            .map_err(|_| "beichen.conversation_history_query_invalid")?;
        let value = self.exchange_conversation_history(
            BEICHEN_CONVERSATION_HISTORY_MESSAGES_OPERATION,
            trace,
            actor_id,
            serde_json::json!({
                "workspace_id": DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
                "actor_id": actor_id,
                "session_id": request.session_id,
                "cursor": request.cursor,
                "current_workspace_id": request.workspace_id,
            }),
        )?;
        let result: BeichenConversationHistoryMessagesResult = serde_json::from_value(value)
            .map_err(|_| "beichen.conversation_history_response_invalid")?;
        result
            .validate()
            .map_err(|_| "beichen.conversation_history_response_invalid")?;
        Ok(result)
    }

    fn exchange_conversation_history(
        &self,
        operation: &str,
        trace: TraceContext,
        actor_id: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        const BUSY: &str = "beichen.conversation_history_busy";
        self.exchange_passive_owner_observation(operation, &trace, actor_id, payload)
            .map_err(|error| match error {
                PassiveOwnerObservationError::Busy(reason) => {
                    if let Some(log) = crate::diagnostics::support_log::process_log() {
                        log.record_beichen_observation(BUSY, reason, Some(&trace.trace_id));
                    }
                    BUSY
                }
                PassiveOwnerObservationError::Failed(code) => code,
            })
    }

    pub(crate) fn observe_beichen_self_identity_name(
        &self,
        person_id: &str,
        trace: TraceContext,
    ) -> Result<String, &'static str> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct SelfIdentityName {
            ai_name: String,
        }
        let value = self.exchange_passive_owner_observation(
            BEICHEN_SELF_IDENTITY_NAME_OPERATION,
            &trace,
            person_id,
            json!({}),
        )
        .map_err(|error| match error {
            PassiveOwnerObservationError::Busy(_) => "beichen.self_identity_name_pending",
            PassiveOwnerObservationError::Failed(code) => code,
        })?;
        serde_json::from_value::<SelfIdentityName>(value)
            .map(|projection| projection.ai_name)
            .map_err(|_| "beichen.self_identity_name_invalid")
    }

    fn exchange_passive_owner_observation(
        &self,
        operation: &str,
        trace: &TraceContext,
        actor_id: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, PassiveOwnerObservationError> {
        use PassiveOwnerObservationError::{Busy, Failed};
        const ADMISSION_BUSY: PassiveOwnerObservationError = Busy("admission_busy");
        const OWNER_STATE_BUSY: PassiveOwnerObservationError = Busy("owner_state_busy");
        const UNAVAILABLE: PassiveOwnerObservationError = Failed("beichen.state_unavailable");
        const NOT_READY: PassiveOwnerObservationError = Failed("beichen.not_ready");

        if self.shutting_down.load(Ordering::Acquire)
            || self.observation_business_waiters.load(Ordering::Acquire) != 0
        {
            return Err(ADMISSION_BUSY);
        }
        let _profile = self
            .profile_transition
            .try_read()
            .map_err(|error| match error {
                TryLockError::WouldBlock => Busy("profile_transition_busy"),
                TryLockError::Poisoned(_) => UNAVAILABLE,
            })?;
        {
            let cancellations = self.cancellations.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => ADMISSION_BUSY,
                TryLockError::Poisoned(_) => UNAVAILABLE,
            })?;
            if !cancellations.is_empty() {
                return Err(ADMISSION_BUSY);
            }
        }
        let (owner, generation, manager) = {
            let inner = self.inner.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => OWNER_STATE_BUSY,
                TryLockError::Poisoned(_) => UNAVAILABLE,
            })?;
            let owner = inner.desired_owner.as_ref().ok_or(NOT_READY)?;
            let active = inner.active.as_ref().ok_or(NOT_READY)?;
            if owner.person_id != actor_id {
                return Err(Failed("beichen.identity_owner_mismatch"));
            }
            if inner.lifecycle != DesktopBeichenLifecycle::NormalReady
                || !Self::active_matches_owner(active, owner)
                || active.repair_mode
            {
                return Err(NOT_READY);
            }
            (
                owner.clone(),
                active.worker_generation,
                active.manager.clone(),
            )
        };
        let yield_error = || {
            if self.shutting_down.load(Ordering::Acquire)
                || self.observation_business_waiters.load(Ordering::Acquire) != 0
            {
                return Some(ADMISSION_BUSY);
            }
            match self.cancellations.try_lock() {
                Ok(cancellations) if cancellations.is_empty() => {}
                _ => return Some(ADMISSION_BUSY),
            }
            match self.inner.try_lock() {
                Ok(inner) => {
                    (inner.lifecycle != DesktopBeichenLifecycle::NormalReady
                        || inner.desired_owner.as_ref() != Some(&owner)
                        || inner.active.as_ref().is_none_or(|active| {
                            active.worker_generation != generation
                                || !Self::active_matches_owner(active, &owner)
                                || !Arc::ptr_eq(&active.manager, &manager)
                        }))
                    .then_some(OWNER_STATE_BUSY)
                }
                _ => Some(OWNER_STATE_BUSY),
            }
        };
        if let Some(error) = yield_error() {
            return Err(error);
        }
        let mut worker = manager.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => Busy("worker_lock_busy"),
            TryLockError::Poisoned(_) => UNAVAILABLE,
        })?;
        if worker.snapshot().phase != ProcessPhase::Running
            || worker.readiness() != BeichenReadiness::RuntimeReady
        {
            return Err(NOT_READY);
        }
        let request_id = format!(
            "beichen-owner-observation-{}",
            self.llm_request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let value = worker
            .observe_readonly_request(
                request_id,
                operation.to_owned(),
                trace.clone(),
                payload,
                Duration::from_millis(150),
                || yield_error().is_some(),
            )
            .map_err(|error| match error.kind() {
                BeichenSidecarErrorKind::ProtocolTimedOut => {
                    Busy("worker_observation_protocol_timeout")
                }
                BeichenSidecarErrorKind::RequestTimedOut => Busy("worker_observation_request_timeout"),
                BeichenSidecarErrorKind::RequestCancelled => Busy("worker_observation_cancelled"),
                _ => Failed(
                    error.failure_code()
                        .and_then(crate::framework_connector::framework_session_failure_code)
                        .unwrap_or_else(|| map_error(&error)),
                ),
            })?;
        drop(worker);
        if yield_error().is_some() {
            return Err(Busy("post_reply_yield"));
        }
        Ok(value)
    }

    pub(crate) fn governance_content_apply(
        &self,
        trace: &TraceContext,
        command: &GovernanceApplyCommand,
        cancellation: &AtomicBool,
    ) -> Result<GovernanceContentApplyResult, &'static str> {
        let result: GovernanceContentApplyResult = self
            .exchange_xingshi_formal_structured(
                BEICHEN_GOVERNANCE_CONTENT_APPLY_OPERATION,
                trace,
                command,
                cancellation,
            )
            .map_err(|_| "beichen.governance.content_apply_unavailable")?;
        let expected_executor = governance_content_executor_kind(command.kind)
            .ok_or("beichen.governance.content_apply_response_invalid")?;
        let valid_failure = match (&result.failure_code, result.applied) {
            (None, true) => true,
            (Some(code), false) => {
                !code.is_empty() && code.len() <= 160 && !code.chars().any(char::is_control)
            }
            _ => false,
        };
        if result.proposal_id != command.proposal_id
            || result.executor_kind != expected_executor
            || result.owner_receipt_sha256.len() != 64
            || !result
                .owner_receipt_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || !valid_failure
        {
            return Err("beichen.governance.content_apply_response_invalid");
        }
        Ok(result)
    }

    pub(crate) fn governance_content_freeze(
        &self,
        trace: &TraceContext,
        request: &GovernanceContentFreezeRequest,
        cancellation: &AtomicBool,
    ) -> Result<GovernanceContentFreezeResult, String> {
        let encoded = serde_json::to_vec(request)
            .map_err(|_| "beichen.governance.candidate_input_invalid".to_owned())?;
        if encoded.len() > 3 * 1024 * 1024 {
            return Err("beichen.governance.candidate_too_large".to_owned());
        }
        self.exchange_xingshi_formal_structured(
            BEICHEN_GOVERNANCE_CONTENT_FREEZE_OPERATION,
            trace,
            request,
            cancellation,
        )
        .map_err(|error| safe_governance_candidate_failure(&error.code))
    }

    pub(crate) fn governance_content_read(
        &self,
        trace: &TraceContext,
        request: &GovernanceContentReadRequest,
        cancellation: &AtomicBool,
    ) -> Result<Value, &'static str> {
        self.exchange_xingshi_formal(
            BEICHEN_GOVERNANCE_CONTENT_READ_OPERATION,
            trace,
            request,
            cancellation,
        )
        .map_err(|_| "beichen.governance.candidate_read_unavailable")
    }

    pub(crate) fn xingshi_formal_prepare(
        &self,
        trace: &TraceContext,
        request: &FormalPrepareRequest,
        cancellation: &AtomicBool,
    ) -> Result<FormalPrepareResponse, XingshiFormalSidecarFailure> {
        let mut payload = serde_json::to_value(request)
            .map_err(|_| XingshiFormalSidecarFailure::local("xingshi.formal_request_invalid"))?;
        let object = payload
            .as_object_mut()
            .ok_or_else(|| XingshiFormalSidecarFailure::local("xingshi.formal_request_invalid"))?;
        if let Some(bundle) = object.remove("host_business_bundle")
            && !bundle.is_null()
        {
            let descriptor = self.xingshi_formal_upload_json_artifact(
                trace,
                "prepare_host_business_bundle",
                &bundle,
                cancellation,
            )?;
            object.insert(
                "host_business_bundle_artifact".to_owned(),
                serde_json::to_value(descriptor).map_err(|_| {
                    XingshiFormalSidecarFailure::local("xingshi.formal_request_invalid")
                })?,
            );
        }
        if let Some(bundle) = object.remove("formal_memory_source_bundle")
            && !bundle.is_null()
        {
            let descriptor = self.xingshi_formal_upload_json_artifact(
                trace,
                "prepare_formal_memory_source_bundle",
                &bundle,
                cancellation,
            )?;
            object.insert(
                "formal_memory_source_bundle_artifact".to_owned(),
                serde_json::to_value(descriptor).map_err(|_| {
                    XingshiFormalSidecarFailure::local("xingshi.formal_request_invalid")
                })?,
            );
        }
        self.exchange_xingshi_formal_structured(
            XINGSHI_FORMAL_PREPARE_OPERATION,
            trace,
            &payload,
            cancellation,
        )
    }

    /// Reads the immutable M01 ExperienceJournal through the existing formal
    /// sidecar transport. Parsing and persistence remain in the formal
    /// supervisor so this wrapper cannot alter sidecar behavior or data.
    pub(crate) fn xingshi_formal_memory_source_page(
        &self,
        trace: &TraceContext,
        request: &Value,
        cancellation: &AtomicBool,
    ) -> Result<Value, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            "xingshi.formal.memory_source.page",
            trace,
            request,
            cancellation,
        )
    }

    pub(crate) fn xingshi_formal_memory_source_read(
        &self,
        trace: &TraceContext,
        request: &Value,
        cancellation: &AtomicBool,
    ) -> Result<Value, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            "xingshi.formal.memory_source.read", trace, request, cancellation,
        )
    }

    pub(crate) fn xingshi_audit_archive(
        &self, trace: &TraceContext, owner_person_id: &str, workspace_id: &str, request: &Value,
    ) -> Result<Value, &'static str> {
        let scope = self.xingshi_formal_memory_source_scope()?;
        if scope.0 != owner_person_id { return Err("audit_archive.scope_mismatch"); }
        let mut payload = request.as_object().cloned().ok_or("audit_archive.request_invalid")?;
        if ["current_owner_person_id", "current_workspace_id", "current_worker_generation"].iter()
            .any(|field| payload.contains_key(*field)) { return Err("audit_archive.request_invalid"); }
        payload.insert("schema_version".to_owned(), json!(1));
        payload.insert("current_owner_person_id".to_owned(), json!(owner_person_id));
        payload.insert("current_workspace_id".to_owned(), json!(workspace_id));
        payload.insert("current_worker_generation".to_owned(), json!(scope.2));
        let result = self.exchange_xingshi_formal_structured(
            "xingshi.formal.audit_archive", trace, &Value::Object(payload), &AtomicBool::new(false),
        ).map_err(|error| error.stable_code())?;
        if self.xingshi_formal_memory_source_scope()? != scope { return Err("identity.session_changed"); }
        Ok(result)
    }

    pub(crate) fn xingshi_formal_memory_source_scope(&self) -> Result<(String, u64, u64), &'static str> {
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        let owner = inner.desired_owner.as_ref().ok_or("beichen.identity_not_bound")?;
        let active = inner.active.as_ref()
            .filter(|active| Self::active_matches_owner(active, owner) && !active.repair_mode)
            .ok_or("beichen.not_running")?;
        Ok((owner.person_id.clone(), owner.identity_epoch, active.worker_generation))
    }

    pub(crate) fn conversation_diagnostics(
        &self,
        trace: &TraceContext,
        current_owner_person_id: &str,
        current_workspace_id: &str,
        request_id: &str,
        flow: &str,
        cancellation: &AtomicBool,
    ) -> Result<Value, &'static str> {
        let current_worker_generation = {
            let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            let owner = inner
                .desired_owner
                .as_ref()
                .ok_or("beichen.identity_not_bound")?;
            let active = inner
                .active
                .as_ref()
                .filter(|active| Self::active_matches_owner(active, owner) && !active.repair_mode)
                .ok_or("beichen.not_running")?;
            if owner.person_id != current_owner_person_id {
                return Err("beichen.conversation_diagnostics_scope_mismatch");
            }
            active.worker_generation
        };
        self.exchange_xingshi_formal_structured(
            "beichen.conversation.diagnostics",
            trace,
            &ConversationDiagnosticsReadRequest {
                schema_version: 1,
                request_id,
                flow,
                current_owner_person_id,
                current_workspace_id,
                current_worker_generation,
            },
            cancellation,
        )
        .map_err(|error| error.stable_code())
    }

    pub(crate) fn conversation_trace(
        &self,
        trace: &TraceContext,
        current_owner_person_id: &str,
        current_workspace_id: &str,
        request_id: &str,
        flow: &str,
        category: &str,
        cursor: Option<&str>,
        cancellation: &AtomicBool,
    ) -> Result<Value, &'static str> {
        let (owner, _, current_worker_generation) = self.xingshi_formal_memory_source_scope()?;
        if owner != current_owner_person_id {
            return Err("beichen.conversation_diagnostics_scope_mismatch");
        }
        self.exchange_xingshi_formal_structured(
            "beichen.conversation.trace", trace,
            &ConversationTraceReadRequest {
                diagnostics: ConversationDiagnosticsReadRequest {
                    schema_version: 1, request_id, flow, current_owner_person_id,
                    current_workspace_id, current_worker_generation,
                },
                category, cursor,
            }, cancellation,
        ).map_err(|error| error.stable_code())
    }

    #[allow(
        dead_code,
        reason = "Retained legacy unscoped diagnostic adapter; callers currently use target-scoped diagnostics."
    )]
    pub(crate) fn arm_cognition_chain_diagnostics(
        &self,
        current_owner_person_id: &str,
        current_personal_workspace_id: &str,
        request_id: &str,
        now_unix_ms: u64,
    ) -> Result<CognitionChainCaptureArmReceipt, &'static str> {
        self.validate_cognition_chain_diagnostics_scope(
            current_owner_person_id,
            current_personal_workspace_id,
        )?;
        self.cognition_chain_diagnostics.arm(
            current_owner_person_id,
            current_personal_workspace_id,
            request_id,
            now_unix_ms,
        )
    }

    pub(crate) fn arm_cognition_chain_diagnostics_for_target(
        &self,
        current_owner_person_id: &str,
        current_personal_workspace_id: &str,
        request_id: &str,
        target: CognitionChainCaptureTarget,
        now_unix_ms: u64,
    ) -> Result<CognitionChainCaptureArmReceipt, &'static str> {
        self.validate_cognition_chain_diagnostics_scope(
            current_owner_person_id,
            current_personal_workspace_id,
        )?;
        self.cognition_chain_diagnostics.arm_for_target(
            current_owner_person_id,
            current_personal_workspace_id,
            request_id,
            target,
            now_unix_ms,
        )
    }

    #[allow(
        dead_code,
        reason = "Retained legacy unscoped diagnostic adapter; callers currently use target-scoped diagnostics."
    )]
    pub(crate) fn read_cognition_chain_diagnostics(
        &self,
        current_owner_person_id: &str,
        current_personal_workspace_id: &str,
        request_id: &str,
        now_unix_ms: u64,
    ) -> Result<CognitionChainEvidenceProjection, &'static str> {
        self.validate_cognition_chain_diagnostics_scope(
            current_owner_person_id,
            current_personal_workspace_id,
        )?;
        self.cognition_chain_diagnostics.read(
            current_owner_person_id,
            current_personal_workspace_id,
            request_id,
            now_unix_ms,
        )
    }

    pub(crate) fn read_cognition_chain_diagnostics_for_target(
        &self,
        current_owner_person_id: &str,
        current_personal_workspace_id: &str,
        request_id: &str,
        target: CognitionChainCaptureTarget,
        now_unix_ms: u64,
    ) -> Result<CognitionChainEvidenceProjection, &'static str> {
        self.validate_cognition_chain_diagnostics_scope(
            current_owner_person_id,
            current_personal_workspace_id,
        )?;
        self.cognition_chain_diagnostics.read_for_target(
            current_owner_person_id,
            current_personal_workspace_id,
            request_id,
            target,
            now_unix_ms,
        )
    }

    pub(crate) fn cognition_chain_diagnostics_recorder(&self) -> &CognitionChainDiagnostics {
        self.cognition_chain_diagnostics.as_ref()
    }

    pub(crate) fn cognition_chain_observation_scope(
        &self,
    ) -> Result<(String, String), &'static str> {
        let owner_person_id = {
            let inner = self.inner.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => "beichen.cognition_chain_diagnostics_busy",
                TryLockError::Poisoned(_) => "beichen.cognition_chain_diagnostics_unavailable",
            })?;
            let owner = inner
                .desired_owner
                .as_ref()
                .ok_or("beichen.identity_not_bound")?;
            if !inner.active.as_ref().is_some_and(|active| {
                Self::active_matches_owner(active, owner) && !active.repair_mode
            }) {
                return Err("beichen.cognition_chain_diagnostics_unavailable");
            }
            owner.person_id.clone()
        };
        let binding = self
            .xingshi_cognition_reader
            .try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => "beichen.cognition_chain_diagnostics_busy",
                TryLockError::Poisoned(_) => "beichen.cognition_chain_diagnostics_unavailable",
            })?
            .clone()
            .ok_or("beichen.cognition_chain_diagnostics_unavailable")?;
        if binding.authenticated_person_id != owner_person_id {
            return Err("beichen.cognition_chain_diagnostics_scope_mismatch");
        }
        Ok((owner_person_id, binding.personal_workspace_id))
    }

    fn validate_cognition_chain_diagnostics_scope(
        &self,
        current_owner_person_id: &str,
        current_personal_workspace_id: &str,
    ) -> Result<(), &'static str> {
        {
            let inner = self.inner.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => "beichen.cognition_chain_diagnostics_busy",
                TryLockError::Poisoned(_) => "beichen.cognition_chain_diagnostics_unavailable",
            })?;
            let owner = inner
                .desired_owner
                .as_ref()
                .ok_or("beichen.identity_not_bound")?;
            if owner.person_id != current_owner_person_id {
                return Err("beichen.cognition_chain_diagnostics_scope_mismatch");
            }
            if !inner.active.as_ref().is_some_and(|active| {
                Self::active_matches_owner(active, owner) && !active.repair_mode
            }) {
                return Err("beichen.cognition_chain_diagnostics_unavailable");
            }
        }
        let binding = self
            .xingshi_cognition_reader
            .try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => "beichen.cognition_chain_diagnostics_busy",
                TryLockError::Poisoned(_) => "beichen.cognition_chain_diagnostics_unavailable",
            })?
            .clone()
            .ok_or("beichen.cognition_chain_diagnostics_unavailable")?;
        validate_xingshi_bound_scope(
            &binding.authenticated_person_id,
            &binding.personal_workspace_id,
            &binding.database_workspace_id,
            current_owner_person_id,
            Some(current_personal_workspace_id),
            "beichen.cognition_chain_diagnostics_scope_mismatch",
        )
    }

    pub(crate) fn import_repair_conversation_evidence(
        &self,
        trace: &TraceContext,
        current_owner_person_id: &str,
        evidence: &crate::beichen_conversation_inbox::RepairConversationEvidence,
        cancellation: &AtomicBool,
    ) -> Result<
        crate::beichen_conversation_inbox::RepairEvidenceImportReceipt,
        XingshiFormalSidecarFailure,
    > {
        let desired_owner = self.desired_owner().map_err(|_| {
            XingshiFormalSidecarFailure::local("beichen.repair_evidence_owner_mismatch")
        })?;
        if !valid_person_id(current_owner_person_id)
            || desired_owner.person_id != current_owner_person_id
            || evidence.person_id != current_owner_person_id
        {
            return Err(XingshiFormalSidecarFailure::local(
                "beichen.repair_evidence_owner_mismatch",
            ));
        }
        let payload = serde_json::json!({
            "schema_version": 1,
            "current_owner_person_id": current_owner_person_id,
            "sequence": evidence.sequence,
            "evidence_id": evidence.evidence_id,
            "request_id": evidence.request_id,
            "person_id": evidence.person_id,
            "actor_external_id": evidence.actor_external_id,
            "session_id": evidence.session_id,
            "source_instance_id": evidence.source_instance_id,
            "activity_scope": evidence.activity_scope,
            "role": evidence.role,
            "kind": evidence.kind,
            "text": evidence.text,
            "code": evidence.code,
            "occurred_at_unix_ms": evidence.occurred_at_unix_ms,
        });
        self.exchange_xingshi_formal_structured(
            "beichen.recovery.repair_evidence.import",
            trace,
            &payload,
            cancellation,
        )
    }

    pub(crate) fn cognition_recovery_cache_status(
        &self,
        trace: &TraceContext,
        cancellation: &AtomicBool,
    ) -> Result<Value, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            "beichen.recovery.cognition_cache.status",
            trace,
            &serde_json::Map::<String, Value>::new(),
            cancellation,
        )
    }

    pub(crate) fn cognition_recovery_cache_diagnostics(
        &self,
        trace: &TraceContext,
        person_id: &str,
        cancellation: &AtomicBool,
    ) -> Result<Value, String> {
        let _profile = self
            .profile_transition
            .try_read()
            .map_err(|_| "beichen.read_diagnostics_busy".to_owned())?;
        let owner = self
            .inner
            .try_lock()
            .map_err(|_| "beichen.read_diagnostics_busy".to_owned())?
            .desired_owner
            .clone()
            .ok_or_else(|| "beichen.identity_not_bound".to_owned())?;
        if owner.person_id != person_id {
            return Err("beichen.identity_changed".to_owned());
        }
        self.exchange_xingshi_formal_read_diagnostics(
            "beichen.recovery.cognition_cache.status",
            trace,
            &serde_json::Map::<String, Value>::new(),
            cancellation,
        )
        .map_err(cognition_recovery_diagnostic_error_code)
    }

    pub(crate) fn notify_xingshi_terminal(
        &self,
        scope_gateway: &dyn XingshiFormalHostGateway,
        trace: &TraceContext,
        notice: &crate::xingshi_notice::XingshiNotice,
        cancellation: &AtomicBool,
    ) -> Result<String, &'static str> {
        let actor_id = &notice.actor_id;
        let workspace_id = &notice.workspace_id;
        // Validate the live owner through the stateless gateway even while the
        // online cognition reader is detached for repair.
        let current_workspace = scope_gateway.recovery_workspace_scope(actor_id)?;
        if &current_workspace != workspace_id {
            return Err("beichen.recovery_completion_scope_mismatch");
        }
        let receipt: Value = self
            .exchange_xingshi_formal_structured(
                crate::xingshi_notice::XINGSHI_NOTICE_OPERATION,
                trace,
                notice,
                cancellation,
            )
            .map_err(xingshi_notice_failure_code)?;
        if scope_gateway.recovery_workspace_scope(actor_id)? != *workspace_id
            || receipt.get("notice_id").and_then(Value::as_str) != Some(notice.notice_id.as_str())
            || receipt.get("accepted").and_then(Value::as_bool) != Some(true)
        {
            return Err("beichen.xingshi.notice_ack_invalid");
        }
        receipt
            .get("notification_run_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.len() <= 160)
            .map(str::to_owned)
            .ok_or("beichen.xingshi.notice_ack_invalid")
    }

    #[allow(
        dead_code,
        reason = "Retained recovery diagnostic adapter for a deferred host entrypoint."
    )]
    pub(crate) fn arm_cognition_recovery_cache(
        &self,
        trace: &TraceContext,
        incident_id: &str,
        cancellation: &AtomicBool,
    ) -> Result<Value, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            "beichen.recovery.cognition_cache.arm",
            trace,
            &serde_json::json!({
                "schema_version": 1,
                "trigger": "manual_repair",
                "incident_id": incident_id,
            }),
            cancellation,
        )
    }

    pub(crate) fn begin_cognition_recovery_cache_drain(
        &self,
        trace: &TraceContext,
        activation_id: &str,
        after_sequence: u64,
        limit: u32,
        cancellation: &AtomicBool,
    ) -> Result<Value, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            "beichen.recovery.cognition_cache.begin_drain",
            trace,
            &serde_json::json!({
                "schema_version": 1,
                "activation_id": activation_id,
                "after_sequence": after_sequence,
                "limit": limit,
            }),
            cancellation,
        )
    }

    pub(crate) fn confirm_cognition_recovery_cache_replay(
        &self,
        trace: &TraceContext,
        activation_id: &str,
        confirmations: &[Value],
        cancellation: &AtomicBool,
    ) -> Result<Value, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            "beichen.recovery.cognition_cache.confirm_replay",
            trace,
            &serde_json::json!({
                "schema_version": 1,
                "activation_id": activation_id,
                "confirmations": confirmations,
            }),
            cancellation,
        )
    }

    pub(crate) fn confirm_cognition_recovery_cache_close(
        &self,
        trace: &TraceContext,
        activation_id: &str,
        expected_watermark: u64,
        confirmed_watermark: u64,
        owner_probe_receipt_id: &str,
        cancellation: &AtomicBool,
    ) -> Result<Value, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            "beichen.recovery.cognition_cache.confirm_close",
            trace,
            &serde_json::json!({
                "schema_version": 1,
                "activation_id": activation_id,
                "expected_watermark": expected_watermark,
                "confirmed_watermark": confirmed_watermark,
                "owner_probe_receipt_id": owner_probe_receipt_id,
                "owner_readback_verified": true,
            }),
            cancellation,
        )
    }

    /// Invokes the Notebook's restricted monthly append-only backup port.
    /// The caller validates the receipt against the already-created PostgreSQL
    /// segment before it can satisfy the formal backup barrier.
    pub(crate) fn xingshi_formal_notebook_backup(
        &self,
        trace: &TraceContext,
        request: &XingshiFormalNotebookBackupRequest,
        cancellation: &AtomicBool,
    ) -> Result<XingshiFormalNotebookBackupResponse, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            XINGSHI_FORMAL_NOTEBOOK_BACKUP_OPERATION,
            trace,
            request,
            cancellation,
        )
    }

    pub(crate) fn xingshi_formal_binding(
        &self,
        trace: &TraceContext,
        cancellation: &AtomicBool,
    ) -> Result<SidecarFormalBindingResult, &'static str> {
        self.exchange_xingshi_formal(
            XINGSHI_FORMAL_BINDING_OPERATION,
            trace,
            &serde_json::Map::<String, serde_json::Value>::new(),
            cancellation,
        )
    }

    pub(crate) fn try_xingshi_formal_health_update(
        &self,
        trace: &TraceContext,
        request: &XingshiFormalHealthUpdateRequest,
        should_stop: impl Fn() -> bool,
    ) -> Result<Option<XingshiFormalDebugSettings>, &'static str> {
        validate_xingshi_formal_health_update_request(request)?;
        let response: XingshiFormalHealthUpdateResponse = self
            .exchange_xingshi_formal_structured_with_admission(
                XINGSHI_FORMAL_HEALTH_UPDATE_OPERATION,
                trace,
                request,
                &AtomicBool::new(false),
                Some(&should_stop),
            )
            .map_err(|error| error.stable_code())?;
        validate_xingshi_formal_health_update_response(request, &response)?;
        Ok(parse_xingshi_formal_debug_settings(response.debug_channel).filter(|settings| {
            request.debug_channel.as_ref().is_some_and(|channel| {
                channel.applied_revision.is_none_or(|applied| settings.settings_revision >= applied)
            })
        }))
    }

    pub(crate) fn xingshi_formal_time_resolve(
        &self,
        trace: &TraceContext,
        cancellation: &AtomicBool,
    ) -> Result<XingshiFormalTimeResult, &'static str> {
        let response: XingshiFormalTimeResult = self.exchange_xingshi_formal(
            XINGSHI_FORMAL_TIME_RESOLVE_OPERATION,
            trace,
            &serde_json::Map::<String, serde_json::Value>::new(),
            cancellation,
        )?;
        validate_xingshi_formal_time_result(&response)?;
        Ok(response)
    }

    pub(crate) fn xingshi_formal_time_update(
        &self,
        trace: &TraceContext,
        request: &XingshiFormalTimeUpdateRequest,
        cancellation: &AtomicBool,
    ) -> Result<XingshiFormalTimeResult, &'static str> {
        if request.schema_version != 1 {
            return Err("xingshi.formal.time_request_invalid");
        }
        validate_xingshi_timezone_name(&request.timezone_name)?;
        let response: XingshiFormalTimeResult = self.exchange_xingshi_formal(
            XINGSHI_FORMAL_TIME_UPDATE_OPERATION,
            trace,
            request,
            cancellation,
        )?;
        validate_xingshi_formal_time_result(&response)?;
        if response.timezone_name != request.timezone_name {
            return Err("xingshi.formal.time_response_invalid");
        }
        Ok(response)
    }

    pub(crate) fn xingshi_formal_time_lock(
        &self,
        trace: &TraceContext,
        request: &XingshiFormalTimeUpdateRequest,
        cancellation: &AtomicBool,
    ) -> Result<XingshiFormalTimeResult, &'static str> {
        if request.schema_version != 1 {
            return Err("xingshi.formal.time_request_invalid");
        }
        validate_xingshi_timezone_name(&request.timezone_name)?;
        let response: XingshiFormalTimeResult = self.exchange_xingshi_formal(
            XINGSHI_FORMAL_TIME_LOCK_OPERATION,
            trace,
            request,
            cancellation,
        )?;
        validate_xingshi_formal_time_result(&response)?;
        if response.timezone_name != request.timezone_name {
            return Err("xingshi.formal.time_response_invalid");
        }
        Ok(response)
    }

    pub(crate) fn xingshi_formal_time_recover_from_history(
        &self,
        trace: &TraceContext,
        request: &XingshiFormalTimeUpdateRequest,
        cancellation: &AtomicBool,
    ) -> Result<XingshiFormalTimeRecoveryResult, &'static str> {
        if request.schema_version != 1 {
            return Err("xingshi.formal.time_request_invalid");
        }
        validate_xingshi_timezone_name(&request.timezone_name)?;
        let response: XingshiFormalTimeRecoveryResult = self.exchange_xingshi_formal(
            XINGSHI_FORMAL_TIME_RECOVER_FROM_HISTORY_OPERATION,
            trace,
            request,
            cancellation,
        )?;
        if response.schema_version != 1
            || !response.locked
            || response.timezone_name != request.timezone_name
            || validate_xingshi_timezone_name(&response.timezone_name).is_err()
        {
            return Err("xingshi.formal.time_response_invalid");
        }
        Ok(response)
    }

    pub(crate) fn xingshi_formal_reflection_target(
        &self,
        trace: &TraceContext,
        request: &XingshiReflectionTargetRequest,
        cancellation: &AtomicBool,
    ) -> Result<XingshiReflectionTargetReceipt, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            XINGSHI_FORMAL_REFLECTION_TARGET_OPERATION,
            trace,
            request,
            cancellation,
        )
    }

    pub(crate) fn xingshi_formal_reflection_task_preview(
        &self,
        trace: &TraceContext,
        request: &XingshiReflectionTaskPreviewRequest,
        cancellation: &AtomicBool,
    ) -> Result<XingshiReflectionTaskPreviewReceipt, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            XINGSHI_FORMAL_REFLECTION_TASK_PREVIEW_OPERATION,
            trace,
            request,
            cancellation,
        )
    }

    pub(crate) fn xingshi_formal_reflection_prepare(
        &self,
        trace: &TraceContext,
        request: &XingshiReflectionPrepareRequest,
        cancellation: &AtomicBool,
    ) -> Result<XingshiReflectionPrepareReceipt, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            XINGSHI_FORMAL_REFLECTION_PREPARE_OPERATION,
            trace,
            request,
            cancellation,
        )
    }

    pub(crate) fn xingshi_formal_reflection_governance(
        &self,
        trace: &TraceContext,
        request: &Value,
        cancellation: &AtomicBool,
    ) -> Result<Value, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            "xingshi.formal.reflection.governance",
            trace,
            request,
            cancellation,
        )
    }

    pub(crate) fn xingshi_formal_reflection_submit_draft(
        &self,
        trace: &TraceContext,
        request: &XingshiReflectionDraftSubmitRequest,
        cancellation: &AtomicBool,
    ) -> Result<XingshiReflectionSubmitResponse, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_structured(
            XINGSHI_FORMAL_REFLECTION_SUBMIT_DRAFT_OPERATION,
            trace,
            request,
            cancellation,
        )
    }

    pub(crate) fn xingshi_formal_submit(
        &self,
        trace: &TraceContext,
        request: &SidecarFormalSubmitRequest,
        cancellation: &AtomicBool,
        before_dispatch: impl FnOnce() -> bool,
    ) -> Result<SidecarFormalSubmitResult, XingshiFormalSidecarFailure> {
        let trusted_task_context = TrustedFormalTaskHostContext::from_submit(request);
        let payload = serde_json::to_value(request)
            .map_err(|_| XingshiFormalSidecarFailure::local("xingshi.formal_request_invalid"))?;
        let payload = externalize_formal_submit_materials(payload, |artifact_kind, value| {
            self.xingshi_formal_upload_json_artifact(trace, artifact_kind, value, cancellation)
        })?;
        self.exchange_xingshi_formal_submit_with_host_gateway(
            trace,
            payload,
            &request.workspace_id,
            trusted_task_context,
            cancellation,
            before_dispatch,
        )
    }

    pub(crate) fn xingshi_formal_poll(
        &self,
        trace: &TraceContext,
        request: &SidecarFormalJobRef,
        cancellation: &AtomicBool,
    ) -> Result<SidecarFormalPollResult, XingshiFormalSidecarFailure> {
        let mut result: SidecarFormalPollResult = self.exchange_xingshi_formal_structured(
            XINGSHI_FORMAL_POLL_OPERATION,
            trace,
            request,
            cancellation,
        )?;
        if result.state != "pending" {
            self.release_xingshi_formal_host_authority(&request.beichen_run_id);
        }
        if result.output.is_none()
            && let Some(descriptor) = result.output_artifact.as_ref()
        {
            result.output =
                Some(self.xingshi_formal_read_json_artifact(trace, descriptor, cancellation)?);
        }
        Ok(result)
    }

    pub(crate) fn xingshi_formal_agent_active_timeout(
        &self,
    ) -> Result<Duration, XingshiFormalSidecarFailure> {
        let (_, _, manager) = self.xingshi_formal_active_manager()?;
        let manager = manager
            .lock()
            .map_err(|_| XingshiFormalSidecarFailure::local("beichen.state_unavailable"))?;
        if manager.readiness() != BeichenReadiness::RuntimeReady {
            return Err(XingshiFormalSidecarFailure::not_running());
        }
        // health_snapshot is the manager's validated startup/maintenance cache;
        // this must not issue a health RPC while a formal run is waiting.
        beichen_agent_request_timeout(&manager).map_err(XingshiFormalSidecarFailure::local)
    }

    pub(crate) fn xingshi_formal_failure_diagnostic(
        &self,
        trace: &TraceContext,
        request: &SidecarFormalFailureDiagnosticRequest,
        cancellation: &AtomicBool,
    ) -> Result<XingshiFormalFailureDiagnosticProjection, XingshiFormalSidecarFailure> {
        self.exchange_xingshi_formal_read_diagnostics(
            XINGSHI_FORMAL_FAILURE_DIAGNOSTIC_OPERATION,
            trace,
            request,
            cancellation,
        )
    }

    pub(crate) fn xingshi_formal_cancel(
        &self,
        trace: &TraceContext,
        request: &SidecarFormalJobRef,
        retry_continuation: bool,
        cancellation: &AtomicBool,
    ) -> Result<SidecarFormalPollResult, XingshiFormalSidecarFailure> {
        let mut payload = serde_json::to_value(request)
            .map_err(|_| XingshiFormalSidecarFailure::local("xingshi.formal_request_invalid"))?;
        payload
            .as_object_mut()
            .ok_or_else(|| XingshiFormalSidecarFailure::local("xingshi.formal_request_invalid"))?
            .insert(
                "retry_continuation".to_owned(),
                Value::Bool(retry_continuation),
            );
        let result = self.exchange_xingshi_formal_structured(
            XINGSHI_FORMAL_CANCEL_OPERATION,
            trace,
            &payload,
            cancellation,
        );
        self.release_xingshi_formal_host_authority(&request.beichen_run_id);
        result
    }

    pub(crate) fn xingshi_formal_upload_json_artifact(
        &self,
        trace: &TraceContext,
        artifact_kind: &str,
        value: &Value,
        cancellation: &AtomicBool,
    ) -> Result<SidecarFormalArtifactDescriptor, XingshiFormalSidecarFailure> {
        let bytes = serde_json::to_vec(value)
            .map_err(|_| XingshiFormalSidecarFailure::local("xingshi.formal_artifact_invalid"))?;
        if bytes.is_empty() {
            return Err(XingshiFormalSidecarFailure::local(
                "xingshi.formal_artifact_invalid",
            ));
        }
        let artifact_sha256 = format!("{:x}", Sha256::digest(&bytes));
        let total_bytes = u64::try_from(bytes.len())
            .map_err(|_| XingshiFormalSidecarFailure::local("xingshi.formal_artifact_invalid"))?;
        if total_bytes > yichen_xingshi_runtime::FORMAL_TARGET_ARTIFACT_MAX_BYTES {
            return Err(XingshiFormalSidecarFailure::local(
                "xingshi.formal.target_artifact_bytes_exceeded",
            ));
        }
        let chunk_count = bytes.len().div_ceil(XINGSHI_FORMAL_ARTIFACT_CHUNK_BYTES);
        for (chunk_index, chunk) in bytes
            .chunks(XINGSHI_FORMAL_ARTIFACT_CHUNK_BYTES)
            .enumerate()
        {
            let chunk_start_byte = chunk_index
                .checked_mul(XINGSHI_FORMAL_ARTIFACT_CHUNK_BYTES)
                .and_then(|value| u64::try_from(value).ok())
                .ok_or_else(|| {
                    XingshiFormalSidecarFailure::local("xingshi.formal_artifact_invalid")
                })?;
            let _: Value = self.exchange_xingshi_formal_structured(
                XINGSHI_FORMAL_ARTIFACT_PUT_CHUNK_OPERATION,
                trace,
                &json!({
                    "schema_version": 1,
                    "artifact_kind": artifact_kind,
                    "artifact_sha256": artifact_sha256,
                    "total_bytes": total_bytes,
                    "chunk_index": chunk_index,
                    "chunk_count": chunk_count,
                    "chunk_start_byte": chunk_start_byte,
                    "chunk_base64": Base64::encode_string(chunk),
                }),
                cancellation,
            )?;
        }
        let descriptor: SidecarFormalArtifactDescriptor = self.exchange_xingshi_formal_structured(
            XINGSHI_FORMAL_ARTIFACT_SEAL_OPERATION,
            trace,
            &json!({
                "schema_version": 1,
                "artifact_kind": artifact_kind,
                "artifact_sha256": artifact_sha256,
                "total_bytes": total_bytes,
                "chunk_count": chunk_count,
            }),
            cancellation,
        )?;
        if descriptor.schema_version != 1
            || descriptor.artifact_kind != artifact_kind
            || descriptor.artifact_sha256 != artifact_sha256
            || descriptor.total_bytes != total_bytes
            || descriptor.content_type != "application/json"
            || descriptor.artifact_ref
                != format!("xingshi-formal-transfer:{artifact_kind}:{artifact_sha256}")
        {
            return Err(XingshiFormalSidecarFailure::local(
                "xingshi.formal_artifact_integrity_mismatch",
            ));
        }
        Ok(descriptor)
    }

    pub(crate) fn xingshi_formal_read_json_artifact(
        &self,
        trace: &TraceContext,
        descriptor: &SidecarFormalArtifactDescriptor,
        cancellation: &AtomicBool,
    ) -> Result<Value, XingshiFormalSidecarFailure> {
        if descriptor.schema_version != 1
            || descriptor.total_bytes == 0
            || descriptor.content_type != "application/json"
            || descriptor.artifact_ref
                != format!(
                    "xingshi-formal-transfer:{}:{}",
                    descriptor.artifact_kind, descriptor.artifact_sha256
                )
        {
            return Err(XingshiFormalSidecarFailure::local(
                "xingshi.formal_artifact_invalid",
            ));
        }
        let capacity = usize::try_from(descriptor.total_bytes)
            .map_err(|_| XingshiFormalSidecarFailure::local("xingshi.formal_artifact_invalid"))?;
        let mut bytes = Vec::with_capacity(capacity);
        let mut next_start = Some(0_u64);
        while let Some(start) = next_start {
            let result: XingshiFormalArtifactReadChunkResult = self
                .exchange_xingshi_formal_structured(
                    XINGSHI_FORMAL_ARTIFACT_READ_CHUNK_OPERATION,
                    trace,
                    &json!({
                        "schema_version": descriptor.schema_version,
                        "artifact_ref": descriptor.artifact_ref,
                        "artifact_kind": descriptor.artifact_kind,
                        "artifact_sha256": descriptor.artifact_sha256,
                        "total_bytes": descriptor.total_bytes,
                        "content_type": descriptor.content_type,
                        "chunk_start_byte": start,
                        "max_chunk_bytes": XINGSHI_FORMAL_ARTIFACT_CHUNK_BYTES,
                    }),
                    cancellation,
                )?;
            let chunk = Base64::decode_vec(&result.chunk_base64).map_err(|_| {
                XingshiFormalSidecarFailure::local("xingshi.formal_artifact_integrity_mismatch")
            })?;
            let end = start
                .checked_add(u64::try_from(chunk.len()).map_err(|_| {
                    XingshiFormalSidecarFailure::local("xingshi.formal_artifact_integrity_mismatch")
                })?)
                .ok_or_else(|| {
                    XingshiFormalSidecarFailure::local("xingshi.formal_artifact_integrity_mismatch")
                })?;
            if result.schema_version != 1
                || result.artifact_ref != descriptor.artifact_ref
                || result.artifact_kind != descriptor.artifact_kind
                || result.artifact_sha256 != descriptor.artifact_sha256
                || result.total_bytes != descriptor.total_bytes
                || result.content_type != descriptor.content_type
                || result.chunk_start_byte != start
                || result.chunk_end_byte_exclusive != end
                || chunk.is_empty()
                || end > descriptor.total_bytes
                || result.next_start_byte != (end < descriptor.total_bytes).then_some(end)
            {
                return Err(XingshiFormalSidecarFailure::local(
                    "xingshi.formal_artifact_integrity_mismatch",
                ));
            }
            bytes.extend_from_slice(&chunk);
            next_start = result.next_start_byte;
        }
        if bytes.len() != capacity {
            return Err(XingshiFormalSidecarFailure::local(
                "xingshi.formal_artifact_integrity_mismatch",
            ));
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| XingshiFormalSidecarFailure::local("xingshi.formal_artifact_invalid"))
    }

    fn exchange_xingshi_formal<Request, Response>(
        &self,
        operation: &str,
        trace: &TraceContext,
        request: &Request,
        cancellation: &AtomicBool,
    ) -> Result<Response, &'static str>
    where
        Request: serde::Serialize,
        Response: serde::de::DeserializeOwned,
    {
        self.exchange_xingshi_formal_structured(operation, trace, request, cancellation)
            .map_err(|error| error.stable_code())
    }

    fn exchange_xingshi_formal_structured<Request, Response>(
        &self,
        operation: &str,
        trace: &TraceContext,
        request: &Request,
        cancellation: &AtomicBool,
    ) -> Result<Response, XingshiFormalSidecarFailure>
    where
        Request: serde::Serialize,
        Response: serde::de::DeserializeOwned,
    {
        self.exchange_xingshi_formal_structured_with_admission(
            operation, trace, request, cancellation, None,
        )
    }

    fn exchange_xingshi_formal_structured_with_admission<Request, Response>(
        &self,
        operation: &str,
        trace: &TraceContext,
        request: &Request,
        cancellation: &AtomicBool,
        supervisor_should_stop: Option<&dyn Fn() -> bool>,
    ) -> Result<Response, XingshiFormalSidecarFailure>
    where
        Request: serde::Serialize,
        Response: serde::de::DeserializeOwned,
    {
        if supervisor_should_stop.is_some_and(|stop| stop()) {
            return Err(XingshiFormalSidecarFailure::local("xingshi.formal_supervisor_stopped"));
        }
        let payload = serde_json::to_value(request)
            .map_err(|_| XingshiFormalSidecarFailure::local("xingshi.formal_request_invalid"))?;
        let terminal_notice = operation == crate::xingshi_notice::XINGSHI_NOTICE_OPERATION;
        let background = is_formal_background_operation(operation);
        let yield_to_business = background || supervisor_should_stop.is_some();
        let busy = if terminal_notice {
            "beichen.xingshi.notice_worker_busy"
        } else {
            "beichen.formal_supervisor_busy"
        };
        let background_leases = if background {
            if self.shutting_down.load(Ordering::Acquire)
                || self.observation_business_waiters.load(Ordering::Acquire) != 0
            {
                return Err(XingshiFormalSidecarFailure::local(busy));
            }
            Some(self.cancellations.try_lock().map_err(|error| {
                XingshiFormalSidecarFailure::local(match error {
                    TryLockError::WouldBlock => busy,
                    TryLockError::Poisoned(_) => "beichen.state_unavailable",
                })
            })?)
        } else {
            None
        };
        let request_id = format!(
            "xingshi-formal-{}",
            self.llm_request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let (owner, worker_generation, manager) = {
            let inner = if yield_to_business {
                self.inner.try_lock().map_err(|error| {
                    XingshiFormalSidecarFailure::local(match error {
                        TryLockError::WouldBlock => "beichen.formal_supervisor_busy",
                        TryLockError::Poisoned(_) => "beichen.state_unavailable",
                    })
                })?
            } else {
                self.inner.lock().map_err(|_| XingshiFormalSidecarFailure::local("beichen.state_unavailable"))?
            };
            let owner =
                inner.desired_owner.as_ref().cloned().ok_or_else(|| {
                    XingshiFormalSidecarFailure::local("beichen.identity_not_bound")
                })?;
            let active = inner
                .active
                .as_ref()
                .filter(|active| Self::active_matches_owner(active, &owner) && !active.repair_mode)
                .ok_or_else(|| XingshiFormalSidecarFailure {
                    code: "beichen.not_running".to_owned(),
                    retryable: true,
                    retry_after_ms: Some(30_000),
                    stable_code: "beichen.not_running",
                })?;
            if background_leases.as_ref().is_some_and(|leases| {
                leases.values().any(|lease| lease.matches_worker(active))
            }) {
                return Err(XingshiFormalSidecarFailure::local(busy));
            }
            if terminal_notice
                && payload.get("actor_id").and_then(Value::as_str) != Some(owner.person_id.as_str())
            {
                return Err(XingshiFormalSidecarFailure::local(
                    "beichen.request_owner_mismatch",
                ));
            }
            (owner, active.worker_generation, active.manager.clone())
        };
        drop(background_leases);
        let mut manager_guard = if yield_to_business {
            manager.try_lock().map_err(|error| {
                XingshiFormalSidecarFailure::local(match error {
                    TryLockError::WouldBlock if terminal_notice => "beichen.xingshi.notice_worker_busy",
                    TryLockError::WouldBlock => "beichen.formal_supervisor_busy",
                    TryLockError::Poisoned(_) => "beichen.state_unavailable",
                })
            })?
        } else if operation.starts_with("beichen.recovery.")
            || operation == XINGSHI_FORMAL_CANCEL_OPERATION
        {
            // Recovery is accepted during a model run, then continues after that
            // run releases the worker. A stuck run must not strand recovery forever.
            lock_beichen_manager_until(
                &manager,
                Instant::now() + BEICHEN_RECOVERY_CONTROL_WAIT_BUDGET,
                if operation == XINGSHI_FORMAL_CANCEL_OPERATION {
                    "beichen.formal_cancel_worker_busy"
                } else {
                    "beichen.recovery_worker_busy"
                },
            )
            .map_err(XingshiFormalSidecarFailure::local)?
        } else {
            manager
                .lock()
                .map_err(|_| XingshiFormalSidecarFailure::local("beichen.state_unavailable"))?
        };
        if yield_to_business {
            if supervisor_should_stop.is_some_and(|stop| stop()) {
                return Err(XingshiFormalSidecarFailure::local("xingshi.formal_supervisor_stopped"));
            }
            let inner = self.inner.try_lock().map_err(|error| {
                XingshiFormalSidecarFailure::local(match error {
                    TryLockError::WouldBlock => "beichen.formal_supervisor_busy",
                    TryLockError::Poisoned(_) => "beichen.state_unavailable",
                })
            })?;
            if inner.desired_owner.as_ref() != Some(&owner)
                || !inner.active.as_ref().is_some_and(|active| {
                    Self::active_matches_owner(active, &owner)
                        && active.worker_generation == worker_generation
                        && Arc::ptr_eq(&active.manager, &manager)
                })
            {
                return Err(XingshiFormalSidecarFailure::local("beichen.request_owner_mismatch"));
            }
        }
        if manager_guard.readiness() != BeichenReadiness::RuntimeReady {
            return Err(XingshiFormalSidecarFailure {
                code: "beichen.not_running".to_owned(),
                retryable: true,
                retry_after_ms: Some(30_000),
                stable_code: "beichen.not_running",
            });
        }
        if supervisor_should_stop.is_some_and(|stop| stop()) {
            return Err(XingshiFormalSidecarFailure::local("xingshi.formal_supervisor_stopped"));
        }
        let result = if background {
            manager_guard.execute_beichen_background_request_with_timeout(
                request_id,
                operation.to_owned(),
                trace.clone(),
                payload,
                BEICHEN_BACKGROUND_REQUEST_BUDGET,
                cancellation,
                |_| {},
            )
        } else {
            manager_guard.execute_request(
                request_id,
                operation.to_owned(),
                trace.clone(),
                payload,
                cancellation,
                |_| {},
            )
        };
        drop(manager_guard);
        let value = result.map_err(|error| XingshiFormalSidecarFailure::from_sidecar(&error))?;
        let inner = if yield_to_business {
            self.inner.try_lock().map_err(|error| {
                XingshiFormalSidecarFailure::local(match error {
                    TryLockError::WouldBlock => "beichen.formal_supervisor_busy",
                    TryLockError::Poisoned(_) => "beichen.state_unavailable",
                })
            })?
        } else {
            self.inner.lock().map_err(|_| XingshiFormalSidecarFailure::local("beichen.state_unavailable"))?
        };
        if inner.desired_owner.as_ref() != Some(&owner)
            || !inner.active.as_ref().is_some_and(|active| {
                Self::active_matches_owner(active, &owner)
                    && active.worker_generation == worker_generation
                    && Arc::ptr_eq(&active.manager, &manager)
            })
        {
            return Err(XingshiFormalSidecarFailure::local(
                "beichen.request_owner_mismatch",
            ));
        }
        serde_json::from_value(value)
            .map_err(|_| XingshiFormalSidecarFailure::local("xingshi.formal_response_invalid"))
    }

    fn exchange_xingshi_formal_read_diagnostics<Request, Response>(
        &self,
        operation: &str,
        trace: &TraceContext,
        request: &Request,
        cancellation: &AtomicBool,
    ) -> Result<Response, XingshiFormalSidecarFailure>
    where
        Request: serde::Serialize,
        Response: serde::de::DeserializeOwned,
    {
        let payload = serde_json::to_value(request)
            .map_err(|_| XingshiFormalSidecarFailure::local("xingshi.formal_request_invalid"))?;
        let request_id = format!(
            "xingshi-diagnostic-{}",
            self.llm_request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let (owner, worker_generation, manager) = match self.inner.try_lock() {
            Ok(inner) => {
                let owner = inner.desired_owner.as_ref().cloned().ok_or_else(|| {
                    XingshiFormalSidecarFailure::local("beichen.identity_not_bound")
                })?;
                let active = inner
                    .active
                    .as_ref()
                    .filter(|active| {
                        Self::active_matches_owner(active, &owner) && !active.repair_mode
                    })
                    .ok_or_else(|| XingshiFormalSidecarFailure::local("beichen.not_running"))?;
                (owner, active.worker_generation, active.manager.clone())
            }
            Err(TryLockError::WouldBlock) => {
                return Err(XingshiFormalSidecarFailure::local(
                    "beichen.read_diagnostics_busy",
                ));
            }
            Err(TryLockError::Poisoned(_)) => {
                return Err(XingshiFormalSidecarFailure::local(
                    "beichen.state_unavailable",
                ));
            }
        };
        let mut manager_guard = lock_beichen_manager_until(
            &manager,
            Instant::now() + BEICHEN_READ_DIAGNOSTIC_MANAGER_WAIT_BUDGET,
            "beichen.read_diagnostics_busy",
        )
        .map_err(XingshiFormalSidecarFailure::local)?;
        if manager_guard.readiness() != BeichenReadiness::RuntimeReady {
            return Err(XingshiFormalSidecarFailure::local("beichen.not_running"));
        }
        let value = manager_guard
            .execute_request(
                request_id,
                operation.to_owned(),
                trace.clone(),
                payload,
                cancellation,
                |_| {},
            )
            .map_err(|error| XingshiFormalSidecarFailure::from_sidecar(&error))?;
        drop(manager_guard);
        let inner = match self.inner.try_lock() {
            Ok(inner) => inner,
            Err(TryLockError::WouldBlock) => {
                return Err(XingshiFormalSidecarFailure::local(
                    "beichen.read_diagnostics_busy",
                ));
            }
            Err(TryLockError::Poisoned(_)) => {
                return Err(XingshiFormalSidecarFailure::local(
                    "beichen.state_unavailable",
                ));
            }
        };
        if inner.desired_owner.as_ref() != Some(&owner)
            || !inner.active.as_ref().is_some_and(|active| {
                Self::active_matches_owner(active, &owner)
                    && active.worker_generation == worker_generation
                    && Arc::ptr_eq(&active.manager, &manager)
            })
        {
            return Err(XingshiFormalSidecarFailure::local(
                "beichen.request_owner_mismatch",
            ));
        }
        serde_json::from_value(value)
            .map_err(|_| XingshiFormalSidecarFailure::local("xingshi.formal_response_invalid"))
    }

    fn exchange_xingshi_formal_submit_with_host_gateway(
        &self,
        trace: &TraceContext,
        payload: Value,
        workspace_id: &str,
        trusted_task_context: TrustedFormalTaskHostContext,
        cancellation: &AtomicBool,
        before_dispatch: impl FnOnce() -> bool,
    ) -> Result<SidecarFormalSubmitResult, XingshiFormalSidecarFailure> {
        let request_id = format!(
            "xingshi-formal-{}",
            self.llm_request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let (owner, worker_generation, manager) = self.xingshi_formal_active_manager()?;
        let personal_workspace_id = xingshi_formal_personal_workspace_id(
            &self.xingshi_cognition_reader,
            &owner.person_id,
            workspace_id,
        )
        .map_err(XingshiFormalSidecarFailure::local)?;
        let visibility = self
            .personal_tool_visibility(&owner.person_id, Some(&personal_workspace_id))
            .map_err(|_| {
                XingshiFormalSidecarFailure::local("xingshi.formal.host_gateway_unavailable")
            })?;
        let tool_gateway = Arc::clone(&self.tool_gateway);
        let cognition_reader = Arc::clone(&self.xingshi_cognition_reader);
        let cognition_chain_diagnostics = Arc::clone(&self.cognition_chain_diagnostics);
        let formal_gateway = Arc::clone(&self.xingshi_formal_gateway);
        let desktop_outbound_sink = Arc::clone(&self.desktop_outbound_sink);
        let registry_prompt = Arc::clone(&self.capability_registry_prompt);
        let delivery_store_path = self.workbench_delivery_store_path.clone();
        let trace_id = trace.trace_id.clone();
        let expected_parent_request_id = request_id.clone();
        // The formal submit request is database-scoped, but the task-bound
        // cognition host boundary is personal-workspace-scoped. Keep that
        // distinction explicit until the gateway maps it back to PostgreSQL.
        let formal_workspace_id = personal_workspace_id.to_owned();
        let handler = Arc::new(move |host_request: &yichen_contracts::SidecarHostRequest| {
            if host_request.operation == XINGSHI_FORMAL_TASK_BOUND_COGNITION_PREPARE_OPERATION {
                if host_request.parent_request_id != expected_parent_request_id {
                    return Err("xingshi.formal.task_bound_cognition_scope_mismatch".to_owned());
                }
                trusted_task_context
                    .validate_cognition_prepare(&host_request.payload)
                    .map_err(str::to_owned)?;
                return formal_gateway
                    .lock()
                    .map_err(|_| "xingshi.formal.task_bound_cognition_unavailable".to_owned())?
                    .clone()
                    .ok_or_else(|| "xingshi.formal.task_bound_cognition_unavailable".to_owned())?
                    .prepare_task_bound_cognition(
                        &host_request.gateway_request_id,
                        &visibility.actor_id,
                        &formal_workspace_id,
                        host_request.payload.clone(),
                    )
                    .map_err(str::to_owned);
            }
            dispatch_host_gateway(
                tool_gateway.as_ref(),
                cognition_reader.as_ref(),
                cognition_chain_diagnostics.as_ref(),
                formal_gateway.as_ref(),
                desktop_outbound_sink.as_ref(),
                &visibility,
                None,
                None,
                &|| {
                    registry_prompt
                        .lock()
                        .ok()
                        .and_then(|prompt| prompt.clone())
                },
                &trace_id,
                &delivery_store_path,
                host_request,
            )
            .map_err(str::to_owned)
        });
        let mut manager_guard = manager
            .lock()
            .map_err(|_| XingshiFormalSidecarFailure::local("beichen.state_unavailable"))?;
        if manager_guard.readiness() != BeichenReadiness::RuntimeReady {
            return Err(XingshiFormalSidecarFailure::not_running());
        }
        if self
            .xingshi_formal_host_authorities
            .lock()
            .map_err(|_| XingshiFormalSidecarFailure::local("beichen.state_unavailable"))?
            .len()
            >= MAX_XINGSHI_FORMAL_HOST_AUTHORITIES
        {
            return Err(XingshiFormalSidecarFailure::local(
                "xingshi.formal.host_authority_limit",
            ));
        }
        manager_guard
            .register_background_host_request_handler(request_id.clone(), {
                let handler = Arc::clone(&handler);
                move |host_request| handler(host_request)
            })
            .map_err(|_| {
                XingshiFormalSidecarFailure::local("xingshi.formal.host_gateway_unavailable")
            })?;
        // Preparation and material transfer cannot admit a model invocation.
        // From the next call onward even an error may follow durable admission.
        if !before_dispatch() {
            manager_guard.unregister_background_host_request_handler(&request_id);
            return Err(XingshiFormalSidecarFailure::local(
                "xingshi.formal_dispatch_fence_unavailable",
            ));
        }
        let immediate_handler = Arc::clone(&handler);
        let value = match manager_guard.execute_request_with_host_gateway(
            request_id.clone(),
            XINGSHI_FORMAL_SUBMIT_OPERATION.to_owned(),
            trace.clone(),
            payload,
            cancellation,
            (|_| {}, move |host_request| immediate_handler(host_request)),
        ) {
            Ok(value) => value,
            Err(error) => {
                manager_guard.unregister_background_host_request_handler(&request_id);
                return Err(XingshiFormalSidecarFailure::from_sidecar(&error));
            }
        };
        let submitted: SidecarFormalSubmitResult = match serde_json::from_value(value) {
            Ok(submitted) => submitted,
            Err(_) => {
                manager_guard.unregister_background_host_request_handler(&request_id);
                return Err(XingshiFormalSidecarFailure::local(
                    "xingshi.formal_response_invalid",
                ));
            }
        };
        let previous_parent = {
            let mut authorities = self.xingshi_formal_host_authorities.lock().map_err(|_| {
                manager_guard.unregister_background_host_request_handler(&request_id);
                XingshiFormalSidecarFailure::local("beichen.state_unavailable")
            })?;
            authorities.insert(submitted.beichen_run_id.clone(), request_id.clone())
        };
        if let Some(previous_parent) = previous_parent {
            manager_guard.unregister_background_host_request_handler(&previous_parent);
        }
        drop(manager_guard);
        let owner_is_current = self.inner.lock().is_ok_and(|inner| {
            inner.desired_owner.as_ref() == Some(&owner)
                && inner.active.as_ref().is_some_and(|active| {
                    Self::active_matches_owner(active, &owner)
                        && active.worker_generation == worker_generation
                        && Arc::ptr_eq(&active.manager, &manager)
                })
        });
        if !owner_is_current {
            self.release_xingshi_formal_host_authority(&submitted.beichen_run_id);
            return Err(XingshiFormalSidecarFailure::local(
                "beichen.request_owner_mismatch",
            ));
        }
        Ok(submitted)
    }

    fn xingshi_formal_active_manager(
        &self,
    ) -> Result<
        (DesiredBeichenOwner, u64, Arc<Mutex<BeichenSidecarManager>>),
        XingshiFormalSidecarFailure,
    > {
        let inner = self
            .inner
            .lock()
            .map_err(|_| XingshiFormalSidecarFailure::local("beichen.state_unavailable"))?;
        let owner = inner.desired_owner.as_ref().cloned();
        let active = inner.active.as_ref();
        validate_xingshi_formal_active_state(
            owner.is_some(),
            active.is_some(),
            owner.as_ref().is_some_and(|owner| {
                active.is_some_and(|active| Self::active_matches_owner(active, owner))
            }),
            active.is_some_and(|active| active.repair_mode),
        )?;
        let owner = owner
            .ok_or_else(|| XingshiFormalSidecarFailure::local("beichen.identity_not_bound"))?;
        let active = active.ok_or_else(XingshiFormalSidecarFailure::not_running)?;
        Ok((owner, active.worker_generation, Arc::clone(&active.manager)))
    }

    fn release_xingshi_formal_host_authority(&self, beichen_run_id: &str) -> bool {
        let parent_request_id = self
            .xingshi_formal_host_authorities
            .lock()
            .ok()
            .and_then(|mut authorities| authorities.remove(beichen_run_id));
        let Some(parent_request_id) = parent_request_id else {
            return false;
        };
        let manager = self.inner.lock().ok().and_then(|inner| {
            inner
                .active
                .as_ref()
                .map(|active| Arc::clone(&active.manager))
        });
        if let Some(manager) = manager
            && let Ok(mut manager) = manager.lock()
        {
            manager.unregister_background_host_request_handler(&parent_request_id);
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn xingshi_formal_host_authority_count_for_test(&self) -> usize {
        self.xingshi_formal_host_authorities
            .lock()
            .map_or(usize::MAX, |authorities| authorities.len())
    }

    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        self.revoke_shared_services_for_shutdown();
        self.cancel_all_operations();
        let _ = self.deactivate(StopReason::ApplicationShutdown);
    }

    fn revoke_shared_services_for_shutdown(&self) {
        // Synchronize with a publisher that observed the old shutdown bit.
        let owner = self.inner.lock().ok().and_then(|inner| {
            let owner = inner.desired_owner.as_ref()?;
            Some(crate::channel_state::ChannelOwner {
                person_id: owner.person_id.clone(),
                identity_epoch: owner.identity_epoch,
                worker_generation: inner.active.as_ref()
                    .filter(|active| Self::active_matches_owner(active, owner))
                    .map_or_else(|| inner.next_worker_generation.saturating_sub(1), |active| active.worker_generation),
            })
        });
        let published = self.sequence_worker.lock().ok().and_then(|mut slot| slot.take());
        if let Some((_, port)) = published.as_ref() { port.revoke(); }
        if let Some((_, _, port)) = self.furnace_worker.lock().ok().and_then(|mut slot| slot.take()) { port.revoke(); }
        if let Some(state) = self.channel_state.get() {
            if let Some((binding, _)) = published.as_ref() {
                let _ = state.signal_fence_current(binding, false);
            }
            if let Some(owner) = owner.as_ref().filter(|owner| {
                published.as_ref().is_none_or(|(binding, _)| binding != *owner)
            }) {
                let _ = state.signal_fence_current(owner, false);
            }
        }
    }

    pub fn llm_role_status(
        &self,
        person_id: &str,
        trace: &TraceContext,
    ) -> Result<BeichenLlmRoleStatus, Box<ErrorEnvelope>> {
        let payload = serde_json::to_value(BeichenLlmRoleStatusRequest {})
            .map_err(|_| beichen_internal_error(trace, "beichen.request_invalid"))?;
        let request_id = format!(
            "beichen-role-status-{}",
            self.llm_request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let cancellation = match self.try_begin_private_operation(&request_id, person_id, false) {
            Ok(cancellation) => cancellation,
            Err("beichen.operation_busy") => {
                let pid = self.sidecar_pid.load(Ordering::Acquire);
                if let Ok(pid) = u32::try_from(pid)
                    && pid != 0
                    && let Some(cached) = self.cached_llm_role_status(person_id, pid)
                {
                    return Ok(cached);
                }
                return Err(beichen_internal_error(
                    trace,
                    "beichen.llm_role_status_busy",
                ));
            }
            Err(code) => return Err(beichen_internal_error(trace, code)),
        };
        let result = (|| {
            let lease = self
                .operation_lease(&request_id, &cancellation)
                .map_err(|code| beichen_internal_error(trace, code))?;
            self.operation_owner_is_current(&lease)
                .map_err(|code| beichen_internal_error(trace, code))?;
            let mut manager = lease
                .manager
                .lock()
                .map_err(|_| beichen_internal_error(trace, "beichen.state_unavailable"))?;
            let snapshot = manager.snapshot();
            if snapshot.phase != ProcessPhase::Running
                || manager.readiness() != BeichenReadiness::RuntimeReady
            {
                return Err(beichen_internal_error(trace, "beichen.not_running"));
            }
            let pid = snapshot
                .operating_system_pid
                .ok_or_else(|| beichen_internal_error(trace, "beichen.not_running"))?;
            let value = manager
                .execute_request_with_timeout(
                    request_id.clone(),
                    BEICHEN_LLM_ROLE_STATUS_OPERATION.to_owned(),
                    trace.clone(),
                    payload,
                    Duration::from_secs(5),
                    cancellation.as_ref(),
                    |_| {},
                )
                .map_err(|_| beichen_internal_error(trace, "beichen.request_failed"))?;
            let current_pid = manager.snapshot().operating_system_pid;
            drop(manager);
            self.operation_owner_is_current(&lease)
                .map_err(|code| beichen_internal_error(trace, code))?;
            if current_pid != Some(pid) {
                self.record_sidecar_pid(current_pid);
                return Err(beichen_internal_error(
                    trace,
                    "beichen.request_owner_mismatch",
                ));
            }
            let status: BeichenLlmRoleStatus = serde_json::from_value(value)
                .map_err(|_| beichen_internal_error(trace, "beichen.response_invalid"))?;
            self.record_sidecar_pid(Some(pid));
            if let Ok(mut cache) = self.llm_role_status_cache.lock() {
                *cache = Some(CachedBeichenLlmRoleStatus {
                    person_id: person_id.to_owned(),
                    pid,
                    status: status.clone(),
                });
            }
            Ok(status)
        })();
        self.finish_operation(&request_id, &cancellation);
        result
    }

    pub(crate) fn llm_role_status_observation(
        &self,
        person_id: &str,
        trace: &TraceContext,
    ) -> Result<BeichenLlmRoleStatus, &'static str> {
        let (value, _, _) = self.observe_owned_readonly(person_id, trace, BEICHEN_LLM_ROLE_STATUS_OPERATION)?;
        decode_llm_role_status_observation(value)
    }

    pub(crate) fn plugin_channel_catalog_observation(
        &self,
        person_id: &str,
        trace: &TraceContext,
    ) -> Result<Value, &'static str> {
        let (mut value, epoch, worker) = self.observe_owned_readonly(
            person_id, trace, "settings.plugin_channel_catalog.read",
        )?;
        let object = value.as_object_mut().ok_or("beichen.response_invalid")?;
        object.insert("identity_epoch".to_owned(), json!(epoch));
        object.insert("worker_generation".to_owned(), json!(worker));
        Ok(value)
    }

    fn observe_owned_readonly(
        &self,
        person_id: &str,
        trace: &TraceContext,
        operation: &'static str,
    ) -> Result<(Value, u64, u64), &'static str> {
        if !valid_person_id(person_id) || trace.validate().is_err() {
            return Err("beichen.request_invalid");
        }
        let busy = "beichen.llm_role_status_busy";
        if self.shutting_down.load(Ordering::Acquire)
            || self.observation_business_waiters.load(Ordering::Acquire) != 0
        {
            return Err(busy);
        }
        let _profile = self
            .profile_transition
            .try_read()
            .map_err(|error| match error {
                TryLockError::WouldBlock => busy,
                TryLockError::Poisoned(_) => "beichen.state_unavailable",
            })?;
        {
            let cancellations = self.cancellations.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => busy,
                TryLockError::Poisoned(_) => "beichen.state_unavailable",
            })?;
            if !cancellations.is_empty() {
                return Err(busy);
            }
        }
        let (owner, generation, manager) = {
            let inner = self.inner.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => busy,
                TryLockError::Poisoned(_) => "beichen.state_unavailable",
            })?;
            let owner = inner.desired_owner.as_ref().ok_or("beichen.not_ready")?;
            let active = inner.active.as_ref().ok_or("beichen.not_ready")?;
            if owner.person_id != person_id {
                return Err("beichen.identity_owner_mismatch");
            }
            if inner.lifecycle != DesktopBeichenLifecycle::NormalReady
                || !Self::active_matches_owner(active, owner)
                || active.repair_mode
            {
                return Err("beichen.not_ready");
            }
            (
                owner.clone(),
                active.worker_generation,
                active.manager.clone(),
            )
        };
        let should_yield = || {
            if self.shutting_down.load(Ordering::Acquire)
                || self.observation_business_waiters.load(Ordering::Acquire) != 0
            {
                return true;
            }
            match self.cancellations.try_lock() {
                Ok(cancellations) if cancellations.is_empty() => {}
                _ => return true,
            }
            match self.inner.try_lock() {
                Ok(inner) => {
                    inner.lifecycle != DesktopBeichenLifecycle::NormalReady
                        || inner.desired_owner.as_ref() != Some(&owner)
                        || inner.active.as_ref().is_none_or(|active| {
                            active.worker_generation != generation
                                || !Self::active_matches_owner(active, &owner)
                                || !Arc::ptr_eq(&active.manager, &manager)
                        })
                }
                _ => true,
            }
        };
        if should_yield() {
            return Err(busy);
        }
        let mut worker = manager.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => busy,
            TryLockError::Poisoned(_) => "beichen.state_unavailable",
        })?;
        if worker.snapshot().phase != ProcessPhase::Running
            || worker.readiness() != BeichenReadiness::RuntimeReady
        {
            return Err("beichen.not_ready");
        }
        let value = worker
            .observe_readonly_request(
                format!(
                    "beichen-owner-observe-{}",
                    self.llm_request_sequence.fetch_add(1, Ordering::Relaxed)
                ),
                operation.to_owned(),
                trace.clone(),
                json!({}),
                Duration::from_millis(150),
                &should_yield,
            )
            .map_err(|error| match error.kind() {
                BeichenSidecarErrorKind::ProtocolTimedOut
                | BeichenSidecarErrorKind::RequestTimedOut
                | BeichenSidecarErrorKind::RequestCancelled => busy,
                _ => "beichen.llm_role_status_unavailable",
            })?;
        drop(worker);
        if should_yield() {
            return Err(busy);
        }
        Ok((value, owner.identity_epoch, generation))
    }

    pub(crate) fn settings_operation(
        &self,
        person_id: &str,
        operation: &str,
        payload: serde_json::Value,
        trace: &TraceContext,
    ) -> Result<serde_json::Value, Box<ErrorEnvelope>> {
        if !matches!(
            operation,
            "settings.prompt.read"
                | "settings.notebook.read"
                | "settings.notebook.save"
                | "settings.work_mode.read"
                | "settings.work_mode.switch"
                | "settings.sequence.monitoring.read"
                | "settings.sequence.monitoring.rules"
                | "settings.sequence.monitoring.caller_access"
        ) {
            return Err(beichen_internal_error(trace, "beichen.request_invalid"));
        }
        self.bounded_sidecar_operation(person_id, operation, payload, trace)
    }

    pub(crate) fn channel_management_operation(
        &self,
        person_id: &str,
        operation: &str,
        payload: Value,
        trace: TraceContext,
    ) -> Result<Value, &'static str> {
        if self.channel_state.get().is_none() || !matches!(operation,
            "beichen.channels.snapshot" | "beichen.channels.apply" | "beichen.channels.test"
            | "beichen.search.channels.snapshot" | "beichen.search.channels.apply")
        {
            return Err("beichen.channels.management_unavailable");
        }
        let _profile = self.try_normal_profile_read(person_id)?;
        let manager = {
            let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            let owner = inner.desired_owner.as_ref().ok_or("beichen.not_ready")?;
            let active = inner.active.as_ref().filter(|active| {
                !active.repair_mode && owner.person_id == person_id && Self::active_matches_owner(active, owner)
            }).ok_or("beichen.not_ready")?;
            Arc::clone(&active.manager)
        };
        let mut manager = lock_beichen_manager_until(&manager, Instant::now() + Duration::from_millis(200),
            "beichen.channels.busy")?;
        let witness = manager.worker_generation_witness();
        let result = Self::exchange_channel_owner(&mut manager, operation, trace, payload, Duration::from_secs(12));
        if !witness.is_current() {
            return Err("beichen.channels.result_unknown");
        }
        result
    }

    fn read_channel_owner_grants(manager: &mut BeichenSidecarManager) -> Result<crate::channel_state::ChannelGrants, &'static str> {
        let trace = TraceContext::root(crate::ipc::random_hex(16)?, crate::ipc::random_hex(8)?)
            .map_err(|_| "beichen.trace_unavailable")?;
        let result = Self::exchange_channel_owner(manager, "beichen.channels.fence", trace, json!({}), Duration::from_secs(1))?;
        crate::channel_state::ChannelGrants::from_owner(result)
    }

    fn exchange_channel_owner(
        manager: &mut BeichenSidecarManager,
        operation: &str,
        trace: TraceContext,
        payload: Value,
        timeout: Duration,
    ) -> Result<Value, &'static str> {
        let deadline = Instant::now() + timeout;
        let request = manager.submit_channel_owner_request(operation, trace, payload).map_err(|error| channel_owner_failure(&error))?;
        loop {
            match manager.poll_library_request(&request) {
                Ok(Some(value)) => return Ok(value),
                Ok(None) if Instant::now() < deadline => {}
                Ok(None) => {
                    manager.retire_library_request(request);
                    return Err("beichen.channels.result_unknown");
                }
                Err(error) => {
                    manager.retire_library_request(request);
                    return Err(channel_owner_failure(&error));
                }
            }
        }
    }

    pub(crate) fn sovits_import_worker_scope(&self, person_id: &str) -> Result<(u64, u64), &'static str> {
        self.native_settings_worker_scope(person_id)
    }

    fn native_settings_active<'a>(inner: &'a BeichenDesktopInner, person_id: &str) -> Result<&'a ActiveBeichen, &'static str> {
        let owner = inner.desired_owner.as_ref().filter(|owner| owner.person_id == person_id)
            .ok_or("beichen.identity_owner_mismatch")?;
        inner.active.as_ref().filter(|active| Self::active_matches_owner(active, owner)
            && !active.repair_mode && inner.lifecycle == DesktopBeichenLifecycle::NormalReady)
            .ok_or("beichen.not_ready")
    }

    pub(crate) fn native_settings_worker_scope(&self, person_id: &str) -> Result<(u64, u64), &'static str> {
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        let active = Self::native_settings_active(&inner, person_id)?;
        Ok((active.identity_epoch, active.worker_generation))
    }

    fn sequence_monitoring_worker_scope(&self, person_id: &str) -> Result<SequenceMonitoringWorker, &'static str> {
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        let active = Self::native_settings_active(&inner, person_id)?;
        Ok(SequenceMonitoringWorker {
            identity_epoch: active.identity_epoch,
            generation: active.worker_generation,
            manager: Arc::clone(&active.manager),
        })
    }

    pub(crate) fn sequence_skill_reveal_locator(
        &self, person_id: &str, worker: (u64, u64), selection: Value, trace: &TraceContext,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        self.bounded_sidecar_operation_for_worker(person_id, "settings.sequence.skill_reveal",
            |managed_generation| json!({"owner_person_id":person_id,"worker_generation":managed_generation,"selection":selection}),
            trace, Some(worker))
    }

    pub(crate) fn sequence_edit_settings(
        &self, person_id: &str, worker: (u64, u64), mut payload: Value, trace: &TraceContext,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        self.bounded_sidecar_operation_for_worker(person_id, "settings.sequence.edit",
            |managed_generation| {
                payload["worker_generation"] = json!(managed_generation);
                payload
            }, trace, Some(worker))
    }

    pub(crate) fn publish_sequence_edit_locked(
        &self, identity: &crate::auth::DesktopIdentityState, scope: &crate::auth::AuthenticatedInterconnectScope,
        executor: &yichen_managed_sidecar::ManagedSidecarSequencePort, issuer: &Value,
        payload: Value, timeout: Duration, workbench_current: impl FnOnce() -> bool,
    ) -> Result<Value, &'static str> {
        use yichen_managed_sidecar::{ManagedSidecarSequenceError, ManagedSidecarSequenceOperation};
        const DENIED: &str = "beichen.sequence.edit_denied";
        let software = match issuer.get("kind").and_then(Value::as_str) {
            Some("beichen") => true,
            Some("person") => false,
            _ => return Err(DENIED),
        };
        let owner = &scope.native.owner_person_id;
        let (_, governance, workspace, _operation) = governance_reader_binding(
            &self.xingshi_cognition_reader, owner, Some(&scope.native.personal_workspace_id))?;
        let lookup = RuntimeIdentityResolveRequest {
            workspace_id: workspace,
            ingress_domain: yichen_xingshi_runtime::YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
            stable_endpoint: yichen_xingshi_runtime::BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
            channel_account_id: scope.native.native_principal_id.clone(),
        };
        let dispatched = std::cell::Cell::new(false);
        governance.with_sequence_revision_authority(&lookup, software, |live| {
            if serde_json::to_value(live).map_err(|_| DENIED)? != *issuer || !executor.is_current() {
                return Ok(json!({"state":"rejected","code":DENIED}));
            }
            let _epoch = identity.enter_interconnect_commit(scope)?;
            if !workbench_current() || !executor.is_current() {
                return Ok(json!({"state":"rejected","code":DENIED}));
            }
            // Local commit only: no manager/profile lock, reverse Workbench,
            // PG/host callback or process start under the original fences.
            dispatched.set(true);
            Ok(match executor.request(ManagedSidecarSequenceOperation::Edit, payload, timeout) {
                Ok(value) => value,
                Err(ManagedSidecarSequenceError::OutcomeUnknown) => json!({"state":"outcome_unknown"}),
                Err(ManagedSidecarSequenceError::Busy) => json!({"state":"busy"}),
                Err(_) => json!({"state":"rejected","code":DENIED}),
            })
        }).unwrap_or_else(|_| Ok(if dispatched.get() { json!({"state":"outcome_unknown"}) }
                                else { json!({"state":"rejected","code":DENIED}) }))
    }

    pub(crate) fn sovits_import_operation(
        &self,
        person_id: &str,
        worker: (u64, u64),
        operation: &str,
        payload: Value,
        trace: &TraceContext,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        use crate::beichen_sovits_import::{SELECT_OPERATION, START_OPERATION};
        if !matches!(operation, SELECT_OPERATION | START_OPERATION) {
            return Err(beichen_internal_error(trace, "beichen.request_invalid"));
        }
        self.bounded_sidecar_operation_for_worker(person_id, operation, |_| payload, trace, Some(worker))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn framework_native_server_message(
        &self,
        identity: &crate::auth::DesktopIdentityState,
        scope: &crate::auth::AuthenticatedInterconnectScope,
        creator: crate::server_runtime_binding::VerifiedLocalServerCreator,
        message: Value,
        native_content: Option<Value>,
        read_current: NativeServerCurrentRead,
        native_commit: NativeServerCommitFence,
        trace: &TraceContext,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        let person_id = creator.formal_person_account_id().to_owned();
        let invalid = "beichen.connector_ingress_authority_scope_mismatch";
        validate_native_conversation_content(&message, native_content.as_ref())
            .map_err(|code| beichen_internal_error(trace, code))?;
        if person_id != scope.native.owner_person_id
            || message.get("account_id") != Some(&json!(person_id))
            || message.get("actor_kind") != Some(&json!("user"))
            || message.get("transport") != Some(&json!("server"))
            || message.get("origin") != Some(&creator.origin_v2(identity, scope)
                .map_err(|code| beichen_internal_error(trace, code))?) {
            return Err(beichen_internal_error(trace, invalid));
        }
        (read_current)().map_err(|code| beichen_internal_error(trace, code))?;
        let (_, governance, database_workspace_id, _read_operation) = governance_reader_binding(
            &self.xingshi_cognition_reader, &person_id, Some(&scope.native.personal_workspace_id))
            .map_err(|code| beichen_internal_error(trace, code))?;
        governance.try_read_current_installation_person(&yichen_xingshi_runtime::ReadCurrentInstallationPersonRequest {
            workspace_id: database_workspace_id.clone(),
            host_native_principal_id: creator.native_principal_id().to_owned(),
            exact_channel: Some(RuntimeIdentityResolveRequest {
                workspace_id: database_workspace_id, ingress_domain: "external_channel".to_owned(),
                stable_endpoint: format!("yichen_framework:{}", message.get("workspace_id").and_then(Value::as_str)
                    .ok_or_else(|| beichen_internal_error(trace, invalid))?),
                channel_account_id: person_id.clone(),
            }),
        }).map_err(|error| beichen_internal_error(trace, map_governance_storage_error(error)))?;
        drop(_read_operation);
        let expected_owner_scope = {
            let inner = self.inner.lock().map_err(|_| beichen_internal_error(trace, "beichen.state_unavailable"))?;
            let owner = inner.desired_owner.as_ref().filter(|owner| owner.person_id == person_id)
                .ok_or_else(|| beichen_internal_error(trace, invalid))?;
            let active = inner.active.as_ref().filter(|active| Self::active_matches_owner(active, owner)
                && !active.repair_mode && active.worker_generation > 0)
                .ok_or_else(|| beichen_internal_error(trace, invalid))?;
            ConnectorIngressOwnerScope { owner: owner.clone(), worker_generation: active.worker_generation }
        };
        let inner = self.inner.clone();
        let commit_current: NativeServerCommitFence = Arc::new(move |commit| native_commit(&mut || {
            let inner = inner.lock().map_err(|_| "beichen.state_unavailable")?;
            if inner.desired_owner.as_ref() != Some(&expected_owner_scope.owner)
                || !inner.active.as_ref().is_some_and(|active| Self::active_matches_owner(active, &expected_owner_scope.owner)
                    && active.worker_generation == expected_owner_scope.worker_generation && !active.repair_mode) {
                return Err(invalid);
            }
            commit()
        }));
        let reference = ipc::fresh_trace().map_err(|code| beichen_internal_error(trace, code))?.trace_id;
        let workspace = message.get("workspace_id").and_then(Value::as_str).ok_or_else(|| beichen_internal_error(trace, invalid))?;
        let conversation = message.get("conversation_id").and_then(Value::as_str).ok_or_else(|| beichen_internal_error(trace, invalid))?;
        let kind = message.get("conversation_kind").and_then(Value::as_str).ok_or_else(|| beichen_internal_error(trace, invalid))?;
        let mut trusted = TrustedCognitionContext::new("yichen_framework".to_owned(), workspace.to_owned(),
            person_id.clone(), format!("framework:{workspace}:{kind}:{conversation}"));
        let capture = Arc::new(CapturedNativeServerMessage {
            reference: reference.clone(), creator, message: message.clone(), native_content: native_content.clone(),
            authorities: Arc::downgrade(&self.connector_ingress_host_authorities),
            read_current, commit_current,
        });
        trusted.native_server_basis = Some(NativeServerIdentityBasis::Captured(capture.clone()));
        let now = Instant::now();
        (capture.commit_current)(&mut || {
            let mut retained = self.connector_ingress_host_authorities.lock().map_err(|_| "beichen.state_unavailable")?;
            retained.retain(|_, authority| authority.expires_at > now);
            if retained.len() >= MAX_CONNECTOR_INGRESS_HOST_AUTHORITIES { return Err("beichen.connector_ingress_authority_limit"); }
            retained.insert(reference.clone(), ConnectorIngressHostAuthority {
                event_id: String::new(), run_id: None, trusted_context: trusted.clone(),
                workspace_id: scope.native.personal_workspace_id.clone(),
                trusted_desktop_outbound_context: None, internal_notice_owner_scope: None,
                migration_scope: None, trace_id: trace.trace_id.clone(),
                expires_at: now + CONNECTOR_INGRESS_HOST_AUTHORITY_TTL,
            });
            Ok(())
        }).map_err(|code| beichen_internal_error(trace, code))?;
        let mut payload = json!({"message":message,"native_proof_ref":reference});
        if let Some(content) = native_content { payload["native_content"] = content; }
        let result = self.framework_operation(&person_id, "framework.server.message.submit", payload, trace);
        // A late accepted run keeps its original authority even if the command response was lost.
        if result.is_ok() && let Ok(mut retained) = self.connector_ingress_host_authorities.lock() {
            if retained.get(&reference).is_some_and(|authority| authority.run_id.is_none()) {
                retained.remove(&reference);
            }
        }
        result
    }

    /// PDI receiver capture uses the original bounded ingress authority owner.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn framework_native_pdi_operation(
        &self, scope: &crate::auth::AuthenticatedInterconnectScope, receiver: Value,
        message: Option<Value>, operation: &str, mut payload: Value,
        read_current: NativeServerCurrentRead, native_commit: NativeServerCommitFence,
        check_source_selection: NativeServerCurrentRead,
        trace: &TraceContext,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        let invalid = "beichen.connector_ingress_authority_scope_mismatch";
        let person = &scope.native.owner_person_id;
        let native_content = payload.as_object_mut().ok_or_else(|| beichen_internal_error(trace, invalid))?
            .remove("native_content");
        if let Some(content) = native_content.as_ref() {
            validate_native_conversation_content(message.as_ref().ok_or_else(|| beichen_internal_error(trace, invalid))?, Some(content))
                .map_err(|code| beichen_internal_error(trace, code))?;
        }
        if receiver.get("version") != Some(&json!(1))
            || receiver.get("person_id") != Some(&json!(person))
            || receiver.get("device_id") != Some(&json!(scope.native.device_id))
            || receiver.get("source_workspace_id") != Some(&json!(scope.native.personal_workspace_id))
            || receiver.get("native_principal_id") != Some(&json!(scope.native.native_principal_id))
            || (message.is_some() != matches!(operation,"framework.pdi.message.submit"|"framework.pdi.run.rebind"
                |"framework.pdi.workbench.prepare"|"framework.pdi.workbench.run.rebind")) {
            return Err(beichen_internal_error(trace, invalid));
        }
        (read_current)().map_err(|code| beichen_internal_error(trace, code))?;
        let expected = {
            let inner = self.inner.lock().map_err(|_| beichen_internal_error(trace, "beichen.state_unavailable"))?;
            let owner = inner.desired_owner.as_ref().filter(|owner| owner.person_id == *person)
                .ok_or_else(|| beichen_internal_error(trace, invalid))?;
            let active = inner.active.as_ref().filter(|active| Self::active_matches_owner(active, owner)
                && !active.repair_mode && active.worker_generation > 0)
                .ok_or_else(|| beichen_internal_error(trace, invalid))?;
            ConnectorIngressOwnerScope { owner:owner.clone(), worker_generation:active.worker_generation }
        };
        let inner = self.inner.clone();
        let owner_scope = expected.clone();
        let check_owner_current: NativeServerCurrentRead = Arc::new(move || {
            let inner = inner.lock().map_err(|_| "beichen.state_unavailable")?;
            if inner.desired_owner.as_ref() != Some(&owner_scope.owner)
                || !inner.active.as_ref().is_some_and(|active| Self::active_matches_owner(active, &owner_scope.owner)
                    && active.worker_generation == owner_scope.worker_generation && !active.repair_mode) { return Err(invalid); }
            Ok(())
        });
        let inner = self.inner.clone();
        let commit_current: NativeServerCommitFence = Arc::new(move |commit| native_commit(&mut || {
            let inner = inner.lock().map_err(|_| "beichen.state_unavailable")?;
            if inner.desired_owner.as_ref() != Some(&expected.owner)
                || !inner.active.as_ref().is_some_and(|active| Self::active_matches_owner(active, &expected.owner)
                    && active.worker_generation == expected.worker_generation && !active.repair_mode) { return Err(invalid); }
            commit()
        }));
        let reference = ipc::fresh_trace().map_err(|code| beichen_internal_error(trace, code))?.trace_id;
        let (workspace, actor, session) = if let Some(message) = message.as_ref() {
            let relay=message.get("route_version")==Some(&json!("pdi.desktop.v2"));
            if relay {
                native_pdi_route_v2(message,&receiver).map_err(|code|beichen_internal_error(trace,code))?;
                if let Some(person) = pdi_same_person(message,&receiver) {
                    let (_,governance,database_workspace_id,_read)=governance_reader_binding(
                        &self.xingshi_cognition_reader,person,Some(&scope.native.personal_workspace_id))
                        .map_err(|code|beichen_internal_error(trace,code))?;
                    governance.try_read_current_installation_person(&yichen_xingshi_runtime::ReadCurrentInstallationPersonRequest {
                        workspace_id:database_workspace_id.clone(),
                        host_native_principal_id:scope.native.native_principal_id.clone(),
                        exact_channel:Some(RuntimeIdentityResolveRequest {workspace_id:database_workspace_id,
                            ingress_domain:"external_channel".into(),stable_endpoint:format!("yichen_framework:{}",
                                message["workspace_id"].as_str().ok_or_else(||beichen_internal_error(trace,invalid))?),
                            channel_account_id:person.to_owned()})
                    }).map_err(|error|beichen_internal_error(trace,map_governance_storage_error(error)))?;
                }
            }
            else if message.get("workspace_id") != receiver.get("host_workspace_id")
                || message.get("host_device_id") != receiver.get("host_device_id") { return Err(beichen_internal_error(trace, invalid)); }
            let text = |key| message.get(key).and_then(Value::as_str).map(str::to_owned)
                .ok_or_else(|| beichen_internal_error(trace, invalid));
            let session=if relay {format!("framework:pdi.desktop.v2:{}:{}:{}",pdi_canonical_digest(&json!([
                message["host_source_ref"],message["delivery"]["scope"],message["delivery"]["target_source_ref"]]))
                    .map_err(|code|beichen_internal_error(trace,code))?,text("conversation_kind")?,text("conversation_id")?)}
                else {format!("framework:pdi.desktop.v1:{}:{}:{}:{}",text("host_device_id")?,text("workspace_id")?,
                    text("conversation_kind")?,text("conversation_id")?)};
            (text("workspace_id")?, text("account_id")?, session)
        } else { (scope.native.personal_workspace_id.clone(), scope.native.native_principal_id.clone(), "framework:pdi.control".to_owned()) };
        let workbench_feedback=if matches!(operation,"framework.pdi.workbench.prepare"|"framework.pdi.workbench.run.rebind") {
            let object=payload.as_object_mut().ok_or_else(||beichen_internal_error(trace,invalid))?;
            let owner_event=object.remove("owner_event").ok_or_else(||beichen_internal_error(trace,invalid))?;
            let root_sha256=native_pdi_media_event_sha256(message.as_ref().ok_or_else(||beichen_internal_error(trace,invalid))?,
                &receiver,&owner_event,true,native_content.as_ref()).map_err(|code|beichen_internal_error(trace,code))?;
            Some(NativePdiWorkbenchFeedbackScope {
                task_id:connector_ingress_text(object,"task_id",128).map_err(|code|beichen_internal_error(trace,code))?,
                owner_run_id:connector_ingress_text(object,"owner_run_id",128).map_err(|code|beichen_internal_error(trace,code))?,
                root_sha256,
                feedback_run_id:object.get("run_id").map(|value|value.as_str().map(str::to_owned)
                    .ok_or_else(||beichen_internal_error(trace,invalid))).transpose()?,
            })
        } else {None};
        let capture = Arc::new(CapturedNativePdi { reference:reference.clone(), receiver, message, native_content,
            read_current, commit_current, check_owner_current, control_operation:operation.to_owned(),
            authorities:Arc::downgrade(&self.connector_ingress_host_authorities),check_source_selection,workbench_feedback });
        let mut trusted = TrustedCognitionContext::new("yichen_framework".to_owned(), workspace, actor, session);
        trusted.native_pdi_basis = Some(NativePdiIdentityBasis { capture:capture.clone(), event_sha256:None, activation_ready:false });
        let now = Instant::now();
        (capture.commit_current)(&mut || {
            let mut retained = self.connector_ingress_host_authorities.lock().map_err(|_| "beichen.state_unavailable")?;
            retained.retain(|_, value| value.expires_at > now);
            if retained.len() >= MAX_CONNECTOR_INGRESS_HOST_AUTHORITIES { return Err("beichen.connector_ingress_authority_limit"); }
            retained.insert(reference.clone(), ConnectorIngressHostAuthority { event_id:String::new(), run_id:None,
                trusted_context:trusted.clone(), workspace_id:scope.native.personal_workspace_id.clone(),
                trusted_desktop_outbound_context:None, internal_notice_owner_scope:None, migration_scope:None,
                trace_id:trace.trace_id.clone(), expires_at:now + CONNECTOR_INGRESS_HOST_AUTHORITY_TTL });
            Ok(())
        }).map_err(|code| beichen_internal_error(trace, code))?;
        if operation=="framework.pdi.workbench.prepare" {
            return Ok(json!({"native_feedback_ref":reference}));
        }
        let object = payload.as_object_mut().ok_or_else(|| beichen_internal_error(trace, invalid))?;
        if let Some(message) = capture.message.as_ref() {
            object.insert("message".to_owned(), message.clone());
            object.insert("native_proof_ref".to_owned(), json!(reference));
            if operation == "framework.pdi.message.submit" && let Some(content) = capture.native_content.as_ref() {
                object.insert("native_content".to_owned(), content.clone());
            }
        } else { object.insert("native_scope_ref".to_owned(), json!(reference)); }
        let mut result = self.framework_operation(person, operation, payload, trace);
        let expected_scope = pdi_canonical_digest(&json!(["pdi.desktop.ack.scope.v1",capture.receiver]))
            .map_err(|code| beichen_internal_error(trace,code))?;
        let activation_ready = (operation == "framework.pdi.activation.inventory" || operation=="framework.pdi.activation.restore_v3")
            && result.as_ref().is_ok_and(|value|
            value.get("legacy_clear") == Some(&json!(true)) && value.get("admission_blocked") == Some(&json!(true))
                && value.get("scope_key") == Some(&json!(expected_scope))
                && (operation!="framework.pdi.activation.restore_v3" || value.get("has_accepted_v3")==Some(&json!(true))));
        let resume_ready=operation=="framework.pdi.activation.resume_evidence" && result.as_ref().is_ok_and(|value|
            value.get("no_accepted_v3")==Some(&json!(true)) && value.get("admission_blocked")==Some(&json!(true))
                && value.get("scope_key")==Some(&json!(expected_scope)));
        let ready=activation_ready || resume_ready;
        if ready {
            (capture.commit_current)(&mut || {
                let mut retained = self.connector_ingress_host_authorities.lock().map_err(|_| "beichen.state_unavailable")?;
                let current = retained.get_mut(&reference).ok_or(invalid)?;
                current.trusted_context.native_pdi_basis.as_mut().ok_or(invalid)?.activation_ready = true;
                Ok(())
            }).map_err(|code| beichen_internal_error(trace, code))?;
            if let Ok(value) = result.as_mut() { value.as_object_mut().ok_or_else(|| beichen_internal_error(trace, invalid))?
                .insert(if resume_ready {"native_resume_ref"} else {"native_activation_ref"}.to_owned(), json!(reference)); }
        }
        if let Ok(mut retained) = self.connector_ingress_host_authorities.lock() {
            if !ready && retained.get(&reference).is_some_and(|value| value.run_id.is_none()) { retained.remove(&reference); }
        }
        result
    }

    pub(crate) fn pdi_activation_evidence(&self, reference: &str,
        scope: &crate::auth::AuthenticatedInterconnectScope,
        stopped: Option<&crate::framework_connector::pdi::NativePdiStopConfirmation>) -> Result<NativePdiActivationEvidence, &'static str> {
        let retained = self.connector_ingress_host_authorities.lock().map_err(|_| "beichen.state_unavailable")?;
        let current = retained.get(reference).filter(|value| value.expires_at > Instant::now())
            .ok_or("beichen.connector_ingress_authority_unavailable")?;
        let basis = current.trusted_context.native_pdi_basis.as_ref().filter(|basis| basis.activation_ready)
            .ok_or("beichen.connector_ingress_authority_scope_mismatch")?;
        if !((basis.capture.control_operation=="framework.pdi.activation.restore_v3" && stopped.is_none())
            || (basis.capture.control_operation=="framework.pdi.activation.inventory"
                && stopped.is_some_and(|value| value.confirms(&basis.capture.receiver)))) {
            return Err("beichen.connector_ingress_authority_scope_mismatch");
        }
        Ok(NativePdiActivationEvidence { capture:basis.capture.clone(), scope:scope.clone(),
            authorities:Arc::downgrade(&self.connector_ingress_host_authorities) })
    }

    pub(crate) fn pdi_legacy_resume_evidence(&self,reference:&str,
        scope:&crate::auth::AuthenticatedInterconnectScope) -> Result<NativePdiLegacyResumeEvidence,&'static str> {
        let retained=self.connector_ingress_host_authorities.lock().map_err(|_|"beichen.state_unavailable")?;
        let current=retained.get(reference).filter(|value|value.expires_at>Instant::now())
            .ok_or("beichen.connector_ingress_authority_unavailable")?;
        let basis=current.trusted_context.native_pdi_basis.as_ref().filter(|basis|basis.activation_ready
            && basis.capture.control_operation=="framework.pdi.activation.resume_evidence")
            .ok_or("beichen.connector_ingress_authority_scope_mismatch")?;
        Ok(NativePdiLegacyResumeEvidence {inner:NativePdiActivationEvidence {capture:basis.capture.clone(),scope:scope.clone(),
            authorities:Arc::downgrade(&self.connector_ingress_host_authorities)}})
    }

    /// Selects the host runtime only. The external actor is supplied by the
    /// authenticated framework transport, never replaced with this person ID.
    pub(crate) fn framework_operation(
        &self,
        person_id: &str,
        operation: &str,
        payload: serde_json::Value,
        trace: &TraceContext,
    ) -> Result<serde_json::Value, Box<ErrorEnvelope>> {
        if operation == "framework.activity_snapshot" {
            if !payload.as_object().is_some_and(serde_json::Map::is_empty) {
                return Err(beichen_internal_error(trace, "beichen.request_invalid"));
            }
            let snapshot = self
                .activity_snapshot(person_id, "host-private")
                .map_err(|code| beichen_internal_error(trace, code))?;
            return Ok(snapshot
                .map(|value| {
                    json!({"stream_id":value.stream_id,
                "revision":value.revision,"channels":value.channels})
                })
                .unwrap_or(Value::Null));
        }
        if operation == "framework.live_barrier" {
            if !payload.as_object().is_some_and(serde_json::Map::is_empty) {
                return Err(beichen_internal_error(trace, "beichen.request_invalid"));
            }
            let (stream_id, sequence) = self
                .live_barrier(trace.clone(), person_id)
                .map_err(|code| beichen_internal_error(trace, code))?;
            return Ok(json!({"stream_id": stream_id, "sequence": sequence}));
        }
        if matches!(operation, "framework.session.list" | "framework.session.create"
            | "framework.session.rename" | "framework.session.close")
        {
            let _profile = self.native_session_profile(person_id)
                .map_err(|code| beichen_internal_error(trace, code))?;
            return self.exchange_owned_session_request(person_id, operation, trace.clone(), |_| payload)
                .map_err(|code| beichen_internal_error(trace, code));
        }
        if !matches!(
            operation,
            "framework.profile.read"
                | "framework.message.submit"
                | "framework.guest_media.message.submit"
                | "framework.server.message.submit"
                | "framework.responses.claim"
                | "framework.responses.settle"
                | "framework.pdi.message.submit"
                | "framework.pdi.responses.claim"
                | "framework.pdi.responses.settle"
                | "framework.pdi.acks.pending"
                | "framework.pdi.acks.confirmed"
                | "framework.pdi.activation.prepare"
                | "framework.pdi.activation.inventory"
                | "framework.pdi.activation.resume_v2"
                | "framework.pdi.activation.restore_v3"
                | "framework.pdi.activation.preflight"
                | "framework.pdi.activation.resume_evidence"
                | "framework.pdi.accepted.read"
                | "framework.pdi.run.rebind"
                | "framework.pdi.workbench.owner.read"
                | "framework.pdi.workbench.run.rebind"
                | "framework.pdi.workbench.accepted.read"
                | "framework.history.messages"
                | "framework.content_history"
                | "framework.content_media_snapshot"
                | "framework.runs.observe"
                | "framework.media_retention.read"
                | "framework.data_chart.maintain"
                | "framework.interaction.respond"
                | "framework.run.cancel"
                | "framework.settings.read"
                | "framework.settings.update"
                | "framework.live_poll"
        ) {
            return Err(beichen_internal_error(trace, "beichen.request_invalid"));
        }
        if matches!(
            operation,
            "framework.profile.read" | "framework.history.messages" | "framework.content_history"
                | "framework.content_media_snapshot" | "framework.runs.observe"
        ) {
            return self
                .exchange_conversation_history(operation, trace.clone(), person_id, payload)
                .map_err(|code| beichen_internal_error(trace, code));
        }
        self.bounded_sidecar_operation(person_id, operation, payload, trace)
    }

    fn bounded_sidecar_operation(
        &self,
        person_id: &str,
        operation: &str,
        payload: serde_json::Value,
        trace: &TraceContext,
    ) -> Result<serde_json::Value, Box<ErrorEnvelope>> {
        self.bounded_sidecar_operation_for_worker(person_id, operation, |_| payload, trace, None)
    }

    fn bounded_sidecar_operation_for_worker(
        &self,
        person_id: &str,
        operation: &str,
        payload_for_managed_generation: impl FnOnce(u64) -> Value,
        trace: &TraceContext,
        expected_worker: Option<(u64, u64)>,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        let request_id = format!(
            "beichen-host-{}",
            self.llm_request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let cancellation = if operation == "settings.sequence.monitoring.read" {
            let worker = self.sequence_monitoring_worker_scope(person_id)
                .map_err(|code| beichen_internal_error(trace, code))?;
            self.begin_sequence_monitoring_snapshot(&request_id, person_id, &worker, trace)
        } else {
            self.try_begin_private_operation(&request_id, person_id, false)
        }
            .map_err(|code| beichen_internal_error(trace, code))?;
        let result = (|| {
            let lease = self
                .operation_lease(&request_id, &cancellation)
                .map_err(|code| beichen_internal_error(trace, code))?;
            if expected_worker.is_some_and(|worker| worker != (lease.identity_epoch, lease.worker_generation)) {
                return Err(beichen_internal_error(trace, "beichen.request_owner_mismatch"));
            }
            self.operation_owner_is_current(&lease)
                .map_err(|code| beichen_internal_error(trace, code))?;
            let background = is_framework_background_operation(operation);
            let mut manager = if background {
                lease.manager.try_lock().map_err(|error| {
                    beichen_internal_error(trace, match error {
                        TryLockError::WouldBlock => "beichen.operation_busy",
                        TryLockError::Poisoned(_) => "beichen.state_unavailable",
                    })
                })?
            } else {
                lease.manager.lock()
                    .map_err(|_| beichen_internal_error(trace, "beichen.state_unavailable"))?
            };
            let pid = manager.snapshot().operating_system_pid;
            if pid.is_none() || manager.readiness() != BeichenReadiness::RuntimeReady {
                return Err(beichen_internal_error(trace, "beichen.not_running"));
            }
            // The desktop lease and the locked manager's bootstrap counter are separate clocks.
            let payload = payload_for_managed_generation(manager.worker_generation());
            let result = if background {
                manager.execute_beichen_background_request_with_timeout(
                    request_id.clone(),
                    operation.to_owned(),
                    trace.clone(),
                    payload,
                    BEICHEN_BACKGROUND_REQUEST_BUDGET,
                    cancellation.as_ref(),
                    |_| {},
                )
            } else {
                manager.execute_request_with_timeout(
                    request_id.clone(),
                    operation.to_owned(),
                    trace.clone(),
                    payload,
                    Duration::from_secs(5),
                    cancellation.as_ref(),
                    |_| {},
                )
            };
            let current_pid = manager.snapshot().operating_system_pid;
            drop(manager);
            let value = result.map_err(|error| {
                let retryability = if background {
                    Retryability::Automatic
                } else {
                    ordinary_beichen_request_retryability(error.kind(), error.failure_retryable())
                };
                beichen_dependency_error(trace, &stable_request_error_code(&error), retryability)
            })?;
            self.operation_owner_is_current(&lease)
                .map_err(|code| beichen_internal_error(trace, code))?;
            if current_pid != pid {
                return Err(beichen_internal_error(
                    trace,
                    "beichen.request_owner_mismatch",
                ));
            }
            Ok(value)
        })();
        self.finish_operation(&request_id, &cancellation);
        result
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    pub(crate) fn conversation_activity(
        &self,
    ) -> Result<crate::beichen_conversation_queue::BeichenConversationActivity, &'static str> {
        let _profile = self
            .profile_transition
            .try_read()
            .map_err(|_| "system_activity.beichen_profile_busy")?;
        self.conversation_admission.try_activity()
    }

    pub(crate) fn activity_service_running(&self) -> Option<bool> {
        let inner = self.inner.try_lock().ok()?;
        let Some(active) = inner.active.as_ref() else {
            return Some(false);
        };
        let manager = active.manager.try_lock().ok()?;
        Some(manager.snapshot().phase == ProcessPhase::Running)
    }

    pub(crate) fn runtime_root(&self) -> PathBuf {
        self.runtime_override.clone().unwrap_or_else(|| {
            self.data_root
                .program_root()
                .join("runtime/beichen-sidecar")
        })
    }

    pub(crate) fn vision_utility_roots(&self) -> (PathBuf, PathBuf, PathBuf) {
        let runtime = self.runtime_root();
        (
            runtime.join("beichen-sidecar.exe"),
            runtime.join("_internal"),
            self.data_root.directory(DataDirectory::BeichenSidecar),
        )
    }

    pub(crate) fn offline_notebook_restore_roots(
        &self,
        person_id: &str,
    ) -> Result<(PathBuf, PathBuf, PathBuf), &'static str> {
        let recovery = BeichenRecoveryCoordinator::new(&self.data_root, person_id)
            .map_err(|_| "beichen.profile_invalid")?;
        let runtime = self.runtime_root();
        Ok((
            runtime.join("beichen-sidecar.exe"),
            runtime.join("_internal"),
            recovery.canonical_root().to_path_buf(),
        ))
    }

    fn record_sidecar_pid(&self, pid: Option<u32>) {
        let pid = pid.map(u64::from).unwrap_or(0);
        if self.sidecar_pid.swap(pid, Ordering::AcqRel) != pid {
            self.clear_llm_role_status_cache();
        }
    }

    pub fn set_capability_registry_prompt(
        &self,
        projection: CapabilityRegistryPromptProjection,
    ) -> Result<(), &'static str> {
        let service = self
            .workbench_tools
            .lock()
            .map_err(|_| "yichen.workbench_tool_state_unavailable")?
            .clone();
        if let Some(service) = service {
            service.set_registry_prompt(projection.clone())?;
        }
        let mut current = self
            .capability_registry_prompt
            .lock()
            .map_err(|_| "yichen.capability_registry_state_unavailable")?;
        *current = Some(projection);
        Ok(())
    }

    pub fn clear_capability_registry_prompt(&self) -> Result<(), &'static str> {
        let mut current = self
            .capability_registry_prompt
            .lock()
            .map_err(|_| "yichen.capability_registry_state_unavailable")?;
        *current = current
            .take()
            .map(CapabilityRegistryPromptProjection::unavailable);
        let invalidated = current.clone();
        drop(current);
        if let Some(service) = self
            .workbench_tools
            .lock()
            .map_err(|_| "yichen.workbench_tool_state_unavailable")?
            .clone()
        {
            if let Some(projection) = invalidated {
                service.set_registry_prompt(projection)?;
            } else {
                service.clear_registry_prompt()?;
            }
        }
        Ok(())
    }

    pub fn capability_registry_prompt_snapshot(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Option<ScopedCapabilityRegistryPromptSnapshot> {
        self.capability_registry_prompt_projection()
            .and_then(|value| value.scoped(person_id, workspace_id).ok())
    }

    fn capability_registry_prompt_projection(&self) -> Option<CapabilityRegistryPromptProjection> {
        self.capability_registry_prompt
            .lock()
            .ok()
            .and_then(|value| value.clone())
    }

    fn clear_llm_role_status_cache(&self) {
        if let Ok(mut cache) = self.llm_role_status_cache.lock() {
            *cache = None;
        }
    }

    fn cached_llm_role_status(&self, person_id: &str, pid: u32) -> Option<BeichenLlmRoleStatus> {
        match self.llm_role_status_cache.try_lock() {
            Ok(cache) => cache
                .as_ref()
                .filter(|cached| cached.person_id == person_id && cached.pid == pid)
                .map(|cached| cached.status.clone()),
            Err(TryLockError::WouldBlock | TryLockError::Poisoned(_)) => None,
        }
    }
}

fn retained_manager_diagnostic(manager: &BeichenSidecarManager, fallback: &'static str) -> String {
    let health_code = manager
        .health_snapshot()
        .and_then(|snapshot| snapshot.diagnostic_code.as_deref())
        .filter(|code| valid_runtime_diagnostic(code));
    health_code
        .filter(|code| *code != "beichen.health_failed")
        .or_else(|| {
            manager
                .snapshot()
                .last_exit
                .as_ref()
                .and_then(|exit| exit.diagnostic_code.as_deref())
                .map(stable_diagnostic)
                .filter(|code| *code != "beichen.health_failed")
        })
        .or(health_code)
        .unwrap_or(fallback)
        .to_owned()
}

fn beichen_agent_request_timeout(
    manager: &BeichenSidecarManager,
) -> Result<Duration, &'static str> {
    let payload = manager
        .health_snapshot()
        .map(|snapshot| &snapshot.payload)
        .ok_or("beichen.agent_deadline_unavailable")?;
    beichen_agent_request_timeout_from_health(payload)
}

fn beichen_agent_request_timeout_from_health(payload: &Value) -> Result<Duration, &'static str> {
    let seconds = payload
        .get("agent_max_active_seconds")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or("beichen.agent_deadline_unavailable")?;
    Duration::try_from_secs_f64(seconds)
        .ok()
        .and_then(|timeout| timeout.checked_add(BEICHEN_TERMINAL_DELIVERY_MARGIN))
        .ok_or("beichen.agent_deadline_unavailable")
}

fn manager_failure_context(
    manager: &BeichenSidecarManager,
    fallback_component: Option<&str>,
) -> BeichenFailureContext {
    let payload = manager.health_snapshot().map(|snapshot| &snapshot.payload);
    let nested_failure = payload
        .and_then(|payload| payload.get("failure"))
        .and_then(Value::as_object);
    let component = [
        nested_failure.and_then(|failure| failure.get("component_name")),
        payload.and_then(|payload| payload.get("component_name")),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find_map(safe_failure_component)
    .or_else(|| fallback_component.and_then(safe_failure_component));
    let logical_path = [
        nested_failure.and_then(|failure| failure.get("logical_path")),
        payload.and_then(|payload| payload.get("logical_path")),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find_map(safe_failure_logical_path);
    BeichenFailureContext {
        component,
        logical_path,
    }
}

fn safe_failure_component(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')))
    .then(|| value.to_owned())
}

fn safe_failure_logical_path(value: &str) -> Option<String> {
    let normalized = value.replace('\\', "/");
    (!normalized.is_empty()
        && normalized.len() <= 4 * 1024
        && !normalized.starts_with('/')
        && !normalized.contains(':')
        && !normalized.split('/').any(|segment| segment == "..")
        && !normalized.chars().any(char::is_control))
    .then_some(normalized)
}

fn valid_runtime_diagnostic(code: &str) -> bool {
    code.len() <= 256
        && code.contains('.')
        && code.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_')
        })
}

fn request_frontend_embed_info(
    manager: &mut BeichenSidecarManager,
    request_id: String,
    trace: TraceContext,
) -> Result<BeichenFrontendEmbedInfo, &'static str> {
    let value = manager
        .observe_readonly_request(
            request_id,
            BEICHEN_FRONTEND_EMBED_OPERATION.to_owned(),
            trace,
            json!({}),
            Duration::from_millis(150),
            || false,
        )
        .map_err(|error| match error.kind() {
            BeichenSidecarErrorKind::ProtocolTimedOut => "beichen.request_timed_out",
            _ => map_error(&error),
        })?;
    let info: BeichenFrontendEmbedInfo =
        serde_json::from_value(value).map_err(|_| "beichen.frontend_response_invalid")?;
    info.validate()
        .map_err(|_| "beichen.frontend_response_invalid")?;
    Ok(info)
}

fn prewarm_frontend_embed_info(
    manager: &mut BeichenSidecarManager,
    pid: u32,
) -> Option<(u32, BeichenFrontendEmbedInfo)> {
    let trace = ipc::fresh_trace().ok()?;
    request_frontend_embed_info(manager, format!("frontend-warm-{}", trace.trace_id), trace)
        .ok()
        .map(|info| (pid, info))
}

fn frontend_loopback_reachable(info: &BeichenFrontendEmbedInfo) -> bool {
    let Some(remainder) = info.url.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    let Some((port, token)) = remainder.split_once("/settings#access_token=") else {
        return false;
    };
    let Ok(port) = port.parse::<u16>() else {
        return false;
    };
    if token.len() != 64
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return false;
    }
    let Ok(mut stream) = TcpStream::connect_timeout(
        &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_millis(500),
    ) else {
        return false;
    };
    if stream
        .set_read_timeout(Some(Duration::from_millis(750)))
        .is_err()
        || stream
            .set_write_timeout(Some(Duration::from_millis(750)))
            .is_err()
    {
        return false;
    }
    let request = format!(
        "GET /api/frontend/liveness HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Yichen-Embed-Token: {token}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut response = [0_u8; 1024];
    let Ok(read) = stream.read(&mut response) else {
        return false;
    };
    let response = &response[..read];
    response.starts_with(b"HTTP/1.1 200 ") || response.starts_with(b"HTTP/1.0 200 ")
}

impl XingshiNodeRuntimePort for DesktopBeichenState {
    fn execute_xingshi_node(
        &self,
        trace: &TraceContext,
        request: &XingshiNodeExecutionRequest,
    ) -> Result<XingshiNodeExecutionResult, Box<ErrorEnvelope>> {
        request.validate().map_err(|_| {
            xingshi_port_error(trace, "xingshi.node_request_invalid", Retryability::Never)
        })?;
        let payload = serde_json::to_value(request).map_err(|_| {
            xingshi_port_error(trace, "xingshi.node_request_invalid", Retryability::Never)
        })?;
        let trusted_cognition_context = trusted_cognition_context_from_value(&request.arguments);
        let request_id = format!(
            "xingshi-host-{}",
            self.llm_request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let visibility = self
            .personal_tool_visibility(&request.actor_id, Some(&request.workspace_id))
            .map_err(|_| {
                xingshi_port_error(
                    trace,
                    "xingshi.tool_permissions_unavailable",
                    Retryability::Automatic,
                )
            })?;
        let trace_id = trace.trace_id.clone();
        let tool_gateway = &self.tool_gateway;
        let cognition_reader = &self.xingshi_cognition_reader;
        let formal_gateway = &self.xingshi_formal_gateway;
        let desktop_outbound_sink = &self.desktop_outbound_sink;
        let cancellation = self
            .begin_private_operation(&request_id, &request.actor_id, false)
            .map_err(|_| {
                xingshi_port_error(
                    trace,
                    "xingshi.runtime_unavailable",
                    Retryability::AfterCondition,
                )
            })?;
        let value_result: Result<serde_json::Value, Box<ErrorEnvelope>> = (|| {
            let lease = self
                .operation_lease(&request_id, &cancellation)
                .map_err(|_| {
                    xingshi_port_error(
                        trace,
                        "xingshi.runtime_owner_mismatch",
                        Retryability::AfterCondition,
                    )
                })?;
            self.operation_owner_is_current(&lease).map_err(|_| {
                xingshi_port_error(
                    trace,
                    "xingshi.runtime_owner_mismatch",
                    Retryability::AfterCondition,
                )
            })?;
            let mut manager = lease.manager.lock().map_err(|_| {
                xingshi_port_error(
                    trace,
                    "xingshi.runtime_unavailable",
                    Retryability::Automatic,
                )
            })?;
            let request_timeout = beichen_agent_request_timeout(&manager).map_err(|_| {
                xingshi_port_error(
                    trace,
                    "xingshi.agent_deadline_unavailable",
                    Retryability::AfterCondition,
                )
            })?;
            let value = manager
                .execute_request_with_host_gateway_timeout(
                    request_id.clone(),
                    XINGSHI_NODE_EXECUTION_OPERATION.to_owned(),
                    trace.clone(),
                    payload,
                    request_timeout,
                    cancellation.as_ref(),
                    (
                        |_| {},
                        |host_request| {
                            dispatch_host_gateway(
                                tool_gateway,
                                cognition_reader,
                                self.cognition_chain_diagnostics.as_ref(),
                                formal_gateway,
                                desktop_outbound_sink,
                                &visibility,
                                trusted_cognition_context.as_ref(),
                                None,
                                &|| self.capability_registry_prompt_projection(),
                                &trace_id,
                                &self.workbench_delivery_store_path,
                                host_request,
                            )
                            .map_err(str::to_owned)
                        },
                    ),
                )
                .map_err(|error| {
                    let code = match error.failure_code() {
                        Some("beichen.ordinary_request_slots_exhausted") => "beichen.ordinary_request_slots_exhausted",
                        _ if error.kind() == BeichenSidecarErrorKind::RequestTimedOut => "beichen.request_timed_out",
                        _ => "xingshi.node_execution_unavailable",
                    };
                    beichen_dependency_error(
                        trace,
                        code,
                        ordinary_beichen_request_retryability(error.kind(), error.failure_retryable()),
                    )
                })?;
            drop(manager);
            self.operation_owner_is_current(&lease).map_err(|_| {
                xingshi_port_error(
                    trace,
                    "xingshi.runtime_owner_mismatch",
                    Retryability::AfterCondition,
                )
            })?;
            Ok(value)
        })();
        self.finish_operation(&request_id, &cancellation);
        let value = value_result?;
        let result: XingshiNodeExecutionResult = serde_json::from_value(value).map_err(|_| {
            xingshi_port_error(trace, "xingshi.node_response_invalid", Retryability::Never)
        })?;
        result.validate().map_err(|_| {
            xingshi_port_error(trace, "xingshi.node_response_invalid", Retryability::Never)
        })?;
        Ok(result)
    }
}

fn beichen_internal_error(trace: &TraceContext, code: &str) -> Box<ErrorEnvelope> {
    beichen_dependency_error(trace, code, Retryability::Automatic)
}

fn ordinary_beichen_request_retryability(
    kind: BeichenSidecarErrorKind,
    reported_retryable: Option<bool>,
) -> Retryability {
    // A reply deadline does not establish that the request had no effect.
    if kind == BeichenSidecarErrorKind::RequestTimedOut || reported_retryable == Some(false) {
        Retryability::Never
    } else {
        Retryability::Automatic
    }
}

fn beichen_dependency_error(
    trace: &TraceContext,
    code: &str,
    retryability: Retryability,
) -> Box<ErrorEnvelope> {
    Box::new(
        ErrorEnvelope::new(
            code,
            ErrorCategory::DependencyUnavailable,
            format!("error.{code}"),
            retryability,
            ErrorSeverity::Error,
            trace.trace_id.clone(),
        )
        .expect("static Beichen internal error is valid"),
    )
}

fn xingshi_port_error(
    trace: &TraceContext,
    code: &str,
    retryability: Retryability,
) -> Box<ErrorEnvelope> {
    Box::new(
        ErrorEnvelope::new(
            code,
            if retryability == Retryability::Never {
                ErrorCategory::Validation
            } else {
                ErrorCategory::DependencyUnavailable
            },
            format!("error.{code}"),
            retryability,
            ErrorSeverity::Error,
            trace.trace_id.clone(),
        )
        .expect("static XingShi port error is valid"),
    )
}

fn personal_tool_visibility_with_permissions(
    person_id: &str,
    workspace_id: Option<&str>,
    granted_permissions: BTreeSet<String>,
    visible_provider_modules: Option<BTreeSet<String>>,
) -> YichenToolVisibilityContext {
    YichenToolVisibilityContext {
        actor_id: person_id.to_owned(),
        workspace_id: workspace_id.unwrap_or("personal").to_owned(),
        caller_principal: YichenToolCallerPrincipal::module(
            "module.beichen.local",
            workspace_id.unwrap_or("personal"),
        )
        .expect("static local Beichen principal is valid"),
        workspace_scope: YichenToolWorkspaceScope::Personal,
        identity_kind: YichenToolIdentityKind::FormalDevice,
        visible_provider_modules,
        granted_permissions,
    }
}

fn unavailable_tool_catalog_diagnostics() -> Value {
    json!({
        "availability": "unavailable",
        "generation": null,
        "catalog_hash": null,
        "workspace_scope": null,
        "identity_kind": null,
        "visibility_mode": null,
        "visible_provider_module_count": null,
        "visible_package_count": null,
        "visible_tool_count": null,
        "error_code": "yichen.tool_catalog.unavailable",
    })
}

fn personal_component_permissions(
    packages: &[yichen_contracts::YichenToolPackage],
) -> BTreeSet<String> {
    packages
        .iter()
        .flat_map(|package| package.tools.iter())
        .filter(|tool| {
            tool.workspace_scopes
                .contains(&YichenToolWorkspaceScope::Personal)
                && tool
                    .identity_kinds
                    .contains(&YichenToolIdentityKind::FormalDevice)
        })
        .flat_map(|tool| tool.required_permissions.iter().cloned())
        .filter(|permission| permission != document_model::BEICHEN_PERMISSION)
        .collect()
}

pub(crate) fn desktop_base_tool_packages()
-> Result<Vec<yichen_contracts::YichenToolPackage>, &'static str> {
    let mut packages = vec![yichen_resource::resource_tool_package()];
    packages.push(agent_control_tool_package());
    packages.push(crate::agent_control_tools::computer_use_tool_package());
    packages.push(crate::ai_avatar_control::tool_package());
    packages.push(workbench_tool_package());
    packages.push(system_file_picker_asset_ingress_package(
        WORKBENCH_PROVIDER_MODULE,
    ));
    packages.push(capability_registry_tool_package());
    packages.push(browser_tool_package()?);
    packages.push(document_model::beichen_tool_package());
    packages.push(crate::planning::tools::package()?);
    packages.extend(
        yichen_components::component_tool_packages()
            .map_err(|_| "yichen.component_tool_package_invalid")?,
    );
    packages.sort_by(|left, right| left.package_id.cmp(&right.package_id));
    Ok(packages)
}

#[cfg(test)]
pub fn remote_tool_visibility(person_id: &str, workspace_id: &str) -> YichenToolVisibilityContext {
    YichenToolVisibilityContext {
        actor_id: person_id.to_owned(),
        workspace_id: workspace_id.to_owned(),
        caller_principal: YichenToolCallerPrincipal::module("module.beichen.remote", workspace_id)
            .expect("static remote Beichen principal is valid"),
        workspace_scope: YichenToolWorkspaceScope::Server,
        identity_kind: YichenToolIdentityKind::FormalDevice,
        // Remote provider modules must be supplied by the authenticated remote
        // projection adapter. An empty set intentionally exposes no local tools.
        visible_provider_modules: Some(BTreeSet::new()),
        granted_permissions: BTreeSet::new(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CognitionChannelPath {
    ingress_domain: String,
    stable_endpoint: String,
    activity_scope: String,
}

#[derive(Clone, Debug)]
struct TrustedCognitionContext {
    source_adapter: String,
    source_instance_id: String,
    actor_external_id: String,
    session_id: String,
    cognition_channel_path: Option<CognitionChannelPath>,
    identity_lookup: Arc<Mutex<Option<TrustedIdentityLookup>>>,
    native_server_basis: Option<NativeServerIdentityBasis>,
    native_pdi_basis: Option<NativePdiIdentityBasis>,
}

impl TrustedCognitionContext {
    fn new(
        source_adapter: String,
        source_instance_id: String,
        actor_external_id: String,
        session_id: String,
    ) -> Self {
        Self {
            source_adapter,
            source_instance_id,
            actor_external_id,
            session_id,
            cognition_channel_path: None,
            identity_lookup: Arc::new(Mutex::new(None)),
            native_server_basis: None,
            native_pdi_basis: None,
        }
    }
}

impl PartialEq for TrustedCognitionContext {
    fn eq(&self, other: &Self) -> bool {
        self.source_adapter == other.source_adapter
            && self.source_instance_id == other.source_instance_id
            && self.actor_external_id == other.actor_external_id
            && self.session_id == other.session_id
            && self.cognition_channel_path == other.cognition_channel_path
            && self.native_server_basis == other.native_server_basis
            && self.native_pdi_basis == other.native_pdi_basis
    }
}

impl Eq for TrustedCognitionContext {}

fn canonical_cognition_query_context(trusted: &TrustedCognitionContext) -> TrustedCognitionContext {
    if let Some(path) = trusted.cognition_channel_path.as_ref() {
        let mut canonical = trusted.clone();
        canonical.source_adapter = path.ingress_domain.clone();
        canonical.source_instance_id = path.stable_endpoint.clone();
        canonical.session_id = path.activity_scope.clone();
        return canonical;
    }
    if trusted.source_adapter == "native.interaction.main"
        && trusted.source_instance_id == "native-default"
    {
        return TrustedCognitionContext::new(
            "yichen_native".to_owned(),
            "beichen-global".to_owned(),
            trusted.actor_external_id.clone(),
            format!("conversation:{}", trusted.session_id),
        );
    }
    trusted.clone()
}

fn framework_cognition_path(workspace: &str, activity_scope: String) -> CognitionChannelPath {
    CognitionChannelPath {
        ingress_domain: "external_channel".to_owned(),
        stable_endpoint: format!("yichen_framework:{workspace}"),
        activity_scope,
    }
}

fn framework_transport_cognition_path(
    trusted: &TrustedCognitionContext,
) -> Result<CognitionChannelPath, &'static str> {
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    let (workspace, activity) = trusted.session_id.strip_prefix("framework:")
        .and_then(|session| session.split_once(':')).ok_or(invalid)?;
    let (kind, conversation) = activity.split_once(':').ok_or(invalid)?;
    let is_hex = |value: &str| value.bytes().all(|byte|
        byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase());
    if trusted.source_adapter != "yichen_framework"
        || workspace != trusted.source_instance_id || workspace.len() != 32 || !is_hex(workspace)
        || !matches!(trusted.actor_external_id.len(), 32 | 64) || !is_hex(&trusted.actor_external_id)
        || !matches!(kind, "direct" | "group") || !is_hex(conversation)
        || !(conversation.len() == 32 || (kind == "direct" && conversation == trusted.actor_external_id))
    {
        return Err(invalid);
    }
    Ok(framework_cognition_path(workspace, activity.to_owned()))
}

// The admission session is not the formal information activity. Derive the
// latter only from the native capture after its event proof has been checked.
fn verified_framework_cognition_path(
    trusted: &TrustedCognitionContext,
    message: &Value,
    event: &Value,
) -> Result<CognitionChannelPath, &'static str> {
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    let standard = &event["metadata"]["standard_information"];
    let workspace = message["workspace_id"].as_str().ok_or(invalid)?;
    let conversation = message["conversation_id"].as_str().ok_or(invalid)?;
    let kind = match message["conversation_kind"].as_str() {
        Some("direct") => "direct",
        Some("group") => "group",
        _ => return Err(invalid),
    };
    let target_kind = if kind == "group" { "group_session" } else { "direct_session" };
    if trusted.source_adapter != "yichen_framework" || trusted.source_instance_id != workspace
        || message["account_id"].as_str() != Some(trusted.actor_external_id.as_str())
        || standard["source"]["platform"] != "yichen_framework"
        || standard["actor"]["external_id"] != message["account_id"]
        || standard["target"]["kind"] != target_kind || standard["target"]["target_id"] != conversation
    {
        return Err(invalid);
    }
    let activity = format!("{kind}:{conversation}");
    let activity = match message.get("route_version") {
        Some(version) if version == "pdi.desktop.v1" => format!("pdi.desktop.v1:{}:{activity}",
            message["host_device_id"].as_str().ok_or(invalid)?),
        Some(version) if version == "pdi.desktop.v2" => {
            let delivery = &message["delivery"];
            let namespace = pdi_canonical_digest(&json!([
                message["host_source_ref"], delivery["scope"],
                delivery["recipient_actor_ref"], delivery["target_source_ref"],
            ]))?;
            format!("pdi.desktop.v2:{namespace}:{activity}")
        }
        None if message["transport"] == "server" && event.pointer("/metadata/pdi_route").is_none() => activity,
        _ => return Err(invalid),
    };
    Ok(framework_cognition_path(workspace, activity))
}

fn bind_qq_cognition_channel_path(
    trusted: &mut TrustedCognitionContext,
    value: &Value,
) -> Result<(), &'static str> {
    let path: CognitionChannelPath = serde_json::from_value(value.clone())
        .map_err(|_| "beichen.connector_ingress_authority_invalid")?;
    let expected_activity = [("qq:private:", "direct:"), ("qq:group:", "group:"), ("qq:system:", "direct:")]
        .into_iter()
        .find_map(|(prefix, canonical)| trusted.session_id.strip_prefix(prefix)
            .filter(|target| !target.is_empty()).map(|target| format!("{canonical}{target}")));
    if trusted.source_adapter != "napcat.qq.main"
        || path.ingress_domain != "external_channel"
        || !path.stable_endpoint.strip_prefix("qq:").is_some_and(|receiver|
            !receiver.is_empty() && receiver.bytes().all(|byte| byte.is_ascii_digit())
                && receiver.parse::<u64>().is_ok_and(|value| value > 0))
        || path.stable_endpoint.len() > 128
        || path.stable_endpoint.chars().any(char::is_control)
        || expected_activity.as_deref() != Some(path.activity_scope.as_str())
    {
        return Err("beichen.connector_ingress_authority_scope_mismatch");
    }
    trusted.cognition_channel_path = Some(path);
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrustedIdentityLookup {
    ingress_domain: String,
    stable_endpoint: String,
    channel_account_id: String,
    native_server_basis: Option<NativeServerIdentityBasis>,
    native_pdi_basis: Option<NativePdiIdentityBasis>,
}

pub(crate) type NativeServerCurrentRead = Arc<dyn Fn() -> Result<(), &'static str> + Send + Sync>;
pub(crate) type NativeServerCommitFence = Arc<dyn Fn(
    &mut dyn FnMut() -> Result<(), &'static str>,
) -> Result<(), &'static str> + Send + Sync>;

struct CapturedNativePdi {
    reference: String,
    receiver: Value,
    message: Option<Value>,
    native_content: Option<Value>,
    read_current: NativeServerCurrentRead,
    commit_current: NativeServerCommitFence,
    check_owner_current: NativeServerCurrentRead,
    control_operation: String,
    authorities: Weak<Mutex<HashMap<String,ConnectorIngressHostAuthority>>>,
    check_source_selection: NativeServerCurrentRead,
    workbench_feedback: Option<NativePdiWorkbenchFeedbackScope>,
}

#[derive(Clone,Debug,PartialEq,Eq)]
struct NativePdiWorkbenchFeedbackScope {
    task_id:String,
    owner_run_id:String,
    root_sha256:String,
    feedback_run_id:Option<String>,
}

impl std::fmt::Debug for CapturedNativePdi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapturedNativePdi").finish_non_exhaustive()
    }
}
impl PartialEq for CapturedNativePdi {
    fn eq(&self, other: &Self) -> bool { self.reference == other.reference }
}
impl Eq for CapturedNativePdi {}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NativePdiIdentityBasis {
    capture: Arc<CapturedNativePdi>,
    event_sha256: Option<String>,
    activation_ready: bool,
}

fn pdi_same_person<'a>(message:&Value,receiver:&'a Value)->Option<&'a str> {
    if message["route_version"]!="pdi.desktop.v2" || message["actor_kind"]!="user" {return None;}
    let person=receiver["person_id"].as_str()?;
    let proof=if message["origin"]["kind"]=="personal" {&message["origin"]["native_author"]}
        else {&message["origin"]["verified_native_owner"]};
    (proof["person_id"]==person && message["account_id"]==person).then_some(person)
}

impl NativePdiIdentityBasis {
    fn same_person(&self)->Option<&str> {pdi_same_person(self.capture.message.as_ref()?,&self.capture.receiver)}
    fn check_bound_current(&self)->Result<(),&'static str> {
        let invalid="beichen.connector_ingress_authority_scope_mismatch";
        if self.event_sha256.is_none() {return Err(invalid);}
        (self.capture.read_current)()?;
        let authorities=self.capture.authorities.upgrade().ok_or(invalid)?;
        (self.capture.commit_current)(&mut || {
            let retained=authorities.lock().map_err(|_|"beichen.state_unavailable")?;
            if !retained.get(&self.capture.reference).is_some_and(|value|value.expires_at>Instant::now() && value.run_id.is_some()
                && value.trusted_context.native_pdi_basis.as_ref()==Some(self)) {return Err(invalid);}
            Ok(())
        })
    }
}

pub(crate) struct NativePdiActivationEvidence {
    capture: Arc<CapturedNativePdi>,
    scope: crate::auth::AuthenticatedInterconnectScope,
    authorities: Weak<Mutex<HashMap<String, ConnectorIngressHostAuthority>>>,
}

pub(crate) struct NativePdiLegacyResumeEvidence { inner:NativePdiActivationEvidence }

impl NativePdiLegacyResumeEvidence {
    pub(crate) fn check_current(&self,scope:&crate::auth::AuthenticatedInterconnectScope,
        target:&crate::interconnect_runtime::pdi_client::VerifiedPdiTarget) -> Result<(),&'static str> {
        self.inner.check_current(scope,target)
    }
    pub(crate) fn reference(&self)->&str { &self.inner.capture.reference }
}

impl NativePdiActivationEvidence {
    pub(crate) fn check_current(&self, scope: &crate::auth::AuthenticatedInterconnectScope,
        target: &crate::interconnect_runtime::pdi_client::VerifiedPdiTarget) -> Result<(), &'static str> {
        let invalid = "remote.request_context_changed";
        if scope.epoch != self.scope.epoch || scope.native != self.scope.native || scope.profile != self.scope.profile
            || scope.device_public_key != self.scope.device_public_key || scope.identity_public_key != self.scope.identity_public_key
            || self.capture.receiver.get("data_binding") != Some(&json!(target.stable_namespace()))
            || self.capture.receiver.get("host_workspace_id") != Some(&json!(target.workspace_id()))
            || self.capture.receiver.get("host_device_id") != Some(&json!(target.owner_device_id())) { return Err(invalid); }
        // Safe inside the caller's native identity commit fence: no identity
        // reentry, network, Python or database work occurs here.
        (self.capture.check_owner_current)()?;
        (self.capture.check_source_selection)()?;
        let authorities = self.authorities.upgrade().ok_or(invalid)?;
        let retained = authorities.lock().map_err(|_| "beichen.state_unavailable")?;
        if !retained.get(&self.capture.reference).is_some_and(|value| value.expires_at > Instant::now()
            && value.run_id.is_none() && value.trusted_context.native_pdi_basis.as_ref().is_some_and(|basis|
                basis.activation_ready && basis.capture.reference == self.capture.reference)) { return Err(invalid); }
        Ok(())
    }
}

impl Drop for NativePdiActivationEvidence {
    fn drop(&mut self) {
        if let Some(authorities) = self.authorities.upgrade() && let Ok(mut retained) = authorities.lock() {
            retained.remove(&self.capture.reference);
        }
    }
}

struct CapturedNativeServerMessage {
    reference: String,
    creator: crate::server_runtime_binding::VerifiedLocalServerCreator,
    message: Value,
    native_content: Option<Value>,
    authorities: Weak<Mutex<HashMap<String, ConnectorIngressHostAuthority>>>,
    read_current: NativeServerCurrentRead,
    commit_current: NativeServerCommitFence,
}

impl std::fmt::Debug for CapturedNativeServerMessage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("CapturedNativeServerMessage").finish_non_exhaustive()
    }
}

impl PartialEq for CapturedNativeServerMessage {
    fn eq(&self, other: &Self) -> bool { self.reference == other.reference }
}
impl Eq for CapturedNativeServerMessage {}

#[derive(Clone, Debug, PartialEq, Eq)]
enum NativeServerIdentityBasis {
    Captured(Arc<CapturedNativeServerMessage>),
    Issued { capture: Arc<CapturedNativeServerMessage>, event_id: String, event_sha256: String },
    Bound { capture: Arc<CapturedNativeServerMessage>, event_id: String, event_sha256: String, run_id: String },
}

impl NativeServerIdentityBasis {
    fn capture(&self) -> &Arc<CapturedNativeServerMessage> {
        match self {
            Self::Captured(capture) | Self::Issued { capture, .. } | Self::Bound { capture, .. } => capture,
        }
    }

    fn check_bound_current(&self) -> Result<(), &'static str> {
        let Self::Bound { capture, event_id, run_id, .. } = self else {
            return Err("beichen.connector_ingress_authority_scope_mismatch");
        };
        (capture.read_current)()?;
        let authorities = capture.authorities.upgrade().ok_or("beichen.connector_ingress_authority_unavailable")?;
        (capture.commit_current)(&mut || {
            let retained = authorities.lock().map_err(|_| "beichen.state_unavailable")?;
            let current = retained.get(&capture.reference)
                .filter(|value| value.expires_at > Instant::now())
                .ok_or("beichen.connector_ingress_authority_unavailable")?;
            if current.event_id != *event_id || current.run_id.as_ref() != Some(run_id)
                || current.trusted_context.native_server_basis.as_ref() != Some(self) {
                return Err("beichen.connector_ingress_authority_scope_mismatch");
            }
            Ok(())
        })
    }
}

fn native_server_event_sha256(message: &Value, event: &Value) -> Result<String, &'static str> {
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned).ok_or(invalid);
    let workspace = text(message, "workspace_id")?;
    let account = text(message, "account_id")?;
    let conversation = text(message, "conversation_id")?;
    let kind = text(message, "conversation_kind")?;
    let member = message.pointer("/origin/actor_ref").and_then(Value::as_str).ok_or(invalid)?;
    let message_id = text(message, "message_id")?;
    let external = format!("{workspace}:{member}:{message_id}");
    let session = format!("framework:{workspace}:{kind}:{conversation}");
    let standard = event.pointer("/metadata/standard_information").ok_or(invalid)?;
    let timestamp = event.get("occurred_at").and_then(Value::as_str)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.timestamp_millis());
    if message.pointer("/origin/version") != Some(&json!(2))
        || message.get("transport") != Some(&json!("server"))
        || message.get("actor_kind") != Some(&json!("user"))
        || message.pointer("/origin/verified_native_owner/person_id") != Some(&json!(account))
        || event.get("event_type") != Some(&json!("message"))
        || event.pointer("/actor/kind") != Some(&json!("user"))
        || event.pointer("/actor/external_id") != message.get("account_id")
        || event.pointer("/actor/display_name") != message.get("account_name")
        || event.pointer("/source/adapter") != Some(&json!("yichen_framework"))
        || event.pointer("/source/instance_id") != message.get("workspace_id")
        || event.pointer("/source/module_id") != Some(&json!("yichen.framework.main"))
        || event.pointer("/source/external_event_id") != Some(&json!(external))
        || event.get("deduplication_key") != Some(&json!(format!("yichen.framework.main:{external}")))
        || event.pointer("/session/session_id") != Some(&json!(session))
        || event.pointer("/session/scope") != message.get("conversation_kind")
        || event.pointer("/session/external_id") != message.get("conversation_id")
        || event.get("payload") != Some(&json!({"schema_version":"1.0","kind":"message","content":[{"schema_version":"1.0","kind":"text","text":message.get("text").ok_or(invalid)?}]}))
        || event.get("raw_payload") != Some(&Value::Null)
        || event.pointer("/source/metadata").and_then(Value::as_object).is_none()
        || event.pointer("/source/metadata/beichen_trusted_host_scope").is_some()
        || timestamp != message.get("timestamp_ms").and_then(Value::as_i64)
        || standard.get("connector_id") != Some(&json!("yichen.framework.main"))
        || standard.pointer("/actor/kind") != Some(&json!("user"))
        || standard.pointer("/actor/external_id") != message.get("account_id")
        || standard.pointer("/source/platform") != Some(&json!("yichen_framework"))
        || standard.pointer("/source/channel") != Some(&json!("server"))
        || standard.pointer("/source/external_event_id") != Some(&json!(external))
        || standard.pointer("/target/target_id") != message.get("conversation_id")
        || standard.pointer("/metadata/authenticated_server_origin") != message.get("origin")
        || standard.pointer("/routing_policy/session_id") != Some(&json!(session)) {
        return Err(invalid);
    }
    for (key, expected) in [
        ("workspace_id", json!(workspace)), ("account_id", json!(account)),
        ("transport", json!("server")), ("conversation_id", json!(conversation)),
        ("session_id", json!(session)), ("scope", json!(kind)),
    ] {
        if standard.pointer(&format!("/target/address/{key}")) != Some(&expected)
            || event.get("reply_target").is_some_and(|target| !target.is_null()
                && target.pointer(&format!("/address/{key}")) != Some(&expected)) {
            return Err(invalid);
        }
    }
    let bytes = serde_json::to_vec(event).map_err(|_| invalid)?;
    if bytes.len() > 128 * 1024 { return Err(invalid); }
    Ok(format!("{:x}", sha2::Sha256::digest(bytes)))
}

#[cfg(test)]
mod native_server_creator_basis_tests {
    use super::*;

    #[test]
    fn python_bridge_typed_payload_is_required_not_the_old_handwritten_shape() {
        let fixture=Fixture::new();
        native_server_event_sha256(&fixture.message,&fixture.event).unwrap();
        for path in ["/payload", "/payload/content/0"] {
            let mut event=fixture.event.clone();
            event.pointer_mut(path).unwrap().as_object_mut().unwrap().remove("schema_version");
            assert!(native_server_event_sha256(&fixture.message,&event).is_err());
        }
    }

    struct Fixture {
        authorities: Arc<Mutex<HashMap<String, ConnectorIngressHostAuthority>>>,
        live: Arc<AtomicBool>,
        message: Value,
        event: Value,
        reference: String,
    }

    impl Fixture {
        fn new() -> Self {
            let creator = crate::server_runtime_binding::VerifiedLocalServerCreator::synthetic_for_authority_test();
            let workspace = "4".repeat(32);
            let conversation = "7".repeat(32);
            let account = creator.formal_person_account_id().to_owned();
            let session = format!("framework:{workspace}:direct:{conversation}");
            let external = format!("{workspace}:{}:message-original", creator.member_ref());
            let message = json!({"workspace_id":workspace,"transport":"server","actor_kind":"user",
                "account_id":account,"account_name":"Synthetic creator","conversation_id":conversation,
                "conversation_kind":"direct","message_id":"message-original","text":"original text","timestamp_ms":1000,
                "channel_role_id":"core_administrator","channel_role_label":"Creator","channel_role_kind":"core_administrator",
                "origin":{"version":2,"kind":"server","server_id":"3".repeat(32),"workspace_id":workspace,
                    "actor_ref":creator.member_ref(),"source_ref":null,"verified_native_owner":{
                        "person_id":account,"device_id":"2".repeat(32),"source_workspace_id":"native-source",
                        "native_principal_id":creator.native_principal_id()}}});
            let address = json!({"workspace_id":workspace,"transport":"server","account_id":account,
                "conversation_id":conversation,"session_id":session,"scope":"direct"});
            let event = json!({"event_id":"evt_original","event_type":"message",
                "deduplication_key":format!("yichen.framework.main:{external}"),
                "occurred_at":"1970-01-01T00:00:01Z","received_at":"1970-01-01T00:00:01Z",
                "source":{"adapter":"yichen_framework","instance_id":workspace,"module_id":"yichen.framework.main",
                    "external_event_id":external,"metadata":{}},
                "actor":{"kind":"user","external_id":account,"display_name":"Synthetic creator","metadata":{}},
                "session":{"session_id":session,"scope":"direct","external_id":conversation,"thread_id":null,"metadata":{}},
                "payload":serde_json::from_str::<Value>(include_str!("../../../../tests/beichen_hub/fixtures/framework_native_message_payload_v1.json")).unwrap(),
                "raw_payload":null,"direct_user_interaction":true,"execution":null,
                "reply_target":{"adapter":"yichen_framework","instance_id":workspace,"address":address},
                "metadata":{"standard_information":{"connector_id":"yichen.framework.main",
                    "actor":{"kind":"user","external_id":account},
                    "source":{"platform":"yichen_framework","channel":"server","external_event_id":external},
                    "target":{"kind":"direct_session","target_id":conversation,"address":address},"routing_policy":{"session_id":session},
                    "metadata":{"authenticated_server_origin":message["origin"]}}}});
            let authorities = Arc::new(Mutex::new(HashMap::new()));
            let live = Arc::new(AtomicBool::new(true));
            let read_map = authorities.clone();
            let read_live = live.clone();
            let read_current: NativeServerCurrentRead = Arc::new(move || {
                assert!(read_map.try_lock().is_ok(), "native/SQL verification must run outside the authority map lock");
                if read_live.load(Ordering::Acquire) { Ok(()) } else { Err("server.owner_authentication_required") }
            });
            let commit_live = live.clone();
            let commit_map = authorities.clone();
            let commit_current: NativeServerCommitFence = Arc::new(move |commit| {
                assert!(commit_map.try_lock().is_ok(), "enter the short native fence before locking authority state");
                if !commit_live.load(Ordering::Acquire) { return Err("server.owner_authentication_required"); }
                commit()
            });
            let reference = "8".repeat(32);
            let capture = Arc::new(CapturedNativeServerMessage { reference:reference.clone(), creator,
                message:message.clone(), native_content:None, authorities:Arc::downgrade(&authorities), read_current, commit_current });
            let mut context = TrustedCognitionContext::new("yichen_framework".to_owned(), workspace,
                account, session);
            context.native_server_basis = Some(NativeServerIdentityBasis::Captured(capture));
            authorities.lock().unwrap().insert(reference.clone(), ConnectorIngressHostAuthority {
                event_id:String::new(),run_id:None,trusted_context:context,workspace_id:"native-source".to_owned(),
                trusted_desktop_outbound_context:None,internal_notice_owner_scope:None,migration_scope:None,
                trace_id:"trace-original".to_owned(),expires_at:Instant::now()+CONNECTOR_INGRESS_HOST_AUTHORITY_TTL,
            });
            Self { authorities,live,message,event,reference }
        }

        fn issue_payload(&self) -> Value {
            json!({"event_id":self.event["event_id"],"source_adapter":"yichen_framework",
                "source_instance_id":self.message["workspace_id"],"actor_external_id":self.message["account_id"],
                "session_id":self.event["session"]["session_id"],"native_server_admission":{
                    "proof_ref":self.reference,"message":self.message,"event":self.event}})
        }

        fn issue(&self) -> Result<Value, &'static str> {
            issue_native_server_ingress_authority(&self.authorities, &"1".repeat(64), self.issue_payload().as_object().unwrap())
        }

        fn bind_payload(&self) -> Value {
            json!({"authority_token":self.reference,"event_id":self.event["event_id"],
                "run_id":"run_original","native_server_event":self.event})
        }

        fn bind(&self) -> Result<Value, &'static str> {
            bind_native_server_ingress_authority(&self.authorities, &"1".repeat(64), self.bind_payload().as_object().unwrap())
        }

        fn context(&self) -> TrustedCognitionContext {
            self.authorities.lock().unwrap().get(&self.reference).unwrap().trusted_context.clone()
        }
    }

    #[test]
    fn native_server_cognition_projects_only_the_proven_conversation_activity() {
        let fixture = Fixture::new();
        let raw = fixture.context();
        assert!(raw.cognition_channel_path.is_none());
        let mut forged = fixture.issue_payload();
        forged["native_server_admission"]["event"]["metadata"]["standard_information"]["target"]["kind"] = json!("group_session");
        assert!(issue_native_server_ingress_authority(
            &fixture.authorities, &"1".repeat(64), forged.as_object().unwrap(),
        ).is_err());
        fixture.issue().unwrap();
        fixture.bind().unwrap();
        let trusted = fixture.context();
        assert_eq!(trusted.source_adapter, raw.source_adapter);
        assert_eq!(trusted.source_instance_id, raw.source_instance_id);
        assert_eq!(trusted.actor_external_id, raw.actor_external_id);
        assert_eq!(trusted.session_id, raw.session_id);
        assert_framework_cognition_query(&trusted, &format!("direct:{}", "7".repeat(32)));
    }

    #[test]
    fn native_server_creator_basis_is_private_event_run_and_lifetime_exact() {
        let fixture = Fixture::new();
        let mut unknown = fixture.issue_payload();
        unknown["native_server_admission"]["proof_ref"] = json!("9".repeat(32));
        assert!(issue_native_server_ingress_authority(&fixture.authorities, &"1".repeat(64), unknown.as_object().unwrap()).is_err());
        assert!(fixture.bind().is_err(), "a captured reference is not an admitted run");
        assert_eq!(fixture.issue().unwrap()["host_scope"], Value::Null);
        assert!(fixture.issue().is_err(), "native issue does not replay or rebind the capture");
        let mut changed = fixture.bind_payload();
        changed["native_server_event"]["payload"]["content"][0]["text"] = json!("different text");
        assert!(bind_native_server_ingress_authority(&fixture.authorities, &"1".repeat(64), changed.as_object().unwrap()).is_err());
        fixture.bind().unwrap();
        fixture.bind().unwrap();
        let context = fixture.context();
        let basis = context.native_server_basis.as_ref().unwrap();
        basis.check_bound_current().unwrap();
        assert_eq!(context.source_adapter, "yichen_framework");
        assert_eq!(context.source_instance_id, "4".repeat(32));
        assert!(fixture.authorities.lock().unwrap()[&fixture.reference].trusted_desktop_outbound_context.is_none());
        let mut other_run = fixture.bind_payload();
        other_run["run_id"] = json!("run-other");
        assert!(bind_native_server_ingress_authority(&fixture.authorities, &"1".repeat(64), other_run.as_object().unwrap()).is_err());
        fixture.live.store(false, Ordering::Release);
        assert!(basis.check_bound_current().is_err(), "old epoch/Server evidence cannot refresh by endpoint");
        fixture.live.store(true, Ordering::Release);
        fixture.authorities.lock().unwrap().get_mut(&fixture.reference).unwrap().expires_at = Instant::now();
        assert!(basis.check_bound_current().is_err());
        fixture.authorities.lock().unwrap().remove(&fixture.reference);
        assert!(basis.check_bound_current().is_err());
    }

    #[test]
    fn native_server_creator_basis_rejects_changed_message_source_bot_and_body_metadata() {
        for (path, value) in [
            ("/actor/external_id",json!("9".repeat(64))), ("/actor/kind",json!("service")),
            ("/source/adapter",json!("native.interaction.main")), ("/source/instance_id",json!("9".repeat(32))),
            ("/source/external_event_id",json!("another-message")), ("/session/session_id",json!("another-session")),
            ("/occurred_at",json!("1970-01-01T00:00:02Z")),
            ("/metadata/standard_information/metadata/authenticated_server_origin/actor_ref",json!("9".repeat(32))),
        ] {
            let fixture = Fixture::new();
            let mut request = fixture.issue_payload();
            *request["native_server_admission"]["event"].pointer_mut(path).unwrap() = value;
            assert!(issue_native_server_ingress_authority(&fixture.authorities, &"1".repeat(64), request.as_object().unwrap()).is_err(), "{path}");
        }
        let fixture = Fixture::new();
        let mut metadata = fixture.issue_payload();
        metadata["native_server_admission"]["event"]["source"]["metadata"]["beichen_trusted_host_scope"] = json!({"owner":true});
        assert!(issue_native_server_ingress_authority(&fixture.authorities, &"1".repeat(64), metadata.as_object().unwrap()).is_err());
        let generic = trusted_cognition_context_from_value(&json!({"source_adapter":"yichen_framework",
            "source_instance_id":"4".repeat(32),"actor_external_id":"1".repeat(64),"session_id":"same-endpoint",
            "native_server_basis":{"owner":true,"proof_ref":fixture.reference}})).unwrap();
        assert!(generic.native_server_basis.is_none());
    }

    #[test]
    fn native_server_creator_basis_reads_current_root_and_never_becomes_effect_authority() {
        let fixture = Fixture::new();
        fixture.issue().unwrap();
        fixture.bind().unwrap();
        let context = fixture.context();
        let lookup = TrustedIdentityLookup { ingress_domain:"external_channel".to_owned(),
            stable_endpoint:format!("yichen_framework:{}", "4".repeat(32)), channel_account_id:"1".repeat(64),
            native_server_basis:context.native_server_basis.clone(),native_pdi_basis:None };
        let expected_native_principal = context.native_server_basis.as_ref().unwrap().capture().creator.native_principal_id().to_owned();
        let result = read_verified_native_server_person_with(&context, &lookup, "original-db-workspace", |request| {
            assert_eq!(request.workspace_id, "original-db-workspace");
            assert_eq!(request.host_native_principal_id, expected_native_principal);
            let exact = request.exact_channel.as_ref().unwrap();
            assert_eq!(exact.workspace_id, "original-db-workspace");
            assert_eq!(exact.channel_account_id, "1".repeat(64));
            Err("synthetic-root-unavailable")
        });
        assert_eq!(result, Err("synthetic-root-unavailable"));
        let mut source_drift = context.clone();
        source_drift.source_instance_id = "9".repeat(32);
        assert!(read_verified_native_server_person_with(&source_drift, &lookup, "original-db-workspace", |_| panic!("source mismatch cannot read root")).is_err());
        for operation in [YICHEN_TOOL_GATEWAY_INVOKE_OPERATION, YICHEN_TOOL_GATEWAY_TASK_OPERATION,
            BEICHEN_GOVERNANCE_PROPOSAL_DESIGN_OPERATION, BEICHEN_GOVERNANCE_PROPOSAL_VOTE_OPERATION,
            BEICHEN_GOVERNANCE_CONTENT_APPLY_RECEIPT_OPERATION, XINGSHI_BUSINESS_MUTATE_OPERATION] {
            assert!(require_native_server_read_only_boundary(Some(&context), operation).is_err());
            assert!(require_native_server_read_only_boundary(Some(&TrustedCognitionContext::new(
                "yichen_framework".to_owned(), "4".repeat(32), "1".repeat(64), "legacy".to_owned())), operation).is_ok());
        }
        let visibility = personal_tool_visibility_with_permissions(&"1".repeat(64), Some("native-source"), BTreeSet::new(), None);
        assert_eq!(require_native_repair_tool_context(&visibility, Some(&context)), Err("xingshi.repair.local_scope_required"));
        *context.identity_lookup.lock().unwrap() = Some(lookup);
        assert_eq!(resolve_current_governance_person_id(Some(&context), "original-db-workspace", |_| panic!("no root-to-effect shortcut")), Err("beichen.governance.forbidden"));
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct XingshiCognitionGetGatewayRequest {
    cognition_id: String,
    modified_at: String,
    #[serde(default)]
    byte_offset: u64,
    #[serde(default = "default_xingshi_gateway_chunk_bytes")]
    max_output_bytes: u32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct XingshiBusinessGetGatewayRequest {
    dataset: String,
    record_id: String,
    modified_at: String,
    #[serde(default)]
    byte_offset: u64,
    #[serde(default = "default_xingshi_gateway_chunk_bytes")]
    max_output_bytes: u32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct XingshiBusinessMutationGatewayRequest {
    dataset: String,
    action: String,
    #[serde(default)]
    record_id: Option<String>,
    #[serde(default)]
    person_id: Option<String>,
    #[serde(default)]
    expected_modified_at: Option<String>,
    #[serde(default)]
    payload: Option<Value>,
    reason: String,
    source_refs: Vec<String>,
}

const fn default_xingshi_gateway_chunk_bytes() -> u32 {
    16_384
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct XingshiIdentityResolveGatewayRequest {
    ingress_domain: String,
    stable_endpoint: String,
    channel_account_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GovernanceProjectGatewayRequest {
    permission_group_id: String,
    canonical_subject_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GovernanceAuthorizeCurrentGatewayRequest {
    person_id: String,
    permission: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GovernanceAuthorizeBeichenGatewayRequest {
    permission: HardPermission,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GovernanceProposalDesignGatewayRequest {
    kind: String,
    reason: String,
    candidate_ref: String,
    candidate_sha256: String,
    candidate_byte_length: u64,
    base_revision: String,
    target_person_id: Option<String>,
    target_identity_person_id: Option<String>,
    desired_beichen_core_enabled: Option<bool>,
    removal_destination_group_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GovernanceProposalViewGatewayRequest {
    proposal_id: Option<String>,
    limit: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GovernanceProposalVoteGatewayRequest {
    proposal_id: String,
    decision: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GovernanceContentApplyReceiptGatewayRequest {
    proposal_id: String,
    candidate_sha256: String,
    governance_revision: u64,
    applied: bool,
    owner_receipt_sha256: String,
    #[serde(default)]
    failure_code: Option<String>,
}

const fn governance_content_executor_kind(kind: GovernanceProposalKind) -> Option<&'static str> {
    match kind {
        GovernanceProposalKind::PersonaUpdate => Some("persona_update"),
        GovernanceProposalKind::WorkModeUpdate => Some("work_mode_update"),
        GovernanceProposalKind::CanvasReplace => Some("canvas_replace"),
        GovernanceProposalKind::AddExternalCoreAdmin
        | GovernanceProposalKind::RemoveExternalCoreAdmin
        | GovernanceProposalKind::BeichenCoreSwitch => None,
    }
}

fn trusted_cognition_context_from_value(value: &Value) -> Option<TrustedCognitionContext> {
    let candidates = [
        Some(value),
        value.get("context"),
        value.get("source_context"),
        value.get("trigger_context"),
        value.get("arguments"),
    ];
    candidates.into_iter().flatten().find_map(|candidate| {
        Some(TrustedCognitionContext::new(
            candidate.get("source_adapter")?.as_str()?.to_owned(),
            candidate.get("source_instance_id")?.as_str()?.to_owned(),
            candidate.get("actor_external_id")?.as_str()?.to_owned(),
            candidate.get("session_id")?.as_str()?.to_owned(),
        ))
    })
}

fn validate_trusted_cognition_context(
    payload: &XingshiCognitionContextRequest,
    trusted: Option<&TrustedCognitionContext>,
) -> Result<(), &'static str> {
    let narrow_values = [payload.actor_kind.as_str(), payload.session_scope.as_str()];
    let external_values = [
        payload.source_instance_id.as_str(),
        payload.actor_external_id.as_str(),
        payload.session_id.as_str(),
    ];
    if !valid_xingshi_source_adapter(&payload.source_adapter)
        || narrow_values
            .iter()
            .any(|value| !valid_xingshi_gateway_identifier(value))
        || external_values
            .iter()
            .any(|value| !valid_xingshi_external_identity_component(value))
    {
        return Err("xingshi.cognition.invalid_request");
    }
    let trusted = trusted.ok_or("xingshi.cognition.context_scope_unavailable")?;
    if payload.source_adapter != trusted.source_adapter
        || payload.source_instance_id != trusted.source_instance_id
        || payload.actor_external_id != trusted.actor_external_id
        || payload.session_id != trusted.session_id
    {
        return Err("xingshi.cognition.context_scope_mismatch");
    }
    Ok(())
}

#[cfg(test)]
fn assert_framework_cognition_query(trusted: &TrustedCognitionContext, activity: &str) {
    let canonical = canonical_cognition_query_context(trusted);
    let endpoint = format!("yichen_framework:{}", trusted.source_instance_id);
    let query = |adapter: &str, source: &str, actor: &str, session: &str| XingshiCognitionContextRequest {
        query_text: "conversation context".to_owned(),
        source_adapter: adapter.to_owned(), source_instance_id: source.to_owned(),
        actor_kind: "human".to_owned(), actor_external_id: actor.to_owned(),
        session_id: session.to_owned(), session_scope: "direct_session".to_owned(),
        fast_map_limit: 4, relationship_limit: 0, max_output_bytes: 8_192,
    };
    let actor = trusted.actor_external_id.as_str();
    assert_eq!(validate_trusted_cognition_context(
        &query("external_channel", &endpoint, actor, activity), Some(&canonical),
    ), Ok(()));
    for forged in [
        query(&trusted.source_adapter, &trusted.source_instance_id, actor, &trusted.session_id),
        query("external_channel", &endpoint, actor, &trusted.session_id),
        query("external_channel", "yichen_framework:other", actor, activity),
        query("external_channel", &endpoint, "other-actor", activity),
        query("external_channel", &endpoint, actor, "group:other"),
    ] {
        assert_eq!(validate_trusted_cognition_context(&forged, Some(&canonical)),
            Err("xingshi.cognition.context_scope_mismatch"));
    }
}

type ConnectorIngressBeforeRead<'a> = dyn Fn(&yichen_contracts::SidecarHostRequest, &ConnectorIngressHostAuthority)
    -> Result<Option<Value>, &'static str> + 'a;

fn connector_public_media_policy(
    app: &tauri::AppHandle,
    person_id: &str,
    authority: &ConnectorIngressHostAuthority,
    request: &yichen_contracts::SidecarHostRequest,
) -> Result<Value, &'static str> {
    use crate::browser_service::public_read;
    use tauri::Manager;

    let scope = app.state::<crate::auth::DesktopIdentityState>().authenticated_interconnect_scope()?
        .ok_or(public_read::SCOPE_DENIED)?;
    if scope.native.owner_person_id != person_id || !connector_allows_public_media_policy(
        authority, &scope.native.personal_workspace_id, request.payload.get("purpose").and_then(Value::as_str),
    ) {
        return Err(public_read::SCOPE_DENIED);
    }
    public_read::public_media_policy(app, &scope, request.payload.clone())
}

fn connector_allows_public_media_policy(
    authority: &ConnectorIngressHostAuthority,
    personal_workspace_id: &str,
    purpose: Option<&str>,
) -> bool {
    let context = &authority.trusted_context;
    if context.source_adapter == "napcat.qq.main" {
        return authority.workspace_id == personal_workspace_id
            && (context.session_id.starts_with("qq:private:") || context.session_id.starts_with("qq:group:"))
            && context.cognition_channel_path.as_ref().is_some_and(|path| path.ingress_domain == "external_channel")
            && matches!(purpose, Some("discover" | "download"));
    }
    // Interconnected conversations permit a bound source lookup, not a client
    // download approval or a new attachment transfer contract.
    context.source_adapter == "yichen_framework" && purpose == Some("discover")
        && (context.native_server_basis.is_some() || context.native_pdi_basis.is_some())
}

fn is_xingshi_notice_ingress_context(context: &TrustedCognitionContext) -> bool {
    context.source_adapter == "beichen_internal"
        && context.source_instance_id == "beichen.xingshi.notice"
        && context.actor_external_id == "beichen.xingshi.notice"
}

fn validate_connector_internal_notice_scope(
    authority: &ConnectorIngressHostAuthority,
    current_owner_scope: Option<&ConnectorIngressOwnerScope>,
    formal_gateway: &Mutex<Option<Arc<dyn XingshiFormalHostGateway>>>,
    person_id: &str,
) -> Result<(), &'static str> {
    let Some(expected) = authority.internal_notice_owner_scope.as_ref() else {
        return Ok(());
    };
    if current_owner_scope != Some(expected)
        || expected.owner.person_id != person_id
        || expected.owner.identity_epoch == 0
        || expected.worker_generation == 0
        || !is_xingshi_notice_ingress_context(&authority.trusted_context)
        || authority.trusted_context.session_id
            != format!("xingshi-notice:{person_id}:{}", authority.workspace_id)
    {
        return Err("beichen.connector_ingress_authority_scope_mismatch");
    }
    let current_workspace = formal_gateway
        .lock()
        .map_err(|_| "beichen.connector_ingress_authority_scope_unavailable")?
        .clone()
        .ok_or("beichen.connector_ingress_authority_scope_unavailable")?
        .recovery_workspace_scope(person_id)?;
    if current_workspace != authority.workspace_id {
        return Err("beichen.connector_ingress_authority_scope_mismatch");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn dispatch_connector_ingress_host_gateway(
    gateway: &Mutex<DesktopToolGateway>,
    granted_permissions: &Mutex<BTreeSet<String>>,
    visible_provider_modules: &Mutex<HashMap<String, BTreeSet<String>>>,
    authorities: &Mutex<HashMap<String, ConnectorIngressHostAuthority>>,
    current_desktop_outbound_scope: &Mutex<Option<TrustedDesktopRouteScope>>,
    cognition_reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    cognition_chain_diagnostics: &CognitionChainDiagnostics,
    formal_gateway: &Mutex<Option<Arc<dyn XingshiFormalHostGateway>>>,
    desktop_outbound_sink: &Mutex<Option<DesktopOutboundSink>>,
    person_id: &str,
    current_owner_scope: Option<&ConnectorIngressOwnerScope>,
    registry_prompt: impl Fn() -> Option<CapabilityRegistryPromptProjection>,
    workbench_delivery_store_path: &Path,
    request: &yichen_contracts::SidecarHostRequest,
    before_read: Option<&ConnectorIngressBeforeRead<'_>>,
) -> Result<Value, &'static str> {
    let now = Instant::now();
    authorities
        .lock()
        .map_err(|_| "beichen.state_unavailable")?
        .retain(|_, authority| authority.expires_at > now);
    match request.operation.as_str() {
        CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION => {
            let payload = request
                .payload
                .as_object()
                .ok_or("beichen.connector_ingress_authority_invalid")?;
            if payload.contains_key("native_pdi_workbench_feedback") {
                return issue_native_pdi_workbench_authority(authorities,person_id,payload);
            }
            if payload.contains_key("native_pdi_admission") || payload.contains_key("native_pdi_scope") {
                return issue_native_pdi_ingress_authority(authorities, person_id, payload);
            }
            if payload.contains_key("native_server_admission") {
                return issue_native_server_ingress_authority(authorities, person_id, payload);
            }
            if payload.len() != 5 + usize::from(payload.contains_key("cognition_channel_path")) {
                return Err("beichen.connector_ingress_authority_invalid");
            }
            let event_id = connector_ingress_text(payload, "event_id", 128)?;
            let mut trusted_context = TrustedCognitionContext::new(
                connector_ingress_text(payload, "source_adapter", 128)?,
                connector_ingress_text(payload, "source_instance_id", 128)?,
                connector_ingress_text(payload, "actor_external_id", 256)?,
                connector_ingress_text(payload, "session_id", 256)?,
            );
            if let Some(path) = payload.get("cognition_channel_path") {
                bind_qq_cognition_channel_path(&mut trusted_context, path)?;
            } else if trusted_context.source_adapter == "napcat.qq.main" {
                return Err("beichen.connector_ingress_authority_scope_unavailable");
            } else if trusted_context.source_adapter == "yichen_framework" {
                trusted_context.cognition_channel_path = Some(framework_transport_cognition_path(&trusted_context)?);
            }
            let is_notice = trusted_context.source_instance_id == "beichen.xingshi.notice"
                || trusted_context.actor_external_id == "beichen.xingshi.notice"
                || trusted_context.session_id.starts_with("xingshi-notice:");
            let internal_notice_owner_scope = if is_notice {
                if !is_xingshi_notice_ingress_context(&trusted_context) {
                    return Err("beichen.connector_ingress_authority_scope_mismatch");
                }
                Some(
                    current_owner_scope
                        .filter(|scope| {
                            scope.owner.person_id == person_id
                                && scope.owner.identity_epoch > 0
                                && scope.worker_generation > 0
                        })
                        .cloned()
                        .ok_or("beichen.connector_ingress_authority_scope_unavailable")?,
                )
            } else {
                None
            };
            let desktop_scope = if is_notice {
                None
            } else {
                current_desktop_outbound_scope
                    .lock()
                    .map_err(|_| "beichen.state_unavailable")?
                    .as_ref()
                    .cloned()
            };
            if desktop_scope
                .as_ref()
                .is_some_and(|scope| scope.owner_id != person_id)
            {
                return Err("beichen.connector_ingress_authority_scope_mismatch");
            }
            let workspace_id = if is_notice {
                formal_gateway
                    .lock()
                    .map_err(|_| "beichen.connector_ingress_authority_scope_unavailable")?
                    .clone()
                    .ok_or("beichen.connector_ingress_authority_scope_unavailable")?
                    .recovery_workspace_scope(person_id)?
            } else if let Some(scope) = desktop_scope.as_ref() {
                scope.workspace_id.clone()
            } else if trusted_context.source_adapter == "beichen_internal"
                && trusted_context.source_instance_id == "beichen.self_repair"
                && trusted_context.actor_external_id == "beichen.self_repair"
                && trusted_context.session_id.starts_with("self-repair:")
            {
                // Startup self-repair must not wait for a first desktop message
                // or for the formal identity reader that it is about to restore.
                formal_gateway
                    .lock()
                    .map_err(|_| "beichen.connector_ingress_authority_scope_unavailable")?
                    .clone()
                    .ok_or("beichen.connector_ingress_authority_scope_unavailable")?
                    .recovery_workspace_scope(person_id)?
            } else {
                let binding = cognition_reader
                    .lock()
                    .map_err(|_| "beichen.connector_ingress_authority_scope_unavailable")?
                    .clone()
                    .ok_or("beichen.connector_ingress_authority_scope_unavailable")?;
                validate_xingshi_bound_scope(
                    &binding.authenticated_person_id,
                    &binding.personal_workspace_id,
                    &binding.database_workspace_id,
                    person_id,
                    None,
                    "beichen.connector_ingress_authority_scope_mismatch",
                )?;
                binding.personal_workspace_id
            };
            if is_notice
                && trusted_context.session_id != format!("xingshi-notice:{person_id}:{workspace_id}")
            {
                return Err("beichen.connector_ingress_authority_scope_mismatch");
            }
            // Internal audit delivery proves only its owner/workspace. It must
            // never borrow a user's desktop conversation or device principal.
            let trusted_desktop_outbound_context = desktop_scope.as_ref().map(|scope| {
                TrustedCognitionContext::new(
                    "native.interaction.main".to_owned(),
                    "native-default".to_owned(),
                    scope.owner_id.clone(),
                    scope.session_id.clone(),
                )
            });
            let host_scope = if let Some(scope) = internal_notice_owner_scope.as_ref() {
                Some(json!({
                    "scope_kind": "xingshi_notice",
                    "owner_id": scope.owner.person_id,
                    "workspace_id": workspace_id,
                    "event_id": event_id,
                    "identity_epoch": scope.owner.identity_epoch,
                    "worker_generation": scope.worker_generation,
                }))
            } else {
                desktop_scope.map(|scope| {
                    json!({
                        "owner_id": scope.owner_id,
                        "principal_id": scope.principal_id,
                        "workspace_id": scope.workspace_id,
                        "desktop_session_id": scope.session_id,
                        "desktop_worker_generation": scope.worker_generation,
                    })
                })
            };
            let trace = ipc::fresh_trace().map_err(|_| "beichen.clock_unavailable")?;
            let authority_token = trace.trace_id.clone();
            let mut retained = authorities
                .lock()
                .map_err(|_| "beichen.state_unavailable")?;
            if retained.len() >= MAX_CONNECTOR_INGRESS_HOST_AUTHORITIES {
                return Err("beichen.connector_ingress_authority_limit");
            }
            let history_owner_scope = (trusted_context.source_adapter == "napcat.qq.main")
                .then(|| json!({"owner_id": person_id, "workspace_id": workspace_id}));
            retained.insert(
                authority_token.clone(),
                ConnectorIngressHostAuthority {
                    event_id,
                    run_id: None,
                    trusted_context,
                    workspace_id,
                    trusted_desktop_outbound_context,
                    internal_notice_owner_scope,
                    migration_scope: None,
                    trace_id: trace.trace_id,
                    expires_at: now + CONNECTOR_INGRESS_HOST_AUTHORITY_TTL,
                },
            );
            Ok(json!({
                "authority_token": authority_token,
                "expires_in_seconds": CONNECTOR_INGRESS_HOST_AUTHORITY_TTL.as_secs(),
                "host_scope": host_scope,
                "history_owner_scope": history_owner_scope,
            }))
        }
        CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION => {
            let payload = request
                .payload
                .as_object()
                .ok_or("beichen.connector_ingress_authority_invalid")?;
            if payload.contains_key("native_pdi_event") {
                return bind_native_pdi_ingress_authority(authorities, person_id, payload);
            }
            if payload.contains_key("native_server_event") {
                return bind_native_server_ingress_authority(authorities, person_id, payload);
            }
            if payload.len() != 3 {
                return Err("beichen.connector_ingress_authority_invalid");
            }
            let token = connector_ingress_text(payload, "authority_token", 128)?;
            let event_id = connector_ingress_text(payload, "event_id", 128)?;
            let run_id = connector_ingress_text(payload, "run_id", 128)?;
            let mut retained = authorities
                .lock()
                .map_err(|_| "beichen.state_unavailable")?;
            let authority = retained
                .get_mut(&token)
                .ok_or("beichen.connector_ingress_authority_unavailable")?;
            if authority.trusted_context.native_server_basis.is_some() || authority.trusted_context.native_pdi_basis.is_some() {
                return Err("beichen.connector_ingress_authority_scope_mismatch");
            }
            validate_connector_internal_notice_scope(
                authority,
                current_owner_scope,
                formal_gateway,
                person_id,
            )?;
            if authority.event_id != event_id
                || authority
                    .run_id
                    .as_ref()
                    .is_some_and(|current| current != &run_id)
            {
                return Err("beichen.connector_ingress_authority_scope_mismatch");
            }
            authority.run_id = Some(run_id);
            Ok(json!({"bound": true}))
        }
        CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION => {
            let payload = request
                .payload
                .as_object()
                .ok_or("beichen.connector_ingress_authority_invalid")?;
            if payload.len() != 2 {
                return Err("beichen.connector_ingress_authority_invalid");
            }
            let token = connector_ingress_text(payload, "authority_token", 128)?;
            let requested_run_id = match payload.get("run_id") {
                Some(Value::Null) => None,
                Some(Value::String(value))
                    if !value.is_empty()
                        && value.len() <= 128
                        && !value.chars().any(char::is_control) =>
                {
                    Some(value.as_str())
                }
                _ => return Err("beichen.connector_ingress_authority_invalid"),
            };
            let mut retained = authorities
                .lock()
                .map_err(|_| "beichen.state_unavailable")?;
            if retained
                .get(&token)
                .is_some_and(|authority| authority.run_id.as_deref() == requested_run_id)
            {
                retained.remove(&token);
            }
            Ok(json!({"released": true}))
        }
        CONNECTOR_INGRESS_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION => {
            let payload: GovernanceAuthorizeBeichenGatewayRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "beichen.governance.invalid_request")?;
            let (_reader, governance, _database_workspace_id, _operation) =
                governance_reader_binding(cognition_reader, person_id, None)?;
            let decision = governance
                .authorize_beichen_effect(payload.permission)
                .map_err(map_governance_storage_error)?;
            Ok(json!({
                "allowed": decision.allowed,
                "principal_id": "beichen",
                "permission": payload.permission.as_contract_str(),
                "permission_group_id": decision.group_id,
                "group_revision": decision.group_revision,
                "governance_revision": decision.governance_revision,
            }))
        }
        CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION => {
            let payload = request
                .payload
                .as_object()
                .ok_or("beichen.connector_ingress_authority_invalid")?;
            if payload.len() != 4 {
                return Err("beichen.connector_ingress_authority_invalid");
            }
            let token = connector_ingress_text(payload, "authority_token", 128)?;
            let run_id = connector_ingress_text(payload, "run_id", 128)?;
            let operation = connector_ingress_text(payload, "operation", 192)?;
            if operation.starts_with("beichen.connector_ingress_host.") {
                return Err("beichen.connector_ingress_authority_scope_mismatch");
            }
            let inner_payload = payload
                .get("payload")
                .and_then(Value::as_object)
                .cloned()
                .map(Value::Object)
                .ok_or("beichen.connector_ingress_authority_invalid")?;
            let authority = authorities
                .lock()
                .map_err(|_| "beichen.state_unavailable")?
                .get(&token)
                .filter(|authority| authority.expires_at > now)
                .cloned()
                .ok_or("beichen.connector_ingress_authority_unavailable")?;
            if authority.run_id.as_deref() != Some(run_id.as_str()) {
                return Err("beichen.connector_ingress_authority_scope_mismatch");
            }
            if let Some(basis) = authority.trusted_context.native_server_basis.as_ref() {
                basis.check_bound_current()?;
            }
            if let Some(basis) = authority.trusted_context.native_pdi_basis.as_ref() {
                (basis.capture.read_current)()?;
                (basis.capture.commit_current)(&mut || {
                    let retained = authorities.lock().map_err(|_| "beichen.state_unavailable")?;
                    let current = retained.get(&token).filter(|value| value.expires_at > Instant::now())
                        .ok_or("beichen.connector_ingress_authority_unavailable")?;
                    if current.run_id.as_deref() != Some(run_id.as_str())
                        || current.trusted_context.native_pdi_basis.as_ref() != Some(basis) {
                        return Err("beichen.connector_ingress_authority_scope_mismatch");
                    }
                    Ok(())
                })?;
            }
            validate_connector_internal_notice_scope(
                &authority,
                current_owner_scope,
                formal_gateway,
                person_id,
            )?;
            let visibility = personal_tool_visibility_with_permissions(
                person_id,
                Some(&authority.workspace_id),
                granted_permissions
                    .lock()
                    .map_err(|_| "yichen.tool_permissions_unavailable")?
                    .clone(),
                visible_provider_modules
                    .lock()
                    .map_err(|_| "yichen.tool_visibility_unavailable")?
                    .get(person_id)
                    .cloned(),
            );
            let inner_request = yichen_contracts::SidecarHostRequest {
                protocol_version: request.protocol_version,
                parent_request_id: request.parent_request_id.clone(),
                gateway_request_id: request.gateway_request_id.clone(),
                operation,
                payload: inner_payload,
            };
            if matches!(inner_request.operation.as_str(), "beichen.memes.snapshot.freeze" | "beichen.data_chart.generated.freeze")
                && inner_request.payload.get("producer").and_then(|value| value.get("run_id")).and_then(Value::as_str) != Some(run_id.as_str()) {
                return Err("beichen.connector_ingress_authority_scope_mismatch");
            }
            if let Some(before_read) = before_read {
                if let Some(result) = before_read(&inner_request, &authority)? {
                    return Ok(result);
                }
            }
            dispatch_host_gateway(
                gateway,
                cognition_reader,
                cognition_chain_diagnostics,
                formal_gateway,
                desktop_outbound_sink,
                &visibility,
                Some(&authority.trusted_context),
                authority.trusted_desktop_outbound_context.as_ref(),
                &registry_prompt,
                &authority.trace_id,
                workbench_delivery_store_path,
                &inner_request,
            )
        }
        _ => Err("beichen.connector_ingress_operation_unsupported"),
    }
}

fn pdi_canonical_digest(value: &Value) -> Result<String, &'static str> {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(values) => serde_json::to_value(values.iter().map(|(key, value)|
                (key.clone(), sorted(value))).collect::<std::collections::BTreeMap<_, _>>()).unwrap(),
            Value::Array(values) => Value::Array(values.iter().map(sorted).collect()),
            _ => value.clone(),
        }
    }
    Ok(format!("{:x}", sha2::Sha256::digest(serde_json::to_vec(&sorted(value))
        .map_err(|_| "beichen.connector_ingress_authority_scope_mismatch")?)))
}

fn validate_native_conversation_content(message: &Value, bundle: Option<&Value>) -> Result<(), &'static str> {
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    let Some(bundle) = bundle else { return Ok(()); };
    if !bundle.as_object().is_some_and(|value| value.len() == 3
        && value.contains_key("version") && value.contains_key("content") && value.contains_key("attachments"))
        || bundle["version"] != 1 { return Err(invalid); }
    let content: yichen_contracts::ConversationContentV1 = serde_json::from_value(bundle["content"].clone()).map_err(|_| invalid)?;
    content.validate().map_err(|_| invalid)?;
    if message["text"] != content.legacy_body() { return Err(invalid); }
    let descriptors = content.parts.iter().filter_map(|part| match part {
        yichen_contracts::ConversationContentPartV1::Attachment {attachment, ..} => Some(attachment), _ => None,
    }).collect::<Vec<_>>();
    let sources = bundle["attachments"].as_array().ok_or(invalid)?;
    if descriptors.is_empty() || sources.len() != descriptors.len() { return Err(invalid); }
    for (source, descriptor) in sources.iter().zip(descriptors) {
        // Only the receiver's managed cache may supply these inbound images.
        if source["media_kind"] != "image" || source["temporary"] != true
            || source["display_name"] != descriptor.display_name || source["mime_type"] != descriptor.media_ref.mime_type
            || source["size_bytes"] != descriptor.media_ref.byte_length
            || source.get("metadata").cloned().unwrap_or_else(|| json!({})) != serde_json::to_value(&descriptor.metadata).map_err(|_| invalid)?
            || source.get("capture_origin").is_some_and(|value| !value.is_null())
            || ["attachment_id", "transfer_id", "local_path"].iter().any(|key| !source[*key].as_str().is_some_and(|value| !value.is_empty())) {
            return Err(invalid);
        }
    }
    Ok(())
}

// Images are checked against the native download capture, then the unchanged
// text route/proof validator is reused. The final digest still covers images.
fn native_conversation_text_event(message: &Value, event: &Value, bundle: Option<&Value>) -> Result<Value, &'static str> {
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    let Some(bundle) = bundle else {
        return if event.pointer("/metadata/pdi_content_v1").is_some() { Err(invalid) } else { Ok(event.clone()) };
    };
    validate_native_conversation_content(message, Some(bundle))?;
    if event.pointer("/metadata/pdi_content_v1") != bundle.get("content") { return Err(invalid); }
    let parts = event.pointer("/metadata/standard_information/payload_parts").and_then(Value::as_array).ok_or(invalid)?;
    let payload = event.pointer("/payload/content").and_then(Value::as_array).ok_or(invalid)?;
    let sources = bundle["attachments"].as_array().ok_or(invalid)?;
    let image_parts = bundle["content"]["parts"].as_array().ok_or(invalid)?.iter()
        .filter(|part| part["kind"] == "attachment").collect::<Vec<_>>();
    if parts.len() != sources.len() + 1 || payload.len() != parts.len()
        || parts[0]["part_type"] != "text" || parts[0]["content"] != message["text"] { return Err(invalid); }
    for (index, (source, part)) in sources.iter().zip(image_parts).enumerate() {
        let mut metadata = source.get("metadata").cloned().unwrap_or_else(|| json!({}));
        metadata.as_object_mut().ok_or(invalid)?.insert("transfer_id".into(), source["transfer_id"].clone());
        let attachment = json!({"schema_version":"1.0","attachment_id":source["attachment_id"],
            "media_type":"image","filename":source["display_name"],"mime_type":source["mime_type"],"size_bytes":source["size_bytes"],
            "locators":[{"schema_version":"1.0","kind":"local_path","value":source["local_path"],"provider":null,
                "temporary":source["temporary"],"metadata":{"transfer_id":source["transfer_id"]}}],"metadata":metadata});
        if payload[index + 1] != json!({"schema_version":"1.0","kind":"attachment","attachment":attachment})
            || parts[index + 1] != json!({"schema_version":"1.0","part_id":part["part_id"],"part_type":"image",
                "content":null,"asset_ref":null,"attachment":attachment,"mime_type":null,"duration_seconds":null,
                "size_bytes":null,"alt_text":null,"transcript":null,"metadata":{}}) { return Err(invalid); }
    }
    let mut normalized = event.clone();
    normalized.pointer_mut("/metadata").and_then(Value::as_object_mut).ok_or(invalid)?.remove("pdi_content_v1");
    *normalized.pointer_mut("/metadata/standard_information/payload_parts").ok_or(invalid)? = json!([parts[0]]);
    *normalized.pointer_mut("/payload/content").ok_or(invalid)? = json!([payload[0]]);
    Ok(normalized)
}

fn native_pdi_media_event_sha256(message: &Value, receiver: &Value, event: &Value, bound: bool,
    content: Option<&Value>) -> Result<String, &'static str> {
    let text_event = native_conversation_text_event(message, event, content)?;
    let text_sha = native_pdi_event_sha256(message, receiver, &text_event, bound)?;
    if content.is_none() { return Ok(text_sha); }
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    let mut normalized = event.clone();
    normalized.pointer_mut("/source/metadata").and_then(Value::as_object_mut).ok_or(invalid)?.remove("pdi_native_receiver");
    if serde_json::to_vec(&normalized).map_err(|_| invalid)?.len() > 160_000 { return Err(invalid); }
    pdi_canonical_digest(&normalized)
}

fn native_server_media_event_sha256(message: &Value, event: &Value, content: Option<&Value>) -> Result<String, &'static str> {
    let text_event = native_conversation_text_event(message, event, content)?;
    let text_sha = native_server_event_sha256(message, &text_event)?;
    if content.is_none() { return Ok(text_sha); }
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    let bytes = serde_json::to_vec(event).map_err(|_| invalid)?;
    if bytes.len() > 160_000 { return Err(invalid); }
    Ok(format!("{:x}", sha2::Sha256::digest(bytes)))
}

fn validate_native_pdi_reply_target(message: &Value, event: &Value, route: &Value, transport: &str) -> Result<(), &'static str> {
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    let standard = event.pointer("/metadata/standard_information").ok_or(invalid)?;
    let conversation_kind = message["conversation_kind"].as_str().ok_or(invalid)?;
    let address_session = json!(format!("framework:{}:{}:{}", message["workspace_id"].as_str().ok_or(invalid)?,
        conversation_kind, message["conversation_id"].as_str().ok_or(invalid)?));
    if standard.pointer("/target/target_id") != message.get("conversation_id")
        || standard.pointer("/target/kind") != Some(&json!(if conversation_kind == "group" { "group_session" } else { "direct_session" }))
        || standard.pointer("/routing_policy/session_id") != event.pointer("/session/session_id") {
        return Err(invalid);
    }
    // A silent group still has an authenticated destination, but no reply target.
    let reply_requested = match event.get("reply_target") {
        Some(Value::Null) if conversation_kind == "group" && event.get("execution") == Some(&Value::Null) => false,
        Some(Value::Object(_)) => true,
        _ => return Err(invalid),
    };
    let expected_reply = json!(reply_requested);
    let reply_policy = json!(if reply_requested { "should_reply" } else { "no_reply" });
    if standard.get("reply_policy") != Some(&reply_policy)
        || event.pointer("/source/metadata/reply_policy") != Some(&reply_policy)
        || standard.get("memory_policy") != Some(&json!("write"))
        || event.pointer("/source/metadata/memory_policy") != Some(&json!("write"))
        || standard.pointer("/reply_decision/should_reply") != Some(&expected_reply)
        || event.pointer("/metadata/inbound_handling_candidate/should_reply") != Some(&expected_reply)
        || standard.get("direct_user_interaction") != Some(&expected_reply)
        || event.get("direct_user_interaction") != Some(&expected_reply)
        || (!reply_requested && (standard.pointer("/reply_decision/reason") != Some(&json!("no_trigger"))
            || event.pointer("/metadata/inbound_handling_candidate/reason") != Some(&json!("no_trigger")))) {
        return Err(invalid);
    }
    for (key, value) in [("workspace_id", &message["workspace_id"]), ("account_id", &message["account_id"]),
        ("conversation_id", &message["conversation_id"]), ("transport", &json!(transport)),
        ("scope", &message["conversation_kind"]), ("session_id", &address_session)] {
        if standard.pointer(&format!("/target/address/{key}")) != Some(value)
            || (reply_requested && event.pointer(&format!("/reply_target/address/{key}")) != Some(value)) {
            return Err(invalid);
        }
    }
    if reply_requested && event.pointer("/reply_target/metadata/pdi_route") != Some(route) { return Err(invalid); }
    Ok(())
}

fn native_pdi_event_sha256(message: &Value, receiver: &Value, event: &Value, bound: bool) -> Result<String, &'static str> {
    if message.get("route_version")==Some(&json!("pdi.desktop.v2")) {
        return native_pdi_event_v2_sha256(message,receiver,event,bound);
    }
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    let text = |key| message.get(key).and_then(Value::as_str).ok_or(invalid);
    if message.get("route_version") != Some(&json!("pdi.desktop.v1"))
        || message.get("workspace_id") != receiver.get("host_workspace_id")
        || message.get("host_device_id") != receiver.get("host_device_id") { return Err(invalid); }
    let mut route = serde_json::Map::new();
    for key in ["route_version", "workspace_id", "host_device_id", "source_workspace_id", "source_device_id",
        "event_id", "account_id", "actor_kind", "conversation_id", "conversation_kind"] {
        route.insert(key.to_owned(), message.get(key).cloned().ok_or(invalid)?);
    }
    route.insert("event_sha256".to_owned(), json!(pdi_canonical_digest(message)?));
    let route = Value::Object(route);
    let external = format!("pdi-desktop:{}", pdi_canonical_digest(&json!(["pdi.desktop.v1", text("workspace_id")?,
        text("host_device_id")?, text("source_workspace_id")?, text("source_device_id")?, text("event_id")?]))?);
    let session = format!("framework:pdi.desktop.v1:{}:{}:{}:{}", text("host_device_id")?, text("workspace_id")?,
        text("conversation_kind")?, text("conversation_id")?);
    let actor = if text("actor_kind")? == "user" { "user" } else if text("actor_kind")? == "bot" { "service" } else { return Err(invalid); };
    let timestamp = event.get("occurred_at").and_then(Value::as_str).and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
        .map(|v| v.timestamp_millis());
    if event.get("event_type") != Some(&json!("message"))
        || event.pointer("/metadata/pdi_route") != Some(&route)
        || event.pointer("/source/adapter") != Some(&json!("yichen_framework"))
        || event.pointer("/source/module_id") != Some(&json!("yichen.framework.main"))
        || event.pointer("/source/instance_id") != message.get("workspace_id")
        || event.pointer("/source/external_event_id") != Some(&json!(external))
        || event.get("deduplication_key") != Some(&json!(format!("yichen.framework.main:{external}")))
        || event.pointer("/actor/kind") != Some(&json!(actor))
        || event.pointer("/actor/external_id") != message.get("account_id")
        || event.pointer("/actor/display_name") != message.get("account_name")
        || event.pointer("/session/session_id") != Some(&json!(session))
        || event.pointer("/session/scope") != message.get("conversation_kind")
        || event.pointer("/session/external_id") != message.get("conversation_id")
        || event.get("payload") != Some(&json!({"schema_version":"1.0","kind":"message","content":[{"schema_version":"1.0","kind":"text","text":message.get("text").ok_or(invalid)?}]}))
        || timestamp != message.get("timestamp_ms").and_then(Value::as_i64)
        || event.pointer("/metadata/standard_information/source/external_event_id") != Some(&json!(external))
        || event.pointer("/metadata/standard_information/actor/kind") != message.get("actor_kind")
        || event.pointer("/metadata/standard_information/actor/external_id") != message.get("account_id")
        || event.pointer("/source/metadata/beichen_trusted_host_scope").is_some() { return Err(invalid); }
    validate_native_pdi_reply_target(message, event, &route, "personal")?;
    let mut normalized = event.clone();
    let metadata = normalized.pointer_mut("/source/metadata").and_then(Value::as_object_mut).ok_or(invalid)?;
    let frozen = metadata.remove("pdi_native_receiver");
    if (bound && frozen.as_ref() != Some(receiver)) || (!bound && frozen.is_some()) { return Err(invalid); }
    if serde_json::to_vec(&normalized).map_err(|_| invalid)?.len() > 128 * 1024 { return Err(invalid); }
    pdi_canonical_digest(&normalized)
}

fn native_pdi_route_v2(message:&Value,receiver:&Value) -> Result<Value,&'static str> {
    let invalid="beichen.connector_ingress_authority_scope_mismatch";
    let keys=["route_version","workspace_id","host_source_ref","account_id","account_name","actor_kind","conversation_id",
        "conversation_kind","event_id","text","timestamp_ms","origin","delivery"];
    if !message.as_object().is_some_and(|value|value.len()==keys.len() && keys.iter().all(|key|value.contains_key(*key)))
        || message["route_version"]!="pdi.desktop.v2" {return Err(invalid);}
    let host:yichen_contracts::PdiHostSourceRefV1=serde_json::from_value(message["host_source_ref"].clone()).map_err(|_|invalid)?;
    host.validate().map_err(|_|invalid)?;
    let issued:yichen_contracts::PdiIssuedEventSourceV3=serde_json::from_value(json!({"event":{
        "event_id":message["event_id"],"actor":{"kind":message["actor_kind"],"account_id":message["account_id"],
        "display_name":message["account_name"]},"conversation":{"id":message["conversation_id"],"kind":message["conversation_kind"]},
        "text":message["text"],"timestamp_ms":message["timestamp_ms"],"origin":message["origin"]},
        "delivery":message["delivery"],"directory_revision":"native-issued-capture"})).map_err(|_|invalid)?;
    issued.validate().map_err(|_|invalid)?;
    if message["workspace_id"]!=message["origin"]["workspace_id"]
        || host.person_id!=receiver["person_id"] || host.device_id!=receiver["host_device_id"]
        || host.source_workspace_id!=receiver["host_workspace_id"]
        || message["delivery"]["target_source_ref"]!=json!({"person_id":receiver["person_id"],"device_id":receiver["device_id"],
            "source_workspace_id":receiver["source_workspace_id"],"software_id":"beichen"})
        || (message["actor_kind"]=="bot" && (message["conversation_kind"]=="direct"
            || message["origin"]["source_ref"]==message["delivery"]["target_source_ref"])) {return Err(invalid);}
    let mut route=serde_json::Map::new();
    for key in ["route_version","workspace_id","host_source_ref","account_id","actor_kind","conversation_id","conversation_kind",
        "event_id","origin","delivery"] {route.insert(key.into(),message[key].clone());}
    route.insert("event_sha256".into(),json!(pdi_canonical_digest(message)?));
    Ok(Value::Object(route))
}

fn native_pdi_event_v2_sha256(message:&Value,receiver:&Value,event:&Value,bound:bool) -> Result<String,&'static str> {
    let invalid="beichen.connector_ingress_authority_scope_mismatch";
    let route=native_pdi_route_v2(message,receiver)?;
    let external=format!("pdi-desktop-v2:{}",pdi_canonical_digest(&json!(["pdi.desktop.v2",message["host_source_ref"],
        message["delivery"]["scope"],message["delivery"]["recipient_actor_ref"],message["delivery"]["target_source_ref"],message["event_id"]]))?);
    let session=format!("framework:pdi.desktop.v2:{}:{}:{}",pdi_canonical_digest(&json!([message["host_source_ref"],
        message["delivery"]["scope"],message["delivery"]["target_source_ref"]]))?,
        message["conversation_kind"].as_str().ok_or(invalid)?,message["conversation_id"].as_str().ok_or(invalid)?);
    let timestamp=event["occurred_at"].as_str().and_then(|value|chrono::DateTime::parse_from_rfc3339(value).ok()).map(|v|v.timestamp_millis());
    let actor=if message["actor_kind"]=="user" {"user"} else {"service"};
    if event["event_type"]!="message" || event["metadata"]["pdi_route"]!=route
        || event["source"]["adapter"]!="yichen_framework" || event["source"]["module_id"]!="yichen.framework.main"
        || event["source"]["instance_id"]!=message["workspace_id"] || event["source"]["external_event_id"]!=external
        || event["deduplication_key"]!=format!("yichen.framework.main:{external}")
        || event["actor"]["kind"]!=actor || event["actor"]["external_id"]!=message["account_id"]
        || event["actor"]["display_name"]!=message["account_name"] || event["session"]["session_id"]!=session
        || event["session"]["scope"]!=message["conversation_kind"] || event["session"]["external_id"]!=message["conversation_id"]
        || timestamp!=message["timestamp_ms"].as_i64()
        || event["payload"]!=json!({"schema_version":"1.0","kind":"message","content":[{"schema_version":"1.0","kind":"text","text":message["text"]}]})
        || event["metadata"]["standard_information"]["source"]["external_event_id"]!=external
        || event["metadata"]["standard_information"]["source"]["channel"]!=message["origin"]["kind"]
        || event["metadata"]["standard_information"]["metadata"]["authenticated_pdi_origin"]!=message["origin"]
        || event["metadata"]["standard_information"]["actor"]["kind"]!=message["actor_kind"]
        || event["metadata"]["standard_information"]["actor"]["external_id"]!=message["account_id"]
        || event["metadata"]["standard_information"]["routing_policy"]["session_id"]!=session
        || event.pointer("/source/metadata/beichen_trusted_host_scope").is_some() {return Err(invalid);}
    validate_native_pdi_reply_target(message, event, &route, message["origin"]["kind"].as_str().ok_or(invalid)?)?;
    let mut normalized=event.clone();
    let frozen=normalized.pointer_mut("/source/metadata").and_then(Value::as_object_mut).ok_or(invalid)?.remove("pdi_native_receiver");
    if (bound && frozen.as_ref()!=Some(receiver)) || (!bound && frozen.is_some()) {return Err(invalid);}
    if serde_json::to_vec(&normalized).map_err(|_|invalid)?.len()>128*1024 {return Err(invalid);}
    pdi_canonical_digest(&normalized)
}

fn issue_native_pdi_ingress_authority(
    authorities: &Mutex<HashMap<String, ConnectorIngressHostAuthority>>, person_id: &str,
    payload: &serde_json::Map<String, Value>,
) -> Result<Value, &'static str> {
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    let control = payload.contains_key("native_pdi_scope");
    if payload.len() != if control { 1 } else { 6 } { return Err(invalid); }
    let request = payload.get(if control { "native_pdi_scope" } else { "native_pdi_admission" })
        .and_then(Value::as_object).ok_or(invalid)?;
    if request.len() != if control { 1 } else { 3 } { return Err(invalid); }
    let reference = connector_ingress_text(request, "proof_ref", 128)?;
    let snapshot = authorities.lock().map_err(|_| "beichen.state_unavailable")?.get(&reference)
        .filter(|value| value.expires_at > Instant::now()).cloned().ok_or(invalid)?;
    let basis = snapshot.trusted_context.native_pdi_basis.as_ref().ok_or(invalid)?;
    let capture = &basis.capture;
    let feedback_control=control && capture.control_operation=="framework.pdi.workbench.run.rebind"
        && capture.workbench_feedback.is_some();
    if capture.receiver.get("person_id") != Some(&json!(person_id)) || (capture.message.is_none() != control && !feedback_control)
        || (!control && (!matches!(capture.control_operation.as_str(),"framework.pdi.message.submit"|"framework.pdi.run.rebind")
            || capture.workbench_feedback.is_some()))
        || basis.event_sha256.is_some() || snapshot.run_id.is_some() { return Err(invalid); }
    let event_binding = if control { None } else {
        let message = capture.message.as_ref().ok_or(invalid)?;
        let event = request.get("event").ok_or(invalid)?;
        if request.get("message") != Some(message)
            || event.get("event_id") != payload.get("event_id")
            || payload.get("source_adapter") != Some(&json!(snapshot.trusted_context.source_adapter))
            || payload.get("source_instance_id") != Some(&json!(snapshot.trusted_context.source_instance_id))
            || payload.get("actor_external_id") != Some(&json!(snapshot.trusted_context.actor_external_id))
            || payload.get("session_id") != Some(&json!(snapshot.trusted_context.session_id)) { return Err(invalid); }
        let event_sha = native_pdi_media_event_sha256(message, &capture.receiver, event, false, capture.native_content.as_ref())?;
        let path = verified_framework_cognition_path(&snapshot.trusted_context, message, event)?;
        Some((event_sha, path))
    };
    (capture.read_current)()?;
    (capture.commit_current)(&mut || {
        let mut retained = authorities.lock().map_err(|_| "beichen.state_unavailable")?;
        let current = retained.get_mut(&reference).filter(|value| value.expires_at > Instant::now()).ok_or(invalid)?;
        if current.trusted_context.native_pdi_basis.as_ref() != Some(basis) || current.run_id.is_some() { return Err(invalid); }
        if let Some((event_sha, path)) = &event_binding {
            current.event_id = connector_ingress_text(payload, "event_id", 128)?;
            current.trusted_context.cognition_channel_path = Some(path.clone());
            current.trusted_context.native_pdi_basis = Some(NativePdiIdentityBasis { capture:capture.clone(), event_sha256:Some(event_sha.clone()), activation_ready:false });
        }
        Ok(())
    })?;
    Ok(json!({"authority_token":reference,"expires_in_seconds":CONNECTOR_INGRESS_HOST_AUTHORITY_TTL.as_secs(),
        "host_scope":null,"pdi_native_receiver":capture.receiver}))
}

fn native_pdi_workbench_event_sha256(capture:&CapturedNativePdi,owner:Option<&Value>,event:&Value,bound:bool)->Result<String,&'static str> {
    let invalid="beichen.connector_ingress_authority_scope_mismatch";
    let feedback=capture.workbench_feedback.as_ref().ok_or(invalid)?;
    let mut normalized=event.clone();
    let metadata=normalized.pointer_mut("/source/metadata").and_then(Value::as_object_mut).ok_or(invalid)?;
    let frozen=metadata.remove("pdi_native_receiver");
    if (bound && frozen.as_ref()!=Some(&capture.receiver)) || (!bound && frozen.is_some()) {return Err(invalid);}
    if let Some(owner)=owner {
        if native_pdi_media_event_sha256(capture.message.as_ref().ok_or(invalid)?,&capture.receiver,owner,true,capture.native_content.as_ref())?!=feedback.root_sha256 {return Err(invalid);}
        let mut source=owner["source"].clone();
        source.pointer_mut("/metadata").and_then(Value::as_object_mut).ok_or(invalid)?.remove("pdi_native_receiver");
        let mut execution=owner["execution"].clone();
        if let Some(execution)=execution.as_object_mut() {execution.insert("model_route".into(),Value::Null);}
        let dedup=format!("beichen-agent-task-feedback:{}",feedback.task_id);
        let id=format!("evt_{}",&format!("{:x}",sha2::Sha256::digest(dedup.as_bytes()))[..32]);
        if normalized["source"]!=source || normalized["actor"]!=owner["actor"] || normalized["session"]!=owner["session"]
            || normalized["execution"]!=execution || normalized["event_type"]!="message" || !normalized["reply_target"].is_null()
            || normalized["event_id"]!=id || normalized["deduplication_key"]!=dedup
            || normalized.pointer("/metadata/task_id")!=Some(&json!(feedback.task_id))
            || normalized.pointer("/metadata/feedback_event_id")!=Some(&json!(id))
            || normalized.pointer("/metadata/do_not_reply_to_callback")!=Some(&json!(true))
            || normalized.pointer("/payload/content/1/data/task_id")!=Some(&json!(feedback.task_id)) {return Err(invalid);}
    }
    if serde_json::to_vec(&normalized).map_err(|_|invalid)?.len()>128*1024 {return Err(invalid);}
    pdi_canonical_digest(&normalized)
}

fn issue_native_pdi_workbench_authority(authorities:&Mutex<HashMap<String,ConnectorIngressHostAuthority>>,
    person_id:&str,payload:&serde_json::Map<String,Value>)->Result<Value,&'static str> {
    let invalid="beichen.connector_ingress_authority_scope_mismatch";
    if payload.len()!=6 {return Err(invalid);}
    let request=payload.get("native_pdi_workbench_feedback").and_then(Value::as_object).ok_or(invalid)?;
    if request.len()!=5 {return Err(invalid);}
    let reference=connector_ingress_text(request,"proof_ref",128)?;
    let snapshot=authorities.lock().map_err(|_|"beichen.state_unavailable")?.get(&reference)
        .filter(|value|value.expires_at>Instant::now()).cloned().ok_or(invalid)?;
    let basis=snapshot.trusted_context.native_pdi_basis.as_ref().ok_or(invalid)?;
    let capture=&basis.capture;
    let feedback=capture.workbench_feedback.as_ref().ok_or(invalid)?;
    let event=request.get("event").ok_or(invalid)?;
    if capture.receiver["person_id"]!=person_id || basis.event_sha256.is_some() || snapshot.run_id.is_some()
        || !matches!(capture.control_operation.as_str(),"framework.pdi.workbench.prepare"|"framework.pdi.workbench.run.rebind")
        || request.get("task_id")!=Some(&json!(feedback.task_id)) || request.get("owner_run_id")!=Some(&json!(feedback.owner_run_id))
        || event.get("event_id")!=payload.get("event_id")
        || payload.get("source_adapter")!=Some(&json!(snapshot.trusted_context.source_adapter))
        || payload.get("source_instance_id")!=Some(&json!(snapshot.trusted_context.source_instance_id))
        || payload.get("actor_external_id")!=Some(&json!(snapshot.trusted_context.actor_external_id))
        || payload.get("session_id")!=Some(&json!(snapshot.trusted_context.session_id)) {return Err(invalid);}
    let event_sha=native_pdi_workbench_event_sha256(capture,Some(request.get("owner_event").ok_or(invalid)?),event,false)?;
    (capture.read_current)()?;
    (capture.commit_current)(&mut || {
        let mut retained=authorities.lock().map_err(|_|"beichen.state_unavailable")?;
        let current=retained.get_mut(&reference).filter(|value|value.expires_at>Instant::now()).ok_or(invalid)?;
        if current.trusted_context.native_pdi_basis.as_ref()!=Some(basis) || current.run_id.is_some() {return Err(invalid);}
        current.event_id=connector_ingress_text(payload,"event_id",128)?;
        current.trusted_context.native_pdi_basis=Some(NativePdiIdentityBasis {capture:capture.clone(),event_sha256:Some(event_sha.clone()),activation_ready:false});
        Ok(())
    })?;
    Ok(json!({"authority_token":reference,"expires_in_seconds":CONNECTOR_INGRESS_HOST_AUTHORITY_TTL.as_secs(),
        "host_scope":null,"pdi_native_receiver":capture.receiver}))
}

fn bind_native_pdi_ingress_authority(
    authorities: &Mutex<HashMap<String, ConnectorIngressHostAuthority>>, person_id: &str,
    payload: &serde_json::Map<String, Value>,
) -> Result<Value, &'static str> {
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    if payload.len() != 4 { return Err(invalid); }
    let token = connector_ingress_text(payload, "authority_token", 128)?;
    let event_id = connector_ingress_text(payload, "event_id", 128)?;
    let run_id = connector_ingress_text(payload, "run_id", 128)?;
    let snapshot = authorities.lock().map_err(|_| "beichen.state_unavailable")?.get(&token)
        .filter(|value| value.expires_at > Instant::now()).cloned().ok_or(invalid)?;
    let basis = snapshot.trusted_context.native_pdi_basis.as_ref().ok_or(invalid)?;
    let capture = &basis.capture;
    let event = payload.get("native_pdi_event").ok_or(invalid)?;
    let event_sha=if let Some(feedback)=capture.workbench_feedback.as_ref() {
        if feedback.feedback_run_id.as_ref().is_some_and(|expected|expected!=&run_id) {return Err(invalid);}
        native_pdi_workbench_event_sha256(capture,None,event,true)?
    } else {native_pdi_media_event_sha256(capture.message.as_ref().ok_or(invalid)?,&capture.receiver,event,true,capture.native_content.as_ref())?};
    if capture.receiver.get("person_id") != Some(&json!(person_id)) || snapshot.event_id != event_id
        || event.get("event_id") != Some(&json!(event_id))
        || snapshot.run_id.as_ref().is_some_and(|value| value != &run_id)
        || basis.event_sha256.as_deref() != Some(event_sha.as_str()) { return Err(invalid); }
    (capture.read_current)()?;
    (capture.commit_current)(&mut || {
        let mut retained = authorities.lock().map_err(|_| "beichen.state_unavailable")?;
        let current = retained.get_mut(&token).filter(|value| value.expires_at > Instant::now()).ok_or(invalid)?;
        if current.event_id != event_id || current.run_id != snapshot.run_id
            || current.trusted_context.native_pdi_basis.as_ref() != Some(basis) { return Err(invalid); }
        current.run_id = Some(run_id.clone());
        Ok(())
    })?;
    Ok(json!({"bound":true}))
}

#[cfg(test)]
mod native_pdi_receiver_basis_tests {
    use super::*;
    struct Fixture {
        authorities:Arc<Mutex<HashMap<String,ConnectorIngressHostAuthority>>>,
        live:Arc<AtomicBool>, message:Value, receiver:Value, event:Value,
    }
    impl Fixture {
        fn new() -> Self {
            let message=json!({"route_version":"pdi.desktop.v1","workspace_id":"a".repeat(32),"host_device_id":"1".repeat(32),
                "source_workspace_id":"third-author","source_device_id":"2".repeat(32),"event_id":"d".repeat(32),
                "account_id":"b".repeat(64),"account_name":"Author","actor_kind":"user","conversation_id":"c".repeat(32),
                "conversation_kind":"direct","text":"original text","timestamp_ms":1000});
            let receiver=json!({"version":1,"person_id":"8".repeat(64),"device_id":"9".repeat(32),
                "source_workspace_id":"receiver-workspace","native_principal_id":"7".repeat(64),"data_binding":"6".repeat(64),
                "host_workspace_id":"a".repeat(32),"host_device_id":"1".repeat(32)});
            let mut route=serde_json::Map::new();
            for key in ["route_version","workspace_id","host_device_id","source_workspace_id","source_device_id","event_id",
                "account_id","actor_kind","conversation_id","conversation_kind"] { route.insert(key.into(),message[key].clone()); }
            route.insert("event_sha256".into(),json!(pdi_canonical_digest(&message).unwrap()));
            let external=format!("pdi-desktop:{}",pdi_canonical_digest(&json!(["pdi.desktop.v1",message["workspace_id"],
                message["host_device_id"],message["source_workspace_id"],message["source_device_id"],message["event_id"]])).unwrap());
            let session=format!("framework:pdi.desktop.v1:{}:{}:direct:{}","1".repeat(32),"a".repeat(32),"c".repeat(32));
            let event=json!({"event_id":"evt_original","event_type":"message","occurred_at":"1970-01-01T00:00:01Z",
                "deduplication_key":format!("yichen.framework.main:{external}"),
                "direct_user_interaction":true,"execution":{"schema_version":"1.0","control_mode":"project","work_mode_id":1,"model_route":null},
                "source":{"adapter":"yichen_framework","module_id":"yichen.framework.main","instance_id":message["workspace_id"],
                    "external_event_id":external,"metadata":{"reply_policy":"should_reply","memory_policy":"write"}},
                "actor":{"kind":"user","external_id":message["account_id"],"display_name":"Author"},
                "session":{"session_id":session,"scope":"direct","external_id":message["conversation_id"]},
                "payload":serde_json::from_str::<Value>(include_str!("../../../../tests/beichen_hub/fixtures/framework_native_message_payload_v1.json")).unwrap(),
                "reply_target":{"address":{"workspace_id":message["workspace_id"],"account_id":message["account_id"],
                    "conversation_id":message["conversation_id"],"transport":"personal","scope":"direct",
                    "session_id":format!("framework:{}:direct:{}","a".repeat(32),"c".repeat(32))},"metadata":{"pdi_route":route}},
                "metadata":{"pdi_route":route,"inbound_handling_candidate":{"should_reply":true,"reason":"private_always"},
                     "standard_information":{"source":{"platform":"yichen_framework","external_event_id":external},
                    "actor":{"kind":"user","external_id":message["account_id"]},"direct_user_interaction":true,
                    "reply_policy":"should_reply","memory_policy":"write","reply_decision":{"should_reply":true,"reason":"private_always"},
                     "routing_policy":{"session_id":session},"target":{"kind":"direct_session","target_id":message["conversation_id"],
                        "address":{"workspace_id":message["workspace_id"],"account_id":message["account_id"],
                            "conversation_id":message["conversation_id"],"transport":"personal","scope":"direct",
                            "session_id":format!("framework:{}:direct:{}","a".repeat(32),"c".repeat(32))}}}}});
            let authorities=Arc::new(Mutex::new(HashMap::new()));
            let live=Arc::new(AtomicBool::new(true));
            let read_live=live.clone(); let read_map=authorities.clone();
            let read_current:NativeServerCurrentRead=Arc::new(move || {
                assert!(read_map.try_lock().is_ok());
                if read_live.load(Ordering::Acquire) {Ok(())} else {Err("remote.request_context_changed")}
            });
            let commit_live=live.clone();
            let commit_current:NativeServerCommitFence=Arc::new(move |commit| {
                if !commit_live.load(Ordering::Acquire) {return Err("remote.request_context_changed");} commit()
            });
            let capture=Arc::new(CapturedNativePdi {reference:"5".repeat(32),receiver:receiver.clone(),message:Some(message.clone()),native_content:None,
                read_current:read_current.clone(),commit_current,check_owner_current:read_current,control_operation:"framework.pdi.message.submit".into(),
                authorities:Arc::downgrade(&authorities),check_source_selection:Arc::new(||Ok(())),workbench_feedback:None});
            let mut trusted=TrustedCognitionContext::new("yichen_framework".into(),"a".repeat(32),"b".repeat(64),session);
            trusted.native_pdi_basis=Some(NativePdiIdentityBasis {capture,event_sha256:None,activation_ready:false});
            authorities.lock().unwrap().insert("5".repeat(32),ConnectorIngressHostAuthority {event_id:String::new(),run_id:None,
                trusted_context:trusted,workspace_id:"receiver-workspace".into(),trusted_desktop_outbound_context:None,
                internal_notice_owner_scope:None,migration_scope:None,trace_id:"trace".into(),
                expires_at:Instant::now()+CONNECTOR_INGRESS_HOST_AUTHORITY_TTL});
            Self {authorities,live,message,receiver,event}
        }
        fn relay() -> Self {
            let bundle:Value=serde_json::from_str(include_str!("../../../../tests/beichen_hub/fixtures/framework_pdi_v3_native_event.json")).unwrap();
            let mut fixture=Self::new();
            fixture.message=bundle["message"].clone();fixture.receiver=bundle["receiver"].clone();fixture.event=bundle["event"].clone();
            fixture.refresh_relay_capture();
            fixture
        }
        fn refresh_relay_capture(&self) {
            let mut retained= self.authorities.lock().unwrap();
            let authority=retained.get_mut(&"5".repeat(32)).unwrap();
            let old=authority.trusted_context.native_pdi_basis.as_ref().unwrap().capture.clone();
            let capture=Arc::new(CapturedNativePdi {reference:old.reference.clone(),receiver:self.receiver.clone(),message:Some(self.message.clone()),native_content:None,
                read_current:old.read_current.clone(),commit_current:old.commit_current.clone(),check_owner_current:old.check_owner_current.clone(),
                control_operation:old.control_operation.clone(),authorities:old.authorities.clone(),check_source_selection:old.check_source_selection.clone(),workbench_feedback:None});
            let mut trusted=TrustedCognitionContext::new("yichen_framework".into(),self.message["workspace_id"].as_str().unwrap().into(),
                self.message["account_id"].as_str().unwrap().into(),self.event["session"]["session_id"].as_str().unwrap().into());
            trusted.native_pdi_basis=Some(NativePdiIdentityBasis {capture,event_sha256:None,activation_ready:false});
            authority.trusted_context=trusted;
        }
        fn silent(relay: bool) -> Self {
            let mut fixture = if relay { Self::relay() } else { Self::new() };
            fixture.message["conversation_kind"] = json!("group");
            fixture.message["text"] = json!("untriggered group text");
            let route = if relay {
                fixture.message["delivery"]["event_sha256"] = json!(pdi_canonical_digest(&json!({
                    "event_id":fixture.message["event_id"],"actor":{"kind":fixture.message["actor_kind"],
                        "account_id":fixture.message["account_id"],"display_name":fixture.message["account_name"]},
                    "conversation":{"id":fixture.message["conversation_id"],"kind":fixture.message["conversation_kind"]},
                    "text":fixture.message["text"],"timestamp_ms":fixture.message["timestamp_ms"],"origin":fixture.message["origin"]})).unwrap());
                native_pdi_route_v2(&fixture.message, &fixture.receiver).unwrap()
            } else {
                let mut route = fixture.event["metadata"]["pdi_route"].clone();
                route["conversation_kind"] = json!("group");
                route["event_sha256"] = json!(pdi_canonical_digest(&fixture.message).unwrap());
                route
            };
            let session = fixture.event["session"]["session_id"].as_str().unwrap().replace(":direct:", ":group:");
            fixture.event["session"]["session_id"] = json!(session);
            fixture.event["session"]["scope"] = json!("group");
            fixture.event["payload"]["content"][0]["text"] = fixture.message["text"].clone();
            fixture.event["source"]["metadata"]["reply_policy"] = json!("no_reply");
            fixture.event["metadata"]["pdi_route"] = route;
            let standard = &mut fixture.event["metadata"]["standard_information"];
            standard["payload_parts"] = json!([{"part_type":"text","content":fixture.message["text"]}]);
            standard["routing_policy"]["session_id"] = json!(session);
            standard["target"]["kind"] = json!("group_session");
            standard["target"]["address"]["scope"] = json!("group");
            standard["target"]["address"]["session_id"] = json!(format!("framework:{}:group:{}",
                fixture.message["workspace_id"].as_str().unwrap(), fixture.message["conversation_id"].as_str().unwrap()));
            standard["reply_policy"] = json!("no_reply");
            standard["reply_decision"] = json!({"should_reply":false,"reason":"no_trigger"});
            standard["direct_user_interaction"] = json!(false);
            fixture.event["metadata"]["inbound_handling_candidate"] = json!({"should_reply":false,"reason":"no_trigger"});
            fixture.event["direct_user_interaction"] = json!(false);
            fixture.event["reply_target"] = Value::Null;
            fixture.event["execution"] = Value::Null;
            let mut retained = fixture.authorities.lock().unwrap();
            let authority = retained.get_mut(&"5".repeat(32)).unwrap();
            let old = authority.trusted_context.native_pdi_basis.as_ref().unwrap().capture.clone();
            let capture = Arc::new(CapturedNativePdi { reference:old.reference.clone(), receiver:fixture.receiver.clone(),
                message:Some(fixture.message.clone()), native_content:None, read_current:old.read_current.clone(),
                commit_current:old.commit_current.clone(), check_owner_current:old.check_owner_current.clone(),
                control_operation:old.control_operation.clone(), authorities:old.authorities.clone(),
                check_source_selection:old.check_source_selection.clone(), workbench_feedback:None });
            let mut trusted = TrustedCognitionContext::new("yichen_framework".into(), fixture.message["workspace_id"].as_str().unwrap().into(),
                fixture.message["account_id"].as_str().unwrap().into(), session);
            trusted.native_pdi_basis = Some(NativePdiIdentityBasis { capture, event_sha256:None, activation_ready:false });
            authority.trusted_context = trusted;
            drop(retained);
            fixture
        }
        fn issue_payload(&self) -> Value {
            json!({"event_id":self.event["event_id"],"source_adapter":"yichen_framework","source_instance_id":self.message["workspace_id"],
                "actor_external_id":self.message["account_id"],"session_id":self.event["session"]["session_id"],
                "native_pdi_admission":{"proof_ref":"5".repeat(32),"message":self.message,"event":self.event}})
        }
        fn bind_payload(&self) -> Value {
            let mut event=self.event.clone(); event["source"]["metadata"]["pdi_native_receiver"]=self.receiver.clone();
            json!({"authority_token":"5".repeat(32),"event_id":self.event["event_id"],"run_id":"run_original","native_pdi_event":event})
        }
        fn sticker() -> Self {
            let mut fixture = Self::relay();
            let content = json!({"version":1,"parts":[{"kind":"attachment","part_id":"sticker-part","attachment":{
                "media_ref":{"version":1,"media_id":"6".repeat(32),"sha256":"7".repeat(64),"byte_length":1024,
                    "mime_type":"image/gif","width":120,"height":100,"animated":true},
                "display_name":"sticker.gif","metadata":{"sticker":{"id":"generated-id","tags":["agree"]}}}}]});
            let body = serde_json::from_value::<yichen_contracts::ConversationContentV1>(content.clone()).unwrap().legacy_body();
            fixture.message["text"] = json!(body);
            fixture.message["delivery"]["event_sha256"] = json!(pdi_canonical_digest(&json!({
                "event_id":fixture.message["event_id"],"actor":{"kind":fixture.message["actor_kind"],
                    "account_id":fixture.message["account_id"],"display_name":fixture.message["account_name"]},
                "conversation":{"id":fixture.message["conversation_id"],"kind":fixture.message["conversation_kind"]},
                "text":fixture.message["text"],"timestamp_ms":fixture.message["timestamp_ms"],"origin":fixture.message["origin"]})).unwrap());
            let route = native_pdi_route_v2(&fixture.message, &fixture.receiver).unwrap();
            fixture.event["metadata"]["pdi_route"] = route.clone();
            fixture.event["reply_target"]["metadata"]["pdi_route"] = route;
            fixture.event["metadata"]["pdi_content_v1"] = content.clone();
            fixture.event["payload"]["content"][0]["text"] = json!(body);
            fixture.event["metadata"]["standard_information"]["payload_parts"][0]["content"] = json!(body);
            let source = json!({"attachment_id":format!("att_{}","9".repeat(32)),"transfer_id":format!("transfer-{}","9".repeat(32)),
                "display_name":"sticker.gif","media_kind":"image","mime_type":"image/gif","size_bytes":1024,
                "temporary":true,"local_path":"I:\\owned\\sticker.gif","metadata":content["parts"][0]["attachment"]["metadata"]});
            let attachment = json!({"schema_version":"1.0","attachment_id":source["attachment_id"],"media_type":"image",
                "filename":"sticker.gif","mime_type":"image/gif","size_bytes":1024,"locators":[{"schema_version":"1.0",
                    "kind":"local_path","value":source["local_path"],"provider":null,"temporary":true,
                    "metadata":{"transfer_id":source["transfer_id"]}}],
                "metadata":{"transfer_id":source["transfer_id"],"sticker":source["metadata"]["sticker"]}});
            fixture.event["payload"]["content"].as_array_mut().unwrap().push(json!({"schema_version":"1.0","kind":"attachment","attachment":attachment}));
            fixture.event["metadata"]["standard_information"]["payload_parts"].as_array_mut().unwrap().push(json!({
                "schema_version":"1.0","part_id":"sticker-part","part_type":"image","content":null,"asset_ref":null,
                "attachment":attachment,"mime_type":null,"duration_seconds":null,"size_bytes":null,"alt_text":null,"transcript":null,"metadata":{}}));
            {
                let mut retained = fixture.authorities.lock().unwrap();
                let authority = retained.get_mut(&"5".repeat(32)).unwrap();
                let old = authority.trusted_context.native_pdi_basis.as_ref().unwrap().capture.clone();
                let capture = Arc::new(CapturedNativePdi { reference:old.reference.clone(), receiver:fixture.receiver.clone(),
                    message:Some(fixture.message.clone()),native_content:Some(json!({"version":1,"content":content,"attachments":[source]})),
                    read_current:old.read_current.clone(),commit_current:old.commit_current.clone(),check_owner_current:old.check_owner_current.clone(),
                    control_operation:old.control_operation.clone(),authorities:old.authorities.clone(),check_source_selection:old.check_source_selection.clone(),workbench_feedback:None });
                authority.trusted_context.native_pdi_basis=Some(NativePdiIdentityBasis {capture,event_sha256:None,activation_ready:false});
            }
            fixture
        }
        fn workbench() -> (Self,Value,Value) {
            let fixture=Self::relay();
            let vector:Value=serde_json::from_str(include_str!("../../../../tests/beichen_hub/fixtures/framework_pdi_workbench_feedback.json")).unwrap();
            let mut owner=fixture.event.clone();owner["source"]["metadata"]["pdi_native_receiver"]=fixture.receiver.clone();
            let mut event=vector["event"].clone();event["source"]["metadata"].as_object_mut().unwrap().remove("pdi_native_receiver");
            let root_sha=native_pdi_event_sha256(&fixture.message,&fixture.receiver,&owner,true).unwrap();
            {
                let mut retained=fixture.authorities.lock().unwrap();
                let authority=retained.get_mut(&"5".repeat(32)).unwrap();
                let old=authority.trusted_context.native_pdi_basis.as_ref().unwrap().capture.clone();
                let capture=Arc::new(CapturedNativePdi {reference:old.reference.clone(),receiver:fixture.receiver.clone(),message:Some(fixture.message.clone()),native_content:None,
                    read_current:old.read_current.clone(),commit_current:old.commit_current.clone(),check_owner_current:old.check_owner_current.clone(),
                    control_operation:"framework.pdi.workbench.prepare".into(),authorities:old.authorities.clone(),check_source_selection:old.check_source_selection.clone(),
                    workbench_feedback:Some(NativePdiWorkbenchFeedbackScope {task_id:vector["task"]["task_id"].as_str().unwrap().into(),
                        owner_run_id:vector["task"]["owner_run_id"].as_str().unwrap().into(),root_sha256:root_sha,
                        feedback_run_id:Some(format!("run_{}","f".repeat(32)))})});
                authority.trusted_context.native_pdi_basis=Some(NativePdiIdentityBasis {capture,event_sha256:None,activation_ready:false});
            }
            let issue=json!({"event_id":event["event_id"],"source_adapter":event["source"]["adapter"],"source_instance_id":event["source"]["instance_id"],
                "actor_external_id":event["actor"]["external_id"],"session_id":event["session"]["session_id"],"native_pdi_workbench_feedback":{
                    "proof_ref":"5".repeat(32),"task_id":vector["task"]["task_id"],"owner_run_id":vector["task"]["owner_run_id"],"owner_event":owner,"event":event}});
            (fixture,issue,vector["event"].clone())
        }
    }
    #[test]
    fn silent_group_admission_uses_standard_destination_and_exact_receiver_without_reply_target() {
        for relay in [false, true] {
            let fixture = Fixture::silent(relay);
            assert_eq!(fixture.event["reply_target"], Value::Null);
            let person = fixture.receiver["person_id"].as_str().unwrap();
            assert!(issue_native_pdi_ingress_authority(&fixture.authorities, &"0".repeat(64),
                fixture.issue_payload().as_object().unwrap()).is_err());
            let issued = issue_native_pdi_ingress_authority(&fixture.authorities, person,
                fixture.issue_payload().as_object().unwrap()).unwrap();
            assert_eq!(issued["pdi_native_receiver"], fixture.receiver);
            bind_native_pdi_ingress_authority(&fixture.authorities, person,
                fixture.bind_payload().as_object().unwrap()).unwrap();
            let mut changed = fixture.bind_payload();
            changed["event_id"] = json!("evt_other");
            changed["native_pdi_event"]["event_id"] = json!("evt_other");
            assert!(bind_native_pdi_ingress_authority(&fixture.authorities, person, changed.as_object().unwrap()).is_err());
            let mut changed = fixture.bind_payload();
            changed["native_pdi_event"]["source"]["metadata"]["pdi_native_receiver"]["data_binding"] = json!("0".repeat(64));
            assert!(bind_native_pdi_ingress_authority(&fixture.authorities, person, changed.as_object().unwrap()).is_err());
        }
    }
    #[test]
    fn silent_group_rejects_changed_or_missing_destination_policy_and_event_fields() {
        for relay in [false, true] {
            let fixture = Fixture::silent(relay);
            for path in ["/metadata/standard_information/target/address/workspace_id",
                "/metadata/standard_information/target/address/account_id", "/metadata/standard_information/target/address/conversation_id",
                "/metadata/standard_information/target/address/transport", "/metadata/standard_information/target/address/scope",
                "/metadata/standard_information/target/address/session_id", "/metadata/standard_information/target/kind",
                "/metadata/standard_information/target/target_id", "/metadata/standard_information/routing_policy/session_id",
                "/metadata/standard_information/reply_policy", "/metadata/standard_information/memory_policy",
                "/metadata/standard_information/reply_decision/should_reply", "/metadata/standard_information/reply_decision/reason",
                "/metadata/standard_information/direct_user_interaction", "/metadata/inbound_handling_candidate/should_reply",
                "/metadata/inbound_handling_candidate/reason", "/source/metadata/reply_policy", "/source/metadata/memory_policy",
                "/direct_user_interaction", "/reply_target", "/execution", "/metadata/pdi_route/event_sha256",
                "/payload/content/0/text", "/occurred_at", "/source/external_event_id", "/session/session_id"] {
                let mut changed = fixture.event.clone();
                *changed.pointer_mut(path).unwrap() = json!("wrong");
                assert!(native_pdi_event_sha256(&fixture.message, &fixture.receiver, &changed, false).is_err(), "changed {path}, relay={relay}");
                let mut missing = fixture.event.clone();
                let (parent, key) = path.rsplit_once('/').unwrap();
                missing.pointer_mut(parent).unwrap().as_object_mut().unwrap().remove(key);
                assert!(native_pdi_event_sha256(&fixture.message, &fixture.receiver, &missing, false).is_err(), "missing {path}, relay={relay}");
            }
            let mut forged = fixture.event.clone();
            forged["source"]["metadata"]["beichen_trusted_host_scope"] = json!({"owner":true});
            assert!(native_pdi_event_sha256(&fixture.message, &fixture.receiver, &forged, false).is_err());
        }
    }
    #[test]
    fn missing_reply_target_is_not_a_direct_or_reply_required_bypass() {
        for relay in [false, true] {
            let direct = if relay { Fixture::relay() } else { Fixture::new() };
            let mut changed = direct.event.clone();
            changed["reply_target"] = Value::Null;
            assert!(native_pdi_event_sha256(&direct.message, &direct.receiver, &changed, false).is_err());
            let group = Fixture::silent(relay);
            let mut changed = group.event.clone();
            changed["reply_target"] = direct.event["reply_target"].clone();
            assert!(native_pdi_event_sha256(&group.message, &group.receiver, &changed, false).is_err());
            let mut changed = group.event.clone();
            changed["metadata"]["standard_information"]["reply_policy"] = json!("should_reply");
            changed["source"]["metadata"]["reply_policy"] = json!("should_reply");
            assert!(native_pdi_event_sha256(&group.message, &group.receiver, &changed, false).is_err());
        }
    }
    #[test]
    fn replying_groups_keep_exact_original_target_route_and_destination_checks() {
        for relay in [false, true] {
            let mut fixture = Fixture::silent(relay);
            fixture.event["metadata"]["standard_information"]["reply_policy"] = json!("should_reply");
            fixture.event["metadata"]["standard_information"]["reply_decision"] = json!({"should_reply":true,"reason":"group_always"});
            fixture.event["metadata"]["standard_information"]["direct_user_interaction"] = json!(true);
            fixture.event["metadata"]["inbound_handling_candidate"] = json!({"should_reply":true,"reason":"group_always"});
            fixture.event["source"]["metadata"]["reply_policy"] = json!("should_reply");
            fixture.event["direct_user_interaction"] = json!(true);
            fixture.event["execution"] = json!({"schema_version":"1.0","control_mode":"project","work_mode_id":1,"model_route":null});
            fixture.event["reply_target"] = json!({"address":fixture.event["metadata"]["standard_information"]["target"]["address"],
                "metadata":{"pdi_route":fixture.event["metadata"]["pdi_route"]}});
            native_pdi_event_sha256(&fixture.message, &fixture.receiver, &fixture.event, false).unwrap();
            for path in ["/reply_target/address/workspace_id", "/reply_target/address/account_id", "/reply_target/address/conversation_id",
                "/reply_target/address/transport", "/reply_target/address/scope", "/reply_target/address/session_id", "/reply_target/metadata/pdi_route"] {
                let mut changed = fixture.event.clone();
                *changed.pointer_mut(path).unwrap() = json!("wrong");
                assert!(native_pdi_event_sha256(&fixture.message, &fixture.receiver, &changed, false).is_err(), "changed {path}");
            }
        }
    }
    #[test]
    fn original_workbench_mapping_seals_one_new_feedback_hash_readonly_not_root_admission() {
        let (fixture,issue,event)=Fixture::workbench();
        assert!(issue_native_pdi_ingress_authority(&fixture.authorities,fixture.receiver["person_id"].as_str().unwrap(),fixture.issue_payload().as_object().unwrap()).is_err());
        issue_native_pdi_workbench_authority(&fixture.authorities,fixture.receiver["person_id"].as_str().unwrap(),issue.as_object().unwrap()).unwrap();
        let mut bind=json!({"authority_token":"5".repeat(32),"event_id":event["event_id"],"run_id":format!("run_{}","f".repeat(32)),"native_pdi_event":event});
        bind_native_pdi_ingress_authority(&fixture.authorities,fixture.receiver["person_id"].as_str().unwrap(),bind.as_object().unwrap()).unwrap();
        let trusted=fixture.authorities.lock().unwrap().get(&"5".repeat(32)).unwrap().trusted_context.clone();
        assert!(trusted.cognition_channel_path.is_none());
        trusted.native_pdi_basis.as_ref().unwrap().check_bound_current().unwrap();
        for operation in [YICHEN_TOOL_GATEWAY_INVOKE_OPERATION,YICHEN_TOOL_GATEWAY_TASK_OPERATION,XINGSHI_BUSINESS_MUTATE_OPERATION,"yichen.workbench.task_bind"] {
            assert_eq!(require_native_server_read_only_boundary(Some(&trusted),operation),Err("beichen.governance.forbidden"));
        }
        bind["native_pdi_event"]["payload"]["content"][1]["data"]["result_summary"]=json!("changed after issue");
        assert!(bind_native_pdi_ingress_authority(&fixture.authorities,fixture.receiver["person_id"].as_str().unwrap(),bind.as_object().unwrap()).is_err());
        fixture.live.store(false,Ordering::Release);
        assert!(trusted.native_pdi_basis.as_ref().unwrap().check_bound_current().is_err());
    }

    #[test]
    fn workbench_feedback_cannot_copy_source_change_parent_task_or_bind_another_run() {
        for path in ["/native_pdi_workbench_feedback/task_id","/native_pdi_workbench_feedback/owner_run_id",
            "/native_pdi_workbench_feedback/owner_event/payload/content/0/text","/native_pdi_workbench_feedback/event/source/instance_id",
            "/native_pdi_workbench_feedback/event/session/session_id","/native_pdi_workbench_feedback/event/event_id"] {
            let (fixture,mut issue,_)=Fixture::workbench();*issue.pointer_mut(path).unwrap()=json!("wrong");
            assert!(issue_native_pdi_workbench_authority(&fixture.authorities,fixture.receiver["person_id"].as_str().unwrap(),issue.as_object().unwrap()).is_err());
        }
        let (fixture,issue,event)=Fixture::workbench();
        issue_native_pdi_workbench_authority(&fixture.authorities,fixture.receiver["person_id"].as_str().unwrap(),issue.as_object().unwrap()).unwrap();
        let bind=json!({"authority_token":"5".repeat(32),"event_id":event["event_id"],"run_id":format!("run_{}","e".repeat(32)),"native_pdi_event":event});
        assert!(bind_native_pdi_ingress_authority(&fixture.authorities,fixture.receiver["person_id"].as_str().unwrap(),bind.as_object().unwrap()).is_err());
    }
    #[test]
    fn receiver_capture_issue_and_exact_run_bind_do_not_use_author_or_body_owner() {
        let fixture=Fixture::new();
        let result=issue_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),fixture.issue_payload().as_object().unwrap()).unwrap();
        assert_eq!(result["pdi_native_receiver"],fixture.receiver);
        bind_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),fixture.bind_payload().as_object().unwrap()).unwrap();
        bind_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),fixture.bind_payload().as_object().unwrap()).unwrap();
        let trusted = fixture.authorities.lock().unwrap()[&"5".repeat(32)].trusted_context.clone();
        assert_eq!(trusted.session_id, fixture.event["session"]["session_id"].as_str().unwrap());
        assert_eq!(trusted.actor_external_id, "b".repeat(64));
        assert_framework_cognition_query(&trusted, &format!("pdi.desktop.v1:{}:direct:{}", "1".repeat(32), "c".repeat(32)));
        let mut changed=fixture.bind_payload();changed["run_id"]=json!("run_other");
        assert!(bind_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),changed.as_object().unwrap()).is_err());
        fixture.live.store(false,Ordering::Release);
        assert!(bind_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),fixture.bind_payload().as_object().unwrap()).is_err());
    }
    #[test]
    fn native_sticker_capture_binds_image_and_tags_without_changing_original_ack_route() {
        let fixture = Fixture::sticker();
        let person = fixture.receiver["person_id"].as_str().unwrap();
        let mut forged = fixture.issue_payload();
        forged["native_pdi_admission"]["event"]["payload"]["content"][1]["attachment"]["locators"][0]["temporary"] = json!(false);
        assert!(issue_native_pdi_ingress_authority(&fixture.authorities,person,forged.as_object().unwrap()).is_err());
        for path in ["/native_pdi_admission/event/payload/content/1/attachment/locators/0/value",
            "/native_pdi_admission/event/metadata/pdi_content_v1/parts/0/attachment/metadata/sticker/tags/0",
            "/native_pdi_admission/event/metadata/standard_information/payload_parts/1/attachment/filename"] {
            let mut changed=fixture.issue_payload(); *changed.pointer_mut(path).unwrap()=json!("changed");
            assert!(issue_native_pdi_ingress_authority(&fixture.authorities,person,changed.as_object().unwrap()).is_err());
        }
        assert!(native_pdi_media_event_sha256(&fixture.message,&fixture.receiver,&fixture.event,false,None).is_err());
        issue_native_pdi_ingress_authority(&fixture.authorities,person,fixture.issue_payload().as_object().unwrap()).unwrap();
        bind_native_pdi_ingress_authority(&fixture.authorities,person,fixture.bind_payload().as_object().unwrap()).unwrap();
        bind_native_pdi_ingress_authority(&fixture.authorities,person,fixture.bind_payload().as_object().unwrap()).unwrap();
        let mut changed=fixture.bind_payload();
        changed["native_pdi_event"]["payload"]["content"][1]["attachment"]["metadata"]["sticker"]["tags"]=json!(["different"]);
        assert!(bind_native_pdi_ingress_authority(&fixture.authorities,person,changed.as_object().unwrap()).is_err());
    }
    #[test]
    fn missing_capture_wrong_host_source_payload_schema_or_receiver_cannot_bind() {
        let fixture=Fixture::new();
        for path in ["/native_pdi_admission/message/host_device_id","/native_pdi_admission/message/source_device_id",
            "/native_pdi_admission/event/metadata/pdi_route/event_sha256","/native_pdi_admission/event/payload/content/0/text"] {
            let mut request=fixture.issue_payload();*request.pointer_mut(path).unwrap()=json!("wrong");
            assert!(issue_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),request.as_object().unwrap()).is_err());
        }
        for path in ["/payload","/payload/content/0"] {
            let mut event=fixture.event.clone();event.pointer_mut(path).unwrap().as_object_mut().unwrap().remove("schema_version");
            assert!(native_pdi_event_sha256(&fixture.message,&fixture.receiver,&event,false).is_err());
        }
        let mut forged=fixture.issue_payload();forged["native_pdi_admission"]["event"]["source"]["metadata"]["pdi_native_receiver"]=json!({"owner":true});
        assert!(issue_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),forged.as_object().unwrap()).is_err());
        assert!(issue_native_pdi_ingress_authority(&fixture.authorities,&"0".repeat(64),fixture.issue_payload().as_object().unwrap()).is_err());
        issue_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),fixture.issue_payload().as_object().unwrap()).unwrap();
        let mut wrong=fixture.bind_payload();wrong["native_pdi_event"]["source"]["metadata"]["pdi_native_receiver"]["data_binding"]=json!("0".repeat(64));
        assert!(bind_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),wrong.as_object().unwrap()).is_err());
    }
    #[test]
    fn relay_native_basis_uses_actual_python_bridge_shape_and_rejects_retargeting() {
        let fixture=Fixture::relay();
        assert_eq!(fixture.message["origin"]["native_author"]["device_id"],"2".repeat(32));
        assert_ne!(fixture.message["origin"]["native_author"]["device_id"],fixture.receiver["device_id"]);
        native_pdi_event_sha256(&fixture.message,&fixture.receiver,&fixture.event,false).unwrap();
        for path in ["/host_source_ref/person_id","/host_source_ref/device_id","/delivery/recipient_actor_ref",
            "/delivery/target_source_ref/source_workspace_id","/origin/native_author/native_principal_id","/delivery/event_sha256"] {
            let mut changed=fixture.message.clone();*changed.pointer_mut(path).unwrap()=json!("wrong");
            assert!(native_pdi_event_sha256(&changed,&fixture.receiver,&fixture.event,false).is_err());
        }
        issue_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),fixture.issue_payload().as_object().unwrap()).unwrap();
        bind_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),fixture.bind_payload().as_object().unwrap()).unwrap();
        let trusted = fixture.authorities.lock().unwrap()[&"5".repeat(32)].trusted_context.clone();
        assert_eq!(trusted.session_id, fixture.event["session"]["session_id"].as_str().unwrap());
        let message = &fixture.message;
        let namespace = pdi_canonical_digest(&json!([message["host_source_ref"], message["delivery"]["scope"],
            "f".repeat(32), message["delivery"]["target_source_ref"]])).unwrap();
        let activity = format!("pdi.desktop.v2:{namespace}:direct:{}", "c".repeat(32));
        assert_framework_cognition_query(&trusted, &activity);
        assert_ne!(trusted.session_id.strip_prefix("framework:"), Some(activity.as_str()));
        let mut changed=fixture.bind_payload();changed["native_pdi_event"]["source"]["metadata"]["pdi_native_receiver"]["data_binding"]=json!("0".repeat(64));
        assert!(bind_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),changed.as_object().unwrap()).is_err());
    }
    #[test]
    fn relay_server_cognition_keeps_member_and_destination_distinct_from_host() {
        let mut fixture = Fixture::relay();
        let workspace = "0".repeat(32);
        let account = "b".repeat(32);
        let conversation = "c".repeat(32);
        let server = "e".repeat(32);
        let origin = json!({"version":1,"kind":"server","server_id":server,"workspace_id":workspace,
            "actor_ref":account,"verified_native_owner":null,"source_ref":null});
        let scope = json!({"kind":"server","server_id":server,"workspace_id":workspace});
        let message = &mut fixture.message;
        message["workspace_id"] = json!(workspace);
        message["account_id"] = json!(account);
        message["origin"] = origin.clone();
        message["delivery"]["scope"] = scope.clone();
        message["delivery"]["origin_sha256"] = json!(pdi_canonical_digest(&origin).unwrap());
        message["delivery"]["event_sha256"] = json!(pdi_canonical_digest(&json!({
            "event_id":message["event_id"],"actor":{"kind":"user","account_id":account,"display_name":message["account_name"]},
            "conversation":{"id":conversation,"kind":"direct"},"text":message["text"],"timestamp_ms":message["timestamp_ms"],"origin":origin,
        })).unwrap());
        let host = &message["host_source_ref"];
        let target = &message["delivery"]["target_source_ref"];
        let recipient = &message["delivery"]["recipient_actor_ref"];
        let source_event = format!("pdi-desktop-v2:{}", pdi_canonical_digest(&json!([
            "pdi.desktop.v2", host, scope, recipient, target, message["event_id"],
        ])).unwrap());
        let session = format!("framework:pdi.desktop.v2:{}:direct:{conversation}",
            pdi_canonical_digest(&json!([host, scope, target])).unwrap());
        let activity = format!("pdi.desktop.v2:{}:direct:{conversation}",
            pdi_canonical_digest(&json!([host, scope, recipient, target])).unwrap());
        let address = json!({"workspace_id":workspace,"account_id":account,"transport":"server",
            "conversation_id":conversation,"session_id":format!("framework:{workspace}:direct:{conversation}"),"scope":"direct"});
        let route = native_pdi_route_v2(message, &fixture.receiver).unwrap();
        let event = &mut fixture.event;
        event["deduplication_key"] = json!(format!("yichen.framework.main:{source_event}"));
        event["source"]["instance_id"] = json!(workspace);
        event["source"]["external_event_id"] = json!(source_event);
        event["actor"]["external_id"] = json!(account);
        event["session"]["session_id"] = json!(session);
        event["reply_target"]["instance_id"] = json!(workspace);
        event["reply_target"]["address"] = address.clone();
        event["reply_target"]["metadata"]["pdi_route"] = route.clone();
        event["metadata"]["pdi_route"] = route;
        let standard = &mut event["metadata"]["standard_information"];
        standard["source"]["channel"] = json!("server");
        standard["source"]["external_event_id"] = json!(source_event);
        standard["source"]["metadata"] = json!({"instance_id":workspace,"workspace_id":workspace});
        standard["actor"]["external_id"] = json!(account);
        standard["target"]["address"] = address;
        standard["routing_policy"]["session_id"] = json!(session);
        standard["metadata"]["authenticated_pdi_origin"] = origin;

        fixture.refresh_relay_capture();
        let person = fixture.receiver["person_id"].as_str().unwrap();
        issue_native_pdi_ingress_authority(&fixture.authorities, person, fixture.issue_payload().as_object().unwrap()).unwrap();
        bind_native_pdi_ingress_authority(&fixture.authorities, person, fixture.bind_payload().as_object().unwrap()).unwrap();
        let trusted = fixture.authorities.lock().unwrap()[&"5".repeat(32)].trusted_context.clone();
        assert_eq!(trusted.source_instance_id, workspace);
        assert_eq!(trusted.actor_external_id, account);
        assert!(trusted.native_pdi_basis.as_ref().unwrap().same_person().is_none());
        assert_framework_cognition_query(&trusted, &activity);
    }
    #[test]
    fn relay_same_person_root_read_uses_receiver_native_principal_not_third_author_or_active_parent() {
        let fixture=Fixture::relay();
        issue_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),fixture.issue_payload().as_object().unwrap()).unwrap();
        bind_native_pdi_ingress_authority(&fixture.authorities,&"8".repeat(64),fixture.bind_payload().as_object().unwrap()).unwrap();
        let context=fixture.authorities.lock().unwrap().get(&"5".repeat(32)).unwrap().trusted_context.clone();
        let lookup=TrustedIdentityLookup {ingress_domain:"external_channel".into(),stable_endpoint:format!("yichen_framework:{}",context.source_instance_id),
            channel_account_id:context.actor_external_id.clone(),native_server_basis:None,native_pdi_basis:context.native_pdi_basis.clone()};
        assert_eq!(read_verified_native_pdi_person_with(&context,&lookup,"original-db",|request| {
            assert_eq!(request.workspace_id,"original-db");
            assert_eq!(request.exact_channel.as_ref().unwrap().channel_account_id,"8".repeat(64));
            assert_eq!(request.host_native_principal_id,fixture.receiver["native_principal_id"].as_str().unwrap());
            assert_ne!(request.host_native_principal_id,fixture.message["origin"]["native_author"]["native_principal_id"].as_str().unwrap());
            Err("synthetic.read-only-root-unavailable")
        }).err(),Some("synthetic.read-only-root-unavailable"));
        fixture.live.store(false,Ordering::Release);
        assert!(read_verified_native_pdi_person_with(&context,&lookup,"original-db",|_|panic!("revocation cannot read root")).is_err());
    }
}

fn issue_native_server_ingress_authority(
    authorities: &Mutex<HashMap<String, ConnectorIngressHostAuthority>>,
    person_id: &str,
    payload: &serde_json::Map<String, Value>,
) -> Result<Value, &'static str> {
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    if payload.len() != 6 { return Err("beichen.connector_ingress_authority_invalid"); }
    let admission = payload.get("native_server_admission").and_then(Value::as_object)
        .filter(|value| value.len() == 3).ok_or("beichen.connector_ingress_authority_invalid")?;
    let reference = connector_ingress_text(admission, "proof_ref", 128)?;
    let snapshot = authorities.lock().map_err(|_| "beichen.state_unavailable")?
        .get(&reference).filter(|value| value.expires_at > Instant::now()).cloned()
        .ok_or("beichen.connector_ingress_authority_unavailable")?;
    let Some(NativeServerIdentityBasis::Captured(capture)) = snapshot.trusted_context.native_server_basis.as_ref() else {
        return Err(invalid);
    };
    if snapshot.run_id.is_some() || !snapshot.event_id.is_empty()
        || capture.creator.formal_person_account_id() != person_id
        || admission.get("message") != Some(&capture.message) {
        return Err(invalid);
    }
    let trusted = &snapshot.trusted_context;
    for (key, expected) in [("source_adapter", &trusted.source_adapter), ("source_instance_id", &trusted.source_instance_id),
        ("actor_external_id", &trusted.actor_external_id), ("session_id", &trusted.session_id)] {
        if payload.get(key).and_then(Value::as_str) != Some(expected.as_str()) { return Err(invalid); }
    }
    let event_id = connector_ingress_text(payload, "event_id", 128)?;
    let event = admission.get("event").ok_or(invalid)?;
    if event.get("event_id").and_then(Value::as_str) != Some(event_id.as_str()) { return Err(invalid); }
    let event_sha256 = native_server_media_event_sha256(&capture.message, event, capture.native_content.as_ref())?;
    let path = verified_framework_cognition_path(trusted, &capture.message, event)?;
    (capture.read_current)()?;
    (capture.commit_current)(&mut || {
        let mut retained = authorities.lock().map_err(|_| "beichen.state_unavailable")?;
        let current = retained.get_mut(&reference).filter(|value| value.expires_at > Instant::now())
            .ok_or("beichen.connector_ingress_authority_unavailable")?;
        if current.expires_at != snapshot.expires_at || !current.event_id.is_empty() || current.run_id.is_some()
            || current.trusted_context.native_server_basis != snapshot.trusted_context.native_server_basis { return Err(invalid); }
        current.event_id = event_id.clone();
        current.trusted_context.cognition_channel_path = Some(path.clone());
        current.trusted_context.native_server_basis = Some(NativeServerIdentityBasis::Issued {
            capture: capture.clone(), event_id: event_id.clone(), event_sha256: event_sha256.clone(),
        });
        Ok(())
    })?;
    Ok(json!({"authority_token":reference,
        "expires_in_seconds":snapshot.expires_at.saturating_duration_since(Instant::now()).as_secs().max(1),
        "host_scope":null}))
}

fn bind_native_server_ingress_authority(
    authorities: &Mutex<HashMap<String, ConnectorIngressHostAuthority>>,
    person_id: &str,
    payload: &serde_json::Map<String, Value>,
) -> Result<Value, &'static str> {
    let invalid = "beichen.connector_ingress_authority_scope_mismatch";
    if payload.len() != 4 { return Err("beichen.connector_ingress_authority_invalid"); }
    let reference = connector_ingress_text(payload, "authority_token", 128)?;
    let event_id = connector_ingress_text(payload, "event_id", 128)?;
    let run_id = connector_ingress_text(payload, "run_id", 128)?;
    let snapshot = authorities.lock().map_err(|_| "beichen.state_unavailable")?
        .get(&reference).filter(|value| value.expires_at > Instant::now()).cloned()
        .ok_or("beichen.connector_ingress_authority_unavailable")?;
    let basis = snapshot.trusted_context.native_server_basis.as_ref().ok_or(invalid)?;
    let (capture, issued_event, issued_hash) = match basis {
        NativeServerIdentityBasis::Issued { capture, event_id, event_sha256 }
        | NativeServerIdentityBasis::Bound { capture, event_id, event_sha256, .. } => (capture, event_id, event_sha256),
        NativeServerIdentityBasis::Captured(_) => return Err(invalid),
    };
    let event = payload.get("native_server_event").ok_or(invalid)?;
    if capture.creator.formal_person_account_id() != person_id || issued_event != &event_id
        || event.get("event_id").and_then(Value::as_str) != Some(event_id.as_str())
        || native_server_media_event_sha256(&capture.message, event, capture.native_content.as_ref())? != *issued_hash
        || snapshot.run_id.as_ref().is_some_and(|current| current != &run_id) { return Err(invalid); }
    (capture.read_current)()?;
    (capture.commit_current)(&mut || {
        let mut retained = authorities.lock().map_err(|_| "beichen.state_unavailable")?;
        let current = retained.get_mut(&reference).filter(|value| value.expires_at > Instant::now())
            .ok_or("beichen.connector_ingress_authority_unavailable")?;
        if current.expires_at != snapshot.expires_at || current.event_id != event_id
            || current.run_id != snapshot.run_id || current.trusted_context.native_server_basis.as_ref() != Some(basis) {
            return Err(invalid);
        }
        current.run_id = Some(run_id.clone());
        current.trusted_context.native_server_basis = Some(NativeServerIdentityBasis::Bound {
            capture: capture.clone(), event_id: event_id.clone(), event_sha256: issued_hash.clone(), run_id: run_id.clone(),
        });
        Ok(())
    })?;
    Ok(json!({"bound":true}))
}

fn connector_ingress_text(
    payload: &serde_json::Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<String, &'static str> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| {
            !value.is_empty() && value.len() <= max_len && !value.chars().any(char::is_control)
        })
        .map(str::to_owned)
        .ok_or("beichen.connector_ingress_authority_invalid")
}

fn require_native_repair_tool_context(visibility: &YichenToolVisibilityContext, trusted: Option<&TrustedCognitionContext>) -> Result<(), &'static str> {
    let trusted = trusted.ok_or("xingshi.repair.local_scope_required")?;
    if visibility.workspace_scope != YichenToolWorkspaceScope::Personal
        || trusted.source_adapter != "native.interaction.main"
        || trusted.source_instance_id != "native-default"
        || !valid_native_principal_id(&trusted.actor_external_id)
        || trusted.session_id.is_empty() {
        return Err("xingshi.repair.local_scope_required");
    }
    Ok(())
}

fn dispatch_meme_snapshot_request(gateway: &Mutex<DesktopToolGateway>, person: &str,
    request: &yichen_contracts::SidecarHostRequest, existing_only: bool) -> Result<Value, &'static str> {
    let app = gateway.lock().map_err(|_| "beichen.state_unavailable")?.meme_snapshot_app.clone()
        .ok_or("beichen.memes.snapshot_unavailable")?;
    let app = app.lock().map_err(|_| "beichen.memes.snapshot_unavailable")?.clone()
        .ok_or("beichen.memes.snapshot_unavailable")?;
    crate::interconnect_runtime::conversation_media_native::freeze_meme_snapshot_from_sidecar(
        &app, person, &request.parent_request_id, &request.payload, existing_only)
}

fn dispatch_generated_chart_request(gateway: &Mutex<DesktopToolGateway>, person: &str,
    request: &yichen_contracts::SidecarHostRequest, existing_only: bool) -> Result<Value, &'static str> {
    let app = gateway.lock().map_err(|_| "beichen.state_unavailable")?.meme_snapshot_app.clone()
        .ok_or("beichen.data_chart.generated_unavailable")?;
    let app = app.lock().map_err(|_| "beichen.data_chart.generated_unavailable")?.clone()
        .ok_or("beichen.data_chart.generated_unavailable")?;
    crate::interconnect_runtime::conversation_media_native::freeze_generated_chart_from_sidecar(
        &app, person, &request.parent_request_id, &request.payload, existing_only)
}

#[allow(clippy::too_many_arguments)]
fn dispatch_host_gateway(
    gateway: &Mutex<DesktopToolGateway>,
    cognition_reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    cognition_chain_diagnostics: &CognitionChainDiagnostics,
    formal_gateway: &Mutex<Option<Arc<dyn XingshiFormalHostGateway>>>,
    desktop_outbound_sink: &Mutex<Option<DesktopOutboundSink>>,
    visibility: &YichenToolVisibilityContext,
    trusted_cognition_context: Option<&TrustedCognitionContext>,
    trusted_desktop_outbound_context: Option<&TrustedCognitionContext>,
    registry_prompt: &dyn Fn() -> Option<CapabilityRegistryPromptProjection>,
    trace_id: &str,
    workbench_delivery_store_path: &Path,
    request: &yichen_contracts::SidecarHostRequest,
) -> Result<serde_json::Value, &'static str> {
    let started = Instant::now();
    let result = dispatch_host_gateway_inner(
        gateway,
        cognition_reader,
        cognition_chain_diagnostics,
        formal_gateway,
        desktop_outbound_sink,
        visibility,
        trusted_cognition_context,
        trusted_desktop_outbound_context,
        registry_prompt,
        trace_id,
        workbench_delivery_store_path,
        request,
    );
    if let Some(log) = crate::diagnostics::support_log::process_log() {
        log.record_host_gateway(
            &request.operation,
            &request.gateway_request_id,
            trace_id,
            started.elapsed(),
            &result,
        );
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn dispatch_host_gateway_inner(
    gateway: &Mutex<DesktopToolGateway>,
    cognition_reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    cognition_chain_diagnostics: &CognitionChainDiagnostics,
    formal_gateway: &Mutex<Option<Arc<dyn XingshiFormalHostGateway>>>,
    desktop_outbound_sink: &Mutex<Option<DesktopOutboundSink>>,
    visibility: &YichenToolVisibilityContext,
    trusted_cognition_context: Option<&TrustedCognitionContext>,
    trusted_desktop_outbound_context: Option<&TrustedCognitionContext>,
    registry_prompt: &dyn Fn() -> Option<CapabilityRegistryPromptProjection>,
    trace_id: &str,
    workbench_delivery_store_path: &Path,
    request: &yichen_contracts::SidecarHostRequest,
) -> Result<serde_json::Value, &'static str> {
    require_native_server_read_only_boundary(trusted_cognition_context, &request.operation)?;
    match request.operation.as_str() {
        "beichen.memes.snapshot.freeze" | "beichen.memes.snapshot.query" => dispatch_meme_snapshot_request(gateway,
            &visibility.actor_id, request, request.operation == "beichen.memes.snapshot.query"),
        "beichen.data_chart.generated.freeze" | "beichen.data_chart.generated.query" => dispatch_generated_chart_request(gateway,
            &visibility.actor_id, request, request.operation == "beichen.data_chart.generated.query"),
        "xingshi.backup.reference" => {
            require_native_repair_tool_context(visibility,trusted_cognition_context)?;
            formal_gateway.lock().map_err(|_| "xingshi.backup.gateway_unavailable")?
                .clone().ok_or("xingshi.backup.gateway_unavailable")?.backup_reference(&visibility.actor_id,&visibility.workspace_id,request.payload.clone())
        },
        "xingshi.repair.owner" => {
            require_native_repair_tool_context(visibility,trusted_cognition_context)?;
            formal_gateway.lock().map_err(|_| "xingshi.repair.gateway_unavailable")?
                .clone().ok_or("xingshi.repair.gateway_unavailable")?.repair_owner(&visibility.actor_id,&visibility.workspace_id,request.payload.clone())
        },
        DESKTOP_OUTBOUND_PUBLISH_OPERATION => publish_desktop_outbound(
            desktop_outbound_sink,
            visibility,
            trusted_desktop_outbound_context,
            trace_id,
            &request.payload,
        ),
        DESKTOP_RESPONSE_PUBLISH_OPERATION => publish_desktop_response(
            desktop_outbound_sink,
            visibility,
            trusted_cognition_context,
            trace_id,
            &request.payload,
        ),
        "yichen.workbench.task_bind" => {
            let trusted =
                trusted_cognition_context.ok_or("beichen.workbench.context_unavailable")?;
            let binding: crate::beichen_workbench_delivery::BindingRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "beichen.workbench.binding_invalid")?;
            let path = workbench_delivery_store_path.with_file_name("workbench_deliveries.sqlite3");
            let mut store = crate::beichen_workbench_delivery::DeliveryStore::open(&path)?;
            store
                .bind(
                    &visibility.actor_id,
                    &visibility.workspace_id,
                    binding,
                    json!({
                        "source_adapter": trusted.source_adapter,
                        "source_instance_id": trusted.source_instance_id,
                        "actor_external_id": trusted.actor_external_id,
                        "session_id": trusted.session_id,
                    }),
                )
                .map(|binding| binding.receipt())
        }
        CAPABILITY_REGISTRY_PROMPT_OPERATION => {
            let projection = registry_prompt().ok_or("yichen.capability_registry_unavailable")?;
            let snapshot = projection.scoped(&visibility.actor_id, &visibility.workspace_id)?;
            serde_json::to_value(snapshot).map_err(|_| "yichen.capability_registry_unavailable")
        }
        XINGSHI_IDENTITY_RESOLVE_OPERATION => {
            let payload: XingshiIdentityResolveGatewayRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "xingshi.identity.invalid_request")?;
            let trusted =
                trusted_cognition_context.ok_or("xingshi.identity.context_scope_unavailable")?;
            if payload.channel_account_id != trusted.actor_external_id {
                return Err("xingshi.identity.context_scope_mismatch");
            }
            // Framework accounts are scoped to their authenticated source workspace;
            // the same member text at another endpoint is a different identity.
            if trusted.source_adapter == "yichen_framework"
                && (payload.ingress_domain != "external_channel"
                    || payload.stable_endpoint
                        != format!("yichen_framework:{}", trusted.source_instance_id))
            {
                return Err("xingshi.identity.context_scope_mismatch");
            }
            let is_qq_scope = payload.ingress_domain == "external_channel"
                && (payload.stable_endpoint == "qq"
                    || payload.stable_endpoint.starts_with("qq:")
                    || payload.stable_endpoint.starts_with("onebot:"));
            if (is_qq_scope && trusted.source_adapter != "napcat.qq.main")
                || (trusted.source_adapter == "napcat.qq.main"
                    && (payload.ingress_domain != "external_channel"
                        || !payload.stable_endpoint.starts_with("qq:")
                        || trusted.cognition_channel_path.as_ref().is_some_and(|path|
                            payload.stable_endpoint != path.stable_endpoint)))
            {
                return Err("xingshi.identity.context_scope_mismatch");
            }
            let lookup = TrustedIdentityLookup {
                ingress_domain: payload.ingress_domain,
                stable_endpoint: payload.stable_endpoint,
                channel_account_id: payload.channel_account_id,
                native_server_basis: trusted.native_server_basis.clone(),
                native_pdi_basis:trusted.native_pdi_basis.as_ref().filter(|basis|basis.same_person().is_some()).cloned(),
            };
            if lookup.native_pdi_basis.is_some() {
                *trusted.identity_lookup.lock().map_err(|_|"xingshi.identity.unavailable")?=None;
                let (_,governance,workspace_id,_operation)=governance_reader_binding(cognition_reader,&visibility.actor_id,Some(&visibility.workspace_id))?;
                let current=read_verified_native_pdi_person(trusted,&lookup,&governance,&workspace_id)?;
                let profile=current.profile;
                *trusted.identity_lookup.lock().map_err(|_|"xingshi.identity.unavailable")?=Some(lookup);
                return Ok(json!({"status":"resolved","resolution_basis":"verified_native_pdi_person_v1","record_id":profile.record_id,
                    "person_id":profile.person_id,"permission_group_id":profile.permission_group_id,"revision":profile.revision,"person_profile":profile}));
            }
            if lookup.native_server_basis.is_some() {
                *trusted.identity_lookup.lock().map_err(|_| "xingshi.identity.unavailable")? = None;
                let (_, governance, workspace_id, _operation) = governance_reader_binding(
                    cognition_reader, &visibility.actor_id, Some(&visibility.workspace_id))?;
                let current = read_verified_native_server_person(trusted, &lookup, &governance, &workspace_id)?;
                let profile = current.profile;
                *trusted.identity_lookup.lock().map_err(|_| "xingshi.identity.unavailable")? = Some(lookup);
                return Ok(json!({"status":"resolved","resolution_basis":"verified_native_server_person_v1",
                    "record_id":profile.record_id,"person_id":profile.person_id,
                    "permission_group_id":profile.permission_group_id,"revision":profile.revision,"person_profile":profile}));
            }
            let Some((reader, database_workspace_id, _operation)) =
                xingshi_identity_reader_binding(
                    cognition_reader,
                    &visibility.actor_id,
                    &visibility.workspace_id,
                    "xingshi.identity.unavailable",
                    "xingshi.identity.context_scope_mismatch",
                )?
            else {
                return Ok(json!({"status": "unavailable"}));
            };
            let resolution = match reader.lookup_runtime_identity(&RuntimeIdentityResolveRequest {
                workspace_id: database_workspace_id,
                ingress_domain: lookup.ingress_domain.clone(),
                stable_endpoint: lookup.stable_endpoint.clone(),
                channel_account_id: lookup.channel_account_id.clone(),
            }) {
                Ok(resolution) => resolution,
                Err(error) if error.kind() == XingshiFormalErrorKind::InvalidRequest => {
                    return Err("xingshi.identity.invalid_request");
                }
                Err(_) => {
                    // Identity enrichment is optional and fail-closed.  A stale
                    // reader may briefly outlive formal-store quarantine; in
                    // that window the conversation must continue as unavailable
                    // instead of failing before the recovery cache can observe
                    // the normalized message.
                    *trusted
                        .identity_lookup
                        .lock()
                        .map_err(|_| "xingshi.identity.unavailable")? = None;
                    return Ok(json!({"status": "unavailable"}));
                }
            };
            *trusted
                .identity_lookup
                .lock()
                .map_err(|_| "xingshi.identity.unavailable")? =
                matches!(&resolution, RuntimeIdentityLookup::Resolved(_)).then_some(lookup);
            serde_json::to_value(match resolution {
                RuntimeIdentityLookup::Resolved(value) => serde_json::json!({
                    "status": "resolved",
                    "account_key": value.account_key,
                    "record_id": value.record_id,
                    "person_id": value.person_id,
                    "permission_group_id": value.permission_group_id,
                    "revision": value.revision,
                    "person_profile": value.person_profile,
                }),
                RuntimeIdentityLookup::Unresolved => serde_json::json!({
                    "status": "unresolved",
                }),
                RuntimeIdentityLookup::Conflict { candidate_person_ids, revision } => serde_json::json!({
                    "status": "conflict",
                    "candidate_person_ids": candidate_person_ids,
                    "revision": revision,
                }),
            })
            .map_err(|_| "xingshi.identity.unavailable")
        }
        BEICHEN_GOVERNANCE_PROJECT_OPERATION => {
            let payload: GovernanceProjectGatewayRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "beichen.governance.invalid_request")?;
            let trusted =
                trusted_cognition_context.ok_or("beichen.governance.context_scope_unavailable")?;
            let lookup = trusted_identity_lookup(trusted)?;
            let (reader, governance, database_workspace_id, _operation) =
                governance_reader_binding(
                    cognition_reader,
                    &visibility.actor_id,
                    Some(&visibility.workspace_id),
                )?;
            if lookup.native_server_basis.is_some() || lookup.native_pdi_basis.is_some() {
                let current = read_verified_native_source_person(trusted, &lookup, &governance, &database_workspace_id)?;
                if current.profile.person_id != payload.canonical_subject_id
                    || current.profile.permission_group_id != payload.permission_group_id {
                    return Err("beichen.governance.context_scope_mismatch");
                }
                return Ok(json!({"status":"resolved","group_id":current.group.group_id,
                    "group_name":current.group.group_name,"soft_prompt_description":current.group.soft_prompt_description,
                    "administrative_identity":true,"governance_revision":current.group.governance_revision}));
            }
            let current = reader
                .resolve_runtime_identity(&RuntimeIdentityResolveRequest {
                    workspace_id: database_workspace_id,
                    ingress_domain: lookup.ingress_domain,
                    stable_endpoint: lookup.stable_endpoint,
                    channel_account_id: lookup.channel_account_id,
                })
                .map_err(map_governance_storage_error)?;
            let Some(current) = current else {
                return Ok(json!({"status": "unresolved"}));
            };
            if current.person_id != payload.canonical_subject_id
                || current.permission_group_id != payload.permission_group_id
            {
                return Err("beichen.governance.context_scope_mismatch");
            }
            let projection = governance
                .project_group(&current.permission_group_id)
                .map_err(map_governance_storage_error)?;
            let administrative_identity = governance
                .get_external_core_admin(&current.person_id)
                .map_err(map_governance_storage_error)?
                .is_some_and(|record| record.status == ExternalCoreAdminStatus::Active);
            Ok(match projection {
                Some(projection) => json!({
                    "status": "resolved",
                    "group_id": projection.group_id,
                    "group_name": projection.group_name,
                    "soft_prompt_description": projection.soft_prompt_description,
                    "administrative_identity": administrative_identity,
                    "governance_revision": projection.governance_revision,
                }),
                None => json!({"status": "unresolved"}),
            })
        }
        "beichen.governance.tool_approval_authority" => {
            if request.payload != json!({}) {
                return Err("beichen.governance.invalid_request");
            }
            native_tool_approval_authority(cognition_reader, &visibility.actor_id, &visibility.workspace_id,
                trusted_cognition_context)
        }
        "beichen.governance.tool_approval_settings" => {
            if request.payload != json!({}) {
                return Err("beichen.governance.invalid_request");
            }
            if let Some(basis) = trusted_cognition_context.and_then(|trusted| trusted.native_server_basis.as_ref()) {
                basis.check_bound_current()?;
                return Ok(json!({"enabled":false}));
            }
            if let Some(basis)=trusted_cognition_context.and_then(|trusted|trusted.native_pdi_basis.as_ref()).filter(|basis|
                basis.same_person().is_some() || basis.capture.workbench_feedback.is_some()) {
                basis.check_bound_current()?;
                return Ok(json!({"enabled":false}));
            }
            let (_, governance, _, _operation) = governance_reader_binding(
                cognition_reader,
                &visibility.actor_id,
                Some(&visibility.workspace_id),
            )?;
            Ok(
                json!({"enabled": governance.tool_auto_approve().map_err(map_governance_storage_error)?}),
            )
        }
        BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION => {
            let payload: GovernanceAuthorizeCurrentGatewayRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "beichen.governance.invalid_request")?;
            let permission = payload
                .permission
                .parse::<HardPermission>()
                .map_err(|_| "beichen.governance.invalid_permission")?;
            let (reader, governance, database_workspace_id, _operation) =
                governance_reader_binding(
                    cognition_reader,
                    &visibility.actor_id,
                    Some(&visibility.workspace_id),
                )?;
            if let Some(trusted) = trusted_cognition_context.filter(|trusted| trusted.native_server_basis.is_some()
                || trusted.native_pdi_basis.as_ref().is_some_and(|basis|basis.same_person().is_some())) {
                let lookup = trusted_identity_lookup(trusted)?;
                let current = read_verified_native_source_person(trusted, &lookup, &governance, &database_workspace_id)?;
                if current.profile.person_id != payload.person_id { return Err("beichen.governance.context_scope_mismatch"); }
                // Same-person recognition does not supply source-scoped effect authority.
                return Ok(json!({"allowed":false,"resolution_basis":if lookup.native_pdi_basis.is_some() {"verified_native_pdi_person_v1"} else {"verified_native_server_person_v1"},
                    "person_id":current.profile.person_id,"permission":permission.as_contract_str(),
                    "permission_group_id":current.group.group_id,"group_revision":current.group.group_revision,
                    "governance_revision":current.group.governance_revision}));
            }
            let current_person_id = resolve_current_governance_person_id(
                trusted_cognition_context,
                &database_workspace_id,
                |lookup| {
                    reader
                        .resolve_runtime_identity(lookup)
                        .map(|current| current.map(|identity| identity.person_id))
                        .map_err(map_governance_storage_error)
                },
            )?;
            if current_person_id != payload.person_id {
                return Err("beichen.governance.context_scope_mismatch");
            }
            let decision = governance
                .authorize_person_effect(&database_workspace_id, &payload.person_id, permission)
                .map_err(map_governance_storage_error)?;
            Ok(json!({
                "allowed": decision.allowed && !trusted_cognition_context.is_some_and(|trusted|
                    trusted.native_pdi_basis.as_ref().is_some_and(|basis|basis.capture.workbench_feedback.is_some())),
                "person_id": payload.person_id,
                "permission": permission.as_contract_str(),
                "permission_group_id": decision.group_id,
                "group_revision": decision.group_revision,
                "governance_revision": decision.governance_revision,
            }))
        }
        BEICHEN_GOVERNANCE_PROPOSAL_DESIGN_OPERATION => {
            let payload: GovernanceProposalDesignGatewayRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "beichen.governance.invalid_request")?;
            let kind = payload
                .kind
                .parse::<GovernanceProposalKind>()
                .map_err(|_| "beichen.governance.invalid_request")?;
            let (_reader, governance, _database_workspace_id, _operation) =
                governance_reader_binding(
                    cognition_reader,
                    &visibility.actor_id,
                    Some(&visibility.workspace_id),
                )?;
            if beichen_proposal_design_requires_core(kind) {
                let decision = governance
                    .authorize_beichen_effect(HardPermission::GroupPolicyManage)
                    .map_err(map_governance_storage_error)?;
                if !decision.allowed {
                    return Err("beichen.governance.forbidden");
                }
            }
            let proposal = governance
                .create_governance_proposal(&CreateGovernanceProposalRequest {
                    kind,
                    reason: payload.reason,
                    candidate_ref: payload.candidate_ref,
                    candidate_sha256: payload.candidate_sha256,
                    candidate_byte_length: payload.candidate_byte_length,
                    base_revision: payload.base_revision,
                    target_person_id: payload.target_person_id,
                    target_identity_person_id: payload.target_identity_person_id,
                    desired_beichen_core_enabled: payload.desired_beichen_core_enabled,
                    removal_destination_group_id: payload.removal_destination_group_id,
                    requested_by_person_id: None,
                })
                .map_err(map_governance_storage_error)?;
            serde_json::to_value(proposal).map_err(|_| "beichen.governance.unavailable")
        }
        BEICHEN_GOVERNANCE_PROPOSAL_VIEW_OPERATION => {
            let payload: GovernanceProposalViewGatewayRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "beichen.governance.invalid_request")?;
            let (_reader, governance, _database_workspace_id, _operation) =
                governance_reader_binding(
                    cognition_reader,
                    &visibility.actor_id,
                    Some(&visibility.workspace_id),
                )?;
            if let Some(proposal_id) = payload.proposal_id {
                let proposal = governance
                    .governance_proposal(&proposal_id)
                    .map_err(map_governance_storage_error)?;
                serde_json::to_value(json!({"proposal": proposal}))
                    .map_err(|_| "beichen.governance.unavailable")
            } else {
                let proposals = governance
                    .list_governance_proposals(payload.limit.unwrap_or(50))
                    .map_err(map_governance_storage_error)?;
                serde_json::to_value(json!({"proposals": proposals}))
                    .map_err(|_| "beichen.governance.unavailable")
            }
        }
        BEICHEN_GOVERNANCE_PROPOSAL_VOTE_OPERATION => {
            let payload: GovernanceProposalVoteGatewayRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "beichen.governance.invalid_request")?;
            let decision = match payload.decision.as_str() {
                "yes" => GovernanceVoteDecision::Yes,
                "no" => GovernanceVoteDecision::No,
                _ => return Err("beichen.governance.invalid_request"),
            };
            let (_reader, governance, _database_workspace_id, _operation) =
                governance_reader_binding(
                    cognition_reader,
                    &visibility.actor_id,
                    Some(&visibility.workspace_id),
                )?;
            let outcome = governance
                .cast_beichen_vote(&payload.proposal_id, decision)
                .map_err(map_governance_storage_error)?;
            let mut proposal = outcome.proposal;
            if proposal.state == GovernanceProposalState::Approved {
                proposal = governance
                    .apply_approved_governance_change(&proposal.proposal_id)
                    .map_err(map_governance_storage_error)?;
            }
            serde_json::to_value(json!({
                "proposal": proposal,
                "apply_command": outcome.apply_command,
            }))
            .map_err(|_| "beichen.governance.unavailable")
        }
        BEICHEN_GOVERNANCE_CONTENT_APPLY_RECEIPT_OPERATION => {
            let payload: GovernanceContentApplyReceiptGatewayRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "beichen.governance.invalid_request")?;
            let (_reader, governance, _database_workspace_id, _operation) =
                governance_reader_binding(
                    cognition_reader,
                    &visibility.actor_id,
                    Some(&visibility.workspace_id),
                )?;
            let proposal = governance
                .record_content_apply_receipt(&RecordGovernanceApplyReceiptRequest {
                    proposal_id: payload.proposal_id,
                    candidate_sha256: payload.candidate_sha256,
                    governance_revision: payload.governance_revision,
                    applied: payload.applied,
                    owner_receipt_sha256: payload.owner_receipt_sha256,
                    failure_code: payload
                        .failure_code
                        .as_deref()
                        .map(crate::governance_commands::safe_content_apply_failure),
                })
                .map_err(map_governance_storage_error)?;
            serde_json::to_value(json!({"proposal": proposal}))
                .map_err(|_| "beichen.governance.unavailable")
        }
        XINGSHI_COGNITION_CONTEXT_OPERATION => {
            let observation_scope_at = |observed_at_unix_ms| ObservationScope {
                owner_person_id: &visibility.actor_id,
                personal_workspace_id: &visibility.workspace_id,
                request_id: &request.parent_request_id,
                observed_at_unix_ms,
            };
            let observation_scope = ipc::unix_time_ms().ok().map(&observation_scope_at);
            if let Some(observation_scope) = observation_scope {
                cognition_chain_diagnostics.record_context_started(
                    observation_scope,
                    trace_id,
                    &request.gateway_request_id,
                );
            } else {
                cognition_chain_diagnostics.record_observation_gap();
            }
            let outcome = (|| {
                let payload: XingshiCognitionContextRequest =
                    serde_json::from_value(request.payload.clone())
                        .map_err(|_| "xingshi.cognition.invalid_request")?;
                let trusted_cognition_query_context =
                    trusted_cognition_context.map(canonical_cognition_query_context);
                match validate_trusted_cognition_context(
                    &payload,
                    trusted_cognition_query_context.as_ref(),
                ) {
                    Ok(()) => {
                        if let Some(observation_scope) = observation_scope {
                            cognition_chain_diagnostics
                                .record_context_binding(observation_scope, true);
                        }
                    }
                    Err(error) => {
                        if error == "xingshi.cognition.context_scope_mismatch" {
                            if let Some(observation_scope) = observation_scope {
                                cognition_chain_diagnostics
                                    .record_context_binding(observation_scope, false);
                            }
                        }
                        return Err(error);
                    }
                }
                if payload.query_text.trim().is_empty()
                    || payload.query_text.len() > 4_096
                    || !(1..=4).contains(&payload.fast_map_limit)
                    || payload.relationship_limit > 64
                    || !(1_024..=40_960).contains(&payload.max_output_bytes)
                {
                    return Err("xingshi.cognition.invalid_request");
                }
                let (reader, database_workspace_id, _operation) = match xingshi_reader_binding(
                    cognition_reader,
                    &visibility.actor_id,
                    &visibility.workspace_id,
                    "xingshi.cognition.unavailable",
                    "xingshi.cognition.context_scope_mismatch",
                ) {
                    Ok(binding) => binding,
                    Err(error) => {
                        if error == "xingshi.cognition.context_scope_mismatch" {
                            if let Some(observation_scope) = observation_scope {
                                cognition_chain_diagnostics
                                    .record_context_binding(observation_scope, false);
                            }
                        }
                        return Err(error);
                    }
                };
                let projection = reader
                    .read_runtime_projection(&RuntimeReadRequest {
                        workspace_id: database_workspace_id,
                        query_text: payload.query_text,
                        actor_id: payload.actor_external_id,
                        source_id: payload.source_adapter,
                        source_instance_id: payload.source_instance_id,
                        fast_map_limit: payload.fast_map_limit,
                        relationship_limit: payload.relationship_limit,
                        max_output_bytes: payload.max_output_bytes,
                    })
                    .map_err(|_| "xingshi.cognition.unavailable")?;
                Ok::<XingshiCognitionContextResult, &'static str>(
                    XingshiCognitionContextResult::from(projection),
                )
            })();
            match outcome {
                Ok(result) => {
                    let result_count = result
                        .fast_map_hits
                        .len()
                        .saturating_add(result.relationship_hits.len());
                    let serialized = match serde_json::to_value(&result) {
                        Ok(value) => value,
                        Err(_) => {
                            match ipc::unix_time_ms() {
                                Ok(observed_at_unix_ms) => cognition_chain_diagnostics
                                    .record_context_failed(
                                        observation_scope_at(observed_at_unix_ms),
                                        "xingshi.cognition.unavailable",
                                        observed_at_unix_ms,
                                    ),
                                Err(_) => {
                                    cognition_chain_diagnostics.record_observation_gap();
                                }
                            }
                            return Err("xingshi.cognition.unavailable");
                        }
                    };
                    match ipc::unix_time_ms() {
                        Ok(observed_at_unix_ms) => cognition_chain_diagnostics
                            .record_context_succeeded(
                                observation_scope_at(observed_at_unix_ms),
                                u32::try_from(result_count).unwrap_or(u32::MAX),
                                result.truncated,
                                result.output_bytes,
                                observed_at_unix_ms,
                            ),
                        Err(_) => cognition_chain_diagnostics.record_observation_gap(),
                    }
                    Ok(serialized)
                }
                Err(error) => {
                    match ipc::unix_time_ms() {
                        Ok(observed_at_unix_ms) => cognition_chain_diagnostics
                            .record_context_failed(
                                observation_scope_at(observed_at_unix_ms),
                                error,
                                observed_at_unix_ms,
                            ),
                        Err(_) => cognition_chain_diagnostics.record_observation_gap(),
                    }
                    Err(error)
                }
            }
        }
        XINGSHI_COGNITION_GET_OPERATION => {
            let payload: XingshiCognitionGetGatewayRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "xingshi.cognition.invalid_request")?;
            if !valid_xingshi_gateway_identifier(&payload.cognition_id) {
                return Err("xingshi.cognition.invalid_request");
            }
            let modified_at_unix_ms = parse_xingshi_content_time(&payload.modified_at)
                .map_err(|_| "xingshi.cognition.invalid_request")?;
            let (reader, database_workspace_id, _operation) = xingshi_reader_binding(
                cognition_reader,
                &visibility.actor_id,
                &visibility.workspace_id,
                "xingshi.cognition.unavailable",
                "xingshi.cognition.context_scope_mismatch",
            )?;
            let revision = reader
                .resolve_business_record_revision_at_modified_time(
                    &database_workspace_id,
                    "cognition_records",
                    &payload.cognition_id,
                    modified_at_unix_ms,
                )
                .map_err(map_xingshi_business_get_error)?;
            let mut result = reader
                .get_cognition_chunk(&RuntimeCognitionChunkRequest {
                    workspace_id: database_workspace_id,
                    cognition_id: payload.cognition_id,
                    revision,
                    byte_offset: payload.byte_offset,
                    max_output_bytes: payload.max_output_bytes,
                })
                .map_err(|error| match error.kind() {
                    XingshiFormalErrorKind::InvalidRequest => "xingshi.cognition.invalid_request",
                    XingshiFormalErrorKind::NotFound => "xingshi.cognition.not_found",
                    _ => "xingshi.cognition.unavailable",
                })?;
            expose_xingshi_chunk_modified_at(&mut result, &payload.modified_at)?;
            Ok(result)
        }
        XINGSHI_BUSINESS_QUERY_OPERATION => {
            let mut query_payload = request.payload.clone();
            let query_fields = query_payload
                .as_object_mut()
                .ok_or("xingshi.business.invalid_request")?;
            let cursor = query_fields
                .remove("cursor")
                .filter(|value| !value.is_null())
                .map(serde_json::from_value::<String>)
                .transpose()
                .map_err(|_| "xingshi.business.invalid_request")?;
            let source_path = query_fields
                .remove("source_path")
                .map(serde_json::from_value::<FormalMemoryRecallSourcePath>)
                .transpose()
                .map_err(|_| "xingshi.business.invalid_request")?;
            let payload: XingshiBusinessQueryRequest = serde_json::from_value(query_payload)
                .map_err(|_| "xingshi.business.invalid_request")?;
            let (reader, database_workspace_id, _operation) = xingshi_reader_binding(
                cognition_reader,
                &visibility.actor_id,
                &visibility.workspace_id,
                "xingshi.business.unavailable",
                "xingshi.business.context_scope_mismatch",
            )?;
            let result = reader
                .query_business_for_model_with_source_path(
                    &RuntimeBusinessQueryRequest {
                        workspace_id: database_workspace_id,
                        dataset: payload.dataset,
                        query_text: payload.query_text,
                        organization_id: payload.organization_id,
                        activity_scope: payload.activity_scope,
                        limit: payload.limit,
                        offset: payload.offset,
                        max_output_bytes: payload.max_output_bytes,
                    },
                    cursor.as_deref(),
                    source_path.as_ref(),
                )
                .map_err(map_xingshi_business_query_error)?;
            Ok(result)
        }
        XINGSHI_BUSINESS_GET_OPERATION => {
            let payload: XingshiBusinessGetGatewayRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "xingshi.business.invalid_request")?;
            let modified_at_unix_ms = parse_xingshi_content_time(&payload.modified_at)
                .map_err(|_| "xingshi.business.invalid_request")?;
            let (reader, database_workspace_id, _operation) = xingshi_reader_binding(
                cognition_reader,
                &visibility.actor_id,
                &visibility.workspace_id,
                "xingshi.business.unavailable",
                "xingshi.business.context_scope_mismatch",
            )?;
            let revision = reader
                .resolve_business_record_revision_at_modified_time(
                    &database_workspace_id,
                    &payload.dataset,
                    &payload.record_id,
                    modified_at_unix_ms,
                )
                .map_err(map_xingshi_business_get_error)?;
            let mut result = reader
                .get_business_chunk_for_model(&RuntimeBusinessGetRequest {
                    workspace_id: database_workspace_id,
                    dataset: payload.dataset,
                    record_id: payload.record_id,
                    revision,
                    byte_offset: payload.byte_offset,
                    max_output_bytes: payload.max_output_bytes,
                })
                .map_err(map_xingshi_business_get_error)?;
            expose_xingshi_chunk_modified_at(&mut result, &payload.modified_at)?;
            Ok(result)
        }
        XINGSHI_KNOWLEDGE_LIST_OPERATION | XINGSHI_KNOWLEDGE_READ_OPERATION => {
            let (store, database_workspace_id, _operation) = xingshi_reader_binding(
                cognition_reader,
                &visibility.actor_id,
                &visibility.workspace_id,
                "xingshi.knowledge.unavailable",
                "xingshi.knowledge.forbidden",
            )?;
            if request.operation == XINGSHI_KNOWLEDGE_LIST_OPERATION {
                let payload = serde_json::from_value(request.payload.clone())
                    .map_err(|_| "xingshi.knowledge.invalid_request")?;
                let page = store.list_knowledge(&database_workspace_id, &payload, false)
                    .map_err(|error| error.diagnostic_code())?;
                serde_json::to_value(page).map_err(|_| "xingshi.knowledge.unavailable")
            } else {
                let payload = serde_json::from_value(request.payload.clone())
                    .map_err(|_| "xingshi.knowledge.invalid_request")?;
                let record = store.read_knowledge(&database_workspace_id, &payload)
                    .map_err(|error| error.diagnostic_code())?;
                serde_json::to_value(record).map_err(|_| "xingshi.knowledge.unavailable")
            }
        }
        XINGSHI_KNOWLEDGE_WRITE_OPERATION | XINGSHI_KNOWLEDGE_INTERNALIZE_OPERATION => {
            let (store, governance, database_workspace_id, _operation) = governance_reader_binding(
                cognition_reader, &visibility.actor_id, Some(&visibility.workspace_id),
            )?;
            let current_person_id = resolve_current_governance_person_id(
                trusted_cognition_context,
                &database_workspace_id,
                |lookup| {
                    store.resolve_runtime_identity(lookup)
                        .map(|current| current.map(|identity| identity.person_id))
                        .map_err(map_governance_storage_error)
                },
            )?;
            let decision = governance.authorize_person_effect(
                &database_workspace_id, &current_person_id, HardPermission::WorkspaceWrite,
            ).map_err(map_governance_storage_error)?;
            if !decision.allowed {
                return Err("xingshi.knowledge.forbidden");
            }
            let now = ipc::unix_time_ms().map_err(|_| "xingshi.knowledge.unavailable")?;
            let mutation_id = &request.gateway_request_id;
            let result = if request.operation == XINGSHI_KNOWLEDGE_WRITE_OPERATION {
                store.write_knowledge(
                    &database_workspace_id, mutation_id, now,
                    serde_json::from_value(request.payload.clone()).map_err(|_| "xingshi.knowledge.invalid_request")?,
                )
            } else {
                store.internalize_knowledge(
                    &database_workspace_id, mutation_id, now,
                    serde_json::from_value(request.payload.clone()).map_err(|_| "xingshi.knowledge.invalid_request")?,
                )
            }.map_err(|error| error.diagnostic_code())?;
            serde_json::to_value(result).map_err(|_| "xingshi.knowledge.unavailable")
        }
        XINGSHI_BUSINESS_MUTATE_OPERATION => {
            let payload: XingshiBusinessMutationGatewayRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "xingshi.business.invalid_request")?;
            let expected_modified_at_unix_ms = payload
                .expected_modified_at
                .as_deref()
                .map(parse_xingshi_content_time)
                .transpose()
                .map_err(|_| "xingshi.business.invalid_request")?;
            let payload = BusinessMutationRequest {
                dataset: payload.dataset,
                action: payload.action,
                record_id: payload.record_id,
                person_id: payload.person_id,
                expected_revision: None,
                expected_modified_at_unix_ms,
                payload: payload.payload,
                reason: payload.reason,
                source_refs: payload.source_refs,
            };
            let (store, governance, database_workspace_id, _operation) = governance_reader_binding(
                cognition_reader,
                &visibility.actor_id,
                Some(&visibility.workspace_id),
            )?;
            let current_person_id = resolve_current_governance_person_id(
                trusted_cognition_context,
                &database_workspace_id,
                |lookup| {
                    store
                        .resolve_runtime_identity(lookup)
                        .map(|current| current.map(|identity| identity.person_id))
                        .map_err(map_governance_storage_error)
                },
            )?;
            let decision = governance
                .authorize_person_effect(
                    &database_workspace_id,
                    &current_person_id,
                    HardPermission::WorkspaceWrite,
                )
                .map_err(map_governance_storage_error)?;
            if !decision.allowed {
                // Keep this error exclusively for the actor's hard-permission
                // denial. Domain action refusals have their own safe codes.
                return Err("xingshi.business.forbidden");
            }
            let receipt = store
                .mutate_business(
                    &database_workspace_id,
                    &request.gateway_request_id,
                    &payload,
                )
                .map_err(map_xingshi_business_mutation_error)?;
            let mut result =
                serde_json::to_value(receipt).map_err(|_| "xingshi.business.storage_integrity")?;
            expose_xingshi_mutation_receipt_time(&mut result)?;
            Ok(result)
        }
        XINGSHI_COGNITION_AUDIT_OPERATION => {
            let payload: XingshiCognitionAuditRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "xingshi.cognition.audit_invalid_request")?;
            let (reader, database_workspace_id, _operation) = xingshi_reader_binding(
                cognition_reader,
                &visibility.actor_id,
                &visibility.workspace_id,
                "xingshi.cognition.audit_unavailable",
                "xingshi.cognition.context_scope_mismatch",
            )?;
            reader
                .audit_cognition(&RuntimeCognitionAuditRequest {
                    workspace_id: database_workspace_id,
                    action: payload.action,
                    cognition_id: payload.cognition_id,
                    revision_id: payload.revision_id,
                    origin_run_id: payload.origin_run_id,
                    commit_id: payload.commit_id,
                    audit_reason: payload.audit_reason,
                    limit: payload.limit,
                    offset: payload.offset,
                    byte_offset: payload.byte_offset,
                    max_output_bytes: payload.max_output_bytes,
                })
                .map_err(|error| match error.kind() {
                    XingshiFormalErrorKind::InvalidRequest => {
                        "xingshi.cognition.audit_invalid_request"
                    }
                    XingshiFormalErrorKind::NotFound => "xingshi.cognition.audit_not_found",
                    _ => "xingshi.cognition.audit_unavailable",
                })
        }
        XINGSHI_FORMAL_RUN_ONCE_OPERATION => {
            let (_, _database_workspace_id, _operation) = xingshi_reader_binding(
                cognition_reader,
                &visibility.actor_id,
                &visibility.workspace_id,
                "xingshi.formal.gateway_unavailable",
                "xingshi.formal.gateway_scope_mismatch",
            )?;
            match ipc::unix_time_ms() {
                Ok(observed_at_unix_ms) => cognition_chain_diagnostics.record_gateway_correlation(
                    ObservationScope {
                        owner_person_id: &visibility.actor_id,
                        personal_workspace_id: &visibility.workspace_id,
                        request_id: &request.parent_request_id,
                        observed_at_unix_ms,
                    },
                    CognitionChainCaptureTarget::FormalCommit,
                    &request.gateway_request_id,
                ),
                Err(_) => cognition_chain_diagnostics.record_observation_gap(),
            }
            formal_gateway
                .lock()
                .map_err(|_| "xingshi.formal.gateway_unavailable")?
                .clone()
                .ok_or("xingshi.formal.gateway_unavailable")?
                .run_once(
                    &request.gateway_request_id,
                    &visibility.actor_id,
                    &visibility.workspace_id,
                    request.payload.clone(),
                )
        }
        XINGSHI_FORMAL_RESTORE_ROW_OPERATION => formal_gateway
            .lock()
            .map_err(|_| "xingshi.formal.row_restore_unavailable")?
            .clone()
            .ok_or("xingshi.formal.row_restore_unavailable")?
            .restore_backup_row(
                &visibility.actor_id,
                &visibility.workspace_id,
                request.payload.clone(),
            ),
        XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION => formal_gateway
            .lock()
            .map_err(|_| "xingshi.organizer_activity_gateway_unavailable")?
            .clone()
            .ok_or("xingshi.organizer_activity_gateway_unavailable")?
            .record_organizer_activity(
                &request.gateway_request_id,
                &visibility.actor_id,
                &visibility.workspace_id,
                request.payload.clone(),
            ),
        XINGSHI_FORMAL_BASIC_STORE_PROBE_OPERATION => formal_gateway
            .lock()
            .map_err(|_| "xingshi.formal.basic_store.probe_unavailable")?
            .clone()
            .ok_or("xingshi.formal.basic_store.probe_unavailable")?
            .probe_basic_store(
                &request.gateway_request_id,
                &visibility.actor_id,
                &visibility.workspace_id,
                request.payload.clone(),
            ),
        XINGSHI_FORMAL_BASIC_STORE_RECOVER_OPERATION => {
            match ipc::unix_time_ms() {
                Ok(observed_at_unix_ms) => cognition_chain_diagnostics.record_gateway_correlation(
                    ObservationScope {
                        owner_person_id: &visibility.actor_id,
                        personal_workspace_id: &visibility.workspace_id,
                        request_id: &request.parent_request_id,
                        observed_at_unix_ms,
                    },
                    CognitionChainCaptureTarget::RecoveryCache,
                    &request.gateway_request_id,
                ),
                Err(_) => cognition_chain_diagnostics.record_observation_gap(),
            }
            let outcome = (|| {
                formal_gateway
                    .lock()
                    .map_err(|_| "xingshi.formal.basic_store.recover_unavailable")?
                    .clone()
                    .ok_or("xingshi.formal.basic_store.recover_unavailable")?
                    .recover_basic_store(
                        &request.gateway_request_id,
                        &visibility.actor_id,
                        &visibility.workspace_id,
                        request.payload.clone(),
                    )
            })();
            if let Err(error) = &outcome {
                match ipc::unix_time_ms() {
                    Ok(observed_at_unix_ms) => {
                        cognition_chain_diagnostics.record_recovery_started(
                            &visibility.actor_id,
                            &visibility.workspace_id,
                            &request.gateway_request_id,
                            observed_at_unix_ms,
                        );
                        cognition_chain_diagnostics.record_recovery_finished(
                            RecoveryFinishedObservation {
                                owner_person_id: &visibility.actor_id,
                                personal_workspace_id: &visibility.workspace_id,
                                correlation_id: &request.gateway_request_id,
                                confirmed_watermark: None,
                                owner_receipt_sha256: None,
                                outcome: "failed",
                                error_code: Some(*error),
                                observed_at_unix_ms,
                            },
                        );
                    }
                    Err(_) => cognition_chain_diagnostics.record_observation_gap(),
                }
            }
            outcome
        }
        _ => dispatch_tool_gateway(gateway, visibility, trace_id, request),
    }
}

const fn beichen_proposal_design_requires_core(kind: GovernanceProposalKind) -> bool {
    matches!(
        kind,
        GovernanceProposalKind::AddExternalCoreAdmin
            | GovernanceProposalKind::RemoveExternalCoreAdmin
    )
}

fn publish_desktop_outbound(
    sink: &Mutex<Option<DesktopOutboundSink>>,
    visibility: &YichenToolVisibilityContext,
    trusted: Option<&TrustedCognitionContext>,
    trace_id: &str,
    value: &Value,
) -> Result<Value, &'static str> {
    let payload: DesktopOutboundPublishRequest = serde_json::from_value(value.clone())
        .map_err(|_| "beichen.outbound.desktop_request_invalid")?;
    let trusted = trusted.ok_or("beichen.outbound.desktop_scope_unavailable")?;
    if trusted.source_adapter != "native.interaction.main"
        || trusted.source_instance_id != "native-default"
        || trusted.actor_external_id != visibility.actor_id
        || payload.session_id != trusted.session_id
    {
        return Err("beichen.outbound.desktop_scope_mismatch");
    }
    if !valid_desktop_outbound_intent_id(&payload.intent_id)
        || !valid_xingshi_external_identity_component(&payload.session_id)
        || payload.text.is_empty()
        || payload.text.chars().count() > MAX_DESKTOP_OUTBOUND_TEXT_CHARS
        || payload
            .text
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err("beichen.outbound.desktop_request_invalid");
    }
    let publisher = sink
        .lock()
        .map_err(|_| "beichen.outbound.desktop_unavailable")?
        .clone()
        .ok_or("beichen.outbound.desktop_unavailable")?;
    let delivery_id = publisher(
        trace_id,
        &payload.intent_id,
        &payload.session_id,
        &payload.text,
    )?;
    if delivery_id.is_empty()
        || delivery_id.len() > 512
        || delivery_id.chars().any(char::is_control)
    {
        return Err("beichen.outbound.desktop_receipt_invalid");
    }
    Ok(json!({"accepted": true, "delivery_id": delivery_id}))
}

fn valid_desktop_outbound_intent_id(value: &str) -> bool {
    value.len() == 36
        && value.starts_with("out_")
        && value[4..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn publish_desktop_response(
    sink: &Mutex<Option<DesktopOutboundSink>>,
    visibility: &YichenToolVisibilityContext,
    trusted: Option<&TrustedCognitionContext>,
    trace_id: &str,
    value: &Value,
) -> Result<Value, &'static str> {
    let payload: DesktopResponsePublishRequest = serde_json::from_value(value.clone())
        .map_err(|_| "beichen.outbound.desktop_request_invalid")?;
    let trusted = trusted.ok_or("beichen.outbound.desktop_scope_unavailable")?;
    if trusted.source_adapter != "native.interaction.main"
        || trusted.source_instance_id != "native-default"
        || (trusted.actor_external_id != visibility.actor_id
            && trusted.actor_external_id != "beichen-speech-delivery")
        || payload.session_id != trusted.session_id
    {
        return Err("beichen.outbound.desktop_scope_mismatch");
    }
    if payload.response_id.len() != 37
        || !payload.response_id.starts_with("resp_")
        || !payload.response_id[5..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        || !valid_xingshi_external_identity_component(&payload.session_id)
        || payload.text.is_empty()
        || payload.text.chars().count() > MAX_DESKTOP_OUTBOUND_TEXT_CHARS
        || payload
            .text
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err("beichen.outbound.desktop_request_invalid");
    }
    let publisher = sink
        .lock()
        .map_err(|_| "beichen.outbound.desktop_unavailable")?
        .clone()
        .ok_or("beichen.outbound.desktop_unavailable")?;
    let delivery_id = publisher(
        trace_id,
        &payload.response_id,
        &payload.session_id,
        &payload.text,
    )?;
    Ok(json!({"accepted": true, "delivery_id": delivery_id}))
}

#[cfg(test)]
mod desktop_outbound_tests {
    use super::*;

    type DesktopOutboundTestCall = (String, String, String, String);
    type DesktopOutboundTestCalls = Arc<Mutex<Vec<DesktopOutboundTestCall>>>;

    fn visibility(actor_id: &str) -> YichenToolVisibilityContext {
        personal_tool_visibility_with_permissions(
            actor_id,
            Some("personal"),
            BTreeSet::new(),
            Some(BTreeSet::new()),
        )
    }

    fn trusted(actor_id: &str, session_id: &str) -> TrustedCognitionContext {
        TrustedCognitionContext::new(
            "native.interaction.main".to_owned(),
            "native-default".to_owned(),
            actor_id.to_owned(),
            session_id.to_owned(),
        )
    }

    fn sink(calls: DesktopOutboundTestCalls) -> Mutex<Option<DesktopOutboundSink>> {
        Mutex::new(Some(Arc::new(
            move |trace_id, intent_id, session_id, text| {
                calls.lock().expect("calls available").push((
                    trace_id.to_owned(),
                    intent_id.to_owned(),
                    session_id.to_owned(),
                    text.to_owned(),
                ));
                Ok("desktop_0123456789abcdef".to_owned())
            },
        )))
    }

    #[test]
    fn desktop_speech_response_uses_its_original_session_without_forging_an_intent() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let publisher = sink(calls.clone());
        let scope = trusted("beichen-speech-delivery", "original-session");
        let payload = json!({"response_id": "resp_0123456789abcdef0123456789abcdef",
            "session_id": "original-session", "text": "Original text was delivered."});
        let result = publish_desktop_response(
            &publisher,
            &visibility("person-1"),
            Some(&scope),
            "trace-1",
            &payload,
        )
        .expect("publish response to original session");
        assert_eq!(result["accepted"], true);
        assert_eq!(
            calls.lock().expect("published calls lock")[0].2,
            "original-session"
        );
        let mut wrong_session = payload.clone();
        wrong_session["session_id"] = json!("another-session");
        assert_eq!(
            publish_desktop_response(
                &publisher,
                &visibility("person-1"),
                Some(&scope),
                "trace-1",
                &wrong_session
            ),
            Err("beichen.outbound.desktop_scope_mismatch")
        );
        let foreign_actor = trusted("different-user", "original-session");
        assert!(
            publish_desktop_response(
                &publisher,
                &visibility("person-1"),
                Some(&foreign_actor),
                "trace-1",
                &payload
            )
            .is_err()
        );
        assert_eq!(calls.lock().expect("published calls lock").len(), 1);
    }

    #[test]
    fn desktop_outbound_accepts_exact_scoped_payload_and_returns_contract_receipt() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let result = publish_desktop_outbound(
            &sink(calls.clone()),
            &visibility("person-1"),
            Some(&trusted("person-1", "session-1")),
            "0123456789abcdef0123456789abcdef",
            &json!({
                "intent_id": "out_0123456789abcdef0123456789abcdef",
                "session_id": "session-1",
                "text": "到时间休息一下。"
            }),
        )
        .expect("publish succeeds");

        assert_eq!(
            result,
            json!({"accepted": true, "delivery_id": "desktop_0123456789abcdef"})
        );
        assert_eq!(
            calls.lock().expect("calls available").as_slice(),
            &[(
                "0123456789abcdef0123456789abcdef".to_owned(),
                "out_0123456789abcdef0123456789abcdef".to_owned(),
                "session-1".to_owned(),
                "到时间休息一下。".to_owned(),
            )]
        );
    }

    #[test]
    fn desktop_outbound_rejects_target_and_untrusted_scope_before_publish() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let publisher = sink(calls.clone());
        let current_visibility = visibility("person-1");
        let current_context = trusted("person-1", "session-1");
        let base = json!({
            "intent_id": "out_0123456789abcdef0123456789abcdef",
            "session_id": "session-1",
            "text": "提醒"
        });
        let with_target = json!({
            "intent_id": "out_0123456789abcdef0123456789abcdef",
            "session_id": "session-1",
            "text": "提醒",
            "target": "forged"
        });

        assert_eq!(
            publish_desktop_outbound(
                &publisher,
                &current_visibility,
                Some(&current_context),
                "0123456789abcdef0123456789abcdef",
                &with_target,
            ),
            Err("beichen.outbound.desktop_request_invalid")
        );
        assert_eq!(
            publish_desktop_outbound(
                &publisher,
                &current_visibility,
                Some(&trusted("person-2", "session-1")),
                "0123456789abcdef0123456789abcdef",
                &base,
            ),
            Err("beichen.outbound.desktop_scope_mismatch")
        );
        assert_eq!(
            publish_desktop_outbound(
                &publisher,
                &current_visibility,
                Some(&trusted("person-1", "session-2")),
                "0123456789abcdef0123456789abcdef",
                &base,
            ),
            Err("beichen.outbound.desktop_scope_mismatch")
        );
        assert_eq!(
            publish_desktop_outbound(
                &publisher,
                &current_visibility,
                None,
                "0123456789abcdef0123456789abcdef",
                &base,
            ),
            Err("beichen.outbound.desktop_scope_unavailable")
        );
        assert!(calls.lock().expect("calls available").is_empty());
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn unix_ms_rfc3339(value: u64) -> String {
    Utc.timestamp_millis_opt(value as i64)
        .single()
        .map(|value| value.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_owned())
}

fn parse_xingshi_content_time(value: &str) -> Result<u64, &'static str> {
    let unix_ms = chrono::DateTime::parse_from_rfc3339(value)
        .map_err(|_| "xingshi.content_time_invalid")?
        .timestamp_millis();
    u64::try_from(unix_ms)
        .ok()
        .filter(|value| *value > 0)
        .ok_or("xingshi.content_time_invalid")
}

fn expose_xingshi_chunk_modified_at(
    value: &mut Value,
    modified_at: &str,
) -> Result<(), &'static str> {
    let object = value
        .as_object_mut()
        .ok_or("xingshi.business.storage_integrity")?;
    object
        .remove("revision")
        .ok_or("xingshi.business.storage_integrity")?;
    object.insert(
        "modified_at".to_owned(),
        Value::String(modified_at.to_owned()),
    );
    Ok(())
}

fn expose_xingshi_mutation_receipt_time(value: &mut Value) -> Result<(), &'static str> {
    let object = value
        .as_object_mut()
        .ok_or("xingshi.business.storage_integrity")?;
    let revision = object
        .remove("revision")
        .ok_or("xingshi.business.storage_integrity")?;
    let modified_at = match revision.as_u64() {
        Some(value) => Value::String(unix_ms_rfc3339(value)),
        None if revision.is_null() => Value::Null,
        None => return Err("xingshi.business.storage_integrity"),
    };
    object.insert("modified_at".to_owned(), modified_at);
    Ok(())
}

fn xingshi_reader_binding(
    cognition_reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    actor_id: &str,
    personal_workspace_id: &str,
    unavailable_error: &'static str,
    mismatch_error: &'static str,
) -> Result<
    (
        Arc<PostgresXingshiFormalStore>,
        String,
        XingshiOnlineOperationGuard,
    ),
    &'static str,
> {
    let binding = cognition_reader
        .lock()
        .map_err(|_| unavailable_error)?
        .clone()
        .ok_or(unavailable_error)?;
    validate_xingshi_bound_scope(
        &binding.authenticated_person_id,
        &binding.personal_workspace_id,
        &binding.database_workspace_id,
        actor_id,
        Some(personal_workspace_id),
        mismatch_error,
    )?;
    let database_workspace_id = binding.database_workspace_id.clone();
    let operation = binding
        .online_operations
        .begin(binding.offline_recovery_active.as_ref())?;
    Ok((binding.reader, database_workspace_id, operation))
}

fn xingshi_formal_personal_workspace_id(
    cognition_reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    actor_id: &str,
    database_workspace_id: &str,
) -> Result<String, &'static str> {
    let binding = cognition_reader
        .lock()
        .map_err(|_| "xingshi.formal.host_gateway_unavailable")?
        .clone()
        .ok_or("xingshi.formal.host_gateway_unavailable")?;
    validated_formal_personal_workspace_id(
        &binding.authenticated_person_id,
        &binding.personal_workspace_id,
        &binding.database_workspace_id,
        actor_id,
        database_workspace_id,
    )
    .map(str::to_owned)
}

fn validated_formal_personal_workspace_id<'a>(
    authenticated_person_id: &str,
    bound_personal_workspace_id: &'a str,
    bound_database_workspace_id: &str,
    actor_id: &str,
    presented_database_workspace_id: &str,
) -> Result<&'a str, &'static str> {
    if authenticated_person_id != actor_id
        || bound_database_workspace_id != presented_database_workspace_id
        || bound_personal_workspace_id.is_empty()
        || bound_database_workspace_id.is_empty()
    {
        return Err("xingshi.formal.gateway_scope_mismatch");
    }
    Ok(bound_personal_workspace_id)
}

type XingshiIdentityReaderLease = (
    Arc<PostgresXingshiFormalStore>,
    String,
    XingshiOnlineOperationGuard,
);
type GovernanceReaderLease = (
    Arc<PostgresXingshiFormalStore>,
    Arc<PostgresGovernanceStore>,
    String,
    XingshiOnlineOperationGuard,
);

fn xingshi_identity_reader_binding(
    cognition_reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    actor_id: &str,
    personal_workspace_id: &str,
    unavailable_error: &'static str,
    mismatch_error: &'static str,
) -> Result<Option<XingshiIdentityReaderLease>, &'static str> {
    let binding = cognition_reader
        .lock()
        .map_err(|_| unavailable_error)?
        .clone();
    let Some(binding) = binding else {
        return Ok(None);
    };
    validate_xingshi_bound_scope(
        &binding.authenticated_person_id,
        &binding.personal_workspace_id,
        &binding.database_workspace_id,
        actor_id,
        Some(personal_workspace_id),
        mismatch_error,
    )?;
    let database_workspace_id = binding.database_workspace_id.clone();
    let operation = match binding
        .online_operations
        .begin(binding.offline_recovery_active.as_ref())
    {
        Ok(operation) => operation,
        Err("xingshi.offline_recovery_active") => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(Some((binding.reader, database_workspace_id, operation)))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SequenceEditIssuerKind { Person, Beichen }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SequenceEditIssuerRequest {
    kind: SequenceEditIssuerKind,
    viewer: Value,
    dispatch_id: Option<String>,
    phase: Option<String>,
}

fn dispatch_sequence_edit_issuer(
    app: &tauri::AppHandle, cognition_reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    person: &str, request: &yichen_contracts::SidecarHostRequest,
) -> Result<Value, &'static str> {
    use crate::auth::DesktopIdentityState;
    use crate::llm_workbench::sequence_transport::NativeSequenceEditBroker;
    use tauri::Manager;
    const DENIED: &str = "beichen.sequence.edit_denied";
    if request.parent_request_id != "beichen-sequence-edit-authority" || request.operation != "beichen.host.sequence_edit.issuer" {
        return Err(DENIED);
    }
    let body: SequenceEditIssuerRequest = serde_json::from_value(request.payload.clone()).map_err(|_| DENIED)?;
    let identity = app.state::<DesktopIdentityState>();
    let scope = identity.authenticated_interconnect_scope()?.ok_or(DENIED)?;
    if scope.native.owner_person_id != person || crate::beichen_settings::sequence_edit_viewer(&scope) != body.viewer {
        return Err(DENIED);
    }
    let check_current = || {
        identity.check_interconnect_scope(&scope)?;
        if let Some(dispatch) = body.dispatch_id.as_deref() {
            if dispatch.len() != 32 || !dispatch.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || !app.state::<NativeSequenceEditBroker>().current(dispatch, &identity)
            {
                return Err(DENIED);
            }
        }
        Ok(())
    };
    check_current()?;
    if let Some(phase) = body.phase.as_deref() {
        if phase != "stage" {
            return Err(DENIED);
        }
        let dispatch = body.dispatch_id.as_deref().ok_or(DENIED)?;
        app.state::<NativeSequenceEditBroker>().checkpoint(dispatch, phase, &identity)?;
    }
    let (_reader, governance, workspace, _operation) =
        governance_reader_binding(cognition_reader, person, Some(&scope.native.personal_workspace_id))?;
    let lookup = RuntimeIdentityResolveRequest {
        workspace_id: workspace,
        ingress_domain: yichen_xingshi_runtime::YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
        stable_endpoint: yichen_xingshi_runtime::BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
        channel_account_id: scope.native.native_principal_id.clone(),
    };
    let stamp = governance.with_sequence_revision_authority(&lookup,
        matches!(body.kind, SequenceEditIssuerKind::Beichen), |stamp| stamp).map_err(map_governance_storage_error)?;
    check_current()?;
    serde_json::to_value(stamp).map_err(|_| DENIED)
}

fn native_tool_approval_authority(
    cognition_reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    person: &str, workspace: &str, trusted: Option<&TrustedCognitionContext>,
) -> Result<Value, &'static str> {
    let unavailable = || json!({"schema_version":1, "local_core_approver":false,
        "actor_person_id":null, "read_allowed":false, "write_allowed":false,
        "automatic_approval_enabled":false, "governance_revision":null});
    let Some(trusted) = trusted.filter(|trusted| trusted.source_adapter == "native.interaction.main"
        && trusted.source_instance_id == "native-default"
        && trusted.native_server_basis.is_none() && trusted.native_pdi_basis.is_none()) else {
        return Ok(unavailable());
    };
    let Ok(lookup) = trusted_identity_lookup(trusted) else { return Ok(unavailable()); };
    if lookup.ingress_domain != yichen_xingshi_runtime::YICHEN_NATIVE_INGRESS_DOMAIN
        || lookup.stable_endpoint != yichen_xingshi_runtime::BEICHEN_NATIVE_STABLE_ENDPOINT
        || lookup.channel_account_id != trusted.actor_external_id
        || lookup.native_server_basis.is_some() || lookup.native_pdi_basis.is_some()
    {
        return Ok(unavailable());
    }
    let (store, governance, database_workspace_id, _operation) = governance_reader_binding(
        cognition_reader, person, Some(workspace))?;
    let current_person_id = resolve_current_governance_person_id(Some(trusted),
        &database_workspace_id, |lookup| store.resolve_runtime_identity(lookup)
            .map(|identity| identity.map(|identity| identity.person_id)).map_err(map_governance_storage_error))?;
    let Some(record) = governance.get_external_core_admin(&current_person_id)
        .map_err(map_governance_storage_error)? else { return Ok(unavailable()); };
    let read = governance.authorize_person_effect(&database_workspace_id, &current_person_id,
        HardPermission::RestrictedDataAccess).map_err(map_governance_storage_error)?;
    let write = governance.authorize_person_effect(&database_workspace_id, &current_person_id,
        HardPermission::WorkspaceWrite).map_err(map_governance_storage_error)?;
    let eligible = record.status == ExternalCoreAdminStatus::Active
        && record.credential_state == yichen_xingshi_runtime::GovernanceCredentialState::Ready
        && read.group_id == yichen_xingshi_runtime::CORE_ADMIN_GROUP_ID
        && write.group_id == yichen_xingshi_runtime::CORE_ADMIN_GROUP_ID;
    Ok(json!({"schema_version":1, "local_core_approver":eligible,
        "actor_person_id":if eligible {Some(current_person_id)} else {None},
        "read_allowed":eligible && read.allowed, "write_allowed":eligible && write.allowed,
        "automatic_approval_enabled":governance.tool_auto_approve().map_err(map_governance_storage_error)?,
        "governance_revision":read.governance_revision.max(write.governance_revision)}))
}

fn workbench_core_approval_is_current(reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    person: &str, workspace: &str, trusted: &TrustedCognitionContext,
    proof: crate::llm_workbench::BeichenControlApproval, reload: bool,
) -> bool {
    use crate::llm_workbench::BeichenControlApproval;
    match proof {
        BeichenControlApproval::HumanCore => native_tool_approval_authority(reader, person, workspace, Some(trusted))
            .is_ok_and(|facts| facts["local_core_approver"] == true && facts["write_allowed"] == true),
        BeichenControlApproval::BeichenCore => workbench_software_core_is_current(reader, person, workspace, reload),
    }
}

fn workbench_software_core_is_current(reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    person: &str, workspace: &str, reload: bool,
) -> bool {
    let Ok((_, governance, _, _operation)) = governance_reader_binding(reader, person, Some(workspace)) else {
        return false;
    };
    let permission = if reload { HardPermission::SystemMaintenance } else { HardPermission::WorkspaceWrite };
    governance.authorize_beichen_effect(permission).is_ok_and(|decision|
        decision.allowed && decision.group_id == yichen_xingshi_runtime::CORE_ADMIN_GROUP_ID)
}

fn governance_reader_binding(
    cognition_reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    actor_id: &str,
    personal_workspace_id: Option<&str>,
) -> Result<GovernanceReaderLease, &'static str> {
    let binding = cognition_reader
        .lock()
        .map_err(|_| "beichen.governance.unavailable")?
        .clone()
        .ok_or("beichen.governance.unavailable")?;
    validate_xingshi_bound_scope(
        &binding.authenticated_person_id,
        &binding.personal_workspace_id,
        &binding.database_workspace_id,
        actor_id,
        personal_workspace_id,
        "beichen.governance.context_scope_mismatch",
    )?;
    let database_workspace_id = binding.database_workspace_id.clone();
    let governance = binding
        .governance
        .clone()
        .ok_or("beichen.governance.unavailable")?;
    let operation = binding
        .online_operations
        .begin(binding.offline_recovery_active.as_ref())?;
    Ok((binding.reader, governance, database_workspace_id, operation))
}

fn validate_xingshi_bound_scope(
    authenticated_person_id: &str,
    bound_personal_workspace_id: &str,
    bound_database_workspace_id: &str,
    actor_id: &str,
    presented_personal_workspace_id: Option<&str>,
    mismatch_error: &'static str,
) -> Result<(), &'static str> {
    if authenticated_person_id != actor_id
        || presented_personal_workspace_id
            .is_some_and(|workspace_id| workspace_id != bound_personal_workspace_id)
        || bound_personal_workspace_id.is_empty()
        || bound_database_workspace_id.is_empty()
    {
        return Err(mismatch_error);
    }
    Ok(())
}

fn require_native_server_read_only_boundary(
    trusted: Option<&TrustedCognitionContext>, operation: &str,
) -> Result<(), &'static str> {
    if operation=="yichen.workbench.task_bind" && trusted.is_some_and(|trusted|
        trusted.native_pdi_basis.as_ref().is_some_and(|basis|basis.capture.workbench_feedback.is_some())) {
        return Err("beichen.governance.forbidden");
    }
    if trusted.is_some_and(|trusted| trusted.native_server_basis.is_some()
        || trusted.native_pdi_basis.as_ref().is_some_and(|basis|basis.same_person().is_some() || basis.capture.workbench_feedback.is_some()))
        && matches!(operation, YICHEN_TOOL_GATEWAY_INVOKE_OPERATION | YICHEN_TOOL_GATEWAY_TASK_OPERATION
            | BEICHEN_GOVERNANCE_PROPOSAL_DESIGN_OPERATION | BEICHEN_GOVERNANCE_PROPOSAL_VOTE_OPERATION
            | BEICHEN_GOVERNANCE_CONTENT_APPLY_RECEIPT_OPERATION | XINGSHI_BUSINESS_MUTATE_OPERATION
            | XINGSHI_KNOWLEDGE_WRITE_OPERATION | XINGSHI_KNOWLEDGE_INTERNALIZE_OPERATION) {
        return Err("beichen.governance.forbidden");
    }
    Ok(())
}

fn trusted_identity_lookup(
    trusted: &TrustedCognitionContext,
) -> Result<TrustedIdentityLookup, &'static str> {
    trusted
        .identity_lookup
        .lock()
        .map_err(|_| "beichen.governance.unavailable")?
        .clone()
        .ok_or("beichen.governance.identity_unresolved")
}

fn read_verified_native_source_person(trusted:&TrustedCognitionContext,lookup:&TrustedIdentityLookup,
    governance:&PostgresGovernanceStore,workspace:&str) -> Result<yichen_xingshi_runtime::CurrentInstallationPersonRead,&'static str> {
    if lookup.native_pdi_basis.is_some() {read_verified_native_pdi_person(trusted,lookup,governance,workspace)}
    else {read_verified_native_server_person(trusted,lookup,governance,workspace)}
}

fn read_verified_native_pdi_person(trusted:&TrustedCognitionContext,lookup:&TrustedIdentityLookup,
    governance:&PostgresGovernanceStore,workspace:&str) -> Result<yichen_xingshi_runtime::CurrentInstallationPersonRead,&'static str> {
    read_verified_native_pdi_person_with(trusted,lookup,workspace,|request|
        governance.try_read_current_installation_person(request).map_err(map_governance_storage_error))
}

fn read_verified_native_pdi_person_with(trusted:&TrustedCognitionContext,lookup:&TrustedIdentityLookup,workspace:&str,
    read:impl FnOnce(&yichen_xingshi_runtime::ReadCurrentInstallationPersonRequest)->Result<yichen_xingshi_runtime::CurrentInstallationPersonRead,&'static str>)
    -> Result<yichen_xingshi_runtime::CurrentInstallationPersonRead,&'static str> {
    let invalid="beichen.governance.context_scope_mismatch";
    let basis=lookup.native_pdi_basis.as_ref().ok_or(invalid)?;
    if trusted.native_pdi_basis.as_ref()!=Some(basis) {return Err(invalid);}
    let person=basis.same_person().ok_or(invalid)?;
    let message=basis.capture.message.as_ref().ok_or(invalid)?;
    if trusted.source_adapter!="yichen_framework" || trusted.source_instance_id!=message["workspace_id"]
        || trusted.actor_external_id!=person || lookup.channel_account_id!=person || lookup.ingress_domain!="external_channel"
        || lookup.stable_endpoint!=format!("yichen_framework:{}",trusted.source_instance_id) {return Err(invalid);}
    basis.check_bound_current()?;
    let result=read(&yichen_xingshi_runtime::ReadCurrentInstallationPersonRequest {workspace_id:workspace.to_owned(),
        host_native_principal_id:basis.capture.receiver["native_principal_id"].as_str().ok_or(invalid)?.to_owned(),
        exact_channel:Some(RuntimeIdentityResolveRequest {workspace_id:workspace.to_owned(),ingress_domain:lookup.ingress_domain.clone(),
            stable_endpoint:lookup.stable_endpoint.clone(),channel_account_id:lookup.channel_account_id.clone()})})?;
    basis.check_bound_current()?;
    Ok(result)
}

fn read_verified_native_server_person(
    trusted: &TrustedCognitionContext,
    lookup: &TrustedIdentityLookup,
    governance: &PostgresGovernanceStore,
    database_workspace_id: &str,
) -> Result<yichen_xingshi_runtime::CurrentInstallationPersonRead, &'static str> {
    read_verified_native_server_person_with(trusted, lookup, database_workspace_id,
        |request| governance.try_read_current_installation_person(request).map_err(map_governance_storage_error))
}

fn read_verified_native_server_person_with(
    trusted: &TrustedCognitionContext,
    lookup: &TrustedIdentityLookup,
    database_workspace_id: &str,
    read_current: impl FnOnce(&yichen_xingshi_runtime::ReadCurrentInstallationPersonRequest)
        -> Result<yichen_xingshi_runtime::CurrentInstallationPersonRead, &'static str>,
) -> Result<yichen_xingshi_runtime::CurrentInstallationPersonRead, &'static str> {
    let basis = lookup.native_server_basis.as_ref().ok_or("beichen.governance.context_scope_mismatch")?;
    if trusted.native_server_basis.as_ref() != Some(basis) {
        return Err("beichen.governance.context_scope_mismatch");
    }
    let capture = basis.capture();
    let workspace = capture.message.get("workspace_id").and_then(Value::as_str).ok_or("beichen.governance.context_scope_mismatch")?;
    let conversation = capture.message.get("conversation_id").and_then(Value::as_str).ok_or("beichen.governance.context_scope_mismatch")?;
    let kind = capture.message.get("conversation_kind").and_then(Value::as_str).ok_or("beichen.governance.context_scope_mismatch")?;
    if trusted.source_adapter != "yichen_framework" || trusted.source_instance_id != workspace
        || trusted.actor_external_id != capture.creator.formal_person_account_id()
        || trusted.session_id != format!("framework:{workspace}:{kind}:{conversation}")
        || lookup.ingress_domain != "external_channel" || lookup.stable_endpoint != format!("yichen_framework:{workspace}")
        || lookup.channel_account_id != trusted.actor_external_id {
        return Err("beichen.governance.context_scope_mismatch");
    }
    basis.check_bound_current()?;
    let current = read_current(&yichen_xingshi_runtime::ReadCurrentInstallationPersonRequest {
        workspace_id: database_workspace_id.to_owned(),
        host_native_principal_id: capture.creator.native_principal_id().to_owned(),
        exact_channel: Some(RuntimeIdentityResolveRequest {
            workspace_id: database_workspace_id.to_owned(), ingress_domain: lookup.ingress_domain.clone(),
            stable_endpoint: lookup.stable_endpoint.clone(), channel_account_id: lookup.channel_account_id.clone(),
        }),
    })?;
    basis.check_bound_current()?;
    Ok(current)
}

fn resolve_current_governance_person_id(
    trusted: Option<&TrustedCognitionContext>,
    database_workspace_id: &str,
    resolve: impl FnOnce(&RuntimeIdentityResolveRequest) -> Result<Option<String>, &'static str>,
) -> Result<String, &'static str> {
    // The workspace owner and a mutation's target person are not the current speaker.
    let trusted = trusted.ok_or("beichen.governance.context_scope_unavailable")?;
    let lookup = trusted_identity_lookup(trusted)?;
    if lookup.native_server_basis.is_some() || lookup.native_pdi_basis.is_some() {
        return Err("beichen.governance.forbidden");
    }
    resolve(&RuntimeIdentityResolveRequest {
        workspace_id: database_workspace_id.to_owned(),
        ingress_domain: lookup.ingress_domain,
        stable_endpoint: lookup.stable_endpoint,
        channel_account_id: lookup.channel_account_id,
    })?
    .ok_or("beichen.governance.identity_unresolved")
}

fn map_governance_storage_error(error: yichen_xingshi_runtime::XingshiFormalError) -> &'static str {
    match error.kind() {
        XingshiFormalErrorKind::InvalidRequest => "beichen.governance.invalid_request",
        XingshiFormalErrorKind::NotFound => "beichen.governance.not_found",
        XingshiFormalErrorKind::Conflict => "beichen.governance.state_changed",
        XingshiFormalErrorKind::InvalidTransition => "beichen.governance.forbidden",
        XingshiFormalErrorKind::StorageIntegrity => "beichen.governance.integrity_unavailable",
        _ => "beichen.governance.unavailable",
    }
}

fn safe_governance_candidate_failure(code: &str) -> String {
    const PREFIX: &str = "beichen.governance.candidate_input_invalid";
    if matches!(
        code,
        "beichen.governance.base_revision_mismatch"
            | "beichen.governance.context_scope_mismatch"
            | "beichen.governance.candidate_too_large"
            | "beichen.governance.candidate_storage_unavailable"
    ) || code == PREFIX
    {
        return code.to_owned();
    }
    if let Some(path) = code.strip_prefix(&format!("{PREFIX}.")) {
        let parts: Vec<_> = path.split('.').collect();
        let allowed_field = |part: &&str| {
            matches!(
                *part,
                "basic_persona"
                    | "appearance"
                    | "ai_name"
                    | "avatar_data_url"
                    | "personality"
                    | "work_modes"
                    | "mode_id"
                    | "title"
                    | "prompt"
                    | "work_mode_selection"
                    | "scope_key"
                    | "expected_base_revision"
            ) || (!part.is_empty() && part.len() <= 6 && part.bytes().all(|b| b.is_ascii_digit()))
        };
        let valid_kind = parts.last().is_some_and(|kind| {
            matches!(
                *kind,
                "missing"
                    | "extra_forbidden"
                    | "value_error"
                    | "string_type"
                    | "string_too_long"
                    | "string_too_short"
                    | "string_pattern_mismatch"
                    | "int_type"
                    | "greater_than_equal"
                    | "less_than_equal"
                    | "list_type"
                    | "model_type"
                    | "dict_type"
                    | "object_required"
                    | "invalid"
                    | "avatar_data_url_invalid"
                    | "avatar_base64_invalid"
                    | "avatar_too_large"
                    | "context_scope_mismatch"
            )
        });
        if code.len() <= 200
            && parts.len() >= 2
            && valid_kind
            && parts[..parts.len() - 1].iter().all(allowed_field)
        {
            return code.to_owned();
        }
    }
    "beichen.governance.candidate_owner_unavailable".to_owned()
}

fn valid_xingshi_gateway_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/')
        })
}

fn valid_xingshi_source_adapter(value: &str) -> bool {
    let mut bytes = value.bytes();
    value.len() <= 128
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

fn valid_xingshi_external_identity_component(value: &str) -> bool {
    !value.is_empty() && value.len() <= 2_048 && !value.chars().any(char::is_control)
}

fn valid_native_principal_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn validate_xingshi_formal_health_update_request(
    request: &XingshiFormalHealthUpdateRequest,
) -> Result<(), &'static str> {
    let ready_status = |status: XingshiFormalComponentStatus| {
        matches!(
            status,
            XingshiFormalComponentStatus::Healthy | XingshiFormalComponentStatus::Degraded
        )
    };
    let expected_backup_ready = request.runtime_ready
        && request.worker_alive
        && request.scheduler_alive
        && request.postgres_ready
        && ready_status(request.runtime_status)
        && ready_status(request.worker_status)
        && ready_status(request.scheduler_status)
        && ready_status(request.postgres_status);
    if request.schema_version != 1
        || request.observed_at_unix_ms == 0
        || !(5..=600).contains(&request.ttl_seconds)
        || request.reporter_id.is_empty()
        || request.reporter_id.len() > 128
        || !request
            .reporter_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
        || request
            .message
            .as_ref()
            .is_some_and(|message| message.len() > 2_048 || message.chars().any(char::is_control))
        || request.backup_ready != expected_backup_ready
        || request.analysis_tasks_ready
            != (expected_backup_ready
                && request.analysis_ready
                && ready_status(request.analysis_status))
    {
        return Err("xingshi.formal.health_request_invalid");
    }
    Ok(())
}

fn validate_xingshi_timezone_name(value: &str) -> Result<(), &'static str> {
    if value.is_empty()
        || value.len() > 128
        || value.chars().any(char::is_control)
        || value.parse::<chrono_tz::Tz>().is_err()
    {
        return Err("xingshi.formal.time_request_invalid");
    }
    Ok(())
}

fn validate_xingshi_formal_time_result(
    response: &XingshiFormalTimeResult,
) -> Result<(), &'static str> {
    if response.schema_version != 1 {
        return Err("xingshi.formal.time_response_invalid");
    }
    validate_xingshi_timezone_name(&response.timezone_name)
        .map_err(|_| "xingshi.formal.time_response_invalid")
}

fn validate_xingshi_formal_health_update_response(
    request: &XingshiFormalHealthUpdateRequest,
    response: &XingshiFormalHealthUpdateResponse,
) -> Result<(), &'static str> {
    let statuses = [
        request.runtime_status,
        request.worker_status,
        request.scheduler_status,
        request.postgres_status,
        request.analysis_status,
    ];
    let all_ready = request.runtime_ready
        && request.worker_alive
        && request.scheduler_alive
        && request.postgres_ready
        && request.analysis_ready
        && statuses
            .iter()
            .all(|status| *status == XingshiFormalComponentStatus::Healthy);
    let expected_status = if statuses.contains(&XingshiFormalComponentStatus::Failed) {
        XingshiFormalAggregateStatus::Failed
    } else if all_ready {
        XingshiFormalAggregateStatus::Healthy
    } else {
        XingshiFormalAggregateStatus::Degraded
    };
    let expected_expiry = request
        .observed_at_unix_ms
        .checked_add(u64::from(request.ttl_seconds) * 1_000)
        .ok_or("xingshi.formal.health_response_invalid")?;
    let health = &response.health;
    if response.schema_version != 1
        || !response.accepted
        || response.reporter_id != request.reporter_id
        || response.observed_at_unix_ms != request.observed_at_unix_ms
        || response.expires_at_unix_ms != expected_expiry
        || response.received_at_unix_ms.saturating_add(30_000) < request.observed_at_unix_ms
        || health.status != expected_status
        || health.runtime_ready != request.runtime_ready
        || health.worker_alive != request.worker_alive
        || health.scheduler_alive != request.scheduler_alive
        || health.postgres_ready != request.postgres_ready
        || health.analysis_ready != request.analysis_ready
        || health.backup_ready != request.backup_ready
        || health.analysis_tasks_ready != request.analysis_tasks_ready
        || health.binding_status
            != if all_ready {
                "ready"
            } else {
                "desktop_reported_unready"
            }
        || health.completion_semantics != "formal_business_receipt"
        || health.message != request.message
        || health.reporter_id != request.reporter_id
        || health.observed_at_unix_ms != request.observed_at_unix_ms
        || health.received_at_unix_ms != response.received_at_unix_ms
        || health.expires_at_unix_ms != expected_expiry
        || health.ttl_seconds != request.ttl_seconds
        || health.stale
        || health.component_status.runtime != request.runtime_status
        || health.component_status.worker != request.worker_status
        || health.component_status.scheduler != request.scheduler_status
        || health.component_status.postgres != request.postgres_status
        || health.component_status.analysis != request.analysis_status
    {
        return Err("xingshi.formal.health_response_invalid");
    }
    Ok(())
}

fn map_xingshi_business_query_error(
    error: yichen_xingshi_runtime::XingshiFormalError,
) -> &'static str {
    match error.kind() {
        XingshiFormalErrorKind::InvalidRequest => "xingshi.business.invalid_request",
        XingshiFormalErrorKind::StorageIntegrity => "xingshi.business.storage_integrity",
        _ => "xingshi.business.unavailable",
    }
}

fn map_xingshi_business_get_error(
    error: yichen_xingshi_runtime::XingshiFormalError,
) -> &'static str {
    if error.diagnostic_code() == "xingshi.formal_memory.operational_record_excluded" {
        return error.diagnostic_code();
    }
    match error.kind() {
        XingshiFormalErrorKind::InvalidRequest => "xingshi.business.invalid_request",
        XingshiFormalErrorKind::NotFound => "xingshi.business.not_found",
        XingshiFormalErrorKind::StorageIntegrity => "xingshi.business.storage_integrity",
        _ => "xingshi.business.unavailable",
    }
}

fn map_xingshi_business_mutation_error(
    error: yichen_xingshi_runtime::XingshiFormalError,
) -> &'static str {
    if matches!(error.diagnostic_code(), "xingshi.business.organization_has_members"
        | "xingshi.business.restore_error_requires_recovery"
        | "xingshi.business.person_delete_protected"
        | "xingshi.business.person_delete_governance_reference"
        | "xingshi.business.person_delete_native_identity"
        | "xingshi.business.person_delete_organization_membership"
        | "xingshi.business.person_delete_incoming_relationship"
        | "xingshi.business.person_delete_outgoing_relationship"
        | "xingshi.business.person_delete_projection_mismatch") {
        return error.diagnostic_code();
    }
    if error.kind() == XingshiFormalErrorKind::InvalidTransition
        && error.diagnostic_stage() == Some("payload.beichen_self_identity")
    {
        return xingshi_business_validation_code(error.diagnostic_stage());
    }
    match error.kind() {
        XingshiFormalErrorKind::InvalidRequest => {
            xingshi_business_validation_code(error.diagnostic_stage())
        }
        XingshiFormalErrorKind::NotFound => "xingshi.business.not_found",
        XingshiFormalErrorKind::Conflict => "xingshi.business.state_changed",
        XingshiFormalErrorKind::InvalidTransition => "xingshi.business.action_not_permitted",
        XingshiFormalErrorKind::StorageIntegrity => "xingshi.business.storage_integrity",
        _ => "xingshi.business.unavailable",
    }
}

fn xingshi_business_validation_code(stage: Option<&str>) -> &'static str {
    match stage {
        Some("payload") => "xingshi.business.invalid_payload",
        Some("source_refs") => "xingshi.business.invalid_source_refs",
        Some("payload.content") => "xingshi.business.invalid_content",
        Some("payload.occurred_week") => "xingshi.business.invalid_occurred_week",
        Some("payload.period") => "xingshi.business.invalid_period",
        Some("payload.objective_identity_attributes") => {
            "xingshi.business.invalid_identity_attributes"
        }
        Some("payload.remove_objective_identity_attribute_keys") => {
            "xingshi.business.invalid_objective_attribute_removals"
        }
        Some("payload.clear_fields") => "xingshi.business.invalid_clear_fields",
        Some("payload.beichen_self_identity") => "xingshi.business.self_identity_restricted",
        Some("payload.channel_identities") => "xingshi.business.invalid_channel_identities",
        Some("payload.person_relationships") => "xingshi.business.invalid_person_relationships",
        Some("payload.notes") => "xingshi.business.invalid_notes",
        Some("payload.title") => "xingshi.business.invalid_title",
        Some("payload.summary") => "xingshi.business.invalid_summary",
        Some("payload.classification_basis") => "xingshi.business.invalid_classification_basis",
        Some("payload.temporary_notes") => "xingshi.business.invalid_temporary_notes",
        Some("payload.long_term_summary") => "xingshi.business.invalid_long_term_summary",
        Some("payload.short_summary") => "xingshi.business.invalid_short_summary",
        _ => "xingshi.business.invalid_request",
    }
}

fn dispatch_tool_gateway(
    gateway: &Mutex<DesktopToolGateway>,
    visibility: &YichenToolVisibilityContext,
    trace_id: &str,
    request: &yichen_contracts::SidecarHostRequest,
) -> Result<serde_json::Value, &'static str> {
    let mut gateway = gateway
        .lock()
        .map_err(|_| "yichen.tool_gateway_unavailable")?;
    let mut current_visibility = visibility.clone();
    gateway
        .avatar_control
        .apply_visibility(&mut current_visibility);
    let visibility = &current_visibility;
    let result = match request.operation.as_str() {
        YICHEN_TOOL_GATEWAY_SEARCH_OPERATION => {
            let payload: YichenToolGatewaySearchRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "yichen.tool_gateway_request_invalid")?;
            serde_json::to_value(
                gateway
                    .search(visibility, &payload)
                    .map_err(|error| tool_gateway_error_code(&error))?,
            )
        }
        YICHEN_TOOL_GATEWAY_DESCRIBE_OPERATION => {
            let payload: YichenToolGatewayDescribeRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "yichen.tool_gateway_request_invalid")?;
            serde_json::to_value(
                gateway
                    .describe(visibility, &payload)
                    .map_err(|error| tool_gateway_error_code(&error))?,
            )
        }
        YICHEN_TOOL_GATEWAY_PREPARE_OPERATION => {
            let payload: YichenToolGatewayPrepareRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "yichen.tool_gateway_request_invalid")?;
            let document = document_model::is_beichen_document_tool(&payload.tool_id);
            let native_visibility = if payload.tool_id.starts_with(crate::beichen_computer_use::PREFIX) {
                let principal = crate::beichen_computer_use::preparation_principal(visibility)?
                    .ok_or("computer_use.native_conversation_required")?;
                crate::beichen_computer_use::check_preparation(&payload.tool_id, &payload.arguments)?;
                Some(YichenToolVisibilityContext { caller_principal: principal, ..visibility.clone() })
            } else if document || payload.tool_id.starts_with(BEICHEN_BROWSER_TOOL_PREFIX) {
                match native_beichen_browser_principal(visibility)? {
                    Some(principal) => Some(YichenToolVisibilityContext {
                        caller_principal: principal, ..visibility.clone()
                    }),
                    None if payload.tool_id == BEICHEN_BROWSER_PRESENT_TOOL
                        || (payload.tool_id == BEICHEN_BROWSER_ACQUIRE_TOOL && payload.arguments.get("surface").is_some()) =>
                    {
                        return Err("browser_service.beichen_conversation_scope_required");
                    }
                    None if document => return Err("browser.document_scope_denied"),
                    None => None,
                }
            } else { None };
            let visibility = native_visibility.as_ref().unwrap_or(visibility);
            serde_json::to_value(
                gateway
                    .prepare(visibility, &payload, trace_id)
                    .map_err(|error| tool_gateway_error_code(&error))?,
            )
        }
        YICHEN_TOOL_GATEWAY_INVOKE_OPERATION => {
            let payload: YichenToolGatewayInvokeRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "yichen.tool_gateway_request_invalid")?;
            let native_visibility = match computer_use_preparation_visibility(&gateway, visibility, &payload)? {
                Some(scoped) => Some(scoped),
                None => browser_preparation_visibility(&gateway, visibility, &payload,
                    || native_beichen_browser_principal(visibility))?,
            };
            let visibility = native_visibility.as_ref().unwrap_or(visibility);
            serde_json::to_value(
                gateway
                    .invoke(visibility, &payload, trace_id)
                    .map_err(|error| tool_gateway_error_code(&error))?,
            )
        }
        YICHEN_TOOL_GATEWAY_TASK_OPERATION => {
            let payload: YichenToolGatewayTaskRequest =
                serde_json::from_value(request.payload.clone())
                    .map_err(|_| "yichen.tool_gateway_request_invalid")?;
            serde_json::to_value(
                gateway
                    .task(visibility, &payload)
                    .map_err(|error| tool_gateway_error_code(&error))?,
            )
        }
        _ => return Err("yichen.tool_gateway_operation_unsupported"),
    };
    result.map_err(|_| "yichen.tool_gateway_response_invalid")
}

fn computer_use_preparation_visibility(
    gateway: &DesktopToolGateway,
    visibility: &YichenToolVisibilityContext,
    request: &YichenToolGatewayInvokeRequest,
) -> Result<Option<YichenToolVisibilityContext>, &'static str> {
    const PREFIX: &str = crate::beichen_computer_use::PREFIX;
    match gateway.prepared_tool_id(visibility, request) {
        Ok(tool_id) if tool_id.starts_with(PREFIX) => Err("computer_use.native_conversation_required"),
        Err(error) if error.kind() == ToolGatewayErrorKind::PreparationScopeMismatch => {
            let Some(principal) = crate::beichen_computer_use::preparation_principal(visibility)? else { return Ok(None); };
            let scoped = YichenToolVisibilityContext { caller_principal: principal, ..visibility.clone() };
            match gateway.prepared_tool_id(&scoped, request) {
                Ok(tool_id) if tool_id.starts_with(PREFIX) => Ok(Some(scoped)),
                Ok(_) => Err("yichen.tool_gateway_scope_mismatch"),
                Err(_) => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

fn browser_preparation_visibility(
    gateway: &DesktopToolGateway,
    visibility: &YichenToolVisibilityContext,
    request: &YichenToolGatewayInvokeRequest,
    native_principal: impl FnOnce() -> Result<Option<YichenToolCallerPrincipal>, &'static str>,
) -> Result<Option<YichenToolVisibilityContext>, &'static str> {
    const MISMATCH: &str = "yichen.tool_gateway_scope_mismatch";
    match gateway.prepared_tool_id(visibility, request) {
        Ok(tool_id) if document_model::is_beichen_document_tool(&tool_id) => Err(MISMATCH),
        Ok(tool_id) if tool_id.starts_with(BEICHEN_BROWSER_TOOL_PREFIX) => {
            // A legacy preparation cannot be redirected into the native Run.
            if native_principal()?.is_some() { return Err(MISMATCH); }
            Ok(None)
        }
        Err(error) if error.kind() == ToolGatewayErrorKind::PreparationScopeMismatch => {
            let principal = native_principal()?.ok_or(MISMATCH)?;
            let scoped = YichenToolVisibilityContext { caller_principal: principal, ..visibility.clone() };
            let tool_id = gateway.prepared_tool_id(&scoped, request)
                .map_err(|error| tool_gateway_error_code(&error))?;
            if !tool_id.starts_with(BEICHEN_BROWSER_TOOL_PREFIX) && !document_model::is_beichen_document_tool(&tool_id) {
                return Err(MISMATCH);
            }
            Ok(Some(scoped))
        }
        // Preserve the existing gateway validation, expiry and consumption.
        _ => Ok(None),
    }
}

fn tool_gateway_error_code(error: &ToolGatewayError) -> &'static str {
    match error.kind() {
        ToolGatewayErrorKind::InvalidRequest => "yichen.tool_gateway_request_invalid",
        ToolGatewayErrorKind::ResponseInvalid => "yichen.tool_gateway_response_invalid",
        ToolGatewayErrorKind::SchemaRejected => "yichen.tool_gateway_schema_rejected",
        ToolGatewayErrorKind::ClockUnavailable => "yichen.tool_gateway_clock_unavailable",
        ToolGatewayErrorKind::RegistryRejected => "yichen.tool_gateway_registry_rejected",
        ToolGatewayErrorKind::PreparationCapacityReached => "yichen.tool_gateway_capacity_reached",
        ToolGatewayErrorKind::PreparationUnknown | ToolGatewayErrorKind::PreparationExpired => {
            "yichen.tool_gateway_preparation_unavailable"
        }
        ToolGatewayErrorKind::PreparationScopeMismatch => "yichen.tool_gateway_scope_mismatch",
        ToolGatewayErrorKind::ConfirmationRequired
        | ToolGatewayErrorKind::ConfirmationUnexpected => {
            "yichen.tool_gateway_confirmation_invalid"
        }
        ToolGatewayErrorKind::PreparationFailed => "yichen.tool_gateway_preparation_failed",
        ToolGatewayErrorKind::TaskQueryFailed => "yichen.tool_gateway_task_query_failed",
    }
}

impl Drop for DesktopBeichenState {
    fn drop(&mut self) {
        self.shutting_down.store(true, Ordering::Release);
        let active = self
            .inner
            .try_lock()
            .ok()
            .and_then(|mut inner| inner.active.take());
        if let Some(active) = active
            && let Ok(mut manager) = active.manager.try_lock()
            && manager.snapshot().phase != ProcessPhase::Stopped
        {
            let _ = manager
                .stop_with_timeout(StopReason::ApplicationShutdown, Duration::from_millis(100));
        }
    }
}

fn lock_beichen_manager_until<'a>(
    manager: &'a Arc<Mutex<BeichenSidecarManager>>,
    deadline: Instant,
    timeout_code: &'static str,
) -> Result<std::sync::MutexGuard<'a, BeichenSidecarManager>, &'static str> {
    lock_beichen_mutex_until(manager, deadline, timeout_code)
}

fn lock_beichen_mutex_until<'a, T>(
    mutex: &'a Mutex<T>,
    deadline: Instant,
    timeout_code: &'static str,
) -> Result<std::sync::MutexGuard<'a, T>, &'static str> {
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(TryLockError::WouldBlock) => return Err(timeout_code),
        }
    }
}

fn active_manager_is_reusable(
    manager: &Mutex<BeichenSidecarManager>,
) -> Result<bool, &'static str> {
    match manager.try_lock() {
        Ok(manager) => Ok(manager.readiness() == BeichenReadiness::RuntimeReady),
        // Conversation and private operations hold this mutex for the lifetime
        // of a request. Contention therefore means the published worker is
        // busy, not unhealthy; activation must not cancel and replace it.
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Poisoned(_)) => Err("beichen.state_unavailable"),
    }
}

fn valid_person_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && value.bytes().any(|byte| byte != b'0')
}

fn stable_diagnostic(value: &str) -> &'static str {
    match value {
        "beichen.authentication_failed" => "beichen.authentication_failed",
        "beichen.protocol_failed" => "beichen.protocol_failed",
        "beichen.protocol_timed_out" => "beichen.protocol_timed_out",
        "beichen.protocol_disconnected" => "beichen.protocol_disconnected",
        "beichen.protocol_frame_too_large" => "beichen.protocol_frame_too_large",
        "beichen.request_timed_out" => "beichen.request_timed_out",
        "beichen.ordinary_slots_stalled" => "beichen.ordinary_slots_stalled",
        "beichen.cancel_response_timed_out" => "beichen.cancel_response_timed_out",
        "beichen.process_containment_failed" => "beichen.process_containment_failed",
        "beichen.process_exited" => "beichen.process_exited",
        "beichen.bootstrap_protocol_mismatch" => "beichen.bootstrap_protocol_mismatch",
        "beichen.bootstrap_state_invalid" => "beichen.bootstrap_state_invalid",
        "beichen.bootstrap_control_protocol_invalid" => "beichen.bootstrap_control_protocol_invalid",
        "beichen.bootstrap_stalled" => "beichen.bootstrap_stalled",
        "beichen.initialization_timed_out" => "beichen.initialization_timed_out",
        "beichen.restart_failed" => "beichen.restart_failed",
        "beichen.restart_state_invalid" => "beichen.restart_state_invalid",
        "beichen.spawn_failed" => "beichen.spawn_failed",
        _ => "beichen.health_failed",
    }
}

fn runtime_supervision_diagnostic<'a>(
    last_exit_code: Option<&str>,
    maintenance_code: Option<&'static str>,
    health_code: Option<&'a str>,
) -> Option<&'a str> {
    const GENERIC: &str = "beichen.health_failed";
    let exit_code = last_exit_code.map(stable_diagnostic);
    // A recorded isolation cause is newer than the last accepted health reply.
    // A generic health failure, however, must not hide a specific diagnostic.
    exit_code
        .filter(|code| *code != GENERIC)
        .or_else(|| maintenance_code.filter(|code| *code != GENERIC))
        .or_else(|| health_code.filter(|code| valid_runtime_diagnostic(code)))
        .or(maintenance_code)
        .or(exit_code)
}

fn recovery_retry_delay(attempt: u32) -> Duration {
    let exponent = attempt.saturating_sub(1).min(5);
    BEICHEN_RECOVERY_RETRY_BASE
        .saturating_mul(1_u32 << exponent)
        .min(BEICHEN_RECOVERY_RETRY_MAX)
}

fn map_xingshi_formal_error(error: &yichen_beichen_sidecar::BeichenSidecarError) -> &'static str {
    match error.failure_code() {
        Some("beichen.background_request_busy") => "beichen.background_request_busy",
        Some("beichen.ordinary_request_slots_exhausted") => "beichen.ordinary_request_slots_exhausted",
        Some("xingshi.formal.default_binding_unavailable") => {
            "xingshi.formal.default_binding_unavailable"
        }
        Some("xingshi.formal.binding_failed") => "xingshi.formal.binding_failed",
        Some("xingshi.formal.default_binding_changed") => "xingshi.formal.default_binding_changed",
        Some("xingshi.formal.route_generation_changed") => {
            "xingshi.formal.route_generation_changed"
        }
        Some("xingshi.formal.model_route_unavailable") => "xingshi.formal.model_route_unavailable",
        Some("xingshi.formal.prepare_request_invalid") => "xingshi.formal.prepare_request_invalid",
        Some("xingshi.formal.prepare_failed") => "xingshi.formal.prepare_failed",
        Some("xingshi.formal.submit_request_invalid") => "xingshi.formal.submit_request_invalid",
        Some("xingshi.formal.submit_failed") => "xingshi.formal.submit_failed",
        Some("xingshi.formal.output_contract_invalid") => "xingshi.formal.output_contract_invalid",
        Some("xingshi.formal.output_hash_mismatch") => "xingshi.formal.output_hash_mismatch",
        Some("xingshi.formal.execution_failed") => "xingshi.formal.execution_failed",
        Some("beichen.runtime_not_started") => "beichen.runtime_not_started",
        _ => map_error(error),
    }
}

#[cfg(test)]
mod cognition_context_identity_tests {
    use super::*;

    fn request(adapter: &str, actor_external_id: &str) -> XingshiCognitionContextRequest {
        XingshiCognitionContextRequest {
            query_text: "current relationship".to_owned(),
            source_adapter: adapter.to_owned(),
            source_instance_id: "instance-1".to_owned(),
            actor_kind: "user".to_owned(),
            actor_external_id: actor_external_id.to_owned(),
            session_id: "session-1".to_owned(),
            session_scope: "private".to_owned(),
            fast_map_limit: 4,
            relationship_limit: 0,
            max_output_bytes: 8_192,
        }
    }

    fn trusted(adapter: &str, actor_external_id: &str) -> TrustedCognitionContext {
        TrustedCognitionContext::new(
            adapter.to_owned(),
            "instance-1".to_owned(),
            actor_external_id.to_owned(),
            "session-1".to_owned(),
        )
    }

    fn native_transport_trusted(
        actor_external_id: &str,
        session_id: &str,
    ) -> TrustedCognitionContext {
        TrustedCognitionContext::new(
            "native.interaction.main".to_owned(),
            "native-default".to_owned(),
            actor_external_id.to_owned(),
            session_id.to_owned(),
        )
    }

    fn native_cognition_request(
        actor_external_id: &str,
        session_id: &str,
    ) -> XingshiCognitionContextRequest {
        XingshiCognitionContextRequest {
            query_text: "current relationship".to_owned(),
            source_adapter: "yichen_native".to_owned(),
            source_instance_id: "beichen-global".to_owned(),
            actor_kind: "human".to_owned(),
            actor_external_id: actor_external_id.to_owned(),
            session_id: format!("conversation:{session_id}"),
            session_scope: "direct_session".to_owned(),
            fast_map_limit: 4,
            relationship_limit: 0,
            max_output_bytes: 8_192,
        }
    }

    fn dispatch_identity_request(
        payload: Value,
        trusted_cognition_context: Option<&TrustedCognitionContext>,
    ) -> Result<Value, &'static str> {
        let gateway = Mutex::new(DesktopToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        ));
        let visibility = personal_tool_visibility_with_permissions(
            &"1".repeat(64),
            Some("workspace-1"),
            BTreeSet::new(),
            Some(BTreeSet::new()),
        );
        let cognition_reader = Mutex::new(None);
        let formal_gateway = Mutex::new(None);
        let outbound = Mutex::new(None);
        let request = yichen_contracts::SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "parent-identity".to_owned(),
            gateway_request_id: "gateway-identity".to_owned(),
            operation: XINGSHI_IDENTITY_RESOLVE_OPERATION.to_owned(),
            payload,
        };
        dispatch_host_gateway(
            &gateway,
            &cognition_reader,
            &CognitionChainDiagnostics::default(),
            &formal_gateway,
            &outbound,
            &visibility,
            trusted_cognition_context,
            None,
            &|| None,
            "0123456789abcdef0123456789abcdef",
            Path::new("unused-identity-ledger.json"),
            &request,
        )
    }

    fn identity_payload(channel_account_id: &str) -> Value {
        json!({
            "ingress_domain": "native",
            "stable_endpoint": "native-default",
            "channel_account_id": channel_account_id,
        })
    }

    #[test]
    fn cognition_context_failure_records_only_request_bound_safe_evidence() {
        let gateway = Mutex::new(DesktopToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        ));
        let owner = "1".repeat(64);
        let workspace = "workspace-1";
        let visibility = personal_tool_visibility_with_permissions(
            &owner,
            Some(workspace),
            BTreeSet::new(),
            Some(BTreeSet::new()),
        );
        let cognition_reader = Mutex::new(None);
        let diagnostics = CognitionChainDiagnostics::default();
        let now = ipc::unix_time_ms().expect("clock");
        diagnostics
            .arm(&owner, workspace, "parent-context", now)
            .expect("arm context capture");
        let formal_gateway = Mutex::new(None);
        let outbound = Mutex::new(None);
        let trusted = native_transport_trusted("local-person", "session-1");
        let request = yichen_contracts::SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "parent-context".to_owned(),
            gateway_request_id: "gateway-context-secret".to_owned(),
            operation: XINGSHI_COGNITION_CONTEXT_OPERATION.to_owned(),
            payload: serde_json::to_value(native_cognition_request("local-person", "session-1"))
                .expect("context payload"),
        };

        assert_eq!(
            dispatch_host_gateway(
                &gateway,
                &cognition_reader,
                &diagnostics,
                &formal_gateway,
                &outbound,
                &visibility,
                Some(&trusted),
                None,
                &|| None,
                "0123456789abcdef0123456789abcdef",
                Path::new("unused-context-ledger.json"),
                &request,
            ),
            Err("xingshi.cognition.unavailable")
        );
        let evidence = diagnostics
            .read(
                &owner,
                workspace,
                "parent-context",
                ipc::unix_time_ms().expect("clock"),
            )
            .expect("context evidence");
        assert!(evidence.cognition_context.attempted);
        assert_eq!(evidence.cognition_context.trusted_binding_match, Some(true));
        assert_eq!(evidence.cognition_context.outcome, Some("failed"));
        assert_eq!(
            evidence.cognition_context.error_code,
            Some("xingshi.cognition.unavailable")
        );
        let serialized = serde_json::to_string(&evidence).expect("safe evidence");
        assert!(!serialized.contains("local-person"));
        assert!(!serialized.contains("gateway-context-secret"));
    }

    #[test]
    fn native_transport_scope_projects_to_one_strict_cognition_query_scope() {
        let transport = native_transport_trusted("local-person", "session-1");
        let cognition = canonical_cognition_query_context(&transport);
        assert_eq!(cognition.source_adapter, "yichen_native");
        assert_eq!(cognition.source_instance_id, "beichen-global");
        assert_eq!(cognition.actor_external_id, "local-person");
        assert_eq!(cognition.session_id, "conversation:session-1");
        assert!(
            validate_trusted_cognition_context(
                &native_cognition_request("local-person", "session-1"),
                Some(&cognition),
            )
            .is_ok()
        );
        assert_eq!(
            validate_trusted_cognition_context(
                &request("native.interaction.main", "local-person"),
                Some(&cognition),
            ),
            Err("xingshi.cognition.context_scope_mismatch")
        );
    }

    #[test]
    fn qq_transport_pins_one_canonical_cognition_scope_without_relaxing_boundaries() {
        for (transport_session, activity) in [
            ("qq:private:20002", "direct:20002"),
            ("qq:group:10001", "group:10001"),
        ] {
            let mut transport = trusted("napcat.qq.main", "20002");
            transport.session_id = transport_session.to_owned();
            let path = json!({"ingress_domain":"external_channel", "stable_endpoint":"qq:30003",
                "activity_scope":activity});
            bind_qq_cognition_channel_path(&mut transport, &path).unwrap();
            let canonical = canonical_cognition_query_context(&transport);
            let mut query = request("external_channel", "20002");
            query.source_instance_id = "qq:30003".to_owned();
            query.session_id = activity.to_owned();
            assert!(validate_trusted_cognition_context(&query, Some(&canonical)).is_ok());
            for field in ["adapter", "endpoint", "actor", "session"] {
                let mut forged = request("external_channel", "20002");
                forged.source_instance_id = query.source_instance_id.clone();
                forged.session_id = query.session_id.clone();
                match field {
                    "adapter" => forged.source_adapter = "yichen_native".to_owned(),
                    "endpoint" => forged.source_instance_id = "qq:other".to_owned(),
                    "actor" => forged.actor_external_id = "other".to_owned(),
                    _ => forged.session_id = "direct:other".to_owned(),
                }
                assert_eq!(validate_trusted_cognition_context(&forged, Some(&canonical)),
                    Err("xingshi.cognition.context_scope_mismatch"));
            }
            let mut wrong_activity = path.clone();
            wrong_activity["activity_scope"] = json!("direct:other");
            assert!(bind_qq_cognition_channel_path(&mut transport, &wrong_activity).is_err());
            for endpoint in ["qq:napcat-main", "qq:", "qq:0", "yichen_framework:30003"] {
                let mut wrong_endpoint = path.clone();
                wrong_endpoint["stable_endpoint"] = json!(endpoint);
                assert!(bind_qq_cognition_channel_path(&mut transport, &wrong_endpoint).is_err());
            }
            let mut wrong_adapter = trusted("native.interaction.main", "20002");
            wrong_adapter.session_id = transport_session.to_owned();
            assert!(bind_qq_cognition_channel_path(&mut wrong_adapter, &path).is_err());
            assert_eq!(transport.source_adapter, "napcat.qq.main");
            assert_eq!(transport.session_id, transport_session);
            let lookup = json!({"ingress_domain":"external_channel", "stable_endpoint":"qq:30003",
                "channel_account_id":"20002"});
            assert_eq!(dispatch_identity_request(lookup.clone(), Some(&transport)).unwrap(),
                json!({"status":"unavailable"}));
            let mut other_account = lookup;
            other_account["stable_endpoint"] = json!("qq:40004");
            assert_eq!(dispatch_identity_request(other_account, Some(&transport)),
                Err("xingshi.identity.context_scope_mismatch"));
        }
    }

    #[test]
    fn workbench_task_binding_keeps_transport_scope_and_owner_workspace() {
        let root = std::env::temp_dir().join(format!(
            "beichen-c-cognition-task-bind-{}-{}",
            std::process::id(),
            ipc::unix_time_ms().expect("clock")
        ));
        std::fs::create_dir_all(&root).expect("create task binding fixture");
        let marker = root.join("conversation-ledger.json");
        let gateway = Mutex::new(DesktopToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        ));
        let cognition_reader = Mutex::new(None);
        let formal_gateway = Mutex::new(None);
        let outbound = Mutex::new(None);
        let visibility = personal_tool_visibility_with_permissions(
            "person-a",
            Some("workspace-a"),
            BTreeSet::new(),
            Some(BTreeSet::new()),
        );
        let transport = native_transport_trusted("principal-a", "session-a");
        let request = yichen_contracts::SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "parent-task-bind".to_owned(),
            gateway_request_id: "gateway-task-bind".to_owned(),
            operation: "yichen.workbench.task_bind".to_owned(),
            payload: json!({
                "call_id": format!("call_{}", "a".repeat(32)),
                "owner_run_id": "run-owner",
                "logical_work_thread_ref": {"thread_id": "thread-a"},
                "task_summary": "Bound task",
                "display_name": "bound",
                "business_target_ref": null
            }),
        };
        dispatch_host_gateway(
            &gateway,
            &cognition_reader,
            &CognitionChainDiagnostics::default(),
            &formal_gateway,
            &outbound,
            &visibility,
            Some(&transport),
            Some(&transport),
            &|| None,
            "0123456789abcdef0123456789abcdef",
            &marker,
            &request,
        )
        .expect("bind task");

        let database = marker.with_file_name("workbench_deliveries.sqlite3");
        let store = crate::beichen_workbench_delivery::DeliveryStore::open_read_only(&database)
            .expect("open task binding");
        let (binding, execution) = store
            .get_binding_execution(
                "person-a",
                "workspace-a",
                &format!("batk_{}", "a".repeat(32)),
            )
            .expect("read task binding");
        assert!(execution.is_none());
        assert_eq!(binding.person_id, "person-a");
        assert_eq!(binding.workspace_id, "workspace-a");
        assert_eq!(
            binding.trusted_context,
            json!({
                "source_adapter": "native.interaction.main",
                "source_instance_id": "native-default",
                "actor_external_id": "principal-a",
                "session_id": "session-a"
            })
        );
        drop(store);
        std::fs::remove_dir_all(root).expect("remove task binding fixture");
    }

    #[test]
    fn detached_cognition_reader_returns_unavailable_without_setting_identity_lookup() {
        let trusted = trusted("native.interaction.main", "local-person");
        assert_eq!(
            dispatch_identity_request(identity_payload("local-person"), Some(&trusted))
                .expect("detached identity reader is a structured unavailable response"),
            json!({"status": "unavailable"})
        );
        assert!(trusted_identity_lookup(&trusted).is_err());
    }

    #[test]
    fn identity_resolution_still_rejects_invalid_payload_and_scope_mismatch() {
        let trusted = trusted("native.interaction.main", "local-person");
        assert_eq!(
            dispatch_identity_request(
                json!({
                    "ingress_domain": "native",
                    "channel_account_id": "local-person",
                }),
                Some(&trusted),
            ),
            Err("xingshi.identity.invalid_request")
        );
        assert_eq!(
            dispatch_identity_request(identity_payload("other-person"), Some(&trusted)),
            Err("xingshi.identity.context_scope_mismatch")
        );
        assert_eq!(
            dispatch_identity_request(identity_payload("local-person"), None),
            Err("xingshi.identity.context_scope_unavailable")
        );
    }

    #[test]
    fn same_owner_can_resolve_distinct_channels_and_contacts_from_current_context() {
        assert!(
            validate_trusted_cognition_context(
                &request("napcat.qq.main", "qq-100"),
                Some(&trusted("napcat.qq.main", "qq-100")),
            )
            .is_ok()
        );
        assert!(
            validate_trusted_cognition_context(
                &request("native.interaction.main", "local-person"),
                Some(&trusted("native.interaction.main", "local-person")),
            )
            .is_ok()
        );
        assert!(
            validate_trusted_cognition_context(
                &request("napcat.qq.main", "qq-200"),
                Some(&trusted("napcat.qq.main", "qq-200")),
            )
            .is_ok()
        );
    }

    #[test]
    fn framework_identity_resolution_cannot_substitute_native_or_other_workspace() {
        let trusted = TrustedCognitionContext::new(
            "yichen_framework".to_owned(),
            "source-workspace".to_owned(),
            "same-member".to_owned(),
            "thread-1".to_owned(),
        );
        let valid = json!({
            "ingress_domain": "external_channel",
            "stable_endpoint": "yichen_framework:source-workspace",
            "channel_account_id": "same-member",
        });
        assert_eq!(
            dispatch_identity_request(valid.clone(), Some(&trusted)).unwrap(),
            json!({"status":"unavailable"})
        );
        for (domain, endpoint) in [
            ("yichen_native", "beichen-global"),
            ("external_channel", "yichen_framework:other-workspace"),
            ("external_channel", "qq:source-workspace"),
        ] {
            let mut forged = valid.clone();
            forged["ingress_domain"] = json!(domain);
            forged["stable_endpoint"] = json!(endpoint);
            assert_eq!(
                dispatch_identity_request(forged, Some(&trusted)),
                Err("xingshi.identity.context_scope_mismatch")
            );
        }
    }

    #[test]
    fn qq_identity_scope_requires_the_real_connector_and_keeps_its_message_endpoint() {
        let qq = trusted("napcat.qq.main", "20002");
        let payload = json!({"ingress_domain":"external_channel", "stable_endpoint":"qq:30003",
            "channel_account_id":"20002"});
        assert_eq!(dispatch_identity_request(payload.clone(), Some(&qq)).unwrap(),
            json!({"status":"unavailable"}));
        for adapter in ["custom.qq", "qq", "onebot", "native.interaction.main"] {
            assert_eq!(dispatch_identity_request(payload.clone(), Some(&trusted(adapter, "20002"))),
                Err("xingshi.identity.context_scope_mismatch"));
        }
        for endpoint in ["qq", "beichen-global", "yichen_framework:source"] {
            let mut forged = payload.clone();
            forged["stable_endpoint"] = json!(endpoint);
            assert_eq!(dispatch_identity_request(forged, Some(&qq)),
                Err("xingshi.identity.context_scope_mismatch"));
        }
    }

    #[test]
    fn forged_adapter_contact_or_session_cannot_change_the_trusted_lookup_scope() {
        let trusted = trusted("napcat.qq.main", "qq-100");
        for forged in [
            request("teams.main", "qq-100"),
            request("napcat.qq.main", "qq-999"),
            XingshiCognitionContextRequest {
                session_id: "other-session".to_owned(),
                ..request("napcat.qq.main", "qq-100")
            },
        ] {
            assert_eq!(
                validate_trusted_cognition_context(&forged, Some(&trusted)),
                Err("xingshi.cognition.context_scope_mismatch")
            );
        }
        assert_eq!(
            validate_trusted_cognition_context(&request("napcat.qq.main", "qq-100"), None),
            Err("xingshi.cognition.context_scope_unavailable")
        );
    }

    #[test]
    fn provider_identity_components_accept_unicode_email_and_colon_forms() {
        for actor_external_id in [
            "person@example.com",
            "@alice:matrix.example",
            "Slack:U0123ABC",
            "用户-甲",
        ] {
            assert!(
                validate_trusted_cognition_context(
                    &request("matrix.main", actor_external_id),
                    Some(&trusted("matrix.main", actor_external_id)),
                )
                .is_ok()
            );
        }
        let exact_2_048_bytes = format!("{}ab", "界".repeat(682));
        assert_eq!(exact_2_048_bytes.len(), 2_048);
        assert!(
            validate_trusted_cognition_context(
                &request("matrix.main", &exact_2_048_bytes),
                Some(&trusted("matrix.main", &exact_2_048_bytes)),
            )
            .is_ok()
        );
    }

    #[test]
    fn provider_identity_components_reject_oversized_and_control_text() {
        for actor_external_id in [
            "x".repeat(2_049),
            "actor\0id".to_owned(),
            "actor\nid".to_owned(),
        ] {
            assert_eq!(
                validate_trusted_cognition_context(
                    &request("matrix.main", &actor_external_id),
                    Some(&trusted("matrix.main", &actor_external_id)),
                ),
                Err("xingshi.cognition.invalid_request")
            );
        }
        for adapter in ["/source", ".source", "来源", "source/main"] {
            assert_eq!(
                validate_trusted_cognition_context(
                    &request(adapter, "actor"),
                    Some(&trusted(adapter, "actor")),
                ),
                Err("xingshi.cognition.invalid_request")
            );
        }
    }

    #[test]
    fn governance_payloads_reject_untrusted_extra_fields() {
        let project = json!({
            "permission_group_id": "PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP",
            "canonical_subject_id": "PID_01",
        });
        assert!(serde_json::from_value::<GovernanceProjectGatewayRequest>(project).is_ok());
        assert!(
            serde_json::from_value::<GovernanceProjectGatewayRequest>(json!({
                "permission_group_id": "PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP",
                "canonical_subject_id": "PID_01",
                "allowed": true,
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<GovernanceAuthorizeCurrentGatewayRequest>(json!({
                "person_id": "PID_01",
                "permission": "workspace.write",
                "group_id": "PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W",
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<GovernanceAuthorizeBeichenGatewayRequest>(json!({
                "permission": "process.control",
            }))
            .is_ok()
        );
        assert!(
            serde_json::from_value::<GovernanceAuthorizeBeichenGatewayRequest>(json!({
                "permission": "process.control",
                "person_id": "PID_01",
            }))
            .is_err()
        );
    }

    #[test]
    fn trusted_identity_lookup_is_shared_only_inside_one_trusted_context() {
        let context = trusted("napcat.qq.main", "qq-100");
        let same_authority = context.clone();
        *context
            .identity_lookup
            .lock()
            .expect("identity lookup lock") = Some(TrustedIdentityLookup {
            ingress_domain: "external_channel".to_owned(),
            stable_endpoint: "qq:200".to_owned(),
            channel_account_id: "qq-100".to_owned(),
            native_server_basis: None,
            native_pdi_basis: None,
        });
        assert_eq!(
            trusted_identity_lookup(&same_authority)
                .expect("same authority keeps exact lookup")
                .stable_endpoint,
            "qq:200"
        );
        assert!(trusted_identity_lookup(&trusted("napcat.qq.main", "qq-100")).is_err());
    }

    #[test]
    fn current_governance_person_is_resolved_from_exact_trusted_lookup() {
        let context = trusted("napcat.qq.main", "qq-100");
        assert_eq!(
            resolve_current_governance_person_id(None, "db-workspace", |_| panic!("no lookup")),
            Err("beichen.governance.context_scope_unavailable")
        );
        assert_eq!(
            resolve_current_governance_person_id(Some(&context), "db-workspace", |_| {
                panic!("no lookup")
            }),
            Err("beichen.governance.identity_unresolved")
        );
        *context
            .identity_lookup
            .lock()
            .expect("identity lookup lock") = Some(TrustedIdentityLookup {
            ingress_domain: "external_channel".to_owned(),
            stable_endpoint: "qq:200".to_owned(),
            channel_account_id: "qq-100".to_owned(),
            native_server_basis: None,
            native_pdi_basis: None,
        });
        let resolved =
            resolve_current_governance_person_id(Some(&context), "db-workspace", |lookup| {
                assert_eq!(lookup.workspace_id, "db-workspace");
                assert_eq!(lookup.ingress_domain, "external_channel");
                assert_eq!(lookup.stable_endpoint, "qq:200");
                assert_eq!(lookup.channel_account_id, "qq-100");
                Ok(Some("PID_current_speaker".to_owned()))
            });
        assert_eq!(resolved, Ok("PID_current_speaker".to_owned()));
        assert_eq!(
            resolve_current_governance_person_id(Some(&context), "db-workspace", |_| Ok(None)),
            Err("beichen.governance.identity_unresolved")
        );
        assert_eq!(
            resolve_current_governance_person_id(Some(&context), "db-workspace", |_| {
                Err("beichen.governance.unavailable")
            }),
            Err("beichen.governance.unavailable")
        );
    }

    #[test]
    fn governance_candidate_failure_only_discloses_safe_field_codes() {
        for code in [
            "beichen.governance.base_revision_mismatch",
            "beichen.governance.candidate_input_invalid.work_modes.1.prompt.string_too_long",
            "beichen.governance.candidate_input_invalid.appearance.ai_name.string_too_short",
        ] {
            assert_eq!(safe_governance_candidate_failure(code), code);
        }
        for code in [
            "private database detail",
            "beichen.governance.candidate_input_invalid.password.string_too_short",
            "beichen.governance.candidate_input_invalid.work_modes.1.prompt.secret_detail",
        ] {
            assert_eq!(
                safe_governance_candidate_failure(code),
                "beichen.governance.candidate_owner_unavailable"
            );
        }
    }
}

fn map_error(error: &yichen_beichen_sidecar::BeichenSidecarError) -> &'static str {
    match error.kind() {
        BeichenSidecarErrorKind::InvalidProfile => "beichen.profile_invalid",
        BeichenSidecarErrorKind::InvalidPath => "beichen.path_invalid",
        BeichenSidecarErrorKind::InvalidStartupArgument => "beichen.startup_argument_invalid",
        // Durable callback routes remain an internal implementation detail;
        // route registration failures still collapse to the public protocol code.
        BeichenSidecarErrorKind::InvalidHostRequestRoute
        | BeichenSidecarErrorKind::HostRequestRouteAlreadyRegistered
        | BeichenSidecarErrorKind::HostRequestRouteLimitExceeded => "beichen.protocol_failed",
        BeichenSidecarErrorKind::RuntimeUnavailable => "beichen.runtime_unavailable",
        BeichenSidecarErrorKind::DataRootUnavailable => "beichen.data_root_unavailable",
        BeichenSidecarErrorKind::RandomUnavailable => "beichen.random_unavailable",
        BeichenSidecarErrorKind::StartupFailed => "beichen.startup_failed",
        BeichenSidecarErrorKind::ProcessContainmentFailed => "beichen.process_containment_failed",
        BeichenSidecarErrorKind::NotRunning => "beichen.not_running",
        BeichenSidecarErrorKind::AuthenticationFailed => "beichen.authentication_failed",
        BeichenSidecarErrorKind::ProtocolFailed => "beichen.protocol_failed",
        BeichenSidecarErrorKind::ProtocolTimedOut
        | BeichenSidecarErrorKind::HealthCheckTimedOut => "beichen.protocol_timed_out",
        BeichenSidecarErrorKind::ProtocolDisconnected => "beichen.protocol_disconnected",
        BeichenSidecarErrorKind::ProtocolFrameTooLarge => "beichen.protocol_frame_too_large",
        BeichenSidecarErrorKind::HealthCheckFailed => "beichen.health_failed",
        BeichenSidecarErrorKind::BootstrapProtocolMismatch => "beichen.bootstrap_protocol_mismatch",
        BeichenSidecarErrorKind::BootstrapStateInvalid => "beichen.bootstrap_state_invalid",
        BeichenSidecarErrorKind::BootstrapControlUnavailable => {
            "beichen.bootstrap_control_unavailable"
        }
        BeichenSidecarErrorKind::BootstrapControlInvalidState => {
            "beichen.bootstrap_control_invalid_state"
        }
        BeichenSidecarErrorKind::BootstrapControlRejected => "beichen.bootstrap_control_rejected",
        BeichenSidecarErrorKind::BootstrapControlProtocolInvalid => {
            "beichen.bootstrap_control_protocol_invalid"
        }
        BeichenSidecarErrorKind::ReservedOperation => "beichen.protocol_failed",
        BeichenSidecarErrorKind::RuntimeNotReady => "beichen.not_ready",
        BeichenSidecarErrorKind::RequestCancelled => "beichen.request_cancelled",
        BeichenSidecarErrorKind::RequestFailed => "beichen.request_failed",
        BeichenSidecarErrorKind::RequestTimedOut => "beichen.request_timed_out",
        BeichenSidecarErrorKind::ShutdownFailed => "beichen.shutdown_failed",
        BeichenSidecarErrorKind::ShutdownTimedOut => "beichen.shutdown_timed_out",
        BeichenSidecarErrorKind::ProcessIdMismatch => "beichen.process_id_mismatch",
    }
}

fn channel_owner_failure(error: &yichen_beichen_sidecar::BeichenSidecarError) -> &'static str {
    const SAFE: &[&str] = &[
        "beichen.channels.request_invalid", "beichen.channels.management_unavailable",
        "beichen.channels.configuration_unavailable", "beichen.channels.idempotency_conflict",
        "beichen.channels.revision_conflict", "beichen.channels.credential_conflict",
        "beichen.channels.credential_invalid", "beichen.channels.credential_not_supported",
        "beichen.channels.system_channel_read_only", "beichen.channels.catalog_limit",
        "beichen.channels.channel_not_found", "beichen.channels.channel_invalid",
        "beichen.channels.channel_operation_unsupported", "beichen.channels.result_unknown",
        "hub.search.invalid_request", "hub.search.revision_conflict",
        "hub.search.configuration_invalid", "hub.search.configuration_write_failed",
        "hub.search.channel_in_use", "hub.search.channel_unavailable", "hub.search.result_unknown",
    ];
    if let Some(code) = SAFE.iter().copied().find(|code| error.failure_code() == Some(*code)) {
        return code;
    }
    match error.kind() {
        BeichenSidecarErrorKind::ProtocolDisconnected | BeichenSidecarErrorKind::ProtocolFailed
        | BeichenSidecarErrorKind::ProtocolTimedOut | BeichenSidecarErrorKind::NotRunning => "beichen.channels.result_unknown",
        _ => map_error(error),
    }
}

fn stable_request_error_code(error: &yichen_beichen_sidecar::BeichenSidecarError) -> String {
    error
        .failure_code()
        .filter(|code| valid_sidecar_failure_code(code))
        .unwrap_or_else(|| map_error(error))
        .to_owned()
}

fn valid_sidecar_failure_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 128
        && code.split('.').count() >= 2
        && code.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_')
        })
}

fn cognition_recovery_diagnostic_error_code(error: XingshiFormalSidecarFailure) -> String {
    if valid_sidecar_failure_code(&error.code) {
        error.code
    } else {
        error.stable_code().to_owned()
    }
}

fn xingshi_notice_failure_code(error: XingshiFormalSidecarFailure) -> &'static str {
    const NOTICE_CODES: &[&str] = &[
        "beichen.xingshi.notice_invalid", "beichen.xingshi.notice_not_accepted",
        "beichen.xingshi.notice_delivery_failed", "beichen.xingshi.boundary_scope_invalid",
        "beichen.xingshi.boundary_history_unavailable", "beichen.xingshi.boundary_frozen_history_missing",
        "beichen.xingshi.boundary_identity_conflict", "beichen.xingshi.boundary_invalid",
        "beichen.xingshi.boundary_receipt_invalid", "beichen.xingshi.boundary_start_missing",
        "beichen.xingshi.boundary_store_corrupt", "beichen.xingshi.boundary_store_full",
        "beichen.xingshi.boundary_store_read_failed", "beichen.xingshi.boundary_store_unavailable",
        "beichen.xingshi.boundary_store_write_failed",
    ];
    NOTICE_CODES.iter().copied().find(|code| *code == error.code)
        .unwrap_or_else(|| error.stable_code())
}

#[cfg(test)]
pub(crate) mod debug_health_bridge_test_support {
    use super::*;

    pub(crate) fn decode(
        request: &XingshiFormalHealthUpdateRequest,
        value: serde_json::Value,
    ) -> Result<Option<XingshiFormalDebugSettings>, &'static str> {
        let response: XingshiFormalHealthUpdateResponse = serde_json::from_value(value)
            .map_err(|_| "xingshi.formal.health_response_invalid")?;
        validate_xingshi_formal_health_update_response(request, &response)?;
        Ok(parse_xingshi_formal_debug_settings(response.debug_channel))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;
    use yichen_components::{JOURNAL_CONTENT_PATCH_TOOL_ID, JOURNAL_CONTENT_TOOLS_PACKAGE_ID};
    use yichen_contracts::{
        COMPONENT_CONTENT_CONTRACT_VERSION, CommandEnvelope, CommandOutcome,
        ComponentContentDocument, ComponentContentGetRequest, ComponentContentPublishRequest,
        ComponentInstanceCreateRequest, SidecarHostRequest, SidecarStreamEventKind, TraceContext,
        YichenToolCallStatus,
        YichenToolGatewayDescribeRequest, YichenToolGatewayInvokeRequest,
        YichenToolGatewayPrepareRequest, YichenToolGatewaySearchRequest,
        YichenToolPreparationStatus,
    };

    use yichen_files::ControlledFileRegistry;
    use yichen_resource::{
        RESOURCE_CREDENTIAL_READ_TOOL_ID, ResourceLocationCache, ResourceToolService,
    };

    use super::*;
    use crate::component_host::{COMPONENT_INSTANCE_CREATE_COMMAND, DesktopComponentState};

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn bc01_runtime_incident_preserves_real_revalidation_and_legacy_request_timeout_causes() {
        for code in [
            "beichen.request_timed_out",
            "beichen.ordinary_slots_stalled",
            "beichen.protocol_failed",
            "beichen.protocol_timed_out",
            "beichen.protocol_disconnected",
            "beichen.process_exited",
        ] {
            assert_eq!(
                runtime_supervision_diagnostic(
                    Some(code),
                    Some("beichen.health_failed"),
                    Some("beichen.previous_health_snapshot"),
                ),
                Some(code)
            );
        }
        assert_eq!(
            runtime_supervision_diagnostic(
                Some("beichen.health_failed"),
                Some("beichen.health_failed"),
                Some("beichen.bootstrap_database_unavailable"),
            ),
            Some("beichen.bootstrap_database_unavailable"),
        );
        assert_eq!(
            runtime_supervision_diagnostic(Some("untrusted.exit_text"), None, Some("private path")),
            Some("beichen.health_failed"),
        );
    }

    #[test]
    fn bc01_dispatched_beichen_timeout_cannot_be_replayed_via_retry_metadata() {
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");
        for retryable in [None, Some(false)] {
            let failure = beichen_dependency_error(
                &trace,
                "beichen.request_timed_out",
                ordinary_beichen_request_retryability(BeichenSidecarErrorKind::RequestTimedOut, retryable),
            );
            assert_eq!(failure.code, "beichen.request_timed_out");
            assert_eq!(failure.category, ErrorCategory::DependencyUnavailable);
            assert_eq!(failure.retryability, Retryability::Never);
            assert!(failure.validate().is_ok());
        }
        assert_eq!(ordinary_beichen_request_retryability(
            BeichenSidecarErrorKind::RequestFailed, Some(false)), Retryability::Never);
        assert_eq!(ordinary_beichen_request_retryability(
            BeichenSidecarErrorKind::RequestFailed, Some(true)), Retryability::Automatic);
    }

    #[test]
    fn long_agent_request_timeout_uses_sidecar_reported_active_budget() {
        assert_eq!(
            beichen_agent_request_timeout_from_health(&json!({
                "agent_max_active_seconds": 86_400.0
            })),
            Ok(Duration::from_secs(86_405))
        );
        assert_eq!(
            beichen_agent_request_timeout_from_health(&json!({})),
            Err("beichen.agent_deadline_unavailable")
        );
    }

    #[test]
    fn formal_budget_lookup_preserves_submit_active_state_failures() {
        let identity_not_bound =
            validate_xingshi_formal_active_state(false, false, false, false).expect_err("expected an error in test formal budget lookup preserves submit active state failures");
        assert_eq!(identity_not_bound.code, "beichen.identity_not_bound");
        assert!(!identity_not_bound.retryable);
        assert_eq!(identity_not_bound.retry_after_ms, None);

        for failure in [
            validate_xingshi_formal_active_state(true, false, false, false).expect_err("expected an error in test formal budget lookup preserves submit active state failures"),
            validate_xingshi_formal_active_state(true, true, false, false).expect_err("expected an error in test formal budget lookup preserves submit active state failures"),
            validate_xingshi_formal_active_state(true, true, true, true).expect_err("expected an error in test formal budget lookup preserves submit active state failures"),
        ] {
            assert_eq!(failure.code, "beichen.not_running");
            assert!(failure.retryable);
            assert_eq!(failure.retry_after_ms, Some(30_000));
        }
        assert!(validate_xingshi_formal_active_state(true, true, true, false).is_ok());
    }

    #[test]
    fn runtime_crash_capture_maps_process_and_bootstrap_diagnostics_with_bounded_stderr() {
        let stderr = format!("prefix:{}", "界".repeat(8_000));
        let process_diagnostic = ManagedSidecarProcessDiagnostic {
            exit_code: Some(17),
            stderr_total_bytes: 48_000,
            stderr_truncated: true,
            stderr_tail: Some(stderr),
            stderr_kind: Some("structured_json".to_owned()),
            error_code: Some("beichen.bootstrap_failed".to_owned()),
            stage: Some("database".to_owned()),
            exception_type: Some("RuntimeError".to_owned()),
            frame_owner: None,
            frame_function: None,
            frame_line: None,
            errno: Some(5),
            winerror: Some(32),
            sqlite_errorcode: Some(10),
            sqlite_errorname: Some("SQLITE_IOERR".to_owned()),
            start_component: Some("postgres".to_owned()),
        };
        let last_exit = yichen_runtime::ExitObservation {
            cause: ExitCause::ExitCode,
            exit_code: Some(17),
            observed_at_ms: 123,
            diagnostic_code: Some("beichen.process_exited".to_owned()),
        };

        let record = beichen_crash_error_record(
            "person-a",
            2,
            3,
            DesktopBeichenLifecycle::NormalReady,
            false,
            4,
            ProcessPhase::RestartBackoff,
            ManagedSidecarReadiness::Failed,
            "beichen.process_exited",
            Some(&last_exit),
            Some(&process_diagnostic),
            Some("normal_ready"),
            Some("runtime"),
            Some(8),
            Some("runtime_ready"),
            Some(9),
        );

        assert_eq!(record.person_id, "person-a");
        assert_eq!(record.desktop_lifecycle, "normal_ready");
        assert_eq!(record.managed_phase, "restart_backoff");
        assert_eq!(record.managed_readiness, "failed");
        assert_eq!(
            record.last_exit.as_ref().map(|exit| exit.cause.as_str()),
            Some("exit_code")
        );
        let captured = record.process_diagnostic.expect("process diagnostic");
        assert_eq!(captured.winerror, Some(32));
        assert_eq!(captured.start_component.as_deref(), Some("postgres"));
        assert!(
            captured
                .stderr_tail
                .as_ref()
                .is_some_and(|tail| tail.len() <= MAX_BEICHEN_CRASH_STDERR_BYTES)
        );
        assert_eq!(record.bootstrap.component.as_deref(), Some("runtime"));
        assert_eq!(record.bootstrap.supervised_progress_sequence, Some(9));
    }

    #[test]
    fn formal_submit_has_no_legacy_relationship_transfer_channel() {
        let source = include_str!("beichen.rs");
        let body = source
            .split_once("pub(crate) fn xingshi_formal_submit(")
            .expect("formal submit bridge")
            .1
            .split_once("pub(crate) fn xingshi_formal_poll(")
            .expect("next formal bridge method")
            .0;

        assert!(!body.contains("related_relationship_bundle"));
        assert!(body.contains("externalize_formal_submit_materials("));
        let transfer = source.split_once("fn externalize_formal_submit_materials(")
            .expect("formal material transfer").1.split_once("#[derive(Default)]")
            .expect("next declaration").0;
        assert!(transfer.contains("format!(\"{field}_artifact\")"));
        assert!(transfer.contains("(\"formal_table_rows\", \"formal_table_rows\")"));
        assert!(transfer.contains("(\"relationship_subjects\", \"relationship_subjects\")"));
    }

    #[test]
    fn formal_target_transfer_roundtrip_preserves_material_hash_and_inline_journal() {
        let original = json!({
            "run_id": "formal-target-transfer-test",
            "formal_table_rows": {"events": (0..10_001)
                .map(|index| json!({"record_id": format!("event-{index}"), "revision": 1}))
                .collect::<Vec<_>>()},
            "relationship_subjects": {"subjects": [{"names": ["\u{4e2d}\u{6587}"],
                "current_values": {"temporary_notes": "\\\"\n\u{4e2d}".repeat(12_000)}}]},
            "target_journal_binding": {"journal_id": "original-journal", "expected_revision": 9},
        });
        let mut uploads = std::collections::BTreeMap::new();
        let wire = externalize_formal_submit_materials(original.clone(), |kind, value| {
            let bytes = serde_json::to_vec(value).expect("transfer bytes");
            let hash = format!("{:x}", Sha256::digest(&bytes));
            let descriptor = SidecarFormalArtifactDescriptor {
                schema_version: 1,
                artifact_ref: format!("xingshi-formal-transfer:{kind}:{hash}"),
                artifact_kind: kind.to_owned(), artifact_sha256: hash,
                total_bytes: bytes.len() as u64, content_type: "application/json".to_owned(),
            };
            uploads.insert(kind.to_owned(), bytes);
            Ok(descriptor)
        }).expect("externalize target materials");
        assert!(wire.get("formal_table_rows").is_none());
        assert!(wire.get("relationship_subjects").is_none());
        assert_eq!(wire["target_journal_binding"], original["target_journal_binding"]);
        assert_eq!(uploads.len(), 2);
        let mut materialized = wire;
        for field in ["formal_table_rows", "relationship_subjects"] {
            let descriptor: SidecarFormalArtifactDescriptor = serde_json::from_value(
                materialized.as_object_mut().expect("wire object")
                    .remove(&format!("{field}_artifact")).expect("artifact descriptor"),
            ).expect("strict descriptor");
            let bytes = &uploads[field];
            assert_eq!(descriptor.artifact_kind, field);
            assert_eq!(descriptor.total_bytes, bytes.len() as u64);
            assert_eq!(descriptor.artifact_sha256, format!("{:x}", Sha256::digest(bytes)));
            materialized[field] = serde_json::from_slice(bytes).expect("materialized transfer");
        }
        assert_eq!(materialized, original);
        assert_eq!(
            format!("{:x}", Sha256::digest(serde_json::to_vec(&materialized).expect("materialized bytes"))),
            format!("{:x}", Sha256::digest(serde_json::to_vec(&original).expect("original bytes"))),
        );
    }

    #[test]
    fn formal_failure_diagnostic_uses_only_the_nonstarting_read_exchange() {
        let source = include_str!("beichen.rs");
        let body = source
            .split_once("pub(crate) fn xingshi_formal_failure_diagnostic(")
            .expect("failure diagnostic bridge")
            .1
            .split_once("pub(crate) fn xingshi_formal_cancel(")
            .expect("next formal bridge method")
            .0;
        assert!(body.contains("exchange_xingshi_formal_read_diagnostics"));
        assert!(!body.contains("exchange_xingshi_formal_structured"));
        assert!(!body.contains("release_xingshi_formal_host_authority"));
    }

    #[test]
    fn task_bound_cognition_host_context_accepts_only_the_current_canonical_step() {
        let context = TrustedFormalTaskHostContext {
            formal_run_id: "run-1".to_owned(),
            formal_step_id: "03-daily-cognition-and-temporary-knowledge".to_owned(),
            source_manifest_sha256: "a".repeat(64),
            task_kind: "daily_cognition_and_temporary_knowledge".to_owned(),
        };
        let payload = json!({
            "schema_version": 1,
            "formal_run_id": "run-1",
            "formal_step_id": "03-daily-cognition-and-temporary-knowledge",
            "source_manifest_sha256": "a".repeat(64),
        });
        context
            .validate_cognition_prepare(&payload)
            .expect("matching frozen task binding");
        let mut wrong_step = payload;
        wrong_step["formal_step_id"] = Value::String("04-legacy-cognition".to_owned());
        assert_eq!(
            context.validate_cognition_prepare(&wrong_step),
            Err("xingshi.formal.task_bound_cognition_scope_mismatch")
        );
    }

    #[test]
    fn formal_host_gateway_submit_route_keeps_task_bound_cognition_inside_one_agent_run() {
        let source = include_str!("beichen.rs");
        let body = source
            .split_once("fn exchange_xingshi_formal_submit_with_host_gateway(")
            .expect("formal submit host gateway")
            .1
            .split_once("fn release_xingshi_formal_host_authority(")
            .expect("authority release")
            .0;
        assert!(body.contains("XINGSHI_FORMAL_TASK_BOUND_COGNITION_PREPARE_OPERATION"));
        assert!(body.contains("host_request.parent_request_id != expected_parent_request_id"));
        assert!(body.contains("validate_cognition_prepare(&host_request.payload)"));
        assert!(body.contains("prepare_task_bound_cognition("));
        assert!(body.contains("xingshi_formal_personal_workspace_id("));
        assert!(body.contains("Some(&personal_workspace_id)"));
        assert!(!body.contains("Some(workspace_id)"));
        assert!(body.contains("formal_workspace_id = personal_workspace_id.to_owned()"));
        assert!(body.contains("&formal_workspace_id"));
        assert!(!body.contains("formal_workspace_id = workspace_id.to_owned()"));
    }

    #[test]
    fn formal_host_gateway_maps_database_scope_to_bound_personal_workspace() {
        assert_eq!(
            validated_formal_personal_workspace_id(
                "person-1",
                "workspace-personal-1",
                "workspace-database-1",
                "person-1",
                "workspace-database-1",
            ),
            Ok("workspace-personal-1")
        );
        assert_eq!(
            validated_formal_personal_workspace_id(
                "person-1",
                "workspace-personal-1",
                "workspace-database-1",
                "person-2",
                "workspace-database-1",
            ),
            Err("xingshi.formal.gateway_scope_mismatch")
        );
        assert_eq!(
            validated_formal_personal_workspace_id(
                "person-1",
                "workspace-personal-1",
                "workspace-database-1",
                "person-1",
                "workspace-database-2",
            ),
            Err("xingshi.formal.gateway_scope_mismatch")
        );
    }

    #[test]
    fn xingshi_content_time_requires_a_real_zoned_timestamp() {
        assert_eq!(
            parse_xingshi_content_time("2026-08-30T02:03:04.005+08:00"),
            Ok(1_788_026_584_005)
        );
        assert!(parse_xingshi_content_time("2026-08-30 02:03:04").is_err());
    }

    #[test]
    fn xingshi_business_validation_returns_only_static_field_codes() {
        for (stage, suffix) in [
            ("payload", "payload"),
            ("source_refs", "source_refs"),
            ("payload.content", "content"),
            ("payload.occurred_week", "occurred_week"),
            ("payload.period", "period"),
            (
                "payload.objective_identity_attributes",
                "identity_attributes",
            ),
            ("payload.channel_identities", "channel_identities"),
            ("payload.person_relationships", "person_relationships"),
            ("payload.notes", "notes"),
            ("payload.title", "title"),
            ("payload.summary", "summary"),
            ("payload.classification_basis", "classification_basis"),
            ("payload.temporary_notes", "temporary_notes"),
            ("payload.long_term_summary", "long_term_summary"),
            ("payload.short_summary", "short_summary"),
        ] {
            assert_eq!(
                xingshi_business_validation_code(Some(stage)),
                format!("xingshi.business.invalid_{suffix}")
            );
        }
        for stage in [
            None,
            Some("SELECT private_data"),
            Some("payload.private_user_key"),
        ] {
            assert_eq!(
                xingshi_business_validation_code(stage),
                "xingshi.business.invalid_request"
            );
        }
    }

    #[test]
    fn formal_transfer_read_chunk_uses_the_sidecar_next_start_byte_field() {
        let value = json!({
            "schema_version": 1,
            "artifact_ref": "xingshi-formal-transfer:formal_output:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "artifact_kind": "formal_output",
            "artifact_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "content_type": "application/json",
            "total_bytes": 16,
            "chunk_start_byte": 0,
            "chunk_end_byte_exclusive": 8,
            "chunk_base64": "e30=",
            "chunk_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "next_start_byte": 8,
        });

        let decoded: XingshiFormalArtifactReadChunkResult =
            serde_json::from_value(value).expect("decode current sidecar chunk contract");
        assert_eq!(decoded.next_start_byte, Some(8));
    }

    #[test]
    fn formal_debug_settings_are_strict_but_independent_of_health() {
        let valid = serde_json::json!({
            "schema_version": 1, "settings_revision": 7, "details_enabled": true
        });
        assert_eq!(parse_xingshi_formal_debug_settings(Some(valid.clone())), Some(XingshiFormalDebugSettings {
            schema_version: 1, settings_revision: 7, details_enabled: true
        }));
        for value in [
            serde_json::json!(null),
            serde_json::json!({"schema_version": 2, "settings_revision": 7, "details_enabled": true}),
            serde_json::json!({"schema_version": 1, "settings_revision": -1, "details_enabled": true}),
            serde_json::json!({"schema_version": 1, "settings_revision": 7, "details_enabled": "true"}),
            serde_json::json!({"schema_version": 1, "settings_revision": 7, "details_enabled": true, "body": "private"}),
        ] {
            assert_eq!(parse_xingshi_formal_debug_settings(Some(value)), None);
        }
        assert_eq!(parse_xingshi_formal_debug_settings(None), None);
    }

    #[test]
    fn formal_debug_health_extension_preserves_legacy_wire_and_health_strictness() {
        let request = XingshiFormalHealthUpdateRequest {
            schema_version: 1,
            reporter_id: "yichen.desktop.xingshi_formal".to_owned(),
            observed_at_unix_ms: 1,
            ttl_seconds: 60,
            runtime_ready: true,
            worker_alive: true,
            scheduler_alive: true,
            postgres_ready: true,
            analysis_ready: true,
            backup_ready: true,
            analysis_tasks_ready: true,
            runtime_status: XingshiFormalComponentStatus::Healthy,
            worker_status: XingshiFormalComponentStatus::Healthy,
            scheduler_status: XingshiFormalComponentStatus::Healthy,
            postgres_status: XingshiFormalComponentStatus::Healthy,
            analysis_status: XingshiFormalComponentStatus::Healthy,
            message: None,
            debug_channel: None,
        };
        assert!(serde_json::to_value(&request).unwrap().get("debug_channel").is_none());
        let value = serde_json::json!({
            "schema_version": 1, "accepted": true,
            "reporter_id": request.reporter_id, "observed_at_unix_ms": 1,
            "received_at_unix_ms": 1, "expires_at_unix_ms": 60001,
            "health": {
                "status": "healthy", "runtime_ready": true, "worker_alive": true,
                "scheduler_alive": true, "postgres_ready": true, "analysis_ready": true,
                "backup_ready": true, "analysis_tasks_ready": true,
                "binding_status": "ready", "completion_semantics": "formal_business_receipt",
                "message": null, "reporter_id": request.reporter_id,
                "observed_at_unix_ms": 1, "received_at_unix_ms": 1,
                "expires_at_unix_ms": 60001, "ttl_seconds": 60, "stale": false,
                "component_status": {"runtime": "healthy", "worker": "healthy",
                    "scheduler": "healthy", "postgres": "healthy", "analysis": "healthy"}
            }
        });
        let legacy: XingshiFormalHealthUpdateResponse = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(validate_xingshi_formal_health_update_response(&request, &legacy), Ok(()));
        assert_eq!(legacy.debug_channel, None);
        let mut malformed_extension = value.clone();
        malformed_extension["debug_channel"] = serde_json::json!({"details_enabled": "invalid"});
        let malformed: XingshiFormalHealthUpdateResponse = serde_json::from_value(malformed_extension).unwrap();
        assert_eq!(validate_xingshi_formal_health_update_response(&request, &malformed), Ok(()));
        assert_eq!(parse_xingshi_formal_debug_settings(malformed.debug_channel), None);
        let mut unknown = value;
        unknown["unrecognized_health_field"] = serde_json::json!(true);
        assert!(serde_json::from_value::<XingshiFormalHealthUpdateResponse>(unknown).is_err());
        let mut invalid_health = legacy;
        invalid_health.health.worker_alive = false;
        assert_eq!(validate_xingshi_formal_health_update_response(&request, &invalid_health), Err("xingshi.formal.health_response_invalid"));
    }

    #[test]
    fn formal_backup_readiness_accepts_warnings_but_rejects_failed_dependencies() {
        let warning = XingshiFormalHealthUpdateRequest {
            schema_version: 1,
            reporter_id: "yichen.desktop.xingshi_formal".to_owned(),
            observed_at_unix_ms: 1,
            ttl_seconds: 60,
            runtime_ready: true,
            worker_alive: true,
            scheduler_alive: true,
            postgres_ready: true,
            analysis_ready: false,
            backup_ready: true,
            analysis_tasks_ready: false,
            runtime_status: XingshiFormalComponentStatus::Degraded,
            worker_status: XingshiFormalComponentStatus::Degraded,
            scheduler_status: XingshiFormalComponentStatus::Healthy,
            postgres_status: XingshiFormalComponentStatus::Healthy,
            analysis_status: XingshiFormalComponentStatus::Degraded,
            message: Some("historical analysis failure".to_owned()),
            debug_channel: None,
        };
        assert_eq!(
            validate_xingshi_formal_health_update_request(&warning),
            Ok(())
        );

        let failed = XingshiFormalHealthUpdateRequest {
            runtime_status: XingshiFormalComponentStatus::Failed,
            ..warning
        };
        assert_eq!(
            validate_xingshi_formal_health_update_request(&failed),
            Err("xingshi.formal.health_request_invalid")
        );
    }

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-desktop-beichen-{}-{}",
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

    #[test]
    fn capability_registry_prompt_can_be_replaced_and_cleared() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );

        state
            .set_capability_registry_prompt(CapabilityRegistryPromptProjection::test_available(
                "person-a",
                1,
                &"1".repeat(64),
                "person-a-generation-1",
            ))
            .expect("set first prompt");
        let first = state
            .capability_registry_prompt_snapshot("person-a", "workspace-a")
            .expect("first scoped snapshot");
        assert_eq!(first.generation, 1);
        assert_eq!(first.content.as_deref(), Some("person-a-generation-1"));
        state
            .set_capability_registry_prompt(CapabilityRegistryPromptProjection::test_available(
                "person-a",
                2,
                &"2".repeat(64),
                "person-a-generation-2",
            ))
            .expect("replace prompt");
        let second = state
            .capability_registry_prompt_snapshot("person-a", "workspace-a")
            .expect("second scoped snapshot");
        assert_eq!(second.generation, 2);
        assert_eq!(second.content.as_deref(), Some("person-a-generation-2"));
        assert_eq!(
            state.capability_registry_prompt_snapshot("person-b", "workspace-a"),
            None
        );
        state
            .clear_capability_registry_prompt()
            .expect("clear prompt");
        let invalidated = state
            .capability_registry_prompt_snapshot("person-a", "workspace-a")
            .expect("invalidation snapshot");
        assert_eq!(invalidated.generation, 2);
        assert_eq!(invalidated.content, None);
        assert_eq!(
            invalidated.availability,
            crate::capability_registry::CapabilityRegistryPromptAvailability::Unavailable
        );
    }

    #[test]
    fn capability_registry_host_bridge_returns_the_typed_snapshot() {
        let gateway = Mutex::new(DesktopToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        ));
        let cognition = Mutex::new(None);
        let formal_gateway = Mutex::new(None);
        let outbound = Mutex::new(None);
        let visibility = personal_tool_visibility_with_permissions(
            "person-a",
            Some("workspace-a"),
            BTreeSet::new(),
            Some(BTreeSet::new()),
        );
        let projection = CapabilityRegistryPromptProjection::test_available(
            "person-a",
            23,
            &"a".repeat(64),
            "当前可用能力",
        );
        let request = yichen_contracts::SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "capability-registry-prompt".to_owned(),
            gateway_request_id: "gateway-registry".to_owned(),
            operation: CAPABILITY_REGISTRY_PROMPT_OPERATION.to_owned(),
            payload: json!({}),
        };

        let response = dispatch_host_gateway(
            &gateway,
            &cognition,
            &CognitionChainDiagnostics::default(),
            &formal_gateway,
            &outbound,
            &visibility,
            None,
            None,
            &|| Some(projection.clone()),
            "0123456789abcdef0123456789abcdef",
            Path::new("unused-registry-ledger.json"),
            &request,
        )
        .expect("typed registry bridge response");

        assert_eq!(response["person_id"], "person-a");
        assert_eq!(response["workspace_id"], "workspace-a");
        assert_eq!(response["generation"], 23);
        assert_eq!(response["catalog_hash"], "a".repeat(64));
        assert_eq!(response["availability"], "available");
        assert_eq!(response["content"], "当前可用能力");
    }

    #[test]
    fn formal_host_authority_cleanup_is_idempotent_and_leaves_no_route_record() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        state
            .xingshi_formal_host_authorities
            .lock()
            .expect("formal host authorities")
            .insert(
                "run_44444444444444444444444444444444".to_owned(),
                "xingshi-formal-44".to_owned(),
            );

        assert_eq!(state.xingshi_formal_host_authority_count_for_test(), 1);
        assert!(
            state.release_xingshi_formal_host_authority("run_44444444444444444444444444444444")
        );
        assert!(
            !state.release_xingshi_formal_host_authority("run_44444444444444444444444444444444")
        );
        assert_eq!(state.xingshi_formal_host_authority_count_for_test(), 0);
    }

    fn llm_role_status_fixture(captured_at: &str) -> BeichenLlmRoleStatus {
        let role = yichen_contracts::BeichenModelRoleStatus {
            enabled: true,
            channel_id: Some("channel".to_owned()),
            model_id: Some("model".to_owned()),
            availability: "available".to_owned(),
            loaded: Some(true),
            last_invoked_at: None,
            last_succeeded_at: None,
            last_failed_at: None,
            last_error_code: None,
        };
        BeichenLlmRoleStatus {
            schema_version: "1".to_owned(),
            captured_at: captured_at.to_owned(),
            runtime: yichen_contracts::BeichenLlmRuntimeStatus {
                status: "ready".to_owned(),
                generation: Some(1),
            },
            activity: yichen_contracts::BeichenLlmActivityStatus {
                state: "idle".to_owned(),
                role: None,
                operation: None,
                channel_id: None,
                model_id: None,
                started_at: None,
            },
            roles: yichen_contracts::BeichenModelRoleStatuses {
                primary_chat: role.clone(),
                vision: role.clone(),
                tts: role.clone(),
                stt: role.clone(),
                embedding: role.clone(),
                rerank: role,
            },
        }
    }

    #[test]
    fn locked_state_does_not_create_or_start_a_sidecar() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let data = root.0.join("data");
        let layout = DataRootLayout::initialize(&executable, Some(&data)).expect("layout");
        let runtime = root.0.join("missing-runtime");
        let state = DesktopBeichenState::with_runtime_override(layout, Some(runtime));

        assert!(state.inner.lock().expect("state").active.is_none());
        assert!(
            !state
                .data_root
                .directory(DataDirectory::BeichenSidecar)
                .join("0".repeat(64))
                .exists()
        );
    }

    #[test]
    fn runtime_status_reads_recovery_directory_and_selects_only_owned_lifecycle_evidence() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let person_id = "1".repeat(64);

        let healthy = state
            .runtime_status_for_person(&person_id)
            .expect("healthy status");
        assert_eq!(healthy.recovery_directory.selected_unit_id, None);
        assert!(
            healthy
                .recovery_directory
                .units
                .iter()
                .any(|unit| unit.unit_id == "xingshi_cognition" && unit.owner == "xingshi_graph")
        );

        state.inner.lock().expect("state").diagnostic_code =
            Some("beichen.runtime_failed".to_owned());
        let failed = state
            .runtime_status_for_person(&person_id)
            .expect("failed status");
        assert_eq!(
            failed.recovery_directory.selected_unit_id,
            Some("profile_generation")
        );
        assert_eq!(
            failed.recovery_directory.selection_reason,
            Some("desktop_lifecycle_attention")
        );

        state.inner.lock().expect("state").incident = Some(BeichenIncidentSummary {
            schema_version: 1,
            incident_id: "runtime-artifact-test".to_owned(),
            person_id: person_id.clone(),
            state: BeichenIncidentState::RepairRequired,
            diagnostic_code: "beichen.runtime_unavailable".to_owned(),
            component: Some("sidecar_core".to_owned()),
            logical_path: None,
            transaction_id: None,
            occurred_at_unix_ms: 1,
        });
        let runtime_artifact_failure = state
            .runtime_status_for_person(&person_id)
            .expect("runtime artifact status");
        assert_eq!(
            runtime_artifact_failure.recovery_directory.selected_unit_id,
            Some("lifecycle_runtime_artifacts")
        );
    }

    #[test]
    fn paused_xingshi_attempt_is_projected_resumed_and_closed_by_owner_receipt() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let person_id = "2".repeat(64);
        state.bind_person(&person_id).expect("bind paused owner");
        let request = BeichenRecoveryAttemptRequest {
            incident_id: "xingshi-offline-aaaaaaaa".to_owned(),
            unit_id: "xingshi_cognition".to_owned(),
            fault_code: "xingshi.offline_restore_requested".to_owned(),
            generation_ref: "xingshi-backup-bbbbbbbb".to_owned(),
            evidence_ref: "xingshi-offline-restore:cccccccc".to_owned(),
            evidence_sha256: "c".repeat(64),
        };

        let mut attempt = state
            .begin_paused_recovery_attempt(&person_id, request.clone())
            .expect("open restore attempt");
        let attempt_id = attempt.receipt().attempt_id.clone();
        assert_eq!(
            state
                .runtime_status_for_person(&person_id)
                .expect("open status")
                .recovery_attempt
                .as_ref()
                .map(|receipt| receipt.attempt_id.as_str()),
            Some(attempt_id.as_str())
        );
        #[cfg(windows)]
        assert_eq!(
            BeichenRecoveryCoordinator::new(&state.data_root, &person_id)
                .expect("same coordinator")
                .acquire_writer_lease()
                .expect_err("generation writer must not overlap restore")
                .code(),
            "beichen.profile_writer_lease_unavailable"
        );
        attempt.wait_for_beichen().expect("defer to Beichen");
        drop(attempt);

        let mut resumed = state
            .begin_paused_recovery_attempt(&person_id, request)
            .expect("resume exact restore attempt");
        assert_eq!(resumed.receipt().attempt_id, attempt_id);
        resumed
            .record_owner_receipt_and_close(BeichenRecoveryOwnerReceiptRef {
                receipt_ref: "xingshi-offline-completed:dddddddd".to_owned(),
                receipt_sha256: "d".repeat(64),
            })
            .expect("verified owner closes attempt");
        drop(resumed);
        assert!(
            state
                .runtime_status_for_person(&person_id)
                .expect("closed status")
                .recovery_attempt
                .is_none()
        );
    }

    #[test]
    fn activation_requires_a_real_person_id_before_resolving_runtime() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let data = root.0.join("data");
        let layout = DataRootLayout::initialize(&executable, Some(&data)).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );

        assert_eq!(
            state.activate_person("person"),
            Err("beichen.person_id_invalid")
        );
        assert_eq!(
            state.activate_person(&"1".repeat(64)),
            Err("beichen.runtime_unavailable")
        );
    }

    #[test]
    fn connector_ingress_host_install_requires_runtime_ready() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let program_root = root.0.join("program");
        fs::create_dir_all(&program_root).expect("program root");
        let sidecar_executable = program_root.join("test-sidecar.exe");
        fs::write(&sidecar_executable, b"test sidecar fixture").expect("sidecar fixture");
        let resources = program_root.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let config =
            BeichenSidecarConfig::new(sidecar_executable, resources, root.0.join("sidecar-data"))
                .expect("sidecar config");
        let mut manager = BeichenSidecarManager::new(config).expect("sidecar manager");
        let owner = DesiredBeichenOwner {
            person_id: "1".repeat(64),
            identity_epoch: 1,
        };

        assert_eq!(
            state.install_connector_ingress_host(&owner, 1, &mut manager),
            Err("beichen.bootstrap_state_invalid".to_owned())
        );
    }

    #[test]
    fn packaged_normal_activation_reaches_ready_after_connector_install() {
        let Some(runtime_root) = std::env::var_os("YICHEN_PACKAGED_BEICHEN_RUNTIME") else {
            return;
        };
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state =
            DesktopBeichenState::with_runtime_override(layout, Some(PathBuf::from(runtime_root)));
        let person_id = "1".repeat(64);
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");

        let result = (|| -> Result<(), String> {
            state.activate_person(&person_id).map_err(str::to_owned)?;
            let status = state
                .runtime_status_for_person(&person_id)
                .map_err(str::to_owned)?;
            if status.phase != "normal_ready"
                || status.worker_mode != "normal"
                || status.diagnostic_code.is_some()
                || status.incident.is_some()
            {
                return Err(format!("unexpected runtime status: {status:?}"));
            }
            let frontend = state
                .frontend_embed_info(
                    &person_id,
                    "packaged-normal-frontend".to_owned(),
                    trace.clone(),
                    true,
                )
                .map_err(str::to_owned)?;
            if !frontend.url.starts_with("http://127.0.0.1:") {
                return Err("packaged frontend did not publish a loopback port".to_owned());
            }
            let roles = state
                .llm_role_status(&person_id, &trace)
                .map_err(|error| error.code.clone())?;
            if roles.runtime.status != "healthy" {
                return Err(format!(
                    "packaged LLM runtime is not ready: {}",
                    roles.runtime.status
                ));
            }
            Ok(())
        })();
        state.shutdown();

        result.expect("packaged normal activation");
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires managed scratch and a sealed Beichen runtime"]
    fn packaged_project_navigation_receipt_uses_managed_generation_when_contended() {
        use crate::auth::{AuthenticatedInterconnectScope, AuthenticatedNativeIdentityContext};
        use std::sync::mpsc::sync_channel;
        use yichen_identity::{IdentityProfileService, PersonId};

        fn under_short_contention<T>(lock: &Mutex<T>, request: impl FnOnce() -> Result<Value, &'static str>)
            -> Result<Value, &'static str>
        where
            T: Send,
        {
            std::thread::scope(|threads| {
                let (locked, ready) = sync_channel(0);
                threads.spawn(move || {
                    let _held = lock.lock().expect("contention fixture");
                    locked.send(()).expect("signal acquired lock");
                    std::thread::sleep(Duration::from_millis(75));
                });
                ready.recv().expect("fixture acquired lock before the call");
                request()
            })
        }

        let scratch = PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_OUTPUT").expect("managed scratch"));
        assert_eq!(std::env::temp_dir().canonicalize().unwrap(), scratch.canonicalize().unwrap());
        let runtime_root = PathBuf::from(std::env::var_os("YICHEN_PACKAGED_BEICHEN_RUNTIME").expect("sealed runtime"));
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        // Open a disposable profile shape without enrolling a device or creating a hard link.
        let person = PersonId::parse("a".repeat(64)).expect("fixture person");
        let identities = layout.directory(DataDirectory::Identities);
        let identity_dir = identities.join(person.as_str());
        fs::create_dir(&identity_dir).expect("fixture identity directory");
        let shape = json!({"schema_version": 1, "person_id": person.as_str(),
            "personal_workspace_id": "2".repeat(32), "workspace_database_key": "3".repeat(32)});
        fs::write(identity_dir.join("profile.json"), serde_json::to_vec(&shape).unwrap()).expect("fixture profile shape");
        let profile = IdentityProfileService::new().open_or_create(
            &identities, &layout.directory(DataDirectory::Workspaces), &person,
        ).expect("fixture profile");
        let scope = AuthenticatedInterconnectScope {
            epoch: "project-navigation-test-epoch".into(),
            native: AuthenticatedNativeIdentityContext {
                owner_person_id: person.as_str().into(),
                native_principal_id: "project-navigation-test-principal".into(),
                device_id: "project-navigation-test-device".into(),
                account_name: "project-navigation-test-account".into(),
                display_name: "Project navigation test".into(),
                personal_workspace_id: profile.personal_workspace_id().into(),
            },
            profile,
            identity_public_key: String::new(),
            device_public_key: String::new(),
        };
        let state = DesktopBeichenState::with_runtime_override(layout, Some(runtime_root));
        state.inner.lock().unwrap().next_worker_generation = 41;
        let result = (|| -> Result<_, &'static str> {
            state.activate_person(person.as_str()).inspect_err(|code| {
                if let Ok(status) = state.runtime_status_for_person(person.as_str()) {
                    eprintln!("sealed fixture startup: {code}; phase={}, stage={:?}, diagnostic={:?}",
                        status.phase, status.bootstrap_stage, status.diagnostic_code);
                }
            })?;
            let (desktop_generation, manager) = {
                let inner = state.inner.lock().unwrap();
                let active = inner.active.as_ref().ok_or("missing active fixture worker")?;
                (active.worker_generation, Arc::clone(&active.manager))
            };
            let managed_generation = manager.lock().unwrap().worker_generation();
            let receipt = |origin: &str| state.native_sequence_owner_request(
                &scope, json!({
                    "action": "bound_receipt", "subject_id": scope.native.native_principal_id,
                    "plugin_id": "b".repeat(32), "project_id": "c".repeat(32),
                    "origin_ref": origin.repeat(64), "sources": [{"slot": "skill-1", "sha256": "1".repeat(64)}],
                }), BEICHEN_PROJECT_NAVIGATION_OPERATION, "private-project-navigation-",
                "project_navigation_fixture_unavailable", "project_navigation_fixture_unconfirmed", None,
            );
            Ok((desktop_generation, managed_generation,
                receipt("d"),
                under_short_contention(&state.inner, || receipt("e")),
                under_short_contention(manager.as_ref(), || receipt("f")),
            ))
        })();
        state.shutdown();

        let (desktop_generation, managed_generation, uncontended, desktop_busy, manager_busy) =
            result.expect("activate sealed Beichen fixture");
        assert_eq!(desktop_generation, 41);
        assert_ne!(desktop_generation, managed_generation);
        let unknown = Ok(json!({"state": "unknown"}));
        assert_eq!(uncontended, unknown, "owner must accept the managed generation");
        assert_eq!(desktop_busy, unknown, "brief desktop publication contention");
        assert_eq!(manager_busy, unknown, "brief manager contention");
        eprintln!("project navigation receipt: desktop={desktop_generation}, managed={managed_generation}, accepted=3");
    }

    #[test]
    fn packaged_repair_retry_resolves_connector_start_incident() {
        let Some(runtime_root) = std::env::var_os("YICHEN_PACKAGED_BEICHEN_RUNTIME") else {
            return;
        };
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state =
            DesktopBeichenState::with_runtime_override(layout, Some(PathBuf::from(runtime_root)));
        let person_id = "2".repeat(64);
        let trace = TraceContext::root("1123456789abcdef0123456789abcdef", "1123456789abcdef")
            .expect("trace");

        let result = (|| -> Result<(), String> {
            state.activate_person(&person_id).map_err(str::to_owned)?;
            state
                .deactivate(StopReason::UserRequest)
                .map_err(str::to_owned)?;
            BeichenRecoveryCoordinator::new(&state.data_root, &person_id)
                .map_err(|error| error.code().to_owned())?
                .record_framework_failure("beichen.not_ready", Some("connector_ingress_host"), None)
                .map_err(|error| error.code().to_owned())?;

            state.activate_person(&person_id).map_err(str::to_owned)?;
            let repair = state
                .runtime_status_for_person(&person_id)
                .map_err(str::to_owned)?;
            if repair.phase != "repair_ready" || repair.incident.is_none() {
                return Err(format!("incident did not enter repair mode: {repair:?}"));
            }

            state
                .restart_for_person(&person_id)
                .map_err(str::to_owned)?;
            let recovered = state
                .runtime_status_for_person(&person_id)
                .map_err(str::to_owned)?;
            if recovered.phase != "normal_ready"
                || recovered.worker_mode != "normal"
                || recovered.diagnostic_code.is_some()
                || recovered.incident.is_some()
            {
                return Err(format!("repair retry did not recover: {recovered:?}"));
            }
            let frontend = state
                .frontend_embed_info(
                    &person_id,
                    "packaged-repair-frontend".to_owned(),
                    trace.clone(),
                    true,
                )
                .map_err(str::to_owned)?;
            if !frontend.url.starts_with("http://127.0.0.1:") {
                return Err("recovered frontend did not publish a loopback port".to_owned());
            }
            let roles = state
                .llm_role_status(&person_id, &trace)
                .map_err(|error| error.code.clone())?;
            if roles.runtime.status != "healthy" {
                return Err(format!(
                    "recovered LLM runtime is not healthy: {}",
                    roles.runtime.status
                ));
            }
            Ok(())
        })();
        state.shutdown();

        result.expect("packaged repair retry");
    }

    #[test]
    fn activation_reuses_a_published_manager_while_an_operation_holds_its_lock() {
        let root = TestRoot::new();
        let program_root = root.0.join("program");
        fs::create_dir_all(&program_root).expect("program root");
        let executable = program_root.join("test-sidecar.exe");
        fs::write(&executable, b"test sidecar fixture").expect("test sidecar fixture");
        let resources = program_root.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let config = BeichenSidecarConfig::new(executable, resources, root.0.join("data"))
            .expect("sidecar config");
        let manager = Arc::new(Mutex::new(
            BeichenSidecarManager::new(config).expect("sidecar manager"),
        ));
        let operation = manager.lock().expect("operation manager lock");

        assert_eq!(active_manager_is_reusable(manager.as_ref()), Ok(true));

        drop(operation);
        assert_eq!(active_manager_is_reusable(manager.as_ref()), Ok(false));
    }

    #[cfg(windows)]
    #[test]
    fn shared_sequence_publication_is_early_and_revokes_the_exact_worker() {
        use yichen_managed_sidecar::ManagedSidecarSequenceOperation as Op;

        let root = TestRoot::new();
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).unwrap();
        let fixture = runtime.join("beichen-fixture.exe");
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../crates/yichen-managed-sidecar/tests/fixtures/managed_sidecar_protocol_fixture.rs");
        assert!(std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .args(["--edition=2021", "-o"]).arg(&fixture).arg(source).status().unwrap().success());

        for (generation, boundary) in ["startup_failure", "identity", "stopped", "shutdown"].into_iter().enumerate() {
            let generation = generation as u64 + 1;
            let layout = DataRootLayout::initialize(&std::env::current_exe().unwrap(),
                Some(&root.0.join(format!("desktop-{generation}")))).unwrap();
            let state = DesktopBeichenState::with_runtime_override(layout, None);
            let channel = Arc::new(crate::channel_state::ChannelStateCoordinator::new());
            state.attach_channel_state(Arc::clone(&channel)).unwrap();
            let person_id = "a".repeat(64);
            let identity_epoch = state.bind_person(&person_id).unwrap();
            let owner = state.desired_owner().unwrap();
            let binding = crate::channel_state::ChannelOwner {
                person_id: person_id.clone(), identity_epoch, worker_generation: generation,
            };
            channel.begin_recovery(binding.clone()).unwrap();
            state.inner.lock().unwrap().next_worker_generation = generation + 1;
            state.set_lifecycle(&owner, DesktopBeichenLifecycle::LoadingNormal, None, None).unwrap();

            // Drive the original supervised launcher and owned pipe. The
            // fixture only controls when the normal cognition stage fails.
            let worker_root = root.0.join(format!("worker-{generation}"));
            let plan = if boundary == "startup_failure" { "shared-failed" } else { "shared-first" };
            let config = BeichenSidecarConfig::new(&fixture, &resources, &worker_root).unwrap()
                .with_external_sequence_port().unwrap()
                .with_dependency_snapshot(plan).unwrap();
            let mut manager = BeichenSidecarManager::new(config).unwrap();
            assert_eq!(manager.start().unwrap(), BeichenStartOutcome::CoreStarted);
            assert!(state.workbench_sequence_port(&person_id).is_none());
            assert!(matches!(state.workbench_catalog_sequence_port(&person_id),
                Err(yichen_managed_sidecar::ManagedSidecarSequenceError::Unavailable)));
            {
                let _locked = state.inner.lock().unwrap();
                assert!(matches!(state.workbench_catalog_sequence_port(&person_id),
                    Err(yichen_managed_sidecar::ManagedSidecarSequenceError::Busy)));
            }
            manager.begin_load("a".repeat(32), "b".repeat(64)).unwrap();
            manager.health().unwrap();
            assert!(manager.external_sequence_port().is_none());
            manager.grant_effects("c".repeat(64)).unwrap();
            manager.health().unwrap();
            assert_eq!(manager.readiness(), BeichenReadiness::Activating);
            assert!(manager.shared_services_ready());
            let trace = TraceContext::root("1".repeat(32), "2".repeat(16)).unwrap();
            assert!(manager.submit_channel_owner_request("beichen.channels.snapshot", trace, json!({})).is_err());
            let mut notifications = Vec::new();
            let mut notify = |published| {
                assert!(state.inner.try_lock().is_ok(), "publication must release the state lock");
                assert!(state.workbench_sequence_port(&person_id).is_some());
                assert!(state.ensure_person_ready(&person_id).is_err());
                notifications.push(published);
            };
            state.publish_shared_services_before_cognition(&owner, generation, &mut manager, Some(&mut notify)).unwrap();
            assert!(state.ensure_person_ready(&person_id).is_err());
            assert!(state.workbench_sequence_port(&"b".repeat(64)).is_none());
            assert!(matches!(state.workbench_catalog_sequence_port(&"b".repeat(64)),
                Err(yichen_managed_sidecar::ManagedSidecarSequenceError::Unavailable)));
            {
                let _locked = state.sequence_worker.lock().unwrap();
                assert!(matches!(state.workbench_catalog_sequence_port(&person_id),
                    Err(yichen_managed_sidecar::ManagedSidecarSequenceError::Busy)));
            }
            let port = state.workbench_sequence_port(&person_id).unwrap();
            assert_eq!(port.request(Op::Discover, json!({}), Duration::from_secs(1)).unwrap(), json!({"state":"available"}));

            match boundary {
                "startup_failure" => {
                    assert!(state.await_manager_readiness(&owner, &mut manager, BeichenReadiness::RuntimeReady).is_err());
                    assert!(state.publish_shared_services_before_cognition(&owner, generation, &mut manager, Some(&mut notify)).is_err());
                }
                "identity" => { state.unbind_person_until(Instant::now() + Duration::from_secs(2)).unwrap(); }
                "stopped" => { manager.stop(StopReason::UserRequest).unwrap(); }
                "shutdown" => {
                    // Retain the starting manager to make process exit unable
                    // to account for the grant revocation.
                    state.shutdown();
                    assert!(manager.worker_generation_witness().is_current());
                }
                _ => unreachable!(),
            }
            assert_eq!(notifications, [generation], "no notification or replay for a failed worker");
            assert!(!port.is_current());
            assert!(state.workbench_sequence_port(&person_id).is_none());
            let grants = crate::channel_state::ChannelGrants::from_owner(json!({
                "catalog_revision":1,"channel_grants":{},"search_revision":0,"search_grant":null,
            })).unwrap();
            assert!(channel.shared_ready(&binding, grants).is_err());
            manager.stop(StopReason::UserRequest).unwrap();
        }
    }

    #[test]
    fn activation_does_not_replace_a_manager_with_a_poisoned_lock() {
        let root = TestRoot::new();
        let program_root = root.0.join("program");
        fs::create_dir_all(&program_root).expect("program root");
        let executable = program_root.join("test-sidecar.exe");
        fs::write(&executable, b"test sidecar fixture").expect("test sidecar fixture");
        let resources = program_root.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let config = BeichenSidecarConfig::new(executable, resources, root.0.join("data"))
            .expect("sidecar config");
        let manager = Arc::new(Mutex::new(
            BeichenSidecarManager::new(config).expect("sidecar manager"),
        ));
        let poisoned = Arc::clone(&manager);
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.lock().expect("manager lock");
            panic!("poison manager lock");
        })
        .join();

        assert_eq!(
            active_manager_is_reusable(manager.as_ref()),
            Err("beichen.state_unavailable")
        );
    }

    #[test]
    fn sidecar_failure_codes_must_be_bounded_stable_identifiers() {
        assert!(valid_sidecar_failure_code("llm.workbench.queue_full"));
        assert!(valid_sidecar_failure_code("beichen.conversation_timed_out"));
        assert!(!valid_sidecar_failure_code("queue full"));
        assert!(!valid_sidecar_failure_code("private.Error.Message"));
        assert!(!valid_sidecar_failure_code(&"a".repeat(129)));
    }

    #[test]
    fn notice_diagnostics_preserve_known_boundary_failures_without_private_text() {
        for (code, expected) in [
            ("beichen.xingshi.boundary_scope_invalid", "beichen.xingshi.boundary_scope_invalid"),
            ("beichen.xingshi.boundary_store_write_failed", "beichen.xingshi.boundary_store_write_failed"),
            ("beichen.xingshi.notice_invalid", "beichen.xingshi.notice_invalid"),
            ("private Exception: raw detail", "beichen.request_failed"),
            ("beichen.xingshi.unrecognized_private_value", "beichen.request_failed"),
        ] {
            assert_eq!(xingshi_notice_failure_code(XingshiFormalSidecarFailure {
                code: code.to_owned(), retryable: false, retry_after_ms: None,
                stable_code: "beichen.request_failed",
            }), expected);
        }
    }

    #[test]
    fn recovery_diagnostics_preserve_only_safe_specific_sidecar_failure_codes() {
        let specific = XingshiFormalSidecarFailure {
            code: "beichen.recovery_cache_status_invalid".to_owned(),
            retryable: false,
            retry_after_ms: None,
            stable_code: "beichen.request_failed",
        };
        assert_eq!(
            cognition_recovery_diagnostic_error_code(specific),
            "beichen.recovery_cache_status_invalid"
        );

        let unsafe_detail = XingshiFormalSidecarFailure {
            code: "private Exception: raw detail".to_owned(),
            retryable: false,
            retry_after_ms: None,
            stable_code: "beichen.request_failed",
        };
        assert_eq!(
            cognition_recovery_diagnostic_error_code(unsafe_detail),
            "beichen.request_failed"
        );
    }

    #[test]
    fn conversation_panic_boundary_converts_event_and_execution_panics() {
        for panic_site in ["on_event", "execution"] {
            let result = run_conversation_panic_boundary(|| -> Result<(), String> {
                panic!("synthetic {panic_site} panic")
            });
            assert_eq!(result, Err("beichen.request_failed".to_owned()));
        }
    }

    #[test]
    fn conversation_stream_sequences_span_submit_and_poll_rpc_boundaries() {
        let mut next_sequence = 0;
        let rpc_events = [
            (0, SidecarStreamEventKind::Status, "thinking"),
            (0, SidecarStreamEventKind::Status, "tool_call"),
            (1, SidecarStreamEventKind::Status, "tool_result"),
            (0, SidecarStreamEventKind::Delta, "reply"),
            (1, SidecarStreamEventKind::Delta, "reply continuation"),
        ];
        for (expected, (wire_sequence, kind, text)) in rpc_events.into_iter().enumerate() {
            let event = logical_conversation_stream_event(
                BeichenStreamEvent {
                    sequence: wire_sequence,
                    event: kind,
                    payload: json!({"text": text}),
                },
                &mut next_sequence,
            );
            assert_eq!(event.sequence, expected as u32);
            assert_eq!(event.event, kind);
            assert_eq!(event.payload, json!({"text": text}));
        }
        assert_eq!(next_sequence, 5);
    }

    fn conversation_context_fixture(
        root: &TestRoot,
        repair_mode: bool,
    ) -> (
        DesktopBeichenState,
        BeichenConversationRunInput,
        Arc<Mutex<BeichenSidecarManager>>,
    ) {
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(layout, None);
        let person_id = "1".repeat(64);
        let identity_epoch = state.bind_person(&person_id).expect("bind owner");
        let program = root.0.join("program");
        fs::create_dir_all(program.join("_internal")).expect("resources");
        fs::write(program.join("sidecar.exe"), b"fixture").expect("sidecar fixture");
        let manager = Arc::new(Mutex::new(
            BeichenSidecarManager::new(
                BeichenSidecarConfig::new(
                    program.join("sidecar.exe"),
                    program.join("_internal"),
                    root.0.join("worker-data"),
                )
                .expect("sidecar config"),
            )
            .expect("sidecar manager"),
        ));
        let recovery = BeichenRecoveryCoordinator::new(&state.data_root, &person_id)
            .expect("recovery coordinator");
        let writer_lease = recovery.acquire_writer_lease().expect("writer lease");
        let worker_generation = 7;
        {
            let mut inner = state.inner.lock().expect("state");
            inner.active = Some(ActiveBeichen {
                person_id: person_id.clone(),
                identity_epoch,
                worker_generation,
                repair_mode,
                manager: manager.clone(),
                frontend_embed_info: None,
                recovery,
                _writer_lease: writer_lease,
                prepared_generation: None,
            });
            inner.lifecycle = if repair_mode {
                DesktopBeichenLifecycle::RepairReady
            } else {
                DesktopBeichenLifecycle::NormalReady
            };
        }
        let request_id = "conversation-context-fixture".to_owned();
        let cancellation = Arc::new(AtomicBool::new(false));
        state.cancellations.lock().expect("cancellations").insert(
            request_id.clone(),
            BeichenCancellationLease {
                person_id: person_id.clone(),
                identity_epoch,
                worker_generation,
                repair_mode,
                manager: manager.clone(),
                cancellation: cancellation.clone(),
                kind: BeichenOperationKind::Conversation,
                admitted_at: Instant::now(),
            },
        );
        state
            .conversation_admission
            .enqueue(&request_id)
            .expect("enqueue");
        let input = BeichenConversationRunInput {
            request_id,
            trace: TraceContext::root("1234567890abcdef1234567890abcdef", "1234567890abcdef")
                .expect("trace"),
            payload: json!({"actor_id": person_id, "interaction_response": null}),
            visibility: None,
            cancellation,
        };
        // This manager is deliberately never started; the identity and readiness
        // fences must reject dispatch without executing a model/RPC.
        (state, input, manager)
    }

    fn durable_conversation_recovery_fixture(
        root: &TestRoot,
    ) -> (
        DesktopBeichenState,
        DurableConversationRecord,
        Arc<Mutex<BeichenSidecarManager>>,
    ) {
        let (state, input, manager) = conversation_context_fixture(root, false);
        state.finish_operation(&input.request_id, &input.cancellation);
        let owner = state.desired_owner().expect("fixture owner");
        let mut payload = input.payload;
        payload["session_id"] = json!("recovery-session");
        payload["text"] = json!("recovery message");
        let record = DurableConversationRecord {
            request_id: input.request_id,
            person_id: owner.person_id,
            identity_epoch: owner.identity_epoch,
            worker_generation: 7,
            repair_mode: false,
            trace: input.trace,
            payload,
            created_at_unix_ms: 1,
        };
        (state, record, manager)
    }

    #[test]
    fn conversation_recovery_quarantine_failure_releases_prepared_and_unvisited_slots() {
        let root = TestRoot::new();
        let (state, healthy, manager) = durable_conversation_recovery_fixture(&root);
        let mut stale = healthy.clone();
        stale.request_id = "conversation-stale-epoch".to_owned();
        stale.identity_epoch += 1;
        let mut unvisited = healthy.clone();
        unvisited.request_id = "conversation-unvisited".to_owned();
        for record in [&healthy, &stale, &unvisited] {
            state
                .conversation_admission
                .enqueue_durable(record)
                .expect("persist ingress");
            state
                .conversation_admission
                .defer_recovered(&record.request_id);
        }
        let ledger = state
            .data_root
            .data_root()
            .join("runtime_state")
            .join("beichen_hub")
            .join(BEICHEN_CONVERSATION_LEDGER_FILE);
        let original = fs::read(&ledger).expect("original ledger");
        let temporary = ledger.with_extension("tmp");
        fs::create_dir(&temporary).expect("block the quarantine write");
        // The active fixture is marked ready; simulate its manager being busy
        // without starting the sidecar or executing any conversation.
        let _busy = manager.lock().expect("fixture manager");
        assert_eq!(
            state.recover_durable_conversations().err(),
            Some("beichen.conversation_queue_storage_unavailable")
        );
        assert_eq!(state.conversation_admission.snapshot(), (None, Vec::new()));
        assert!(state.cancellations.lock().expect("leases").is_empty());
        assert_eq!(fs::read(&ledger).expect("retained ledger"), original);

        fs::remove_dir(&temporary).expect("restore the quarantine write");
        let (recovered, complete) = state
            .recover_durable_conversations()
            .expect("retry batch");
        assert!(complete);
        assert_eq!(recovered.len(), 2);
        for (recovered, expected) in recovered.into_iter().zip([healthy, unvisited]) {
            let (record, cancellation) = recovered.commit();
            assert_eq!(record, expected);
            state
                .conversation_admission
                .wait_for_turn_until(
                    &record.request_id,
                    &cancellation,
                    Instant::now() + Duration::from_secs(1),
                )
                .expect("each recovered worker can take its FIFO turn");
            state.finish_operation(&record.request_id, &cancellation);
        }
        assert!(
            state
                .conversation_admission
                .pending_durable_records()
                .expect("ledger")
                .is_empty()
        );
    }

    #[test]
    fn conversation_recovery_drop_cannot_retire_a_replacement_with_the_same_id() {
        let root = TestRoot::new();
        let (state, record, manager) = durable_conversation_recovery_fixture(&root);
        state
            .conversation_admission
            .enqueue_durable(&record)
            .expect("persist ingress");
        state
            .conversation_admission
            .defer_recovered(&record.request_id);
        let _busy = manager.lock().expect("fixture manager");
        let (mut recovered, complete) = state.recover_durable_conversations().expect("recover");
        assert!(complete);
        let old = recovered.pop().expect("prepared recovery lease");
        assert!(recovered.is_empty());

        let inbox = crate::beichen_conversation_inbox::ConversationTerminalInbox::new(
            root.0.join("recovery-reset-inbox.json"),
        );
        state
            .attach_native_conversation_reset_sink(move |record| {
                inbox.store_reload_cancellation(record, 2)?;
                Ok(())
            })
            .expect("attach isolated reset sink");
        let owner = state.desired_owner().expect("fixture owner");
        state
            .reset_native_conversations_for_reload(&owner)
            .expect("reset old lease");
        assert!(old.cancellation.load(Ordering::Acquire));
        state
            .conversation_admission
            .complete_native_owner_reset(&owner.person_id)
            .expect("complete reset");
        state
            .inner
            .lock()
            .expect("state")
            .active
            .as_mut()
            .expect("ready fixture")
            .worker_generation += 1;
        let replacement = state
            .begin_conversation(&record.request_id, &owner.person_id, false)
            .expect("same request ID admitted by the replacement generation");
        state
            .conversation_admission
            .wait_for_turn_until(
                &record.request_id,
                &replacement,
                Instant::now() + Duration::from_secs(1),
            )
            .expect("replacement owns the FIFO");

        drop(old);
        assert!(state.operation_lease(&record.request_id, &replacement).is_ok());
        assert_eq!(
            state.conversation_admission.snapshot(),
            (Some(record.request_id.clone()), Vec::new())
        );
        state.finish_operation(&record.request_id, &replacement);
    }

    #[test]
    fn vision_poll_generation_mismatch_does_not_enqueue_or_reuse_the_old_worker() {
        let root = TestRoot::new();
        let (state, fixture, manager) = conversation_context_fixture(&root, false);
        state.finish_operation(&fixture.request_id, &fixture.cancellation);
        let owner = state.desired_owner().expect("fixture owner");
        let id = "vision-poll-0123456789abcdef";
        // Keep the inert synthetic manager busy; admission need not do sidecar I/O.
        let _busy = manager.lock().unwrap();
        assert!(matches!(state.begin_vision_poll_conversation(id, &owner.person_id, 6),
            Err("vision_control.session_ended")));
        assert_eq!(state.conversation_admission.snapshot(), (None, Vec::new()));
        let admitted = state.begin_vision_poll_conversation(id, &owner.person_id, 7).unwrap();
        assert_eq!(state.operation_lease(id, &admitted).unwrap().worker_generation, 7);
        state.finish_operation(id, &admitted);
    }

    #[test]
    fn conversation_submission_does_not_synchronize_memory_or_claim_started() {
        let root = TestRoot::new();
        let (state, input, _) = conversation_context_fixture(&root, false);
        state
            .attach_formal_memory_read_sync(|_, _, _| {
                panic!("memory synchronization belongs to the read boundary")
            })
            .expect("attach read boundary synchronization");
        let result = state.run_conversation(
            input,
            || panic!("a nonready Run has not started"),
            |_| {},
            |_| Ok(()),
        );
        assert_eq!(result, Err("beichen.not_ready".to_owned()));
        assert!(
            state
                .cancellations
                .lock()
                .expect("cancellations lock")
                .is_empty()
        );
    }

    #[test]
    fn native_conversation_reload_commits_cancel_once_and_fences_late_consumers() {
        let root = TestRoot::new();
        let (state, mut input, manager) = conversation_context_fixture(&root, false);
        let owner = state.desired_owner().expect("current owner");
        input.payload["session_id"] = json!("reload-session");
        input.payload["text"] = json!("old message");
        state.conversation_admission.finish(&input.request_id);
        state
            .conversation_admission
            .enqueue_durable(&DurableConversationRecord {
                request_id: input.request_id.clone(),
                person_id: owner.person_id.clone(),
                identity_epoch: owner.identity_epoch,
                worker_generation: 7,
                repair_mode: false,
                trace: input.trace.clone(),
                payload: input.payload.clone(),
                created_at_unix_ms: 1,
            })
            .expect("old durable ingress");
        let inbox = Arc::new(
            crate::beichen_conversation_inbox::ConversationTerminalInbox::new(
                root.0.join("reload-inbox.json"),
            ),
        );
        let publish_inbox = inbox.clone();
        state
            .attach_native_conversation_reset_sink(move |record| {
                publish_inbox.store_reload_cancellation(record, 2)?;
                Ok(())
            })
            .expect("reload terminal sink");
        {
            let mut inner = state.inner.lock().expect("state");
            inner.active = None;
            inner.lifecycle = DesktopBeichenLifecycle::PreparingGeneration;
        }
        state
            .reset_native_conversations_for_reload(&owner)
            .expect("reset old owner");
        assert!(input.cancellation.load(Ordering::Acquire));
        assert!(
            state
                .cancellations
                .lock()
                .expect("old leases removed")
                .is_empty()
        );
        assert!(
            state
                .conversation_admission
                .pending_durable_records()
                .expect("ledger cleared")
                .is_empty()
        );
        assert!(
            inbox
                .acknowledge(&owner.person_id, &input.request_id)
                .expect("UI commits cancellation")
        );
        state
            .reset_native_conversations_for_reload(&owner)
            .expect("repeat reload");
        let new_person = "2".repeat(64);
        let new_epoch = state.bind_person(&new_person).expect("new identity");
        let new_cancellation = Arc::new(AtomicBool::new(false));
        let request_id = input.request_id.clone();
        state
            .conversation_admission
            .enqueue(&request_id)
            .expect("new identity reused id");
        state
            .cancellations
            .lock()
            .expect("new identity lease")
            .insert(
                request_id.clone(),
                BeichenCancellationLease {
                    person_id: new_person,
                    identity_epoch: new_epoch,
                    worker_generation: 8,
                    repair_mode: false,
                    manager,
                    cancellation: new_cancellation.clone(),
                    kind: BeichenOperationKind::Conversation,
                    admitted_at: Instant::now(),
                },
            );
        assert_eq!(
            state.run_conversation(
                input,
                || panic!("old run cannot be admitted"),
                |_| panic!("old event cannot escape"),
                |_| panic!("reset terminal must not be republished after ACK")
            ),
            Err("beichen.request_cancelled".to_owned())
        );
        assert!(!new_cancellation.load(Ordering::Acquire));
        assert!(
            state
                .cancellations
                .lock()
                .expect("new lease survives")
                .contains_key(&request_id)
        );
        assert_eq!(
            state.conversation_admission.snapshot(),
            (None, vec![request_id])
        );
        assert!(
            inbox
                .pending_for_person(&owner.person_id)
                .expect("no duplicate cancellation")
                .is_empty()
        );
        let foreign_owner = DesiredBeichenOwner {
            person_id: "f".repeat(64),
            identity_epoch: owner.identity_epoch,
        };
        assert_eq!(
            state.reset_native_conversations_for_reload(&foreign_owner),
            Err("identity.runtime_transition")
        );
    }

    #[test]
    fn conversation_short_submission_preserves_owner_and_cancel_fences() {
        for change in ["cancel", "identity_epoch", "worker_generation", "manager"] {
            let root = TestRoot::new();
            let (state, input, _) = conversation_context_fixture(&root, false);
            if change == "cancel" {
                input.cancellation.store(true, Ordering::Release);
            } else {
                let mut inner = state.inner.lock().expect("conversation state lock");
                match change {
                    "identity_epoch" => {
                        inner
                            .desired_owner
                            .as_mut()
                            .expect("desired owner")
                            .identity_epoch += 1
                    }
                    "worker_generation" => {
                        inner
                            .active
                            .as_mut()
                            .expect("active worker")
                            .worker_generation += 1
                    }
                    "manager" => inner.active = None,
                    _ => unreachable!(),
                }
            }
            let result = state.run_conversation(
                input,
                || {},
                |_| panic!("stale input cannot dispatch"),
                |_| Ok(()),
            );
            assert_eq!(
                result,
                Err(if change == "cancel" {
                    "beichen.request_cancelled"
                } else {
                    "beichen.request_owner_mismatch"
                }
                .to_owned())
            );
            assert!(
                state
                    .cancellations
                    .lock()
                    .expect("cancellations lock")
                    .is_empty()
            );
        }
    }

    #[test]
    fn conversation_formal_read_synchronizes_new_queries_not_pages_or_exact_reads() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&calls);
        let synchronize: FormalMemoryReadSync = Arc::new(move |person, request, _trace| {
            observed
                .lock()
                .expect("synchronization calls lock")
                .push((person.to_owned(), request.to_owned()));
            Ok(())
        });
        let synchronize = Mutex::new(Some(synchronize));
        let trace = TraceContext::root("1234567890abcdef1234567890abcdef", "1234567890abcdef")
            .expect("formal memory query trace");
        for dataset in [
            "formal_memory_context",
            "formal_memory",
            "formal_memory_dialogue",
        ] {
            synchronize_formal_memory_read(
                &synchronize,
                "person",
                "original-input",
                &trace,
                XINGSHI_BUSINESS_QUERY_OPERATION,
                &json!({"dataset": dataset, "offset": 0}),
            )
            .expect("synchronize initial query");
            synchronize_formal_memory_read(
                &synchronize,
                "person",
                "original-input",
                &trace,
                XINGSHI_BUSINESS_QUERY_OPERATION,
                &json!({"dataset": dataset, "cursor": "existing-page"}),
            )
            .expect("cursor page skips synchronization");
            synchronize_formal_memory_read(
                &synchronize,
                "person",
                "original-input",
                &trace,
                XINGSHI_BUSINESS_QUERY_OPERATION,
                &json!({"dataset": dataset, "offset": 50}),
            )
            .expect("offset page skips synchronization");
            synchronize_formal_memory_read(
                &synchronize,
                "person",
                "original-input",
                &trace,
                XINGSHI_BUSINESS_GET_OPERATION,
                &json!({"dataset": dataset}),
            )
            .expect("exact read skips synchronization");
        }
        assert_eq!(
            *calls.lock().expect("synchronization calls lock"),
            vec![("person".to_owned(), "original-input".to_owned()); 3]
        );
    }

    #[test]
    fn conversation_cancel_can_reach_its_run_without_bypassing_identity_fences() {
        let root = TestRoot::new();
        let (state, input, _) = conversation_context_fixture(&root, false);
        let lease = state
            .operation_lease(&input.request_id, &input.cancellation)
            .expect("current conversation operation lease");
        input.cancellation.store(true, Ordering::Release);
        assert_eq!(
            state.operation_owner_is_current(&lease),
            Err("beichen.request_cancelled")
        );
        assert_eq!(state.operation_identity_is_current(&lease), Ok(()));
        state
            .inner
            .lock()
            .expect("conversation state lock")
            .desired_owner
            .as_mut()
            .expect("desired owner")
            .identity_epoch += 1;
        assert_eq!(
            state.operation_identity_is_current(&lease),
            Err("beichen.request_owner_mismatch")
        );
    }

    #[test]
    fn conversation_guard_releases_fifo_but_retains_unpublished_durable_ingress() {
        let root = TestRoot::new();
        let program_root = root.0.join("program");
        fs::create_dir_all(program_root.join("_internal")).expect("sidecar resources fixture");
        fs::write(program_root.join("sidecar.exe"), b"fixture").expect("sidecar fixture");
        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.0.join("desktop-data")))
            .expect("layout");
        let state = DesktopBeichenState::with_runtime_override(layout, None);
        let person_id = "1".repeat(64);
        let record = DurableConversationRecord {
            request_id: "conversation-panic-request".to_owned(),
            person_id: person_id.clone(),
            identity_epoch: 1,
            worker_generation: 1,
            repair_mode: false,
            trace: TraceContext::root("1234567890abcdef1234567890abcdef", "1234567890abcdef")
                .expect("trace"),
            payload: json!({
                "text": "panic fixture",
                "session_id": "session-01",
                "actor_id": person_id,
                "actor_name": "Test User",
                "workspace_id": "personal",
                "activity_context": {},
                "attachments": []
            }),
            created_at_unix_ms: 10,
        };
        state
            .conversation_admission
            .enqueue_durable(&record)
            .expect("durable admission");
        state
            .conversation_admission
            .wait_for_turn(&record.request_id, &AtomicBool::new(false))
            .expect("claim request");
        state.cancellations.lock().expect("cancellations").insert(
            record.request_id.clone(),
            BeichenCancellationLease {
                person_id: record.person_id.clone(),
                identity_epoch: record.identity_epoch,
                worker_generation: record.worker_generation,
                repair_mode: false,
                manager: Arc::new(Mutex::new(
                    BeichenSidecarManager::new(
                        BeichenSidecarConfig::new(
                            program_root.join("sidecar.exe"),
                            program_root.join("_internal"),
                            root.0.join("worker-data"),
                        )
                        .expect("sidecar config"),
                    )
                    .expect("sidecar manager"),
                )),
                cancellation: Arc::new(AtomicBool::new(false)),
                kind: BeichenOperationKind::Conversation,
                admitted_at: Instant::now(),
            },
        );

        {
            let cancellation = state.cancellations.lock().expect("cancellations")
                [&record.request_id]
                .cancellation
                .clone();
            let _guard = ConversationOperationGuard {
                state: &state,
                request_id: &record.request_id,
                cancellation: &cancellation,
                committed: false,
            };
        }

        assert!(
            !state
                .cancellations
                .lock()
                .expect("cancellations")
                .contains_key(&record.request_id)
        );
        let pending = state
            .conversation_admission
            .pending_durable_records()
            .expect("durable record retained");
        assert_eq!(pending, vec![record]);

        state
            .conversation_admission
            .enqueue("next-request")
            .expect("next request admitted");
        state
            .conversation_admission
            .wait_for_turn("next-request", &AtomicBool::new(false))
            .expect("next request starts");
        state.conversation_admission.finish("next-request");
    }

    #[test]
    fn passive_readiness_does_not_mutate_a_busy_conversation_worker() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.0.join("desktop-data")))
            .expect("layout");
        let state = DesktopBeichenState::with_runtime_override(layout, None);
        let person_id = "1".repeat(64);
        let identity_epoch = state.bind_person(&person_id).expect("bind owner");
        let program_root = root.0.join("program");
        fs::create_dir_all(program_root.join("_internal")).expect("runtime resources");
        let sidecar = program_root.join("beichen-sidecar.exe");
        fs::write(&sidecar, b"test sidecar fixture").expect("sidecar fixture");
        let config = BeichenSidecarConfig::new(
            sidecar,
            program_root.join("_internal"),
            root.0.join("worker-data"),
        )
        .expect("sidecar config");
        let manager = Arc::new(Mutex::new(
            BeichenSidecarManager::new(config).expect("sidecar manager"),
        ));
        let recovery = BeichenRecoveryCoordinator::new(&state.data_root, &person_id)
            .expect("recovery coordinator");
        let writer_lease = recovery.acquire_writer_lease().expect("writer lease");
        let worker_generation = 41;
        let cancellation = Arc::new(AtomicBool::new(false));
        {
            let mut inner = state.inner.lock().expect("state");
            inner.active = Some(ActiveBeichen {
                person_id: person_id.clone(),
                identity_epoch,
                worker_generation,
                repair_mode: false,
                manager: manager.clone(),
                frontend_embed_info: None,
                recovery,
                _writer_lease: writer_lease,
                prepared_generation: None,
            });
            inner.lifecycle = DesktopBeichenLifecycle::NormalReady;
            inner.next_worker_generation = 42;
        }
        state.sidecar_pid.store(4242, Ordering::Release);
        state.cancellations.lock().expect("cancellations").insert(
            "conversation-1".to_owned(),
            BeichenCancellationLease {
                person_id: person_id.clone(),
                identity_epoch,
                worker_generation,
                repair_mode: false,
                manager: manager.clone(),
                cancellation: cancellation.clone(),
                kind: BeichenOperationKind::Conversation,
                admitted_at: Instant::now(),
            },
        );

        let conversation_manager = manager.lock().expect("conversation manager");
        state
            .ensure_person_ready(&person_id)
            .expect("busy published worker is still ready");

        let inner = state.inner.lock().expect("state");
        let active = inner.active.as_ref().expect("active worker");
        assert!(DesktopBeichenState::active_matches_published_state(
            &inner, active, false
        ));
        assert!(
            !DesktopBeichenState::active_matches_published_state(&inner, active, true),
            "an explicit normal restart must never reuse the published worker"
        );
        assert!(Arc::ptr_eq(&active.manager, &manager));
        assert_eq!(active.identity_epoch, identity_epoch);
        assert_eq!(active.worker_generation, worker_generation);
        assert_eq!(inner.next_worker_generation, 42);
        assert_eq!(inner.lifecycle, DesktopBeichenLifecycle::NormalReady);
        assert_eq!(state.sidecar_pid.load(Ordering::Acquire), 4242);
        assert!(!cancellation.load(Ordering::Acquire));
        assert_eq!(state.cancellations.lock().expect("cancellations").len(), 1);
        drop(inner);
        drop(conversation_manager);
    }

    #[test]
    fn passive_readiness_fails_closed_without_replacing_a_nonready_worker() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.0.join("desktop-data")))
            .expect("layout");
        let state = DesktopBeichenState::with_runtime_override(layout, None);
        let person_id = "1".repeat(64);
        let identity_epoch = state.bind_person(&person_id).expect("bind owner");
        let program_root = root.0.join("program");
        fs::create_dir_all(program_root.join("_internal")).expect("runtime resources");
        let sidecar = program_root.join("beichen-sidecar.exe");
        fs::write(&sidecar, b"test sidecar fixture").expect("sidecar fixture");
        let config = BeichenSidecarConfig::new(
            sidecar,
            program_root.join("_internal"),
            root.0.join("worker-data"),
        )
        .expect("sidecar config");
        let manager = Arc::new(Mutex::new(
            BeichenSidecarManager::new(config).expect("sidecar manager"),
        ));
        let recovery = BeichenRecoveryCoordinator::new(&state.data_root, &person_id)
            .expect("recovery coordinator");
        let writer_lease = recovery.acquire_writer_lease().expect("writer lease");
        {
            let mut inner = state.inner.lock().expect("state");
            inner.active = Some(ActiveBeichen {
                person_id: person_id.clone(),
                identity_epoch,
                worker_generation: 7,
                repair_mode: false,
                manager: manager.clone(),
                frontend_embed_info: None,
                recovery,
                _writer_lease: writer_lease,
                prepared_generation: None,
            });
            inner.lifecycle = DesktopBeichenLifecycle::NormalReady;
            inner.next_worker_generation = 8;
        }

        assert_eq!(
            state.ensure_person_ready(&person_id),
            Err("beichen.not_ready")
        );
        let inner = state.inner.lock().expect("state");
        let active = inner.active.as_ref().expect("active worker retained");
        assert!(Arc::ptr_eq(&active.manager, &manager));
        assert_eq!(active.worker_generation, 7);
        assert_eq!(inner.next_worker_generation, 8);
        assert_eq!(inner.lifecycle, DesktopBeichenLifecycle::NormalReady);
        drop(inner);

        let poisoned = manager.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.lock().expect("manager lock");
            panic!("poison passive readiness manager lock");
        })
        .join();
        assert_eq!(
            state.ensure_person_ready(&person_id),
            Err("beichen.state_unavailable")
        );
        let inner = state.inner.lock().expect("state");
        let active = inner.active.as_ref().expect("poisoned worker retained");
        assert!(Arc::ptr_eq(&active.manager, &manager));
        assert_eq!(active.worker_generation, 7);
        assert_eq!(inner.next_worker_generation, 8);
    }

    #[test]
    fn manual_repair_rejects_busy_normal_worker_without_mutating_state() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.0.join("desktop-data")))
            .expect("layout");
        let state = DesktopBeichenState::with_runtime_override(layout, None);
        let person_id = "1".repeat(64);
        let identity_epoch = state.bind_person(&person_id).expect("bind owner");
        let program_root = root.0.join("program");
        fs::create_dir_all(program_root.join("_internal")).expect("runtime resources");
        let sidecar = program_root.join("beichen-sidecar.exe");
        fs::write(&sidecar, b"test sidecar fixture").expect("sidecar fixture");
        let config = BeichenSidecarConfig::new(
            sidecar,
            program_root.join("_internal"),
            root.0.join("worker-data"),
        )
        .expect("sidecar config");
        let manager = Arc::new(Mutex::new(
            BeichenSidecarManager::new(config).expect("sidecar manager"),
        ));
        let readiness = manager.lock().expect("manager").readiness();
        let recovery = BeichenRecoveryCoordinator::new(&state.data_root, &person_id)
            .expect("recovery coordinator");
        let writer_lease = recovery.acquire_writer_lease().expect("writer lease");
        {
            let mut inner = state.inner.lock().expect("state");
            inner.active = Some(ActiveBeichen {
                person_id: person_id.clone(),
                identity_epoch,
                worker_generation: 7,
                repair_mode: false,
                manager: manager.clone(),
                frontend_embed_info: None,
                recovery,
                _writer_lease: writer_lease,
                prepared_generation: None,
            });
            inner.lifecycle = DesktopBeichenLifecycle::NormalReady;
            inner.next_worker_generation = 8;
        }
        state.sidecar_pid.store(4242, Ordering::Release);

        // A request owns the manager mutex for its lifetime. Contention is a
        // healthy busy worker, not evidence that the lifecycle needs repair.
        let busy_manager = manager.lock().expect("busy manager");
        assert_eq!(
            state.enter_repair_for_person(&person_id),
            Err("beichen.repair_not_allowed")
        );
        drop(busy_manager);

        let inner = state.inner.lock().expect("state");
        let active = inner.active.as_ref().expect("normal worker retained");
        assert!(Arc::ptr_eq(&active.manager, &manager));
        assert_eq!(active.identity_epoch, identity_epoch);
        assert!(!active.repair_mode);
        assert_eq!(inner.lifecycle, DesktopBeichenLifecycle::NormalReady);
        assert_eq!(inner.next_worker_generation, 8);
        assert!(inner.incident.is_none());
        assert!(inner.diagnostic_code.is_none());
        assert_eq!(state.sidecar_pid.load(Ordering::Acquire), 4242);
        assert_eq!(manager.lock().expect("manager").readiness(), readiness);
        assert!(
            BeichenRecoveryCoordinator::new(&state.data_root, &person_id)
                .expect("recovery coordinator")
                .current_incident()
                .expect("incident state")
                .is_none()
        );
    }

    #[test]
    fn manual_repair_after_identity_change_uses_the_new_owners_recovery_root() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.0.join("desktop-data")))
            .expect("layout");
        let state = DesktopBeichenState::with_runtime_override(layout, None);
        let old_person_id = "1".repeat(64);
        let new_person_id = "2".repeat(64);
        let old_identity_epoch = state.bind_person(&old_person_id).expect("bind old owner");
        let program_root = root.0.join("program");
        fs::create_dir_all(program_root.join("_internal")).expect("runtime resources");
        let sidecar = program_root.join("beichen-sidecar.exe");
        fs::write(&sidecar, b"test sidecar fixture").expect("sidecar fixture");
        let config = BeichenSidecarConfig::new(
            sidecar,
            program_root.join("_internal"),
            root.0.join("worker-data"),
        )
        .expect("sidecar config");
        let manager = Arc::new(Mutex::new(
            BeichenSidecarManager::new(config).expect("sidecar manager"),
        ));
        let old_recovery = BeichenRecoveryCoordinator::new(&state.data_root, &old_person_id)
            .expect("old recovery coordinator");
        let writer_lease = old_recovery.acquire_writer_lease().expect("writer lease");
        {
            let mut inner = state.inner.lock().expect("state");
            inner.active = Some(ActiveBeichen {
                person_id: old_person_id.clone(),
                identity_epoch: old_identity_epoch,
                worker_generation: 1,
                repair_mode: false,
                manager,
                frontend_embed_info: None,
                recovery: old_recovery.clone(),
                _writer_lease: writer_lease,
                prepared_generation: None,
            });
            inner.lifecycle = DesktopBeichenLifecycle::NormalReady;
        }

        let new_identity_epoch = state.bind_person(&new_person_id).expect("bind new owner");
        let owner = DesiredBeichenOwner {
            person_id: new_person_id.clone(),
            identity_epoch: new_identity_epoch,
        };
        let recovery = {
            let inner = state.inner.lock().expect("state");
            state
                .recovery_for_manual_repair(&inner, &owner)
                .expect("new owner recovery coordinator")
        };
        let incident = recovery
            .record_framework_failure(
                "beichen.manual_repair_requested",
                Some("manual_repair_control"),
                None,
            )
            .expect("record new owner incident");

        assert_eq!(incident.person_id, new_person_id);
        assert!(
            old_recovery
                .current_incident()
                .expect("old incident state")
                .is_none(),
            "manual repair must not write into the previous owner's recovery root"
        );
    }

    #[test]
    fn offline_pause_returns_within_budget_when_a_request_holds_the_manager_lock() {
        let root = TestRoot::new();
        let program_root = root.0.join("program");
        fs::create_dir_all(&program_root).expect("program root");
        let executable = program_root.join("test-sidecar.exe");
        fs::write(&executable, b"test sidecar fixture").expect("test sidecar fixture");
        let resources = program_root.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let config = BeichenSidecarConfig::new(executable, resources, root.0.join("data"))
            .expect("sidecar config");
        let manager = Arc::new(Mutex::new(
            BeichenSidecarManager::new(config).expect("sidecar manager"),
        ));
        let _request_manager_lock = manager.lock().expect("request manager lock");
        let started = Instant::now();

        assert!(
            matches!(
                lock_beichen_manager_until(
                    &manager,
                    started + Duration::from_millis(120),
                    "beichen.offline_pause_timed_out",
                ),
                Err("beichen.offline_pause_timed_out")
            ),
            "manager contention must respect the caller deadline"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "offline pause exceeded its bounded failure contract"
        );
    }

    #[test]
    fn llm_role_status_returns_busy_without_waiting_for_the_request_manager() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");
        let _request_manager_lock = state.inner.lock().expect("request manager lock");

        let error = state
            .llm_role_status(&"1".repeat(64), &trace)
            .expect_err("busy role status must fail fast");

        assert_eq!(error.code, "beichen.llm_role_status_busy");
    }

    #[test]
    fn llm_role_status_observation_never_waits_or_returns_an_unlabelled_cache() {
        let root = TestRoot::new();
        let (state, input, manager) = conversation_context_fixture(&root, false);
        let person_id = "1".repeat(64);
        let busy = Err("beichen.llm_role_status_busy");
        let started = Instant::now();
        assert_eq!(
            state.llm_role_status_observation(&person_id, &input.trace),
            busy
        );
        state
            .cancellations
            .lock()
            .expect("clear fixture work")
            .clear();
        {
            let _held = state.inner.lock().expect("state contention");
            assert_eq!(
                state.llm_role_status_observation(&person_id, &input.trace),
                busy
            );
        }
        {
            let _held = state.cancellations.lock().expect("admission contention");
            assert_eq!(
                state.llm_role_status_observation(&person_id, &input.trace),
                busy
            );
        }
        {
            let _held = state
                .profile_transition
                .write()
                .expect("profile transition");
            assert_eq!(
                state.llm_role_status_observation(&person_id, &input.trace),
                busy
            );
        }
        {
            let _held = manager.lock().expect("business manager contention");
            assert_eq!(
                state.llm_role_status_observation(&person_id, &input.trace),
                busy
            );
        }
        {
            let _priority = BeichenBusinessIntent::new(&state.observation_business_waiters);
            assert_eq!(
                state.llm_role_status_observation(&person_id, &input.trace),
                busy
            );
        }
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "busy observation must not wait for any owner lock"
        );
        let mut cache = state
            .llm_role_status_cache
            .lock()
            .expect("held stale cache");
        *cache = Some(CachedBeichenLlmRoleStatus {
            person_id: person_id.clone(),
            pid: 1,
            status: llm_role_status_fixture("2026-09-30T00:00:00Z"),
        });
        assert_eq!(
            state.llm_role_status_observation(&person_id, &input.trace),
            Err("beichen.not_ready")
        );
        assert_eq!(
            manager.lock().expect("worker untouched").snapshot().phase,
            ProcessPhase::Stopped
        );
    }

    #[test]
    fn conversation_history_observation_yields_without_admitting_business_work() {
        use PassiveOwnerObservationError::{Busy, Failed};

        let root = TestRoot::new();
        let (state, input, manager) = conversation_context_fixture(&root, false);
        let person_id = "1".repeat(64);
        let read = |actor_id: &str| {
            state.exchange_passive_owner_observation(
                BEICHEN_CONVERSATION_HISTORY_MESSAGES_OPERATION,
                &input.trace,
                actor_id,
                json!({"workspace_id": DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
                "actor_id": actor_id, "session_id": "desktop-conversation", "cursor": null}),
            )
        };
        let read_current = || read(&person_id);
        let admission_busy = Err(Busy("admission_busy"));
        let started = Instant::now();
        assert_eq!(read_current(), admission_busy);
        state.cancellations.lock().expect("fixture work").clear();
        {
            let _held = state.inner.lock().expect("state contention");
            assert_eq!(read_current(), Err(Busy("owner_state_busy")));
        }
        {
            let _held = state.cancellations.lock().expect("admission contention");
            assert_eq!(read_current(), admission_busy);
        }
        {
            let _held = state
                .profile_transition
                .write()
                .expect("profile transition");
            assert_eq!(read_current(), Err(Busy("profile_transition_busy")));
        }
        {
            let _held = manager.lock().expect("worker contention");
            assert_eq!(read_current(), Err(Busy("worker_lock_busy")));
        }
        {
            let _priority = BeichenBusinessIntent::new(&state.observation_business_waiters);
            assert_eq!(read_current(), admission_busy);
        }
        assert!(started.elapsed() < Duration::from_millis(100));
        assert_eq!(read_current(), Err(Failed("beichen.not_ready")));
        assert_eq!(
            read(&"2".repeat(64)),
            Err(Failed("beichen.identity_owner_mismatch"))
        );
        assert!(
            state
                .cancellations
                .lock()
                .expect("no business lease")
                .is_empty()
        );
        assert_eq!(
            manager.lock().expect("worker untouched").snapshot().phase,
            ProcessPhase::Stopped
        );
    }

    #[test]
    fn framework_state_readers_yield_without_admitting_business_work() {
        let root = TestRoot::new();
        let (state, input, _) = conversation_context_fixture(&root, false);
        let person_id = "1".repeat(64);
        for operation in [
            "framework.profile.read",
            "framework.history.messages",
            "framework.runs.observe",
        ] {
            let error = state
                .framework_operation(&person_id, operation, json!({}), &input.trace)
                .expect_err("business request has priority");
            assert_eq!(error.code, "beichen.conversation_history_busy");
        }
        assert_eq!(
            state.observe_beichen_self_identity_name(&person_id, input.trace),
            Err("beichen.self_identity_name_pending")
        );
    }

    #[test]
    fn framework_pdi_recovery_operations_reach_existing_readiness_fence_only() {
        let root = TestRoot::new();
        let (state, input, manager) = conversation_context_fixture(&root, false);
        state.cancellations.lock().expect("fixture work").clear();
        let person_id = "1".repeat(64);
        let first_sequence = state.llm_request_sequence.load(Ordering::Relaxed);
        for operation in [
            "framework.pdi.activation.resume_evidence",
            "framework.pdi.workbench.owner.read",
            "framework.pdi.workbench.run.rebind",
            "framework.pdi.workbench.accepted.read",
        ] {
            let error = state
                .framework_operation(&person_id, operation, json!({}), &input.trace)
                .expect_err("an admitted recovery operation still requires a ready worker");
            assert_eq!(error.code, "beichen.not_ready", "{operation}");
        }
        let recovery_sequence = state.llm_request_sequence.load(Ordering::Relaxed);
        assert_eq!(recovery_sequence, first_sequence + 4);
        for operation in [
            "framework.pdi.workbench.prepare",
            "framework.pdi.workbench.accepted.read.extra",
            "framework.pdi.workbench.run.replay",
            "framework.pdi.activation.resume_evidence.extra",
        ] {
            let error = state
                .framework_operation(&person_id, operation, json!({}), &input.trace)
                .expect_err("native-only and unknown operations cannot reach the sidecar");
            assert_eq!(error.code, "beichen.request_invalid", "{operation}");
        }
        assert_eq!(state.llm_request_sequence.load(Ordering::Relaxed), recovery_sequence);
        assert!(state.cancellations.lock().expect("no admitted work").is_empty());
        assert_eq!(manager.lock().expect("untouched worker").snapshot().phase, ProcessPhase::Stopped);
    }

    #[test]
    fn llm_role_status_observation_rejects_malformed_snapshot_fields() {
        let mut status = llm_role_status_fixture("2026-09-30T10:20:30.123456+00:00");
        status.schema_version = "1.0".to_owned();
        status.runtime.status = "healthy".to_owned();
        for role in [
            &mut status.roles.primary_chat,
            &mut status.roles.vision,
            &mut status.roles.tts,
            &mut status.roles.stt,
            &mut status.roles.embedding,
            &mut status.roles.rerank,
        ] {
            role.availability = "ready".to_owned();
        }
        let valid = serde_json::to_value(&status).expect("producer snapshot");
        assert_eq!(
            decode_llm_role_status_observation(valid.clone()),
            Ok(status)
        );
        for (pointer, malformed) in [
            ("/schema_version", "future-schema"),
            ("/captured_at", "not-a-timestamp"),
            ("/runtime/status", "unrecognised-health"),
            ("/activity/state", "unrecognised-activity"),
            ("/activity/role", "unknown-role"),
            ("/activity/operation", "delete-config"),
            ("/activity/started_at", "C:/private/input.txt"),
            ("/roles/primary_chat/availability", "unknown-availability"),
            ("/roles/stt/last_failed_at", "not-a-timestamp"),
        ] {
            let mut attacked = valid.clone();
            *attacked.pointer_mut(pointer).expect("field to corrupt") = json!(malformed);
            assert_eq!(
                decode_llm_role_status_observation(attacked),
                Err("beichen.response_invalid"),
                "field {pointer}"
            );
        }
        for health in ["healthy", "degraded", "stopped", "unavailable"] {
            let mut running = valid.clone();
            running["runtime"]["status"] = json!(health);
            running["activity"]["state"] = json!("running");
            running["activity"]["role"] = json!("vision");
            running["activity"]["operation"] = json!("chat");
            running["activity"]["started_at"] = json!("2026-09-30T10:20:30+00:00");
            assert!(
                decode_llm_role_status_observation(running).is_ok(),
                "existing producer health {health} and uncoupled role/operation stay valid"
            );
        }
    }

    #[test]
    fn busy_llm_role_status_uses_only_the_matching_person_and_pid_cache() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let person_id = "1".repeat(64);
        let status = llm_role_status_fixture("cached");
        state.sidecar_pid.store(7, Ordering::Release);
        *state
            .llm_role_status_cache
            .lock()
            .expect("role status cache") = Some(CachedBeichenLlmRoleStatus {
            person_id: person_id.clone(),
            pid: 7,
            status: status.clone(),
        });
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");
        let _request_manager_lock = state.inner.lock().expect("request manager lock");

        assert_eq!(
            state
                .llm_role_status(&person_id, &trace)
                .expect("matching busy cache"),
            status
        );
        assert_eq!(
            state
                .llm_role_status(&"2".repeat(64), &trace)
                .expect_err("another person cannot use the cache")
                .code,
            "beichen.llm_role_status_busy"
        );
        state.sidecar_pid.store(8, Ordering::Release);
        assert_eq!(
            state
                .llm_role_status(&person_id, &trace)
                .expect_err("another pid cannot use the cache")
                .code,
            "beichen.llm_role_status_busy"
        );
    }

    #[test]
    fn sidecar_pid_change_invalidates_the_llm_role_status_cache() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        state.sidecar_pid.store(7, Ordering::Release);
        *state
            .llm_role_status_cache
            .lock()
            .expect("role status cache") = Some(CachedBeichenLlmRoleStatus {
            person_id: "1".repeat(64),
            pid: 7,
            status: llm_role_status_fixture("cached"),
        });

        state.record_sidecar_pid(Some(8));

        assert!(
            state
                .llm_role_status_cache
                .lock()
                .expect("role status cache")
                .is_none()
        );
    }

    #[test]
    fn inactive_deactivation_clears_all_process_scoped_caches() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        state.sidecar_pid.store(7, Ordering::Release);
        *state
            .llm_role_status_cache
            .lock()
            .expect("role status cache") = Some(CachedBeichenLlmRoleStatus {
            person_id: "1".repeat(64),
            pid: 7,
            status: llm_role_status_fixture("cached"),
        });
        *state.frontend_cache.lock().expect("frontend cache") = Some(CachedBeichenFrontend {
            person_id: "1".repeat(64),
            identity_epoch: 1,
            worker_generation: 1,
            pid: 7,
            info: BeichenFrontendEmbedInfo {
                url: format!(
                    "http://127.0.0.1:8765/settings#access_token={}",
                    "a".repeat(64)
                ),
                ..Default::default()
            },
        });

        state
            .deactivate(StopReason::UserRequest)
            .expect("inactive deactivation");

        assert_eq!(state.sidecar_pid.load(Ordering::Acquire), 0);
        assert!(
            state
                .llm_role_status_cache
                .lock()
                .expect("role status cache")
                .is_none()
        );
        assert!(
            state
                .frontend_cache
                .lock()
                .expect("frontend cache")
                .is_none()
        );
    }

    #[test]
    fn llm_role_status_does_not_start_an_inactive_sidecar() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");

        let error = state
            .llm_role_status(&"1".repeat(64), &trace)
            .expect_err("inactive role status must remain unavailable");

        assert_eq!(error.code, "beichen.identity_owner_mismatch");
        assert!(state.inner.lock().expect("state").active.is_none());
    }

    #[test]
    fn frontend_reachability_uses_only_the_validated_loopback_port() {
        let listener =
            std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback frontend");
        let port = listener.local_addr().expect("frontend address").port();
        let responder = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept health probe");
            let mut request = [0_u8; 1024];
            let read = stream.read(&mut request).expect("read health probe");
            assert!(request[..read].starts_with(b"GET /api/frontend/liveness HTTP/1.1\r\n"));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .expect("write health response");
        });
        let info = BeichenFrontendEmbedInfo {
            url: format!(
                "http://127.0.0.1:{port}/settings#access_token={}",
                "a".repeat(64)
            ),
            ..Default::default()
        };

        assert!(frontend_loopback_reachable(&info));
        responder.join().expect("health responder");
        assert!(!frontend_loopback_reachable(&info));
    }

    #[test]
    fn cached_frontend_is_not_reused_without_its_runtime_owner() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let listener =
            std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback frontend");
        let port = listener.local_addr().expect("frontend address").port();
        let info = BeichenFrontendEmbedInfo {
            url: format!(
                "http://127.0.0.1:{port}/settings#access_token={}",
                "a".repeat(64)
            ),
            ..Default::default()
        };
        let person_id = "1".repeat(64);
        *state.frontend_cache.lock().expect("frontend cache") = Some(CachedBeichenFrontend {
            person_id: person_id.clone(),
            identity_epoch: 1,
            worker_generation: 1,
            pid: 7,
            info,
        });
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");

        let error = state
            .frontend_embed_info(&person_id, "cached-frontend".to_owned(), trace, false)
            .expect_err("cache without the bound runtime owner must be rejected");

        assert_eq!(error, "beichen.identity_owner_mismatch");
    }

    #[test]
    fn cached_frontend_terminal_snapshot_and_cancel_do_not_wait_for_conversation_manager() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let data = root.0.join("data");
        let layout = DataRootLayout::initialize(&executable, Some(&data)).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let person_id = "1".repeat(64);
        let identity_epoch = state.bind_person(&person_id).expect("bind owner");
        let program_root = root.0.join("program");
        fs::create_dir_all(&program_root).expect("program root");
        let resources = program_root.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let sidecar = program_root.join("test-sidecar.exe");
        fs::write(&sidecar, b"test sidecar fixture").expect("sidecar fixture");
        let manager = Arc::new(Mutex::new(
            BeichenSidecarManager::new(
                BeichenSidecarConfig::new(sidecar, resources, root.0.join("worker-data"))
                    .expect("sidecar config"),
            )
            .expect("sidecar manager"),
        ));
        let recovery = BeichenRecoveryCoordinator::new(&state.data_root, &person_id)
            .expect("recovery coordinator");
        let writer_lease = recovery.acquire_writer_lease().expect("writer lease");
        let worker_generation = 7;
        let pid = 4242;
        let listener =
            std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback frontend");
        let port = listener.local_addr().expect("frontend address").port();
        let info = BeichenFrontendEmbedInfo {
            url: format!(
                "http://127.0.0.1:{port}/settings#access_token={}",
                "a".repeat(64)
            ),
            ..Default::default()
        };
        {
            let mut inner = state.inner.lock().expect("state");
            inner.active = Some(ActiveBeichen {
                person_id: person_id.clone(),
                identity_epoch,
                worker_generation,
                repair_mode: false,
                manager: manager.clone(),
                frontend_embed_info: Some((pid, info.clone())),
                recovery,
                _writer_lease: writer_lease,
                prepared_generation: None,
            });
            inner.lifecycle = DesktopBeichenLifecycle::NormalReady;
        }
        state.sidecar_pid.store(u64::from(pid), Ordering::Release);
        *state.frontend_cache.lock().expect("frontend cache") = Some(CachedBeichenFrontend {
            person_id: person_id.clone(),
            identity_epoch,
            worker_generation,
            pid,
            info: info.clone(),
        });
        let cancellation = Arc::new(AtomicBool::new(false));
        state.cancellations.lock().expect("cancellations").insert(
            "conversation-1".to_owned(),
            BeichenCancellationLease {
                person_id: person_id.clone(),
                identity_epoch,
                worker_generation,
                repair_mode: false,
                manager: manager.clone(),
                cancellation: cancellation.clone(),
                kind: BeichenOperationKind::Conversation,
                admitted_at: Instant::now(),
            },
        );

        let _conversation_manager = manager.lock().expect("conversation manager");
        let responder = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept health probe");
            let mut request = [0_u8; 1024];
            let read = stream.read(&mut request).expect("read health probe");
            assert!(request[..read].starts_with(b"GET /api/frontend/liveness HTTP/1.1\r\n"));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .expect("write health response");
        });
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");
        assert_eq!(
            state
                .frontend_embed_info(
                    &person_id,
                    "cached-frontend-during-conversation".to_owned(),
                    trace,
                    false,
                )
                .expect("cached settings frontend"),
            info
        );
        responder.join().expect("health responder");

        let started = Instant::now();
        assert_eq!(
            state
                .terminal_frontend_embed_info(&person_id)
                .expect("terminal snapshot endpoint"),
            info
        );
        assert!(
            state
                .cancel_conversation("conversation-1", &person_id)
                .expect("cancel conversation")
        );
        assert!(cancellation.load(Ordering::Acquire));
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn resource_tools_are_progressively_disclosed_and_require_a_refreshed_cache() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        state
            .install_resource_tools(ResourceToolService::new(
                Arc::new(ControlledFileRegistry::default()),
                Arc::new(ResourceLocationCache::default()),
            ))
            .expect("install resource tools");
        let context = state
            .personal_tool_visibility(&"1".repeat(64), Some("personal"))
            .expect("personal visibility");
        let mut gateway = state.tool_gateway.lock().expect("gateway");
        let catalog = gateway
            .search(
                &context,
                &YichenToolGatewaySearchRequest {
                    query: Some("resource".to_owned()),
                    package_id: Some("yichen.resource".to_owned()),
                    limit: 20,
                    cursor: None,
                },
            )
            .expect("search resource tools");
        assert_eq!(catalog.tools.len(), 4);
        let disclosure = gateway
            .describe(
                &context,
                &YichenToolGatewayDescribeRequest {
                    catalog: catalog.catalog,
                    tool_id: RESOURCE_CREDENTIAL_READ_TOOL_ID.to_owned(),
                },
            )
            .expect("describe resource tool");
        let preparation = gateway
            .prepare(
                &context,
                &YichenToolGatewayPrepareRequest {
                    invocation_id: "resource-tool-test".to_owned(),
                    tool_id: RESOURCE_CREDENTIAL_READ_TOOL_ID.to_owned(),
                    catalog: disclosure.receipt.catalog.clone(),
                    disclosure: disclosure.receipt,
                    arguments: json!({"resource_id": 1}),
                    idempotency: None,
                },
                "0123456789abcdef0123456789abcdef",
            )
            .expect("prepare read tool");
        let result = gateway
            .invoke(
                &context,
                &YichenToolGatewayInvokeRequest {
                    preparation_id: preparation.preparation_id,
                    user_confirmed: false,
                },
                "0123456789abcdef0123456789abcdef",
            )
            .expect("invoke read tool");
        assert_eq!(result.status, YichenToolCallStatus::Failed);
        assert_eq!(
            result.error.expect("refresh error").code,
            "resource.refresh_required"
        );
    }

    #[test]
    fn unrefreshed_gateway_search_returns_a_successful_empty_catalog() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let person_id = "1".repeat(64);
        state
            .set_personal_visible_provider_modules(&person_id, Some(BTreeSet::new()))
            .expect("fail-closed visibility");
        let visibility = state
            .personal_tool_visibility(&person_id, Some("personal"))
            .expect("personal visibility");
        let request = SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "parent-01".to_owned(),
            gateway_request_id: "gateway-01".to_owned(),
            operation: YICHEN_TOOL_GATEWAY_SEARCH_OPERATION.to_owned(),
            payload: json!({"query": "llm", "package_id": null, "limit": 20}),
        };

        let result = dispatch_tool_gateway(
            &state.tool_gateway,
            &visibility,
            "0123456789abcdef0123456789abcdef",
            &request,
        )
        .expect("unrefreshed search remains a valid empty result");

        assert_eq!(result["packages"], json!([]));
        assert_eq!(result["tools"], json!([]));
        assert_eq!(result["total"], json!(0));
        assert_eq!(result["truncated"], json!(false));
        assert_eq!(result["next_cursor"], Value::Null);
        assert!(result["catalog"].is_object());
    }

    #[test]
    fn speech_feedback_authority_publishes_to_original_not_current_desktop_session() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.0.join("data")))
            .expect("data layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let person_id = "1".repeat(64);
        *state.current_desktop_outbound_scope.lock().expect("scope") =
            Some(TrustedDesktopRouteScope {
                owner_id: person_id.clone(),
                principal_id: "a".repeat(64),
                workspace_id: "workspace-personal".to_owned(),
                session_id: "newly-opened-session".to_owned(),
                worker_generation: 7,
            });
        let delivered = Arc::new(Mutex::new(Vec::new()));
        state
            .attach_desktop_outbound_sink({
                let delivered = Arc::clone(&delivered);
                move |_, response_id, session_id, text| {
                    delivered.lock().expect("delivered").push((
                        response_id.to_owned(),
                        session_id.to_owned(),
                        text.to_owned(),
                    ));
                    Ok("native-delivery".to_owned())
                }
            })
            .expect("sink");
        let call = |operation: &str, payload: Value| {
            dispatch_connector_ingress_host_gateway(
                &state.tool_gateway,
                &state.personal_tool_permissions,
                &state.personal_visible_provider_modules,
                &state.connector_ingress_host_authorities,
                &state.current_desktop_outbound_scope,
                &state.xingshi_cognition_reader,
                state.cognition_chain_diagnostics.as_ref(),
                &state.xingshi_formal_gateway,
                &state.desktop_outbound_sink,
                &person_id,
                None,
                || None,
                &state.workbench_delivery_store_path,
                &SidecarHostRequest {
                    protocol_version: 2,
                    parent_request_id: "connector-broker".to_owned(),
                    gateway_request_id: "speech-fact".to_owned(),
                    operation: operation.to_owned(),
                    payload,
                },
                None,
            )
        };
        let event_id = "evt_11111111111111111111111111111111";
        let run_id = "run_22222222222222222222222222222222";
        let response_id = "resp_33333333333333333333333333333333";
        let issued = call(CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION, json!({
            "event_id": event_id, "source_adapter": "native.interaction.main",
            "source_instance_id": "native-default", "actor_external_id": "beichen-speech-delivery",
            "session_id": "original-session",
        })).expect("issue service authority");
        let token = issued["authority_token"].as_str().expect("token");
        call(
            CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
            json!({
                "authority_token": token, "event_id": event_id, "run_id": run_id,
            }),
        )
        .expect("bind");
        let publish = |session_id: &str| {
            json!({
                "authority_token": token, "run_id": run_id,
                "operation": DESKTOP_RESPONSE_PUBLISH_OPERATION,
                "payload": {"response_id": response_id, "session_id": session_id, "text": "Speech failed; text delivered."},
            })
        };
        assert!(
            call(
                CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
                publish("newly-opened-session")
            )
            .is_err()
        );
        assert_eq!(
            call(
                CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
                publish("original-session")
            )
            .expect("publish")["accepted"],
            true
        );
        assert_eq!(
            delivered.lock().expect("delivered").as_slice(),
            &[(
                response_id.to_owned(),
                "original-session".to_owned(),
                "Speech failed; text delivered.".to_owned(),
            )]
        );
    }

    fn connector_ingress_host_authority_fixture(root: &TestRoot) -> (DesktopBeichenState, String) {
        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.0.join("data")))
            .expect("data layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let person_id = "1".repeat(64);
        *state
            .current_desktop_outbound_scope
            .lock()
            .expect("desktop scope") = Some(TrustedDesktopRouteScope {
            owner_id: person_id.clone(),
            principal_id: "a".repeat(64),
            workspace_id: "workspace-personal".to_owned(),
            session_id: "session-desktop".to_owned(),
            worker_generation: 7,
        });
        (state, person_id)
    }

    #[test]
    fn connector_ingress_framework_transport_pins_only_normalized_cognition_scope() {
        let root = TestRoot::new();
        let (state, person) = connector_ingress_host_authority_fixture(&root);
        let issue = |payload| dispatch_connector_ingress_host_gateway(
            &state.tool_gateway,
            &state.personal_tool_permissions,
            &state.personal_visible_provider_modules,
            &state.connector_ingress_host_authorities,
            &state.current_desktop_outbound_scope,
            &state.xingshi_cognition_reader,
            state.cognition_chain_diagnostics.as_ref(),
            &state.xingshi_formal_gateway,
            &state.desktop_outbound_sink,
            &person,
            None,
            || None,
            &state.workbench_delivery_store_path,
            &SidecarHostRequest {
                protocol_version: 2,
                parent_request_id: "connector-broker".to_owned(),
                gateway_request_id: "gateway-issue".to_owned(),
                operation: CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION.to_owned(),
                payload,
            },
            None,
        );
        let workspace = "a".repeat(32);
        let actor = "b".repeat(32);
        let conversation = "c".repeat(32);
        for kind in ["direct", "group"] {
            let session = format!("framework:{workspace}:{kind}:{conversation}");
            let payload = json!({
                "event_id": "evt_framework_message",
                "source_adapter": "yichen_framework",
                "source_instance_id": workspace,
                "actor_external_id": actor,
                "session_id": session,
            });
            let issued = issue(payload.clone()).unwrap();
            let map = state.connector_ingress_host_authorities.lock().unwrap();
            let trusted = &map[issued["authority_token"].as_str().unwrap()].trusted_context;
            assert_eq!(trusted.source_instance_id, workspace);
            assert_eq!(trusted.actor_external_id, actor);
            assert_eq!(trusted.session_id, session);
            assert!(trusted.native_server_basis.is_none() && trusted.native_pdi_basis.is_none());
            assert_framework_cognition_query(trusted, &format!("{kind}:{conversation}"));
            drop(map);

            for (key, value) in [
                ("actor_external_id", json!("not-a-framework-account")),
                ("source_instance_id", json!("d".repeat(32))),
                ("session_id", json!("framework:pdi.control")),
                ("session_id", json!(format!("framework:{workspace}:group:{conversation}:other"))),
                ("cognition_channel_path", json!({"ingress_domain":"external_channel",
                    "stable_endpoint":format!("yichen_framework:{workspace}"),"activity_scope":format!("{kind}:{conversation}")})),
            ] {
                let mut forged = payload.clone();
                forged[key] = value;
                assert_eq!(issue(forged), Err("beichen.connector_ingress_authority_scope_mismatch"));
            }
        }
    }

    #[test]
    fn connector_ingress_host_authority_projects_only_napcat_qq_owner_history() {
        let root = TestRoot::new();
        let (state, person_id) = connector_ingress_host_authority_fixture(&root);
        let issue = |owner: &str, payload: Value| {
            dispatch_connector_ingress_host_gateway(
                &state.tool_gateway,
                &state.personal_tool_permissions,
                &state.personal_visible_provider_modules,
                &state.connector_ingress_host_authorities,
                &state.current_desktop_outbound_scope,
                &state.xingshi_cognition_reader,
                state.cognition_chain_diagnostics.as_ref(),
                &state.xingshi_formal_gateway,
                &state.desktop_outbound_sink,
                owner,
                None,
                || None,
                &state.workbench_delivery_store_path,
                &SidecarHostRequest {
                    protocol_version: 2,
                    parent_request_id: "connector-broker".to_owned(),
                    gateway_request_id: "gateway-issue".to_owned(),
                    operation: CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION.to_owned(),
                    payload,
                },
                None,
            )
        };
        let payload = json!({
            "event_id": "evt_11111111111111111111111111111111",
            "source_adapter": "napcat.qq.main",
            "source_instance_id": "napcat-main",
            "actor_external_id": "20002",
            "session_id": "qq:private:20002",
            "cognition_channel_path": {
                "ingress_domain": "external_channel",
                "stable_endpoint": "qq:30003",
                "activity_scope": "direct:20002",
            },
        });
        let issued = issue(&person_id, payload.clone()).expect("issue verified QQ authority");
        assert_eq!(
            issued["history_owner_scope"],
            json!({"owner_id": person_id, "workspace_id": "workspace-personal"})
        );
        assert_eq!(issued["host_scope"]["principal_id"], json!("a".repeat(64)));

        let mut spoofed_adapter = payload.clone();
        spoofed_adapter["source_adapter"] = json!("qq");
        assert_eq!(
            issue(&person_id, spoofed_adapter),
            Err("beichen.connector_ingress_authority_scope_mismatch")
        );
        let mut missing_path = payload.clone();
        missing_path
            .as_object_mut()
            .expect("issue payload")
            .remove("cognition_channel_path");
        assert_eq!(
            issue(&person_id, missing_path.clone()),
            Err("beichen.connector_ingress_authority_scope_unavailable")
        );
        let mut alias = missing_path.clone();
        alias["source_adapter"] = json!("qq");
        let alias_issued = issue(&person_id, alias).expect("issue ordinary connector authority");
        assert_eq!(alias_issued["history_owner_scope"], Value::Null);
        assert_eq!(alias_issued["host_scope"], issued["host_scope"]);

        missing_path["history_owner_scope"] = issued["history_owner_scope"].clone();
        assert_eq!(
            issue(&person_id, missing_path),
            Err("beichen.connector_ingress_authority_invalid")
        );
        assert_eq!(
            issue(&"2".repeat(64), payload.clone()),
            Err("beichen.connector_ingress_authority_scope_mismatch")
        );
        let mut forged = payload;
        forged["cognition_channel_path"]["activity_scope"] = json!("direct:40004");
        assert_eq!(
            issue(&person_id, forged),
            Err("beichen.connector_ingress_authority_scope_mismatch")
        );
    }

    #[test]
    fn connector_ingress_host_authority_is_event_run_and_ttl_exact() {
        let root = TestRoot::new();
        let (state, person_id) = connector_ingress_host_authority_fixture(&root);
        let desktop_calls = Arc::new(Mutex::new(Vec::new()));
        state
            .attach_desktop_outbound_sink({
                let desktop_calls = Arc::clone(&desktop_calls);
                move |trace_id, intent_id, session_id, text| {
                    desktop_calls.lock().expect("desktop calls").push((
                        trace_id.to_owned(),
                        intent_id.to_owned(),
                        session_id.to_owned(),
                        text.to_owned(),
                    ));
                    Ok("desktop_connector_delivery".to_owned())
                }
            })
            .expect("desktop sink");
        let issue = SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "connector-broker".to_owned(),
            gateway_request_id: "gateway-issue".to_owned(),
            operation: CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION.to_owned(),
            payload: json!({
                "event_id": "evt_11111111111111111111111111111111",
                "source_adapter": "qq",
                "source_instance_id": "qq-main",
                "actor_external_id": "2317025915",
                "session_id": "qq-private-2317025915",
            }),
        };
        let issued = dispatch_connector_ingress_host_gateway(
            &state.tool_gateway,
            &state.personal_tool_permissions,
            &state.personal_visible_provider_modules,
            &state.connector_ingress_host_authorities,
            &state.current_desktop_outbound_scope,
            &state.xingshi_cognition_reader,
            state.cognition_chain_diagnostics.as_ref(),
            &state.xingshi_formal_gateway,
            &state.desktop_outbound_sink,
            &person_id,
            None,
            || None,
            &state.workbench_delivery_store_path,
            &issue,
            None,
        )
        .expect("issue authority");
        let token = issued["authority_token"]
            .as_str()
            .expect("authority token")
            .to_owned();
        assert_eq!(issued["host_scope"]["owner_id"], json!(person_id));
        assert_eq!(issued["host_scope"]["desktop_worker_generation"], json!(7));
        assert_eq!(
            issued["host_scope"]["desktop_session_id"],
            json!("session-desktop")
        );
        let run_id = "run_11111111111111111111111111111111";
        let bind = SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "connector-broker".to_owned(),
            gateway_request_id: "gateway-bind".to_owned(),
            operation: CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION.to_owned(),
            payload: json!({
                "authority_token": token,
                "event_id": "evt_11111111111111111111111111111111",
                "run_id": run_id,
            }),
        };
        assert_eq!(
            dispatch_connector_ingress_host_gateway(
                &state.tool_gateway,
                &state.personal_tool_permissions,
                &state.personal_visible_provider_modules,
                &state.connector_ingress_host_authorities,
                &state.current_desktop_outbound_scope,
                &state.xingshi_cognition_reader,
                state.cognition_chain_diagnostics.as_ref(),
                &state.xingshi_formal_gateway,
                &state.desktop_outbound_sink,
                &person_id,
                None,
                || None,
                &state.workbench_delivery_store_path,
                &bind,
                None,
            )
            .expect("bind authority")["bound"],
            json!(true)
        );
        let dispatch = |target_run_id: &str| SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "connector-broker".to_owned(),
            gateway_request_id: "gateway-dispatch".to_owned(),
            operation: CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION.to_owned(),
            payload: json!({
                "authority_token": token,
                "run_id": target_run_id,
                "operation": YICHEN_TOOL_GATEWAY_SEARCH_OPERATION,
                "payload": {"query": "llm", "package_id": null, "limit": 20},
            }),
        };
        assert!(
            dispatch_connector_ingress_host_gateway(
                &state.tool_gateway,
                &state.personal_tool_permissions,
                &state.personal_visible_provider_modules,
                &state.connector_ingress_host_authorities,
                &state.current_desktop_outbound_scope,
                &state.xingshi_cognition_reader,
                state.cognition_chain_diagnostics.as_ref(),
                &state.xingshi_formal_gateway,
                &state.desktop_outbound_sink,
                &person_id,
                None,
                || None,
                &state.workbench_delivery_store_path,
                &dispatch(run_id),
                None,
            )
            .expect("exact run dispatch")["catalog"]
                .is_object()
        );
        let desktop_dispatch = |session_id: &str| SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "connector-broker".to_owned(),
            gateway_request_id: "gateway-desktop".to_owned(),
            operation: CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION.to_owned(),
            payload: json!({
                "authority_token": token,
                "run_id": run_id,
                "operation": DESKTOP_OUTBOUND_PUBLISH_OPERATION,
                "payload": {
                    "intent_id": "out_0123456789abcdef0123456789abcdef",
                    "session_id": session_id,
                    "text": "connector to desktop",
                },
            }),
        };
        assert_eq!(
            dispatch_connector_ingress_host_gateway(
                &state.tool_gateway,
                &state.personal_tool_permissions,
                &state.personal_visible_provider_modules,
                &state.connector_ingress_host_authorities,
                &state.current_desktop_outbound_scope,
                &state.xingshi_cognition_reader,
                state.cognition_chain_diagnostics.as_ref(),
                &state.xingshi_formal_gateway,
                &state.desktop_outbound_sink,
                &person_id,
                None,
                || None,
                &state.workbench_delivery_store_path,
                &desktop_dispatch("session-desktop"),
                None,
            )
            .expect("connector desktop publication")["accepted"],
            json!(true)
        );
        assert_eq!(desktop_calls.lock().expect("desktop calls").len(), 1);
        assert_eq!(
            dispatch_connector_ingress_host_gateway(
                &state.tool_gateway,
                &state.personal_tool_permissions,
                &state.personal_visible_provider_modules,
                &state.connector_ingress_host_authorities,
                &state.current_desktop_outbound_scope,
                &state.xingshi_cognition_reader,
                state.cognition_chain_diagnostics.as_ref(),
                &state.xingshi_formal_gateway,
                &state.desktop_outbound_sink,
                &person_id,
                None,
                || None,
                &state.workbench_delivery_store_path,
                &desktop_dispatch("other-session"),
                None,
            ),
            Err("beichen.outbound.desktop_scope_mismatch")
        );
        assert_eq!(
            dispatch_connector_ingress_host_gateway(
                &state.tool_gateway,
                &state.personal_tool_permissions,
                &state.personal_visible_provider_modules,
                &state.connector_ingress_host_authorities,
                &state.current_desktop_outbound_scope,
                &state.xingshi_cognition_reader,
                state.cognition_chain_diagnostics.as_ref(),
                &state.xingshi_formal_gateway,
                &state.desktop_outbound_sink,
                &person_id,
                None,
                || None,
                &state.workbench_delivery_store_path,
                &dispatch("run_22222222222222222222222222222222"),
                None,
            ),
            Err("beichen.connector_ingress_authority_scope_mismatch")
        );
        state
            .connector_ingress_host_authorities
            .lock()
            .expect("authority store")
            .get_mut(&token)
            .expect("retained authority")
            .expires_at = Instant::now();
        assert_eq!(
            dispatch_connector_ingress_host_gateway(
                &state.tool_gateway,
                &state.personal_tool_permissions,
                &state.personal_visible_provider_modules,
                &state.connector_ingress_host_authorities,
                &state.current_desktop_outbound_scope,
                &state.xingshi_cognition_reader,
                state.cognition_chain_diagnostics.as_ref(),
                &state.xingshi_formal_gateway,
                &state.desktop_outbound_sink,
                &person_id,
                None,
                || None,
                &state.workbench_delivery_store_path,
                &dispatch(run_id),
                None,
            ),
            Err("beichen.connector_ingress_authority_unavailable")
        );
    }

    #[test]
    fn connector_ingress_authority_without_desktop_or_xingshi_scope_fails_closed() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.0.join("data")))
            .expect("data layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let request = SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "connector-broker".to_owned(),
            gateway_request_id: "gateway-issue".to_owned(),
            operation: CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION.to_owned(),
            payload: json!({
                "event_id": "evt_11111111111111111111111111111111",
                "source_adapter": "qq",
                "source_instance_id": "qq-main",
                "actor_external_id": "2317025915",
                "session_id": "qq-private-2317025915",
            }),
        };

        assert_eq!(
            dispatch_connector_ingress_host_gateway(
                &state.tool_gateway,
                &state.personal_tool_permissions,
                &state.personal_visible_provider_modules,
                &state.connector_ingress_host_authorities,
                &state.current_desktop_outbound_scope,
                &state.xingshi_cognition_reader,
                state.cognition_chain_diagnostics.as_ref(),
                &state.xingshi_formal_gateway,
                &state.desktop_outbound_sink,
                &"1".repeat(64),
                None,
                || None,
                &state.workbench_delivery_store_path,
                &request,
                None,
            ),
            Err("beichen.connector_ingress_authority_scope_unavailable")
        );
    }

    #[test]
    fn xingshi_bound_scope_separates_ui_authorization_from_database_routing() {
        validate_xingshi_bound_scope(
            "person-1",
            "workspace-ui-1",
            "workspace-db-1",
            "person-1",
            Some("workspace-ui-1"),
            "scope-mismatch",
        )
        .expect("matching actor and UI workspace");
        assert_eq!(
            validate_xingshi_bound_scope(
                "person-1",
                "workspace-ui-1",
                "workspace-db-1",
                "person-1",
                None,
                "scope-mismatch",
            ),
            Ok(())
        );
        assert_eq!(
            validate_xingshi_bound_scope(
                "person-1",
                "workspace-ui-1",
                "workspace-db-1",
                "person-2",
                Some("workspace-ui-1"),
                "scope-mismatch",
            ),
            Err("scope-mismatch")
        );
        assert_eq!(
            validate_xingshi_bound_scope(
                "person-1",
                "workspace-ui-1",
                "",
                "person-1",
                Some("workspace-ui-1"),
                "scope-mismatch",
            ),
            Err("scope-mismatch")
        );
        assert_eq!(
            validate_xingshi_bound_scope(
                "person-1",
                "workspace-ui-1",
                "workspace-db-1",
                "person-1",
                Some("workspace-ui-2"),
                "scope-mismatch",
            ),
            Err("scope-mismatch")
        );
    }

    #[test]
    fn vision_poll_and_normal_host_scope_are_bound_by_the_current_desktop_worker() {
        let scope = TrustedDesktopRouteScope {
            owner_id: "person-1".to_owned(),
            principal_id: "a".repeat(64),
            workspace_id: "workspace-1".to_owned(),
            session_id: "session-1".to_owned(),
            worker_generation: 19,
        };
        let payload = bind_native_host_scope(
            json!({
                "actor_id": "person-1",
                "native_principal_id": "a".repeat(64),
                "workspace_id": "workspace-1",
                "session_id": "session-1",
                "native_visible_text_stream": true,
                "beichen_trusted_host_scope": {
                    "owner_id": "forged-owner",
                    "desktop_worker_generation": 999,
                    "host_command_operator": true,
                    "vision_observer": true
                }
            }),
            &scope,
            false, false,
        )
        .expect("trusted native scope");
        assert!(payload.get("native_visible_text_stream").is_none());
        assert_eq!(
            payload["beichen_trusted_host_scope"],
            json!({
                "owner_id": "person-1",
                "principal_id": "a".repeat(64),
                "workspace_id": "workspace-1",
                "desktop_session_id": "session-1",
                "desktop_worker_generation": 19
            })
        );
        let fresh_operator = bind_native_host_scope(
            json!({"actor_id": "person-1", "native_principal_id": "a".repeat(64),
                "workspace_id": "workspace-1", "session_id": "session-1"}),
            &scope, true, false,
        ).expect("fresh native operator scope");
        assert_eq!(fresh_operator["beichen_trusted_host_scope"]["host_command_operator"], true);
        let candidate = json!({"actor_id": "person-1", "native_principal_id": "a".repeat(64),
            "workspace_id": "workspace-1", "session_id": "session-1"});
        let poll = bind_native_host_scope(candidate.clone(), &scope, false, true).expect("vision poll scope");
        let trusted = &poll["beichen_trusted_host_scope"];
        assert_eq!(trusted["vision_observer"], true);
        assert_eq!(trusted["desktop_worker_generation"], 19);
        assert!(trusted.get("host_command_operator").is_none());
        assert!(bind_native_host_scope(candidate, &scope, true, true).is_err());
    }

    #[test]
    fn dispatch_gateway_maps_invalid_search_to_a_stable_request_code() {
        let gateway = Mutex::new(DesktopToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        ));
        let visibility = personal_tool_visibility_with_permissions(
            &"1".repeat(64),
            Some("personal"),
            BTreeSet::new(),
            Some(BTreeSet::new()),
        );
        let request = SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "parent-01".to_owned(),
            gateway_request_id: "gateway-01".to_owned(),
            operation: YICHEN_TOOL_GATEWAY_SEARCH_OPERATION.to_owned(),
            payload: json!({"query": "llm", "package_id": null, "limit": 0}),
        };

        assert_eq!(
            dispatch_tool_gateway(
                &gateway,
                &visibility,
                "0123456789abcdef0123456789abcdef",
                &request,
            ),
            Err("yichen.tool_gateway_request_invalid")
        );
    }

    #[derive(Default)]
    struct CapturingRowRestoreGateway {
        calls: Mutex<Vec<(String, String, Value)>>,
    }

    impl XingshiFormalHostGateway for CapturingRowRestoreGateway {
        fn run_once(
            &self,
            _invocation_id: &str,
            _actor_id: &str,
            _workspace_id: &str,
            _payload: Value,
        ) -> Result<Value, &'static str> {
            Err("xingshi.formal.gateway_unavailable")
        }

        fn restore_backup_row(
            &self,
            actor_id: &str,
            workspace_id: &str,
            payload: Value,
        ) -> Result<Value, &'static str> {
            self.calls.lock().expect("row restore calls").push((
                actor_id.to_owned(),
                workspace_id.to_owned(),
                payload,
            ));
            Ok(json!({"disposition": "restored"}))
        }
    }

    #[test]
    fn row_restore_operation_uses_only_the_formal_gateway_with_host_scope() {
        let gateway = Mutex::new(DesktopToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        ));
        let visibility = personal_tool_visibility_with_permissions(
            "person-1",
            Some("workspace-1"),
            BTreeSet::new(),
            Some(BTreeSet::new()),
        );
        let cognition = Mutex::new(None);
        let formal = Arc::new(CapturingRowRestoreGateway::default());
        let formal_gateway: Mutex<Option<Arc<dyn XingshiFormalHostGateway>>> =
            Mutex::new(Some(formal.clone()));
        let outbound = Mutex::new(None);
        let request = SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "parent-restore".to_owned(),
            gateway_request_id: "gateway-restore".to_owned(),
            operation: XINGSHI_FORMAL_RESTORE_ROW_OPERATION.to_owned(),
            payload: json!({"restore_attempt_id": "restore-1"}),
        };

        assert_eq!(
            dispatch_host_gateway(
                &gateway,
                &cognition,
                &CognitionChainDiagnostics::default(),
                &formal_gateway,
                &outbound,
                &visibility,
                None,
                None,
                &|| None,
                "0123456789abcdef0123456789abcdef",
                Path::new("unused-row-restore-ledger.json"),
                &request,
            )
            .expect("dedicated row restore route"),
            json!({"disposition": "restored"})
        );
        assert_eq!(
            formal.calls.lock().expect("row restore calls").as_slice(),
            &[(
                "person-1".to_owned(),
                "workspace-1".to_owned(),
                json!({"restore_attempt_id": "restore-1"}),
            )]
        );

        *formal_gateway.lock().expect("formal gateway") = None;
        assert_eq!(
            dispatch_host_gateway(
                &gateway,
                &cognition,
                &CognitionChainDiagnostics::default(),
                &formal_gateway,
                &outbound,
                &visibility,
                None,
                None,
                &|| None,
                "0123456789abcdef0123456789abcdef",
                Path::new("unused-row-restore-ledger.json"),
                &request,
            ),
            Err("xingshi.formal.row_restore_unavailable")
        );
    }

    type CapturedBasicStoreCall = (String, String, String, String, Value);

    #[derive(Default)]
    struct CapturingBasicStoreGateway {
        calls: Mutex<Vec<CapturedBasicStoreCall>>,
    }

    impl XingshiFormalHostGateway for CapturingBasicStoreGateway {
        fn recovery_workspace_scope(&self, actor_id: &str) -> Result<String, &'static str> {
            if actor_id != "person-1" {
                return Err("xingshi.formal.gateway_scope_mismatch");
            }
            Ok("workspace-1".to_owned())
        }

        fn run_once(
            &self,
            _invocation_id: &str,
            _actor_id: &str,
            _workspace_id: &str,
            _payload: Value,
        ) -> Result<Value, &'static str> {
            Err("xingshi.formal.gateway_unavailable")
        }

        fn probe_basic_store(
            &self,
            invocation_id: &str,
            actor_id: &str,
            workspace_id: &str,
            payload: Value,
        ) -> Result<Value, &'static str> {
            self.calls.lock().expect("basic store calls").push((
                "probe".to_owned(),
                invocation_id.to_owned(),
                actor_id.to_owned(),
                workspace_id.to_owned(),
                payload,
            ));
            Ok(json!({"state": "quarantined"}))
        }

        fn recover_basic_store(
            &self,
            invocation_id: &str,
            actor_id: &str,
            workspace_id: &str,
            payload: Value,
        ) -> Result<Value, &'static str> {
            self.calls.lock().expect("basic store calls").push((
                "recover".to_owned(),
                invocation_id.to_owned(),
                actor_id.to_owned(),
                workspace_id.to_owned(),
                payload,
            ));
            Ok(json!({"accepted": true}))
        }
    }

    #[test]
    fn basic_store_completion_checks_live_scope_without_the_attached_gateway() {
        let source = include_str!("beichen.rs");
        let notify = source
            .split_once("pub(crate) fn notify_xingshi_terminal(")
            .expect("recovery completion method")
            .1
            .split_once("pub(crate) fn arm_cognition_recovery_cache(")
            .expect("next method")
            .0;
        assert!(notify.contains("scope_gateway: &dyn XingshiFormalHostGateway"));
        assert!(notify.contains("scope_gateway.recovery_workspace_scope(actor_id)?"));
        assert!(notify.contains("if &current_workspace != workspace_id"));
        assert!(notify.contains("notification_run_id"));
        assert!(notify.contains("beichen.xingshi.notice_ack_invalid"));
        assert!(notify.contains("notice: &crate::xingshi_notice::XingshiNotice"));
        assert!(notify.contains("beichen.recovery_completion_scope_mismatch"));
        assert!(!notify.contains(".xingshi_formal_gateway"));
    }

    struct NoticeScopeGateway {
        owner_id: String,
        workspace_id: Mutex<String>,
    }

    impl XingshiFormalHostGateway for NoticeScopeGateway {
        fn recovery_workspace_scope(&self, actor_id: &str) -> Result<String, &'static str> {
            if actor_id != self.owner_id {
                return Err("xingshi.formal.gateway_scope_mismatch");
            }
            Ok(self.workspace_id.lock().expect("notice workspace").clone())
        }

        fn run_once(&self, _: &str, _: &str, _: &str, _: Value) -> Result<Value, &'static str> {
            Err("xingshi.formal.gateway_unavailable")
        }
    }

    fn notice_authority_fixture(root: &TestRoot) -> (DesktopBeichenState, Arc<NoticeScopeGateway>, ConnectorIngressOwnerScope) {
        let (state, _, _) = conversation_context_fixture(root, false);
        let owner = state.inner.lock().expect("state").desired_owner.clone().expect("owner");
        let scope = connector_ingress_current_owner_scope(&state.inner, &owner, 7)
            .expect("live owner scope").expect("normal owner scope");
        let gateway = Arc::new(NoticeScopeGateway {
            owner_id: owner.person_id,
            workspace_id: Mutex::new("workspace-1".to_owned()),
        });
        *state.xingshi_formal_gateway.lock().expect("formal gateway") = Some(gateway.clone());
        (state, gateway, scope)
    }

    fn dispatch_notice_authority_test(
        state: &DesktopBeichenState,
        person_id: &str,
        current_owner_scope: Option<&ConnectorIngressOwnerScope>,
        operation: &str,
        payload: Value,
    ) -> Result<Value, &'static str> {
        dispatch_connector_ingress_host_gateway(
            &state.tool_gateway, &state.personal_tool_permissions, &state.personal_visible_provider_modules,
            &state.connector_ingress_host_authorities, &state.current_desktop_outbound_scope,
            &state.xingshi_cognition_reader, state.cognition_chain_diagnostics.as_ref(),
            &state.xingshi_formal_gateway, &state.desktop_outbound_sink, person_id, current_owner_scope,
            || None, &state.workbench_delivery_store_path,
            &SidecarHostRequest {
                protocol_version: 2, parent_request_id: "notice-broker".to_owned(),
                gateway_request_id: "notice-gateway".to_owned(), operation: operation.to_owned(), payload,
            }, None,
        )
    }

    #[test]
    fn xingshi_notice_internal_authority_is_owner_workspace_generation_scoped() {
        let root = TestRoot::new();
        let (state, gateway, scope) = notice_authority_fixture(&root);
        let person_id = &scope.owner.person_id;
        let issue_payload = json!({
            "event_id": "evt_11111111111111111111111111111111", "source_adapter": "beichen_internal",
            "source_instance_id": "beichen.xingshi.notice", "actor_external_id": "beichen.xingshi.notice",
            "session_id": format!("xingshi-notice:{person_id}:workspace-1"),
        });
        let call = |current, operation, payload| dispatch_notice_authority_test(&state, person_id, current, operation, payload);
        assert_eq!(call(None, CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION, issue_payload.clone()),
            Err("beichen.connector_ingress_authority_scope_unavailable"));
        for (field, value) in [
            ("source_adapter", "external"), ("source_instance_id", "external"),
            ("actor_external_id", "external"), ("session_id", "xingshi-notice:other:workspace-1"),
            ("session_id", &format!("xingshi-notice:{person_id}:other-workspace")),
        ] {
            let mut forged = issue_payload.clone();
            forged[field] = json!(value);
            assert_eq!(call(Some(&scope), CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION, forged),
                Err("beichen.connector_ingress_authority_scope_mismatch"));
        }
        let issued = call(Some(&scope), CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION, issue_payload.clone())
            .expect("notice authority before first chat");
        assert_eq!(issued["host_scope"], json!({
            "scope_kind": "xingshi_notice", "owner_id": person_id, "workspace_id": "workspace-1",
            "event_id": issue_payload["event_id"], "identity_epoch": scope.owner.identity_epoch,
            "worker_generation": 7,
        }));
        assert!(state.current_desktop_outbound_scope.lock().expect("desktop scope").is_none());
        assert!(state.xingshi_cognition_reader.lock().expect("cognition reader").is_none());
        let token = issued["authority_token"].as_str().expect("authority token");
        let run_id = "run_22222222222222222222222222222222";
        let bind = json!({"authority_token": token, "event_id": issue_payload["event_id"], "run_id": run_id});
        let mut wrong_event = bind.clone();
        wrong_event["event_id"] = json!("evt_other");
        assert_eq!(call(Some(&scope), CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION, wrong_event),
            Err("beichen.connector_ingress_authority_scope_mismatch"));
        let mut stale_owner = scope.clone();
        stale_owner.owner.person_id = "2".repeat(64);
        let mut stale_epoch = scope.clone();
        stale_epoch.owner.identity_epoch += 1;
        let mut stale_generation = scope.clone();
        stale_generation.worker_generation += 1;
        for stale in [&stale_owner, &stale_epoch, &stale_generation] {
            assert_eq!(call(Some(stale), CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION, bind.clone()),
                Err("beichen.connector_ingress_authority_scope_mismatch"));
        }
        *gateway.workspace_id.lock().expect("workspace") = "other-workspace".to_owned();
        assert_eq!(call(Some(&scope), CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION, bind.clone()),
            Err("beichen.connector_ingress_authority_scope_mismatch"));
        *gateway.workspace_id.lock().expect("workspace") = "workspace-1".to_owned();
        call(Some(&scope), CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION, bind.clone()).expect("exact binding");
        let dispatch = |operation: &str, payload: Value| json!({
            "authority_token": token, "run_id": run_id, "operation": operation, "payload": payload,
        });
        *gateway.workspace_id.lock().expect("workspace") = "other-workspace".to_owned();
        assert_eq!(call(Some(&scope), CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
            dispatch("beichen.capability_registry.query", json!({"query": "llm", "package_id": null, "limit": 20}))),
            Err("beichen.connector_ingress_authority_scope_mismatch"));
        *gateway.workspace_id.lock().expect("workspace") = "workspace-1".to_owned();
        assert_eq!(call(Some(&scope), CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION, dispatch(DESKTOP_OUTBOUND_PUBLISH_OPERATION,
            json!({"intent_id": "out_0123456789abcdef0123456789abcdef", "session_id": "desktop", "text": "not permitted"}))),
            Err("beichen.outbound.desktop_scope_unavailable"));
        *state.current_desktop_outbound_scope.lock().expect("desktop scope") = Some(TrustedDesktopRouteScope {
            owner_id: person_id.clone(), principal_id: "a".repeat(64), workspace_id: "workspace-1".to_owned(),
            session_id: "desktop".to_owned(), worker_generation: 7,
        });
        let second = call(Some(&scope), CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION, issue_payload)
            .expect("an existing desktop conversation does not broaden the notice scope");
        assert_eq!(second["host_scope"]["scope_kind"], "xingshi_notice");
        for authority in state.connector_ingress_host_authorities.lock().expect("authorities").values() {
            assert!(authority.trusted_desktop_outbound_context.is_none());
        }
        assert_eq!(call(Some(&stale_generation), CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
            dispatch("beichen.capability_registry.query", json!({"query": "llm", "package_id": null, "limit": 20}))),
            Err("beichen.connector_ingress_authority_scope_mismatch"));
        state.inner.lock().expect("state").active.as_mut().expect("active").worker_generation += 1;
        assert!(connector_ingress_current_owner_scope(&state.inner, &scope.owner, 7).expect("generation fence").is_none());
        state.inner.lock().expect("state").active.as_mut().expect("active").worker_generation = 7;
        state.inner.lock().expect("state").desired_owner.as_mut().expect("owner").identity_epoch += 1;
        assert!(connector_ingress_current_owner_scope(&state.inner, &scope.owner, 7).expect("identity fence").is_none());
        assert_eq!(call(None, CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION, bind.clone()),
            Err("beichen.connector_ingress_authority_scope_mismatch"));
        state.connector_ingress_host_authorities.lock().expect("authorities").get_mut(token).expect("authority").expires_at = Instant::now();
        assert_eq!(call(Some(&scope), CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION, bind),
            Err("beichen.connector_ingress_authority_unavailable"));
    }

    #[test]
    fn ordinary_journal_source_refs_cross_python_schema_and_native_dto() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let project_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let mut requests = Vec::new();
        for dataset in ["weekly_journals", "monthly_journals", "yearly_journals"] {
            for action in ["create", "update", "delete"] {
                let mut request = json!({"dataset":dataset,"action":action,
                    "reason":"ordinary reference bridge","source_refs":[]});
                if action != "create" {
                    request["record_id"] = json!("bridge-journal");
                    request["expected_modified_at"] = json!("2026-08-27T01:02:03.004+08:00");
                }
                if action != "delete" {
                    request["payload"] = json!({"title":"synthetic note","content":"synthetic journal",
                        "period_start":"2026-08-01","period_end":"2026-08-31"});
                    if dataset == "monthly_journals" {
                        request["payload"]["last_month_plan_review"] = json!("review");
                        request["payload"]["new_month_plan"] = json!("plan");
                    }
                }
                requests.push(request.clone());
                request.as_object_mut().expect("object").remove("source_refs");
                requests.push(request);
            }
        }
        let python = std::env::var_os("YICHEN_TEST_PYTHON").unwrap_or_else(|| "python".into());
        let mut child = Command::new(python).current_dir(&project_root).env("PYTHONPATH", &project_root)
            .arg(project_root.join("tests/fixtures/xingshi_business_mutation_source_refs_bridge.py"))
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .spawn().expect("reference bridge Python");
        child.stdin.take().expect("stdin").write_all(&serde_json::to_vec(&requests).unwrap())
            .expect("write bridge requests");
        let output = child.wait_with_output().expect("bridge result");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let observations: Vec<Value> = serde_json::from_slice(&output.stdout).expect("bridge observations");
        assert_eq!(observations.len(), requests.len());
        for (request, observed) in requests.iter().zip(observations) {
            let explicit = request.get("source_refs").is_some();
            assert_eq!(observed["schema_accepted"], explicit);
            assert_eq!(observed["handler_accepted"], explicit);
            let native = serde_json::from_value::<XingshiBusinessMutationGatewayRequest>(request.clone());
            assert_eq!(native.is_ok(), explicit, "source_refs remains explicitly required");
            if explicit {
                assert_eq!(observed["forwarded"], *request);
                assert!(native.expect("native journal request").source_refs.is_empty());
            } else {
                assert!(observed["forwarded"].is_null());
            }
        }
    }

    #[test]
    fn xingshi_notice_internal_authority_crosses_real_python_before_first_chat() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let root = TestRoot::new();
        let (state, _, scope) = notice_authority_fixture(&root);
        let project_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let python_runtime_root = root.0.join("python-notice-runtime");
        let python = std::env::var_os("YICHEN_TEST_PYTHON").unwrap_or_else(|| "python".into());
        let invoke = |mode: &str, payload: &Value| -> Value {
            let mut child = Command::new(&python).current_dir(&project_root).env("PYTHONPATH", &project_root)
                .arg(project_root.join("tests/fixtures/xingshi_notice_authority_bridge.py")).arg(mode).arg(&python_runtime_root)
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
                .spawn().expect("Python notice fixture interpreter");
            child.stdin.take().expect("fixture stdin").write_all(&serde_json::to_vec(payload).expect("fixture request")).expect("write fixture request");
            let output = child.wait_with_output().expect("notice fixture result");
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            serde_json::from_slice(&output.stdout).expect("fixture JSON")
        };
        let mut deliveries = invoke("prepare", &json!({"owner_id": scope.owner.person_id, "workspace_id": "workspace-1"}));
        for delivery in deliveries.as_array_mut().expect("start/end notices") {
            let issued = dispatch_notice_authority_test(&state, &scope.owner.person_id, Some(&scope),
                CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION, delivery["issue_payload"].clone())
                .expect("production native notice scope");
            delivery["issued"] = issued;
            assert_eq!(delivery["issued"]["host_scope"]["scope_kind"], "xingshi_notice");
            assert!(delivery["issued"]["host_scope"].get("principal_id").is_none());
            assert!(delivery["issued"]["host_scope"].get("desktop_session_id").is_none());
        }
        assert!(state.current_desktop_outbound_scope.lock().expect("desktop scope").is_none());
        let result = invoke("accept", &deliveries);
        assert_eq!(result, json!({"accepted_kinds": ["task_boundary_start", "task_boundary_end"],
            "history_count": 2, "pending_count": 2, "model_call_count": 0}));
        // Match the real sidecar lifecycle: stop owners, exit its process, then
        // delete the data root only after wait_with_output confirms OS closure.
        fs::remove_dir_all(&python_runtime_root).expect("exited Python sidecar releases its test files");
    }

    #[test]
    fn xingshi_notice_uses_existing_native_owner_authority_without_a_formal_reader() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("expected a value in test xingshi notice uses existing native owner authority without a formal reader");
        let layout = DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("expected a value in test xingshi notice uses existing native owner authority without a formal reader");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let formal = Arc::new(CapturingBasicStoreGateway::default());
        *state.xingshi_formal_gateway.lock().expect("expected a value in test xingshi notice uses existing native owner authority without a formal reader") = Some(formal.clone());
        let owner_scope = ConnectorIngressOwnerScope {
            owner: DesiredBeichenOwner { person_id: "person-1".to_owned(), identity_epoch: 1 },
            worker_generation: 7,
        };
        let call = |operation: &str, payload: Value| {
            dispatch_connector_ingress_host_gateway(
                &state.tool_gateway,
                &state.personal_tool_permissions,
                &state.personal_visible_provider_modules,
                &state.connector_ingress_host_authorities,
                &state.current_desktop_outbound_scope,
                &state.xingshi_cognition_reader,
                state.cognition_chain_diagnostics.as_ref(),
                &state.xingshi_formal_gateway,
                &state.desktop_outbound_sink,
                "person-1",
                Some(&owner_scope),
                || None,
                &state.workbench_delivery_store_path,
                &SidecarHostRequest {
                    protocol_version: 2,
                    parent_request_id: "connector-broker".to_owned(),
                    gateway_request_id: "notice-gateway".to_owned(),
                    operation: operation.to_owned(),
                    payload,
                },
                None,
            )
        };
        let event_id = "evt_11111111111111111111111111111111";
        let issued = call(CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION, json!({
            "event_id": event_id, "source_adapter": "beichen_internal",
            "source_instance_id": "beichen.xingshi.notice", "actor_external_id": "beichen.xingshi.notice",
            "session_id": "xingshi-notice:person-1:workspace-1",
        })).expect("expected a value in test xingshi notice uses existing native owner authority without a formal reader");
        let token = issued["authority_token"].as_str().expect("expected a value in test xingshi notice uses existing native owner authority without a formal reader");
        let run_id = "run_22222222222222222222222222222222";
        call(
            CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
            json!({
                "authority_token": token, "event_id": event_id, "run_id": run_id,
            }),
        )
        .expect("expected a value in test xingshi notice uses existing native owner authority without a formal reader");
        call(
            CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
            json!({
                "authority_token": token, "run_id": run_id,
                "operation": "xingshi.formal.basic_store.probe", "payload": {},
            }),
        )
        .expect("expected a value in test xingshi notice uses existing native owner authority without a formal reader");
        let calls = formal.calls.lock().expect("expected a value in test xingshi notice uses existing native owner authority without a formal reader");
        assert_eq!(calls.len(), 1);
        assert_eq!(
            (&calls[0].2, &calls[0].3),
            (&"person-1".to_owned(), &"workspace-1".to_owned())
        );
        assert!(state.personal_tool_permissions.lock().expect("expected a value in test xingshi notice uses existing native owner authority without a formal reader").is_empty());
        assert!(state.xingshi_cognition_reader.lock().expect("expected a value in test xingshi notice uses existing native owner authority without a formal reader").is_none());
    }

    #[test]
    fn basic_store_operations_use_identity_bound_formal_gateway_without_cognition_reader() {
        let gateway = Mutex::new(DesktopToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        ));
        let visibility = personal_tool_visibility_with_permissions(
            "person-1",
            Some("workspace-1"),
            BTreeSet::new(),
            Some(BTreeSet::new()),
        );
        let cognition = Mutex::new(None);
        let formal = Arc::new(CapturingBasicStoreGateway::default());
        let formal_gateway: Mutex<Option<Arc<dyn XingshiFormalHostGateway>>> =
            Mutex::new(Some(formal.clone()));
        let outbound = Mutex::new(None);
        for (operation, payload, expected) in [
            (
                XINGSHI_FORMAL_BASIC_STORE_PROBE_OPERATION,
                json!({}),
                json!({"state": "quarantined"}),
            ),
            (
                XINGSHI_FORMAL_BASIC_STORE_RECOVER_OPERATION,
                json!({"effect_confirmed": true}),
                json!({"accepted": true}),
            ),
        ] {
            let request = SidecarHostRequest {
                protocol_version: 2,
                parent_request_id: "parent-basic-store".to_owned(),
                gateway_request_id: format!("gateway-{}", operation.rsplit('.').next().expect("expected a value in test basic store operations use identity bound formal gateway without cognition reader")),
                operation: operation.to_owned(),
                payload,
            };
            assert_eq!(
                dispatch_host_gateway(
                    &gateway,
                    &cognition,
                    &CognitionChainDiagnostics::default(),
                    &formal_gateway,
                    &outbound,
                    &visibility,
                    None,
                    None,
                    &|| None,
                    "0123456789abcdef0123456789abcdef",
                    Path::new("unused-basic-store-ledger.json"),
                    &request,
                )
                .expect("basic store route"),
                expected
            );
        }
        assert_eq!(
            formal.calls.lock().expect("basic store calls").as_slice(),
            &[
                (
                    "probe".to_owned(),
                    "gateway-probe".to_owned(),
                    "person-1".to_owned(),
                    "workspace-1".to_owned(),
                    json!({}),
                ),
                (
                    "recover".to_owned(),
                    "gateway-recover".to_owned(),
                    "person-1".to_owned(),
                    "workspace-1".to_owned(),
                    json!({"effect_confirmed": true}),
                ),
            ]
        );
    }

    #[derive(Default)]
    struct CapturingOrganizerActivityGateway {
        calls: Mutex<Vec<(String, String, String, Value)>>,
    }

    impl XingshiFormalHostGateway for CapturingOrganizerActivityGateway {
        fn run_once(
            &self,
            _invocation_id: &str,
            _actor_id: &str,
            _workspace_id: &str,
            _payload: Value,
        ) -> Result<Value, &'static str> {
            Err("xingshi.formal.gateway_unavailable")
        }

        fn record_organizer_activity(
            &self,
            invocation_id: &str,
            actor_id: &str,
            workspace_id: &str,
            payload: Value,
        ) -> Result<Value, &'static str> {
            self.calls.lock().expect("activity calls").push((
                invocation_id.to_owned(),
                actor_id.to_owned(),
                workspace_id.to_owned(),
                payload,
            ));
            Ok(json!({"recorded": true, "occurred_at_unix_ms": 42}))
        }
    }

    #[test]
    fn organizer_activity_uses_formal_gateway_without_cognition_reader() {
        let gateway = Mutex::new(DesktopToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        ));
        let visibility = personal_tool_visibility_with_permissions(
            "person-1",
            Some("workspace-ui-1"),
            BTreeSet::new(),
            Some(BTreeSet::new()),
        );
        let cognition = Mutex::new(None);
        let formal = Arc::new(CapturingOrganizerActivityGateway::default());
        let formal_gateway: Mutex<Option<Arc<dyn XingshiFormalHostGateway>>> =
            Mutex::new(Some(formal.clone()));
        let outbound = Mutex::new(None);
        let request = SidecarHostRequest {
            protocol_version: 2,
            parent_request_id: "parent-activity".to_owned(),
            gateway_request_id: "gateway-activity".to_owned(),
            operation: XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION.to_owned(),
            payload: json!({"schema_version": 1, "occurred_at_unix_ms": 42}),
        };

        assert_eq!(
            dispatch_host_gateway(
                &gateway,
                &cognition,
                &CognitionChainDiagnostics::default(),
                &formal_gateway,
                &outbound,
                &visibility,
                None,
                None,
                &|| None,
                "0123456789abcdef0123456789abcdef",
                Path::new("unused-organizer-activity-ledger.json"),
                &request,
            )
            .expect("organizer activity route"),
            json!({"recorded": true, "occurred_at_unix_ms": 42})
        );
        assert_eq!(
            formal.calls.lock().expect("activity calls").as_slice(),
            &[(
                "gateway-activity".to_owned(),
                "person-1".to_owned(),
                "workspace-ui-1".to_owned(),
                json!({"schema_version": 1, "occurred_at_unix_ms": 42}),
            )]
        );
    }

    #[test]
    fn formal_gateway_registration_is_owned_by_setup_not_supervisor_or_profile() {
        let main = include_str!("main.rs");
        let setup = main.split_once(".setup(move |app| {").expect("native setup").1;
        let registration = setup.find("xingshi_formal::install_gateway(app.handle())")
            .expect("production formal gateway registration");
        assert!(registration < setup.find(".start_supervisor(app.handle().clone())").expect("formal supervisor"));
        assert!(registration < setup.find("let maintenance_app = app.handle().clone()").expect("normal worker maintenance"));

        let formal = include_str!("xingshi_formal.rs");
        let reconcile = formal.split_once("fn reconcile_formal_runtime(").expect("formal reconciliation").1
            .split_once("\nfn ").expect("next formal function").0;
        assert!(reconcile.contains("attach_xingshi_cognition_reader("));
        assert!(!reconcile.contains("attach_xingshi_formal_gateway("));
        assert!(!reconcile.contains("detach_xingshi_formal_gateway("));
        let postgres_stop = main.split_once("fn shutdown_authenticated_postgres(").expect("authenticated store cleanup").1
            .split_once("\n#[tauri::command]").expect("next command").0;
        assert!(postgres_stop.contains("detach_xingshi_cognition_reader()"));
        assert!(!postgres_stop.contains("detach_xingshi_formal_gateway()"));
        let source = include_str!("beichen.rs");
        let pause = source.split_once("pub fn pause_for_offline_recovery(").expect("profile pause").1
            .split_once("\n    pub ").expect("next state method").0;
        assert!(pause.contains("detach_xingshi_cognition_reader()"));
        assert!(!pause.contains("detach_xingshi_formal_gateway()"));
        let terminal = main.split_once("pub(crate) fn schedule_desktop_exit(").expect("terminal exit").1
            .split_once("\n#[derive(Default)]").expect("next state").0;
        assert!(terminal.contains("detach_xingshi_formal_gateway()"));
    }

    #[test]
    fn formal_gateway_registration_preserves_activity_scope_and_storage_gates() {
        let source = include_str!("xingshi_formal.rs");
        let activity = source.split_once("fn record_organizer_activity_from_host_gateway(").expect("production activity method").1
            .split_once("\nfn ").expect("next gateway function").0;
        let online = activity.find("state.begin_online_operation()?").expect("online gate");
        let personal = activity.find("personal_beichen_available()?").expect("existing mode gate");
        let identity = activity.find("authenticated_person_id()?").expect("current identity");
        let scope = activity.find("formal_host_scope_matches(").expect("current owner/workspace");
        let store = activity.find("ensure_authenticated_resource_store(app, actor_id)?").expect("authenticated storage admission");
        let record = activity.find("record_organizer_activity_with_owner_probe(").expect("real owner write/probe");
        assert!(online < personal && personal < identity && identity < scope && scope < store && store < record);
        for cognition_dependency in ["ensure_person_ready(", "resolve_formal_binding(", "reconcile_authoritative_formal_timezone("] {
            assert!(!activity.contains(cognition_dependency));
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "owned Windows Wry AppHandle and identity crypto; memory-only credentials, no windows, PG process, sidecar or model"]
    fn formal_gateway_registration_real_activity_uses_current_owner_before_any_reconcile() {
        use tauri::Manager;
        use yichen_contracts::{IdentityBackupConfirmRequest, IdentityCreateRequest, IdentityLoginRequest, IdentityLogoutRequest};
        use crate::auth::DesktopIdentityState;
        use crate::xingshi_formal::DesktopXingshiFormalState;

        fn command<T>(name: &'static str, id: &'static str, payload: T) -> CommandEnvelope<T> {
            CommandEnvelope::new(ipc::fresh_trace().expect("trace"), id, name, payload).expect("command")
        }
        fn create_owner(identity: &DesktopIdentityState, account: &str, passphrase: &str) -> (String, String) {
            let created = identity.handle_create(command(crate::auth::IDENTITY_CREATE_COMMAND, "formal-gateway-create", IdentityCreateRequest {
                account_name: account.to_owned(), display_name: "Synthetic formal gateway owner".to_owned(),
                device_name: "Synthetic desktop".to_owned(), passphrase: passphrase.to_owned(),
            })).expect("create synthetic owner using memory-only protected store");
            assert!(matches!(created.outcome, CommandOutcome::Succeeded { .. }));
            let confirmed = identity.handle_confirm_backup(command(crate::auth::IDENTITY_CONFIRM_BACKUP_COMMAND,
                "formal-gateway-confirm", IdentityBackupConfirmRequest {})).expect("confirm owner");
            assert!(matches!(confirmed.outcome, CommandOutcome::Succeeded { .. }));
            (identity.authenticated_person_id().unwrap().unwrap(), identity.authenticated_workspace_id().unwrap().unwrap())
        }
        let automatic_root = TestRoot::new();
        let root = automatic_root.0.clone();
        // This fixture has live Tauri-managed SQLite owners. Preserve the first
        // failure instead of running TestRoot's panicking Drop during unwind.
        std::mem::forget(automatic_root);
        let layout = DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(&root.join("data"))).unwrap();
        let identity = DesktopIdentityState::new_with_secret_store_for_test(layout.clone(), "c".repeat(64),
            Box::new(crate::governance_credentials::fixture_store::MemorySecrets::default()));
        let mode = crate::DesktopModeState::new(&layout).unwrap();
        // An explicitly invalid PG path proves that the real activity method
        // reaches storage admission for the legal owner without starting PG.
        let postgres = crate::DesktopPostgresState::new_with_runtime_and_secret_store_for_test(layout.clone(),
            PathBuf::from("intentionally-relative-postgres-runtime"),
            Box::new(crate::governance_credentials::fixture_store::MemorySecrets::default()));
        let beichen = DesktopBeichenState::with_runtime_override(layout, Some(root.join("absent-sidecar")));
        let formal = DesktopXingshiFormalState::new(root.join("formal")).unwrap();
        let mut app = tauri::Builder::<tauri::Wry>::default().any_thread()
            .manage(identity).manage(mode).manage(postgres).manage(beichen).manage(formal)
            .manage(crate::DesktopAuthenticatedRuntimeWarmupState::default())
            .setup(|app| {
                crate::xingshi_formal::install_gateway(app.handle())
                    .map_err(|code| -> Box<dyn std::error::Error> { code.into() })?;
                Ok(())
            })
            .build(tauri::test::mock_context::<tauri::Wry, _>(tauri::test::noop_assets())).unwrap();
        assert!(app.webview_windows().is_empty());
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            eprintln!("formal-gateway-registration stage=setup_begin");
            // build() does not run setup. One non-looping iteration invokes
            // the actual composition callback before touching its gateway.
            #[allow(deprecated)]
            app.run_iteration(|_, _| {});
            let identity = app.state::<DesktopIdentityState>();
            let beichen = app.state::<DesktopBeichenState>();
            let formal = app.state::<DesktopXingshiFormalState>();
            let gateway = beichen.xingshi_formal_gateway.lock().unwrap().clone().expect("composition-root registration");
            eprintln!("formal-gateway-registration stage=setup_complete");
            assert!(beichen.xingshi_cognition_reader.lock().unwrap().is_none());
            assert!(!formal.health(ipc::unix_time_ms().unwrap()).unwrap().scheduler_alive);
            let activity = |actor: &str, workspace: &str| gateway.record_organizer_activity(
                "formal-gateway-activity", actor, workspace, json!({"schema_version": 1, "occurred_at_unix_ms": 42}));
            assert_eq!(activity("old-owner", "old-workspace"), Err("identity.authentication_required"));
            let first = create_owner(&identity, "formal_gateway_owner_a", "Synthetic formal gateway owner A passphrase");
            let first_epoch = gateway.local_scope_epoch(&first.0, &first.1).unwrap();
            assert_eq!(activity(&first.0, &first.1), Err("postgres.runtime_path_invalid"));
            eprintln!("formal-gateway-registration stage=identity_ready");
            assert!(!formal.health(ipc::unix_time_ms().unwrap()).unwrap().scheduler_alive,
                "production activity dispatch precedes every supervisor reconciliation");

            let logout = identity.handle_logout(command(crate::auth::IDENTITY_LOGOUT_COMMAND, "formal-gateway-logout", IdentityLogoutRequest {})).unwrap();
            assert!(matches!(logout.outcome, CommandOutcome::Succeeded { .. }));
            crate::shutdown_authenticated_postgres(app.handle());
            assert!(Arc::ptr_eq(&gateway, beichen.xingshi_formal_gateway.lock().unwrap().as_ref().unwrap()));
            assert_eq!(activity(&first.0, &first.1), Err("identity.authentication_required"));
            assert_eq!(gateway.local_scope_epoch(&first.0, &first.1), Err("identity.authentication_required"));
            let login = identity.handle_login(command(crate::auth::IDENTITY_LOGIN_COMMAND, "formal-gateway-login", IdentityLoginRequest {
                account_name: "formal_gateway_owner_a".to_owned(), passphrase: "Synthetic formal gateway owner A passphrase".to_owned(),
            })).unwrap();
            assert!(matches!(login.outcome, CommandOutcome::Succeeded { .. }));
            assert_ne!(gateway.local_scope_epoch(&first.0, &first.1).unwrap(), first_epoch);
            assert_eq!(activity(&first.0, &first.1), Err("postgres.runtime_path_invalid"));

            let logout = identity.handle_logout(command(crate::auth::IDENTITY_LOGOUT_COMMAND, "formal-gateway-owner-change", IdentityLogoutRequest {})).unwrap();
            assert!(matches!(logout.outcome, CommandOutcome::Succeeded { .. }));
            let current = create_owner(&identity, "formal_gateway_owner_b", "Synthetic formal gateway owner B passphrase");
            assert_ne!(current.0, first.0);
            assert_eq!(activity(&first.0, &first.1), Err("xingshi.organizer_activity_gateway_scope_mismatch"));
            assert_eq!(gateway.recovery_workspace_scope(&first.0), Err("xingshi.formal.gateway_scope_mismatch"));
            assert_eq!(activity(&current.0, &current.1), Err("postgres.runtime_path_invalid"));
            eprintln!("formal-gateway-registration stage=owner_cycle_complete");

            let recovery = formal.enter_offline_recovery(app.handle(), Duration::from_secs(2)).unwrap();
            assert_eq!(beichen.pause_for_offline_recovery(Duration::from_secs(2)).unwrap(), None);
            assert!(Arc::ptr_eq(&gateway, beichen.xingshi_formal_gateway.lock().unwrap().as_ref().unwrap()));
            assert_eq!(activity(&current.0, &current.1), Err("xingshi.offline_recovery_active"));
            assert_eq!(activity(&first.0, &first.1), Err("xingshi.offline_recovery_active"));
            formal.exit_offline_recovery_and_restart(app.handle(), recovery).unwrap();
            assert_eq!(activity(&first.0, &first.1), Err("xingshi.organizer_activity_gateway_scope_mismatch"));
            assert_eq!(activity(&current.0, &current.1), Err("postgres.runtime_path_invalid"));
            eprintln!("formal-gateway-registration stage=offline_recovery_complete");
        }));
        let stopped = app.state::<DesktopXingshiFormalState>().shutdown_timeout(Duration::from_secs(5));
        app.state::<DesktopBeichenState>().detach_xingshi_formal_gateway();
        app.state::<crate::DesktopPostgresState>().shutdown();
        let mut cleanup_failure = None;
        if stopped {
            // All scoped State/gateway borrows above are gone and the only
            // product thread has joined. Removing only our owned states is
            // safe here; Tauri's internal AppHandle owners may outlive App.
            #[allow(deprecated)]
            let released = [
                app.unmanage::<DesktopXingshiFormalState>().is_some(),
                app.unmanage::<DesktopBeichenState>().is_some(),
                app.unmanage::<crate::DesktopPostgresState>().is_some(),
                app.unmanage::<DesktopIdentityState>().is_some(),
                app.unmanage::<crate::DesktopModeState>().is_some(),
                app.unmanage::<crate::DesktopAuthenticatedRuntimeWarmupState>().is_some(),
            ];
            if released.contains(&false) { cleanup_failure = Some(("owned_state_release_incomplete", None)); }
        } else {
            cleanup_failure = Some(("supervisor_shutdown_unconfirmed", None));
        }
        app.cleanup_before_exit();
        drop(app);
        if cleanup_failure.is_none() {
            if let Err(error) = fs::remove_dir_all(&root) {
                cleanup_failure = Some(("owned_root_cleanup_failed", error.raw_os_error()));
            }
        }
        if let Some((code, os_code)) = cleanup_failure {
            eprintln!("formal-gateway-registration cleanup={code} os_code={os_code:?} fixture_retained=true");
        } else {
            eprintln!("formal-gateway-registration stage=cleanup_complete");
        }
        if let Err(panic) = outcome { std::panic::resume_unwind(panic); }
        if let Some((code, os_code)) = cleanup_failure {
            panic!("formal gateway fixture cleanup failed: {code}, os_code={os_code:?}");
        }
    }

    #[test]
    fn exposure_filter_is_enforced_by_search_describe_and_invoke() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        state
            .install_resource_tools(ResourceToolService::new(
                Arc::new(ControlledFileRegistry::default()),
                Arc::new(ResourceLocationCache::default()),
            ))
            .expect("install resource tools");
        let person_id = "1".repeat(64);
        state
            .set_personal_visible_provider_modules(
                &person_id,
                Some(BTreeSet::from(["module.resource".to_owned()])),
            )
            .expect("expose resource provider");
        let visible = state
            .personal_tool_visibility(&person_id, Some("personal"))
            .expect("visible context");
        let mut gateway = state.tool_gateway.lock().expect("gateway");
        let catalog = gateway
            .search(
                &visible,
                &YichenToolGatewaySearchRequest {
                    query: Some("resource".to_owned()),
                    package_id: Some("yichen.resource".to_owned()),
                    limit: 20,
                    cursor: None,
                },
            )
            .expect("search visible resource tools");
        assert!(!catalog.tools.is_empty());
        let disclosure = gateway
            .describe(
                &visible,
                &YichenToolGatewayDescribeRequest {
                    catalog: catalog.catalog.clone(),
                    tool_id: RESOURCE_CREDENTIAL_READ_TOOL_ID.to_owned(),
                },
            )
            .expect("describe visible tool");
        let preparation = gateway
            .prepare(
                &visible,
                &YichenToolGatewayPrepareRequest {
                    invocation_id: "registry-exposure-test".to_owned(),
                    tool_id: RESOURCE_CREDENTIAL_READ_TOOL_ID.to_owned(),
                    catalog: disclosure.receipt.catalog.clone(),
                    disclosure: disclosure.receipt,
                    arguments: json!({"resource_id": 1}),
                    idempotency: None,
                },
                "0123456789abcdef0123456789abcdef",
            )
            .expect("prepare visible tool");
        drop(gateway);

        state
            .set_personal_visible_provider_modules(&person_id, Some(BTreeSet::new()))
            .expect("hide all providers");
        let hidden = state
            .personal_tool_visibility(&person_id, Some("personal"))
            .expect("hidden context");
        let mut gateway = state.tool_gateway.lock().expect("gateway");
        let hidden_catalog = gateway
            .search(
                &hidden,
                &YichenToolGatewaySearchRequest {
                    query: None,
                    package_id: None,
                    limit: 20,
                    cursor: None,
                },
            )
            .expect("search hidden tools");
        assert!(hidden_catalog.tools.is_empty());
        assert!(
            gateway
                .describe(
                    &hidden,
                    &YichenToolGatewayDescribeRequest {
                        catalog: catalog.catalog,
                        tool_id: RESOURCE_CREDENTIAL_READ_TOOL_ID.to_owned(),
                    },
                )
                .is_err()
        );
        let result = gateway
            .invoke(
                &hidden,
                &YichenToolGatewayInvokeRequest {
                    preparation_id: preparation.preparation_id,
                    user_confirmed: false,
                },
                "0123456789abcdef0123456789abcdef",
            )
            .expect("invoke is returned as a denied tool result");
        assert_ne!(result.status, YichenToolCallStatus::Succeeded);
    }

    #[test]
    fn consequential_component_patch_is_audited_then_runs_only_after_confirmation() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let person_id = "1".repeat(64);
        let workspace_id = "personal";
        let components = DesktopComponentState::new().expect("component host");
        let create = CommandEnvelope::new(
            TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace"),
            "create-journal-audit",
            COMPONENT_INSTANCE_CREATE_COMMAND,
            ComponentInstanceCreateRequest {
                catalog: components.catalog_snapshot().expect("catalog").catalog,
                component_id: "yichen.journal".to_owned(),
            },
        )
        .expect("create envelope");
        let created = components
            .handle_create(create, Some((person_id.clone(), workspace_id.to_owned())))
            .expect("create journal");
        let CommandOutcome::Succeeded { data } = created.outcome else {
            panic!("journal creation must succeed")
        };
        let instance_id = data.instance.expect("journal instance").instance_id;
        let runtime = components.runtime_service();
        let content = components.content_service();
        content
            .publish(
                &ComponentContentPublishRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    component_id: "yichen.journal".to_owned(),
                    instance_id: instance_id.to_owned(),
                    expected_revision: 0,
                    document: ComponentContentDocument {
                        title: Some("Audit draft".to_owned()),
                        format_id: "application/vnd.yichen.rich-document+json;version=1".to_owned(),
                        text: "Before".to_owned(),
                        rich_document: None,
                    },
                    applied_patch_ids: Vec::new(),
                },
                &person_id,
                workspace_id,
            )
            .expect("initial journal content");
        let publish_count = Arc::new(AtomicU64::new(0));
        let observed_publish_count = publish_count.clone();
        state
            .install_desktop_tools(DesktopToolServices {
                app: Arc::new(Mutex::new(None)),
                resource_service: ResourceToolService::new(
                    Arc::new(ControlledFileRegistry::default()),
                    Arc::new(ResourceLocationCache::default()),
                ),
                component_instances: components.instance_manager_service(),
                instance_runtime: runtime.clone(),
                component_content: content.clone(),
                component_commands: ComponentInstanceCommandService::new(runtime),
                patch_publisher: ComponentPatchPublisher::new(move |_| {
                    observed_publish_count.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                }),
                command_publisher: ComponentCommandPublisher::new(|_| Ok(())),
            })
            .expect("install desktop tools");

        let context = state
            .personal_tool_visibility(&person_id, Some(workspace_id))
            .expect("personal visibility");
        let mut gateway = state.tool_gateway.lock().expect("gateway");
        let catalog = gateway
            .search(
                &context,
                &YichenToolGatewaySearchRequest {
                    query: Some("patch".to_owned()),
                    package_id: Some(JOURNAL_CONTENT_TOOLS_PACKAGE_ID.to_owned()),
                    limit: 20,
                    cursor: None,
                },
            )
            .expect("search journal patch");
        assert!(
            catalog
                .tools
                .iter()
                .any(|tool| tool.tool_id == JOURNAL_CONTENT_PATCH_TOOL_ID)
        );
        let disclosure = gateway
            .describe(
                &context,
                &YichenToolGatewayDescribeRequest {
                    catalog: catalog.catalog,
                    tool_id: JOURNAL_CONTENT_PATCH_TOOL_ID.to_owned(),
                },
            )
            .expect("describe journal patch");
        let preparation = gateway
            .prepare(
                &context,
                &YichenToolGatewayPrepareRequest {
                    invocation_id: "journal-patch-audit-01".to_owned(),
                    tool_id: JOURNAL_CONTENT_PATCH_TOOL_ID.to_owned(),
                    catalog: disclosure.receipt.catalog.clone(),
                    disclosure: disclosure.receipt,
                    arguments: json!({
                        "instance_id": instance_id,
                        "expected_revision": 1,
                        "patch": {"kind": "append_text", "text": " after confirmation"}
                    }),
                    idempotency: None,
                },
                "0123456789abcdef0123456789abcdef",
            )
            .expect("prepare consequential journal patch");
        assert_eq!(
            preparation.status,
            YichenToolPreparationStatus::ConfirmationRequired
        );
        assert_eq!(publish_count.load(Ordering::Relaxed), 0);

        let result = gateway
            .invoke(
                &context,
                &YichenToolGatewayInvokeRequest {
                    preparation_id: preparation.preparation_id,
                    user_confirmed: true,
                },
                "0123456789abcdef0123456789abcdef",
            )
            .expect("invoke confirmed journal patch");
        assert_eq!(result.status, YichenToolCallStatus::Succeeded);
        assert_eq!(publish_count.load(Ordering::Relaxed), 1);
        drop(gateway);

        let queued = content
            .get(
                &ComponentContentGetRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    instance_id: instance_id.to_owned(),
                },
                &person_id,
                workspace_id,
            )
            .expect("queued patch state");
        assert_eq!(queued.pending_patches.len(), 1);
    }

    #[test]
    fn remote_visibility_never_falls_back_to_local_provider_modules() {
        let visibility = remote_tool_visibility(&"1".repeat(64), "server.family");
        assert_eq!(visibility.workspace_scope, YichenToolWorkspaceScope::Server);
        assert_eq!(visibility.workspace_id, "server.family");
        assert_eq!(visibility.visible_provider_modules, Some(BTreeSet::new()));
        assert!(visibility.granted_permissions.is_empty());
    }

    #[test]
    fn personal_permissions_are_collected_from_validated_component_packages() {
        let packages = yichen_components::component_tool_packages()
            .expect("validated component tool packages");
        let permissions = personal_component_permissions(&packages);
        let expected = packages
            .iter()
            .flat_map(|package| package.tools.iter())
            .flat_map(|tool| tool.required_permissions.iter().cloned())
            .collect::<BTreeSet<_>>();
        assert_eq!(permissions, expected);
        assert!(permissions.contains("component.instance.status.read"));
        assert!(permissions.contains("component.content.patch_status.read"));

        let mut second_author = packages.clone();
        let package = second_author
            .iter_mut()
            .find(|package| package.package_id.ends_with(".content"))
            .expect("author content package");
        package.tools[0]
            .required_permissions
            .push("component.synthetic.command.write".to_owned());
        package.tools[0].required_permissions.sort();
        package.validate().expect("extended validated package");
        assert!(
            personal_component_permissions(&second_author)
                .contains("component.synthetic.command.write")
        );
    }

    #[test]
    fn profile_drain_timeout_is_bounded_and_persists_an_owner_incident() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let state = DesktopBeichenState::with_runtime_override(
            layout,
            Some(root.0.join("missing-runtime")),
        );
        let person_id = "1".repeat(64);
        state.bind_person(&person_id).expect("bind owner");
        let profile_reader = state.profile_transition.read().expect("profile reader");
        let started = Instant::now();
        let activation = state
            .acquire_activation_fence_until(
                started + Duration::from_millis(500),
                "beichen.shutdown_timed_out",
            )
            .expect("activation fence");

        let error = state
            .acquire_profile_transition_until(
                started + Duration::from_millis(120),
                "beichen.shutdown_timed_out",
            )
            .expect_err("profile reader must hold the transition fence");
        assert_eq!(error, "beichen.shutdown_timed_out");
        assert!(started.elapsed() < Duration::from_millis(500));
        state.record_profile_drain_failure(error);
        drop(profile_reader);
        drop(activation);

        let inner = state.inner.lock().expect("state");
        assert_eq!(inner.lifecycle, DesktopBeichenLifecycle::Failed);
        assert_eq!(inner.diagnostic_code.as_deref(), Some(error));
        assert!(inner.next_recovery_attempt_at.is_some());
        let incident = inner.incident.as_ref().expect("persistent incident");
        assert_eq!(incident.person_id, person_id);
        assert_eq!(incident.diagnostic_code, error);
    }

    #[test]
    fn identity_cleanup_profile_steps_share_one_deadline_and_keep_retryable_owner() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout = DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).unwrap();
        let state = DesktopBeichenState::with_runtime_override(layout, Some(root.0.join("missing-runtime")));
        let person_id = "2".repeat(64);
        state.bind_person(&person_id).unwrap();
        let reader = state.profile_transition.read().unwrap();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(100);
        assert_eq!(state.unbind_person_until(deadline), Err("beichen.shutdown_timed_out"));
        assert_eq!(state.deactivate_until(StopReason::UserRequest, deadline), Err("beichen.shutdown_timed_out"));
        assert!(matches!(state.profile_exclusive_for_identity_cleanup(deadline), Err("beichen.shutdown_timed_out")));
        assert!(started.elapsed() < Duration::from_millis(700), "later stages must not reset their timeout");
        assert_eq!(state.inner.lock().unwrap().desired_owner.as_ref().unwrap().person_id, person_id);
        drop(reader);
        state.unbind_person_until(Instant::now() + Duration::from_secs(1)).unwrap();
        assert!(state.inner.lock().unwrap().desired_owner.is_none());
        assert!(state.profile_exclusive_for_identity_cleanup(Instant::now() + Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn desktop_base_tool_packages_load_into_the_gateway_registry() {
        let packages = desktop_base_tool_packages().expect("desktop base tool packages");
        for package in &packages {
            yichen_tool_registry::YichenToolRegistry::default()
                .replace_all(vec![package.clone()])
                .unwrap_or_else(|error| {
                    panic!("desktop package {} is invalid: {error}", package.package_id)
                });
        }
        yichen_tool_registry::YichenToolRegistry::default()
            .replace_all(packages)
            .expect("desktop base packages must satisfy the gateway registry");
    }

    #[test]
    fn native_beichen_browser_preparation_keeps_frozen_surface_and_generation() {
        const TRACE: &str = "0123456789abcdef0123456789abcdef";
        let visibility = personal_tool_visibility_with_permissions(
            &"1".repeat(64), Some("personal"), BTreeSet::new(), None,
        );
        let principal = |generation| YichenToolCallerPrincipal::module(
            "module.beichen.local", format!("native-browser-generation-{generation}"),
        ).unwrap();
        let scoped = YichenToolVisibilityContext {
            caller_principal: principal(7), ..visibility.clone()
        };
        let mut gateway = DesktopToolGateway::new(BoundedToolAudit::default(), SystemToolClock, EmptyTaskQueryPort);
        gateway.replace_packages(vec![browser_tool_package().unwrap()]).unwrap();
        let catalog = gateway.visible_catalog(&visibility).unwrap().catalog;
        let disclosure = gateway.describe(&visibility, &YichenToolGatewayDescribeRequest {
            catalog: catalog.clone(), tool_id: BEICHEN_BROWSER_ACQUIRE_TOOL.to_owned(),
        }).unwrap();
        let mut prepare = YichenToolGatewayPrepareRequest {
            invocation_id: "native-browser-prepare".to_owned(),
            tool_id: BEICHEN_BROWSER_ACQUIRE_TOOL.to_owned(), catalog,
            disclosure: disclosure.receipt,
            arguments: json!({"intent":"visual_verification", "surface":"conversation_sidebar"}),
            idempotency: None,
        };
        let sidebar = gateway.prepare(&scoped, &prepare, TRACE).unwrap();
        assert_eq!(sidebar.status, YichenToolPreparationStatus::ConfirmationRequired);
        let invoke = YichenToolGatewayInvokeRequest {
            preparation_id: sidebar.preparation_id, user_confirmed: true,
        };
        for wrong in [None, Some(principal(8))] {
            assert_eq!(browser_preparation_visibility(&gateway, &visibility, &invoke, || Ok(wrong)),
                Err("yichen.tool_gateway_scope_mismatch"));
        }
        let exact = browser_preparation_visibility(&gateway, &visibility, &invoke, || Ok(Some(principal(7)))).unwrap();
        assert_eq!(exact.as_ref(), Some(&scoped));
        assert_eq!(gateway.invoke(&scoped, &YichenToolGatewayInvokeRequest {
            user_confirmed: false, ..invoke.clone()
        }, TRACE).unwrap_err().kind(), ToolGatewayErrorKind::ConfirmationRequired);

        prepare.arguments.as_object_mut().unwrap().remove("surface");
        let gateway = Mutex::new(gateway);
        let mut host_request = SidecarHostRequest {
            protocol_version: yichen_contracts::SIDECAR_PROTOCOL_VERSION,
            parent_request_id: "native-browser-run".to_owned(),
            gateway_request_id: "native-browser-prep".to_owned(),
            operation: YICHEN_TOOL_GATEWAY_PREPARE_OPERATION.to_owned(),
            payload: serde_json::to_value(&prepare).unwrap(),
        };
        assert_eq!(dispatch_tool_gateway(&gateway, &visibility, TRACE, &host_request).unwrap()["status"], "ready");
        host_request.payload["arguments"]["surface"] = "conversation_sidebar".into();
        assert_eq!(dispatch_tool_gateway(&gateway, &visibility, TRACE, &host_request),
            Err("browser_service.beichen_conversation_scope_required"));
    }

    #[test]
    fn framework_page_capture_does_not_open_native_operations_or_other_providers() {
        let mut gateway = DesktopToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        );
        gateway
            .replace_packages(desktop_base_tool_packages().expect("packages"))
            .expect("registry");
        let person_id = "1".repeat(64);
        let page_only = personal_tool_visibility_with_permissions(
            &person_id,
            Some("personal"),
            BTreeSet::new(),
            Some(BTreeSet::from(["module.browser".to_owned()])),
        );
        let page_catalog = gateway.visible_catalog(&page_only).expect("page catalog");
        let native_ids = page_catalog
            .tools
            .iter()
            .filter(|tool| tool.package_id == "yichen.agent_control")
            .map(|tool| tool.tool_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(native_ids, vec!["yichen.agent_control.page_capture"]);
        assert!(
            page_catalog
                .tools
                .iter()
                .any(|tool| tool.tool_id == "browser.service.browser_open")
        );
        assert!(
            !page_catalog
                .tools
                .iter()
                .any(|tool| tool.package_id == "yichen.workbench")
        );
        assert!(
            !page_only
                .visible_provider_modules
                .as_ref()
                .expect("allowlist")
                .contains("module.agent_control")
        );
        for modules in [
            None,
            Some(BTreeSet::from(["module.agent_control".to_owned()])),
        ] {
            let old_native = personal_tool_visibility_with_permissions(
                &person_id,
                Some("personal"),
                BTreeSet::new(),
                modules,
            );
            let catalog = gateway
                .visible_catalog(&old_native)
                .expect("old native catalog");
            let actual = catalog
                .tools
                .iter()
                .filter(|tool| tool.package_id == "yichen.agent_control")
                .map(|tool| tool.tool_id.clone())
                .collect::<Vec<_>>();
            let expected = agent_control_tool_package()
                .tools
                .iter()
                .map(|tool| tool.tool_id.clone())
                .collect::<Vec<_>>();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn computer_use_discovery_does_not_expose_manual_vision_or_ambient_grants() {
        let state = DesktopVisionControlState::default();
        let mut gateway = DesktopToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        );
        let packages = desktop_base_tool_packages().expect("packages");
        assert!(!packages.iter().any(|package| package.package_id == "yichen.vision_control"));
        assert!(packages.iter().any(|package| package.package_id == "yichen.computer_use"));
        gateway
            .replace_packages(packages)
            .expect("registry");
        let person_id = "1".repeat(64);
        let visibility = personal_tool_visibility_with_permissions(
            &person_id,
            Some("personal"),
            BTreeSet::from([
                "vision_control.session.capture".to_owned(),
                crate::beichen_computer_use::SESSION_PERMISSION.to_owned(),
                crate::agent_bridge::VISION_INPUT_PERMISSION.to_owned(),
            ]),
            Some(BTreeSet::from(["module.vision_control".to_owned(), crate::beichen_computer_use::PROVIDER.to_owned()])),
        );
        for mode in ["vision_only", "full_control"] {
            state.test_activate(&person_id, "personal", mode, &"1".repeat(32));
            for package_id in ["yichen.vision_control", "yichen.computer_use"] {
                let search = YichenToolGatewaySearchRequest {
                    query: None, package_id: Some(package_id.to_owned()), limit: 20, cursor: None,
                };
                let result = gateway.search(&visibility, &search).expect("scoped search");
                assert!(result.tools.is_empty(), "{mode} exposed {package_id}");
                assert!(gateway.describe(&visibility, &YichenToolGatewayDescribeRequest {
                    catalog: result.catalog, tool_id: format!("{package_id}.capture"),
                }).is_err());
            }
        }
    }

    #[test]
    fn workbench_package_remains_discoverable_under_ranked_search_queries() {
        let mut gateway = YichenToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        );
        gateway
            .replace_packages(desktop_base_tool_packages().expect("desktop packages"))
            .expect("load desktop packages");
        let visibility = personal_tool_visibility_with_permissions(
            &"1".repeat(64),
            Some("personal"),
            BTreeSet::new(),
            Some(BTreeSet::from([WORKBENCH_PROVIDER_MODULE.to_owned()])),
        );

        for (query, package_id) in [
            ("task_submit", Some("yichen.workbench")),
            ("workbench task submit", None),
        ] {
            let result = gateway
                .search(
                    &visibility,
                    &YichenToolGatewaySearchRequest {
                        query: Some(query.to_owned()),
                        package_id: package_id.map(str::to_owned),
                        limit: 20,
                        cursor: None,
                    },
                )
                .expect("ranked workbench search");
            assert_eq!(
                result.tools.first().map(|tool| tool.tool_id.as_str()),
                Some("yichen.workbench.task_submit"),
                "unexpected first result for {query}"
            );
            assert!(result.total >= 1);
        }
    }

    #[test]
    fn browser_package_is_progressively_discoverable_only_for_its_visible_provider() {
        let mut gateway = YichenToolGateway::new(
            BoundedToolAudit::default(),
            SystemToolClock,
            EmptyTaskQueryPort,
        );
        gateway
            .replace_packages(desktop_base_tool_packages().expect("desktop packages"))
            .expect("load desktop packages");
        let person_id = "1".repeat(64);
        let hidden = personal_tool_visibility_with_permissions(
            &person_id,
            Some("personal"),
            BTreeSet::new(),
            Some(BTreeSet::new()),
        );
        let hidden_result = gateway
            .search(
                &hidden,
                &YichenToolGatewaySearchRequest {
                    query: Some("browser_open".to_owned()),
                    package_id: Some("browser.service".to_owned()),
                    limit: 20,
                    cursor: None,
                },
            )
            .expect("hidden browser search");
        assert!(hidden_result.tools.is_empty());

        let visible = personal_tool_visibility_with_permissions(
            &person_id,
            Some("personal"),
            BTreeSet::new(),
            Some(BTreeSet::from(["module.browser".to_owned()])),
        );
        let result = gateway
            .search(
                &visible,
                &YichenToolGatewaySearchRequest {
                    query: Some("browser.service".to_owned()),
                    package_id: None,
                    limit: 20,
                    cursor: None,
                },
            )
            .expect("visible browser search");
        assert_eq!(result.total, 16);
        assert!(
            result
                .tools
                .iter()
                .any(|tool| tool.tool_id == "browser.service.browser_open")
        );
        let disclosure = gateway
            .describe(
                &visible,
                &YichenToolGatewayDescribeRequest {
                    catalog: result.catalog,
                    tool_id: "browser.service.browser_open".to_owned(),
                },
            )
            .expect("describe browser open");
        assert_eq!(
            disclosure.definition.tool_id,
            "browser.service.browser_open"
        );
        assert!(
            disclosure
                .definition
                .input_schema
                .get("destination")
                .is_none()
        );
        assert!(
            disclosure
                .definition
                .input_schema
                .get("properties")
                .is_some()
        );
    }

    #[test]
    fn beichen_may_design_content_votes_while_core_switch_is_off() {
        assert!(!beichen_proposal_design_requires_core(
            GovernanceProposalKind::PersonaUpdate
        ));
        assert!(!beichen_proposal_design_requires_core(
            GovernanceProposalKind::WorkModeUpdate
        ));
        assert!(beichen_proposal_design_requires_core(
            GovernanceProposalKind::AddExternalCoreAdmin
        ));
        assert!(beichen_proposal_design_requires_core(
            GovernanceProposalKind::RemoveExternalCoreAdmin
        ));
    }
}
