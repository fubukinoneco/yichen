//! Localhost-only agent control bridge.
//!
//! The desktop app exposes a small HTTP/JSON API on `127.0.0.1` so an
//! external agent (for example Codex) can inspect and drive the running app
//! directly instead of relying on screenshots or UI clicks. The endpoint
//! file is written under `data/system/agent-bridge/endpoint.json` and
//! contains the random port, a per-process bearer token, and the process id.
//! Every request must present `Authorization: Bearer <token>`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, Runtime, State, Url, Webview};
use yichen_contracts::{
    ACTIVITY_CONTEXT_SCHEMA_VERSION, ActivityContextEnvelope, ActivityContextProjection,
    ActivitySurfaceKind, ActivitySurfaceRef, BeichenConversationSendRequest,
    BeichenConversationTerminalAckRequest, BeichenConversationTerminalPullRequest, CommandEnvelope,
    CommandOutcome, CommandResponseEnvelope, ComponentInstanceState, ConfirmationBinding,
    DesktopExitConfirmRequest, DesktopExitPlanRequest, ErrorEnvelope,
    ExternalIndexV2LoginCancelRequest, ExternalIndexV2LoginPollRequest,
    ExternalIndexV2LoginStartRequest, ExternalIndexV2LoginStatusRequest,
    INSTANCE_RUNTIME_CONTRACT_VERSION, InstanceLifecycle, InstanceListRequest, InstanceOwnerKind,
    InstanceSafeFieldValue, LlmWorkbenchRunReference, LlmWorkbenchRunSnapshot,
    RESOURCE_STAGE3_CLASSIFICATION_LIST_OPERATION, RESOURCE_STAGE3_KNOWLEDGE_BATCH_START_OPERATION,
    ResourceAttentionDisposition, ResourceControlPlaneCursor, ResourceControlPlaneDetailRequest,
    ResourceControlPlaneListFilter, ResourceControlPlaneListRequest,
    ResourceControlPlaneTaskCursor, ResourceControlPlaneTaskListRequest,
    ResourceIndexBatchEngineSelector, ResourceIndexExecutionSnapshot,
    ResourceIndexReviewLoadRequest, ResourceIndexReviewLoadResult, ResourceIndexReviewSaveRequest,
    ResourceIndexReviewUnitView, ResourceIndexSchemeLoadRequest, ResourceIndexSchemeLoadResult,
    ResourceManagerCatalogLoadRequest, ResourceManagerCatalogLoadResult,
    ResourceManagerForceUpdateResult, ResourceManagerForceUpdateSelection,
    ResourceManagerIndexActivityLoadRequest, ResourceManagerIndexActivityLoadResult,
    ResourceManagerIndexBatchActivity, ResourceManagerIndexControlAction,
    ResourceManagerIndexControlRequest, ResourceManagerIndexRequest,
    ResourceManagerIndexRunProgress, ResourceManagerIndexRunStatus,
    ResourceManagerMutationExecuteRequest, ResourceManagerMutationPlanRequest,
    ResourceManagerRegisterFileRequest, ResourceManagerResourceInfo,
    ResourceManagerStage2RetryRequest, ResourceManagerStage2ReviewLoadRequest,
    ResourceManagerStage2SessionRevisionRequest, ResourceManagerStage2StartRequest,
    ResourceReviewBatchExecuteRequest, ResourceReviewBatchPlan, ResourceReviewBatchPlanRequest,
    ResourceReviewCursor, ResourceReviewEventListFilter, ResourceReviewListFilter,
    ResourceReviewQuarantineRequest, ResourceReviewSlotPredicate, ResourceReviewSlotState,
    ResourceReviewStage, ResourceReviewState, ResourceStage3KnowledgeBatchSelection,
    ResourceStage3KnowledgeBatchStartRequest, ResourceStage3SliceClassificationBindRequest,
    ResourceTaskStage, ResourceTaskState, ResourceUseIdRequest, ResourceUsePrepareRequest,
    ResourceUseSnapshot, TraceContext, YichenDiagnosticRecord,
};
use yichen_files::FileAccessScope;
#[cfg(feature = "temporary-auth-bypass")]
use yichen_resource::ManagedDirectoryCredentialEntry;
use yichen_resource::Stage1DirectParentRuntimeDiagnostic;
use yichen_resource::stage3::{
    RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES, stage3_text_extension_supported,
};
use yichen_runtime::{DataDirectory, DataRootLayout};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::beichen::DesktopBeichenState;
use crate::component_host::DesktopComponentState;
use crate::file_picker::DesktopFilePickerState;
use crate::ipc_caller::is_main_renderer;
use crate::llm_workbench::{
    DesktopLlmWorkbenchState, LlmWorkbenchTaskGetPayload, LlmWorkbenchTaskListPayload,
    LlmWorkbenchTaskTranscriptPayload,
};
use crate::media_source::DesktopMediaSourceState;
use crate::mode::DesktopModeState;
use crate::page_capture::DesktopPageCaptureState;
use crate::resource_control_plane::{
    RESOURCE_MANAGER_CONTROL_PLANE_DETAIL_COMMAND, RESOURCE_MANAGER_CONTROL_PLANE_LIST_COMMAND,
    RESOURCE_MANAGER_CONTROL_PLANE_TASK_LIST_COMMAND, resource_manager_control_plane_detail,
    resource_manager_control_plane_list, resource_manager_control_plane_task_list,
};
#[cfg(feature = "temporary-auth-bypass")]
use crate::resource_manager::resource_manager_register_test_directory;
use crate::resource_manager::{
    DesktopResourceManagerState, RESOURCE_MANAGER_CATALOG_LOAD_COMMAND,
    RESOURCE_MANAGER_EXTERNAL_V2_LOGIN_CANCEL_COMMAND,
    RESOURCE_MANAGER_EXTERNAL_V2_LOGIN_POLL_COMMAND,
    RESOURCE_MANAGER_EXTERNAL_V2_LOGIN_START_COMMAND,
    RESOURCE_MANAGER_EXTERNAL_V2_LOGIN_STATUS_COMMAND, RESOURCE_MANAGER_FORCE_UPDATE_COMMAND,
    RESOURCE_MANAGER_INDEX_ACTIVITY_LOAD_COMMAND, RESOURCE_MANAGER_INDEX_COMMAND,
    RESOURCE_MANAGER_INDEX_CONTROL_COMMAND, RESOURCE_MANAGER_INDEX_REVIEW_LOAD_COMMAND,
    RESOURCE_MANAGER_INDEX_REVIEW_SAVE_COMMAND, RESOURCE_MANAGER_INDEX_SCHEME_LOAD_COMMAND,
    RESOURCE_MANAGER_REGISTER_FILE_COMMAND, RESOURCE_MANAGER_REVIEW_BATCH_EXECUTE_COMMAND,
    RESOURCE_MANAGER_REVIEW_BATCH_PLAN_COMMAND, RESOURCE_MANAGER_REVIEW_CLAIM_COMMAND,
    RESOURCE_MANAGER_REVIEW_DETAIL_COMMAND, RESOURCE_MANAGER_REVIEW_DRAFT_SAVE_COMMAND,
    RESOURCE_MANAGER_REVIEW_EVENTS_COMMAND, RESOURCE_MANAGER_REVIEW_LIST_COMMAND,
    RESOURCE_MANAGER_REVIEW_PUBLISH_COMMAND, RESOURCE_MANAGER_REVIEW_QUARANTINE_COMMAND,
    RESOURCE_MANAGER_REVIEW_RECONCILE_COMMAND, RESOURCE_MANAGER_REVIEW_REJECT_COMMAND,
    RESOURCE_MANAGER_REVIEW_RELEASE_COMMAND, RESOURCE_MANAGER_REVIEW_RETURN_COMMAND,
    RESOURCE_MANAGER_STAGE2_CANCEL_COMMAND, RESOURCE_MANAGER_STAGE2_PAUSE_COMMAND,
    RESOURCE_MANAGER_STAGE2_RESUME_COMMAND, RESOURCE_MANAGER_STAGE2_RETRY_COMMAND,
    RESOURCE_MANAGER_STAGE2_REVIEW_LOAD_COMMAND, RESOURCE_MANAGER_STAGE2_START_COMMAND,
    RESOURCE_MANAGER_STAGE3_OCR_CAPABILITIES_COMMAND, RESOURCE_MANAGER_STAGE3_SETTINGS_COMMAND,
    RESOURCE_MANAGER_STAGE3_SLICE_CLASSIFICATION_LIST_COMMAND,
    RESOURCE_MANAGER_STAGE3_SLICE_CLASSIFICATION_SET_COMMAND,
    RESOURCE_MANAGER_STAGE3_TARGETS_COMMAND, ResourceManagerReviewClaimRequest,
    ResourceManagerReviewCloseRequest, ResourceManagerReviewDetailRequest,
    ResourceManagerReviewDraftSaveRequest, ResourceManagerReviewPublishRequest,
    ResourceManagerReviewReconcileRequest, ResourceManagerReviewReleaseRequest,
    ResourceManagerStage3OcrCapabilitiesRequest, ResourceManagerStage3SettingsRequest,
    ResourceManagerStage3TargetsRequest, authenticated_resource_store,
    resource_manager_catalog_load,
    resource_manager_external_v2_login_cancel, resource_manager_external_v2_login_poll,
    resource_manager_external_v2_login_start, resource_manager_external_v2_login_status,
    resource_manager_index, resource_manager_index_activity_load,
    resource_manager_index_control, resource_manager_index_review_load,
    resource_manager_index_review_save, resource_manager_index_scheme_load,
    resource_manager_register_file, resource_manager_review_batch_execute,
    resource_manager_review_batch_plan, resource_manager_review_claim,
    resource_manager_review_detail, resource_manager_review_draft_save,
    resource_manager_review_events, resource_manager_review_list, resource_manager_review_publish,
    resource_manager_review_quarantine, resource_manager_review_reconcile,
    resource_manager_review_reject, resource_manager_review_release,
    resource_manager_review_return, resource_manager_stage2_cancel, resource_manager_stage2_pause,
    resource_manager_stage2_resume, resource_manager_stage2_retry,
    resource_manager_stage2_review_load, resource_manager_stage2_start,
    resource_manager_stage3_ocr_capabilities, resource_manager_stage3_settings,
    resource_manager_stage3_slice_classification_list,
    resource_manager_stage3_slice_classification_set, resource_manager_stage3_targets,
};
use crate::resource_mutation::{
    DesktopResourceMutationPlanState, RESOURCE_MANAGER_MUTATION_EXECUTE_COMMAND,
    RESOURCE_MANAGER_MUTATION_PLAN_COMMAND, resource_manager_mutation_execute,
    resource_manager_mutation_plan,
};
use crate::resource_stage3_classification_runtime::{
    DesktopResourceStage3ClassificationState, resource_manager_stage3_classification_list,
};
use crate::resource_stage3_knowledge_runtime::resource_manager_stage3_knowledge_batch_start;
use crate::resource_use::{
    DesktopResourceUseState, RESOURCE_MANAGER_USE_CANCEL_COMMAND,
    RESOURCE_MANAGER_USE_COMMIT_COMMAND, RESOURCE_MANAGER_USE_PREPARE_COMMAND,
    RESOURCE_MANAGER_USE_STATUS_COMMAND, resource_manager_use_cancel, resource_manager_use_commit,
    resource_manager_use_prepare, resource_manager_use_status,
};
#[cfg(feature = "temporary-auth-bypass")]
use crate::temporary_auth_bypass;

fn agent_error_detail(error: &ErrorEnvelope) -> String {
    format!(
        "{} cause={} params={}",
        error.code,
        error.cause_code.as_deref().unwrap_or("-"),
        serde_json::to_string(&error.safe_params).unwrap_or_else(|_| "{}".to_owned())
    )
}

const ENDPOINT_SCHEMA_VERSION: u32 = 1;
const CONTROL_PACKAGE_ID: &str = "yichen.agent_control";
const CONTROL_PACKAGE_SUMMARY: &str = "易辰框架原生接口；page_capture 用于获取易辰主前端当前页面图像，不截电脑屏幕或视觉模块目标。其他原生操作按原有授权开放，先读取具体工具定义。";
const MAX_REQUEST_BYTES: usize = 1_048_576;
const MAX_RUN_LIST: usize = 50;
const MAX_CORRELATED_WORKBENCH_FAILURES: usize = 8;
const MAX_JSON_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const MAX_WORKBENCH_DELIVERY_COUNT: u64 = 1_000_000;
const WORKBENCH_TIMING_PROBE_OPERATIONS: &[&str] = &[
    "composition.provider-bundle",
    "composition.child-results",
    "composition.child-result-event-bytes",
    "composition.child-result-parse",
    "composition.child-result-consumed-skip",
    "composition.child-result-selected",
    "provider.bundle.attempt-state-read",
    "provider.bundle.canonical-read",
    "provider.bundle.canonical-parse",
    "provider.bundle.model-read",
    "provider.bundle.model-compare",
    "provider.bundle.ledger-read",
    "provider.bundle.ledger-compare",
    "provider.bundle.ui-diagnostic-read",
    "provider.bundle.ui-diagnostic-compare",
    "store.windows-directory-retained-verify",
    "store.windows-directory-reopen",
    "store.ledger-transaction-read",
    "store.ledger-transaction-bytes",
    "store.ledger-transaction-parse",
    "store.ledger-transaction-verify",
    "store.read-transactions",
    "store.read-transactions.mutation-hit",
    "store.read-transactions.scope-hit",
    "store.read-transactions.head-hit",
    "store.read-transactions.full-recovery",
    "store.read-artifact",
    "store.artifact-descriptor-read",
    "store.artifact-descriptor-bytes",
    "store.artifact-descriptor-parse",
    "store.artifact-blob-read",
    "store.artifact-blob-bytes",
    "store.artifact-content-hash",
    "store.artifact-authority-verify",
];
const WORKBENCH_DELIVERY_STAGES: &[&str] = &["scope", "pull", "observe", "publish", "ack"];
const WORKBENCH_DELIVERY_ERROR_CLASSES: &[&str] = &[
    "state", "storage", "clock", "port", "contract", "binding", "runtime", "timeout", "rejected",
    "unknown",
];
const WORKBENCH_DELIVERY_ERROR_CODES: &[&str] = &[
    "beichen.state_unavailable",
    "beichen.clock_unavailable",
    "beichen.workbench.delivery_storage_unavailable",
    "beichen.workbench.delivery_invalid",
    "beichen.workbench.binding_not_found",
    "beichen.workbench.binding_conflict",
    "beichen.workbench.inbox_unavailable",
    "beichen.workbench.inbox_contract_invalid",
    "beichen.workbench.ack_unavailable",
    "beichen.workbench.ack_unconfirmed",
    "beichen.workbench.context_unavailable",
    "beichen.workbench.authority_expired",
    "beichen.runtime_not_started",
    "beichen.runtime_degraded_ingress_denied",
    "beichen.input_queue_full",
    "beichen.workbench_feedback_thread_not_found",
    "beichen.workbench_feedback_thread_conflict",
    "beichen.agent_task_service_unavailable",
    "beichen.agent_task_not_found",
    "beichen.agent_task_conflict",
    "beichen.logical_work_threads_unavailable",
    "beichen.workbench_terminal_invalid",
    "beichen.workbench_terminal_submit_failed",
    "beichen.tool_gateway_busy",
    "sidecar.handler_failed",
    "beichen.not_ready",
    "beichen.operation_busy",
    "beichen.request_cancelled",
    "beichen.request_failed",
    "beichen.request_timed_out",
    "beichen.runtime_unavailable",
    "beichen.protocol_failed",
    "beichen.protocol_timed_out",
    "beichen.protocol_disconnected",
    "beichen.protocol_frame_too_large",
    "llm.workbench.request_invalid",
    "llm.workbench.response_invalid",
    "llm.workbench.runtime_unavailable",
    "llm.workbench.identity_changed",
    "llm.workbench.not_running",
    "llm.workbench.not_ready",
    "llm.workbench.authentication_failed",
    "llm.workbench.protocol_failed",
    "llm.workbench.protocol_timed_out",
    "llm.workbench.protocol_disconnected",
    "llm.workbench.protocol_frame_too_large",
    "llm.workbench.request_cancelled",
    "llm.workbench.request_failed",
    "llm.workbench.request_timed_out",
    "unknown",
];
const DEFAULT_DIAGNOSTICS_TAIL_LINES: u16 = 100;
const MAX_DIAGNOSTICS_TAIL_LINES: u16 = 200;
const MAX_DIAGNOSTICS_READ_BYTES: u64 = 512 * 1024;
const MAX_RESOURCE_REVIEW_DRAFT_BODY_BYTES: usize = 512 * 1024;
const MAX_STAGE1_REVIEW_SAVE_BODY_BYTES: usize = 512 * 1024;
const MAX_IMPORT_INBOX_FILE_NAME_BYTES: usize = 255;
#[cfg(feature = "temporary-auth-bypass")]
const MAX_TEST_DIRECTORY_IMPORT_FILES: usize = 64;
#[cfg(feature = "temporary-auth-bypass")]
const MAX_TEST_DIRECTORY_IMPORT_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
#[cfg(feature = "temporary-auth-bypass")]
const MAX_TEST_DIRECTORY_IMPORT_RELATIVE_PATH_BYTES: usize = 512;
const MAX_AGENT_REVIEW_BATCH_PLANS: usize = 64;
const AGENT_REVIEW_BATCH_PLAN_TTL_MS: u64 = 15 * 60 * 1_000;
pub const VISION_SESSION_APPLY_COMMAND: &str = "beichen.vision_session_apply";
pub const VISION_SESSION_STATUS_COMMAND: &str = "beichen.vision_session_status";
pub const VISION_SESSION_STOP_COMMAND: &str = "beichen.vision_session_stop";
pub const VISION_SESSION_SET_INPUT_AUTHORIZED_COMMAND: &str = "beichen.vision_session_set_input_authorized";
pub const VISION_SESSION_EXIT_INPUT_COMMAND: &str = "beichen.vision_session_exit_input";
const VISION_CONTROL_TARGET_ID_MAX_BYTES: usize = 256;
const MAX_STAGED_VISION_CAPTURES: usize = 128;
pub(crate) const COMPUTER_USE_GRANT_TTL: Duration = Duration::from_secs(10 * 60);
const COMPUTER_USE_AUTHORITY_RECHECK: Duration = Duration::from_secs(10);
pub(crate) const VISION_INPUT_PERMISSION: &str = "vision_control.session.input";

#[derive(Debug, Clone)]
pub(crate) struct VisionSession {
    pub(crate) person_id: String,
    pub(crate) workspace_id: String,
    pub(crate) target_kind: String,
    pub(crate) target_id: String,
    pub(crate) mode_name: String,
    pub(crate) resolution: String,
    pub(crate) session_id: String,
    pub(crate) generation: u64,
    identity_epoch: String,
    native_principal_id: String,
    #[cfg(windows)]
    control_target: Option<Arc<yichen_webview_native::computer_use::VisibleWindowTarget>>,
    input_revision: u64,
    input_grant: Option<VisionInputGrant>,
    staged_captures: VecDeque<StagedVisionCapture>,
}

#[derive(Debug, Clone)]
struct StagedVisionCapture {
    attachment_id: String,
    poll_request_id: Option<String>,
}

#[derive(Debug, Clone, Copy)]
struct VisionInputGrant {
    governance_revision: u64,
    granted_at: Instant,
    checked_at: Instant,
}

impl VisionInputGrant {
    fn unexpired_at(self, now: Instant) -> bool {
        now.saturating_duration_since(self.granted_at) < COMPUTER_USE_GRANT_TTL
    }

    fn authority_fresh_at(self, now: Instant) -> bool {
        now.saturating_duration_since(self.checked_at) < COMPUTER_USE_AUTHORITY_RECHECK
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct VisionTargetBounds {
    x: i64,
    y: i64,
    width: u32,
    height: u32,
}

impl VisionTargetBounds {
    fn contains(&self, inner: &Self) -> bool {
        inner.width > 0
            && inner.height > 0
            && inner.x.checked_sub(self.x).is_some_and(|x| {
                x >= 0 && x <= i64::from(self.width) - i64::from(inner.width)
            })
            && inner.y.checked_sub(self.y).is_some_and(|y| {
                y >= 0 && y <= i64::from(self.height) - i64::from(inner.height)
            })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum VisionFrameGeometry {
    Bounds,
    Client { bounds: VisionTargetBounds },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct VisionCaptureTarget {
    kind: String,
    target_id: String,
    bounds: VisionTargetBounds,
    frame_geometry: VisionFrameGeometry,
    native_handle: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    process_id: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct VisionCaptureSnapshot {
    ok: bool,
    target: VisionCaptureTarget,
    frame_width: u32,
    frame_height: u32,
}

#[cfg(windows)]
impl VisionCaptureSnapshot {
    pub(crate) fn visible_frame(
        &self,
        target: &yichen_webview_native::computer_use::VisibleWindowTarget,
    ) -> Result<yichen_webview_native::computer_use::VisibleDeliveredFrame, &'static str> {
        use yichen_webview_native::computer_use::{PhysicalScreenRect, VisibleCaptureRegion, VisibleDeliveredFrame};
        const ERROR: &str = "computer_use.capture_binding_invalid";
        if !self.target.process_id.is_some_and(|pid| target.matches_capture_identity(self.target.native_handle, pid)) {
            return Err(ERROR);
        }
        let rect = |bounds: &VisionTargetBounds| -> Result<PhysicalScreenRect, &'static str> {
            Ok(PhysicalScreenRect {
                x: i32::try_from(bounds.x).map_err(|_| ERROR)?,
                y: i32::try_from(bounds.y).map_err(|_| ERROR)?,
                width: bounds.width,
                height: bounds.height,
            })
        };
        let region = match &self.target.frame_geometry {
            VisionFrameGeometry::Bounds => VisibleCaptureRegion::WholeWindow,
            VisionFrameGeometry::Client { bounds } => VisibleCaptureRegion::Client(rect(bounds)?),
        };
        Ok(VisibleDeliveredFrame { window: rect(&self.target.bounds)?, region,
            width: self.frame_width, height: self.frame_height })
    }

    pub(crate) fn verify_display_identity(
        &self, identity: &yichen_webview_native::VisionDisplayCaptureIdentity,
    ) -> Result<(), &'static str> {
        let bounds = &self.target.bounds;
        (self.target.kind == "display"
            && self.target.process_id.is_none()
            && identity.matches_snapshot(self.target.native_handle, bounds.x, bounds.y, bounds.width, bounds.height))
            .then_some(())
            .ok_or("computer_use.capture_binding_invalid")
    }
}

#[derive(Debug, Clone, Default)]
pub struct DesktopVisionControlState {
    session: Arc<Mutex<Option<VisionSession>>>,
    apply_revision: Arc<AtomicU64>,
    pending_apply: Arc<AtomicU64>,
    operation: Arc<Mutex<()>>,
    input_authority_probe: Arc<Mutex<()>>,
    pub(crate) computer_use: crate::beichen_computer_use::ComputerUseCoordinator,
}

impl PartialEq for DesktopVisionControlState {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.session, &other.session)
    }
}

impl Eq for DesktopVisionControlState {}

impl DesktopVisionControlState {
    pub(crate) fn try_operation(&self) -> Result<MutexGuard<'_, ()>, &'static str> {
        match self.operation.try_lock() {
            Ok(operation) => Ok(operation),
            Err(TryLockError::WouldBlock) => Err("vision_control.busy"),
            Err(TryLockError::Poisoned(_)) => Err("vision_control.session_state_unavailable"),
        }
    }
    fn begin_apply(&self) -> Result<u64, &'static str> {
        let mut session = self
            .session
            .lock()
            .map_err(|_| "vision_control.session_state_unavailable")?;
        self.computer_use.invalidate_observation("computer_use.observation_changed");
        let revision = self
            .apply_revision
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        self.pending_apply.store(revision, Ordering::Release);
        *session = None;
        Ok(revision)
    }

    fn commit_apply(&self, revision: u64, next: VisionSession) -> Result<(), &'static str> {
        let mut session = self
            .session
            .lock()
            .map_err(|_| "vision_control.session_state_unavailable")?;
        if self.apply_revision.load(Ordering::Acquire) != revision {
            return Err("vision_control.session_ended");
        }
        self.computer_use.invalidate_observation("computer_use.observation_changed");
        *session = Some(next);
        self.pending_apply.store(0, Ordering::Release);
        Ok(())
    }

    fn abort_apply(&self, revision: u64) {
        let _ = self.pending_apply.compare_exchange(revision, 0, Ordering::AcqRel, Ordering::Acquire);
    }

    #[cfg(test)]
    fn replace(&self, session: VisionSession) -> Result<(), &'static str> {
        *self
            .session
            .lock()
            .map_err(|_| "vision_control.session_state_unavailable")? = Some(session);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn test_activate(
        &self,
        person_id: &str,
        workspace_id: &str,
        mode_name: &str,
        session_id: &str,
    ) -> VisionSession {
        let session = VisionSession {
            person_id: person_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            target_kind: "display".to_owned(),
            target_id: "display:one".to_owned(),
            mode_name: mode_name.to_owned(),
            resolution: "720p".to_owned(),
            session_id: session_id.to_owned(),
            generation: 1,
            identity_epoch: "test-epoch".to_owned(),
            native_principal_id: "test-native".to_owned(),
            #[cfg(windows)]
            control_target: None,
            input_revision: 0,
            input_grant: None,
            staged_captures: VecDeque::new(),
        };
        self.replace(session.clone())
            .expect("activate test vision session");
        session
    }

    fn stop_for(
        &self,
        person_id: &str,
        workspace_id: &str,
        observation_id: Option<&str>,
    ) -> Result<bool, &'static str> {
        let mut session = self
            .session
            .lock()
            .map_err(|_| "vision_control.session_state_unavailable")?;
        let matched = session.as_ref().is_some_and(|active| {
            active.person_id == person_id
                && active.workspace_id == workspace_id
                && observation_id.is_none_or(|id| active.session_id == id)
        });
        if matched {
            self.computer_use.invalidate_observation("computer_use.observation_changed");
        }
        if matched || (observation_id.is_none() && session.is_none()) {
            self.apply_revision.fetch_add(1, Ordering::AcqRel);
            self.pending_apply.store(0, Ordering::Release);
        }
        if matched {
            *session = None;
        }
        Ok(matched)
    }

    pub(crate) fn session_for(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<Option<VisionSession>, &'static str> {
        let session = self
            .session
            .lock()
            .map_err(|_| "vision_control.session_state_unavailable")?;
        Ok(session
            .as_ref()
            .filter(|active| active.person_id == person_id && active.workspace_id == workspace_id)
            .cloned())
    }

    pub fn clear(&self) -> Result<(), &'static str> {
        let mut session = self
            .session
            .lock()
            .map_err(|_| "vision_control.session_state_unavailable")?;
        self.computer_use.invalidate("computer_use.identity_changed");
        self.apply_revision.fetch_add(1, Ordering::AcqRel);
        self.pending_apply.store(0, Ordering::Release);
        *session = None;
        Ok(())
    }

    pub(crate) fn authorized_session(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<VisionSession, &'static str> {
        self.session_for(person_id, workspace_id)?
            .ok_or("vision_control.not_enabled")
    }

    pub(crate) fn session_is_current(&self, expected: &VisionSession) -> bool {
        self.session.lock().ok().is_some_and(|session| {
            session.as_ref().is_some_and(|current| current.matches_session(expected))
        })
    }

    fn stop_session(&self, expected: &VisionSession) -> Result<(), &'static str> {
        let mut session = self
            .session
            .lock()
            .map_err(|_| "vision_control.session_state_unavailable")?;
        if session
            .as_ref()
            .is_some_and(|value| value.matches_session(expected))
        {
            self.computer_use.invalidate_observation("computer_use.observation_changed");
            *session = None;
        }
        Ok(())
    }

    fn latest_matching_session(&self, expected: &VisionSession) -> Result<VisionSession, &'static str> {
        self.authorized_session(&expected.person_id, &expected.workspace_id)
            .and_then(|current| {
                current.matches_session(expected).then_some(current)
                    .ok_or("vision_control.session_ended")
            })
    }

    fn change_input_grant(
        &self,
        expected: &VisionSession,
        next: Option<VisionInputGrant>,
        require_same_revision: bool,
    ) -> Result<VisionSession, &'static str> {
        let mut state = self.session.lock().map_err(|_| "vision_control.session_state_unavailable")?;
        let current = state.as_mut().filter(|session| session.matches_session(expected))
            .ok_or("vision_control.session_ended")?;
        if require_same_revision && (current.input_revision != expected.input_revision
            || current.input_grant.map(|g| g.granted_at) != expected.input_grant.map(|g| g.granted_at)) {
            return Err("computer_use.authorization_stale");
        }
        let same_grant = current.input_grant.zip(next).is_some_and(|(old, new)| {
            old.governance_revision == new.governance_revision && old.granted_at == new.granted_at
        });
        if !same_grant {
            let revision = current.input_revision.checked_add(1)
                .ok_or("vision_control.session_state_unavailable")?;
            self.computer_use.invalidate_observation("computer_use.observation_authorization_changed");
            current.input_revision = revision;
        }
        current.input_grant = next;
        Ok(current.clone())
    }

    #[cfg(windows)]
    pub(crate) fn claim_computer_use(
        &self,
        scope: &AuthenticatedInterconnectScope,
        target: &yichen_webview_native::computer_use::VisibleWindowTarget,
        run: &Arc<crate::beichen_computer_use::RunLease>,
        after_read_only: bool,
    ) -> Result<Option<ObservedComputerUseGrant>, &'static str> {
        let state = self.session.lock()
            .map_err(|_| "vision_control.session_state_unavailable")?;
        if self.pending_apply.load(Ordering::Acquire) != 0 {
            return Err("computer_use.observation_changing");
        }
        let observed = match state.as_ref() {
            Some(current) if !current.matches_scope(scope) || current.target_kind == "display" => {
                return Err("computer_use.observation_blocks_control");
            }
            Some(current) if target.still_bound(&current.target_id) => {
                let grant = current.input_grant.filter(|grant| grant.unexpired_at(Instant::now()))
                    .filter(|_| current.input_grant_supported())
                    .ok_or("computer_use.observation_approval_required")?;
                Some(ObservedComputerUseGrant {
                    observation_id: current.session_id.clone(),
                    input_revision: current.input_revision,
                    governance_revision: grant.governance_revision,
                    granted_at: grant.granted_at,
                })
            }
            _ => None,
        };
        if after_read_only {
            self.computer_use.claim_input_after_read(run)?;
        } else {
            self.computer_use.claim(run)?;
        }
        Ok(observed)
    }

    #[cfg(windows)]
    pub(crate) fn renew_observed_computer_use(
        &self,
        expected: &ObservedComputerUseGrant,
        effect_at: Instant,
        renew_run: impl FnOnce() -> bool,
    ) -> bool {
        let Ok(mut state) = self.session.lock() else { return false; };
        let Some(current) = state.as_mut().filter(|session| {
            session.session_id == expected.observation_id && session.input_revision == expected.input_revision
        }) else { return false; };
        let Some(grant) = current.input_grant.as_mut().filter(|grant| {
            grant.governance_revision == expected.governance_revision && grant.unexpired_at(effect_at)
        }) else { return false; };
        if !renew_run() { return false; }
        grant.granted_at = effect_at;
        grant.checked_at = effect_at;
        true
    }

    pub(crate) fn record_staged_capture(
        &self,
        expected: &VisionSession,
        attachment_id: &str,
        poll_request_id: Option<&str>,
    ) -> Result<(), &'static str> {
        let mut session = self.session.lock()
            .map_err(|_| "vision_control.session_state_unavailable")?;
        let current = session.as_mut().filter(|value| value.matches_session(expected))
            .ok_or("vision_control.session_ended")?;
        if current.staged_captures.len() == MAX_STAGED_VISION_CAPTURES {
            current.staged_captures.pop_front();
        }
        current.staged_captures.push_back(StagedVisionCapture {
            attachment_id: attachment_id.to_owned(),
            poll_request_id: poll_request_id.map(str::to_owned),
        });
        Ok(())
    }

    pub(crate) fn admit_staged_poll_capture<T>(
        &self,
        expected: &VisionSession,
        request_id: &str,
        attachment_id: &str,
        admit: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let mut session = self.session.lock()
            .map_err(|_| "vision_control.session_state_unavailable")?;
        let current = session.as_mut().filter(|value| value.matches_session(expected))
            .ok_or("vision_control.session_ended")?;
        let index = current.staged_captures.iter().position(|staged| {
            staged.attachment_id == attachment_id && staged.poll_request_id.as_deref() == Some(request_id)
        })
            .ok_or("vision_control.poll_snapshot_unverified")?;
        let result = admit()?;
        current.staged_captures.remove(index);
        Ok(result)
    }

    pub(crate) fn with_current_observation<T>(
        &self,
        expected: &VisionSession,
        effect: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let session = self.session.lock()
            .map_err(|_| "vision_control.session_state_unavailable")?;
        if !session.as_ref().is_some_and(|current| current.matches_session(expected)) {
            return Err("vision_control.session_ended");
        }
        effect()
    }

    pub(crate) fn staged_capture_modes<'a>(
        &self,
        person_id: &str,
        workspace_id: &str,
        generation: u64,
        attachment_ids: impl Iterator<Item = &'a str>,
    ) -> Result<BTreeMap<String, String>, &'static str> {
        let session = self
            .session
            .lock()
            .map_err(|_| "vision_control.session_state_unavailable")?;
        let Some(current) = session.as_ref().filter(|session| {
            session.person_id == person_id
                && session.workspace_id == workspace_id
                && session.generation == generation
        }) else {
            return Ok(BTreeMap::new());
        };
        // UI attachments carry no mode; only native staging may register a capture.
        Ok(attachment_ids
            .filter(|id| current.staged_captures.iter().any(|staged| {
                staged.attachment_id == *id && staged.poll_request_id.is_none()
            }))
            .map(|id| (id.to_owned(), "vision_only".to_owned()))
            .collect())
    }

}

#[cfg(windows)]
#[derive(Debug, Clone)]
pub(crate) struct ObservedComputerUseGrant {
    pub(crate) observation_id: String,
    input_revision: u64,
    pub(crate) governance_revision: u64,
    pub(crate) granted_at: Instant,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisionSessionApplyPayload {
    target_kind: String,
    target_id: String,
    mode_name: String,
    resolution: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisionSessionStatusPayload {}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisionSessionStopPayload {
    observation_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisionInputAuthorizationPayload {
    observation_id: String,
    target_kind: String,
    target_id: String,
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisionInputTargetPayload {
    observation_id: String,
    target_kind: String,
    target_id: String,
}

#[derive(Debug, Serialize)]
pub struct VisionSessionResult {
    enabled: bool,
    mode_name: Option<String>,
    resolution: Option<String>,
    target_kind: Option<String>,
    target_id: Option<String>,
    observation_id: Option<String>,
    input_grant_supported: bool,
    input_supported: bool,
    input_authorized: bool,
    input_active: bool,
    input_unavailable_reason: Option<&'static str>,
    input_stop_reason: Option<&'static str>,
}

#[derive(Default)]
struct AgentResourceReviewBatchPlanCache {
    entries: Mutex<BTreeMap<String, ResourceReviewBatchPlan>>,
}

impl AgentResourceReviewBatchPlanCache {
    fn insert(&self, plan: ResourceReviewBatchPlan) -> Result<(), String> {
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| "agent.resource_review_batch_cache_unavailable".to_owned())?;
        prune_agent_review_batch_plans(&mut entries, now_unix_ms());
        entries.insert(plan.plan_sha256.clone(), plan);
        while entries.len() > MAX_AGENT_REVIEW_BATCH_PLANS {
            let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, plan)| plan.created_at_unix_ms)
                .map(|(digest, _)| digest.clone())
            else {
                break;
            };
            entries.remove(&oldest);
        }
        Ok(())
    }

    fn load(&self, plan_sha256: &str) -> Result<ResourceReviewBatchPlan, String> {
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| "agent.resource_review_batch_cache_unavailable".to_owned())?;
        prune_agent_review_batch_plans(&mut entries, now_unix_ms());
        entries
            .get(plan_sha256)
            .cloned()
            .ok_or_else(|| "agent.resource_review_batch_plan_missing".to_owned())
    }
}

fn prune_agent_review_batch_plans(
    entries: &mut BTreeMap<String, ResourceReviewBatchPlan>,
    now_unix_ms: u64,
) {
    entries.retain(|_, plan| {
        now_unix_ms.saturating_sub(plan.created_at_unix_ms) <= AGENT_REVIEW_BATCH_PLAN_TTL_MS
    });
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentResourceReviewBatchExecuteRequest {
    plan_sha256: String,
}

#[derive(Debug, Serialize)]
struct IndexReadyItemProjection {
    item_id: String,
    stage1_classification_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct IndexReadyResourceProjection {
    entry_id: String,
    package_name: String,
    record_revision: u64,
    boundary_kind: yichen_contracts::ResourceBoundaryKind,
    primary_entry_ref: String,
    completed_stages: Vec<String>,
    items: Vec<IndexReadyItemProjection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentResourceReviewListRequest {
    stages: Vec<ResourceReviewStage>,
    states: Vec<ResourceReviewState>,
    resource_id: Option<u64>,
    item_id: Option<String>,
    classification_id: Option<String>,
    pipeline_id: Option<String>,
    has_anomaly: Option<bool>,
    page_size: u16,
    before: Option<ResourceReviewCursor>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentResourceFileImportRequest {
    inbox_file_name: String,
    expected_size_bytes: u64,
    expected_sha256: String,
}

#[cfg(feature = "temporary-auth-bypass")]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentResourceTestDirectoryImportRequest {
    inbox_directory_name: String,
    expected_file_count: u16,
    expected_total_size_bytes: u64,
    files: Vec<AgentResourceTestDirectoryImportFile>,
}

#[cfg(feature = "temporary-auth-bypass")]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentResourceTestDirectoryImportFile {
    relative_path: String,
    expected_size_bytes: u64,
    expected_sha256: String,
}

impl AgentResourceReviewListRequest {
    fn into_filter(self) -> ResourceReviewListFilter {
        ResourceReviewListFilter {
            stages: self.stages,
            states: self.states,
            resource_id: self.resource_id,
            item_id: self.item_id,
            classification_id: self.classification_id,
            pipeline_id: self.pipeline_id,
            claimed_by: None,
            has_anomaly: self.has_anomaly,
            page_size: self.page_size,
            before: self.before,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AgentResourceControlPlaneCursor {
    updated_at_unix_ms: u64,
    resource_id: u64,
    projection_revision: u64,
}

impl AgentResourceControlPlaneCursor {
    fn into_contract(self, owner_id: String) -> ResourceControlPlaneCursor {
        ResourceControlPlaneCursor {
            owner_id,
            updated_at_unix_ms: self.updated_at_unix_ms,
            resource_id: self.resource_id,
            projection_revision: self.projection_revision,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AgentResourceControlPlaneListRequest {
    resource_id: Option<u64>,
    complete: Option<bool>,
    action_required: Option<bool>,
    review_states: Vec<ResourceReviewSlotState>,
    review_slots: Vec<ResourceReviewSlotPredicate>,
    task_states: Vec<ResourceTaskState>,
    task_stages: Vec<ResourceTaskStage>,
    page_size: u16,
    before: Option<AgentResourceControlPlaneCursor>,
}

impl AgentResourceControlPlaneListRequest {
    fn into_contract(self, owner_id: String) -> ResourceControlPlaneListRequest {
        let before = self
            .before
            .map(|cursor| cursor.into_contract(owner_id.clone()));
        ResourceControlPlaneListRequest {
            owner_id,
            filter: ResourceControlPlaneListFilter {
                resource_id: self.resource_id,
                complete: self.complete,
                action_required: self.action_required,
                review_states: self.review_states,
                review_slots: self.review_slots,
                task_states: self.task_states,
                task_stages: self.task_stages,
                page_size: self.page_size,
                before,
            },
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentResourceControlPlaneDetailQuery {
    resource_id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AgentStage1ReviewLoadRequest {
    entry_id: Option<String>,
    unit_id: Option<String>,
    session_id: Option<String>,
    target_id: Option<String>,
    limit: Option<u16>,
}

impl AgentStage1ReviewLoadRequest {
    fn validate(&self) -> Result<(), String> {
        let identifiers_valid = [
            self.entry_id.as_deref(),
            self.unit_id.as_deref(),
            self.session_id.as_deref(),
            self.target_id.as_deref(),
        ]
        .into_iter()
        .flatten()
        .all(valid_native_control_id);
        if !identifiers_valid || self.limit.is_some_and(|limit| limit == 0 || limit > 256) {
            return Err("resource.stage1.review_request_invalid".to_owned());
        }
        Ok(())
    }

    fn limit(&self) -> usize {
        usize::from(self.limit.unwrap_or(64))
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AgentResourceControlPlaneTaskCursor {
    updated_at_unix_ms: u64,
    resource_id: u64,
    task_id: String,
}

impl AgentResourceControlPlaneTaskCursor {
    fn into_contract(self, owner_id: String) -> ResourceControlPlaneTaskCursor {
        ResourceControlPlaneTaskCursor {
            owner_id,
            updated_at_unix_ms: self.updated_at_unix_ms,
            resource_id: self.resource_id,
            task_id: self.task_id,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AgentResourceControlPlaneTaskListRequest {
    resource_id: Option<u64>,
    states: Vec<ResourceTaskState>,
    stages: Vec<ResourceTaskStage>,
    attention: Vec<ResourceAttentionDisposition>,
    page_size: u16,
    before: Option<AgentResourceControlPlaneTaskCursor>,
}

impl AgentResourceControlPlaneTaskListRequest {
    fn into_contract(self, owner_id: String) -> ResourceControlPlaneTaskListRequest {
        let before = self
            .before
            .map(|cursor| cursor.into_contract(owner_id.clone()));
        ResourceControlPlaneTaskListRequest {
            owner_id,
            resource_id: self.resource_id,
            states: self.states,
            stages: self.stages,
            attention: self.attention,
            page_size: self.page_size,
            before,
        }
    }
}

type AgentStage2StartRequest = ResourceManagerStage2StartRequest;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentStage2StatusQuery {
    session_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentStage2CancelRequest {
    session_id: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentStage2RevisionControlRequest {
    session_id: u64,
    expected_revision: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentStage2RetryRequest {
    session_id: u64,
    expected_revision: u64,
    node_id: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentEmptyQuery {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentStage3ClassificationBindingSetRequest {
    entry_id: String,
    item_id: String,
    /// Required and explicitly nullable: a missing field must not be treated
    /// as an instruction to clear the operator's persisted binding.
    classification_id: Value,
}

impl AgentStage3ClassificationBindingSetRequest {
    fn into_contract(self) -> Result<ResourceStage3SliceClassificationBindRequest, String> {
        if !valid_native_control_id(&self.entry_id) || !valid_native_control_id(&self.item_id) {
            return Err("resource.stage3.knowledge_slice_binding_invalid".to_owned());
        }
        let classification_id = match self.classification_id {
            Value::Null => None,
            Value::String(value) if valid_native_control_id(&value) => Some(value),
            _ => {
                return Err("resource.stage3.knowledge_slice_binding_invalid".to_owned());
            }
        };
        Ok(ResourceStage3SliceClassificationBindRequest {
            entry_id: self.entry_id,
            item_id: self.item_id,
            classification_id,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "source_kind", rename_all = "snake_case", deny_unknown_fields)]
enum AgentStage3KnowledgeBatchSelection {
    Local {
        entry_id: String,
        selected_item_ids: Option<Vec<String>>,
    },
    External {
        module_id: String,
        module_resource_id: u64,
        selected_item_ids: Option<Vec<u64>>,
    },
}

impl From<AgentStage3KnowledgeBatchSelection> for ResourceStage3KnowledgeBatchSelection {
    fn from(value: AgentStage3KnowledgeBatchSelection) -> Self {
        match value {
            AgentStage3KnowledgeBatchSelection::Local {
                entry_id,
                selected_item_ids,
            } => Self::Local {
                entry_id,
                selected_item_ids,
            },
            AgentStage3KnowledgeBatchSelection::External {
                module_id,
                module_resource_id,
                selected_item_ids,
            } => Self::External {
                module_id,
                module_resource_id,
                selected_item_ids,
            },
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentStage3KnowledgeBatchStartRequest {
    selections: Vec<AgentStage3KnowledgeBatchSelection>,
    reindex: bool,
}

impl AgentStage3KnowledgeBatchStartRequest {
    fn into_contract(self) -> Result<ResourceStage3KnowledgeBatchStartRequest, String> {
        let request = ResourceStage3KnowledgeBatchStartRequest {
            selections: self.selections.into_iter().map(Into::into).collect(),
            reindex: self.reindex,
        };
        request
            .validate()
            .map_err(|_| "resource.stage3.knowledge_request_invalid".to_owned())?;
        Ok(request)
    }
}

#[derive(Serialize)]
struct EndpointFile {
    schema_version: u32,
    port: u16,
    token: String,
    pid: u32,
    started_at_unix_ms: u64,
}

#[derive(Deserialize)]
struct StartIndexBody {
    request: ResourceManagerIndexRequest,
}

#[derive(Deserialize)]
struct CancelIndexBody {
    batch_id: String,
}

#[derive(Deserialize)]
struct ForceIndexBody {
    #[serde(rename = "selections")]
    _selections: Vec<ResourceManagerForceUpdateSelection>,
    #[serde(rename = "execution_mode")]
    _execution_mode: String,
    #[serde(rename = "prompt")]
    _prompt: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkbenchTaskQuery {
    execution_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonalLinkDiagnosticsQuery {
    link_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CognitionChainRequest {
    request_id: String,
    #[serde(default)]
    target: crate::cognition_chain_diagnostics::CognitionChainCaptureTarget,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentXingshiFormalRunOnceRequest {
    request_id: String,
    task_kind: yichen_xingshi_runtime::FormalTaskKind,
    period_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentXingshiFormalRunQuery {
    run_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentXingshiBusinessMutationReceiptQuery {
    mutation_id: String,
}

const fn include_typed_terminal_by_default() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentXingshiFormalFailureDiagnosticQuery {
    run_id: String,
    #[serde(
        default = "include_typed_terminal_by_default",
        deserialize_with = "deserialize_query_bool"
    )]
    include_typed_terminal: bool,
}

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct AgentXingshiFormalFailureDiagnosticResult {
    schema_version: u8,
    read_only: bool,
    formal_run_id: String,
    queue_job_id: String,
    run_revision: u64,
    queue_revision: Option<u64>,
    queue_unavailable_reason: Option<&'static str>,
    run_status: yichen_xingshi_runtime::FormalRunStatus,
    queue_state: Option<yichen_contracts::JobState>,
    step_id: Option<String>,
    operation: Option<String>,
    formal_attempt: Option<u32>,
    max_attempts: Option<u32>,
    step_unavailable_reason: Option<&'static str>,
    run_error_code: Option<String>,
    run_error_unavailable_reason: Option<&'static str>,
    queue_error: Option<Value>,
    queue_error_unavailable_reason: Option<&'static str>,
    step_error: Option<Value>,
    step_error_unavailable_reason: Option<&'static str>,
    beichen_status: Option<String>,
    outer_error_code: Option<String>,
    typed_terminal: Option<crate::xingshi_formal::XingshiFormalTypedTerminalDiagnostic>,
    legacy_terminal_error_code: Option<String>,
    detail_source: Option<String>,
    diagnostic_snapshot_relation: &'static str,
    typed_terminal_read_state: &'static str,
    typed_terminal_read_stage: &'static str,
    typed_terminal_unavailable_reason: Option<&'static str>,
    typed_terminal_read_error_code: Option<String>,
    cognition_chain: Option<Value>,
    cognition_chain_unavailable_reason: &'static str,
}

const AGENT_XINGSHI_EVALUATION_DATASETS: [&str; 12] = [
    "formal_memory",
    "formal_memory_dialogue",
    "event_records",
    "cognition_records",
    "temporary_knowledge",
    "relationship_records",
    "relationship_person_edges",
    "social_organizations",
    "social_organization_memberships",
    "weekly_journals",
    "monthly_journals",
    "yearly_journals",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentXingshiFormalBusinessQueryRequest {
    dataset: String,
    query_text: Option<String>,
    limit: u32,
    offset: u64,
    max_output_bytes: u32,
}

fn valid_agent_xingshi_formal_business_query(
    request: &AgentXingshiFormalBusinessQueryRequest,
) -> bool {
    AGENT_XINGSHI_EVALUATION_DATASETS.contains(&request.dataset.as_str())
        && (1..=20).contains(&request.limit)
        && request.offset <= 9_007_199_254_740_991
        && request.offset % u64::from(request.limit) == 0
        && (1_024..=40_960).contains(&request.max_output_bytes)
        && request
            .query_text
            .as_ref()
            .is_none_or(|value| value.len() <= 4_096)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationDiagnosticsQuery {
    request_id: String,
    flow: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentBeichenConversationSendRequest {
    request_id: String,
    session_id: String,
    text: String,
}

impl AgentBeichenConversationSendRequest {
    fn into_native_request(self) -> BeichenConversationSendRequest {
        BeichenConversationSendRequest {
            request_id: self.request_id,
            session_id: self.session_id,
            text: self.text,
            attachments: Vec::new(),
            context_text: String::new(),
            context_attachments: Vec::new(),
            speech_input: false,
            speech_output: false,
            speech_voice_id: None,
            interaction_response: None,
            activity_context: ActivityContextEnvelope {
                projection: ActivityContextProjection {
                    schema_version: ACTIVITY_CONTEXT_SCHEMA_VERSION,
                    surface: ActivitySurfaceRef {
                        kind: ActivitySurfaceKind::Desktop,
                        surface_id: "desktop:agent-bridge".to_owned(),
                        title: "Agent bridge".to_owned(),
                    },
                    workspace: None,
                    component: None,
                    selection: None,
                    available_capabilities: Vec::new(),
                    fields: Vec::new(),
                },
                authorized_objects: Vec::new(),
            },
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentBeichenConversationTerminalPullRequest {
    request_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentBeichenConversationTerminalAckRequest {
    delivery_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentDesktopExitConfirmRequest {
    confirmation: AgentDesktopConfirmationBinding,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentDesktopConfirmationBinding {
    plan_id: String,
    plan_version: u16,
    target_type: String,
    target_id: String,
    expected_revision: Option<u64>,
}

impl From<AgentDesktopConfirmationBinding> for ConfirmationBinding {
    fn from(value: AgentDesktopConfirmationBinding) -> Self {
        Self {
            plan_id: value.plan_id,
            plan_version: value.plan_version,
            target_type: value.target_type,
            target_id: value.target_id,
            expected_revision: value.expected_revision,
        }
    }
}

#[path = "agent_bridge_conversation_diagnostics_b3.rs"]
mod conversation_diagnostics_b3;

#[path = "agent_bridge_conversation_trace.rs"]
mod conversation_trace;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConversationDiagnosticsProjection {
    schema_version: u8,
    lookup_status: String,
    flow: String,
    run_id: Option<String>,
    run_status: Option<String>,
    source: ConversationDiagnosticsSourceProjection,
    trace: ConversationDiagnosticsTraceProjection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failure: Option<ConversationDiagnosticsFailureProjection>,
    tools: Vec<ConversationDiagnosticsToolProjection>,
    browser_lifecycle: Vec<ConversationBrowserLifecycleProjection>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "conversation_diagnostics_b3::present_journals"
    )]
    journal_mutations: Option<Vec<conversation_diagnostics_b3::ConversationJournalMutationProjection>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    budget: Option<conversation_diagnostics_b3::ConversationBudgetProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    progress: Option<conversation_diagnostics_b3::ConversationProgressProjection>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConversationDiagnosticsSourceProjection {
    adapter_status: String,
    instance_status: String,
    stored_worker_generation: Option<u64>,
    current_worker_generation: Option<u64>,
    generation_match: Option<bool>,
    generation_policy: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConversationDiagnosticsTraceProjection {
    read_status: String,
    record_limit: u16,
    records_read: u16,
    truncated: Option<bool>,
    tool_records_returned: u16,
    tool_records_truncated: Option<bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConversationDiagnosticsFailureProjection {
    failure_code: Option<String>,
    stage: Option<ConversationDiagnosticsFailureStage>,
    exception_type: Option<String>,
    diagnostic_code: Option<String>,
    component: Option<String>,
    structured_stage: Option<String>,
    diagnostic_stack_fingerprint: Option<String>,
    origin: Option<ConversationDiagnosticsFailureOrigin>,
    origin_gap: Option<ConversationDiagnosticsOriginGap>,
    failure_record_count: u16,
    truncated: bool,
    incomplete: bool,
    root_cause_gap: Option<ConversationDiagnosticsRootCauseGap>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConversationDiagnosticsFailureOrigin {
    module_basename: String,
    function: String,
    line: u32,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
enum ConversationDiagnosticsFailureStage {
    #[serde(rename = "run.processor_failed")]
    RunProcessorFailed,
    #[serde(rename = "agent.runner_failed")]
    AgentRunnerFailed,
    #[serde(rename = "agent.protocol_invalid")]
    AgentProtocolInvalid,
    #[serde(rename = "agent.workbench_send_outcome_unknown")]
    AgentWorkbenchSendOutcomeUnknown,
    #[serde(rename = "run.timed_out")]
    RunTimedOut,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[expect(
    clippy::enum_variant_names,
    reason = "The serde snake_case variant names are part of the diagnostics wire contract."
)]
enum ConversationDiagnosticsRootCauseGap {
    FailureCodeUnavailable,
    FailureStageUnavailable,
    StructuredRootCauseUnavailable,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ConversationDiagnosticsOriginGap {
    FirstPartyOriginUnavailable,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConversationDiagnosticsToolProjection {
    attempt_ordinal: u16,
    tool_name: Option<String>,
    tool_id: Option<String>,
    request_record_count: u16,
    result_record_count: u16,
    replayed: bool,
    result_status: Option<String>,
    error_code: Option<String>,
    safe_field_paths: Vec<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum DiagnosticJsonType {
    Missing,
    Null,
    Object,
    Array,
    String,
    Integer,
    Number,
    Boolean,
    NotApplicable,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ConversationBrowserOperation {
    Acquire,
    Release,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConversationBrowserLifecycleProjection {
    attempt_ordinal: u16,
    operation: ConversationBrowserOperation,
    request_lease_type: DiagnosticJsonType,
    request_generation_type: DiagnosticJsonType,
    returned_generation_type: DiagnosticJsonType,
    same_observed_acquire: Option<bool>,
    service_disposition: Option<yichen_contracts::BrowserServiceDisposition>,
    cleanup_disposition: Option<yichen_contracts::BrowserServiceCleanupDisposition>,
    cleanup_matches_request: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkbenchTaskCancelBody {
    execution_ref: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkbenchTimingCaptureBody {
    action: String,
    window_ms: u32,
    #[serde(default)]
    profile_mode: WorkbenchProfileMode,
    #[serde(default)]
    execution_ref: Option<String>,
}

impl WorkbenchTimingCaptureBody {
    fn valid(&self) -> bool {
        let maximum = match self.profile_mode {
            WorkbenchProfileMode::Timing => 1_800_000,
            WorkbenchProfileMode::FirstPartyStacks => 900_000,
        };
        (1..=maximum).contains(&self.window_ms)
            && match (self.action.as_str(), self.execution_ref.as_deref()) {
                ("arm-next-task", None) => true,
                ("arm-task", Some(reference)) => valid_workbench_task_ref(reference),
                _ => false,
            }
    }
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum WorkbenchProfileMode {
    #[default]
    Timing,
    FirstPartyStacks,
}

impl WorkbenchProfileMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Timing => "timing",
            Self::FirstPartyStacks => "first-party-stacks",
        }
    }
}

#[derive(Clone, Copy)]
enum WorkbenchTaskDiagnosticKind {
    Timing,
    WorkerFailures,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkbenchRequestFailuresQuery {
    #[serde(default, deserialize_with = "deserialize_optional_number")]
    limit: Option<u16>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkbenchTaskListQuery {
    #[serde(default, deserialize_with = "deserialize_optional_number")]
    limit: Option<u16>,
    cursor: Option<String>,
}

#[derive(Default, Deserialize)]
struct DiagnosticsQuery {
    #[serde(default, deserialize_with = "deserialize_optional_number")]
    limit: Option<u16>,
    #[serde(default, deserialize_with = "deserialize_optional_number")]
    cursor: Option<u64>,
    code: Option<String>,
    severity: Option<String>,
}

#[derive(Default, Deserialize)]
struct ComponentInstancesQuery {
    instance_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct ComponentInstancesProjection {
    schema_version: u16,
    instances: Vec<ComponentInstanceProjection>,
}

#[derive(Debug, Serialize)]
struct ComponentInstanceProjection {
    instance_id: String,
    component_id: String,
    observed_state: ComponentInstanceState,
    desired_state: ComponentInstanceState,
    lifecycle: Option<InstanceLifecycle>,
    instance_revision: u64,
    runtime_revision: Option<u64>,
    status_projection_available: bool,
    status_revision: Option<u64>,
    playback_state: Option<String>,
    error_code: Option<String>,
    queue_count: Option<i64>,
    danmaku: Option<VideoDanmakuProjection>,
    workbench_delivery: Option<InspirationDeliveryProjection>,
    pending_command_count: usize,
    delivered_command_count: usize,
}

#[derive(Debug, Serialize)]
struct VideoDanmakuProjection {
    enabled: Option<bool>,
    fetch_state: Option<String>,
    cue_count: Option<i64>,
    error_code: Option<String>,
    density_percent: Option<i64>,
    direction: Option<String>,
    region_percent: Option<i64>,
    opacity_percent: Option<i64>,
}

#[derive(Debug, Serialize)]
struct InspirationDeliveryProjection {
    execution_ref: Option<String>,
    terminal_first_observed_at: Option<String>,
    poll_count: Option<i64>,
    pull_started_at: Option<String>,
    pull_completed_at: Option<String>,
    pull_retry_count: Option<i64>,
    validation_outcome: Option<String>,
    result_state_committed: Option<bool>,
    result_state_committed_at: Option<String>,
    result_state_emitted: Option<bool>,
    result_state_emitted_at: Option<String>,
    ack_started_at: Option<String>,
    ack_completed_at: Option<String>,
    ack_retry_count: Option<i64>,
    ack_committed: Option<bool>,
}

struct HttpRequest {
    method: String,
    path: String,
    query: String,
    authorization: Option<String>,
    body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageCaptureRequest {
    #[serde(default)]
    owner_person_id: Option<String>,
    workspace_id: String,
    trace_id: String,
}

fn validate_vision_control_target(target_kind: &str, target_id: &str) -> Result<(), &'static str> {
    let prefix_valid = match target_kind {
        "display" => target_id.starts_with("display:"),
        "window" => target_id.starts_with("window:"),
        _ => false,
    };
    if !prefix_valid
        || target_id.is_empty()
        || target_id.len() > VISION_CONTROL_TARGET_ID_MAX_BYTES
        || target_id.contains('\0')
    {
        return Err("vision_control.target_invalid");
    }
    Ok(())
}

pub(crate) fn vision_runtime_generation(
    beichen: &DesktopBeichenState,
    person_id: &str,
) -> Result<u64, &'static str> {
    let runtime = beichen.runtime_status_for_person(person_id)?;
    if runtime.phase != "normal_ready" {
        return Err("vision_control.runtime_unavailable");
    }
    runtime
        .worker_generation
        .ok_or("vision_control.generation_unavailable")
}

impl VisionSession {
    pub(crate) fn matches_capture_request(
        &self,
        resolution: &str,
        target_kind: &str,
        target_id: Option<&str>,
    ) -> bool {
        matches!(resolution, "720p" | "1080p" | "2k" | "4k")
            && self.target_kind == target_kind
            && target_id == Some(self.target_id.as_str())
    }

    fn input_unavailable_reason(&self) -> &'static str {
        if self.target_kind != "window" {
            "vision_control.input_window_required"
        } else if !cfg!(windows) {
            "vision_control.input_platform_unsupported"
        } else if !crate::beichen_computer_use::NATIVE_DRIVER_QUALIFIED {
            "vision_control.input_native_qualification_required"
        } else {
            "computer_use.native_conversation_required"
        }
    }

    fn input_grant_supported(&self) -> bool {
        #[cfg(windows)]
        {
            self.mode_name == "vision_only" && self.target_kind == "window"
                && self.control_target.as_ref().is_some_and(|target| target.still_bound(&self.target_id))
        }
        #[cfg(not(windows))]
        false
    }

    fn matches_session(&self, expected: &Self) -> bool {
        self.session_id == expected.session_id
            && self.person_id == expected.person_id
            && self.workspace_id == expected.workspace_id
            && self.identity_epoch == expected.identity_epoch
            && self.native_principal_id == expected.native_principal_id
            && self.generation == expected.generation
            && self.target_kind == expected.target_kind
            && self.target_id == expected.target_id
    }

    pub(crate) fn matches_scope(&self, scope: &AuthenticatedInterconnectScope) -> bool {
        scope.epoch == self.identity_epoch
            && scope.native.owner_person_id == self.person_id
            && scope.native.personal_workspace_id == self.workspace_id
            && scope.native.native_principal_id == self.native_principal_id
    }

    fn matches_input_target(&self, observation_id: &str, target_kind: &str, target_id: &str) -> bool {
        self.session_id == observation_id
            && self.target_kind == target_kind
            && self.target_id == target_id
    }
}

pub(crate) fn valid_vision_frame_ref(value: &str) -> bool {
    value.strip_prefix("frame:").is_some_and(|suffix| {
        suffix.len() == 32
            && suffix.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

impl DesktopVisionControlState {
    pub(crate) fn validate_capture(
        session: &VisionSession,
        stdout: &[u8],
        png: &[u8],
    ) -> Result<VisionCaptureSnapshot, &'static str> {
        validate_selected_vision_capture(&session.target_kind, &session.target_id, stdout, png)
    }
}

fn validate_selected_vision_capture(
    target_kind: &str,
    target_id: &str,
    stdout: &[u8],
    png: &[u8],
) -> Result<VisionCaptureSnapshot, &'static str> {
        let snapshot: VisionCaptureSnapshot = serde_json::from_slice(stdout)
            .map_err(|_| "vision_control.capture_response_invalid")?;
        let frame_bounds = match &snapshot.target.frame_geometry {
            VisionFrameGeometry::Bounds => &snapshot.target.bounds,
            VisionFrameGeometry::Client { bounds }
                if snapshot.target.kind == "window" && snapshot.target.bounds.contains(bounds) =>
            {
                bounds
            }
            _ => return Err("vision_control.capture_response_invalid"),
        };
        if !snapshot.ok
            || snapshot.target.kind != target_kind
            || snapshot.target.target_id != target_id
            || snapshot.target.native_handle == 0
            || snapshot.target.bounds.width == 0
            || snapshot.target.bounds.height == 0
            || snapshot.target.bounds.width > 1_000_000
            || snapshot.target.bounds.height > 1_000_000
            || (target_kind == "window"
                && snapshot.target.process_id.is_none_or(|id| id == 0))
            || snapshot.frame_width == 0
            || snapshot.frame_height == 0
            || snapshot.frame_width > 16384
            || snapshot.frame_height > 16384
            || snapshot.frame_width > frame_bounds.width
            || snapshot.frame_height > frame_bounds.height
            || png.len() < 32
            || &png[..8] != b"\x89PNG\r\n\x1a\n"
            || &png[12..16] != b"IHDR"
            || u32::from_be_bytes(
                png[16..20]
                    .try_into()
                    .map_err(|_| "vision_control.capture_response_invalid")?,
            ) != snapshot.frame_width
            || u32::from_be_bytes(
                png[20..24]
                    .try_into()
                    .map_err(|_| "vision_control.capture_response_invalid")?,
            ) != snapshot.frame_height
        {
            return Err("vision_control.capture_response_invalid");
        }
        Ok(snapshot)
}

fn vision_observation_status(state: &DesktopVisionControlState, session: Option<&VisionSession>) -> VisionSessionResult {
    let input_grant_supported = session.is_some_and(VisionSession::input_grant_supported);
    let input_supported = input_grant_supported && crate::beichen_computer_use::NATIVE_DRIVER_QUALIFIED;
    let input_authorized = input_grant_supported
        && session.and_then(|session| session.input_grant).is_some_and(|grant| {
            let now = Instant::now();
            grant.unexpired_at(now) && grant.authority_fresh_at(now)
        });
    let (input_active, input_stop_reason) = session.map(|value| state.computer_use.observation_status(&value.session_id))
        .unwrap_or((false, None));
    VisionSessionResult {
        enabled: session.is_some(),
        mode_name: session.map(|value| value.mode_name.clone()),
        resolution: session.map(|value| value.resolution.clone()),
        target_kind: session.map(|value| value.target_kind.clone()),
        target_id: session.map(|value| value.target_id.clone()),
        observation_id: session.map(|value| value.session_id.clone()),
        input_grant_supported,
        input_supported,
        input_authorized,
        input_active: input_authorized && input_active,
        input_unavailable_reason: session.filter(|_| !input_supported).map(VisionSession::input_unavailable_reason),
        input_stop_reason,
    }
}

fn reconcile_vision_input_grant(
    identity: &DesktopIdentityState,
    beichen: &DesktopBeichenState,
    state: &DesktopVisionControlState,
    scope: &AuthenticatedInterconnectScope,
    session: VisionSession,
) -> Result<VisionSession, &'static str> {
    let change_known_grant = |expected: &VisionSession, next| {
        match state.change_input_grant(expected, next, true) {
            Err("computer_use.authorization_stale") => state.latest_matching_session(expected),
            result => result,
        }
    };
    let Some(grant) = session.input_grant else { return Ok(session); };
    let now = Instant::now();
    if !grant.unexpired_at(now) || !session.input_grant_supported() {
        return change_known_grant(&session, None);
    }
    if grant.authority_fresh_at(now) {
        return Ok(session);
    }
    // Validate the live identity/window on every read, but debounce the formal
    // governance read on active grants. Without a fresh stamp, status cannot
    // claim authorization; entering or dispatching may not use this cache.
    let _probe = match state.input_authority_probe.try_lock() {
        Ok(probe) => probe,
        Err(TryLockError::WouldBlock) => return state.latest_matching_session(&session),
        Err(TryLockError::Poisoned(_)) => return change_known_grant(&session, None),
    };
    let current = state.latest_matching_session(&session)?;
    if current.input_revision != session.input_revision {
        return Ok(current);
    }
    let revision = beichen.computer_use_native_core_authority(scope);
    let checked_at = Instant::now();
    let still_authorized = revision == Ok(grant.governance_revision)
        && grant.unexpired_at(checked_at)
        && current.input_grant_supported()
        && identity.check_interconnect_scope(scope).is_ok()
        && vision_runtime_generation(beichen, &current.person_id) == Ok(current.generation);
    change_known_grant(&current, still_authorized.then_some(VisionInputGrant { checked_at, ..grant }))
}

fn require_main_vision_window(window: &tauri::Webview) -> Result<(), &'static str> {
    if !is_main_renderer(window) {
        return Err("vision_control.native_panel_required");
    }
    Ok(())
}

fn bound_vision_input_session(
    identity: &DesktopIdentityState,
    state: &DesktopVisionControlState,
    observation_id: &str,
    target_kind: &str,
    target_id: &str,
) -> Result<(AuthenticatedInterconnectScope, VisionSession), &'static str> {
    validate_vision_control_target(target_kind, target_id)?;
    let scope = identity.authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let session = state.authorized_session(
        &scope.native.owner_person_id, &scope.native.personal_workspace_id,
    )?;
    if !session.matches_scope(&scope) || !session.matches_input_target(observation_id, target_kind, target_id) {
        return Err("vision_control.session_ended");
    }
    Ok((scope, session))
}

fn validate_live_vision_control_target(target_kind: &str, target_id: &str) -> Result<(), &'static str> {
    use yichen_webview_native::{VisionCaptureTargetError, validate_vision_capture_target};

    validate_vision_capture_target(target_kind, target_id).map_err(|error| match error {
        VisionCaptureTargetError::PlatformUnsupported => "vision_control.input_platform_unsupported",
        VisionCaptureTargetError::Unavailable => "vision_control.capture_target_unavailable",
        VisionCaptureTargetError::ProbeFailed => "vision_control.target_validation_failed",
    })
}

#[tauri::command]
pub fn beichen_vision_session_apply(
    window: tauri::Webview,
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    vision_control: State<'_, DesktopVisionControlState>,
    request: CommandEnvelope<VisionSessionApplyPayload>,
) -> Result<CommandResponseEnvelope<VisionSessionResult>, &'static str> {
    require_main_vision_window(&window)?;
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != VISION_SESSION_APPLY_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    validate_vision_control_target(&request.payload.target_kind, &request.payload.target_id)?;
    if request.payload.mode_name == "full_control" {
        return Err("vision_control.legacy_full_control_retired");
    }
    if request.payload.mode_name != "vision_only" || !matches!(
        request.payload.resolution.as_str(),
        "720p" | "1080p" | "2k" | "4k"
    ) {
        return Err("vision_control.session_request_invalid");
    }
    let scope = identity.authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let person_id = &scope.native.owner_person_id;
    let _profile = beichen.try_normal_profile_read(person_id)?;
    let generation = vision_runtime_generation(&beichen, person_id)?;
    let response_trace = request
        .trace
        .child(crate::ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let target_kind = request.payload.target_kind;
    let target_id = request.payload.target_id;
    let mode_name = request.payload.mode_name;
    let resolution = request.payload.resolution;
    let revision = vision_control.begin_apply()?;
    let applied = (|| {
        validate_live_vision_control_target(&target_kind, &target_id)?;
        identity.check_interconnect_scope(&scope)?;
        if vision_runtime_generation(&beichen, person_id)? != generation {
            return Err("vision_control.session_ended");
        }
        let session = VisionSession {
            person_id: person_id.clone(),
            workspace_id: scope.native.personal_workspace_id.clone(),
            #[cfg(windows)]
            control_target: (target_kind == "window").then(|| {
                yichen_webview_native::computer_use::VisibleWindowTarget::bind(&target_id).ok()
            }).flatten(),
            target_kind,
            target_id,
            mode_name,
            resolution,
            session_id: crate::ipc::random_hex(16)?,
            generation,
            identity_epoch: scope.epoch.clone(),
            native_principal_id: scope.native.native_principal_id.clone(),
            input_revision: 0,
            input_grant: None,
            staged_captures: VecDeque::new(),
        };
        let status = vision_observation_status(&vision_control, Some(&session));
        vision_control.commit_apply(revision, session)?;
        Ok(status)
    })();
    if applied.is_err() {
        vision_control.abort_apply(revision);
    }
    let status = applied?;
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        status,
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub fn beichen_vision_session_status(
    window: tauri::Webview,
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    vision_control: State<'_, DesktopVisionControlState>,
    request: CommandEnvelope<VisionSessionStatusPayload>,
) -> Result<CommandResponseEnvelope<VisionSessionResult>, &'static str> {
    require_main_vision_window(&window)?;
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != VISION_SESSION_STATUS_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let scope = identity.authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let response_trace = request
        .trace
        .child(crate::ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let person_id = &scope.native.owner_person_id;
    let session = vision_control.session_for(person_id, &scope.native.personal_workspace_id)?;
    let session = if let Some(session) = session {
        if session.matches_scope(&scope)
            && vision_runtime_generation(&beichen, person_id) == Ok(session.generation)
        {
            Some(reconcile_vision_input_grant(&identity, &beichen, &vision_control, &scope, session)?)
        } else {
            vision_control.stop_session(&session)?;
            None
        }
    } else {
        None
    };
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        vision_observation_status(&vision_control, session.as_ref()),
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub fn beichen_vision_session_stop(
    window: tauri::Webview,
    identity: State<'_, DesktopIdentityState>,
    vision_control: State<'_, DesktopVisionControlState>,
    request: CommandEnvelope<VisionSessionStopPayload>,
) -> Result<CommandResponseEnvelope<VisionSessionResult>, &'static str> {
    require_main_vision_window(&window)?;
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != VISION_SESSION_STOP_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let (person_id, workspace_id) = identity
        .authenticated_component_context()?
        .ok_or("identity.authentication_required")?;
    let response_trace = request
        .trace
        .child(crate::ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let stopped = vision_control.stop_for(
        &person_id, &workspace_id, request.payload.observation_id.as_deref(),
    )?;
    let remaining = if stopped || request.payload.observation_id.is_none() {
        None
    } else {
        vision_control.session_for(&person_id, &workspace_id)?
    };
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        vision_observation_status(&vision_control, remaining.as_ref()),
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub fn beichen_vision_session_set_input_authorized(
    window: tauri::Webview,
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    vision_control: State<'_, DesktopVisionControlState>,
    request: CommandEnvelope<VisionInputAuthorizationPayload>,
) -> Result<CommandResponseEnvelope<VisionSessionResult>, &'static str> {
    require_main_vision_window(&window)?;
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != VISION_SESSION_SET_INPUT_AUTHORIZED_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let (scope, session) = bound_vision_input_session(
        &identity, &vision_control, &request.payload.observation_id,
        &request.payload.target_kind, &request.payload.target_id,
    )?;
    let trace = request.trace.child(crate::ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let session = if request.payload.enabled {
        if !session.input_grant_supported() {
            return Err("computer_use.external_window_required");
        }
        let governance_revision = match beichen.computer_use_native_core_authority(&scope) {
            Ok(revision) => revision,
            Err(error) => {
                let _ = vision_control.change_input_grant(&session, None, true);
                return Err(error);
            }
        };
        identity.check_interconnect_scope(&scope)?;
        if !session.input_grant_supported()
            || vision_runtime_generation(&beichen, &session.person_id)? != session.generation
        {
            return Err("vision_control.session_ended");
        }
        let checked_at = Instant::now();
        let granted_at = session.input_grant.filter(|grant| {
            grant.governance_revision == governance_revision && grant.unexpired_at(checked_at)
        }).map_or(checked_at, |grant| grant.granted_at);
        vision_control.change_input_grant(&session, Some(VisionInputGrant {
            governance_revision, granted_at, checked_at,
        }), true)?
    } else {
        // Revocation wins against pending approvals, and does not depend on
        // governance, foreground, or the lock used by an in-flight operation.
        vision_control.change_input_grant(&session, None, false)?
    };
    CommandResponseEnvelope::succeeded(trace, request.command_id, vision_observation_status(&vision_control, Some(&session)))
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub fn beichen_vision_session_exit_input(
    window: tauri::Webview,
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    vision_control: State<'_, DesktopVisionControlState>,
    request: CommandEnvelope<VisionInputTargetPayload>,
) -> Result<CommandResponseEnvelope<VisionSessionResult>, &'static str> {
    require_main_vision_window(&window)?;
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != VISION_SESSION_EXIT_INPUT_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let (scope, session) = bound_vision_input_session(
        &identity, &vision_control, &request.payload.observation_id,
        &request.payload.target_kind, &request.payload.target_id,
    )?;
    vision_control.computer_use.stop_observation(&session.session_id);
    let session = reconcile_vision_input_grant(&identity, &beichen, &vision_control, &scope, session)?;
    let trace = request.trace.child(crate::ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, vision_observation_status(&vision_control, Some(&session)))
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn visible_page_capture_renderer<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<(Webview<R>, Url), &'static str> {
    const UNAVAILABLE: &str = "page_capture.view_unavailable";
    let renderer = app
        .get_webview("main")
        .filter(is_main_renderer)
        .ok_or(UNAVAILABLE)?;
    let window = renderer.window();
    if !window.is_visible().map_err(|_| UNAVAILABLE)?
        || window.is_minimized().map_err(|_| UNAVAILABLE)?
    {
        return Err("page_capture.view_not_visible");
    }
    let current_url = renderer.url().map_err(|_| UNAVAILABLE)?;
    if !matches!(current_url.scheme(), "tauri" | "http" | "https") {
        return Err("page_capture.protected_view");
    }
    Ok((renderer, current_url))
}

async fn handle_page_capture(
    app: &AppHandle,
    request: PageCaptureRequest,
) -> Result<Value, String> {
    if request.workspace_id.is_empty()
        || request.workspace_id.len() > 256
        || request.trace_id.is_empty()
        || request.trace_id.len() > 256
    {
        return Err("page_capture.request_invalid".to_owned());
    }
    let identity = app.state::<DesktopIdentityState>();
    let (person_id, workspace_id) = identity
        .authenticated_component_context()
        .map_err(|_| "page_capture.identity_unavailable".to_owned())?
        .ok_or_else(|| "page_capture.authentication_required".to_owned())?;
    if workspace_id != request.workspace_id
        || request
            .owner_person_id
            .as_ref()
            .is_some_and(|owner| owner != &person_id)
    {
        return Err("page_capture.scope_mismatch".to_owned());
    }
    let beichen = app.state::<DesktopBeichenState>();
    let runtime = beichen
        .runtime_status_for_person(&person_id)
        .map_err(|error| error.to_owned())?;
    let generation = runtime
        .worker_generation
        .ok_or_else(|| "page_capture.generation_unavailable".to_owned())?;
    if runtime.phase != "normal_ready" {
        return Err("page_capture.runtime_unavailable".to_owned());
    }
    let (renderer, current_url) = visible_page_capture_renderer(app).map_err(str::to_owned)?;
    let view_digest = format!("{:x}", Sha256::digest(current_url.as_str().as_bytes()));
    let captured_view_id = format!("main-{}", &view_digest[..16]);
    let nonce = generate_token()?;
    let nonce = &nonce[..32];
    let capture_state = app.state::<DesktopPageCaptureState>();
    let pending_path = capture_state
        .pending_path(&person_id, generation, nonce)
        .map_err(str::to_owned)?;

    #[cfg(windows)]
    {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let sender = Arc::new(Mutex::new(Some(sender)));
        let start_path = pending_path.clone();
        renderer
            .with_webview(move |platform_webview| {
                let completion_sender = Arc::clone(&sender);
                let started = yichen_webview_native::capture_preview_png(
                    &platform_webview.controller(),
                    start_path,
                    move |succeeded| {
                        if let Ok(mut sender) = completion_sender.lock() {
                            if let Some(sender) = sender.take() {
                                let _ = sender.send(succeeded);
                            }
                        }
                    },
                );
                if started.is_err() {
                    if let Ok(mut sender) = sender.lock() {
                        if let Some(sender) = sender.take() {
                            let _ = sender.send(false);
                        }
                    }
                }
            })
            .map_err(|_| "page_capture.capture_failed".to_owned())?;
        let succeeded = tokio::time::timeout(Duration::from_secs(10), receiver)
            .await
            .map_err(|_| "page_capture.capture_timeout".to_owned())?
            .map_err(|_| "page_capture.capture_failed".to_owned())?;
        if !succeeded {
            let _ = std::fs::remove_file(&pending_path);
            return Err("page_capture.capture_failed".to_owned());
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (pending_path, renderer);
        return Err("page_capture.platform_unsupported".to_owned());
    }

    let artifact = capture_state
        .commit(
            &person_id,
            &workspace_id,
            &captured_view_id,
            generation,
            &pending_path,
            now_unix_ms(),
        )
        .map_err(str::to_owned)?;
    let path = capture_state
        .consume(
            &artifact.artifact_ref,
            &artifact.content_digest,
            &person_id,
            &workspace_id,
            generation,
            now_unix_ms(),
        )
        .map_err(str::to_owned)?;
    let attachment_id = format!("att_{}", &artifact.content_digest[..32]);
    Ok(json!({
        "artifact": artifact,
        "_response_attachments": [{
            "attachment_id": attachment_id,
            "media_type": "image",
            "filename": "yichen-current-page.png",
            "mime_type": "image/png",
            "size_bytes": artifact.size_bytes,
            "locators": [{
                "kind": "local_path",
                "value": path.to_string_lossy(),
                "temporary": true
            }],
            "metadata": {
                "yichen_page_capture": true,
                "artifact_ref": artifact.artifact_ref,
                "owner_person_id": person_id,
                "workspace_id": workspace_id,
                "captured_view_id": artifact.captured_view_id,
                "captured_at_unix_ms": artifact.captured_at_unix_ms,
                "expires_at_unix_ms": artifact.expires_at_unix_ms,
                "content_digest": artifact.content_digest,
                "generation": artifact.generation
            }
        }]
    }))
}

#[cfg(windows)]
#[derive(Clone, Copy)]
pub(crate) enum VisionCaptureSource<'a> {
    /// The native input host reserved a guard frame for this capture.
    ComputerUseFrame(&'a str),
    ComputerUseReadOnly {
        selection: &'a crate::beichen_computer_use::DesktopCaptureTargetSelection,
        target: &'a crate::beichen_computer_use::BoundComputerUseCaptureTarget,
    },
}

#[cfg(windows)]
pub(crate) struct VisionCaptureBinding<'a> {
    pub(crate) person_id: &'a str,
    pub(crate) workspace_id: &'a str,
    pub(crate) generation: u64,
    pub(crate) target_kind: &'a str,
    pub(crate) target_id: &'a str,
    pub(crate) resolution: &'a str,
    pub(crate) session_id: &'a str,
    pub(crate) source: VisionCaptureSource<'a>,
}

#[cfg(windows)]
pub(crate) fn capture_selected_vision_frame(
    app: &AppHandle,
    binding: &VisionCaptureBinding<'_>,
    check_current: impl Fn() -> Result<(), &'static str>,
) -> Result<(VisionCaptureSnapshot, Value, Vec<u8>), &'static str> {
    let VisionCaptureBinding { person_id, workspace_id, generation, target_kind,
        target_id, resolution, session_id, source } = *binding;
    const INVALID_BINDING: &str = "computer_use.capture_binding_invalid";
    if session_id.len() != 32 || !session_id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return Err(INVALID_BINDING);
    }
    let source_prefix = match source {
        VisionCaptureSource::ComputerUseFrame(frame) if target_kind == "window" && valid_vision_frame_ref(frame) => "cu",
        VisionCaptureSource::ComputerUseReadOnly { selection, target }
            if target.matches_selection(selection) && target.kind() == target_kind && target.target_id() == target_id => {
            target.check()?;
            "cu-observe"
        }
        _ => return Err(INVALID_BINDING),
    };
    if target_id.is_empty() {
        return Err("computer_use.capture_binding_invalid");
    }
    check_current()?;
    let beichen = app.state::<DesktopBeichenState>();
    let _profile = beichen.try_normal_profile_read(person_id)?;
    let capture_state = app.state::<DesktopPageCaptureState>();
    let nonce = crate::ipc::random_hex(16)?;
    let pending_path = capture_state.pending_path(person_id, generation, &nonce)?;
    let output = crate::vision_utility::run_guarded(
        &beichen,
        "quick-capture",
        [
            std::ffi::OsString::from("--output"),
            pending_path.as_os_str().to_owned(),
            std::ffi::OsString::from("--resolution"),
            std::ffi::OsString::from(resolution),
            std::ffi::OsString::from("--target-kind"),
            std::ffi::OsString::from(target_kind),
            std::ffi::OsString::from("--target-id"),
            std::ffi::OsString::from(target_id),
            std::ffi::OsString::from("--metadata-json"),
        ],
        Duration::from_secs(20),
        4_096,
        &|| check_current().is_ok(),
    )
    .map_err(|error| {
        let _ = std::fs::remove_file(&pending_path);
        match error {
            crate::vision_utility::VisionUtilityError::PlatformUnsupported => {
                "vision_control.capture_platform_unsupported"
            }
            crate::vision_utility::VisionUtilityError::RuntimeUnavailable => {
                "vision_control.module_unavailable"
            }
            crate::vision_utility::VisionUtilityError::TimedOut => {
                "vision_control.capture_timeout"
            }
            crate::vision_utility::VisionUtilityError::Cancelled => {
                check_current().err().unwrap_or("computer_use.capture_cancelled")
            }
            _ => "vision_control.capture_failed",
        }
    })?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&pending_path);
        if output.status.code() == Some(5) {
            return Err("vision_control.capture_target_unavailable");
        }
        return Err("vision_control.capture_failed");
    }
    let captured = (|| {
        check_current()?;
        let png =
            std::fs::read(&pending_path).map_err(|_| "vision_control.capture_failed")?;
        let snapshot = validate_selected_vision_capture(target_kind, target_id, &output.stdout, &png)?;
        if let VisionCaptureSource::ComputerUseReadOnly { target, .. } = source {
            target.verify_snapshot(&snapshot)?;
            target.check()?;
        }
        Ok((snapshot, png))
    })();
    let (snapshot, png) = match captured {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let _ = std::fs::remove_file(&pending_path);
            return Err(error);
        }
    };
    let captured_view_id = format!("{source_prefix}-{session_id}");
    let artifact = capture_state
        .commit(
            person_id,
            workspace_id,
            &captured_view_id,
            generation,
            &pending_path,
            now_unix_ms(),
        )?;
    check_current()?;
    let path = capture_state
        .consume(
            &artifact.artifact_ref,
            &artifact.content_digest,
            person_id,
            workspace_id,
            generation,
            now_unix_ms(),
        )?;
    check_current()?;
    let attachment_id = format!("att_{}", &artifact.content_digest[..32]);
    let mut receipt = json!({
        "artifact": artifact,
        "_response_attachments": [{
                "attachment_id": attachment_id,
                "media_type": "image",
                "filename": "yichen-selected-vision.png",
                "mime_type": "image/png",
                "size_bytes": artifact.size_bytes,
                "locators": [{
                    "kind": "local_path",
                    "value": path.to_string_lossy(),
                    "temporary": true
                }],
                "metadata": {
                    "artifact_ref": artifact.artifact_ref,
                    "owner_person_id": person_id,
                    "workspace_id": workspace_id,
                    "captured_view_id": artifact.captured_view_id,
                    "mode_name": "vision_only",
                    "resolution": resolution,
                    "frame_width": snapshot.frame_width,
                    "frame_height": snapshot.frame_height,
                    "captured_at_unix_ms": artifact.captured_at_unix_ms,
                    "expires_at_unix_ms": artifact.expires_at_unix_ms,
                    "content_digest": artifact.content_digest,
                    "generation": artifact.generation
                }
        }]
    });
    match source {
        VisionCaptureSource::ComputerUseFrame(frame_ref) => {
            receipt["frame_ref"] = json!(frame_ref);
            let attachment = &mut receipt["_response_attachments"][0];
            attachment["attachment_id"] = json!(format!("att_{}", &frame_ref["frame:".len()..]));
            let metadata = &mut attachment["metadata"];
            metadata["yichen_computer_use_capture"] = json!(true);
            metadata["frame_ref"] = json!(frame_ref);
        }
        VisionCaptureSource::ComputerUseReadOnly { selection, .. } => {
            let selector = json!(selection);
            receipt["observation_target"] = selector.clone();
            let metadata = &mut receipt["_response_attachments"][0]["metadata"];
            metadata["yichen_computer_use_read_only_capture"] = json!(true);
            metadata["observation_target"] = selector;
        }
    }
    Ok((snapshot, receipt, png))
}

pub fn start(app: AppHandle, data_root: &DataRootLayout) -> Result<(), String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|error| format!("agent bridge bind failed: {error}"))?;
    let port = listener
        .local_addr()
        .map_err(|error| format!("agent bridge address failed: {error}"))?
        .port();
    let pid = std::process::id();
    let started_at_unix_ms = now_unix_ms();
    let token = generate_token()?;

    let bridge_dir = data_root
        .directory(DataDirectory::System)
        .join("agent-bridge");
    std::fs::create_dir_all(&bridge_dir)
        .map_err(|error| format!("agent bridge directory failed: {error}"))?;
    ensure_agent_import_inbox(data_root)?;
    let endpoint_file = bridge_dir.join("endpoint.json");
    let endpoint = EndpointFile {
        schema_version: ENDPOINT_SCHEMA_VERSION,
        port,
        token: token.clone(),
        pid,
        started_at_unix_ms,
    };
    let encoded = serde_json::to_vec(&endpoint)
        .map_err(|error| format!("agent bridge endpoint encode failed: {error}"))?;
    std::fs::write(&endpoint_file, encoded)
        .map_err(|error| format!("agent bridge endpoint write failed: {error}"))?;

    let token = Arc::new(token);
    let app = Arc::new(app);
    let data_root = Arc::new(data_root.clone());
    let review_batch_plans = Arc::new(AgentResourceReviewBatchPlanCache::default());
    std::thread::Builder::new()
        .name("agent-bridge".to_owned())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else {
                    continue;
                };
                let token = Arc::clone(&token);
                let app = Arc::clone(&app);
                let data_root = Arc::clone(&data_root);
                let review_batch_plans = Arc::clone(&review_batch_plans);
                tauri::async_runtime::spawn(async move {
                    let _ =
                        handle_connection(stream, &token, &app, &data_root, &review_batch_plans)
                            .await;
                });
            }
        })
        .map_err(|error| format!("agent bridge thread failed: {error}"))?;
    Ok(())
}

async fn handle_connection(
    stream: TcpStream,
    token: &str,
    app: &AppHandle,
    data_root: &DataRootLayout,
    review_batch_plans: &AgentResourceReviewBatchPlanCache,
) -> Result<(), String> {
    let (mut stream, request) = tauri::async_runtime::spawn_blocking(move || {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| format!("agent bridge read timeout failed: {error}"))?;
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| format!("agent bridge write timeout failed: {error}"))?;
        let mut stream = stream;
        let request = read_request(&mut stream);
        Ok::<_, String>((stream, request))
    })
    .await
    .map_err(|_| "agent bridge request reader failed".to_owned())??;
    let request = match request {
        Some(request) => request,
        None => {
            write_error(
                &mut stream,
                400,
                "agent.request_invalid",
                "malformed HTTP request",
            )?;
            return Ok(());
        }
    };
    if !authorized(&request, token) {
        write_error(
            &mut stream,
            401,
            "agent.unauthorized",
            "missing or invalid bearer token",
        )?;
        return Ok(());
    }
    let path = request.path.as_str();
    let result = match (request.method.as_str(), path) {
        ("GET", "/api/agent/v1/control") => Ok(handle_control()),
        ("GET", "/api/agent/v1/status") => handle_status(data_root),
        ("GET", "/api/agent/v1/local-files/browse-diagnostics") => {
            if request.query.is_empty() && request.body.is_empty() {
                crate::local_file_commands::local_files_browse_diagnostics(app.clone())
                    .await
                    .map_err(str::to_owned)
            } else {
                Err("agent.local_files_diagnostics_request_invalid".to_owned())
            }
        }
        ("POST", "/api/agent/v1/planning/command") => {
            match parse_planning_command(&request.query, &request.body) {
                Ok(body) => crate::planning::native_command(app.clone(), body)
                    .await
                    .map_err(str::to_owned)
                    .and_then(|response| {
                        serde_json::to_value(response)
                            .map_err(|_| "agent.planning_response_invalid".to_owned())
                    }),
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/beichen/runtime-status") => {
            if request.query.is_empty() && request.body.is_empty() {
                handle_beichen_runtime_status(app).await
            } else {
                Err("agent.beichen_runtime_status_request_invalid".to_owned())
            }
        }
        ("POST", path) if matches!(path,
            "/api/agent/v1/beichen/conversation/sessions/list"
                | "/api/agent/v1/beichen/conversation/sessions/create"
                | "/api/agent/v1/beichen/conversation/sessions/rename"
                | "/api/agent/v1/beichen/conversation/sessions/close") => {
            if !request.query.is_empty() || request.body.len() > 4096 {
                Err("agent.beichen_conversation_session_request_invalid".to_owned())
            } else {
                handle_beichen_conversation_session(app, path, &request.body).await
            }
        }
        ("POST", "/api/agent/v1/beichen/conversation/send") => {
            if !request.query.is_empty() {
                Err("agent.beichen_conversation_request_invalid".to_owned())
            } else {
                match parse_body::<AgentBeichenConversationSendRequest>(&request.body) {
                    Ok(body) => handle_beichen_conversation_send(app, body).await,
                    Err(_) => Err("agent.beichen_conversation_request_invalid".to_owned()),
                }
            }
        }
        ("POST", "/api/agent/v1/beichen/conversation/terminal-pull") => {
            if !request.query.is_empty() || request.body.len() > 4096 {
                Err("agent.beichen_conversation_request_invalid".to_owned())
            } else {
                match parse_body::<AgentBeichenConversationTerminalPullRequest>(&request.body) {
                    Ok(body) => handle_beichen_conversation_terminal_pull(app, body).await,
                    Err(_) => Err("agent.beichen_conversation_request_invalid".to_owned()),
                }
            }
        }
        ("POST", "/api/agent/v1/beichen/conversation/terminal-ack") => {
            if !request.query.is_empty() || request.body.len() > 4096 {
                Err("agent.beichen_conversation_request_invalid".to_owned())
            } else {
                match parse_body::<AgentBeichenConversationTerminalAckRequest>(&request.body) {
                    Ok(body) => handle_beichen_conversation_terminal_ack(app, body).await,
                    Err(_) => Err("agent.beichen_conversation_request_invalid".to_owned()),
                }
            }
        }
        ("POST", "/api/agent/v1/desktop/exit-plan") => {
            if request.query.is_empty() && request.body.is_empty() {
                handle_desktop_exit_plan(app).await
            } else {
                Err("agent.desktop_exit_request_invalid".to_owned())
            }
        }
        ("POST", "/api/agent/v1/desktop/exit-confirm") => {
            if !request.query.is_empty() || request.body.len() > 4096 {
                Err("agent.desktop_exit_request_invalid".to_owned())
            } else {
                match parse_body::<AgentDesktopExitConfirmRequest>(&request.body) {
                    Ok(body) => handle_desktop_exit_confirm(app, body).await,
                    Err(_) => Err("agent.desktop_exit_request_invalid".to_owned()),
                }
            }
        }
        ("GET", "/api/agent/v1/diagnostics") => parse_query::<DiagnosticsQuery>(&request.query)
            .and_then(|query| handle_diagnostics(data_root, &query)),
        ("GET", "/api/agent/v1/components/instances") => {
            match parse_query::<ComponentInstancesQuery>(&request.query) {
                Ok(query) => handle_component_instances(app, query).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/workbench/tasks") => {
            match parse_query::<WorkbenchTaskListQuery>(&request.query) {
                Ok(query) => handle_workbench_task_list(app, query).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/workbench/task") => {
            match parse_query::<WorkbenchTaskQuery>(&request.query) {
                Ok(query) => handle_workbench_task_detail(app, query.execution_ref).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/workbench/task-cancel") => {
            match parse_body::<WorkbenchTaskCancelBody>(&request.body) {
                Ok(body) => handle_workbench_task_cancel(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/beichen/workbench-delivery") => {
            match parse_query::<WorkbenchTaskQuery>(&request.query) {
                Ok(query) => handle_workbench_delivery_diagnostics(app, query.execution_ref).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/workbench/thread-release") => {
            match parse_query::<WorkbenchTaskQuery>(&request.query) {
                Ok(query) => {
                    handle_workbench_thread_release_diagnostics(app, query.execution_ref).await
                }
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/interconnect/personal-link-diagnostics") => {
            match parse_query::<PersonalLinkDiagnosticsQuery>(&request.query) {
                Ok(query) => handle_personal_link_diagnostics(app, query.link_ref).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/cognition/chain-capture") => {
            if !request.query.is_empty() || request.body.len() > 4096 {
                Err("agent.cognition_chain_request_invalid".to_owned())
            } else {
                match parse_body::<CognitionChainRequest>(&request.body) {
                    Ok(body) => {
                        handle_cognition_chain_diagnostics(app, body.request_id, body.target, true)
                            .await
                    }
                    Err(error) => Err(error),
                }
            }
        }
        ("GET", "/api/agent/v1/cognition/chain") => {
            match parse_query::<CognitionChainRequest>(&request.query) {
                Ok(query) => {
                    handle_cognition_chain_diagnostics(app, query.request_id, query.target, false)
                        .await
                }
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/cognition/diagnostics") => {
            if request.query.is_empty() {
                handle_cognition_diagnostics(app).await
            } else {
                Err("agent.query_invalid".to_owned())
            }
        }
        ("POST", "/api/agent/v1/xingshi/formal/run-once") => {
            if !request.query.is_empty() || request.body.len() > 4096 {
                Err("agent.xingshi_formal_request_invalid".to_owned())
            } else {
                match parse_body::<AgentXingshiFormalRunOnceRequest>(&request.body) {
                    Ok(body) => handle_xingshi_formal_run_once(app, body).await,
                    Err(_) => Err("agent.xingshi_formal_request_invalid".to_owned()),
                }
            }
        }
        ("GET", "/api/agent/v1/xingshi/formal/run") => {
            if !request.body.is_empty() {
                Err("agent.xingshi_formal_request_invalid".to_owned())
            } else {
                match parse_query::<AgentXingshiFormalRunQuery>(&request.query) {
                    Ok(query) => handle_xingshi_formal_get(app, query).await,
                    Err(_) => Err("agent.xingshi_formal_request_invalid".to_owned()),
                }
            }
        }
        ("GET", "/api/agent/v1/xingshi/formal/failure-diagnostic") => {
            if !request.body.is_empty() {
                Err("agent.xingshi_formal_request_invalid".to_owned())
            } else {
                match parse_query::<AgentXingshiFormalFailureDiagnosticQuery>(&request.query) {
                    Ok(query) => handle_xingshi_formal_failure_diagnostic(app, query).await,
                    Err(_) => Err("agent.xingshi_formal_request_invalid".to_owned()),
                }
            }
        }
        ("GET", "/api/agent/v1/xingshi/formal/business-mutation-receipt") => {
            if !request.body.is_empty() {
                Err("agent.xingshi_formal_request_invalid".to_owned())
            } else {
                match parse_query::<AgentXingshiBusinessMutationReceiptQuery>(&request.query) {
                    Ok(query) => handle_xingshi_business_mutation_receipt(app, query).await,
                    Err(_) => Err("agent.xingshi_formal_request_invalid".to_owned()),
                }
            }
        }
        ("GET", "/api/agent/v1/xingshi/formal/notebook") => {
            if request.query.is_empty() && request.body.is_empty() {
                handle_xingshi_formal_notebook_read(app).await
            } else {
                Err("agent.xingshi_formal_request_invalid".to_owned())
            }
        }
        ("GET", "/api/agent/v1/xingshi/organizer/schedule-status") => {
            if request.query.is_empty() && request.body.is_empty() {
                handle_xingshi_organizer_schedule_status(app).await
            } else {
                Err("agent.xingshi_formal_request_invalid".to_owned())
            }
        }
        ("POST", "/api/agent/v1/xingshi/formal/audit-archive") => {
            if !request.query.is_empty() || request.body.len() > 4096 {
                Err("audit_archive.request_invalid".to_owned())
            } else {
                match parse_body::<crate::xingshi_formal::AuditArchiveCommand>(&request.body) {
                    Ok(body) => handle_audit_archive(app, body).await,
                    Err(_) => Err("audit_archive.request_invalid".to_owned()),
                }
            }
        }
        ("GET", "/api/agent/v1/xingshi/formal/m01-watermark") => {
            if request.query.is_empty() && request.body.is_empty() {
                handle_xingshi_m01_watermark(app).await
            } else {
                Err("agent.xingshi_formal_request_invalid".to_owned())
            }
        }
        ("GET", "/api/agent/v1/xingshi/formal/integrity") => {
            if !request.body.is_empty() {
                Err("agent.xingshi_formal_request_invalid".to_owned())
            } else {
                match parse_query::<AgentXingshiFormalRunQuery>(&request.query) {
                    Ok(query) => handle_xingshi_formal_integrity(app, query).await,
                    Err(_) => Err("agent.xingshi_formal_request_invalid".to_owned()),
                }
            }
        }
        ("POST", "/api/agent/v1/xingshi/formal/business-query") => {
            if !request.query.is_empty() || request.body.len() > 8192 {
                Err("agent.xingshi_formal_request_invalid".to_owned())
            } else {
                match parse_body::<AgentXingshiFormalBusinessQueryRequest>(&request.body) {
                    Ok(body) => handle_xingshi_formal_business_query(app, body).await,
                    Err(_) => Err("agent.xingshi_formal_request_invalid".to_owned()),
                }
            }
        }
        ("GET", "/api/agent/v1/capability-registry/diagnostics") => {
            if request.query.is_empty() {
                handle_capability_registry_diagnostics(app).await
            } else {
                Err("agent.capability_registry_request_invalid".to_owned())
            }
        }
        ("GET", "/api/agent/v1/beichen/conversation-diagnostics") => {
            match parse_query::<ConversationDiagnosticsQuery>(&request.query) {
                Ok(query) => handle_conversation_diagnostics(app, query).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/beichen/conversation-trace") => {
            match parse_query::<conversation_trace::Query>(&request.query) {
                Ok(query) => handle_conversation_trace(app, query).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/workbench/diagnostics") => handle_workbench_diagnostics(app).await,
        ("GET", "/api/agent/v1/workbench/process-capture") => handle_workbench_process_capture(app),
        ("POST", "/api/agent/v1/interconnect/network-timing-capture") => {
            if !request.query.is_empty() || request.body.len() > 4096 {
                Err("agent.network_timing_request_invalid".to_owned())
            } else {
                match parse_body::<crate::interconnect_network_timing::NetworkTimingArmRequest>(
                    &request.body,
                ) {
                    Ok(_) => handle_network_update_timing(app, None),
                    Err(error) => Err(error),
                }
            }
        }
        ("GET", "/api/agent/v1/interconnect/network-timing") => {
            match parse_query::<crate::interconnect_network_timing::NetworkTimingReadRequest>(
                &request.query,
            ) {
                Ok(query) => handle_network_update_timing(app, Some(query)),
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/workbench/transcript-diagnostics") => {
            match parse_query::<WorkbenchTaskQuery>(&request.query) {
                Ok(query) => {
                    handle_workbench_transcript_diagnostics(app, query.execution_ref).await
                }
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/workbench/request-failures") => {
            match parse_query::<WorkbenchRequestFailuresQuery>(&request.query) {
                Ok(query) => handle_workbench_request_failures(app, query.limit.unwrap_or(8)).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/workbench/timing-capture") => {
            match parse_body::<WorkbenchTimingCaptureBody>(&request.body) {
                Ok(body) => handle_workbench_timing_capture(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/workbench/timing") => {
            match parse_query::<WorkbenchTaskQuery>(&request.query) {
                Ok(query) => {
                    handle_workbench_task_diagnostics(
                        app,
                        query.execution_ref,
                        WorkbenchTaskDiagnosticKind::Timing,
                    )
                    .await
                }
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/resource/index/activity") => handle_index_activity(app).await,
        ("GET", "/api/agent/v1/workbench/task-failures") => {
            match parse_query::<WorkbenchTaskQuery>(&request.query) {
                Ok(query) => {
                    handle_workbench_task_diagnostics(
                        app,
                        query.execution_ref,
                        WorkbenchTaskDiagnosticKind::WorkerFailures,
                    )
                    .await
                }
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/resource/index/ready") => handle_index_ready(app).await,
        ("GET", "/api/agent/v1/resource/control-plane/detail") => {
            match parse_query::<AgentResourceControlPlaneDetailQuery>(&request.query) {
                Ok(query) => handle_resource_control_plane_detail(app, query).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/resource/review/detail") => {
            match parse_query::<ResourceManagerReviewDetailRequest>(&request.query) {
                Ok(query) => handle_resource_review_detail(app, query).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/resource/stage2/status") => {
            match parse_query::<AgentStage2StatusQuery>(&request.query) {
                Ok(query) => handle_stage2_status(app, query).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/resource/stage3/settings") => handle_stage3_settings(app).await,
        ("GET", "/api/agent/v1/resource/stage3/classifications") => {
            match parse_query::<AgentEmptyQuery>(&request.query) {
                Ok(_) => handle_stage3_classifications(app).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/resource/stage3/classification-bindings") => {
            match parse_query::<AgentEmptyQuery>(&request.query) {
                Ok(_) => handle_stage3_classification_bindings(app).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/resource/stage3/targets") => {
            match parse_query::<ResourceManagerStage3TargetsRequest>(&request.query) {
                Ok(query) => handle_stage3_targets(app, query).await,
                Err(error) => Err(error),
            }
        }
        ("GET", "/api/agent/v1/resource/stage3/ocr-capabilities") => {
            handle_stage3_ocr_capabilities(app).await
        }
        ("GET", "/api/agent/v1/resource/use") => handle_resource_use_list(app),
        ("POST", "/api/agent/v1/page/capture") => {
            match parse_body::<PageCaptureRequest>(&request.body) {
                Ok(body) => handle_page_capture(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("GET", path) if path.starts_with("/api/agent/v1/resource/use/") => {
            handle_resource_use_status(app, path.trim_start_matches("/api/agent/v1/resource/use/"))
                .await
        }
        ("GET", "/api/agent/v1/resource/external/login/status") => {
            match parse_query::<ExternalIndexV2LoginStatusRequest>(&request.query) {
                Ok(query) => handle_external_login_status(app, query).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/external/login/start") => {
            match parse_body::<ExternalIndexV2LoginStartRequest>(&request.body) {
                Ok(body) => handle_external_login_start(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/external/login/poll") => {
            match parse_body::<ExternalIndexV2LoginPollRequest>(&request.body) {
                Ok(body) => handle_external_login_poll(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/external/login/cancel") => {
            match parse_body::<ExternalIndexV2LoginCancelRequest>(&request.body) {
                Ok(body) => handle_external_login_cancel(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/file/import") => {
            match parse_body::<AgentResourceFileImportRequest>(&request.body) {
                Ok(body) => handle_resource_file_import(app, data_root, body).await,
                Err(error) => Err(error),
            }
        }
        #[cfg(feature = "temporary-auth-bypass")]
        ("POST", "/api/agent/v1/resource/test-directory/import") => {
            match parse_body::<AgentResourceTestDirectoryImportRequest>(&request.body) {
                Ok(body) => handle_resource_test_directory_import(app, data_root, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/index/start") => {
            match parse_body::<StartIndexBody>(&request.body) {
                Ok(body) => handle_index_start(app, body.request).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/index/force") => {
            match parse_body::<ForceIndexBody>(&request.body) {
                Ok(body) => handle_index_force(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/index/cancel") => {
            match parse_body::<CancelIndexBody>(&request.body) {
                Ok(body) => handle_index_cancel(app, body.batch_id).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/control-plane/list") => {
            match parse_body::<AgentResourceControlPlaneListRequest>(&request.body) {
                Ok(body) => handle_resource_control_plane_list(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/control-plane/tasks") => {
            match parse_body::<AgentResourceControlPlaneTaskListRequest>(&request.body) {
                Ok(body) => handle_resource_control_plane_task_list(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/stage1/review/load") => {
            match parse_body::<AgentStage1ReviewLoadRequest>(&request.body) {
                Ok(body) => handle_stage1_review_load(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/stage1/review/save") => {
            match parse_stage1_review_save_body(&request.body) {
                Ok(body) => handle_stage1_review_save(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/review/list") => {
            match parse_body::<AgentResourceReviewListRequest>(&request.body) {
                Ok(body) => handle_resource_review_list(app, body.into_filter()).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/review/batch/plan") => {
            match parse_body::<ResourceReviewBatchPlanRequest>(&request.body) {
                Ok(body) => handle_resource_review_batch_plan(app, review_batch_plans, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/review/batch/execute") => {
            match parse_body::<AgentResourceReviewBatchExecuteRequest>(&request.body) {
                Ok(body) => {
                    handle_resource_review_batch_execute(app, review_batch_plans, body).await
                }
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/mutation/plan") => {
            match parse_resource_mutation_plan_body(&request.body) {
                Ok(body) => handle_resource_mutation_plan(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/mutation/execute") => {
            match parse_resource_mutation_execute_body(&request.body) {
                Ok(body) => handle_resource_mutation_execute(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/review/events") => {
            match parse_body::<ResourceReviewEventListFilter>(&request.body) {
                Ok(body) => handle_resource_review_events(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/review/claim") => {
            match parse_body::<ResourceManagerReviewClaimRequest>(&request.body) {
                Ok(body) => handle_resource_review_claim(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/review/release") => {
            match parse_body::<ResourceManagerReviewReleaseRequest>(&request.body) {
                Ok(body) => handle_resource_review_release(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/review/draft-save") => {
            if request.body.len() > MAX_RESOURCE_REVIEW_DRAFT_BODY_BYTES {
                Err("agent.body_too_large".to_owned())
            } else {
                match parse_body::<ResourceManagerReviewDraftSaveRequest>(&request.body) {
                    Ok(body) => handle_resource_review_draft_save(app, body).await,
                    Err(error) => Err(error),
                }
            }
        }
        ("POST", "/api/agent/v1/resource/review/return") => {
            match parse_body::<ResourceManagerReviewCloseRequest>(&request.body) {
                Ok(body) => handle_resource_review_return(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/review/reject") => {
            match parse_body::<ResourceManagerReviewCloseRequest>(&request.body) {
                Ok(body) => handle_resource_review_reject(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/review/publish") => {
            match parse_body::<ResourceManagerReviewPublishRequest>(&request.body) {
                Ok(body) => handle_resource_review_publish(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/review/reconcile") => {
            match parse_body::<ResourceManagerReviewReconcileRequest>(&request.body) {
                Ok(body) => handle_resource_review_reconcile(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/review/quarantine") => {
            match parse_body::<ResourceReviewQuarantineRequest>(&request.body) {
                Ok(body) => handle_resource_review_quarantine(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/stage2/start") => {
            match parse_body::<AgentStage2StartRequest>(&request.body) {
                Ok(body) => handle_stage2_start(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/stage2/cancel") => {
            match parse_body::<AgentStage2CancelRequest>(&request.body) {
                Ok(body) => handle_stage2_cancel(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/stage2/pause") => {
            match parse_body::<AgentStage2RevisionControlRequest>(&request.body) {
                Ok(body) => handle_stage2_pause(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/stage2/resume") => {
            match parse_body::<AgentStage2RevisionControlRequest>(&request.body) {
                Ok(body) => handle_stage2_resume(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/stage2/retry") => {
            match parse_body::<AgentStage2RetryRequest>(&request.body) {
                Ok(body) => handle_stage2_retry(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/stage3/classification-bindings") => {
            match parse_body::<AgentStage3ClassificationBindingSetRequest>(&request.body) {
                Ok(body) => match body.into_contract() {
                    Ok(body) => handle_stage3_classification_binding_set(app, body).await,
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/stage3/knowledge-batch/start") => {
            match parse_body::<AgentStage3KnowledgeBatchStartRequest>(&request.body) {
                Ok(body) => match body.into_contract() {
                    Ok(body) => handle_stage3_knowledge_batch_start(app, body).await,
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/use/prepare") => {
            match parse_body::<ResourceUsePrepareRequest>(&request.body) {
                Ok(body) => handle_resource_use_prepare(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/use/commit") => {
            match parse_body::<ResourceUseIdRequest>(&request.body) {
                Ok(body) => handle_resource_use_commit(app, body).await,
                Err(error) => Err(error),
            }
        }
        ("POST", "/api/agent/v1/resource/use/cancel") => {
            match parse_body::<ResourceUseIdRequest>(&request.body) {
                Ok(body) => handle_resource_use_cancel(app, body).await,
                Err(error) => Err(error),
            }
        }
        _ => Err("agent.not_found".to_owned()),
    };
    tauri::async_runtime::spawn_blocking(move || match result {
        Ok(value) => write_json(&mut stream, 200, &json!({ "ok": true, "data": value })),
        Err(message) => {
            let code = stable_agent_error_code(&message);
            write_error(&mut stream, 400, code, &message)
        }
    })
    .await
    .map_err(|_| "agent bridge response writer failed".to_owned())?
}

fn stable_agent_error_code(message: &str) -> &str {
    message
        .split_whitespace()
        .next()
        .map(|value| value.trim_end_matches(':'))
        .filter(|value| {
            (value.starts_with("agent.")
                || value.starts_with("beichen.")
                || value.starts_with("desktop.")
                || value.starts_with("identity.")
                || value.starts_with("llm.workbench.")
                || value.starts_with("resource.manager_")
                || value.starts_with("resource.manager.")
                || value.starts_with("resource.control_plane.")
                || value.starts_with("resource.mutation.")
                || value.starts_with("resource.stage2.")
                || value.starts_with("resource.stage3.")
                || value.starts_with("resource.review.")
                || value.starts_with("xingshi.")
                || value.starts_with("page_capture.")
                || value.starts_with("vision_control.")
                || value.starts_with("interconnect.network_timing."))
                && value.len() <= 128
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        })
        .unwrap_or("agent.request_failed")
}

fn append_temporary_auth_bypass_control_surface(
    endpoints: &mut Vec<Value>,
    capabilities: &mut Vec<Value>,
) {
    #[cfg(feature = "temporary-auth-bypass")]
    {
        endpoints.push(json!({
            "method": "POST",
            "path": "/api/agent/v1/resource/test-directory/import",
            "summary": "Import one fully fenced directory from the private local-test inbox",
            "availability": "temporary_auth_bypass_isolated_candidate_only"
        }));
        capabilities.push(json!({
            "id": "resource.test_directory_import",
            "status": "supported",
            "endpoint": "/api/agent/v1/resource/test-directory/import",
            "source": "private_agent_inbox_fenced_manifest",
            "availability": "compile_feature_plus_capable_manifest_plus_exact_isolated_data_root"
        }));
    }
    #[cfg(not(feature = "temporary-auth-bypass"))]
    let _ = (endpoints, capabilities);
}

fn handle_control() -> Value {
    let endpoint_groups = [
        json!([
            {"method": "GET", "path": "/api/agent/v1/control", "summary": "Self-describing endpoint catalog"},
            {"method": "GET", "path": "/api/agent/v1/status", "summary": "Running app status and data root"},
            {"method": "POST", "path": "/api/agent/v1/planning/command", "summary": "Typed planning commands through the authenticated native IPC service; no caller-selected owner or workspace"},
            {"method": "GET", "path": "/api/agent/v1/beichen/runtime-status", "summary": "Current authenticated Beichen readiness through the native runtime-status command"},
            {"method": "POST", "path": "/api/agent/v1/beichen/conversation/send", "summary": "Submit plain text through the native authenticated Beichen conversation command"},
            {"method": "POST", "path": "/api/agent/v1/beichen/conversation/sessions/list", "summary": "Read the authenticated native conversation directory"},
            {"method": "POST", "path": "/api/agent/v1/beichen/conversation/sessions/create", "summary": "Create a native conversation through its existing authenticated owner"},
            {"method": "POST", "path": "/api/agent/v1/beichen/conversation/sessions/rename", "summary": "Rename a native conversation display entry without changing memory"},
            {"method": "POST", "path": "/api/agent/v1/beichen/conversation/sessions/close", "summary": "Close a native conversation entry without deleting memory or cancelling accepted work"},
            {"method": "POST", "path": "/api/agent/v1/beichen/conversation/terminal-pull", "summary": "Pull one current-owner terminal result by request ID through the native command"},
            {"method": "POST", "path": "/api/agent/v1/beichen/conversation/terminal-ack", "summary": "Acknowledge one current-owner terminal result through the native command"},
            {"method": "POST", "path": "/api/agent/v1/desktop/exit-plan", "summary": "Create a native desktop exit plan for the current authenticated identity"},
            {"method": "POST", "path": "/api/agent/v1/desktop/exit-confirm", "summary": "Confirm one native desktop exit plan using its original confirmation binding"},
            {"method": "GET", "path": "/api/agent/v1/diagnostics?limit=100&cursor=...&code=...&severity=...", "summary": "Bounded, filtered component-runtime diagnostic ledger"},
            {"method": "GET", "path": "/api/agent/v1/components/instances?instance_id=...", "summary": "Identity-bound redacted component lifecycle and command queue projection"},
            {"method": "POST", "path": "/api/agent/v1/page/capture", "summary": "Capture the authenticated visible YiChen page as a one-time managed image attachment"},
            {"method": "GET", "path": "/api/agent/v1/workbench/tasks?limit=50&cursor=...", "summary": "Identity-bound redacted V2 workbench task summaries"},
            {"method": "GET", "path": "/api/agent/v1/workbench/task?execution_ref=...", "summary": "Identity-bound redacted V2 task and delivery status"},
            {"method": "POST", "path": "/api/agent/v1/workbench/task-cancel", "summary": "Explicitly request cancellation of one current-person-owned V2 task through the standard Control port"},
            {"method": "GET", "path": "/api/agent/v1/beichen/workbench-delivery?execution_ref=...", "summary": "Identity-bound redacted Beichen workbench delivery diagnostics"},
            {"method": "GET", "path": "/api/agent/v1/workbench/thread-release?execution_ref=...", "summary": "Identity-bound live read-only final logical-thread release projection"},
            {"method": "GET", "path": "/api/agent/v1/capability-registry/diagnostics", "summary": "Identity-and-workspace-bound live visible tool catalog binding and counts"},
            {"method": "GET", "path": "/api/agent/v1/cognition/diagnostics", "summary": "Read-only current-bound cognition health and recovery metadata; never starts a runtime"},
            {"method": "POST", "path": "/api/agent/v1/cognition/chain-capture", "summary": "Explicitly arm one planned request for conversation, formal_commit or recovery_cache metadata; does not execute it"},
            {"method": "GET", "path": "/api/agent/v1/cognition/chain?request_id=...&target=...", "summary": "Read the exact request and capture target; does not arm capture, execute work or read raw content"},
            {"method": "POST", "path": "/api/agent/v1/xingshi/formal/run-once", "summary": "Start one current-owner formal run through the existing authenticated typed command"},
            {"method": "GET", "path": "/api/agent/v1/xingshi/formal/run?run_id=...", "summary": "Read one current-owner formal run through the existing authenticated typed command"},
            {"method": "GET", "path": "/api/agent/v1/xingshi/formal/failure-diagnostic?run_id=...", "summary": "Read owner-bound run, queue revision, failed step and bounded errors; external reads may add typed model diagnostics without polling or recovery"},
            {"method": "GET", "path": "/api/agent/v1/xingshi/organizer/schedule-status", "summary": "Read the current-owner durable organizer source markers through the existing typed command"},
            {"method": "POST", "path": "/api/agent/v1/xingshi/formal/audit-archive", "summary": "Current-owner audit-only candidate metadata, immutable copy, or bounded explicit fragment read; never delete permission"},
            {"method": "GET", "path": "/api/agent/v1/xingshi/formal/m01-watermark", "summary": "Read the current owner's global M01 watermark without memory content"},
            {"method": "GET", "path": "/api/agent/v1/xingshi/formal/integrity?run_id=...", "summary": "Read content-free current-owner run receipts, row counts, period head and source marker"},
            {"method": "POST", "path": "/api/agent/v1/xingshi/formal/business-query", "summary": "Read a bounded page from the current owner's authenticated formal business projection"},
            {"method": "GET", "path": "/api/agent/v1/xingshi/formal/business-mutation-receipt?mutation_id=...", "summary": "Read only the original current-owner mutation receipt metadata by exact mutation ID"},
            {"method": "GET", "path": "/api/agent/v1/xingshi/formal/notebook", "summary": "Read the current owner's six authoritative Notebook fields through the existing ready owner; never starts services"},
            {"method": "GET", "path": "/api/agent/v1/interconnect/personal-link-diagnostics?link_ref=...", "summary": "Exact current-owner personal link stage and live local binding status; no peer identity or invitation contents"},
            {"method": "GET", "path": "/api/agent/v1/beichen/conversation-diagnostics?request_id=...&flow=message|interaction", "summary": "Resolve one native conversation request to its same-owner run and bounded safe tool failures"},
            {"method": "GET", "path": "/api/agent/v1/beichen/conversation-trace?request_id=...&flow=message|interaction&category=tools|model|prompts&cursor=...", "summary": "Read original same-owner trace metadata with signed keyset continuation and per-category coverage"},
            {"method": "GET", "path": "/api/agent/v1/workbench/diagnostics", "summary": "Redacted Workbench process health plus bounded recent run failure chains"},
            {"method": "GET", "path": "/api/agent/v1/workbench/process-capture", "summary": "Nonblocking test-window process phases and failure history; no task reads or runtime admission"},
            {"method": "POST", "path": "/api/agent/v1/workbench/timing-capture", "summary": "Explicitly capture next or selected current-person task timing and host delivery; max 30 minutes, stacks max 5 minutes; busy does not replace a capture"},
            {"method": "GET", "path": "/api/agent/v1/workbench/timing?execution_ref=...", "summary": "Read only safe captured timings for one identity-bound task; never arms capture"},
            {"method": "GET", "path": "/api/agent/v1/workbench/request-failures?limit=...", "summary": "Read at most eight recent in-memory request rejections with safe field locations; no values or raw traces"},
            {"method": "GET", "path": "/api/agent/v1/workbench/transcript-diagnostics?execution_ref=...", "summary": "Read one task-bound transcript availability and safe structural failure only; no transcript text"},
            {"method": "GET", "path": "/api/agent/v1/workbench/task-failures?execution_ref=...", "summary": "Read task-bound in-memory primary/closure failure coordinates only; no error messages or inputs"},
            {"method": "GET", "path": "/api/agent/v1/resource/index/activity", "summary": "Resource index activity"},
            {"method": "GET", "path": "/api/agent/v1/resource/index/ready", "summary": "Catalog and revision inputs for Workbench-managed structure judgment, not a model readiness check"},
            {"method": "POST", "path": "/api/agent/v1/resource/control-plane/list", "summary": "Bounded identity-bound three-stage resource control-plane summaries"},
            {"method": "GET", "path": "/api/agent/v1/resource/control-plane/detail?resource_id=...", "summary": "One identity-bound three-stage resource control-plane detail"},
            {"method": "POST", "path": "/api/agent/v1/resource/control-plane/tasks", "summary": "Bounded identity-bound cross-resource task projections"},
            {"method": "POST", "path": "/api/agent/v1/resource/stage1/review/load", "summary": "Read a bounded identity-bound Stage 1 formal review projection"},
            {"method": "POST", "path": "/api/agent/v1/resource/stage1/review/save", "summary": "Submit exact Stage 1 review decisions through the existing CAS publication path"},
            {"method": "GET", "path": "/api/agent/v1/resource/use", "summary": "Identity-bound redacted recent Resource Use operations"},
            {"method": "GET", "path": "/api/agent/v1/resource/use/{use_id}", "summary": "Identity-bound redacted Resource Use Coordinator snapshot"},
            {"method": "POST", "path": "/api/agent/v1/resource/use/prepare", "summary": "Prepare through the typed Resource Use Coordinator"},
            {"method": "POST", "path": "/api/agent/v1/resource/use/commit", "summary": "Commit a prepared Resource Use operation"},
            {"method": "POST", "path": "/api/agent/v1/resource/use/cancel", "summary": "Cancel a Resource Use operation"}
        ]),
        json!([
            {"method": "GET", "path": "/api/agent/v1/resource/external/login/status?module_id=...&provider=...", "summary": "Identity-bound redacted external login status"},
            {"method": "POST", "path": "/api/agent/v1/resource/external/login/start", "summary": "Start an identity-bound QR login session"},
            {"method": "POST", "path": "/api/agent/v1/resource/external/login/poll", "summary": "Poll an identity-bound QR login session"},
            {"method": "POST", "path": "/api/agent/v1/resource/external/login/cancel", "summary": "Cancel an identity-bound QR login session"},
            {"method": "POST", "path": "/api/agent/v1/resource/file/import", "summary": "Import one fenced text file from the private agent inbox into the authenticated resource catalog"},
            {"method": "POST", "path": "/api/agent/v1/resource/index/start", "summary": "Submit structure judgment via the Workbench V2 Task port (stage1_structure_only=true); force=true rejudges structure"},
            {"method": "POST", "path": "/api/agent/v1/resource/index/force", "summary": "Disabled legacy reindex; use index/start for explicit structure-only judgment"},
            {"method": "POST", "path": "/api/agent/v1/resource/index/cancel", "summary": "Cancel a resource index batch"},
            {"method": "POST", "path": "/api/agent/v1/resource/review/list", "summary": "List a bounded identity-bound unified review page"},
            {"method": "POST", "path": "/api/agent/v1/resource/review/batch/plan", "summary": "Freeze a bounded owner-authenticated claim or release plan"},
            {"method": "POST", "path": "/api/agent/v1/resource/review/batch/execute", "summary": "Execute one cached review batch plan by its server-issued digest"},
            {"method": "POST", "path": "/api/agent/v1/resource/mutation/plan", "summary": "Preview one desktop-authorized Split or Merge intent without accepting identity, path, source-fence, or time authority"},
            {"method": "POST", "path": "/api/agent/v1/resource/mutation/execute", "summary": "Execute one desktop-cached Split or Merge plan by its server-issued digest only"},
            {"method": "GET", "path": "/api/agent/v1/resource/review/detail?review_id=...", "summary": "Read one redacted unified review detail"},
            {"method": "POST", "path": "/api/agent/v1/resource/review/events", "summary": "Read a bounded redacted review event page"},
            {"method": "POST", "path": "/api/agent/v1/resource/review/claim", "summary": "Claim one review using desktop-injected actor and time"},
            {"method": "POST", "path": "/api/agent/v1/resource/review/release", "summary": "Release one review claim using desktop-injected actor and time"},
            {"method": "POST", "path": "/api/agent/v1/resource/review/draft-save", "summary": "Save one bounded structured review draft"}
        ]),
        json!([
            {"method": "POST", "path": "/api/agent/v1/resource/review/return", "summary": "Return a review only where this would not restart a disabled pipeline"},
            {"method": "POST", "path": "/api/agent/v1/resource/review/reject", "summary": "Reject one review using a full header revision fence"},
            {"method": "POST", "path": "/api/agent/v1/resource/review/publish", "summary": "Publish one review using a full header revision fence"},
            {"method": "POST", "path": "/api/agent/v1/resource/review/reconcile", "summary": "Reconcile one review using a full header revision fence"},
            {"method": "POST", "path": "/api/agent/v1/resource/review/quarantine", "summary": "Explicitly quarantine one exact invalid review row"},
            {"method": "POST", "path": "/api/agent/v1/resource/stage2/start", "summary": "Disabled: no new information indexing"},
            {"method": "GET", "path": "/api/agent/v1/resource/stage2/status?session_id=...", "summary": "Read a redacted Stage 2 session and review by session ID"},
            {"method": "POST", "path": "/api/agent/v1/resource/stage2/cancel", "summary": "Request cancellation of one Stage 2 session"},
            {"method": "POST", "path": "/api/agent/v1/resource/stage2/pause", "summary": "Pause one running Stage 2 session with revision CAS"},
            {"method": "POST", "path": "/api/agent/v1/resource/stage2/resume", "summary": "Disabled: historical information indexing cannot be resumed"},
            {"method": "POST", "path": "/api/agent/v1/resource/stage2/retry", "summary": "Disabled: historical information indexing cannot be retried"},
            {"method": "GET", "path": "/api/agent/v1/resource/stage3/settings", "summary": "Read the frozen Stage 3 parser and knowledge-pipeline selector catalog"},
            {"method": "GET", "path": "/api/agent/v1/resource/stage3/classifications", "summary": "List the current identity's active Stage 3 knowledge-slice classifications"},
            {"method": "GET", "path": "/api/agent/v1/resource/stage3/classification-bindings", "summary": "List the current identity's redacted per-item Stage 3 classification bindings"},
            {"method": "POST", "path": "/api/agent/v1/resource/stage3/classification-bindings", "summary": "Set or clear one per-item Stage 3 classification binding with desktop-injected identity and time"},
            {"method": "POST", "path": "/api/agent/v1/resource/stage3/knowledge-batch/start", "summary": "Disabled: no new resource database builds"},
            {"method": "GET", "path": "/api/agent/v1/resource/stage3/targets?entry_id=...", "summary": "List Stage 3-eligible Stage 1-published items and stable per-item skip reasons"},
            {"method": "GET", "path": "/api/agent/v1/resource/stage3/ocr-capabilities", "summary": "Inspect bounded local Stage 3 OCR capabilities"}
        ]),
    ];
    let mut endpoints = endpoint_groups
        .into_iter()
        .flat_map(|group| match group {
            Value::Array(entries) => entries,
            _ => unreachable!("control endpoint group is always a JSON array"),
        })
        .collect::<Vec<_>>();

    let security = json!({
            "read_projection": "typed_identity_bound_redacted",
            "protected_context": "never_returned",
            "write_confirmation": "required"
    });
    let capability_groups = [
        json!([
            {"id": "workbench.typed_tasks", "status": "supported", "endpoint": "/api/agent/v1/workbench/tasks", "schema_version": "2.0"},
            {"id": "planning.typed_commands", "status": "supported", "endpoint": "/api/agent/v1/planning/command", "identity": "current_person_and_personal_workspace", "scope": "native_ipc", "background_polling": false},
            {"id": "workbench.task_cancel", "status": "supported", "endpoint": "/api/agent/v1/workbench/task-cancel", "schema_version": "2.0", "identity": "current_person", "control": "standard_control_owner"},
            {"id": "beichen.workbench_delivery", "status": "supported", "endpoint": "/api/agent/v1/beichen/workbench-delivery", "schema_version": "1.0", "read_only": true, "identity": "current_person"},
            {"id": "workbench.thread_release", "status": "supported", "endpoint": "/api/agent/v1/workbench/thread-release", "schema_version": "1.0", "read_only": true, "identity": "current_person_and_workspace", "cache": "none"},
            {"id": "capability_registry.live_catalog", "status": "supported", "endpoint": "/api/agent/v1/capability-registry/diagnostics", "schema_version": "1.0", "read_only": true, "identity": "current_person_and_workspace", "projection": "visible_catalog_binding_and_counts", "cache": "none"},
            {"id": "cognition.runtime_health", "status": "supported", "endpoint": "/api/agent/v1/cognition/diagnostics", "schema_version": "1.0", "read_only": true, "identity": "current_person_and_workspace", "projection": "health_freshness_and_recovery_counts", "starts_runtime": false},
            {"id": "cognition.conversation_chain", "status": "supported", "endpoint": "/api/agent/v1/cognition/chain", "schema_version": 1, "read_only": true, "identity": "current_person_and_workspace", "projection": "explicit_capture_hashes_counts_outcomes", "arm_endpoint": "/api/agent/v1/cognition/chain-capture", "background_polling": false},
            {"id": "xingshi.formal_control", "status": "supported", "endpoints": ["run-once", "run", "failure-diagnostic", "organizer/schedule-status", "m01-watermark", "integrity", "business-query"], "schema_version": 1, "identity": "current_person_and_workspace", "selector": "exact_run_id_typed_period_or_bounded_dataset_page", "integrity_projection": "content_free_route_hashes_receipt_row_counts_period_head_source_marker_and_m01_watermark", "failure_projection": "owner_bound_run_queue_step_and_optional_typed_terminal", "failure_snapshot_relation": "same_owner_non_atomic_reads", "failure_detail_fields": ["run_revision", "queue_revision", "formal_attempt", "max_attempts", "timeout_subtype"], "business_projection": "authenticated_public_formal_rows", "arbitrary_scope": false},
            {"id": "interconnect.personal_link", "status": "supported", "endpoint": "/api/agent/v1/interconnect/personal-link-diagnostics", "schema_version": "1.0", "read_only": true, "identity": "current_person_and_workspace", "projection": "exact_link_stage_and_local_binding", "cache": "none"},
            {"id": "beichen.conversation_diagnostics", "status": "supported", "endpoint": "/api/agent/v1/beichen/conversation-diagnostics", "schema_version": "2", "read_only": true, "identity": "current_person_and_workspace", "trace_limit": 128, "tool_limit": 32},
            {"id": "beichen.conversation_trace", "status": "supported", "endpoint": "/api/agent/v1/beichen/conversation-trace", "schema_version": 1, "read_only": true, "identity": "current_person_and_workspace", "record_limit": 32, "continuation": "signed_scope_run_category_watermark_keyset", "private_payloads": false},
            {"id": "xingshi.business_mutation_receipt", "status": "supported", "endpoint": "/api/agent/v1/xingshi/formal/business-mutation-receipt", "schema_version": 1, "read_only": true, "identity": "current_person_and_workspace", "selector": "exact_original_mutation_id", "private_request_or_before_image": false},
            {"id": "xingshi.notebook_read", "status": "supported", "endpoint": "/api/agent/v1/xingshi/formal/notebook", "schema_version": 1, "read_only": true, "identity": "current_person_and_workspace", "fields": 6, "starts_services": false},
            {"id": "beichen.conversation_native_entry", "status": "supported", "endpoints": ["conversation/send", "conversation/terminal-pull", "conversation/terminal-ack", "runtime-status"], "identity": "current_desktop_person", "caller_fields": ["request_id", "session_id", "text"], "activity_context": "desktop_generated", "execution": "existing_native_commands"},
            {"id": "desktop.exit_lifecycle", "status": "supported", "endpoints": ["exit-plan", "exit-confirm"], "identity": "current_desktop_person", "confirmation": "original_native_binding"},
            {"id": "interconnect.network_timing_capture", "status": "supported", "endpoint": "/api/agent/v1/interconnect/network-timing-capture", "schema_version": "1", "read_only": false, "identity": "current_person_and_workspace", "capture": "explicit_next_update"},
            {"id": "interconnect.network_timing", "status": "supported", "endpoint": "/api/agent/v1/interconnect/network-timing", "schema_version": "1", "read_only": true, "identity": "current_person_and_workspace", "selector": "exact_command_id"},
            {"id": "workbench.process_diagnostics", "status": "supported", "endpoint": "/api/agent/v1/workbench/diagnostics"},
            {"id": "workbench.process_capture", "status": "supported", "endpoint": "/api/agent/v1/workbench/process-capture", "read_only": true, "business_lock_independent": true},
            {"id": "workbench.task_timing", "status": "supported", "endpoint": "/api/agent/v1/workbench/timing", "capture_endpoint": "/api/agent/v1/workbench/timing-capture", "default_enabled": false},
            {"id": "workbench.request_failures", "status": "supported", "endpoint": "/api/agent/v1/workbench/request-failures", "maximum_entries": 8, "retention_ms": 600000, "persistent": false},
            {"id": "workbench.transcript_diagnostics", "status": "supported", "endpoint": "/api/agent/v1/workbench/transcript-diagnostics", "read_only": true, "includes_transcript_text": false},
            {"id": "workbench.task_failures", "status": "supported", "endpoint": "/api/agent/v1/workbench/task-failures", "read_only": true, "maximum_entries": 2, "retention_ms": 600000, "persistent": false},
            {"id": "resource.index.control", "status": "supported", "endpoint": "/api/agent/v1/resource/index/activity"},
            {"id": "resource.use", "status": "partial", "endpoint": "/api/agent/v1/resource/use/{use_id}", "list_endpoint": "/api/agent/v1/resource/use", "actions": ["prepare", "commit", "cancel"], "projection": "safe_coordinator_snapshot", "component_projection": "ui_required"},
            {"id": "component.instances_status_queue", "status": "supported", "endpoint": "/api/agent/v1/components/instances", "projection": "lifecycle_queue_plus_typed_component_status", "safe_status_fields": ["playback_state", "error_code", "queue_count", "danmaku", "workbench_delivery"]},
            {"id": "page.capture", "status": "supported", "endpoint": "/api/agent/v1/page/capture", "projection": "one_time_managed_image", "authority": "desktop_identity_workspace_and_worker_generation"},
            {"id": "resource.local_catalog", "status": "supported", "endpoint": "/api/agent/v1/resource/index/ready", "projection": "safe_boundary_stage_projection"},
            {"id": "resource.control_plane", "status": "supported", "endpoints": ["list", "detail", "tasks"], "projection": "three_slot_task_redacted", "page_size_max": 200},
            {"id": "resource.stage1_review", "status": "supported", "endpoints": ["load", "save"], "projection": "formal_schema_candidate_draft_redacted", "publication": "existing_contract_cas"},
            {"id": "resource.file_import", "status": "supported", "endpoint": "/api/agent/v1/resource/file/import", "source": "private_agent_inbox", "projection": "entry_resource_boundary_disposition"}
        ]),
        json!([
            {"id": "resource.review", "status": "supported", "endpoints": ["list", "detail", "events", "claim", "release", "batch-plan", "batch-execute", "draft-save", "return", "reject", "publish", "reconcile"], "batch_actions": ["claim", "release"], "cas": "full_header_revision_fence"},
            {"id": "resource.mutation", "status": "supported", "endpoints": ["plan", "execute"], "operations": ["split", "merge"], "authority": "desktop_identity_catalog_source_fence_and_time", "execute_input": "plan_sha256_only", "plan_cache": "shared_desktop_cache"},
            {"id": "resource.stage2", "status": "supported", "endpoints": ["start", "status", "cancel", "pause", "resume", "retry"], "review_actions": "resource.review", "task_control": "revision_cas"},
            {"id": "resource.stage3", "status": "supported", "endpoints": ["settings", "classifications", "classification-bindings", "knowledge-batch/start", "targets", "ocr-capabilities"], "execution": "knowledge-batch/start", "task_observation": "resource.index/activity", "task_cancel": "resource.index/cancel", "review_actions": "none"},
            {"id": "resource.external_v2", "status": "unsupported", "reason": "no identity-bound redacted projection is registered"},
            {"id": "resource.logic_snapshot", "status": "unsupported", "reason": "no identity-bound redacted projection is registered"},
            {"id": "external.login_status", "status": "supported", "endpoint": "/api/agent/v1/resource/external/login/status"},
            {"id": "external.login_qr", "status": "supported", "endpoint": "/api/agent/v1/resource/external/login/start"}
        ]),
    ];
    let mut capabilities = capability_groups
        .into_iter()
        .flat_map(|group| match group {
            Value::Array(entries) => entries,
            _ => unreachable!("control capability group is always a JSON array"),
        })
        .collect::<Vec<_>>();
    append_temporary_auth_bypass_control_surface(&mut endpoints, &mut capabilities);

    json!({
        "package_id": CONTROL_PACKAGE_ID,
        "summary": CONTROL_PACKAGE_SUMMARY,
        "endpoints": endpoints,
        "security": security,
        "capabilities": capabilities,
    })
}

fn handle_status(data_root: &DataRootLayout) -> Result<Value, String> {
    Ok(json!({
        "schema_version": ENDPOINT_SCHEMA_VERSION,
        "pid": std::process::id(),
        "data_root": data_root.data_root().to_string_lossy(),
        "workbench_access": "typed_identity_bound",
        "diagnostics_access": "bounded_typed_projection",
    }))
}

fn status_string_field(
    status: Option<&yichen_contracts::InstanceStatusSnapshot>,
    key: &str,
) -> Option<String> {
    status
        .and_then(|status| status.safe_fields.iter().find(|field| field.key == key))
        .and_then(|field| match &field.value {
            InstanceSafeFieldValue::String(value) if !value.is_empty() => Some(value.clone()),
            _ => None,
        })
}

fn status_integer_field(
    status: Option<&yichen_contracts::InstanceStatusSnapshot>,
    key: &str,
) -> Option<i64> {
    status
        .and_then(|status| status.safe_fields.iter().find(|field| field.key == key))
        .and_then(|field| match &field.value {
            InstanceSafeFieldValue::Integer(value) => Some(*value),
            _ => None,
        })
}

fn status_boolean_field(
    status: Option<&yichen_contracts::InstanceStatusSnapshot>,
    key: &str,
) -> Option<bool> {
    status
        .and_then(|status| status.safe_fields.iter().find(|field| field.key == key))
        .and_then(|field| match &field.value {
            InstanceSafeFieldValue::Boolean(value) => Some(*value),
            _ => None,
        })
}

fn component_workbench_delivery(
    component_id: &str,
    status: Option<&yichen_contracts::InstanceStatusSnapshot>,
) -> Option<InspirationDeliveryProjection> {
    if component_id != "yichen.inspiration_generator" || status.is_none() {
        return None;
    }
    let string = |key: &str| {
        status_string_field(
            status,
            &format!("yichen.inspiration_generator.delivery_{key}"),
        )
        .filter(|value| value != "none")
    };
    let integer = |key: &str| {
        status_integer_field(
            status,
            &format!("yichen.inspiration_generator.delivery_{key}"),
        )
    };
    let boolean = |key: &str| {
        status_boolean_field(
            status,
            &format!("yichen.inspiration_generator.delivery_{key}"),
        )
    };
    Some(InspirationDeliveryProjection {
        execution_ref: string("execution_ref"),
        terminal_first_observed_at: string("terminal_first_observed_at"),
        poll_count: integer("poll_count"),
        pull_started_at: string("pull_started_at"),
        pull_completed_at: string("pull_completed_at"),
        pull_retry_count: integer("pull_retry_count"),
        validation_outcome: string("validation_outcome"),
        result_state_committed: boolean("result_state_committed"),
        result_state_committed_at: string("result_state_committed_at"),
        result_state_emitted: boolean("result_state_emitted"),
        result_state_emitted_at: string("result_state_emitted_at"),
        ack_started_at: string("ack_started_at"),
        ack_completed_at: string("ack_completed_at"),
        ack_retry_count: integer("ack_retry_count"),
        ack_committed: boolean("ack_committed"),
    })
}

async fn handle_component_instances(
    app: &AppHandle,
    query: ComponentInstancesQuery,
) -> Result<Value, String> {
    if query.instance_id.as_ref().is_some_and(|instance_id| {
        instance_id.is_empty()
            || instance_id.len() > 128
            || !instance_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    }) {
        return Err("agent.component_instance_id_invalid".to_owned());
    }
    let scope = app
        .state::<DesktopIdentityState>()
        .authenticated_component_context()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .ok_or_else(|| "agent.authentication_required".to_owned())?;
    let app = app.clone();
    component_observation_worker(move || {
        let projection = component_instances_projection(&app, query, &scope.0, &scope.1)?;
        if app.state::<DesktopIdentityState>().authenticated_component_context()
            .map_err(|_| "agent.identity_unavailable".to_owned())? != Some(scope)
        {
            return Err("agent.identity_changed".to_owned());
        }
        Ok(projection)
    }).await
}

async fn component_observation_worker(
    observe: impl FnOnce() -> Result<Value, String> + Send + 'static,
) -> Result<Value, String> {
    // Cold observation opens the synchronous PostgreSQL runtime under host locks.
    tauri::async_runtime::spawn_blocking(observe).await
        .map_err(|_| "agent.component_observation_worker_failed".to_owned())?
}

fn component_instances_projection(
    app: &AppHandle, query: ComponentInstancesQuery, person_id: &str, workspace_id: &str,
) -> Result<Value, String> {
    let components = app.state::<DesktopComponentState>();
    let records = components
        .agent_observation_records(person_id, workspace_id)
        .map_err(str::to_owned)?;
    let runtime_entries = components
        .runtime_service()
        .list(&InstanceListRequest {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            person_id: person_id.to_owned(),
            workspace_id: Some(workspace_id.to_owned()),
            owner: None,
            include_destroyed: true,
        })
        .map_err(|_| "agent.component_runtime_unavailable".to_owned())?
        .into_iter()
        .filter(|entry| entry.instance.owner_kind == InstanceOwnerKind::Component)
        .map(|entry| (entry.instance.instance_id.clone(), entry))
        .collect::<std::collections::BTreeMap<_, _>>();
    let queue_observations = components
        .command_service()
        .observe_scoped_queues(person_id, workspace_id)
        .map_err(str::to_owned)?;
    let mut instances = records
        .into_iter()
        .filter(|entry| {
            query
                .instance_id
                .as_ref()
                .is_none_or(|instance_id| entry.record.instance_id == *instance_id)
        })
        .map(|entry| {
            let runtime = runtime_entries.get(&entry.record.instance_id);
            let queue = queue_observations.get(&entry.record.instance_id);
            let status = runtime.and_then(|runtime| runtime.status.as_ref());
            ComponentInstanceProjection {
                workbench_delivery: component_workbench_delivery(
                    &entry.record.component_id,
                    status,
                ),
                instance_id: entry.record.instance_id,
                component_id: entry.record.component_id,
                observed_state: entry.record.state,
                desired_state: entry.desired_state,
                lifecycle: runtime.map(|runtime| runtime.instance.lifecycle),
                instance_revision: entry.record.revision,
                runtime_revision: runtime.map(|runtime| runtime.instance.revision),
                status_projection_available: runtime
                    .is_some_and(|runtime| runtime.status.is_some()),
                status_revision: runtime
                    .and_then(|runtime| runtime.status.as_ref())
                    .map(|status| status.revision),
                // Retain the diagnostic response shape, not retired component authority.
                playback_state: None,
                error_code: None,
                queue_count: None,
                danmaku: None,
                pending_command_count: queue.map_or(0, |queue| queue.pending_count),
                delivered_command_count: queue.map_or(0, |queue| queue.delivered_count),
            }
        })
        .collect::<Vec<_>>();
    instances.sort_by(|left, right| left.instance_id.cmp(&right.instance_id));
    serde_json::to_value(ComponentInstancesProjection {
        schema_version: 1,
        instances,
    })
    .map_err(|_| "agent.response_encode_failed".to_owned())
}

fn safe_resource_use_snapshot(snapshot: &ResourceUseSnapshot) -> Value {
    json!({
        "contract_version": snapshot.contract_version,
        "use_id": snapshot.use_id,
        "pipeline_id": snapshot.pipeline_id,
        "route": snapshot.route,
        "capabilities": snapshot.capabilities,
        "phase": snapshot.phase,
        "component_id": snapshot.component_id,
        "module_id": snapshot.module_id,
        "tool_id": snapshot.tool_id,
        "instance_id": snapshot.instance_id,
        "created_instance": snapshot.created_instance,
        "error_code": snapshot.error_code,
        "created_at_unix_ms": snapshot.created_at_unix_ms,
        "updated_at_unix_ms": snapshot.updated_at_unix_ms,
        "component_projection": "ui_required"
    })
}

fn safe_resource_use_list_entry(snapshot: &ResourceUseSnapshot) -> Value {
    json!({
        "contract_version": snapshot.contract_version,
        "pipeline_id": snapshot.pipeline_id,
        "route": snapshot.route,
        "capabilities": snapshot.capabilities,
        "phase": snapshot.phase,
        "component_id": snapshot.component_id,
        "module_id": snapshot.module_id,
        "tool_id": snapshot.tool_id,
        "instance_id": snapshot.instance_id,
        "created_instance": snapshot.created_instance,
        "error_code": snapshot.error_code,
        "created_at_unix_ms": snapshot.created_at_unix_ms,
        "updated_at_unix_ms": snapshot.updated_at_unix_ms,
        "component_projection": "ui_required"
    })
}

fn handle_resource_use_list(app: &AppHandle) -> Result<Value, String> {
    let (person_id, workspace_id) = app
        .state::<DesktopIdentityState>()
        .authenticated_component_context()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .ok_or_else(|| "agent.authentication_required".to_owned())?;
    let operations = app
        .state::<DesktopResourceUseState>()
        .snapshots_for_owner(&person_id, &workspace_id)
        .map_err(str::to_owned)?
        .iter()
        .map(safe_resource_use_list_entry)
        .collect::<Vec<_>>();
    Ok(json!({
        "schema_version": 1,
        "operations": operations
    }))
}

fn resource_use_error_detail(error: &ErrorEnvelope) -> String {
    format!(
        "agent.resource_use_failed: {} cause={}",
        error.code,
        error.cause_code.as_deref().unwrap_or("-")
    )
}

fn resource_use_snapshot_outcome(
    outcome: CommandOutcome<ResourceUseSnapshot>,
) -> Result<Value, String> {
    match outcome {
        CommandOutcome::Succeeded { data } => Ok(safe_resource_use_snapshot(&data)),
        CommandOutcome::Failed { error } => Err(resource_use_error_detail(&error)),
    }
}

async fn handle_resource_use_prepare(
    app: &AppHandle,
    request: ResourceUsePrepareRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_USE_PREPARE_COMMAND, request)?;
    let response = resource_manager_use_prepare(
        app.clone(),
        app.state::<DesktopIdentityState>(),
        app.state::<DesktopResourceUseState>(),
        app.state::<DesktopResourceManagerState>(),
        app.state::<DesktopComponentState>(),
        app.state::<DesktopMediaSourceState>(),
        envelope,
    )
    .await
    .map_err(str::to_owned)?;
    resource_use_snapshot_outcome(response.outcome)
}

async fn handle_resource_use_commit(
    app: &AppHandle,
    request: ResourceUseIdRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_USE_COMMIT_COMMAND, request)?;
    let response = resource_manager_use_commit(
        app.clone(),
        app.state::<DesktopIdentityState>(),
        app.state::<DesktopModeState>(),
        app.state::<DesktopResourceUseState>(),
        app.state::<DesktopComponentState>(),
        app.state::<DesktopFilePickerState>(),
        envelope,
    )
    .await
    .map_err(str::to_owned)?;
    resource_use_snapshot_outcome(response.outcome)
}

async fn handle_resource_use_cancel(
    app: &AppHandle,
    request: ResourceUseIdRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_USE_CANCEL_COMMAND, request)?;
    let response = resource_manager_use_cancel(
        app.clone(),
        app.state::<DesktopIdentityState>(),
        app.state::<DesktopModeState>(),
        app.state::<DesktopResourceUseState>(),
        app.state::<DesktopResourceManagerState>(),
        app.state::<DesktopComponentState>(),
        app.state::<DesktopFilePickerState>(),
        app.state::<DesktopMediaSourceState>(),
        envelope,
    )
    .await
    .map_err(str::to_owned)?;
    match response.outcome {
        CommandOutcome::Succeeded { data } => Ok(json!({
            "cancelled": data.cancelled,
            "snapshot": safe_resource_use_snapshot(&data.snapshot)
        })),
        CommandOutcome::Failed { error } => Err(resource_use_error_detail(&error)),
    }
}

async fn handle_resource_use_status(app: &AppHandle, use_id: &str) -> Result<Value, String> {
    let envelope = build_envelope(
        RESOURCE_MANAGER_USE_STATUS_COMMAND,
        ResourceUseIdRequest {
            use_id: use_id.to_owned(),
        },
    )?;
    let response = resource_manager_use_status(
        app.clone(),
        app.state::<DesktopIdentityState>(),
        app.state::<DesktopResourceUseState>(),
        envelope,
    )
    .await
    .map_err(str::to_owned)?;
    resource_use_snapshot_outcome(response.outcome)
}

fn handle_diagnostics(
    data_root: &DataRootLayout,
    query: &DiagnosticsQuery,
) -> Result<Value, String> {
    let limit = query.limit.unwrap_or(DEFAULT_DIAGNOSTICS_TAIL_LINES);
    if limit == 0 || limit > MAX_DIAGNOSTICS_TAIL_LINES {
        return Err("agent.diagnostics_limit_invalid".to_owned());
    }
    if query
        .code
        .as_ref()
        .is_some_and(|value| value.is_empty() || value.len() > 128 || !value.is_ascii())
        || query.severity.as_ref().is_some_and(|value| {
            !matches!(
                value.to_ascii_lowercase().as_str(),
                "info" | "warning" | "error"
            )
        })
    {
        return Err("agent.diagnostics_filter_invalid".to_owned());
    }

    let file_path = diagnostics_file(data_root);
    let mut file = match std::fs::File::open(&file_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({
                "diagnostic_scope": "component_runtime_ledger",
                "entries": [],
                "next_cursor": null,
                "scanned_bytes": 0,
                "malformed_record_count": 0,
                "related_workbench_endpoint": "/api/agent/v1/workbench/diagnostics",
            }));
        }
        Err(_) => return Err("agent.diagnostics_unavailable".to_owned()),
    };
    let file_len = file
        .metadata()
        .map_err(|_| "agent.diagnostics_unavailable".to_owned())?
        .len();
    let requested_end = query.cursor.unwrap_or(file_len);
    let end = requested_end.min(file_len);
    let start = end.saturating_sub(MAX_DIAGNOSTICS_READ_BYTES);
    let read_len = usize::try_from(end.saturating_sub(start))
        .map_err(|_| "agent.diagnostics_unavailable".to_owned())?;
    file.seek(SeekFrom::Start(start))
        .map_err(|_| "agent.diagnostics_unavailable".to_owned())?;
    let mut buffer = vec![0_u8; read_len];
    file.read_exact(&mut buffer)
        .map_err(|_| "agent.diagnostics_unavailable".to_owned())?;

    let slice_offset = if start == 0 {
        0
    } else {
        buffer
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(buffer.len(), |position| position + 1)
    };
    let content_start = start.saturating_add(slice_offset as u64);
    let mut matches = Vec::<(u64, Value)>::new();
    let mut malformed_record_count = 0_u64;
    let mut relative_offset = 0_usize;
    for encoded_line in buffer[slice_offset..].split_inclusive(|byte| *byte == b'\n') {
        let line_start = content_start.saturating_add(relative_offset as u64);
        relative_offset = relative_offset.saturating_add(encoded_line.len());
        let line = encoded_line.strip_suffix(b"\n").unwrap_or(encoded_line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_slice::<YichenDiagnosticRecord>(line) else {
            malformed_record_count = malformed_record_count.saturating_add(1);
            continue;
        };
        if record.validate().is_err() {
            malformed_record_count = malformed_record_count.saturating_add(1);
            continue;
        }
        let value =
            serde_json::to_value(record).map_err(|_| "agent.diagnostics_unavailable".to_owned())?;
        if query
            .code
            .as_ref()
            .is_some_and(|expected| value.get("code").and_then(Value::as_str) != Some(expected))
            || query.severity.as_ref().is_some_and(|expected| {
                value
                    .get("severity")
                    .and_then(Value::as_str)
                    .is_none_or(|actual| !actual.eq_ignore_ascii_case(expected))
            })
        {
            continue;
        }
        matches.push((line_start, value));
    }

    let selected_start = matches.len().saturating_sub(usize::from(limit));
    let entries = matches[selected_start..]
        .iter()
        .map(|(_, value)| value.clone())
        .collect::<Vec<_>>();
    let next_cursor = if selected_start > 0 {
        matches.get(selected_start).map(|(offset, _)| *offset)
    } else if start > 0 {
        Some(content_start)
    } else {
        None
    };
    Ok(json!({
        "diagnostic_scope": "component_runtime_ledger",
        "entries": entries,
        "next_cursor": next_cursor,
        "scanned_bytes": read_len,
        "malformed_record_count": malformed_record_count,
        "cursor_was_clamped": requested_end != end,
        "related_workbench_endpoint": "/api/agent/v1/workbench/diagnostics",
    }))
}

async fn handle_workbench_task_list(
    app: &AppHandle,
    query: WorkbenchTaskListQuery,
) -> Result<Value, String> {
    let limit = query.limit.unwrap_or(MAX_RUN_LIST as u16);
    if limit == 0 || usize::from(limit) > MAX_RUN_LIST {
        return Err("agent.task_list_request_invalid".to_owned());
    }
    let person_id = authenticated_person_id(app)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .state::<DesktopLlmWorkbenchState>()
            .task_list(
                &person_id,
                build_trace_context()?,
                LlmWorkbenchTaskListPayload {
                    lifecycle_states: Vec::new(),
                    terminal_dispositions: Vec::new(),
                    limit: u64::from(limit),
                    cursor: query.cursor,
                },
            )
            .map_err(str::to_owned)?;
        if authenticated_person_id(&app)? != person_id {
            return Err("agent.identity_changed".to_owned());
        }
        redacted_workbench_task_list(&result, usize::from(limit))
    })
    .await
    .map_err(|_| "agent.task_read_failed".to_owned())?
}

async fn handle_workbench_task_detail(
    app: &AppHandle,
    execution_ref: String,
) -> Result<Value, String> {
    if !valid_workbench_task_ref(&execution_ref) {
        return Err("agent.task_ref_invalid".to_owned());
    }
    let person_id = authenticated_person_id(app)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .state::<DesktopLlmWorkbenchState>()
            .task_get(
                &person_id,
                build_trace_context()?,
                LlmWorkbenchTaskGetPayload {
                    execution_ref: execution_ref.clone(),
                },
            )
            .map_err(str::to_owned)?;
        if authenticated_person_id(&app)? != person_id {
            return Err("agent.identity_changed".to_owned());
        }
        if result["schema_version"] != "2.0" || result["execution_ref"] != execution_ref {
            return Err("agent.task_response_invalid".to_owned());
        }
        let task = result
            .get("task")
            .filter(|value| !value.is_null())
            .map(redacted_workbench_task)
            .transpose()?;
        Ok(json!({
            "schema_version": "2.0",
            "execution_ref": result["execution_ref"],
            "disposition": result["disposition"],
            "task": task,
            "delivery": result.get("delivery").filter(|value| !value.is_null()).map(|value| json!({
                "state": value["state"],
                "acknowledged_at_unix_ms": value["acknowledged_at_unix_ms"],
            })),
            "error": safe_error_summary(result.get("error")),
            "observation_error": safe_error_summary(result.get("observation_error")),
            "delivery_error": safe_error_summary(result.get("delivery_error")),
        }))
    })
    .await
    .map_err(|_| "agent.task_read_failed".to_owned())?
}

async fn handle_workbench_task_cancel(
    app: &AppHandle,
    body: WorkbenchTaskCancelBody,
) -> Result<Value, String> {
    if !valid_workbench_task_ref(&body.execution_ref)
        || !valid_workbench_task_cancel_reason(&body.reason)
    {
        return Err("agent.task_cancel_request_invalid".to_owned());
    }
    let person_id = authenticated_person_id(app)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let trace = build_trace_context()?;
        let caller_idempotency_key = format!("agent-control-task-cancel:{}", trace.trace_id);
        let result = app
            .state::<DesktopLlmWorkbenchState>()
            .control_task_cancel(
                &person_id,
                trace,
                caller_idempotency_key,
                &body.execution_ref,
                &body.reason,
            )
            .map_err(str::to_owned)?;
        if authenticated_person_id(&app)? != person_id {
            return Err("agent.identity_changed".to_owned());
        }
        validate_workbench_task_cancel_response(result, &body.execution_ref)
    })
    .await
    .map_err(|_| "agent.task_cancel_worker_failed".to_owned())?
}

fn valid_workbench_task_cancel_reason(reason: &str) -> bool {
    let length = reason.chars().count();
    (1..=2_048).contains(&length)
        && reason.trim() == reason
        && !reason
            .chars()
            .any(|character| matches!(character as u32, 0..=31 | 127..=159))
}

fn validate_workbench_task_cancel_response(
    result: Value,
    execution_ref: &str,
) -> Result<Value, String> {
    let disposition = result.get("disposition").and_then(Value::as_str);
    if result.get("schema_version").and_then(Value::as_str) != Some("2.0")
        || result.get("operation").and_then(Value::as_str) != Some("llm.control.task.cancel.result")
        || result.get("execution_ref").and_then(Value::as_str) != Some(execution_ref)
        || !matches!(
            disposition,
            Some(
                "cancelling" | "already_cancelling" | "already_terminal" | "not_found" | "rejected"
            )
        )
    {
        return Err("agent.task_cancel_response_invalid".to_owned());
    }
    Ok(result)
}

async fn handle_workbench_delivery_diagnostics(
    app: &AppHandle,
    execution_ref: String,
) -> Result<Value, String> {
    if !valid_workbench_task_ref(&execution_ref) {
        return Err("agent.task_ref_invalid".to_owned());
    }
    // Resolve the caller before touching the delivery store, then fence the
    // projection again after the read so an identity transition cannot leak a
    // previous owner's task state.
    let person_id = authenticated_person_id(app)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .state::<DesktopBeichenState>()
            .workbench_delivery_diagnostics(&person_id, &execution_ref)
            .map_err(str::to_owned)?;
        if authenticated_person_id(&app)? != person_id {
            return Err("agent.identity_changed".to_owned());
        }
        redacted_workbench_delivery_diagnostics(&result, &execution_ref)
    })
    .await
    .map_err(|_| "agent.workbench_delivery_worker_failed".to_owned())?
}

async fn handle_workbench_thread_release_diagnostics(
    app: &AppHandle,
    execution_ref: String,
) -> Result<Value, String> {
    if !valid_workbench_task_ref(&execution_ref) {
        return Err("agent.task_ref_invalid".to_owned());
    }
    let (person_id, workspace_id) = app
        .state::<DesktopIdentityState>()
        .authenticated_component_context()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .ok_or_else(|| "agent.authentication_required".to_owned())?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .state::<DesktopBeichenState>()
            .workbench_thread_release_diagnostics(
                &build_trace_context()?,
                &person_id,
                &workspace_id,
                &execution_ref,
                &std::sync::atomic::AtomicBool::new(false),
            )
            .map_err(str::to_owned)?;
        let current = app
            .state::<DesktopIdentityState>()
            .authenticated_component_context()
            .map_err(|_| "agent.identity_unavailable".to_owned())?
            .ok_or_else(|| "agent.authentication_required".to_owned())?;
        if current != (person_id, workspace_id) {
            return Err("agent.identity_changed".to_owned());
        }
        redacted_workbench_thread_release_diagnostics(&result, &execution_ref)
    })
    .await
    .map_err(|_| "agent.workbench_thread_diagnostics_worker_failed".to_owned())?
}

async fn handle_capability_registry_diagnostics(app: &AppHandle) -> Result<Value, String> {
    let (person_id, workspace_id) = app
        .state::<DesktopIdentityState>()
        .authenticated_component_context()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .ok_or_else(|| "agent.authentication_required".to_owned())?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .state::<DesktopBeichenState>()
            .live_tool_catalog_diagnostics(&person_id, &workspace_id)
            .map_err(str::to_owned)?;
        let current = app
            .state::<DesktopIdentityState>()
            .authenticated_component_context()
            .map_err(|_| "agent.identity_unavailable".to_owned())?
            .ok_or_else(|| "agent.authentication_required".to_owned())?;
        if current != (person_id, workspace_id) {
            return Err("agent.identity_changed".to_owned());
        }
        redacted_capability_registry_diagnostics(&result)
    })
    .await
    .map_err(|_| "agent.capability_registry_worker_failed".to_owned())?
}

async fn handle_personal_link_diagnostics(
    app: &AppHandle,
    link_ref: String,
) -> Result<Value, String> {
    if !valid_conversation_request_id(&link_ref) {
        return Err("agent.personal_link_ref_invalid".to_owned());
    }
    let profile = app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_profile()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .ok_or_else(|| "agent.authentication_required".to_owned())?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .state::<crate::interconnect_runtime::DesktopInterconnectState>()
            .personal_link_diagnostics(&profile, &link_ref);
        if app
            .state::<DesktopIdentityState>()
            .authenticated_interconnect_profile()
            .map_err(|_| "agent.identity_unavailable".to_owned())?
            != Some(profile)
        {
            return Err("agent.identity_changed".to_owned());
        }
        personal_link_diagnostic_projection(result)
    })
    .await
    .map_err(|_| "agent.personal_link_diagnostics_worker_failed".to_owned())?
}

fn personal_link_diagnostic_projection(
    result: Result<crate::personal_identity_link::PersonalLinkDiagnosticSnapshot, &'static str>,
) -> Result<Value, String> {
    let snapshot = match result {
        Ok(snapshot) => snapshot,
        Err(code) => {
            return Ok(json!({"schema_version":"1.0", "read_only":true,
            "status": if code == "personal.link_not_found" { "not_found" } else { "unavailable" },
            "observed_at_unix_ms": null, "local_binding_ready": null,
            "error_code": if valid_safe_diagnostic_error_code(code) { code }
                else { "agent.personal_link_diagnostics_unavailable" }}));
        }
    };
    use crate::personal_identity_link::PersonalLinkDiagnosticStage;
    if !valid_conversation_request_id(&snapshot.link_id)
        || snapshot.observed_at_unix_ms == 0
        || (snapshot.stage == PersonalLinkDiagnosticStage::Ready
            && (snapshot.local_binding_ready != Some(true)
                || !snapshot.peer_binding_acknowledged
                || !snapshot.credential_pair_ready
                || snapshot.revoked
                || snapshot.error_code.is_some()))
    {
        return Err("agent.personal_link_diagnostics_response_invalid".to_owned());
    }
    let error_code = snapshot.error_code.map(|code| {
        if valid_safe_diagnostic_error_code(&code) {
            code
        } else {
            "agent.personal_link_diagnostic_detail_redacted".to_owned()
        }
    });
    Ok(json!({"schema_version":"1.0", "read_only":true,
        "status": if snapshot.local_binding_ready.is_some() { "observed" } else { "partial" },
        "link_id":snapshot.link_id, "stage":snapshot.stage,
        "local_binding_ready":snapshot.local_binding_ready,
        "peer_binding_acknowledged":snapshot.peer_binding_acknowledged,
        "credential_pair_ready":snapshot.credential_pair_ready, "revoked":snapshot.revoked,
        "generation":snapshot.generation, "observed_at_unix_ms":snapshot.observed_at_unix_ms,
        "error_code":error_code, "source":"current_owner_link_and_live_local_binding"}))
}

async fn handle_cognition_chain_diagnostics(
    app: &AppHandle,
    request_id: String,
    target: crate::cognition_chain_diagnostics::CognitionChainCaptureTarget,
    arm: bool,
) -> Result<Value, String> {
    if !valid_conversation_request_id(&request_id) {
        return Err("agent.cognition_chain_request_invalid".to_owned());
    }
    let context = app
        .state::<DesktopIdentityState>()
        .authenticated_component_context()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .ok_or_else(|| "agent.authentication_required".to_owned())?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let now = crate::ipc::unix_time_ms().map_err(str::to_owned)?;
        let beichen = app.state::<DesktopBeichenState>();
        let result = if arm {
            serde_json::to_value(
                beichen
                    .arm_cognition_chain_diagnostics_for_target(
                        &context.0,
                        &context.1,
                        &request_id,
                        target,
                        now,
                    )
                    .map_err(str::to_owned)?,
            )
        } else {
            serde_json::to_value(
                beichen
                    .read_cognition_chain_diagnostics_for_target(
                        &context.0,
                        &context.1,
                        &request_id,
                        target,
                        now,
                    )
                    .map_err(str::to_owned)?,
            )
        }
        .map_err(|_| "agent.cognition_chain_response_invalid".to_owned())?;
        if app
            .state::<DesktopIdentityState>()
            .authenticated_component_context()
            .map_err(|_| "agent.identity_unavailable".to_owned())?
            != Some(context)
        {
            return Err("agent.identity_changed".to_owned());
        }
        Ok(result)
    })
    .await
    .map_err(|_| "agent.cognition_chain_worker_failed".to_owned())?
}

async fn handle_cognition_diagnostics(app: &AppHandle) -> Result<Value, String> {
    let identity = app.state::<DesktopIdentityState>();
    let context = identity
        .authenticated_component_context()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .ok_or_else(|| "agent.authentication_required".to_owned())?;
    let database_context = identity
        .authenticated_workspace_database_context()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .filter(|(person, _)| person == &context.0)
        .ok_or_else(|| "agent.identity_changed".to_owned())?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let observed = crate::ipc::unix_time_ms().map_err(str::to_owned)?;
        let formal = app
            .state::<crate::xingshi_formal::DesktopXingshiFormalState>()
            .read_diagnostic_health(&context.0, &database_context.1, observed);
        let formal = cognition_formal_diagnostic_projection(formal, observed);
        let terminal_notices = app
            .state::<crate::xingshi_formal::DesktopXingshiFormalState>()
            .terminal_notice_status(&context.0, &context.1)
            .unwrap_or_else(|code| json!({"state": "unavailable", "error_code": code}));
        let recovery = app
            .state::<DesktopBeichenState>()
            .cognition_recovery_cache_diagnostics(
                &build_trace_context()?,
                &context.0,
                &std::sync::atomic::AtomicBool::new(false),
            );
        let recovery_observed = crate::ipc::unix_time_ms().map_err(str::to_owned)?;
        let recovery = cognition_recovery_diagnostic_projection(recovery, recovery_observed);
        let identity = app.state::<DesktopIdentityState>();
        if identity
            .authenticated_component_context()
            .map_err(|_| "agent.identity_unavailable".to_owned())?
            != Some(context)
            || identity
                .authenticated_workspace_database_context()
                .map_err(|_| "agent.identity_unavailable".to_owned())?
                != Some(database_context)
        {
            return Err("agent.identity_changed".to_owned());
        }
        Ok(json!({"schema_version": "1.0", "read_only": true,
            "formal_runtime": formal, "recovery_cache": recovery,
            "terminal_notices": terminal_notices}))
    })
    .await
    .map_err(|_| "agent.cognition_diagnostics_worker_failed".to_owned())?
}

fn xingshi_agent_owner_context(app: &AppHandle) -> Result<(String, String), String> {
    app.state::<DesktopIdentityState>()
        .authenticated_component_context()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .ok_or_else(|| "agent.authentication_required".to_owned())
}

fn require_unchanged_xingshi_agent_owner(
    app: &AppHandle,
    expected: &(String, String),
) -> Result<(), String> {
    if app
        .state::<DesktopIdentityState>()
        .authenticated_component_context()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .as_ref()
        != Some(expected)
    {
        return Err("agent.identity_changed".to_owned());
    }
    Ok(())
}

fn xingshi_command_data<T>(response: CommandResponseEnvelope<T>) -> Result<T, String> {
    match response.outcome {
        CommandOutcome::Succeeded { data } => Ok(data),
        CommandOutcome::Failed { error } => Err(error.code.clone()),
    }
}

async fn handle_beichen_runtime_status(app: &AppHandle) -> Result<Value, String> {
    let envelope = build_envelope(
        "beichen.runtime_status",
        crate::BeichenRuntimeStatusRequest {},
    )?;
    let scope = crate::capture_beichen_read_scope(
        &app.state::<DesktopIdentityState>(),
        &app.state::<DesktopModeState>(),
        &envelope,
        crate::BEICHEN_RUNTIME_STATUS_COMMAND,
    )
    .map_err(str::to_owned)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let response = crate::beichen_runtime_status(
            app.clone(),
            app.state::<DesktopIdentityState>(),
            app.state::<DesktopModeState>(),
            app.state::<DesktopBeichenState>(),
            envelope,
            &scope,
        )
        .map_err(str::to_owned)?;
        serde_json::to_value(xingshi_command_data(response)?)
            .map_err(|_| "agent.beichen_runtime_status_response_invalid".to_owned())
    })
    .await
    .map_err(|_| "agent.beichen_runtime_status_worker_failed".to_owned())?
}

async fn handle_beichen_conversation_send(
    app: &AppHandle,
    request: AgentBeichenConversationSendRequest,
) -> Result<Value, String> {
    let native_request = request.into_native_request();
    let request_id = native_request.request_id.clone();
    let envelope =
        build_envelope_with_command_id("beichen.conversation_send", &request_id, native_request)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let response = crate::accept_beichen_conversation(
            app.clone(),
            app.state::<DesktopIdentityState>(),
            app.state::<DesktopModeState>(),
            app.state::<DesktopBeichenState>(),
            app.state::<crate::workspace_directory::DesktopWorkspaceState>(),
            app.state::<yichen_transfer::ConversationAttachmentStore>(),
            app.state::<crate::beichen_conversation_inbox::ConversationTerminalInbox>(),
            false,
            envelope,
        )
        .map_err(str::to_owned)?;
        serde_json::to_value(xingshi_command_data(response)?)
            .map_err(|_| "agent.beichen_conversation_response_invalid".to_owned())
    })
    .await
    .map_err(|_| "agent.beichen_conversation_worker_failed".to_owned())?
}

async fn handle_beichen_conversation_session(
    app: &AppHandle,
    path: &str,
    body: &str,
) -> Result<Value, String> {
    use crate::beichen_conversation_sessions as sessions;
    let encoded = match path.rsplit('/').next() {
        Some("list") => {
            let request = parse_body::<yichen_contracts::ConversationSessionListRequestV1>(body)?;
            let response = sessions::beichen_conversation_session_list(
                app.clone(), build_envelope("beichen.conversation_session_list", request)?,
            ).await.map_err(str::to_owned)?;
            serde_json::to_value(xingshi_command_data(response)?)
        }
        Some("create") => {
            let request = parse_body::<yichen_contracts::ConversationSessionCreateRequestV1>(body)?;
            let response = sessions::beichen_conversation_session_create(
                app.clone(), build_envelope("beichen.conversation_session_create", request)?,
            ).await.map_err(str::to_owned)?;
            serde_json::to_value(xingshi_command_data(response)?)
        }
        Some("rename") => {
            let request = parse_body::<yichen_contracts::ConversationSessionRenameRequestV1>(body)?;
            let response = sessions::beichen_conversation_session_rename(
                app.clone(), build_envelope("beichen.conversation_session_rename", request)?,
            ).await.map_err(str::to_owned)?;
            serde_json::to_value(xingshi_command_data(response)?)
        }
        Some("close") => {
            let request = parse_body::<yichen_contracts::ConversationSessionCloseRequestV1>(body)?;
            let response = sessions::beichen_conversation_session_close(
                app.clone(), build_envelope("beichen.conversation_session_close", request)?,
            ).await.map_err(str::to_owned)?;
            serde_json::to_value(xingshi_command_data(response)?)
        }
        _ => return Err("agent.beichen_conversation_session_request_invalid".to_owned()),
    };
    encoded.map_err(|_| "agent.beichen_conversation_session_response_invalid".to_owned())
}

async fn handle_beichen_conversation_terminal_pull(
    app: &AppHandle,
    request: AgentBeichenConversationTerminalPullRequest,
) -> Result<Value, String> {
    if !valid_conversation_request_id(&request.request_id) {
        return Err("agent.beichen_conversation_request_invalid".to_owned());
    }
    let envelope = build_envelope(
        "beichen.conversation_terminal_pull",
        BeichenConversationTerminalPullRequest {},
    )?;
    let scope = crate::capture_beichen_read_scope(
        &app.state::<DesktopIdentityState>(),
        &app.state::<DesktopModeState>(),
        &envelope,
        crate::BEICHEN_CONVERSATION_TERMINAL_PULL_COMMAND,
    )
    .map_err(str::to_owned)?;
    let app = app.clone();
    let request_id = request.request_id;
    tauri::async_runtime::spawn_blocking(move || {
        let response = crate::beichen_conversation_terminal_pull_for_scope(
            app.state::<DesktopIdentityState>(),
            app.state::<DesktopModeState>(),
            app.state::<crate::beichen_conversation_inbox::ConversationTerminalInbox>(),
            envelope,
            &scope,
        )
        .map_err(str::to_owned)?;
        let deliveries = xingshi_command_data(response)?;
        let delivery = deliveries
            .deliveries
            .into_iter()
            .find(|delivery| delivery.delivery_id == request_id);
        Ok(json!({"request_id": request_id, "delivery": delivery}))
    })
    .await
    .map_err(|_| "agent.beichen_conversation_worker_failed".to_owned())?
}

async fn handle_beichen_conversation_terminal_ack(
    app: &AppHandle,
    request: AgentBeichenConversationTerminalAckRequest,
) -> Result<Value, String> {
    if !valid_conversation_request_id(&request.delivery_id) {
        return Err("agent.beichen_conversation_request_invalid".to_owned());
    }
    let envelope = build_envelope(
        "beichen.conversation_terminal_ack",
        BeichenConversationTerminalAckRequest {
            delivery_id: request.delivery_id,
        },
    )?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let response = crate::beichen_conversation_terminal_ack(
            app.clone(),
            app.state::<DesktopIdentityState>(),
            app.state::<DesktopModeState>(),
            app.state::<crate::beichen_conversation_inbox::ConversationTerminalInbox>(),
            envelope,
        )
        .map_err(str::to_owned)?;
        serde_json::to_value(xingshi_command_data(response)?)
            .map_err(|_| "agent.beichen_conversation_response_invalid".to_owned())
    })
    .await
    .map_err(|_| "agent.beichen_conversation_worker_failed".to_owned())?
}

async fn handle_desktop_exit_plan(app: &AppHandle) -> Result<Value, String> {
    authenticated_person_id(app)?;
    let envelope = build_envelope(
        crate::lifecycle::EXIT_PLAN_COMMAND,
        DesktopExitPlanRequest {},
    )?;
    let response = crate::desktop_exit_plan(app.clone(), envelope)
        .await
        .map_err(str::to_owned)?;
    serde_json::to_value(xingshi_command_data(response)?)
        .map_err(|_| "agent.desktop_exit_response_invalid".to_owned())
}

async fn handle_desktop_exit_confirm(
    app: &AppHandle,
    request: AgentDesktopExitConfirmRequest,
) -> Result<Value, String> {
    authenticated_person_id(app)?;
    let envelope = build_envelope(
        crate::lifecycle::EXIT_CONFIRM_COMMAND,
        DesktopExitConfirmRequest {
            confirmation: request.confirmation.into(),
        },
    )?;
    let app = app.clone();
    let response = crate::desktop_exit_confirm(app, envelope).await.map_err(str::to_owned)?;
    serde_json::to_value(xingshi_command_data(response)?)
        .map_err(|_| "agent.desktop_exit_response_invalid".to_owned())
}

async fn run_xingshi_formal_blocking<T, F>(operation: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    match tauri::async_runtime::spawn_blocking(operation).await {
        Ok(result) => result,
        Err(tauri::Error::JoinError(error)) if error.is_panic() => {
            Err("agent.xingshi_formal_worker_panicked".to_owned())
        }
        Err(_) => Err("agent.xingshi_formal_join_failed".to_owned()),
    }
}

async fn handle_xingshi_formal_run_once(
    app: &AppHandle,
    request: AgentXingshiFormalRunOnceRequest,
) -> Result<Value, String> {
    if !valid_conversation_request_id(&request.request_id) {
        return Err("agent.xingshi_formal_request_invalid".to_owned());
    }
    let app = app.clone();
    run_xingshi_formal_blocking(move || {
        let owner = xingshi_agent_owner_context(&app)?;
        let envelope = build_envelope_with_command_id(
            "xingshi.formal.run_once",
            &request.request_id,
            crate::xingshi_formal::XingshiFormalRunOnceRequest {
                task_kind: request.task_kind,
                period_key: request.period_key,
                source_selection: None,
            },
        )?;
        let response = crate::xingshi_formal::xingshi_formal_run_once(
            app.clone(),
            app.state::<DesktopIdentityState>(),
            app.state::<DesktopModeState>(),
            app.state::<crate::xingshi_formal::DesktopXingshiFormalState>(),
            envelope,
        )
        .map_err(str::to_owned)?;
        let result = xingshi_command_data(response)?;
        require_unchanged_xingshi_agent_owner(&app, &owner)?;
        serde_json::to_value(result).map_err(|_| "agent.xingshi_formal_response_invalid".to_owned())
    })
    .await
}

async fn handle_xingshi_formal_get(
    app: &AppHandle,
    query: AgentXingshiFormalRunQuery,
) -> Result<Value, String> {
    let app = app.clone();
    run_xingshi_formal_blocking(move || {
        let owner = xingshi_agent_owner_context(&app)?;
        let response = crate::xingshi_formal::xingshi_formal_get(
            app.clone(),
            app.state::<DesktopIdentityState>(),
            app.state::<crate::xingshi_formal::DesktopXingshiFormalState>(),
            build_envelope(
                "xingshi.formal.get",
                crate::xingshi_formal::XingshiFormalGetRequest {
                    run_id: query.run_id,
                },
            )?,
        )
        .map_err(str::to_owned)?;
        let result = xingshi_command_data(response)?;
        require_unchanged_xingshi_agent_owner(&app, &owner)?;
        serde_json::to_value(result).map_err(|_| "agent.xingshi_formal_response_invalid".to_owned())
    })
    .await
}

async fn handle_xingshi_formal_notebook_read(app: &AppHandle) -> Result<Value, String> {
    let app = app.clone();
    run_xingshi_formal_blocking(move || {
        let owner = xingshi_agent_owner_context(&app)?;
        let response = crate::xingshi_formal::xingshi_formal_notebook_read(
            app.clone(),
            app.state::<DesktopIdentityState>(),
            app.state::<crate::xingshi_formal::DesktopXingshiFormalState>(),
            build_envelope(
                "xingshi.formal.notebook.read",
                crate::xingshi_formal::XingshiFormalNotebookReadRequest {},
            )?,
        ).map_err(str::to_owned)?;
        let result = xingshi_command_data(response)?;
        require_unchanged_xingshi_agent_owner(&app, &owner)?;
        Ok(json!({"schema_version": 1, "read_only": true,
            "owner_person_id": owner.0, "workspace_id": owner.1, "notebook": result}))
    }).await
}

async fn handle_xingshi_business_mutation_receipt(
    app: &AppHandle,
    query: AgentXingshiBusinessMutationReceiptQuery,
) -> Result<Value, String> {
    if query.mutation_id.is_empty() || query.mutation_id.len() > 160
        || !query.mutation_id.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphanumeric() || (index > 0 && b"._:/-".contains(&byte))
        })
    {
        return Err("agent.xingshi_formal_request_invalid".to_owned());
    }
    let app = app.clone();
    run_xingshi_formal_blocking(move || {
        let owner = xingshi_agent_owner_context(&app)?;
        let state = app.state::<crate::xingshi_formal::DesktopXingshiFormalState>();
        let _operation = state.begin_online_operation().map_err(str::to_owned)?;
        let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &owner.0)
            .map_err(str::to_owned)?;
        let access = crate::xingshi_formal::external_access::require(&app, &owner.0, &workspace_id)
            .map_err(str::to_owned)?;
        let beichen = app.state::<DesktopBeichenState>();
        beichen.ensure_person_ready(&owner.0).map_err(str::to_owned)?;
        let postgres = app.state::<crate::postgres::DesktopPostgresState>();
        if postgres.active_workspace_database_key().map_err(str::to_owned)?.as_deref() != Some(workspace_id.as_str()) {
            return Err("agent.identity_changed".to_owned());
        }
        let receipt = postgres.xingshi_formal_if_initialized().map_err(str::to_owned)?
            .get_business_mutation_receipt(&workspace_id, &query.mutation_id)
            .map_err(|_| "agent.xingshi_business_mutation_receipt_read_failed".to_owned())?;
        beichen.ensure_person_ready(&owner.0).map_err(str::to_owned)?;
        access.recheck(&app).map_err(str::to_owned)?;
        require_unchanged_xingshi_agent_owner(&app, &owner)?;
        if postgres.active_workspace_database_key().map_err(str::to_owned)?.as_deref() != Some(workspace_id.as_str()) {
            return Err("agent.identity_changed".to_owned());
        }
        Ok(json!({"schema_version": 1, "read_only": true,
            "owner_person_id": owner.0, "workspace_id": workspace_id,
            "lookup_status": if receipt.is_some() { "found" } else { "not_found" },
            "receipt": receipt}))
    }).await
}

async fn handle_xingshi_formal_failure_diagnostic(
    app: &AppHandle,
    query: AgentXingshiFormalFailureDiagnosticQuery,
) -> Result<Value, String> {
    let owner = xingshi_agent_owner_context(app)?;
    let snapshot = serde_json::from_value::<crate::xingshi_formal::XingshiFormalGetResult>(
        handle_xingshi_formal_get(
            app,
            AgentXingshiFormalRunQuery {
                run_id: query.run_id.clone(),
            },
        )
        .await?,
    )
    .map_err(|_| "agent.xingshi_formal_response_invalid".to_owned())?;
    require_unchanged_xingshi_agent_owner(app, &owner)?;

    if !query.include_typed_terminal {
        return project_xingshi_formal_failure_diagnostic(snapshot, &owner.0, None, None);
    }

    let app_for_diagnostic = app.clone();
    let expected_owner = owner.clone();
    let diagnostic_result = run_xingshi_formal_blocking(move || {
        require_unchanged_xingshi_agent_owner(&app_for_diagnostic, &expected_owner)?;
        let result =
            crate::xingshi_formal::xingshi_formal_failure_diagnostic_for_authenticated_owner(
                &app_for_diagnostic,
                &query.run_id,
            )
            .map_err(str::to_owned)?;
        require_unchanged_xingshi_agent_owner(&app_for_diagnostic, &expected_owner)?;
        Ok(result)
    })
    .await;
    require_unchanged_xingshi_agent_owner(app, &owner)?;
    match diagnostic_result {
        Ok(diagnostic) => {
            project_xingshi_formal_failure_diagnostic(snapshot, &owner.0, Some(diagnostic), None)
        }
        Err(error) if xingshi_formal_failure_diagnostic_scope_error(&error) => Err(error),
        Err(error) => project_xingshi_formal_failure_diagnostic(
            snapshot,
            &owner.0,
            None,
            Some(stable_agent_error_code(&error).to_owned()),
        ),
    }
}

fn xingshi_formal_failure_diagnostic_scope_error(error: &str) -> bool {
    matches!(
        error,
        "agent.identity_changed"
            | "agent.identity_unavailable"
            | "agent.authentication_required"
            | "identity.authentication_required"
            | "identity.session_changed"
            | "resource.manager_session_interrupted"
    )
}

fn formal_diagnostic_read_failure(error: &str) -> (&'static str, &'static str) {
    match error {
        "xingshi.formal_failure_diagnostic_not_applicable" => ("formal_run", "model_failure_not_applicable"),
        "xingshi.formal_failure_diagnostic_admission_unavailable" => ("admission", "operation_unavailable"),
        "xingshi.formal_failure_diagnostic_store_unavailable" => ("formal_store", "store_unavailable"),
        "xingshi.formal_failure_diagnostic_run_read_failed" => ("formal_run", "run_read_failed"),
        "xingshi.formal_failure_diagnostic_run_not_found" => ("formal_run", "run_not_found"),
        "xingshi.formal_failure_diagnostic_queue_unavailable"
        | "xingshi.formal_failure_diagnostic_queue_read_failed" => ("queue", "queue_read_failed"),
        "xingshi.formal_failure_diagnostic_queue_binding_invalid" => ("queue", "owner_binding_invalid"),
        "xingshi.formal_failure_diagnostic_checkpoint_invalid" => ("checkpoint", "checkpoint_invalid"),
        "xingshi.formal_failure_diagnostic_checkpoint_unavailable" => ("checkpoint", "checkpoint_unavailable"),
        "xingshi.formal_failure_diagnostic_no_model_ticket" => ("model_ticket", "no_model_ticket"),
        "xingshi.formal_failure_diagnostic_unavailable" => ("model_ticket", "ticket_binding_unavailable"),
        "xingshi.formal_failure_diagnostic_sidecar_rpc_failed" => ("sidecar_rpc", "sidecar_rpc_failed"),
        "xingshi.formal_failure_diagnostic_sidecar_busy" | "beichen.read_diagnostics_busy" => ("sidecar_rpc", "sidecar_busy"),
        "xingshi.formal_failure_diagnostic_sidecar_not_ready" => ("sidecar_rpc", "sidecar_not_ready"),
        "xingshi.formal_failure_diagnostic_projection_invalid" => ("sidecar_projection", "projection_invalid"),
        _ => ("unknown", "diagnostic_read_failed"),
    }
}

fn project_xingshi_formal_error(error: &ErrorEnvelope) -> Result<Value, String> {
    error
        .validate()
        .map_err(|_| "agent.xingshi_formal_response_invalid".to_owned())?;
    let mut projection = serde_json::to_value(error)
        .map_err(|_| "agent.xingshi_formal_response_invalid".to_owned())?;
    projection
        .as_object_mut()
        .ok_or_else(|| "agent.xingshi_formal_response_invalid".to_owned())?
        .remove("trace_id");
    Ok(projection)
}

fn project_xingshi_formal_failure_diagnostic(
    snapshot: crate::xingshi_formal::XingshiFormalGetResult,
    expected_person_id: &str,
    diagnostic: Option<crate::xingshi_formal::XingshiFormalFailureDiagnosticProjection>,
    diagnostic_read_error_code: Option<String>,
) -> Result<Value, String> {
    let run = snapshot.run;
    let job = snapshot.job;
    if job.as_ref().is_some_and(|job| {
        job.job_id != run.job_id
            || job.workspace_id != run.workspace_id
            || job.created_by != expected_person_id
            || !job.job_type.starts_with("xingshi.formal.")
    }) {
        return Err("agent.xingshi_formal_response_invalid".to_owned());
    }
    let step = job.as_ref().and_then(|job| {
        job.current_step_id
            .as_ref()
            .and_then(|id| job.steps.iter().find(|step| &step.step_id == id))
            .or_else(|| {
                job.steps
                    .iter()
                    .rev()
                    .find(|step| step.state == yichen_contracts::JobStepState::Failed)
            })
    });
    let queue_error = job
        .as_ref()
        .and_then(|job| job.error.as_ref())
        .map(project_xingshi_formal_error)
        .transpose()?;
    let step_error = step
        .and_then(|step| step.error.as_ref())
        .map(project_xingshi_formal_error)
        .transpose()?;
    let queue_unavailable_reason = job.is_none().then_some("queue_job_not_found");
    let step_unavailable_reason = step.is_none().then_some(if job.is_some() {
        "formal_step_not_observed"
    } else {
        "queue_job_not_found"
    });
    let run_error_unavailable_reason = run
        .error_code
        .is_none()
        .then_some("run_error_code_not_recorded");
    let queue_error_unavailable_reason = queue_error.is_none().then_some(if job.is_some() {
        "queue_error_not_recorded"
    } else {
        "queue_job_not_found"
    });
    let step_error_unavailable_reason = step_error.is_none().then_some(if step.is_some() {
        "step_error_not_recorded"
    } else {
        "formal_step_not_observed"
    });
    let (
        beichen_status,
        outer_error_code,
        typed_terminal,
        legacy_terminal_error_code,
        detail_source,
        diagnostic_snapshot_relation,
        typed_terminal_read_state,
        typed_terminal_read_stage,
        typed_terminal_unavailable_reason,
        typed_terminal_read_error_code,
    ) = match (diagnostic, diagnostic_read_error_code) {
        (Some(diagnostic), None) => {
            let not_applicable = diagnostic.detail_source == "not_applicable";
            let reason = if diagnostic.typed_terminal.is_some() {
                None
            } else {
                Some(match diagnostic.detail_source.as_str() {
                    "legacy_runner_prefix_v1" => {
                        "typed_terminal_not_captured_legacy_code_available"
                    }
                    "legacy_untyped_unavailable" => "typed_terminal_not_captured",
                    "not_applicable" => "model_failure_not_applicable",
                    _ => "typed_terminal_unavailable",
                })
            };
            (
                Some(diagnostic.beichen_status),
                diagnostic.outer_error_code,
                diagnostic.typed_terminal,
                diagnostic.legacy_terminal_error_code,
                Some(diagnostic.detail_source),
                "same_owner_non_atomic_reads",
                if not_applicable { "not_applicable" } else { "read" },
                "sidecar_projection",
                reason,
                None,
            )
        }
        (None, Some(error_code)) => {
            let (stage, reason) = formal_diagnostic_read_failure(&error_code);
            let not_applicable = matches!(reason, "no_model_ticket" | "model_failure_not_applicable");
            (
                None,
                None,
                None,
                None,
                not_applicable.then(|| "not_applicable".to_owned()),
                "same_owner_non_atomic_reads",
                if not_applicable { "not_applicable" } else { "unavailable" },
                stage,
                Some(reason),
                (!not_applicable).then_some(error_code),
            )
        }
        (None, None) => (
            None,
            None,
            None,
            None,
            None,
            "not_read",
            "not_read",
            "not_read",
            Some("sidecar_read_skipped_to_avoid_in_process_reentry"),
            None,
        ),
        (Some(_), Some(_)) => return Err("agent.xingshi_formal_response_invalid".to_owned()),
    };
    serde_json::to_value(AgentXingshiFormalFailureDiagnosticResult {
        schema_version: 1,
        read_only: true,
        formal_run_id: run.run_id,
        queue_job_id: run.job_id,
        run_revision: run.revision,
        queue_revision: job.as_ref().map(|job| job.revision),
        queue_unavailable_reason,
        run_status: run.status,
        queue_state: job.as_ref().map(|job| job.state),
        step_id: step.map(|step| step.step_id.clone()),
        operation: step.map(|step| step.operation.clone()),
        formal_attempt: step.map(|step| step.attempt),
        max_attempts: step.map(|step| step.max_attempts),
        step_unavailable_reason,
        run_error_code: run.error_code,
        run_error_unavailable_reason,
        queue_error,
        queue_error_unavailable_reason,
        step_error,
        step_error_unavailable_reason,
        beichen_status,
        outer_error_code,
        typed_terminal,
        legacy_terminal_error_code,
        detail_source,
        diagnostic_snapshot_relation,
        typed_terminal_read_state,
        typed_terminal_read_stage,
        typed_terminal_unavailable_reason,
        typed_terminal_read_error_code,
        cognition_chain: None,
        cognition_chain_unavailable_reason: "not_captured_by_formal_failure_diagnostic",
    })
    .map_err(|_| "agent.xingshi_formal_response_invalid".to_owned())
}

async fn handle_xingshi_organizer_schedule_status(app: &AppHandle) -> Result<Value, String> {
    let app = app.clone();
    run_xingshi_formal_blocking(move || {
        let owner = xingshi_agent_owner_context(&app)?;
        let response = crate::xingshi_formal::xingshi_organizer_schedule_status(
            app.clone(),
            app.state::<DesktopIdentityState>(),
            app.state::<crate::xingshi_formal::DesktopXingshiFormalState>(),
            build_envelope(
                "xingshi.organizer.schedule.status",
                crate::xingshi_formal::XingshiFormalEmptyRequest {},
            )?,
        )
        .map_err(str::to_owned)?;
        let result = xingshi_command_data(response)?;
        require_unchanged_xingshi_agent_owner(&app, &owner)?;
        serde_json::to_value(result).map_err(|_| "agent.xingshi_formal_response_invalid".to_owned())
    })
    .await
}

async fn handle_xingshi_formal_integrity(
    app: &AppHandle,
    query: AgentXingshiFormalRunQuery,
) -> Result<Value, String> {
    let app = app.clone();
    run_xingshi_formal_blocking(move || {
        let owner = xingshi_agent_owner_context(&app)?;
        let result = crate::xingshi_formal::xingshi_formal_integrity_for_authenticated_owner(
            &app,
            &query.run_id,
        )
        .map_err(str::to_owned)?;
        require_unchanged_xingshi_agent_owner(&app, &owner)?;
        serde_json::to_value(result).map_err(|_| "agent.xingshi_formal_response_invalid".to_owned())
    })
    .await
}

async fn handle_audit_archive(app: &AppHandle, request: crate::xingshi_formal::AuditArchiveCommand) -> Result<Value, String> {
    let app = app.clone();
    run_xingshi_formal_blocking(move || {
        let owner = xingshi_agent_owner_context(&app)?;
        let result = crate::xingshi_formal::audit_archive_for_authenticated_owner(&app, request).map_err(str::to_owned)?;
        require_unchanged_xingshi_agent_owner(&app, &owner)?;
        Ok(result)
    }).await
}

async fn handle_xingshi_m01_watermark(app: &AppHandle) -> Result<Value, String> {
    let app = app.clone();
    run_xingshi_formal_blocking(move || {
        let owner = xingshi_agent_owner_context(&app)?;
        let result = crate::xingshi_formal::xingshi_m01_watermark_for_authenticated_owner(&app)
            .map_err(str::to_owned)?;
        require_unchanged_xingshi_agent_owner(&app, &owner)?;
        serde_json::to_value(result).map_err(|_| "agent.xingshi_formal_response_invalid".to_owned())
    })
    .await
}

async fn handle_xingshi_formal_business_query(
    app: &AppHandle,
    request: AgentXingshiFormalBusinessQueryRequest,
) -> Result<Value, String> {
    if !valid_agent_xingshi_formal_business_query(&request) {
        return Err("agent.xingshi_formal_request_invalid".to_owned());
    }
    let app = app.clone();
    run_xingshi_formal_blocking(move || {
        let owner = xingshi_agent_owner_context(&app)?;
        let response = crate::xingshi_formal::xingshi_formal_business_query(
            app.clone(),
            app.state::<DesktopIdentityState>(),
            app.state::<crate::xingshi_formal::DesktopXingshiFormalState>(),
            build_envelope(
                "xingshi.formal.business.query",
                crate::xingshi_formal::XingshiBusinessQueryRequest {
                    dataset: request.dataset,
                    query_text: request.query_text,
                    organization_id: None,
                    activity_scope: None,
                    limit: request.limit,
                    offset: request.offset,
                    max_output_bytes: request.max_output_bytes,
                },
            )?,
        )
        .map_err(str::to_owned)?;
        let result = xingshi_command_data(response)?;
        require_unchanged_xingshi_agent_owner(&app, &owner)?;
        serde_json::to_value(result).map_err(|_| "agent.xingshi_formal_response_invalid".to_owned())
    })
    .await
}

fn cognition_diagnostic_unavailable(code: &str) -> Value {
    json!({"status": "unavailable", "observed_at_unix_ms": null,
        "error_code": if valid_safe_diagnostic_error_code(code) { code }
            else { "agent.cognition_diagnostics_unavailable" }})
}

fn cognition_formal_diagnostic_projection(
    result: Result<crate::xingshi_formal::XingshiFormalHealth, &'static str>,
    observed: u64,
) -> Value {
    let health = match result {
        Ok(health) => health,
        Err(code) => return cognition_diagnostic_unavailable(code),
    };
    let fresh = health.scheduler_alive;
    let known = |value: bool| fresh.then_some(value);
    let count = |value: u64| fresh.then_some(value);
    let code = |value: Option<String>| {
        value.map(|code| {
            if valid_safe_diagnostic_error_code(&code) {
                code
            } else {
                "agent.cognition_diagnostic_detail_redacted".to_owned()
            }
        })
    };
    // Runtime counters are supervisor snapshots, not live database queries.
    // A stale heartbeat cannot establish current readiness or zero work.
    json!({"status": if fresh { "observed" } else { "stale" },
        "observed_at_unix_ms": observed, "source": "bound_supervisor_snapshot",
        "scheduler_alive": health.scheduler_alive,
        "runtime_ready": known(health.runtime_ready), "worker_alive": known(health.worker_alive),
        "postgres_ready": known(health.postgres_ready),
        "beichen_analysis_ready": known(health.beichen_analysis_ready),
        "backup_ready": known(health.backup_ready), "analysis_tasks_ready": known(health.analysis_tasks_ready),
        "pending_runs": count(health.pending_runs), "running_runs": count(health.running_runs),
        "blocked_runs": count(health.blocked_runs), "failed_runs": count(health.failed_runs),
        "last_heartbeat_unix_ms": health.last_heartbeat_unix_ms,
        "last_worker_heartbeat_unix_ms": health.last_worker_heartbeat_unix_ms,
        "last_success_unix_ms": health.last_success_unix_ms,
        "settings_revision": health.settings_revision,
        "last_error_code": code(health.last_error_code), "blocked_reason": code(health.blocked_reason),
        "retrieval_mode": "lexical_fallback", "retrieval_degraded": true})
}

fn cognition_recovery_diagnostic_projection(result: Result<Value, String>, observed: u64) -> Value {
    let value = match result {
        Ok(value) => value,
        Err(code) => return cognition_diagnostic_unavailable(&code),
    };
    let state = value.get("state").and_then(Value::as_str);
    let active = value.get("active").and_then(Value::as_bool);
    if value.get("contract").and_then(Value::as_str) != Some("beichen.cognition-recovery-cache.v1")
        || !matches!(
            (state, active),
            (Some("inactive"), Some(false)) | (Some("active" | "draining"), Some(true))
        )
    {
        return cognition_diagnostic_unavailable("agent.cognition_cache_response_invalid");
    }
    let mut safe = json!({"status": "observed", "observed_at_unix_ms": observed,
        "source": "bound_sidecar_cache_status", "state": state, "active": active});
    for key in [
        "watermark",
        "pending_entry_count",
        "confirmed_entry_count",
        "unlinked_entry_count",
        "confirmed_through_sequence",
        "replay_resume_after_sequence",
    ] {
        let Some(number) = value.get(key).and_then(Value::as_u64) else {
            return cognition_diagnostic_unavailable("agent.cognition_cache_response_invalid");
        };
        safe[key] = json!(number);
    }
    safe
}

async fn handle_conversation_diagnostics(
    app: &AppHandle,
    query: ConversationDiagnosticsQuery,
) -> Result<Value, String> {
    if !valid_conversation_request_id(&query.request_id)
        || !matches!(query.flow.as_str(), "message" | "interaction")
    {
        return Err("agent.conversation_diagnostics_request_invalid".to_owned());
    }
    let person_id = authenticated_person_id(app)?;
    let workspace_id = app
        .state::<DesktopIdentityState>()
        .authenticated_workspace_id()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .ok_or_else(|| "agent.authentication_required".to_owned())?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let trace = build_trace_context()?;
        let result = app
            .state::<DesktopBeichenState>()
            .conversation_diagnostics(
                &trace,
                &person_id,
                &workspace_id,
                &query.request_id,
                &query.flow,
                &std::sync::atomic::AtomicBool::new(false),
            )
            .map_err(str::to_owned)?;
        let current_person_id = authenticated_person_id(&app)?;
        let current_workspace_id = app
            .state::<DesktopIdentityState>()
            .authenticated_workspace_id()
            .map_err(|_| "agent.identity_unavailable".to_owned())?
            .ok_or_else(|| "agent.authentication_required".to_owned())?;
        if current_person_id != person_id || current_workspace_id != workspace_id {
            return Err("agent.identity_changed".to_owned());
        }
        redacted_conversation_diagnostics(&result, &query.flow).map_err(|reason| {
            const INVALID: &str = "agent.conversation_diagnostics_response_invalid";
            if let Some(log) = crate::diagnostics::support_log::process_log() {
                log.record_beichen_observation(INVALID, reason, Some(&trace.trace_id));
            }
            INVALID.to_owned()
        })
    })
    .await
    .map_err(|_| "agent.conversation_diagnostics_worker_failed".to_owned())?
}

async fn handle_conversation_trace(
    app: &AppHandle,
    query: conversation_trace::Query,
) -> Result<Value, String> {
    if !query.valid() {
        return Err("agent.conversation_trace_request_invalid".to_owned());
    }
    let person_id = authenticated_person_id(app)?;
    let workspace_id = app.state::<DesktopIdentityState>()
        .authenticated_workspace_id()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .ok_or_else(|| "agent.authentication_required".to_owned())?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = app.state::<DesktopBeichenState>().conversation_trace(
            &build_trace_context()?, &person_id, &workspace_id, &query.request_id,
            &query.flow, &query.category, query.cursor.as_deref(),
            &std::sync::atomic::AtomicBool::new(false),
        ).map_err(str::to_owned)?;
        if authenticated_person_id(&app)? != person_id
            || app.state::<DesktopIdentityState>().authenticated_workspace_id()
                .map_err(|_| "agent.identity_unavailable".to_owned())?.as_deref() != Some(workspace_id.as_str())
        {
            return Err("agent.identity_changed".to_owned());
        }
        conversation_trace::redacted(&result, &query)
    }).await.map_err(|_| "agent.conversation_diagnostics_worker_failed".to_owned())?
}

fn valid_conversation_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphanumeric() || (index > 0 && matches!(byte, b'.' | b'_' | b':' | b'-'))
        })
}

fn handle_network_update_timing(
    app: &AppHandle,
    query: Option<crate::interconnect_network_timing::NetworkTimingReadRequest>,
) -> Result<Value, String> {
    if query.as_ref().is_some_and(|query| {
        !crate::interconnect_network_timing::valid_network_timing_command_id(&query.command_id)
    }) {
        return Err("agent.network_timing_request_invalid".to_owned());
    }
    let person_id = authenticated_person_id(app)?;
    let identity = app.state::<DesktopIdentityState>();
    let workspace_id = identity
        .authenticated_workspace_id()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .ok_or_else(|| "agent.authentication_required".to_owned())?;
    let network = app.state::<crate::interconnect_network::DesktopInterconnectNetworkState>();
    let snapshot = match query {
        Some(query) => network
            .timing()
            .read(&person_id, &workspace_id, &query.command_id),
        None => network.timing().arm(&person_id, &workspace_id),
    }
    .map_err(str::to_owned)?;
    if authenticated_person_id(app)? != person_id
        || identity
            .authenticated_workspace_id()
            .map_err(|_| "agent.identity_unavailable".to_owned())?
            .as_deref()
            != Some(workspace_id.as_str())
    {
        return Err("agent.identity_changed".to_owned());
    }
    serde_json::to_value(snapshot).map_err(|_| "agent.network_timing_response_invalid".to_owned())
}

fn redacted_conversation_diagnostics(value: &Value, flow: &str) -> Result<Value, &'static str> {
    let projection: ConversationDiagnosticsProjection =
        serde_json::from_value(value.clone()).map_err(|_| "projection_schema")?;
    if projection.schema_version != 2
        || projection.flow != flow
        || projection.source.generation_policy != "historical_same_owner"
        || projection.trace.record_limit != 128
        || projection.trace.records_read > 128
        || projection.trace.tool_records_returned > 32
        || projection.tools.len() > 32
    {
        return Err("header_invariant");
    }
    if projection.browser_lifecycle.len() > projection.tools.len() {
        return Err("browser_invariant");
    }
    match projection.lookup_status.as_str() {
        "not_found"
            if projection.run_id.is_none()
                && projection.run_status.is_none()
                && projection.failure.is_none()
                && projection.source.adapter_status == "unavailable"
                && projection.source.instance_status == "unavailable"
                && projection.source.stored_worker_generation.is_none()
                && projection.source.current_worker_generation.is_none()
                && projection.source.generation_match.is_none()
                && projection.trace.read_status == "unavailable"
                && projection.trace.truncated.is_none()
                && projection.trace.tool_records_truncated.is_none()
                && projection.tools.is_empty()
                && projection.browser_lifecycle.is_empty() => {}
        "found"
            if projection
                .run_id
                .as_deref()
                .is_some_and(valid_safe_diagnostic_identifier)
                && projection
                    .run_status
                    .as_deref()
                    .is_some_and(valid_safe_diagnostic_token)
                && projection.source.adapter_status == "matched"
                && projection.source.instance_status == "matched"
                && projection.source.stored_worker_generation.is_some()
                && projection.source.current_worker_generation.is_some()
                && projection.source.generation_match.is_some()
                && projection.trace.read_status == "available"
                && projection.trace.truncated.is_some()
                && projection.trace.tool_records_truncated.is_some() => {}
        _ => return Err("lookup_invariant"),
    }
    if let Some(failure) = &projection.failure {
        let terminal = matches!(
            projection.run_status.as_deref(),
            Some("failed" | "timed_out")
        );
        let valid_exception_stage = matches!(
            failure.stage,
            Some(
                ConversationDiagnosticsFailureStage::RunProcessorFailed
                    | ConversationDiagnosticsFailureStage::AgentRunnerFailed
            )
        );
        let workbench_send_unknown_stage = failure.stage
            == Some(ConversationDiagnosticsFailureStage::AgentWorkbenchSendOutcomeUnknown);
        let processor_stage =
            failure.stage == Some(ConversationDiagnosticsFailureStage::RunProcessorFailed);
        let expects_structured_cause = workbench_send_unknown_stage
            || (processor_stage && failure.failure_code.as_deref() == Some("HUB-PROCESSOR-FAILED"));
        let gap_consistent = match failure.root_cause_gap {
            Some(ConversationDiagnosticsRootCauseGap::FailureCodeUnavailable) => {
                failure.failure_code.is_none()
            }
            Some(ConversationDiagnosticsRootCauseGap::FailureStageUnavailable) => {
                failure.failure_code.is_some() && failure.stage.is_none()
            }
            Some(ConversationDiagnosticsRootCauseGap::StructuredRootCauseUnavailable) => {
                expects_structured_cause
            }
            None => {
                failure.failure_code.is_some()
                    && failure.stage.is_some()
                    && !(expects_structured_cause && failure.diagnostic_code.is_none())
            }
        };
        let origin_consistent = if processor_stage {
            matches!(
                (&failure.origin, failure.origin_gap),
                (Some(_), None)
                    | (
                        None,
                        Some(ConversationDiagnosticsOriginGap::FirstPartyOriginUnavailable)
                    )
            ) || (failure.origin.is_none()
                && failure.origin_gap.is_none()
                && failure.diagnostic_code.is_none()
                && failure.component.is_none()
                && failure.structured_stage.is_none()
                && failure.diagnostic_stack_fingerprint.is_none())
        } else {
            failure.origin.is_none()
                && failure.origin_gap.is_none()
                && failure.diagnostic_code.is_none()
                && failure.component.is_none()
                && failure.structured_stage.is_none()
                && failure.diagnostic_stack_fingerprint.is_none()
        };
        if !terminal
            || (workbench_send_unknown_stage && projection.run_status.as_deref() != Some("failed"))
            || failure.failure_record_count > projection.trace.records_read
            || projection.trace.truncated != Some(failure.truncated)
            || (failure.stage.is_some() && failure.failure_record_count == 0)
            || failure
                .failure_code
                .as_deref()
                .is_some_and(|value| !valid_safe_diagnostic_error_code(value))
            || failure
                .exception_type
                .as_deref()
                .is_some_and(|value| !valid_safe_diagnostic_exception_type(value))
            || (failure.exception_type.is_some() && !valid_exception_stage)
            || failure
                .diagnostic_code
                .as_deref()
                .is_some_and(|value| !valid_safe_diagnostic_error_code(value))
            || failure
                .component
                .as_deref()
                .is_some_and(|value| !valid_safe_diagnostic_component(value))
            || failure
                .structured_stage
                .as_deref()
                .is_some_and(|value| !valid_safe_diagnostic_error_code(value))
            || failure
                .diagnostic_stack_fingerprint
                .as_deref()
                .is_some_and(|value| !valid_lower_hex_64(value))
            || failure.origin.as_ref().is_some_and(|origin| {
                !valid_safe_diagnostic_module_basename(&origin.module_basename)
                    || !valid_safe_diagnostic_exception_type(&origin.function)
                    || origin.line == 0
            })
            || !origin_consistent
            || ((failure.truncated || failure.root_cause_gap.is_some()) && !failure.incomplete)
            || !gap_consistent
        {
            return Err("failure_invariant");
        }
    }
    for tool in &projection.tools {
        if tool.attempt_ordinal == 0
            || tool.request_record_count > 128
            || tool.result_record_count > 128
            || tool
                .tool_name
                .as_deref()
                .is_some_and(|value| !valid_safe_diagnostic_identifier(value))
            || tool
                .tool_id
                .as_deref()
                .is_some_and(|value| !valid_safe_diagnostic_identifier(value))
            || tool
                .result_status
                .as_deref()
                .is_some_and(|value| !valid_safe_diagnostic_token(value))
            || tool
                .error_code
                .as_deref()
                .is_some_and(|value| !valid_safe_diagnostic_error_code(value))
            || tool.safe_field_paths.len() > 8
            || tool
                .safe_field_paths
                .iter()
                .any(|path| !valid_safe_diagnostic_field_path(path))
        {
            return Err("tools_invariant");
        }
    }
    let mut browser_attempts = std::collections::HashSet::new();
    for lifecycle in &projection.browser_lifecycle {
        let expected_tool = match lifecycle.operation {
            ConversationBrowserOperation::Acquire => "browser.service.browser_acquire",
            ConversationBrowserOperation::Release => "browser.service.browser_release",
        };
        let tool = projection.tools.iter().find(|tool| {
            tool.attempt_ordinal == lifecycle.attempt_ordinal
                && tool.tool_name.as_deref() == Some("yichen_invoke_tool")
                && tool.tool_id.as_deref() == Some(expected_tool)
        });
        let Some(tool) = tool else {
            return Err("browser_invariant");
        };
        if !browser_attempts.insert(lifecycle.attempt_ordinal)
            || (lifecycle.service_disposition.is_some()
                && tool.result_status.as_deref() != Some("succeeded"))
            || (lifecycle.cleanup_disposition.is_none()
                && lifecycle.cleanup_matches_request.is_some())
        {
            return Err("browser_invariant");
        }
        match lifecycle.operation {
            ConversationBrowserOperation::Acquire => {
                if lifecycle.request_lease_type != DiagnosticJsonType::NotApplicable
                    || lifecycle.request_generation_type != DiagnosticJsonType::NotApplicable
                    || lifecycle.same_observed_acquire.is_some()
                    || lifecycle.cleanup_disposition.is_some()
                    || lifecycle.cleanup_matches_request.is_some()
                    || (lifecycle.service_disposition
                        == Some(yichen_contracts::BrowserServiceDisposition::Succeeded)
                        && lifecycle.returned_generation_type != DiagnosticJsonType::Integer)
                {
                    return Err("browser_invariant");
                }
            }
            ConversationBrowserOperation::Release => {
                if lifecycle.returned_generation_type != DiagnosticJsonType::NotApplicable {
                    return Err("browser_invariant");
                }
                use yichen_contracts::{
                    BrowserServiceCleanupDisposition as Cleanup,
                    BrowserServiceDisposition as Disposition,
                };
                let valid_request = lifecycle.request_lease_type == DiagnosticJsonType::Object
                    && lifecycle.request_generation_type == DiagnosticJsonType::Integer;
                if lifecycle.same_observed_acquire.is_some() && !valid_request {
                    return Err("browser_invariant");
                }
                if let Some(disposition) = lifecycle.service_disposition {
                    let requires_cleanup = matches!(
                        disposition,
                        Disposition::Succeeded | Disposition::OutcomeUnknown
                    );
                    if requires_cleanup {
                        let consistent = matches!(
                            (disposition, lifecycle.cleanup_disposition),
                            (
                                Disposition::Succeeded,
                                Some(Cleanup::Released | Cleanup::AlreadyReleased)
                            ) | (Disposition::OutcomeUnknown, Some(Cleanup::OutcomeUnknown))
                        );
                        if !consistent
                            || lifecycle.cleanup_matches_request != Some(true)
                            || !valid_request
                        {
                            return Err("browser_invariant");
                        }
                    } else if lifecycle.cleanup_disposition.is_some() {
                        return Err("browser_invariant");
                    }
                }
            }
        }
    }
    if !conversation_diagnostics_b3::valid(&projection) {
        return Err("b3_invariant");
    }
    serde_json::to_value(projection).map_err(|_| "projection_serialize")
}

fn valid_safe_diagnostic_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

fn valid_safe_diagnostic_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn valid_safe_diagnostic_error_code(value: &str) -> bool {
    if value.is_empty() || value.len() > 128 {
        return false;
    }
    let lowercase_dotted = value.split('.').count() >= 2
        && value.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        });
    let hub_hyphenated = value.starts_with("HUB-")
        && value.split('-').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        });
    lowercase_dotted || hub_hyphenated
}

fn valid_safe_diagnostic_exception_type(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().enumerate().all(|(index, byte)| {
            if index == 0 {
                byte.is_ascii_alphabetic() || byte == b'_'
            } else {
                byte.is_ascii_alphanumeric() || byte == b'_'
            }
        })
}

fn valid_safe_diagnostic_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphanumeric() || (index > 0 && matches!(byte, b'.' | b'_' | b'-'))
        })
}

fn valid_safe_diagnostic_module_basename(value: &str) -> bool {
    let Some(stem) = value.strip_suffix(".py") else {
        return false;
    };
    !stem.is_empty()
        && value.len() <= 128
        && stem.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphanumeric() || byte == b'_' || (index > 0 && byte == b'-')
        })
}

fn valid_lower_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn valid_safe_diagnostic_field_path(value: &str) -> bool {
    value.starts_with('/')
        && value.len() <= 256
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'~' | b'*' | b'.' | b'-')
        })
}

fn redacted_workbench_delivery_diagnostics(
    value: &Value,
    execution_ref: &str,
) -> Result<Value, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "agent.workbench_delivery_response_invalid".to_owned())?;
    if object.get("schema_version").and_then(Value::as_str) != Some("1.0")
        || object.get("execution_ref").and_then(Value::as_str) != Some(execution_ref)
    {
        return Err("agent.workbench_delivery_response_invalid".to_owned());
    }
    let owner_sweep = redacted_workbench_delivery_record(
        object
            .get("owner_sweep")
            .ok_or_else(|| "agent.workbench_delivery_response_invalid".to_owned())?,
        "owner-sweep",
    )?;
    let task = redacted_workbench_delivery_record(
        object
            .get("task")
            .ok_or_else(|| "agent.workbench_delivery_response_invalid".to_owned())?,
        "task",
    )?;
    Ok(json!({
        "schema_version": "1.0",
        "execution_ref": execution_ref,
        "owner_sweep": owner_sweep,
        "task": task,
        "owner_timeline": crate::workbench_timeline::project_timeline(&value["owner_timeline"]).map_err(str::to_owned)?,
    }))
}

fn redacted_workbench_delivery_record(
    value: &Value,
    correlation_scope: &str,
) -> Result<Value, String> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let object = value
        .as_object()
        .ok_or_else(|| "agent.workbench_delivery_response_invalid".to_owned())?;
    if object.get("correlation_scope").and_then(Value::as_str) != Some(correlation_scope) {
        return Err("agent.workbench_delivery_response_invalid".to_owned());
    }
    let state = object
        .get("state")
        .and_then(Value::as_str)
        .filter(|value| matches!(*value, "healthy" | "degraded"))
        .ok_or_else(|| "agent.workbench_delivery_response_invalid".to_owned())?;
    let last_attempt_at_unix_ms = object
        .get("last_attempt_at_unix_ms")
        .and_then(Value::as_u64)
        .filter(|value| *value <= MAX_JSON_SAFE_INTEGER)
        .ok_or_else(|| "agent.workbench_delivery_response_invalid".to_owned())?;
    let last_successful_stage = bounded_delivery_stage(object, "last_successful_stage")?;
    let failure_stage = bounded_delivery_stage(object, "failure_stage")?;
    let error_class = bounded_delivery_error_class(object)?;
    let error_code = bounded_delivery_error_code(object)?;
    let attempt_count = bounded_delivery_count(object, "attempt_count")?;
    let success_count = bounded_delivery_count(object, "success_count")?;
    let failure_count = bounded_delivery_count(object, "failure_count")?;
    if attempt_count == 0
        || success_count > attempt_count
        || failure_count > attempt_count
        || (state == "healthy"
            && (!failure_stage.is_null() || !error_class.is_null() || !error_code.is_null()))
        || (state == "degraded"
            && (failure_stage.is_null() || error_class.is_null() || error_code.is_null()))
    {
        return Err("agent.workbench_delivery_response_invalid".to_owned());
    }
    Ok(json!({
        "correlation_scope": correlation_scope,
        "state": state,
        "last_attempt_at_unix_ms": last_attempt_at_unix_ms,
        "last_successful_stage": last_successful_stage,
        "failure_stage": failure_stage,
        "error_class": error_class,
        "error_code": error_code,
        "attempt_count": attempt_count,
        "success_count": success_count,
        "failure_count": failure_count,
        "post_ack_release": crate::beichen_workbench_delivery_diagnostics::post_ack_release_projection(&value["post_ack_release"]),
        "timeline": crate::workbench_timeline::project_timeline(&value["timeline"]).map_err(str::to_owned)?,
    }))
}

fn redacted_workbench_thread_release_diagnostics(
    value: &Value,
    execution_ref: &str,
) -> Result<Value, String> {
    const INVALID: &str = "agent.workbench_thread_diagnostics_response_invalid";
    if value["schema_version"] != 1 {
        return Err(INVALID.to_owned());
    }
    let status = value["status"]
        .as_str()
        .filter(|status| {
            matches!(
                *status,
                "pending" | "released" | "not_found" | "unavailable"
            )
        })
        .ok_or_else(|| INVALID.to_owned())?;
    let thread_status = value["thread_status"].as_str();
    let release_requested = value["release_requested"].as_bool();
    let error_code = value["error_code"].as_str();
    let source = value["source"]
        .as_str()
        .filter(|source| {
            matches!(
                *source,
                "live_sidecar_runtime" | "desktop_delivery_binding" | "desktop_sidecar_gateway"
            )
        })
        .ok_or_else(|| INVALID.to_owned())?;
    let observed_at_unix_ms = value["observed_at_unix_ms"]
        .as_u64()
        .filter(|value| *value <= MAX_JSON_SAFE_INTEGER)
        .ok_or_else(|| INVALID.to_owned())?;
    let valid = match status {
        "pending" => {
            source == "live_sidecar_runtime"
                && matches!(
                    thread_status,
                    Some("THREAD_CREATING" | "READY" | "ACTIVE" | "PARKED" | "CLOSING")
                )
                && release_requested.is_some()
                && error_code.is_none()
        }
        "released" => {
            source == "live_sidecar_runtime"
                && thread_status == Some("RELEASED")
                && release_requested.is_some()
                && error_code.is_none()
        }
        "not_found" => {
            thread_status.is_none()
                && release_requested.is_none()
                && ((source == "live_sidecar_runtime"
                    && matches!(
                        error_code,
                        Some(
                            "beichen.agent_task_not_found"
                                | "beichen.workbench_feedback_thread_not_found"
                        )
                    ))
                    || (source == "desktop_delivery_binding"
                        && error_code == Some("beichen.workbench.binding_not_found")))
        }
        "unavailable" => {
            thread_status.is_none()
                && release_requested.is_none()
                && ((source == "live_sidecar_runtime"
                    && matches!(
                        error_code,
                        Some(
                            "beichen.agent_task_service_unavailable"
                                | "beichen.logical_work_threads_unavailable"
                                | "beichen.workbench_feedback_thread_conflict"
                        )
                    ))
                    || (matches!(
                        source,
                        "desktop_delivery_binding" | "desktop_sidecar_gateway"
                    ) && error_code
                        == Some("beichen.workbench_thread_diagnostics_unavailable")))
        }
        _ => false,
    };
    if !valid {
        return Err(INVALID.to_owned());
    }
    Ok(json!({
        "schema_version": "1.0",
        "execution_ref": execution_ref,
        "status": status,
        "thread_status": thread_status,
        "release_requested": release_requested,
        "error_code": error_code,
        "observed_at_unix_ms": observed_at_unix_ms,
        "source": source,
    }))
}

fn redacted_capability_registry_diagnostics(value: &Value) -> Result<Value, String> {
    const INVALID: &str = "agent.capability_registry_response_invalid";
    let availability = value["availability"]
        .as_str()
        .filter(|availability| matches!(*availability, "available" | "unavailable"))
        .ok_or_else(|| INVALID.to_owned())?;
    if availability == "unavailable" {
        if ![
            "generation",
            "catalog_hash",
            "workspace_scope",
            "identity_kind",
            "visibility_mode",
            "visible_provider_module_count",
            "visible_package_count",
            "visible_tool_count",
        ]
        .iter()
        .all(|key| value[*key].is_null())
            || value["error_code"] != "yichen.tool_catalog.unavailable"
        {
            return Err(INVALID.to_owned());
        }
        return Ok(json!({
            "schema_version": "1.0",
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
            "observed_at_unix_ms": now_unix_ms().min(MAX_JSON_SAFE_INTEGER),
            "source": "live_tool_gateway_visible_catalog",
        }));
    }
    if !value["error_code"].is_null() {
        return Err(INVALID.to_owned());
    }
    let generation = value["generation"]
        .as_u64()
        .filter(|value| *value <= MAX_JSON_SAFE_INTEGER)
        .ok_or_else(|| INVALID.to_owned())?;
    let catalog_hash = value["catalog_hash"]
        .as_str()
        .filter(|value| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
        .ok_or_else(|| INVALID.to_owned())?;
    let workspace_scope = value["workspace_scope"]
        .as_str()
        .filter(|value| matches!(*value, "personal" | "server"))
        .ok_or_else(|| INVALID.to_owned())?;
    let identity_kind = value["identity_kind"]
        .as_str()
        .filter(|value| matches!(*value, "formal_device" | "temporary"))
        .ok_or_else(|| INVALID.to_owned())?;
    let visibility_mode = value["visibility_mode"]
        .as_str()
        .filter(|value| matches!(*value, "all" | "allowlist"))
        .ok_or_else(|| INVALID.to_owned())?;
    let count = |key: &str| {
        value[key]
            .as_u64()
            .filter(|value| *value <= 1_000_000)
            .ok_or_else(|| INVALID.to_owned())
    };
    let visible_provider_module_count = count("visible_provider_module_count")?;
    let visible_package_count = count("visible_package_count")?;
    let visible_tool_count = count("visible_tool_count")?;
    if visibility_mode == "all" && visible_provider_module_count != 0 {
        return Err(INVALID.to_owned());
    }
    Ok(json!({
        "schema_version": "1.0",
        "availability": "available",
        "generation": generation,
        "catalog_hash": catalog_hash,
        "workspace_scope": workspace_scope,
        "identity_kind": identity_kind,
        "visibility_mode": visibility_mode,
        "visible_provider_module_count": visible_provider_module_count,
        "visible_package_count": visible_package_count,
        "visible_tool_count": visible_tool_count,
        "error_code": null,
        "observed_at_unix_ms": now_unix_ms().min(MAX_JSON_SAFE_INTEGER),
        "source": "live_tool_gateway_visible_catalog",
    }))
}

fn bounded_delivery_stage(
    object: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Value, String> {
    match object.get(key) {
        Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(value)) if WORKBENCH_DELIVERY_STAGES.contains(&value.as_str()) => {
            Ok(Value::String(value.clone()))
        }
        _ => Err("agent.workbench_delivery_response_invalid".to_owned()),
    }
}

fn bounded_delivery_error_class(object: &serde_json::Map<String, Value>) -> Result<Value, String> {
    match object.get("error_class") {
        Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(value))
            if WORKBENCH_DELIVERY_ERROR_CLASSES.contains(&value.as_str()) =>
        {
            Ok(Value::String(value.clone()))
        }
        _ => Err("agent.workbench_delivery_response_invalid".to_owned()),
    }
}

fn bounded_delivery_error_code(object: &serde_json::Map<String, Value>) -> Result<Value, String> {
    match object.get("error_code") {
        Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(value)) if WORKBENCH_DELIVERY_ERROR_CODES.contains(&value.as_str()) => {
            Ok(Value::String(value.clone()))
        }
        _ => Err("agent.workbench_delivery_response_invalid".to_owned()),
    }
}

fn bounded_delivery_count(
    object: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<u64, String> {
    object
        .get(key)
        .and_then(Value::as_u64)
        .filter(|value| *value <= MAX_WORKBENCH_DELIVERY_COUNT)
        .ok_or_else(|| "agent.workbench_delivery_response_invalid".to_owned())
}

fn redacted_workbench_task_list(result: &Value, limit: usize) -> Result<Value, String> {
    if result["schema_version"] != "2.0" {
        return Err("agent.task_response_invalid".to_owned());
    }
    let tasks = result
        .get("tasks")
        .and_then(Value::as_array)
        .filter(|tasks| tasks.len() <= limit)
        .ok_or_else(|| "agent.task_response_invalid".to_owned())?;
    Ok(json!({
        "schema_version": "2.0",
        "tasks": tasks.iter().map(redacted_workbench_task).collect::<Result<Vec<_>, _>>()?,
        "next_cursor": result["next_cursor"],
    }))
}

fn redacted_workbench_task(task: &Value) -> Result<Value, String> {
    if !task["execution_ref"]
        .as_str()
        .is_some_and(valid_workbench_task_ref)
        || !task["lifecycle_state"].is_string()
    {
        return Err("agent.task_response_invalid".to_owned());
    }
    // This diagnostic surface deliberately excludes dialogue, routes, identities and assets.
    let mut safe = serde_json::Map::new();
    for key in [
        "execution_ref",
        "lifecycle_state",
        "phase",
        "terminal_disposition",
        "origin_kind",
        "created_at_unix_ms",
        "updated_at_unix_ms",
        "finalized_at_unix_ms",
        "artifact_count",
        "error_count",
        "errors_truncated",
    ] {
        if let Some(value) = task.get(key) {
            safe.insert(key.to_owned(), value.clone());
        }
    }
    safe.insert(
        "errors".to_owned(),
        json!(
            task.get("errors")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|error| safe_error_summary(Some(error)))
                .collect::<Vec<_>>()
        ),
    );
    Ok(Value::Object(safe))
}

fn valid_workbench_task_ref(value: &str) -> bool {
    value.strip_prefix("task:").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn safe_error_summary(error: Option<&Value>) -> Option<Value> {
    let error = error?.as_object()?;
    let mut safe = serde_json::Map::new();
    for key in [
        "code",
        "category",
        "message_key",
        "retryability",
        "severity",
        "cause_code",
    ] {
        if let Some(value) = error.get(key).filter(|value| value.is_string()) {
            safe.insert(key.to_owned(), value.clone());
        }
    }
    if let Some(value) = error
        .get("session_checkpoint_available")
        .filter(|value| value.is_boolean())
    {
        safe.insert("session_checkpoint_available".to_owned(), value.clone());
    }
    if let Some(usage) = safe_usage_summary(error.get("usage")) {
        safe.insert("usage".to_owned(), usage);
    }
    if let Some(protocol_corrections) = safe_protocol_corrections(error) {
        safe.insert("protocol_corrections".to_owned(), protocol_corrections);
    }
    if let Some(retry_admission_error) = safe_retry_admission_error(error) {
        safe.insert("retry_admission_error".to_owned(), retry_admission_error);
    }
    (!safe.is_empty()).then_some(Value::Object(safe))
}

fn safe_retry_admission_error(error: &serde_json::Map<String, Value>) -> Option<Value> {
    let retry = error.get("retry_admission_error")?.as_object()?;
    let mut safe = serde_json::Map::new();
    for key in [
        "code",
        "category",
        "message_key",
        "retryability",
        "severity",
    ] {
        if let Some(value) = retry.get(key).filter(|value| value.is_string()) {
            safe.insert(key.to_owned(), value.clone());
        }
    }
    (!safe.is_empty()).then_some(Value::Object(safe))
}

fn safe_usage_summary(value: Option<&Value>) -> Option<Value> {
    let usage = value?.as_object()?;
    let mut safe = serde_json::Map::new();
    for key in [
        "input_tokens",
        "output_tokens",
        "provider_calls",
        "total_tokens",
    ] {
        if let Some(value) = usage.get(key).and_then(Value::as_u64) {
            safe.insert(key.to_owned(), Value::from(value));
        }
    }
    (!safe.is_empty()).then_some(Value::Object(safe))
}

fn safe_protocol_corrections(error: &serde_json::Map<String, Value>) -> Option<Value> {
    let corrections = error.get("protocol_corrections")?.as_object()?;
    let kinds = corrections
        .get("kinds")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .take(16)
        .filter(|kind| {
            !kind.is_empty()
                && kind.len() <= 64
                && kind.bytes().enumerate().all(|(index, byte)| {
                    byte.is_ascii_lowercase()
                        || byte == b'_'
                        || (index > 0 && byte.is_ascii_digit())
                })
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    (!kinds.is_empty()).then(|| {
        let mut safe = json!({
            "count": kinds.len(),
            "kinds": kinds.clone(),
        });
        let details = corrections
            .get("details")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .zip(kinds.iter())
            .filter_map(|(detail, expected_kind)| {
                safe_protocol_correction_detail(detail, expected_kind)
            })
            .take(16)
            .collect::<Vec<_>>();
        if !details.is_empty() {
            safe["details"] = Value::Array(details);
        }
        safe
    })
}

fn safe_protocol_correction_detail(value: &Value, expected_kind: &str) -> Option<Value> {
    let detail = value.as_object()?;
    if detail.get("kind").and_then(Value::as_str)? != expected_kind {
        return None;
    }
    let reason_code = detail.get("reason_code").and_then(Value::as_str)?;
    if !safe_protocol_label(reason_code, 96, true) {
        return None;
    }
    let mut safe = serde_json::Map::from_iter([
        ("kind".to_owned(), Value::String(expected_kind.to_owned())),
        (
            "reason_code".to_owned(),
            Value::String(reason_code.to_owned()),
        ),
    ]);
    for key in ["tool_name", "action_kind", "validator"] {
        if let Some(value) = detail
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| safe_protocol_label(value, 64, false))
        {
            safe.insert(key.to_owned(), Value::String(value.to_owned()));
        }
    }
    if let Some(path) = detail
        .get("schema_path")
        .and_then(Value::as_str)
        .filter(|path| {
            !path.is_empty()
                && path.len() <= 1_024
                && path.starts_with('$')
                && path.bytes().all(|byte| byte.is_ascii_graphic())
        })
    {
        safe.insert("schema_path".to_owned(), Value::String(path.to_owned()));
    }
    if let Some(length) = detail
        .get("response_len")
        .and_then(Value::as_u64)
        .filter(|length| *length <= 524_288)
    {
        safe.insert("response_len".to_owned(), Value::from(length));
    }
    Some(Value::Object(safe))
}

fn safe_protocol_label(value: &str, max_len: usize, allow_dot: bool) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase()
                || byte == b'_'
                || (allow_dot && byte == b'.')
                || (index > 0 && byte.is_ascii_digit())
        })
}

fn workbench_error_chain(snapshot: &LlmWorkbenchRunSnapshot) -> Value {
    let mut attempt_errors = Vec::<(u64, Value, Option<String>)>::new();
    let mut collect_attempts =
        |phase: &'static str,
         task_id: Option<&str>,
         attempts: &[yichen_contracts::LlmWorkbenchRunAttempt]| {
            for attempt in attempts {
                let Some(error) = safe_error_summary(attempt.error.as_ref()) else {
                    continue;
                };
                attempt_errors.push((
                    attempt.updated_at_unix_ms,
                    json!({
                        "phase": phase,
                        "task_id": task_id,
                        "attempt_id": attempt.attempt_id,
                        "error": error,
                    }),
                    task_id.map(str::to_owned),
                ));
            }
        };
    collect_attempts("planner", None, &snapshot.planner_attempts);
    for task in &snapshot.tasks {
        collect_attempts("worker", Some(&task.task_id), &task.attempts);
    }
    collect_attempts("reviewer", None, &snapshot.reviewer_attempts);
    attempt_errors.sort_by_key(|(updated_at_unix_ms, _, _)| *updated_at_unix_ms);
    let first_attempt = attempt_errors.first().map(|(_, value, _)| value.clone());
    let task_error = attempt_errors
        .first()
        .and_then(|(_, _, task_id)| task_id.as_deref())
        .and_then(|task_id| snapshot.tasks.iter().find(|task| task.task_id == task_id))
        .and_then(|task| safe_error_summary(task.error.as_ref()));
    let retry_admission_error = task_error
        .as_ref()
        .and_then(|error| error.get("retry_admission_error"))
        .cloned();
    json!({
        "first_attempt": first_attempt,
        "retry_admission": retry_admission_error,
        "task": task_error,
        "run": safe_error_summary(snapshot.error.as_ref()),
    })
}

// A structure parent is a resource run, not the public ID of its Workbench child.
// Only the owner-bound parent lookup may use it; never submit it to Run diagnostics.
fn has_stage1_parent_diagnostic(engine: ResourceIndexBatchEngineSelector, run_id: &str) -> bool {
    run_id.starts_with("stage1_run_")
        || (engine == ResourceIndexBatchEngineSelector::Stage1DirectV1
            && run_id.starts_with("resource-index-run-"))
}

fn activity_observability_run(
    activity: &ResourceManagerIndexBatchActivity,
) -> Option<(&ResourceManagerIndexRunProgress, &'static str)> {
    select_observability_run(
        activity.progress.current_run_id.as_deref(),
        &activity.run_progress,
    )
}

fn select_observability_run<'a>(
    current_run_id: Option<&str>,
    run_progress: &'a [ResourceManagerIndexRunProgress],
) -> Option<(&'a ResourceManagerIndexRunProgress, &'static str)> {
    if let Some(current_run_id) = current_run_id
        && let Some(progress) = run_progress
            .iter()
            .find(|progress| progress.run_id == current_run_id)
    {
        return Some((progress, "current"));
    }
    if let Some(progress) = run_progress
        .iter()
        .filter(|progress| progress.status == ResourceManagerIndexRunStatus::Failed)
        .min_by_key(|progress| progress.updated_at_unix_ms)
    {
        return Some((progress, "first_failed"));
    }
    if let Some(progress) = run_progress
        .iter()
        .filter(|progress| progress.status == ResourceManagerIndexRunStatus::Cancelled)
        .min_by_key(|progress| progress.updated_at_unix_ms)
    {
        return Some((progress, "first_cancelled"));
    }
    run_progress
        .iter()
        .max_by_key(|progress| progress.updated_at_unix_ms)
        .map(|progress| (progress, "latest_terminal"))
}

fn activity_first_error(
    activity: &ResourceManagerIndexBatchActivity,
) -> Option<(&str, Option<&str>)> {
    activity
        .run_progress
        .iter()
        .filter_map(|progress| {
            progress.last_feedback_code.as_deref().map(|code| {
                (
                    progress.updated_at_unix_ms,
                    code,
                    progress.exact_error_path.as_deref(),
                )
            })
        })
        .min_by_key(|(updated_at_unix_ms, _, _)| *updated_at_unix_ms)
        .map(|(_, code, path)| (code, path))
        .or_else(|| {
            activity
                .progress
                .last_feedback_code
                .as_deref()
                .map(|code| (code, activity.progress.exact_error_path.as_deref()))
        })
}

fn index_status_is_terminal(status: ResourceManagerIndexRunStatus) -> bool {
    matches!(
        status,
        ResourceManagerIndexRunStatus::Completed
            | ResourceManagerIndexRunStatus::Failed
            | ResourceManagerIndexRunStatus::Cancelled
    )
}

fn load_workbench_failure_projection(app: &AppHandle, person_id: &str, run_id: &str) -> Value {
    let reference = LlmWorkbenchRunReference {
        run_id: run_id.to_owned(),
    };
    if reference.validate().is_err() {
        return json!({"status": "invalid_run_id"});
    }
    let Ok(trace) = build_trace_context() else {
        return json!({"status": "trace_unavailable"});
    };
    match app
        .state::<DesktopLlmWorkbenchState>()
        .get_run_for_actor(person_id, &trace, &reference)
    {
        Ok(snapshot) => json!({
            "status": "available",
            "state": snapshot.state,
            "error_chain": workbench_error_chain(&snapshot),
        }),
        Err(error) => json!({
            "status": "unavailable",
            "error_code": error.code,
            "cause_code": error.cause_code,
        }),
    }
}

fn safe_stage1_parent_runtime_diagnostic(
    diagnostic: &Stage1DirectParentRuntimeDiagnostic,
    current_runtime_session_id: &str,
) -> Value {
    let binding = |binding: &yichen_contracts::ResourceStage1RunBinding| {
        let expose_legacy_ref = diagnostic.structure_task.is_none()
            && !binding.public_run_id.starts_with("structure_task_")
            && !binding.public_run_id.starts_with("task:");
        json!({
            "binding_id": expose_legacy_ref.then_some(&binding.binding_id),
            "stage": binding.stage,
            "semantic_revision": binding.semantic_revision,
            "public_run_id": expose_legacy_ref.then_some(&binding.public_run_id),
            "state": binding.state,
            "agent_finalized": binding.agent_finalize_sha256.is_some(),
            "workbench_terminal_state": binding.workbench_terminal_state,
            "workbench_error_code": binding.workbench_error_code,
            "updated_at_unix_ms": binding.updated_at_unix_ms,
        })
    };
    let session = diagnostic.session.as_ref().map(|session| {
        json!({
            "session_id": session.session_id,
            "stage": session.stage,
            "status": session.status,
            "state_revision": session.state_revision,
            "last_error_code": session.last_error_code,
            "updated_at_unix_ms": session.updated_at_unix_ms,
        })
    });
    let mut projection = json!({
        "status": if diagnostic.session.is_some() {
            "session_available"
        } else {
            "session_missing"
        },
        "batch_runtime_session_id": diagnostic.batch_runtime_session_id,
        "current_runtime_session_id": current_runtime_session_id,
        "runtime_session_matches": diagnostic.batch_runtime_session_id.as_deref()
            == Some(current_runtime_session_id),
        "parent_run_status": diagnostic.parent_run_status,
        "parent_attempt_count": diagnostic.parent_attempt_count,
        "parent_worker_id": diagnostic.parent_worker_id,
        "parent_lease_expires_at_unix_ms": diagnostic.parent_lease_expires_at_unix_ms,
        "parent_run_updated_at_unix_ms": diagnostic.parent_run_updated_at_unix_ms,
        "session": session,
        "live_bindings": diagnostic.live_bindings.iter().map(binding).collect::<Vec<_>>(),
        "last_binding": diagnostic.last_binding.as_ref().map(binding),
    });
    if let Some(structure_task) = &diagnostic.structure_task {
        projection["structure_task"] = json!(structure_task);
    }
    projection
}

async fn handle_index_activity(app: &AppHandle) -> Result<Value, String> {
    let envelope = build_envelope(
        RESOURCE_MANAGER_INDEX_ACTIVITY_LOAD_COMMAND,
        ResourceManagerIndexActivityLoadRequest {
            terminal_limit: 50,
            after_revision: None,
        },
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let original_scope = identity.authenticated_interconnect_scope().map_err(str::to_owned)?;
    let manager = app.state::<DesktopResourceManagerState>();
    let result = resource_manager_index_activity_load(app.clone(), identity, manager, envelope)
        .await
        .map_err(|code| code.to_owned())?;
    let diagnostic_keys = match &result.outcome {
        CommandOutcome::Succeeded { data } => data
            .activities
            .iter()
            .filter_map(|activity| {
                activity_observability_run(activity).and_then(|(progress, _)| {
                    has_stage1_parent_diagnostic(activity.batch.engine_selector, &progress.run_id)
                        .then(|| (activity.batch.batch_id.clone(), progress.run_id.clone()))
                })
            })
            .collect::<Vec<_>>(),
        CommandOutcome::Failed { .. } => Vec::new(),
    };
    let workbench_failure_run_ids = match &result.outcome {
        CommandOutcome::Succeeded { data } => data
            .activities
            .iter()
            .filter(|activity| activity.batch.status == ResourceManagerIndexRunStatus::Failed)
            .filter_map(|activity| activity_observability_run(activity))
            .map(|(progress, _)| progress.run_id.as_str())
            .filter(|run_id| run_id.starts_with("stage1_run_"))
            .map(str::to_owned)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .take(MAX_CORRELATED_WORKBENCH_FAILURES)
            .collect::<Vec<_>>(),
        CommandOutcome::Failed { .. } => Vec::new(),
    };
    let current_runtime_session_id = app
        .state::<DesktopResourceManagerState>()
        .runtime_session_id();
    let diagnostic_scope = if diagnostic_keys.is_empty() && workbench_failure_run_ids.is_empty() {
        None
    } else {
        Some(original_scope.as_ref().ok_or_else(|| "agent.authentication_required".to_owned())?)
    };
    let stage1_diagnostics = if let Some(scope) = diagnostic_scope.filter(|_| !diagnostic_keys.is_empty()) {
        let person_id = scope.native.owner_person_id.clone();
        let workspace_id = scope.native.personal_workspace_id.clone();
        let identities = authenticated_resource_store(app, &person_id)
            .await
            .map_err(str::to_owned)?;
        let runtime_session_id = current_runtime_session_id.clone();
        tauri::async_runtime::spawn_blocking(move || {
            diagnostic_keys
                .into_iter()
                .map(|(batch_id, run_id)| {
                    let value = match identities.load_stage1_direct_parent_runtime_diagnostic(
                        &person_id, &workspace_id, &batch_id, &run_id,
                    ) {
                        Ok(Some(diagnostic)) => {
                            safe_stage1_parent_runtime_diagnostic(&diagnostic, &runtime_session_id)
                        }
                        Ok(None) => json!({"status": "parent_not_found"}),
                        Err(_) => json!({"status": "storage_error"}),
                    };
                    ((batch_id, run_id), value)
                })
                .collect::<BTreeMap<_, _>>()
        })
        .await
        .map_err(|_| "agent.stage1_diagnostic_worker_failed".to_owned())?
    } else {
        BTreeMap::new()
    };
    let workbench_failures = diagnostic_scope
        .map(|scope| {
            workbench_failure_run_ids
                .iter()
                .map(|run_id| {
                    (
                        run_id.clone(),
                        load_workbench_failure_projection(app, &scope.native.owner_person_id, run_id),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    if let Some(scope) = diagnostic_scope {
        let current = app.state::<DesktopIdentityState>()
            .authenticated_interconnect_scope().map_err(str::to_owned)?;
        if !current.is_some_and(|current| {
            current.epoch == scope.epoch
                && current.native.owner_person_id == scope.native.owner_person_id
                && current.native.personal_workspace_id == scope.native.personal_workspace_id
        }) {
            return Err("agent.identity_changed".to_owned());
        }
    }
    let observability = match &result.outcome {
        CommandOutcome::Succeeded { data } => data
            .activities
            .iter()
            .map(|activity| {
                let first_error = activity_first_error(activity);
                let selected = activity_observability_run(activity);
                let selected_run_id = selected.map(|(progress, _)| progress.run_id.as_str());
                let selected_run_source = selected.map(|(_, source)| source);
                let workbench_run_id =
                    selected_run_id.filter(|run_id| run_id.starts_with("stage1_run_"));
                let stage1_direct = selected_run_id.and_then(|run_id| {
                    stage1_diagnostics
                        .get(&(activity.batch.batch_id.clone(), run_id.to_owned()))
                        .cloned()
                });
                let batch_terminal = index_status_is_terminal(activity.batch.status);
                json!({
                    "batch_id": activity.batch.batch_id,
                    "batch_status": activity.batch.status,
                    "batch_terminal": batch_terminal,
                    "resource_run_id": selected_run_id,
                    "resource_run_selection": selected_run_source,
                    "workbench_run_id": workbench_run_id,
                    "workbench_run_id_status": if workbench_run_id.is_some() {
                        "direct_stage1_public_run_id"
                    } else {
                        "not_a_stage1_workbench_run"
                    },
                    "first_error_code": first_error.map(|(code, _)| code),
                    "first_error_path": first_error.and_then(|(_, path)| path),
                    "first_error_source": first_error.map(|_| "resource_activity.run_progress"),
                    "persisted_control_state": activity.progress.control.state,
                    "control_revision": activity.progress.control.revision,
                    "control_is_effective": !batch_terminal,
                    "control_state_semantics": if batch_terminal {
                        "historical_last_control_intent"
                    } else {
                        "live_control_intent"
                    },
                    "stage1_direct": stage1_direct,
                    "workbench_failure": workbench_run_id
                        .and_then(|run_id| workbench_failures.get(run_id))
                        .cloned(),
                })
            })
            .collect::<Vec<_>>(),
        CommandOutcome::Failed { .. } => Vec::new(),
    };
    let mut value = serde_json::to_value(result).map_err(|error| error.to_string())?;
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "agent_observability".to_owned(),
            Value::Array(observability),
        );
    }
    Ok(value)
}

async fn handle_workbench_transcript_diagnostics(
    app: &AppHandle,
    execution_ref: String,
) -> Result<Value, String> {
    if !valid_workbench_task_ref(&execution_ref) {
        return Err("agent.task_ref_invalid".to_owned());
    }
    let person_id = authenticated_person_id(app)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .state::<DesktopLlmWorkbenchState>()
            .task_transcript(
                &person_id,
                build_trace_context()?,
                LlmWorkbenchTaskTranscriptPayload {
                    execution_ref: execution_ref.clone(),
                    cursor: None,
                    limit: 1,
                },
            )
            .map_err(str::to_owned)?;
        if authenticated_person_id(&app)? != person_id {
            return Err("agent.identity_changed".to_owned());
        }
        redacted_workbench_transcript_diagnostics(&result, &execution_ref)
    })
    .await
    .map_err(|_| "agent.transcript_diagnostics_worker_failed".to_owned())?
}

async fn handle_workbench_request_failures(app: &AppHandle, limit: u16) -> Result<Value, String> {
    if !(1..=8).contains(&limit) {
        return Err("agent.request_failures_limit_invalid".to_owned());
    }
    let person_id = authenticated_person_id(app)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .state::<DesktopLlmWorkbenchState>()
            .request_failure_diagnostics(&person_id, build_trace_context()?, limit)
            .map_err(str::to_owned)?;
        if authenticated_person_id(&app)? != person_id {
            return Err("agent.identity_changed".to_owned());
        }
        redacted_workbench_request_failures(&result, usize::from(limit))
    })
    .await
    .map_err(|_| "agent.request_failures_worker_failed".to_owned())?
}

async fn handle_workbench_timing_capture(
    app: &AppHandle,
    body: WorkbenchTimingCaptureBody,
) -> Result<Value, String> {
    if !body.valid() {
        return Err("agent.timing_capture_request_invalid".to_owned());
    }
    let person_id = authenticated_person_id(app)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .state::<DesktopLlmWorkbenchState>()
            .diagnostics_capture(
                &person_id,
                build_trace_context()?,
                body.window_ms,
                body.profile_mode.as_str(),
                body.execution_ref.as_deref(),
            )
            .map_err(str::to_owned)?;
        if authenticated_person_id(&app)? != person_id {
            return Err("agent.identity_changed".to_owned());
        }
        if result["schema_version"] != "2.0"
            || result["operation"] != "llm.control.diagnostics.capture.result"
            || result["action"] != body.action
            || !matches!(result["state"].as_str(), Some("armed" | "active" | "busy"))
            || result["window_ms"].as_u64() != Some(u64::from(body.window_ms))
            || result["profile_mode"] != body.profile_mode.as_str()
            || result["execution_ref"].as_str() != body.execution_ref.as_deref()
        {
            return Err("agent.timing_response_invalid".to_owned());
        }
        if matches!(result["state"].as_str(), Some("armed" | "active")) {
            app.state::<DesktopBeichenState>()
                .arm_workbench_delivery_timeline(
                    &person_id,
                    body.execution_ref.as_deref(),
                    body.window_ms,
                );
        }
        Ok(json!({
            "schema_version": "2.0",
            "action": body.action,
            "state": result["state"],
            "window_ms": body.window_ms,
            "profile_mode": body.profile_mode.as_str(),
            "execution_ref": body.execution_ref,
        }))
    })
    .await
    .map_err(|_| "agent.timing_capture_worker_failed".to_owned())?
}

async fn handle_workbench_task_diagnostics(
    app: &AppHandle,
    execution_ref: String,
    kind: WorkbenchTaskDiagnosticKind,
) -> Result<Value, String> {
    if !valid_workbench_task_ref(&execution_ref) {
        return Err("agent.task_ref_invalid".to_owned());
    }
    let person_id = authenticated_person_id(app)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DesktopLlmWorkbenchState>();
        let result = match kind {
            WorkbenchTaskDiagnosticKind::Timing => {
                state.task_timing_diagnostics(&person_id, build_trace_context()?, &execution_ref)
            }
            WorkbenchTaskDiagnosticKind::WorkerFailures => {
                state.task_failure_diagnostics(&person_id, build_trace_context()?, &execution_ref)
            }
        }
        .map_err(str::to_owned)?;
        if authenticated_person_id(&app)? != person_id {
            return Err("agent.identity_changed".to_owned());
        }
        if result["schema_version"] != "2.0"
            || result["operation"] != "llm.control.diagnostics.result"
            || result["view"] != "task-state"
        {
            return Err("agent.timing_response_invalid".to_owned());
        }
        let capture = if result.get("error").is_some_and(|value| !value.is_null()) {
            Value::Null
        } else {
            if result["task_state"]["execution_ref"] != execution_ref {
                return Err("agent.timing_response_invalid".to_owned());
            }
            match kind {
                WorkbenchTaskDiagnosticKind::Timing => {
                    redacted_workbench_timing(&result["task_state"]["timing_capture"])?
                }
                WorkbenchTaskDiagnosticKind::WorkerFailures => {
                    redacted_workbench_worker_failures(&result["task_state"]["worker_failures"])?
                }
            }
        };
        let field = match kind {
            WorkbenchTaskDiagnosticKind::Timing => "timing_capture",
            WorkbenchTaskDiagnosticKind::WorkerFailures => "worker_failures",
        };
        Ok(json!({
            "schema_version": "2.0",
            "execution_ref": execution_ref,
            (field): capture,
            "progress": redacted_workbench_progress(&result["task_state"]["progress"])?,
            "error": safe_error_summary(result.get("error")),
        }))
    })
    .await
    .map_err(|_| "agent.task_read_failed".to_owned())?
}

fn safe_failure_token(item: &Value, key: &str, invalid: &str) -> Result<String, String> {
    item[key]
        .as_str()
        .filter(|text| {
            !text.is_empty()
                && text.len() <= 128
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        })
        .map(str::to_owned)
        .ok_or_else(|| invalid.to_owned())
}

fn redacted_failure_issues(value: &Value, fields: &[&str], invalid: &str) -> Result<Value, String> {
    let input = value
        .as_array()
        .filter(|issues| issues.len() <= 8)
        .ok_or_else(|| invalid.to_owned())?;
    let mut issues = Vec::with_capacity(input.len());
    for issue in input {
        let kind = issue["type"]
            .as_str()
            .filter(|text| {
                !text.is_empty()
                    && text.len() <= 128
                    && text.as_bytes()[0].is_ascii_lowercase()
                    && text.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
            .ok_or_else(|| invalid.to_owned())?;
        let input_location = issue["location"]
            .as_array()
            .filter(|items| items.len() <= 16)
            .ok_or_else(|| invalid.to_owned())?;
        let location = input_location
            .iter()
            .map(|item| match (item.as_str(), item.as_u64()) {
                (Some(name), _) if fields.contains(&name) => json!(name),
                (_, Some(index)) => json!(index),
                _ => json!("field"),
            })
            .collect::<Vec<_>>();
        issues.push(json!({"location": location, "type": kind}));
    }
    Ok(Value::Array(issues))
}

fn redacted_workbench_transcript_diagnostics(
    value: &Value,
    execution_ref: &str,
) -> Result<Value, String> {
    const INVALID: &str = "agent.transcript_diagnostics_response_invalid";
    const FIELDS: &[&str] = &[
        "schema_version",
        "key",
        "value",
        "event_id",
        "sequence",
        "occurred_at_unix_ms",
        "kind",
        "status",
        "summary",
        "summary_truncated",
        "facts",
        "agent_ref",
        "agent_name",
        "operation",
        "execution_ref",
        "disposition",
        "history_state",
        "events",
        "next_cursor",
        "head_event_id",
        "reset_required",
        "error",
        "code",
        "message",
        "retryable",
        "correction_ordinal",
        "failure_category",
        "repair_instruction",
        "field_hints",
        "outcome_kind",
        "failure_class",
        "identity",
        "identity_sha256",
        "step_id",
        "attempt_id",
        "failure_code",
        "source_sequence",
        "execution_id",
        "read_failure",
        "field",
    ];
    if value["schema_version"] != "2.0"
        || value["operation"] != "llm.control.observation.task.transcript.result"
        || value["execution_ref"] != execution_ref
        || !matches!(
            value["disposition"].as_str(),
            Some("active" | "final" | "not_found")
        )
        || !matches!(
            value["history_state"].as_str(),
            Some("live" | "cleaned" | "unavailable")
        )
    {
        return Err(INVALID.to_owned());
    }
    let events = value["events"]
        .as_array()
        .filter(|events| events.len() <= 1)
        .ok_or_else(|| INVALID.to_owned())?;
    let unavailable = value["history_state"] == "unavailable";
    if unavailable == value["error"].is_null() || (unavailable && !events.is_empty()) {
        return Err(INVALID.to_owned());
    }
    let failure = &value["read_failure"];
    let safe_failure = if failure.is_null() {
        Value::Null
    } else {
        if !unavailable
            || value["disposition"] == "not_found"
            || value["error"]["code"] != "control_transcript_unavailable"
            || failure["stage"] != "transcript.read"
            || !matches!(
                failure["exception_type"].as_str(),
                Some(
                    "ValidationError"
                        | "B05Error"
                        | "ChildRuntimeError"
                        | "LifecycleError"
                        | "ProviderRuntimeError"
                        | "StoreError"
                        | "ToolGatewayError"
                        | "ValueError"
                )
            )
            || !(failure["validation_model"].is_null()
                || matches!(
                    failure["validation_model"].as_str(),
                    Some(
                        "StandardTranscriptFact"
                            | "StandardTranscriptEvent"
                            | "StandardControlTaskTranscriptResponse"
                            | "ProviderTranscriptFact"
                            | "ProviderAttemptIdentity"
                            | "ProviderFailureReceipt"
                    )
                ))
        {
            return Err(INVALID.to_owned());
        }
        let owner = safe_failure_token(failure, "frame_owner", INVALID)?;
        if owner != "unknown"
            && owner != "core.yichen_llm_workbench.v2"
            && !owner
                .strip_prefix("core.yichen_llm_workbench.v2.")
                .is_some_and(|suffix| {
                    suffix.split('.').all(|part| {
                        !part.is_empty()
                            && part
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    })
                })
        {
            return Err(INVALID.to_owned());
        }
        json!({
            "stage": "transcript.read",
            "exception_type": failure["exception_type"],
            "validation_model": failure["validation_model"],
            "frame_owner": owner,
            "frame_function": safe_failure_token(failure, "frame_function", INVALID)?,
            "frame_line": failure["frame_line"].as_u64().filter(|number| *number <= 2_147_483_647)
                .ok_or_else(|| INVALID.to_owned())?,
            "issues": redacted_failure_issues(&failure["issues"], FIELDS, INVALID)?,
        })
    };
    Ok(json!({
        "schema_version": "2.0", "execution_ref": execution_ref,
        "disposition": value["disposition"], "history_state": value["history_state"],
        "page_event_count": events.len(),
        "reset_required": value["reset_required"].as_bool().ok_or_else(|| INVALID.to_owned())?,
        "error": safe_error_summary(value.get("error")), "read_failure": safe_failure,
    }))
}

fn redacted_workbench_request_failures(value: &Value, limit: usize) -> Result<Value, String> {
    const INVALID: &str = "agent.request_failures_response_invalid";
    const FIELDS: &[&str] = &[
        "acceptance_contract",
        "asset_bindings",
        "asset_ref",
        "business_input",
        "caller_idempotency_key",
        "context",
        "criteria",
        "display_name",
        "external_task_ref",
        "file_ref",
        "forbidden_outcomes",
        "goal",
        "media_type",
        "operation",
        "output_schema_ref",
        "schema_version",
        "sha256",
        "size_bytes",
        "summary",
        "task_files",
        "task_port_ref",
        "field",
    ];
    const MANAGEMENT_FIELDS: &[&str] = &[
        "field",
        "schema_version",
        "operation",
        "caller_idempotency_key",
        "expected_revision",
        "mutation",
        "mutation_kind",
        "channel",
        "channel_id",
        "provider_id",
        "adapter",
        "channel_role",
        "system_managed",
        "enabled",
        "native_web_search_enabled",
        "base_url",
        "auth_kind",
        "max_concurrent",
        "headers",
        "models",
        "options",
        "model_id",
        "provider_model",
        "operations",
        "capabilities",
        "default_parameters",
        "credential_action",
        "expected_credential_generation",
        "credential_value",
        "backend",
        "default_limit",
        "default_region",
        "default_safesearch",
        "default_time_range",
        "request_timeout_seconds",
        "expected_settings_revision",
        "patch",
        "default_main_model_ref",
        "role_default_model_refs",
        "allowed_child_model_refs",
        "child_model_selection_policy",
        "default_reasoning_option_ref",
        "active_main_slots",
        "child_slots_per_main",
        "compression_target_tokens",
        "agent_name_display_locale",
        "chat",
        "vision",
        "embedding",
        "rerank",
        "image_generation",
        "video_generation",
        "speech_to_text",
        "text_to_speech",
        "checked_at_unix_ms",
        "timeout_ms",
        "max_input_bytes",
        "max_output_bytes",
        "max_rss_bytes",
    ];
    const MANAGEMENT_ISSUE_TYPES: &[&str] = &[
        "bool_type",
        "bool_parsing",
        "dict_type",
        "enum",
        "extra_forbidden",
        "float_type",
        "float_parsing",
        "finite_number",
        "greater_than",
        "greater_than_equal",
        "int_type",
        "int_parsing",
        "int_from_float",
        "less_than",
        "less_than_equal",
        "list_type",
        "literal_error",
        "missing",
        "model_type",
        "model_attributes_type",
        "set_type",
        "string_type",
        "string_too_short",
        "string_too_long",
        "string_pattern_mismatch",
        "too_long",
        "too_short",
        "tuple_type",
        "union_tag_invalid",
        "union_tag_not_found",
        "value_error",
        "validation_error",
        "provider_model_invalid",
        "provider_adapter_unsupported",
        "provider_channel_invalid",
        "provider_authentication_invalid",
        "provider_credential_invalid",
        "provider_base_url_invalid",
        "provider_base_url_insecure",
        "provider_models_required",
        "provider_credential_required",
        "provider_models_duplicate",
    ];
    if !(1..=8).contains(&limit)
        || value["schema_version"] != "2.0"
        || value["operation"] != "llm.observation.request.failures.result"
    {
        return Err(INVALID.to_owned());
    }
    let entries = value["failures"]
        .as_array()
        .filter(|entries| entries.len() <= limit)
        .ok_or_else(|| INVALID.to_owned())?;
    let mut failures = Vec::with_capacity(entries.len());
    for entry in entries {
        let operation = entry["operation"]
            .as_str()
            .ok_or_else(|| INVALID.to_owned())?;
        let code = entry["error_code"]
            .as_str()
            .ok_or_else(|| INVALID.to_owned())?;
        let management = operation != "llm.task.submit";
        let models: &[&str] = match operation {
            "llm.task.submit" => &["StandardTaskSubmitRequest"],
            "llm.management.providers.snapshot" => &["ProviderCatalogSnapshotRequest"],
            "llm.management.providers.apply" => &["ProviderCatalogApplyRequest"],
            "llm.management.catalog.snapshot" => &["DesktopManagedCatalogSnapshotRequest"],
            "llm.management.web.snapshot" => &["DesktopWebManagementSnapshotRequest"],
            "llm.management.web.apply" => &["DesktopWebManagementApplyRequest"],
            "llm.control.apply" => &["StandardControlApplyRequest"],
            "llm.ocr.catalog" => &["OcrCatalogRequest"],
            "llm.ocr.policy.update" => &["OcrPolicyUpdateRequest"],
            "llm.ocr.settings.get" => &[],
            "llm.ocr.settings.update" => &["OcrSettingsUpdateRequest"],
            _ => return Err(INVALID.to_owned()),
        };
        let valid_code = if management {
            let domain = match operation {
                "llm.management.providers.snapshot" | "llm.management.providers.apply" => {
                    "llm.workbench.providers."
                }
                "llm.management.web.snapshot" | "llm.management.web.apply" => "llm.workbench.web.",
                "llm.management.catalog.snapshot" | "llm.control.apply" => {
                    "llm.workbench.settings."
                }
                _ => "llm.workbench.ocr.",
            };
            (crate::llm_workbench::provider_management_failure_code(code).is_some()
                && (code.starts_with(domain)
                    || matches!(
                        code,
                        "llm.workbench.request_invalid"
                            | "llm.workbench.operation_failed"
                            | "llm.workbench.runtime_not_started"
                            | "llm.workbench.operation_forbidden"
                            | "llm.workbench.settings.request_invalid"
                    )))
                || (operation == "llm.control.apply"
                    && matches!(
                        code,
                        "settings_revision_conflict"
                            | "control_idempotency_conflict"
                            | "settings_receipt_capacity_exhausted"
                            | "settings_patch_invalid"
                            | "settings_model_unavailable"
                            | "settings_authority_exceeded"
                            | "settings_apply_rejected"
                    ))
        } else {
            code == "llm.workbench.request_invalid"
        };
        let valid_exception = if management {
            matches!(
                entry["exception_type"].as_str(),
                Some(
                    "ConfigError"
                        | "ProviderManagementError"
                        | "ControlSettingsError"
                        | "WebManagementError"
                        | "WorkbenchOcrError"
                        | "StandardPortProtocolError"
                        | "ProductionHostError"
                        | "ValidationError"
                        | "RuntimeError"
                        | "TypeError"
                        | "ValueError"
                        | "KeyError"
                        | "OSError"
                        | "UnknownError"
                )
            )
        } else {
            matches!(
                entry["exception_type"].as_str(),
                Some(
                    "ValidationError"
                        | "TypeError"
                        | "ValueError"
                        | "StandardPortProtocolError"
                        | "UnknownError"
                )
            )
        };
        if !valid_code
            || !valid_exception
            || !(entry["validation_model"].is_null()
                || entry["validation_model"]
                    .as_str()
                    .is_some_and(|model| models.contains(&model)))
        {
            return Err(INVALID.to_owned());
        }
        if management {
            for issue in entry["issues"]
                .as_array()
                .ok_or_else(|| INVALID.to_owned())?
            {
                if !issue["type"]
                    .as_str()
                    .is_some_and(|kind| MANAGEMENT_ISSUE_TYPES.contains(&kind))
                    || issue["location"].as_array().is_some_and(|location| {
                        location
                            .iter()
                            .any(|part| part.as_u64().is_some_and(|index| index > 4095))
                    })
                {
                    return Err(INVALID.to_owned());
                }
            }
        }
        let occurred = entry["occurred_at_unix_ms"]
            .as_u64()
            .filter(|number| *number <= 9_007_199_254_740_991)
            .ok_or_else(|| INVALID.to_owned())?;
        let line = entry["frame_line"]
            .as_u64()
            .filter(|number| *number <= 2_147_483_647)
            .ok_or_else(|| INVALID.to_owned())?;
        let trace_ref = entry["trace_ref"]
            .as_str()
            .filter(|text| {
                text.len() == 20
                    && text
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
            .ok_or_else(|| INVALID.to_owned())?;
        failures.push(json!({
            "occurred_at_unix_ms": occurred,
            "operation": operation,
            "trace_ref": trace_ref,
            "error_code": code,
            "exception_type": entry["exception_type"],
            "validation_model": entry["validation_model"],
            "frame_owner": safe_failure_token(entry, "frame_owner", INVALID)?,
            "frame_function": safe_failure_token(entry, "frame_function", INVALID)?,
            "frame_line": line,
            "issues": redacted_failure_issues(&entry["issues"],
                if management { MANAGEMENT_FIELDS } else { FIELDS }, INVALID)?,
        }));
    }
    Ok(json!({
        "schema_version": "2.0",
        "operation": "llm.observation.request.failures.result",
        "failures": failures,
        "truncated": value["truncated"].as_bool().ok_or_else(|| INVALID.to_owned())?,
    }))
}

fn safe_workbench_frame_owner(owner: &str) -> bool {
    owner == "core.yichen_llm_workbench.v2"
        || owner
            .strip_prefix("core.yichen_llm_workbench.v2.")
            .is_some_and(|suffix| {
                suffix.split('.').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                })
            })
}

fn bounded_diagnostic_number(
    value: &Value,
    key: &str,
    max: u64,
    invalid: &str,
) -> Result<u64, String> {
    value[key]
        .as_u64()
        .filter(|number| *number <= max)
        .ok_or_else(|| invalid.to_owned())
}

fn redacted_workbench_worker_failures(value: &Value) -> Result<Value, String> {
    const INVALID: &str = "agent.worker_failures_response_invalid";
    const MAX_INTEGER: u64 = 9_007_199_254_740_991;
    const FIELDS: &[&str] = &[
        "schema_version",
        "execution_id",
        "execution_ref",
        "step_id",
        "attempt_id",
        "generation",
        "state",
        "status",
        "phase",
        "model_ref",
        "provider",
        "model",
        "goal",
        "summary",
        "criteria",
        "acceptance_contract",
        "output_schema_ref",
        "context",
        "business_input",
        "policy",
        "plan_id",
        "plan_item_id",
        "parent_revision",
        "identity",
        "identity_sha256",
        "failure_class",
        "failure_code",
        "retryable",
        "message",
        "operation",
        "task_port_ref",
        "caller_idempotency_key",
        "asset_bindings",
        "field",
    ];
    if value.is_null() {
        return Ok(Value::Null);
    }
    let entries = value
        .as_array()
        .filter(|items| items.len() <= 2)
        .ok_or_else(|| INVALID.to_owned())?;
    let mut stages = BTreeSet::new();
    let mut previous_time = 0;
    let mut failures = Vec::with_capacity(entries.len());
    for entry in entries {
        let stage = entry["stage"]
            .as_str()
            .filter(|stage| matches!(*stage, "driver.worker.primary" | "driver.worker.closure"))
            .ok_or_else(|| INVALID.to_owned())?;
        let occurred =
            bounded_diagnostic_number(entry, "occurred_at_unix_ms", MAX_INTEGER, INVALID)?;
        if !stages.insert(stage)
            || occurred < previous_time
            || !matches!(
                entry["exception_type"].as_str(),
                Some(
                    "AssertionError"
                        | "OSError"
                        | "RuntimeError"
                        | "TimeoutError"
                        | "TypeError"
                        | "ValidationError"
                        | "ValueError"
                        | "UnknownError"
                )
            )
        {
            return Err(INVALID.to_owned());
        }
        previous_time = occurred;
        let owner = safe_failure_token(entry, "frame_owner", INVALID)?;
        let function = safe_failure_token(entry, "frame_function", INVALID)?;
        let line = bounded_diagnostic_number(entry, "frame_line", 2_147_483_647, INVALID)?;
        if (owner == "unknown" && (function != "unknown" || line != 0))
            || (owner != "unknown" && (!safe_workbench_frame_owner(&owner) || line == 0))
        {
            return Err(INVALID.to_owned());
        }
        let model = if entry["validation_model"].is_null() {
            Value::Null
        } else {
            json!(safe_failure_token(entry, "validation_model", INVALID)?)
        };
        let issues = entry["issues"]
            .as_array()
            .filter(|items| items.len() <= 8)
            .ok_or_else(|| INVALID.to_owned())?;
        for issue in issues {
            let location = issue["location"]
                .as_array()
                .filter(|items| items.len() <= 12)
                .ok_or_else(|| INVALID.to_owned())?;
            if location
                .iter()
                .any(|item| !item.is_string() && item.as_u64().is_none_or(|n| n > 4096))
            {
                return Err(INVALID.to_owned());
            }
        }
        let mut safe = json!({
            "stage": stage, "occurred_at_unix_ms": occurred,
            "exception_type": entry["exception_type"], "validation_model": model,
            "frame_owner": owner, "frame_function": function, "frame_line": line,
            "issues": redacted_failure_issues(&entry["issues"], FIELDS, INVALID)?,
            "fence_rejection": null,
        });
        for key in ["errno", "winerror"] {
            safe[key] = if entry[key].is_null() {
                Value::Null
            } else {
                let number = entry[key]
                    .as_i64()
                    .filter(|n| (-2_147_483_648..=2_147_483_647).contains(n))
                    .ok_or_else(|| INVALID.to_owned())?;
                json!(number)
            };
        }
        if !entry["fence_rejection"].is_null() {
            let fence = entry["fence_rejection"]
                .as_object()
                .ok_or_else(|| INVALID.to_owned())?;
            let mut projection = serde_json::Map::new();
            for key in [
                "head_mismatch",
                "generation_mismatch",
                "identity_mismatch",
                "deadline_expired",
                "deadline_mismatch",
                "session_state_invalid",
            ] {
                let item = fence.get(key).unwrap_or(&Value::Null);
                if !item.is_null() && !item.is_boolean() {
                    return Err(INVALID.to_owned());
                }
                projection.insert(key.to_owned(), item.clone());
            }
            for key in [
                "expected_sequence",
                "current_sequence",
                "expected_generation",
                "current_generation",
                "observed_at_unix_ms",
                "deadline_unix_ms",
                "expected_deadline_unix_ms",
            ] {
                let item = fence.get(key).unwrap_or(&Value::Null);
                if !item.is_null() && item.as_u64().is_none_or(|n| n > MAX_INTEGER) {
                    return Err(INVALID.to_owned());
                }
                projection.insert(key.to_owned(), item.clone());
            }
            safe["fence_rejection"] = Value::Object(projection);
        }
        failures.push(safe);
    }
    Ok(Value::Array(failures))
}

fn redacted_workbench_progress(value: &Value) -> Result<Value, String> {
    const INVALID: &str = "agent.workbench_progress_response_invalid";
    if value.is_null() {
        return Ok(Value::Null);
    }
    let mut safe = json!({"cycle_phase": safe_failure_token(value, "cycle_phase", INVALID)?});
    for key in ["latest_controller_yield", "blocked_head_sha256_prefix"] {
        safe[key] = if value[key].is_null() {
            Value::Null
        } else {
            json!(safe_failure_token(value, key, INVALID)?)
        };
    }
    for (key, allowed) in [
        (
            "latest_decoded_proposal_kind",
            &["progress", "consultation", "terminal"][..],
        ),
        (
            "latest_decoded_proposal_state",
            &["none", "pending", "applied"][..],
        ),
    ] {
        safe[key] = if value[key].is_null() {
            Value::Null
        } else {
            let token = value[key]
                .as_str()
                .filter(|token| allowed.contains(token))
                .ok_or_else(|| INVALID.to_owned())?;
            json!(token)
        };
    }
    for key in [
        "open_prepared_step_count",
        "closed_step_count",
        "provider_intent_count",
        "provider_completed_count",
        "provider_outcome_unknown_count",
        "child_result_count",
        "child_review_pending_count",
        "child_reviewed_count",
        "child_reconciled_count",
        "plan_ready_count",
        "plan_active_count",
        "plan_eligible_count",
    ] {
        safe[key] = json!(bounded_diagnostic_number(
            value,
            key,
            2_147_483_647,
            INVALID
        )?);
    }
    Ok(safe)
}

fn redacted_stack_observation(value: &Value) -> Result<Value, String> {
    const INVALID: &str = "agent.stack_profile_response_invalid";
    let role = value["role"]
        .as_str()
        .filter(|role| {
            matches!(
                *role,
                "worker" | "writer-lock-waiter" | "writer-lock-holder" | "holder-unobserved"
            )
        })
        .ok_or_else(|| INVALID.to_owned())?;
    let state = value["state"]
        .as_str()
        .filter(|state| matches!(*state, "observed" | "unknown" | "unobserved"))
        .ok_or_else(|| INVALID.to_owned())?;
    let frames = value["frames"]
        .as_array()
        .filter(|items| items.len() <= 8)
        .ok_or_else(|| INVALID.to_owned())?;
    if (state == "observed") == frames.is_empty()
        || (role == "holder-unobserved") != (state == "unobserved")
    {
        return Err(INVALID.to_owned());
    }
    let mut safe_frames = Vec::with_capacity(frames.len());
    for frame in frames {
        let module = safe_failure_token(frame, "module", INVALID)?;
        let line = bounded_diagnostic_number(frame, "line", 2_147_483_647, INVALID)?;
        if !safe_workbench_frame_owner(&module) || line == 0 {
            return Err(INVALID.to_owned());
        }
        safe_frames.push(json!({
            "module": module, "function": safe_failure_token(frame, "function", INVALID)?, "line": line,
        }));
    }
    Ok(json!({"role": role, "state": state, "frames": safe_frames}))
}

fn redacted_stack_edge_samples(value: &Value, limit: usize) -> Result<Value, String> {
    const INVALID: &str = "agent.stack_profile_response_invalid";
    if value.is_null() {
        return Ok(Value::Null);
    }
    let samples = value
        .as_array()
        .filter(|items| items.len() <= limit)
        .ok_or_else(|| INVALID.to_owned())?;
    let mut safe = Vec::with_capacity(samples.len());
    let mut previous = 0;
    for sample in samples {
        let offset = bounded_diagnostic_number(sample, "offset_ms", 900_000, INVALID)?;
        if offset < previous {
            return Err(INVALID.to_owned());
        }
        previous = offset;
        let observations = sample["observations"]
            .as_array()
            .filter(|items| items.len() <= 2)
            .ok_or_else(|| INVALID.to_owned())?;
        safe.push(
            json!({"offset_ms": offset, "observations": observations.iter()
            .map(redacted_stack_observation).collect::<Result<Vec<_>, _>>()?}),
        );
    }
    Ok(json!(safe))
}

fn valid_workbench_timing_probe_operation(value: &str) -> bool {
    WORKBENCH_TIMING_PROBE_OPERATIONS.contains(&value)
}

fn valid_workbench_timing_probe_subject(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn valid_workbench_timing_lock_operation(value: &str) -> bool {
    value == "unattributed" || valid_workbench_timing_probe_operation(value)
}

fn valid_workbench_timing_release_probe(resource: &str, phase: &str, outcome: &str) -> bool {
    match (resource, phase) {
        ("provider-session", "before-terminal") => {
            matches!(outcome, "started" | "released" | "returned" | "failed")
        }
        ("managed-inputs", "after-terminal-report-ack") => {
            matches!(outcome, "started" | "released" | "failed")
        }
        _ => false,
    }
}

fn redacted_workbench_stack_lock_links(value: &Value) -> Result<Value, String> {
    const INVALID: &str = "agent.stack_profile_response_invalid";
    let items = value
        .as_array()
        .filter(|items| items.len() <= 64)
        .ok_or_else(|| INVALID.to_owned())?;
    let mut links = BTreeSet::new();
    let mut safe = Vec::with_capacity(items.len());
    for item in items {
        let waiter_operation = safe_failure_token(item, "waiter_operation", INVALID)?;
        let holder_operation = safe_failure_token(item, "holder_operation", INVALID)?;
        if !valid_workbench_timing_lock_operation(&waiter_operation)
            || !valid_workbench_timing_lock_operation(&holder_operation)
            || !links.insert((waiter_operation.clone(), holder_operation.clone()))
        {
            return Err(INVALID.to_owned());
        }
        let sample_count = bounded_diagnostic_number(item, "sample_count", 2_147_483_647, INVALID)?;
        if sample_count == 0 {
            return Err(INVALID.to_owned());
        }
        safe.push(json!({
            "waiter_operation": waiter_operation,
            "holder_operation": holder_operation,
            "sample_count": sample_count,
        }));
    }
    Ok(json!(safe))
}

fn redacted_workbench_timing_probe_metrics(value: &Value) -> Result<Value, String> {
    const INVALID: &str = "agent.timing_response_invalid";
    let items = value
        .as_array()
        .filter(|items| items.len() <= 96)
        .ok_or_else(|| INVALID.to_owned())?;
    let mut keys = BTreeSet::new();
    let mut global_count = 0usize;
    let mut subject_count = 0usize;
    let mut safe = Vec::with_capacity(items.len());
    for item in items {
        let operation = safe_failure_token(item, "operation", INVALID)?;
        let origin = item["origin"]
            .as_str()
            .filter(|origin| matches!(*origin, "business" | "diagnostic"))
            .map(str::to_owned)
            .ok_or_else(|| INVALID.to_owned())?;
        if !valid_workbench_timing_probe_operation(&operation) {
            return Err(INVALID.to_owned());
        }
        // The source field is already a Step/Attempt-derived opaque alias;
        // never accept or expose the underlying identity values here.
        let subject_sha256 = if item["subject_sha256"].is_null() {
            None
        } else {
            Some(
                item["subject_sha256"]
                    .as_str()
                    .filter(|subject| valid_workbench_timing_probe_subject(subject))
                    .map(str::to_owned)
                    .ok_or_else(|| INVALID.to_owned())?,
            )
        };
        if subject_sha256.is_some() {
            subject_count += 1;
        } else {
            global_count += 1;
        }
        if global_count > 64
            || subject_count > 32
            || !keys.insert((origin.clone(), operation.clone(), subject_sha256.clone()))
        {
            return Err(INVALID.to_owned());
        }
        let count = bounded_diagnostic_number(item, "count", 2_147_483_647, INVALID)?;
        let total_ms = bounded_diagnostic_number(item, "total_ms", 1_800_000, INVALID)?;
        let max_ms = bounded_diagnostic_number(item, "max_ms", 1_800_000, INVALID)?;
        let total_units =
            bounded_diagnostic_number(item, "total_units", MAX_JSON_SAFE_INTEGER, INVALID)?;
        let max_units =
            bounded_diagnostic_number(item, "max_units", MAX_JSON_SAFE_INTEGER, INVALID)?;
        if max_ms > total_ms || max_units > total_units {
            return Err(INVALID.to_owned());
        }
        safe.push(json!({
            "operation": operation,
            "origin": origin,
            "subject_sha256": subject_sha256,
            "count": count,
            "total_ms": total_ms,
            "max_ms": max_ms,
            "total_units": total_units,
            "max_units": max_units,
        }));
    }
    Ok(json!(safe))
}

fn redacted_workbench_timing_release_probes(value: &Value) -> Result<Value, String> {
    const INVALID: &str = "agent.timing_response_invalid";
    let items = value
        .as_array()
        .filter(|items| items.len() <= 16)
        .ok_or_else(|| INVALID.to_owned())?;
    let mut previous_sequence = 0;
    let mut safe = Vec::with_capacity(items.len());
    for item in items {
        let sequence = bounded_diagnostic_number(item, "sequence", 16, INVALID)?;
        let resource = safe_failure_token(item, "resource", INVALID)?;
        let phase = safe_failure_token(item, "phase", INVALID)?;
        let outcome = safe_failure_token(item, "outcome", INVALID)?;
        if sequence <= previous_sequence
            || !valid_workbench_timing_release_probe(&resource, &phase, &outcome)
        {
            return Err(INVALID.to_owned());
        }
        previous_sequence = sequence;
        safe.push(json!({
            "sequence": sequence,
            "resource": resource,
            "phase": phase,
            "outcome": outcome,
            "offset_ms": bounded_diagnostic_number(item, "offset_ms", 1_800_000, INVALID)?,
        }));
    }
    Ok(json!(safe))
}

fn redacted_workbench_stack_profile(value: &Value) -> Result<Value, String> {
    const INVALID: &str = "agent.stack_profile_response_invalid";
    if value.is_null() {
        return Ok(Value::Null);
    }
    if value["mode"] != "first-party-stacks" || value["sample_interval_ms"] != 100 {
        return Err(INVALID.to_owned());
    }
    let sample_count = bounded_diagnostic_number(value, "sample_count", 9216, INVALID)?;
    let dropped = bounded_diagnostic_number(value, "dropped_sample_count", 27648, INVALID)?;
    let groups = value["groups"]
        .as_array()
        .filter(|items| items.len() <= 64)
        .ok_or_else(|| INVALID.to_owned())?;
    let mut safe_groups = Vec::with_capacity(groups.len());
    for group in groups {
        let mut observation = redacted_stack_observation(group)?;
        let count = bounded_diagnostic_number(group, "sample_count", 9216, INVALID)?;
        let first = bounded_diagnostic_number(group, "first_offset_ms", 900_000, INVALID)?;
        let last = bounded_diagnostic_number(group, "last_offset_ms", 900_000, INVALID)?;
        if count == 0 || count > sample_count || first > last {
            return Err(INVALID.to_owned());
        }
        observation["sample_count"] = json!(count);
        observation["first_offset_ms"] = json!(first);
        observation["last_offset_ms"] = json!(last);
        observation["estimated_wall_ms"] = json!(bounded_diagnostic_number(
            group,
            "estimated_wall_ms",
            900_000,
            INVALID
        )?);
        safe_groups.push(observation);
    }
    let mut projection = json!({
        "mode": "first-party-stacks", "sample_interval_ms": 100, "sample_count": sample_count,
        "dropped_sample_count": dropped,
        "profile_truncated": value["profile_truncated"].as_bool().ok_or_else(|| INVALID.to_owned())?,
        "groups": safe_groups,
        "head_samples": redacted_stack_edge_samples(&value["head_samples"], 8)?,
        "tail_samples": redacted_stack_edge_samples(&value["tail_samples"], 16)?,
        "lock_links": redacted_workbench_stack_lock_links(&value["lock_links"] )?,
    });
    if !value["grouping"].is_null() {
        if value["grouping"] != "role-state-function-stack" {
            return Err(INVALID.to_owned());
        }
        let represented =
            bounded_diagnostic_number(value, "represented_sample_count", sample_count, INVALID)?;
        let evicted =
            bounded_diagnostic_number(value, "evicted_observation_count", dropped, INVALID)?;
        let retained_ticks: u64 = safe_groups
            .iter()
            .filter(|group| {
                matches!(
                    group["role"].as_str(),
                    Some("worker" | "writer-lock-waiter")
                )
            })
            .map(|group| group["sample_count"].as_u64().unwrap_or(0))
            .sum();
        if represented != retained_ticks {
            return Err(INVALID.to_owned());
        }
        let (first, last) = if sample_count == 0 {
            if !value["first_sample_offset_ms"].is_null()
                || !value["last_sample_offset_ms"].is_null()
            {
                return Err(INVALID.to_owned());
            }
            (Value::Null, Value::Null)
        } else {
            let first =
                bounded_diagnostic_number(value, "first_sample_offset_ms", 900_000, INVALID)?;
            let last = bounded_diagnostic_number(value, "last_sample_offset_ms", 900_000, INVALID)?;
            if first > last {
                return Err(INVALID.to_owned());
            }
            (json!(first), json!(last))
        };
        projection["grouping"] = json!("role-state-function-stack");
        projection["represented_sample_count"] = json!(represented);
        projection["evicted_observation_count"] = json!(evicted);
        projection["first_sample_offset_ms"] = first;
        projection["last_sample_offset_ms"] = last;
        for (key, edge, expected) in [
            ("head_samples", 0, &projection["first_sample_offset_ms"]),
            (
                "tail_samples",
                projection["tail_samples"]
                    .as_array()
                    .map_or(0, |items| items.len().saturating_sub(1)),
                &projection["last_sample_offset_ms"],
            ),
        ] {
            if let Some(samples) = projection[key].as_array()
                && !samples.is_empty()
                && (samples.len() as u64 > sample_count || samples[edge]["offset_ms"] != *expected)
            {
                return Err(INVALID.to_owned());
            }
        }
    }
    Ok(projection)
}

fn redacted_workbench_timing(value: &Value) -> Result<Value, String> {
    const INVALID: &str = "agent.timing_response_invalid";
    const MAX_INTEGER: u64 = 9_007_199_254_740_991;
    if value.is_null() {
        return Ok(Value::Null);
    }
    let number = |item: &Value, key: &str, max: u64| {
        item[key]
            .as_u64()
            .filter(|number| *number <= max)
            .ok_or_else(|| INVALID.to_owned())
    };
    let token = |item: &Value, key: &str| -> Result<String, String> {
        item[key]
            .as_str()
            .filter(|text| {
                !text.is_empty()
                    && text.len() <= 96
                    && text.as_bytes()[0].is_ascii_lowercase()
                    && text.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'_' | b'-' | b'.')
                    })
            })
            .map(str::to_owned)
            .ok_or_else(|| INVALID.to_owned())
    };
    let state = value["state"]
        .as_str()
        .filter(|state| matches!(*state, "capturing" | "complete" | "expired"))
        .ok_or_else(|| INVALID.to_owned())?;
    let captured = number(value, "captured_at_unix_ms", MAX_INTEGER)?;
    let completed = if value["completed_at_unix_ms"].is_null() {
        None
    } else {
        Some(number(value, "completed_at_unix_ms", MAX_INTEGER)?)
    };
    if (state == "capturing") != completed.is_none()
        || completed.is_some_and(|completed| completed < captured)
    {
        return Err(INVALID.to_owned());
    }
    let spans = value["spans"]
        .as_array()
        .filter(|items| items.len() <= 64)
        .ok_or_else(|| INVALID.to_owned())?;
    let counters = value["counters"]
        .as_array()
        .filter(|items| items.len() <= 32)
        .ok_or_else(|| INVALID.to_owned())?;
    let mut previous_sequence = 0;
    let mut safe_spans = Vec::with_capacity(spans.len());
    for span in spans {
        let sequence = number(span, "sequence", 64)?;
        if sequence <= previous_sequence
            || !matches!(span["outcome"].as_str(), Some("completed" | "failed"))
        {
            return Err(INVALID.to_owned());
        }
        previous_sequence = sequence;
        safe_spans.push(json!({
            "sequence": sequence,
            "stage": token(span, "stage")?,
            "started_offset_ms": number(span, "started_offset_ms", crate::workbench_timeline::MAX_WINDOW_MS)?,
            "duration_ms": number(span, "duration_ms", crate::workbench_timeline::MAX_WINDOW_MS)?,
            "outcome": span["outcome"],
        }));
    }
    let mut operations = BTreeSet::new();
    let mut safe_counters = Vec::with_capacity(counters.len());
    for counter in counters {
        let operation = token(counter, "operation")?;
        let count = number(counter, "count", MAX_INTEGER)?;
        let total = number(counter, "total_ms", MAX_INTEGER)?;
        let max = number(counter, "max_ms", MAX_INTEGER)?;
        if !operations.insert(operation.clone()) || count == 0 || max > total {
            return Err(INVALID.to_owned());
        }
        safe_counters.push(json!({
            "operation": operation, "count": count, "total_ms": total, "max_ms": max,
        }));
    }
    let probe_metrics = redacted_workbench_timing_probe_metrics(&value["probe_metrics"])?;
    let probe_global_truncated = value["probe_global_truncated"]
        .as_bool()
        .ok_or_else(|| INVALID.to_owned())?;
    let probe_subject_truncated = value["probe_subject_truncated"]
        .as_bool()
        .ok_or_else(|| INVALID.to_owned())?;
    let release_probes = redacted_workbench_timing_release_probes(&value["release_probes"])?;
    let truncated = value["truncated"]
        .as_bool()
        .ok_or_else(|| INVALID.to_owned())?;
    if (probe_global_truncated || probe_subject_truncated) && !truncated {
        return Err(INVALID.to_owned());
    }
    let mut measurements = serde_json::Map::new();
    for key in [
        "worker_wall_ms",
        "worker_thread_cpu_ms",
        "provider_submit_and_wait_wall_ms",
        "unattributed_worker_wall_ms",
    ] {
        let measurement = if value[key].is_null() {
            Value::Null
        } else {
            json!(number(
                value,
                key,
                crate::workbench_timeline::MAX_WINDOW_MS
            )?)
        };
        measurements.insert(key.to_owned(), measurement);
    }
    match (
        measurements["worker_wall_ms"].as_u64(),
        measurements["provider_submit_and_wait_wall_ms"].as_u64(),
        measurements["unattributed_worker_wall_ms"].as_u64(),
    ) {
        (None, None, None) if measurements["worker_thread_cpu_ms"].is_null() => {}
        (Some(wall), Some(provider), Some(unattributed)) if provider + unattributed == wall => {}
        _ => return Err(INVALID.to_owned()),
    }
    let mut projection = json!({
        "state": state,
        "captured_at_unix_ms": captured,
        "completed_at_unix_ms": completed,
        "spans": safe_spans,
        "counters": safe_counters,
        "probe_metrics": probe_metrics,
        "probe_global_truncated": probe_global_truncated,
        "probe_subject_truncated": probe_subject_truncated,
        "release_probes": release_probes,
        "timeline": crate::workbench_timeline::project_timeline(&value["timeline"]).map_err(str::to_owned)?,
        "profile": redacted_workbench_stack_profile(&value["profile"])?,
        "truncated": truncated,
    });
    projection
        .as_object_mut()
        .expect("timing projection is an object")
        .extend(measurements);
    Ok(projection)
}

fn handle_workbench_process_capture(app: &AppHandle) -> Result<Value, String> {
    let person_id = authenticated_person_id(app)?;
    let value = app
        .state::<DesktopLlmWorkbenchState>()
        .independent_process_diagnostics();
    if authenticated_person_id(app)? != person_id {
        return Err("agent.identity_changed".to_owned());
    }
    Ok(value)
}

async fn handle_workbench_diagnostics(app: &AppHandle) -> Result<Value, String> {
    let person_id = authenticated_person_id(app)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let diagnostics = workbench
            .process_diagnostics(&person_id)
            .map_err(|code| code.to_owned())?;
        let recent_task_failures = match build_trace_context() {
            Ok(trace) => {
                let request = LlmWorkbenchTaskListPayload {
                    lifecycle_states: Vec::new(),
                    terminal_dispositions: vec!["failed".to_owned(), "blocked".to_owned()],
                    limit: MAX_CORRELATED_WORKBENCH_FAILURES as u64,
                    cursor: None,
                };
                match workbench.task_list(&person_id, trace, request) {
                    Ok(result) => {
                        let page = redacted_workbench_task_list(
                            &result,
                            MAX_CORRELATED_WORKBENCH_FAILURES,
                        )?;
                        json!({
                            "status": "available",
                            "limit": MAX_CORRELATED_WORKBENCH_FAILURES,
                            "failures": page["tasks"],
                            "next_cursor": page["next_cursor"],
                        })
                    }
                    Err(error) => json!({
                        "status": "unavailable",
                        "error_code": error,
                    }),
                }
            }
            Err(_) => json!({"status": "trace_unavailable"}),
        };
        let mut value = redact_protected_json(&diagnostics);
        if let Some(object) = value.as_object_mut() {
            object.insert(
                "diagnostic_scope".to_owned(),
                Value::String("workbench_process_and_recent_task_failures".to_owned()),
            );
            object.insert("recent_task_failures".to_owned(), recent_task_failures);
        }
        if authenticated_person_id(&app)? != person_id {
            return Err("agent.identity_changed".to_owned());
        }
        Ok(value)
    })
    .await
    .map_err(|_| "agent.task_read_failed".to_owned())?
}

async fn handle_external_login_start(
    app: &AppHandle,
    request: ExternalIndexV2LoginStartRequest,
) -> Result<Value, String> {
    if request.password.is_some() || request.login_method.as_deref() == Some("password") {
        return Err("agent.external_login_qr_only".to_owned());
    }
    let envelope = build_envelope(RESOURCE_MANAGER_EXTERNAL_V2_LOGIN_START_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_external_v2_login_start(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    serde_json::to_value(response).map_err(|_| "agent.response_encode_failed".to_owned())
}

async fn handle_external_login_poll(
    app: &AppHandle,
    request: ExternalIndexV2LoginPollRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_EXTERNAL_V2_LOGIN_POLL_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_external_v2_login_poll(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    let value =
        serde_json::to_value(response).map_err(|_| "agent.response_encode_failed".to_owned())?;
    Ok(redact_external_login_identity(&value))
}

async fn handle_external_login_cancel(
    app: &AppHandle,
    request: ExternalIndexV2LoginCancelRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_EXTERNAL_V2_LOGIN_CANCEL_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_external_v2_login_cancel(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    serde_json::to_value(response).map_err(|_| "agent.response_encode_failed".to_owned())
}

async fn handle_external_login_status(
    app: &AppHandle,
    request: ExternalIndexV2LoginStatusRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_EXTERNAL_V2_LOGIN_STATUS_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_external_v2_login_status(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    let value =
        serde_json::to_value(response).map_err(|_| "agent.response_encode_failed".to_owned())?;
    Ok(redact_external_login_identity(&value))
}

fn redact_external_login_identity(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| key.as_str() != "account_name")
                .map(|(key, value)| (key.clone(), redact_external_login_identity(value)))
                .collect(),
        ),
        Value::Array(values) => {
            Value::Array(values.iter().map(redact_external_login_identity).collect())
        }
        _ => value.clone(),
    }
}

fn authenticated_person_id(app: &AppHandle) -> Result<String, String> {
    app.state::<DesktopIdentityState>()
        .authenticated_person_id()
        .map_err(|_| "agent.identity_unavailable".to_owned())?
        .ok_or_else(|| "agent.authentication_required".to_owned())
}

fn redact_protected_json(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| {
                    !matches!(
                        key.as_str(),
                        "api_key"
                            | "authorization"
                            | "content"
                            | "context"
                            | "final_output"
                            | "goal"
                            | "message"
                            | "parameters"
                            | "person_id"
                            | "prompt"
                            | "request"
                            | "safe_params"
                            | "secret"
                            | "stderr_tail"
                            | "token"
                    )
                })
                .map(|(key, value)| (key.clone(), redact_protected_json(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact_protected_json).collect()),
        _ => value.clone(),
    }
}

fn safe_index_ready_resource(
    resource: &ResourceManagerResourceInfo,
) -> IndexReadyResourceProjection {
    let classifications =
        resource
            .index_stage
            .fact_snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .classifications
                    .iter()
                    .filter_map(|classification| {
                        classification.effective().classification_id.as_ref().map(
                            |classification_id| {
                                (classification.item_id.as_str(), classification_id.as_str())
                            },
                        )
                    })
                    .collect::<BTreeMap<_, _>>()
            })
            .unwrap_or_default();
    IndexReadyResourceProjection {
        entry_id: resource.entry_id.clone(),
        package_name: resource.package_name.clone(),
        record_revision: resource.record_revision,
        boundary_kind: resource.script_facts.boundary_kind,
        primary_entry_ref: resource.script_facts.primary_entry_ref.clone(),
        completed_stages: resource.index_execution.completed_stages.clone(),
        items: resource
            .items
            .iter()
            .map(|item| IndexReadyItemProjection {
                item_id: item.item_id.clone(),
                stage1_classification_id: classifications
                    .get(item.item_id.as_str())
                    .map(|value| (*value).to_owned()),
            })
            .collect(),
    }
}

fn stage3_projection_key_is_protected(key: &str, allow_source_preview: bool) -> bool {
    matches!(
        key,
        "owner_id"
            | "workspace_id"
            | "controlled_file_reference_id"
            | "managed_ref"
            | "published_by"
            | "decided_by"
            | "detail"
    ) || key.starts_with("credential_")
        || key.starts_with("absolute_")
        || key.ends_with("_absolute_path")
        || (!allow_source_preview && key == "preview")
}

fn redact_stage3_json(value: &Value, allow_source_preview: bool) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| !stage3_projection_key_is_protected(key, allow_source_preview))
                .map(|(key, value)| (key.clone(), redact_stage3_json(value, allow_source_preview)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| redact_stage3_json(item, allow_source_preview))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn safe_stage3_outcome<T: Serialize>(
    outcome: CommandOutcome<T>,
    allow_source_preview: bool,
) -> Result<Value, String> {
    match outcome {
        CommandOutcome::Succeeded { data } => serde_json::to_value(data)
            .map(|value| redact_stage3_json(&value, allow_source_preview))
            .map_err(|_| "agent.response_encode_failed".to_owned()),
        CommandOutcome::Failed { error } => Err(error.code.clone()),
    }
}

fn control_plane_projection_key_is_protected(key: &str) -> bool {
    matches!(
        key,
        "owner_id"
            | "actor_id"
            | "person_id"
            | "workspace_id"
            | "claimed_by"
            | "declared_by"
            | "published_by"
            | "decided_by"
            | "api_key"
            | "authorization"
            | "credential"
            | "password"
            | "path"
            | "protected_context"
            | "secret"
            | "source_authority"
            | "token"
            | "controlled_file_reference_id"
            | "controlled_ref"
            | "managed_ref"
            | "source_preview"
            | "preview"
    ) || key.starts_with("credential_")
        || key.starts_with("absolute_")
        || key.ends_with("_absolute_path")
        || key.ends_with("_path")
        || key.ends_with("_preview")
        || ((key.starts_with("controlled_") || key.starts_with("managed_"))
            && (key.ends_with("_ref")
                || key.ends_with("_reference")
                || key.ends_with("_reference_id")))
}

fn redact_resource_control_plane_json(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| !control_plane_projection_key_is_protected(key))
                .map(|(key, value)| (key.clone(), redact_resource_control_plane_json(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(redact_resource_control_plane_json)
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn safe_resource_control_plane_outcome<T: Serialize>(
    outcome: CommandOutcome<T>,
) -> Result<Value, String> {
    match outcome {
        CommandOutcome::Succeeded { data } => serde_json::to_value(data)
            .map(|value| redact_resource_control_plane_json(&value))
            .map_err(|_| "agent.response_encode_failed".to_owned()),
        CommandOutcome::Failed { error } => Err(error.code.clone()),
    }
}

async fn handle_resource_control_plane_list(
    app: &AppHandle,
    request: AgentResourceControlPlaneListRequest,
) -> Result<Value, String> {
    let request = request.into_contract(authenticated_person_id(app)?);
    request
        .validate()
        .map_err(|_| "resource.control_plane.request_invalid".to_owned())?;
    let envelope = build_envelope(RESOURCE_MANAGER_CONTROL_PLANE_LIST_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_control_plane_list(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_control_plane_outcome(response.outcome)
}

async fn handle_resource_control_plane_detail(
    app: &AppHandle,
    query: AgentResourceControlPlaneDetailQuery,
) -> Result<Value, String> {
    let resource_id = query
        .resource_id
        .parse::<u64>()
        .ok()
        .filter(|resource_id| *resource_id > 0)
        .ok_or_else(|| "resource.control_plane.request_invalid".to_owned())?;
    let request = ResourceControlPlaneDetailRequest {
        owner_id: authenticated_person_id(app)?,
        resource_id,
    };
    request
        .validate()
        .map_err(|_| "resource.control_plane.request_invalid".to_owned())?;
    let envelope = build_envelope(RESOURCE_MANAGER_CONTROL_PLANE_DETAIL_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_control_plane_detail(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_control_plane_outcome(response.outcome)
}

async fn handle_resource_control_plane_task_list(
    app: &AppHandle,
    request: AgentResourceControlPlaneTaskListRequest,
) -> Result<Value, String> {
    let request = request.into_contract(authenticated_person_id(app)?);
    request
        .validate()
        .map_err(|_| "resource.control_plane.request_invalid".to_owned())?;
    let envelope = build_envelope(RESOURCE_MANAGER_CONTROL_PLANE_TASK_LIST_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_control_plane_task_list(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_control_plane_outcome(response.outcome)
}

fn stage1_review_legacy_unit_matches(
    unit: &ResourceIndexReviewUnitView,
    request: &AgentStage1ReviewLoadRequest,
) -> bool {
    if request.session_id.is_some() || request.target_id.is_some() {
        return false;
    }
    let (entry_id, unit_id) = match unit {
        ResourceIndexReviewUnitView::Fact {
            entry_id, unit_id, ..
        }
        | ResourceIndexReviewUnitView::Boundary {
            entry_id, unit_id, ..
        } => (entry_id, unit_id),
    };
    request
        .entry_id
        .as_deref()
        .is_none_or(|expected| expected == entry_id)
        && request
            .unit_id
            .as_deref()
            .is_none_or(|expected| expected == unit_id)
}

fn filter_stage1_review_load_result(
    mut result: ResourceIndexReviewLoadResult,
    request: &AgentStage1ReviewLoadRequest,
) -> ResourceIndexReviewLoadResult {
    let mut remaining = request.limit();
    result.units.retain(|unit| {
        let keep = remaining > 0 && stage1_review_legacy_unit_matches(unit, request);
        if keep {
            remaining -= 1;
        }
        keep
    });

    for projection in &mut result.stage1_direct_reviews {
        let session_matches = request
            .session_id
            .as_deref()
            .is_none_or(|expected| expected == projection.session_id.as_str());
        projection.units.retain(|unit| {
            let binding_matches = unit.review_binding.as_ref().is_some_and(|binding| {
                request
                    .entry_id
                    .as_deref()
                    .is_none_or(|expected| expected == binding.entry_id.as_str())
                    && request
                        .unit_id
                        .as_deref()
                        .is_none_or(|expected| expected == binding.unit_id.as_str())
            });
            let target_matches = request
                .target_id
                .as_deref()
                .is_none_or(|expected| expected == unit.boundary.candidate_id.as_str());
            session_matches && binding_matches && target_matches
        });
    }
    result.stage1_direct_reviews.retain(|projection| {
        let keep = remaining > 0 && !projection.units.is_empty();
        if keep {
            remaining -= 1;
        }
        keep
    });

    result.stage1_direct_structure_reviews.retain(|projection| {
        let binding = &projection.review_binding;
        let keep = remaining > 0
            && request
                .session_id
                .as_deref()
                .is_none_or(|expected| expected == projection.session_id.as_str())
            && request
                .entry_id
                .as_deref()
                .is_none_or(|expected| expected == binding.entry_id.as_str())
            && request
                .unit_id
                .as_deref()
                .is_none_or(|expected| expected == binding.unit_id.as_str())
            && request.target_id.as_deref().is_none_or(|expected| {
                projection
                    .candidates
                    .iter()
                    .any(|candidate| candidate.candidate_id == expected)
            });
        if keep {
            remaining -= 1;
        }
        keep
    });
    result.invalid_entries.retain(|entry| {
        let keep = remaining > 0
            && request
                .entry_id
                .as_deref()
                .is_none_or(|expected| entry.entry_id.as_deref() == Some(expected))
            && request
                .unit_id
                .as_deref()
                .is_none_or(|expected| entry.record_label.as_deref() == Some(expected))
            && request.session_id.is_none()
            && request.target_id.is_none();
        if keep {
            remaining -= 1;
        }
        keep
    });
    result.review_required = !result.units.is_empty()
        || !result.stage1_direct_reviews.is_empty()
        || !result.stage1_direct_structure_reviews.is_empty()
        || !result.invalid_entries.is_empty();
    result
}

async fn handle_stage1_review_load(
    app: &AppHandle,
    request: AgentStage1ReviewLoadRequest,
) -> Result<Value, String> {
    request.validate()?;
    let envelope = build_envelope(
        RESOURCE_MANAGER_INDEX_REVIEW_LOAD_COMMAND,
        ResourceIndexReviewLoadRequest {},
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let response = resource_manager_index_review_load(app.clone(), identity, manager, envelope)
        .await
        .map_err(str::to_owned)?;
    match response.outcome {
        CommandOutcome::Succeeded { data } => {
            serde_json::to_value(filter_stage1_review_load_result(data, &request))
                .map(|value| redact_resource_review_json(&value))
                .map_err(|_| "agent.response_encode_failed".to_owned())
        }
        CommandOutcome::Failed { error } => Err(error.code),
    }
}

async fn handle_stage1_review_save(
    app: &AppHandle,
    request: ResourceIndexReviewSaveRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_INDEX_REVIEW_SAVE_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let response = resource_manager_index_review_save(app.clone(), identity, manager, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

fn review_projection_key_is_protected(key: &str) -> bool {
    matches!(
        key,
        "owner_id"
            | "actor_id"
            | "person_id"
            | "claimed_by"
            | "api_key"
            | "authorization"
            | "credential"
            | "password"
            | "path"
            | "protected_context"
            | "secret"
            | "source_authority"
            | "token"
            | "controlled_file_reference_id"
            | "managed_ref"
            | "published_by"
            | "decided_by"
    ) || key.starts_with("credential_")
        || key.starts_with("absolute_")
        || key.ends_with("_absolute_path")
}

fn stage1_review_input_has_protected_key(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, child)| {
            review_projection_key_is_protected(key)
                || key == "reviewed_by"
                || key == "now_unix_ms"
                || key == "current_time_unix_ms"
                || key == "requested_at_unix_ms"
                || key.ends_with("_at_unix_ms")
                || stage1_review_input_has_protected_key(child)
        }),
        Value::Array(items) => items.iter().any(stage1_review_input_has_protected_key),
        _ => false,
    }
}

fn resource_mutation_input_has_protected_key(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, child)| {
            matches!(
                key.as_str(),
                "plan"
                    | "plan_id"
                    | "plan_revision"
                    | "plan_sha256"
                    | "new_resource_id"
                    | "owner_id"
                    | "actor_id"
                    | "person_id"
                    | "workspace_id"
                    | "identity"
                    | "source_identity"
                    | "target_identity"
                    | "source_authority"
                    | "path"
                    | "absolute_path"
                    | "container_absolute_path"
                    | "credential_absolute_path"
                    | "controlled_file_reference_id"
                    | "managed_ref"
                    | "credential_file_name"
                    | "expected_source_fence_sha256"
                    | "source_fence_sha256"
                    | "credential"
                    | "password"
                    | "secret"
                    | "token"
                    | "api_key"
                    | "authorization"
            ) || key.starts_with("credential_")
                || key.starts_with("absolute_")
                || key.ends_with("_absolute_path")
                || key.ends_with("_at_unix_ms")
                || key.ends_with("_fence_sha256")
                || resource_mutation_input_has_protected_key(child)
        }),
        Value::Array(items) => items.iter().any(resource_mutation_input_has_protected_key),
        _ => false,
    }
}

fn redact_resource_review_json(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| !review_projection_key_is_protected(key))
                .map(|(key, value)| (key.clone(), redact_resource_review_json(value)))
                .collect(),
        ),
        Value::Array(items) => {
            Value::Array(items.iter().map(redact_resource_review_json).collect())
        }
        _ => value.clone(),
    }
}

fn safe_resource_review_outcome<T: Serialize>(outcome: CommandOutcome<T>) -> Result<Value, String> {
    match outcome {
        CommandOutcome::Succeeded { data } => serde_json::to_value(data)
            .map(|value| redact_resource_review_json(&value))
            .map_err(|_| "agent.response_encode_failed".to_owned()),
        CommandOutcome::Failed { error } => Err(error.code.clone()),
    }
}

fn valid_native_control_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

fn valid_review_header_fence(
    review_id: &str,
    expected_revision: u64,
    _expected_draft_revision: u64,
    _expected_decision_revision: u64,
    _expected_publication_revision: u64,
) -> bool {
    valid_native_control_id(review_id) && expected_revision > 0
}

async fn handle_resource_review_list(
    app: &AppHandle,
    request: ResourceReviewListFilter,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_REVIEW_LIST_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_review_list(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

fn safe_resource_review_batch_plan(plan: &ResourceReviewBatchPlan) -> Value {
    json!({
        "plan_sha256": plan.plan_sha256,
        "query_sha256": plan.query_sha256,
        "action": plan.action,
        "items": plan.items,
    })
}

async fn handle_resource_review_batch_plan(
    app: &AppHandle,
    cache: &AgentResourceReviewBatchPlanCache,
    request: ResourceReviewBatchPlanRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_REVIEW_BATCH_PLAN_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_review_batch_plan(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    match response.outcome {
        CommandOutcome::Succeeded { data } => {
            cache.insert(data.clone())?;
            Ok(safe_resource_review_batch_plan(&data))
        }
        CommandOutcome::Failed { error } => Err(error.code),
    }
}

async fn handle_resource_review_batch_execute(
    app: &AppHandle,
    cache: &AgentResourceReviewBatchPlanCache,
    request: AgentResourceReviewBatchExecuteRequest,
) -> Result<Value, String> {
    if request.plan_sha256.len() != 64
        || !request
            .plan_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("resource.review.batch_request_invalid".to_owned());
    }
    let plan = cache.load(&request.plan_sha256)?;
    let envelope = build_envelope(
        RESOURCE_MANAGER_REVIEW_BATCH_EXECUTE_COMMAND,
        ResourceReviewBatchExecuteRequest { plan },
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_review_batch_execute(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

fn safe_resource_mutation_outcome<T: Serialize>(
    outcome: CommandOutcome<T>,
) -> Result<Value, String> {
    match outcome {
        CommandOutcome::Succeeded { data } => {
            serde_json::to_value(data).map_err(|_| "agent.response_encode_failed".to_owned())
        }
        CommandOutcome::Failed { error } => Err(error.code),
    }
}

async fn handle_resource_mutation_plan(
    app: &AppHandle,
    request: ResourceManagerMutationPlanRequest,
) -> Result<Value, String> {
    request
        .validate()
        .map_err(|_| "resource.mutation.request_invalid".to_owned())?;
    let envelope = build_envelope(RESOURCE_MANAGER_MUTATION_PLAN_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let plans = app.state::<DesktopResourceMutationPlanState>();
    let response = resource_manager_mutation_plan(app.clone(), identity, plans, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_mutation_outcome(response.outcome)
}

async fn handle_resource_mutation_execute(
    app: &AppHandle,
    request: ResourceManagerMutationExecuteRequest,
) -> Result<Value, String> {
    request
        .validate()
        .map_err(|_| "resource.mutation.execute_request_invalid".to_owned())?;
    let envelope = build_envelope(RESOURCE_MANAGER_MUTATION_EXECUTE_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let plans = app.state::<DesktopResourceMutationPlanState>();
    let response = resource_manager_mutation_execute(app.clone(), identity, plans, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_mutation_outcome(response.outcome)
}

async fn handle_resource_review_detail(
    app: &AppHandle,
    request: ResourceManagerReviewDetailRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_REVIEW_DETAIL_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_review_detail(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_resource_review_events(
    app: &AppHandle,
    request: ResourceReviewEventListFilter,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_REVIEW_EVENTS_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_review_events(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_resource_review_claim(
    app: &AppHandle,
    request: ResourceManagerReviewClaimRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_REVIEW_CLAIM_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_review_claim(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_resource_review_release(
    app: &AppHandle,
    request: ResourceManagerReviewReleaseRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_REVIEW_RELEASE_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_review_release(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_resource_review_draft_save(
    app: &AppHandle,
    request: ResourceManagerReviewDraftSaveRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_REVIEW_DRAFT_SAVE_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_review_draft_save(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_resource_review_return(
    app: &AppHandle,
    request: ResourceManagerReviewCloseRequest,
) -> Result<Value, String> {
    if !valid_review_header_fence(
        &request.review_id,
        request.expected_revision,
        request.expected_draft_revision,
        request.expected_decision_revision,
        request.expected_publication_revision,
    ) || !valid_native_control_id(&request.reason_code)
        || request.note.chars().count() > 8_192
    {
        return Err("resource.review.request_invalid".to_owned());
    }
    let envelope = build_envelope(RESOURCE_MANAGER_REVIEW_RETURN_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let llm = app.state::<DesktopLlmWorkbenchState>();
    let response = resource_manager_review_return(app.clone(), identity, manager, llm, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_resource_review_reject(
    app: &AppHandle,
    request: ResourceManagerReviewCloseRequest,
) -> Result<Value, String> {
    if !valid_review_header_fence(
        &request.review_id,
        request.expected_revision,
        request.expected_draft_revision,
        request.expected_decision_revision,
        request.expected_publication_revision,
    ) || !valid_native_control_id(&request.reason_code)
        || request.note.chars().count() > 8_192
    {
        return Err("resource.review.request_invalid".to_owned());
    }
    let envelope = build_envelope(RESOURCE_MANAGER_REVIEW_REJECT_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let llm = app.state::<DesktopLlmWorkbenchState>();
    let response = resource_manager_review_reject(app.clone(), identity, manager, llm, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_resource_review_publish(
    app: &AppHandle,
    request: ResourceManagerReviewPublishRequest,
) -> Result<Value, String> {
    if !valid_review_header_fence(
        &request.review_id,
        request.expected_revision,
        request.expected_draft_revision,
        request.expected_decision_revision,
        request.expected_publication_revision,
    ) {
        return Err("resource.review.request_invalid".to_owned());
    }
    let envelope = build_envelope(RESOURCE_MANAGER_REVIEW_PUBLISH_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_review_publish(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_resource_review_reconcile(
    app: &AppHandle,
    request: ResourceManagerReviewReconcileRequest,
) -> Result<Value, String> {
    if !valid_review_header_fence(
        &request.review_id,
        request.expected_revision,
        request.expected_draft_revision,
        request.expected_decision_revision,
        request.expected_publication_revision,
    ) {
        return Err("resource.review.request_invalid".to_owned());
    }
    let envelope = build_envelope(RESOURCE_MANAGER_REVIEW_RECONCILE_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_review_reconcile(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_resource_review_quarantine(
    app: &AppHandle,
    request: ResourceReviewQuarantineRequest,
) -> Result<Value, String> {
    request
        .validate()
        .map_err(|_| "resource.review.quarantine_request_invalid".to_owned())?;
    let envelope = build_envelope(RESOURCE_MANAGER_REVIEW_QUARANTINE_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_review_quarantine(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_stage2_start(
    app: &AppHandle,
    request: AgentStage2StartRequest,
) -> Result<Value, String> {
    request
        .validate()
        .map_err(|_| "resource.stage2.request_invalid".to_owned())?;
    let envelope = build_envelope(RESOURCE_MANAGER_STAGE2_START_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let llm = app.state::<DesktopLlmWorkbenchState>();
    let response = resource_manager_stage2_start(app.clone(), identity, manager, llm, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_stage2_status(
    app: &AppHandle,
    request: AgentStage2StatusQuery,
) -> Result<Value, String> {
    let session_id = request
        .session_id
        .parse::<u64>()
        .ok()
        .filter(|session_id| *session_id > 0)
        .ok_or_else(|| "resource.stage2.request_invalid".to_owned())?;
    let envelope = build_envelope(
        RESOURCE_MANAGER_STAGE2_REVIEW_LOAD_COMMAND,
        ResourceManagerStage2ReviewLoadRequest {
            session_id: Some(session_id),
            entry_id: None,
            item_id: None,
        },
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_stage2_review_load(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_stage2_cancel(
    app: &AppHandle,
    request: AgentStage2CancelRequest,
) -> Result<Value, String> {
    if request.session_id == 0 {
        return Err("resource.stage2.request_invalid".to_owned());
    }
    let expected_revision = load_stage2_session_revision(app, request.session_id).await?;
    let envelope = build_envelope(
        RESOURCE_MANAGER_STAGE2_CANCEL_COMMAND,
        ResourceManagerStage2SessionRevisionRequest {
            session_id: request.session_id.to_string(),
            expected_revision,
        },
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let llm = app.state::<DesktopLlmWorkbenchState>();
    let response = resource_manager_stage2_cancel(app.clone(), identity, manager, llm, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn load_stage2_session_revision(app: &AppHandle, session_id: u64) -> Result<u64, String> {
    let envelope = build_envelope(
        RESOURCE_MANAGER_STAGE2_REVIEW_LOAD_COMMAND,
        ResourceManagerStage2ReviewLoadRequest {
            session_id: Some(session_id),
            entry_id: None,
            item_id: None,
        },
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_stage2_review_load(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    match response.outcome {
        CommandOutcome::Succeeded { data } => data
            .session
            .map(|session| session.revision)
            .ok_or_else(|| "resource.stage2.session_missing".to_owned()),
        CommandOutcome::Failed { error } => Err(error.code.clone()),
    }
}

async fn handle_stage2_pause(
    app: &AppHandle,
    request: AgentStage2RevisionControlRequest,
) -> Result<Value, String> {
    if request.session_id == 0 || request.expected_revision == 0 {
        return Err("resource.stage2.request_invalid".to_owned());
    }
    let envelope = build_envelope(
        RESOURCE_MANAGER_STAGE2_PAUSE_COMMAND,
        ResourceManagerStage2SessionRevisionRequest {
            session_id: request.session_id.to_string(),
            expected_revision: request.expected_revision,
        },
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let llm = app.state::<DesktopLlmWorkbenchState>();
    let response = resource_manager_stage2_pause(app.clone(), identity, manager, llm, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_stage2_resume(
    app: &AppHandle,
    request: AgentStage2RevisionControlRequest,
) -> Result<Value, String> {
    if request.session_id == 0 || request.expected_revision == 0 {
        return Err("resource.stage2.request_invalid".to_owned());
    }
    let envelope = build_envelope(
        RESOURCE_MANAGER_STAGE2_RESUME_COMMAND,
        ResourceManagerStage2SessionRevisionRequest {
            session_id: request.session_id.to_string(),
            expected_revision: request.expected_revision,
        },
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let llm = app.state::<DesktopLlmWorkbenchState>();
    let response = resource_manager_stage2_resume(app.clone(), identity, manager, llm, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_stage2_retry(
    app: &AppHandle,
    request: AgentStage2RetryRequest,
) -> Result<Value, String> {
    if request.session_id == 0
        || request.expected_revision == 0
        || !valid_native_control_id(&request.node_id)
    {
        return Err("resource.stage2.request_invalid".to_owned());
    }
    let envelope = build_envelope(
        RESOURCE_MANAGER_STAGE2_RETRY_COMMAND,
        ResourceManagerStage2RetryRequest {
            session_id: request.session_id.to_string(),
            expected_revision: request.expected_revision,
            node_id: request.node_id,
        },
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let llm = app.state::<DesktopLlmWorkbenchState>();
    let response = resource_manager_stage2_retry(app.clone(), identity, manager, llm, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_resource_review_outcome(response.outcome)
}

async fn handle_stage3_settings(app: &AppHandle) -> Result<Value, String> {
    let envelope = build_envelope(
        RESOURCE_MANAGER_STAGE3_SETTINGS_COMMAND,
        ResourceManagerStage3SettingsRequest {},
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_stage3_settings(identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_stage3_outcome(response.outcome, false)
}

async fn handle_stage3_classifications(app: &AppHandle) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_STAGE3_CLASSIFICATION_LIST_OPERATION, json!({}))?;
    let identity = app.state::<DesktopIdentityState>();
    let classifications = app.state::<DesktopResourceStage3ClassificationState>();
    let response = resource_manager_stage3_classification_list(identity, classifications, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_stage3_outcome(response.outcome, false)
}

async fn handle_stage3_classification_bindings(app: &AppHandle) -> Result<Value, String> {
    let envelope = build_envelope(
        RESOURCE_MANAGER_STAGE3_SLICE_CLASSIFICATION_LIST_COMMAND,
        json!({}),
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let response =
        resource_manager_stage3_slice_classification_list(app.clone(), identity, envelope)
            .await
            .map_err(str::to_owned)?;
    safe_stage3_outcome(response.outcome, false)
}

async fn handle_stage3_classification_binding_set(
    app: &AppHandle,
    request: ResourceStage3SliceClassificationBindRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(
        RESOURCE_MANAGER_STAGE3_SLICE_CLASSIFICATION_SET_COMMAND,
        request,
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let response =
        resource_manager_stage3_slice_classification_set(app.clone(), identity, envelope)
            .await
            .map_err(str::to_owned)?;
    safe_stage3_outcome(response.outcome, false)
}

async fn handle_stage3_knowledge_batch_start(
    app: &AppHandle,
    request: ResourceStage3KnowledgeBatchStartRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_STAGE3_KNOWLEDGE_BATCH_START_OPERATION, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let llm = app.state::<DesktopLlmWorkbenchState>();
    let classifications = app.state::<DesktopResourceStage3ClassificationState>();
    let response = resource_manager_stage3_knowledge_batch_start(
        app.clone(),
        identity,
        manager,
        llm,
        classifications,
        envelope,
    )
    .await
    .map_err(str::to_owned)?;
    safe_stage3_outcome(response.outcome, false)
}

async fn handle_stage3_targets(
    app: &AppHandle,
    request: ResourceManagerStage3TargetsRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_STAGE3_TARGETS_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let response = resource_manager_stage3_targets(app.clone(), identity, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_stage3_outcome(response.outcome, false)
}

async fn handle_stage3_ocr_capabilities(app: &AppHandle) -> Result<Value, String> {
    let envelope = build_envelope(
        RESOURCE_MANAGER_STAGE3_OCR_CAPABILITIES_COMMAND,
        ResourceManagerStage3OcrCapabilitiesRequest {},
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let llm = app.state::<DesktopLlmWorkbenchState>();
    let response = resource_manager_stage3_ocr_capabilities(identity, manager, llm, envelope)
        .await
        .map_err(str::to_owned)?;
    safe_stage3_outcome(response.outcome, false)
}

async fn handle_resource_file_import(
    app: &AppHandle,
    data_root: &DataRootLayout,
    request: AgentResourceFileImportRequest,
) -> Result<Value, String> {
    validate_agent_import_file_name(&request.inbox_file_name)?;
    if request.expected_size_bytes == 0 {
        return Err("agent.resource_file_import_empty".to_owned());
    }
    if request.expected_size_bytes > RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES as u64 {
        return Err("agent.resource_file_import_too_large".to_owned());
    }
    if request.expected_sha256.len() != 64
        || !request
            .expected_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("agent.resource_file_import_digest_invalid".to_owned());
    }
    if !stage3_text_extension_supported(&request.inbox_file_name) {
        return Err("agent.resource_file_import_unsupported".to_owned());
    }
    let inbox = ensure_agent_import_inbox(data_root)?;
    let source = inbox.join(&request.inbox_file_name);
    verify_agent_import_source(
        &inbox,
        &source,
        request.expected_size_bytes,
        &request.expected_sha256,
    )?;

    let identity = app.state::<DesktopIdentityState>();
    let person_id = identity
        .authenticated_person_id()
        .map_err(|_| "identity.state_unavailable".to_owned())?
        .ok_or_else(|| "identity.authentication_required".to_owned())?;
    let scope = FileAccessScope::new(person_id, None)
        .map_err(|_| "agent.resource_file_import_scope_invalid".to_owned())?;
    let now = now_unix_ms().max(1);
    let expires_at = now
        .checked_add(60_000)
        .ok_or_else(|| "agent.resource_file_import_runtime_unavailable".to_owned())?;
    let picker = app.state::<DesktopFilePickerState>();
    let reference = picker
        .registry()
        .register_user_selection(scope, &source, now, expires_at)
        .map_err(|_| "agent.resource_file_import_source_rejected".to_owned())?;
    let reference_id = reference.reference_id.clone();
    let envelope = build_envelope(
        RESOURCE_MANAGER_REGISTER_FILE_COMMAND,
        ResourceManagerRegisterFileRequest {
            file_reference_id: reference_id.clone(),
            expected_size_bytes: request.expected_size_bytes,
            expected_sha256: request.expected_sha256,
        },
    )?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let response = resource_manager_register_file(app.clone(), identity, manager, envelope).await;
    let _ = picker.registry().revoke_reference(&reference_id);
    let response = response.map_err(str::to_owned)?;
    let result = match response.outcome {
        CommandOutcome::Succeeded { data } => data,
        CommandOutcome::Failed { error } => return Err(agent_error_detail(&error)),
    };
    serde_json::to_value(result).map_err(|_| "agent.response_invalid".to_owned())
}

#[cfg(feature = "temporary-auth-bypass")]
async fn handle_resource_test_directory_import(
    app: &AppHandle,
    data_root: &DataRootLayout,
    request: AgentResourceTestDirectoryImportRequest,
) -> Result<Value, String> {
    if !temporary_auth_bypass::local_test_candidate_enabled(data_root) {
        return Err("agent.test_control_unavailable".to_owned());
    }
    validate_agent_import_file_name(&request.inbox_directory_name)
        .map_err(|_| "agent.resource_directory_import_name_invalid".to_owned())?;
    validate_agent_test_directory_manifest(&request)?;
    let inbox = ensure_agent_import_inbox(data_root)
        .map_err(|_| "agent.resource_directory_import_inbox_unavailable".to_owned())?;
    let source_directory = inbox.join(&request.inbox_directory_name);
    let manifest = verify_agent_test_directory_source(&inbox, &source_directory, &request)?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let resource = resource_manager_register_test_directory(
        app.clone(),
        identity,
        manager,
        source_directory,
        manifest,
    )
    .await?;
    let managed_copy_manifest = rehash_agent_test_directory_managed_copy(
        Path::new(&resource.absolute_folder_path),
        &request.files,
    )?;
    Ok(json!({
        "entry_id": resource.entry_id,
        "resource_id": resource.resource_id,
        "record_revision": resource.record_revision,
        "package_name": resource.package_name,
        "boundary_kind": resource.script_facts.boundary_kind,
        "primary_entry_ref": resource.script_facts.primary_entry_ref,
        "item_count": resource.item_count,
        "managed_copy_manifest": managed_copy_manifest,
    }))
}

#[cfg(feature = "temporary-auth-bypass")]
fn rehash_agent_test_directory_managed_copy(
    managed_root: &Path,
    files: &[AgentResourceTestDirectoryImportFile],
) -> Result<Vec<Value>, String> {
    let root = std::fs::canonicalize(managed_root)
        .map_err(|_| "agent.resource_directory_import_copy_failed".to_owned())?;
    let metadata = std::fs::symlink_metadata(&root)
        .map_err(|_| "agent.resource_directory_import_copy_failed".to_owned())?;
    if !metadata.is_dir() || agent_bridge_metadata_is_link_or_reparse(&metadata) {
        return Err("agent.resource_directory_import_copy_failed".to_owned());
    }
    files
        .iter()
        .map(|file| {
            let path = root.join(Path::new(&file.relative_path));
            verify_agent_test_directory_file(
                &root,
                &path,
                file.expected_size_bytes,
                &file.expected_sha256,
            )
            .map_err(|_| "agent.resource_directory_import_copy_failed".to_owned())?;
            let bytes = std::fs::read(path)
                .map_err(|_| "agent.resource_directory_import_copy_failed".to_owned())?;
            Ok(json!({
                "relative_path": file.relative_path,
                "size_bytes": bytes.len(),
                "sha256": format!("{:x}", Sha256::digest(&bytes)),
            }))
        })
        .collect()
}

#[cfg(feature = "temporary-auth-bypass")]
fn validate_agent_test_directory_manifest(
    request: &AgentResourceTestDirectoryImportRequest,
) -> Result<(), String> {
    if request.files.is_empty()
        || request.files.len() > MAX_TEST_DIRECTORY_IMPORT_FILES
        || usize::from(request.expected_file_count) != request.files.len()
        || request.expected_total_size_bytes == 0
        || request.expected_total_size_bytes > MAX_TEST_DIRECTORY_IMPORT_TOTAL_BYTES
    {
        return Err("agent.resource_directory_import_manifest_invalid".to_owned());
    }
    let mut total = 0_u64;
    let mut previous: Option<&str> = None;
    for file in &request.files {
        validate_agent_test_directory_relative_path(&file.relative_path)?;
        if previous.is_some_and(|value| value >= file.relative_path.as_str())
            || file.expected_size_bytes == 0
            || file.expected_size_bytes > MAX_TEST_DIRECTORY_IMPORT_TOTAL_BYTES
            || file.expected_sha256.len() != 64
            || !file
                .expected_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err("agent.resource_directory_import_manifest_invalid".to_owned());
        }
        total = total
            .checked_add(file.expected_size_bytes)
            .ok_or_else(|| "agent.resource_directory_import_manifest_invalid".to_owned())?;
        previous = Some(&file.relative_path);
    }
    if total != request.expected_total_size_bytes || total > MAX_TEST_DIRECTORY_IMPORT_TOTAL_BYTES {
        return Err("agent.resource_directory_import_manifest_invalid".to_owned());
    }
    Ok(())
}

#[cfg(feature = "temporary-auth-bypass")]
fn validate_agent_test_directory_relative_path(relative_path: &str) -> Result<(), String> {
    let path = Path::new(relative_path);
    let all_normal = !relative_path.is_empty()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
    if !all_normal
        || relative_path.len() > MAX_TEST_DIRECTORY_IMPORT_RELATIVE_PATH_BYTES
        || path.is_absolute()
        || relative_path.contains(['\\', ':'])
        || relative_path.starts_with('/')
        || relative_path.ends_with('/')
        || relative_path.chars().any(char::is_control)
    {
        return Err("agent.resource_directory_import_path_invalid".to_owned());
    }
    Ok(())
}

#[cfg(feature = "temporary-auth-bypass")]
fn verify_agent_test_directory_source(
    inbox: &Path,
    source_directory: &Path,
    request: &AgentResourceTestDirectoryImportRequest,
) -> Result<Vec<ManagedDirectoryCredentialEntry>, String> {
    let metadata = std::fs::symlink_metadata(source_directory)
        .map_err(|_| "agent.resource_directory_import_source_rejected".to_owned())?;
    if !metadata.is_dir() || agent_bridge_metadata_is_link_or_reparse(&metadata) {
        return Err("agent.resource_directory_import_source_rejected".to_owned());
    }
    let canonical_root = std::fs::canonicalize(source_directory)
        .map_err(|_| "agent.resource_directory_import_source_rejected".to_owned())?;
    if canonical_root.parent() != Some(inbox) {
        return Err("agent.resource_directory_import_source_rejected".to_owned());
    }
    let mut discovered = BTreeMap::new();
    collect_agent_test_directory_files(&canonical_root, &canonical_root, &mut discovered)?;
    if discovered.len() != request.files.len() {
        return Err("agent.resource_directory_import_manifest_mismatch".to_owned());
    }

    let mut verified = Vec::with_capacity(request.files.len());
    for file in &request.files {
        let source = discovered
            .get(&file.relative_path)
            .ok_or_else(|| "agent.resource_directory_import_manifest_mismatch".to_owned())?;
        verify_agent_test_directory_file(
            &canonical_root,
            source,
            file.expected_size_bytes,
            &file.expected_sha256,
        )?;
        verified.push(ManagedDirectoryCredentialEntry {
            relative_ref: file.relative_path.clone(),
            media_type: agent_directory_import_media_type(&file.relative_path),
            size_bytes: file.expected_size_bytes,
            sha256: file.expected_sha256.clone(),
            modified_at_unix_ms: None,
        });
    }
    Ok(verified)
}

#[cfg(feature = "temporary-auth-bypass")]
fn collect_agent_test_directory_files(
    root: &Path,
    directory: &Path,
    files: &mut BTreeMap<String, PathBuf>,
) -> Result<usize, String> {
    let directory_metadata = std::fs::symlink_metadata(directory)
        .map_err(|_| "agent.resource_directory_import_source_rejected".to_owned())?;
    if !directory_metadata.is_dir() || agent_bridge_metadata_is_link_or_reparse(&directory_metadata)
    {
        return Err("agent.resource_directory_import_source_rejected".to_owned());
    }
    let canonical_directory = std::fs::canonicalize(directory)
        .map_err(|_| "agent.resource_directory_import_source_rejected".to_owned())?;
    if !canonical_directory.starts_with(root) {
        return Err("agent.resource_directory_import_source_rejected".to_owned());
    }
    let mut found = 0_usize;
    let entries = std::fs::read_dir(&canonical_directory)
        .map_err(|_| "agent.resource_directory_import_source_rejected".to_owned())?;
    for entry in entries {
        let entry =
            entry.map_err(|_| "agent.resource_directory_import_source_rejected".to_owned())?;
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|_| "agent.resource_directory_import_source_rejected".to_owned())?;
        if agent_bridge_metadata_is_link_or_reparse(&metadata) {
            return Err("agent.resource_directory_import_source_rejected".to_owned());
        }
        if metadata.is_dir() {
            let nested = collect_agent_test_directory_files(root, &path, files)?;
            if nested == 0 {
                return Err("agent.resource_directory_import_manifest_mismatch".to_owned());
            }
            found = found.saturating_add(nested);
        } else if metadata.is_file() {
            let canonical_file = std::fs::canonicalize(&path)
                .map_err(|_| "agent.resource_directory_import_source_rejected".to_owned())?;
            let relative = canonical_file
                .strip_prefix(root)
                .map_err(|_| "agent.resource_directory_import_source_rejected".to_owned())?
                .to_string_lossy()
                .replace('\\', "/");
            validate_agent_test_directory_relative_path(&relative)?;
            if files.insert(relative, canonical_file).is_some()
                || files.len() > MAX_TEST_DIRECTORY_IMPORT_FILES
            {
                return Err("agent.resource_directory_import_manifest_mismatch".to_owned());
            }
            found = found.saturating_add(1);
        } else {
            return Err("agent.resource_directory_import_source_rejected".to_owned());
        }
    }
    Ok(found)
}

#[cfg(feature = "temporary-auth-bypass")]
fn verify_agent_test_directory_file(
    root: &Path,
    source: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<(), String> {
    let before = std::fs::symlink_metadata(source)
        .map_err(|_| "agent.resource_directory_import_source_changed".to_owned())?;
    if !before.is_file()
        || agent_bridge_metadata_is_link_or_reparse(&before)
        || before.len() != expected_size
    {
        return Err("agent.resource_directory_import_source_changed".to_owned());
    }
    let before_modified = before
        .modified()
        .map_err(|_| "agent.resource_directory_import_source_changed".to_owned())?;
    let canonical = std::fs::canonicalize(source)
        .map_err(|_| "agent.resource_directory_import_source_rejected".to_owned())?;
    if !canonical.starts_with(root) {
        return Err("agent.resource_directory_import_source_rejected".to_owned());
    }
    let bytes = std::fs::read(&canonical)
        .map_err(|_| "agent.resource_directory_import_source_changed".to_owned())?;
    let after = std::fs::symlink_metadata(source)
        .map_err(|_| "agent.resource_directory_import_source_changed".to_owned())?;
    if bytes.len() as u64 != expected_size
        || format!("{:x}", Sha256::digest(&bytes)) != expected_sha256
        || !after.is_file()
        || agent_bridge_metadata_is_link_or_reparse(&after)
        || after.len() != before.len()
        || after
            .modified()
            .map_err(|_| "agent.resource_directory_import_source_changed".to_owned())?
            != before_modified
        || std::fs::canonicalize(source)
            .map_err(|_| "agent.resource_directory_import_source_changed".to_owned())?
            != canonical
    {
        return Err("agent.resource_directory_import_source_changed".to_owned());
    }
    Ok(())
}

#[cfg(feature = "temporary-auth-bypass")]
fn agent_directory_import_media_type(relative_path: &str) -> Option<String> {
    let extension = Path::new(relative_path)
        .extension()
        .and_then(|value| value.to_str())?
        .to_ascii_lowercase();
    Some(
        match extension.as_str() {
            "txt" => "text/plain",
            "md" | "markdown" => "text/markdown",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "pdf" => "application/pdf",
            _ => "application/octet-stream",
        }
        .to_owned(),
    )
}

fn validate_agent_import_file_name(file_name: &str) -> Result<(), String> {
    let path = Path::new(file_name);
    let mut components = path.components();
    let one_normal_component = matches!(components.next(), Some(Component::Normal(value)) if value == std::ffi::OsStr::new(file_name))
        && components.next().is_none();
    if file_name.is_empty()
        || file_name.len() > MAX_IMPORT_INBOX_FILE_NAME_BYTES
        || !one_normal_component
        || path.is_absolute()
        || file_name.contains(['/', '\\', ':'])
        || file_name.chars().any(char::is_control)
    {
        return Err("agent.resource_file_import_name_invalid".to_owned());
    }
    Ok(())
}

fn ensure_agent_import_inbox(data_root: &DataRootLayout) -> Result<PathBuf, String> {
    let system = data_root.directory(DataDirectory::System);
    let system_metadata = std::fs::symlink_metadata(&system)
        .map_err(|_| "agent.resource_file_import_inbox_unavailable".to_owned())?;
    if !system_metadata.is_dir() || agent_bridge_metadata_is_link_or_reparse(&system_metadata) {
        return Err("agent.resource_file_import_inbox_unavailable".to_owned());
    }
    let canonical_system = std::fs::canonicalize(&system)
        .map_err(|_| "agent.resource_file_import_inbox_unavailable".to_owned())?;
    let bridge = ensure_agent_import_directory(&canonical_system, "agent-bridge")?;
    ensure_agent_import_directory(&bridge, "import-inbox")
}

fn ensure_agent_import_directory(parent: &Path, child_name: &str) -> Result<PathBuf, String> {
    let child = parent.join(child_name);
    match std::fs::create_dir(&child) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err("agent.resource_file_import_inbox_unavailable".to_owned()),
    }
    let metadata = std::fs::symlink_metadata(&child)
        .map_err(|_| "agent.resource_file_import_inbox_unavailable".to_owned())?;
    if !metadata.is_dir() || agent_bridge_metadata_is_link_or_reparse(&metadata) {
        return Err("agent.resource_file_import_inbox_unavailable".to_owned());
    }
    let canonical = std::fs::canonicalize(&child)
        .map_err(|_| "agent.resource_file_import_inbox_unavailable".to_owned())?;
    if canonical.parent() != Some(parent) {
        return Err("agent.resource_file_import_inbox_unavailable".to_owned());
    }
    Ok(canonical)
}

fn verify_agent_import_source(
    inbox: &Path,
    source: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<(), String> {
    let before = std::fs::symlink_metadata(source)
        .map_err(|_| "agent.resource_file_import_source_rejected".to_owned())?;
    if !before.is_file() || agent_bridge_metadata_is_link_or_reparse(&before) {
        return Err("agent.resource_file_import_source_rejected".to_owned());
    }
    if before.len() == 0 {
        return Err("agent.resource_file_import_empty".to_owned());
    }
    if before.len() > RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES as u64 {
        return Err("agent.resource_file_import_too_large".to_owned());
    }
    if before.len() != expected_size {
        return Err("agent.resource_file_import_source_changed".to_owned());
    }
    let before_modified = before
        .modified()
        .map_err(|_| "agent.resource_file_import_source_changed".to_owned())?;
    let canonical_source = std::fs::canonicalize(source)
        .map_err(|_| "agent.resource_file_import_source_rejected".to_owned())?;
    if canonical_source.parent() != Some(inbox) {
        return Err("agent.resource_file_import_source_rejected".to_owned());
    }
    let bytes = std::fs::read(&canonical_source)
        .map_err(|_| "agent.resource_file_import_source_rejected".to_owned())?;
    if bytes.len() as u64 != expected_size {
        return Err("agent.resource_file_import_source_changed".to_owned());
    }
    let after = std::fs::symlink_metadata(&canonical_source)
        .map_err(|_| "agent.resource_file_import_source_changed".to_owned())?;
    let recanonicalized = std::fs::canonicalize(source)
        .map_err(|_| "agent.resource_file_import_source_changed".to_owned())?;
    if !after.is_file()
        || agent_bridge_metadata_is_link_or_reparse(&after)
        || after.len() != before.len()
        || after
            .modified()
            .map_err(|_| "agent.resource_file_import_source_changed".to_owned())?
            != before_modified
        || recanonicalized != canonical_source
        || format!("{:x}", Sha256::digest(&bytes)) != expected_sha256
    {
        return Err("agent.resource_file_import_source_changed".to_owned());
    }
    Ok(())
}

#[cfg(windows)]
fn agent_bridge_metadata_is_link_or_reparse(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn agent_bridge_metadata_is_link_or_reparse(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

async fn handle_index_ready(app: &AppHandle) -> Result<Value, String> {
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();

    let catalog_envelope = build_envelope(
        RESOURCE_MANAGER_CATALOG_LOAD_COMMAND,
        ResourceManagerCatalogLoadRequest {},
    )?;
    let catalog_response =
        resource_manager_catalog_load(app.clone(), identity, manager, catalog_envelope)
            .await
            .map_err(|code| code.to_owned())?;
    let catalog: ResourceManagerCatalogLoadResult = match catalog_response.outcome {
        CommandOutcome::Succeeded { data } => data,
        CommandOutcome::Failed { error } => return Err(agent_error_detail(&error)),
    };

    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let scheme_envelope = build_envelope(
        RESOURCE_MANAGER_INDEX_SCHEME_LOAD_COMMAND,
        ResourceIndexSchemeLoadRequest {},
    )?;
    let scheme_response = resource_manager_index_scheme_load(identity, manager, scheme_envelope)
        .await
        .map_err(|code| code.to_owned())?;
    let scheme: ResourceIndexSchemeLoadResult = match scheme_response.outcome {
        CommandOutcome::Succeeded { data } => data,
        CommandOutcome::Failed { error } => return Err(agent_error_detail(&error)),
    };

    let execution = ResourceIndexExecutionSnapshot::workbench_managed();
    let resources: Vec<IndexReadyResourceProjection> = catalog
        .resources
        .iter()
        .map(safe_index_ready_resource)
        .collect();
    Ok(json!({
        "scope": {
            "scan_scope_id": catalog.scope.scan_scope_id,
            "generation": catalog.scope.generation,
        },
        "scheme_revision": scheme.scheme.revision,
        "binding_revision": execution.binding_revision,
        "execution_route_state": execution.route_state,
        "stage1_structure_only": true,
        "resources": resources,
    }))
}

async fn handle_index_start(
    app: &AppHandle,
    request: ResourceManagerIndexRequest,
) -> Result<Value, String> {
    let envelope = build_envelope(RESOURCE_MANAGER_INDEX_COMMAND, request)?;
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let llm = app.state::<DesktopLlmWorkbenchState>();
    let result = resource_manager_index(app.clone(), identity, manager, llm, envelope)
        .await
        .map_err(|code| code.to_owned())?;
    serde_json::to_value(result).map_err(|error| error.to_string())
}

async fn handle_index_force(app: &AppHandle, body: ForceIndexBody) -> Result<Value, String> {
    // The retired request has no structure flag. Do not look up a legacy
    // binding, fabricate a revision or silently turn it into a V2 rebuild.
    let envelope = build_envelope(RESOURCE_MANAGER_FORCE_UPDATE_COMMAND, body)?;
    let result: CommandResponseEnvelope<ResourceManagerForceUpdateResult> =
        match app.state::<DesktopIdentityState>().authenticated_person_id() {
            Ok(Some(_)) => crate::resource_manager::resource_index_execution_disabled(
                envelope.trace, envelope.command_id, crate::resource_manager::INDEX_LEGACY_EXECUTION_DISABLED,
            ),
            Ok(None) => crate::resource_manager::authentication_required(envelope.trace, envelope.command_id),
            Err(_) => crate::resource_manager::identity_unavailable(envelope.trace, envelope.command_id),
        }.map_err(str::to_owned)?;
    serde_json::to_value(result).map_err(|error| error.to_string())
}

async fn handle_index_cancel(app: &AppHandle, batch_id: String) -> Result<Value, String> {
    let identity = app.state::<DesktopIdentityState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let activity_envelope = build_envelope(
        RESOURCE_MANAGER_INDEX_ACTIVITY_LOAD_COMMAND,
        ResourceManagerIndexActivityLoadRequest {
            terminal_limit: 50,
            after_revision: None,
        },
    )?;
    let activity_response =
        resource_manager_index_activity_load(app.clone(), identity, manager, activity_envelope)
            .await
            .map_err(|code| code.to_owned())?;
    let activity: ResourceManagerIndexActivityLoadResult = match activity_response.outcome {
        CommandOutcome::Succeeded { data } => data,
        CommandOutcome::Failed { error } => return Err(error.code.clone()),
    };
    let revision = activity
        .activities
        .iter()
        .find(|entry| entry.batch.batch_id == batch_id)
        .map(|entry| entry.progress.control.revision)
        .ok_or_else(|| "agent.batch_not_found".to_owned())?;
    let identity = app.state::<DesktopIdentityState>();
    let llm = app.state::<DesktopLlmWorkbenchState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let control_envelope = build_envelope(
        RESOURCE_MANAGER_INDEX_CONTROL_COMMAND,
        ResourceManagerIndexControlRequest {
            batch_id,
            expected_control_revision: revision,
            action: ResourceManagerIndexControlAction::Cancel,
        },
    )?;
    let result =
        resource_manager_index_control(app.clone(), identity, llm, manager, control_envelope)
            .await
            .map_err(|code| code.to_owned())?;
    serde_json::to_value(result).map_err(|error| error.to_string())
}

fn build_envelope<T>(command: &str, payload: T) -> Result<CommandEnvelope<T>, String> {
    build_envelope_with_command_id(command, "agent-control", payload)
}

fn build_envelope_with_command_id<T>(
    command: &str,
    command_id: &str,
    payload: T,
) -> Result<CommandEnvelope<T>, String> {
    let trace = build_trace_context()?;
    CommandEnvelope::new(trace, command_id, command, payload)
        .map_err(|error| format!("agent.envelope_invalid: {error}"))
}

fn build_trace_context() -> Result<TraceContext, String> {
    TraceContext::root(
        crate::ipc::random_hex(16).map_err(|_| "agent.trace_unavailable".to_owned())?,
        crate::ipc::random_hex(8).map_err(|_| "agent.trace_unavailable".to_owned())?,
    )
    .map_err(|_| "agent.trace_unavailable".to_owned())
}

fn parse_planning_command(query: &str, body: &str) -> Result<CommandEnvelope<Value>, String> {
    if !query.is_empty() || body.len() > 65_536 {
        return Err("agent.planning_request_invalid".to_owned());
    }
    parse_body(body).map_err(|_| "agent.planning_request_invalid".to_owned())
}

fn parse_body<T: for<'de> Deserialize<'de>>(body: &str) -> Result<T, String> {
    serde_json::from_str(body).map_err(|error| format!("agent.body_invalid: {error}"))
}

fn parse_resource_mutation_plan_body(
    body: &str,
) -> Result<ResourceManagerMutationPlanRequest, String> {
    let value: Value = parse_body(body)?;
    if resource_mutation_input_has_protected_key(&value) {
        return Err("resource.mutation.request_invalid".to_owned());
    }
    let request: ResourceManagerMutationPlanRequest = serde_json::from_value(value)
        .map_err(|_| "resource.mutation.request_invalid".to_owned())?;
    request
        .validate()
        .map_err(|_| "resource.mutation.request_invalid".to_owned())?;
    Ok(request)
}

fn parse_resource_mutation_execute_body(
    body: &str,
) -> Result<ResourceManagerMutationExecuteRequest, String> {
    let value: Value = parse_body(body)?;
    let Value::Object(object) = &value else {
        return Err("resource.mutation.execute_request_invalid".to_owned());
    };
    if object.len() != 1 || !object.contains_key("plan_sha256") {
        return Err("resource.mutation.execute_request_invalid".to_owned());
    }
    let request: ResourceManagerMutationExecuteRequest = serde_json::from_value(value)
        .map_err(|_| "resource.mutation.execute_request_invalid".to_owned())?;
    request
        .validate()
        .map_err(|_| "resource.mutation.execute_request_invalid".to_owned())?;
    Ok(request)
}

fn parse_stage1_review_save_body(body: &str) -> Result<ResourceIndexReviewSaveRequest, String> {
    if body.len() > MAX_STAGE1_REVIEW_SAVE_BODY_BYTES {
        return Err("agent.body_too_large".to_owned());
    }
    let value: Value = parse_body(body)?;
    if stage1_review_input_has_protected_key(&value) {
        return Err("resource.stage1.review_request_invalid".to_owned());
    }
    let request: ResourceIndexReviewSaveRequest = serde_json::from_value(value)
        .map_err(|_| "resource.stage1.review_request_invalid".to_owned())?;
    request
        .validate()
        .map_err(|_| "resource.stage1.review_request_invalid".to_owned())?;
    Ok(request)
}

fn deserialize_optional_number<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    Option::<String>::deserialize(deserializer)?
        .map(|value| value.parse::<T>().map_err(de::Error::custom))
        .transpose()
}

fn deserialize_query_bool<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    match String::deserialize(deserializer)?.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(de::Error::custom("expected true or false")),
    }
}

fn parse_query<T: for<'de> Deserialize<'de>>(query: &str) -> Result<T, String> {
    let mut pairs = std::collections::BTreeMap::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let mut parts = pair.splitn(2, '=');
        let key = parts.next().unwrap_or_default();
        let value = parts.next().unwrap_or_default();
        if pairs
            .insert(
                key.to_owned(),
                percent_decode(value).unwrap_or_else(|| value.to_owned()),
            )
            .is_some()
        {
            return Err("agent.query_invalid".to_owned());
        }
    }
    serde_json::to_value(pairs)
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
        .ok_or_else(|| "agent.query_invalid".to_owned())
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = hex_digit(bytes[index + 1])?;
            let low = hex_digit(bytes[index + 2])?;
            output.push((high << 4) | low);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn authorized(request: &HttpRequest, token: &str) -> bool {
    request
        .authorization
        .as_deref()
        .map(|value| value == format!("Bearer {token}"))
        .unwrap_or(false)
}

fn read_request(stream: &mut TcpStream) -> Option<HttpRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end;
    loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > MAX_REQUEST_BYTES {
            return None;
        }
        if let Some(position) = find_header_end(&buffer) {
            header_end = position;
            break;
        }
    }
    let header_block = std::str::from_utf8(&buffer[..header_end]).ok()?;
    let mut lines = header_block.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let raw_target = parts.next()?.to_owned();
    let (path, query) = match raw_target.split_once('?') {
        Some((path, query)) => (path.to_owned(), query.to_owned()),
        None => (raw_target, String::new()),
    };
    let mut authorization = None;
    let mut content_length = 0_usize;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().to_owned();
        if name == "authorization" {
            authorization = Some(value);
        } else if name == "content-length" {
            content_length = value.parse().ok()?;
        }
    }
    let body_start = header_end + 4;
    let body_end = body_start.checked_add(content_length)?;
    if body_end > MAX_REQUEST_BYTES {
        return None;
    }
    while buffer.len() < body_end {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > MAX_REQUEST_BYTES {
            return None;
        }
    }
    let body = String::from_utf8_lossy(&buffer[body_start..body_end]).into_owned();
    Some(HttpRequest {
        method,
        path,
        query,
        authorization,
        body,
    })
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn write_json(stream: &mut TcpStream, status: u16, value: &Value) -> Result<(), String> {
    let body = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    write_raw(stream, status, "application/json", &body)
}

fn write_error(
    stream: &mut TcpStream,
    status: u16,
    code: &str,
    message: &str,
) -> Result<(), String> {
    write_json(
        stream,
        status,
        &json!({ "ok": false, "error": { "code": code, "message": message } }),
    )
}

fn write_raw(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> Result<(), String> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(header.as_bytes())
        .and_then(|_| stream.write_all(body))
        .and_then(|_| stream.flush())
        .map_err(|error| error.to_string())
}

fn generate_token() -> Result<String, String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| "agent bridge secure token generation failed".to_owned())?;
    let mut output = String::with_capacity(64);
    for byte in bytes {
        output.push_str(&format!("{byte:02x}"));
    }
    Ok(output)
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn diagnostics_file(data_root: &DataRootLayout) -> std::path::PathBuf {
    data_root
        .directory(DataDirectory::Logs)
        .join("yichen/diagnostics-v1.jsonl")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_capture_selects_main_renderer_without_using_attached_browser_url() {
        let app = tauri::test::mock_app();
        assert!(matches!(
            visible_page_capture_renderer(app.handle()),
            Err("page_capture.view_unavailable")
        ));
        let main = tauri::WebviewWindowBuilder::new(
            &app,
            "main",
            tauri::WebviewUrl::App("index.html".into()),
        )
        .build()
        .expect("main renderer");
        let main_url = main.url().expect("main URL");
        let browser = app
            .get_window("main")
            .expect("main native window")
            .add_child(
                tauri::webview::WebviewBuilder::new(
                    "browser-child",
                    tauri::WebviewUrl::External("https://browser.invalid/".parse().unwrap()),
                ),
                tauri::LogicalPosition::new(0, 0),
                tauri::LogicalSize::new(100, 100),
            )
            .expect("attach browser");
        assert_ne!(browser.url().expect("browser URL"), main_url);

        let (renderer, selected_url) =
            visible_page_capture_renderer(app.handle()).expect("main capture target");
        assert_eq!(renderer.label(), "main");
        assert_eq!(selected_url, main_url);

        renderer
            .navigate("about:blank".parse().unwrap())
            .expect("protected URL");
        assert!(matches!(
            visible_page_capture_renderer(app.handle()),
            Err("page_capture.protected_view")
        ));
    }

    #[test]
    fn planning_bridge_accepts_bounded_formal_envelopes_and_advertises_native_scope() {
        let envelope = CommandEnvelope::new(
            TraceContext::root("11111111111111111111111111111111", "2222222222222222")
                .expect("formal trace"),
            "planning-test-01",
            "planning.finance.settings.get",
            json!({}),
        )
        .expect("formal native command");
        let encoded = serde_json::to_string(&envelope).expect("serialized envelope");
        let parsed = parse_planning_command("", &encoded).expect("bounded command body");
        parsed.validate().expect("formal command envelope");
        assert_eq!(parsed, envelope);
        for (query, body) in [
            ("workspace_id=foreign", encoded.as_str()),
            ("", "{}"),
            ("", "not JSON"),
        ] {
            assert_eq!(
                parse_planning_command(query, body),
                Err("agent.planning_request_invalid".to_owned())
            );
        }
        assert!(parse_planning_command("", &" ".repeat(65_537)).is_err());
        let control = handle_control();
        assert!(
            control["endpoints"]
                .as_array()
                .expect("endpoint catalog")
                .iter()
                .any(|endpoint| endpoint["method"] == "POST"
                    && endpoint["path"] == "/api/agent/v1/planning/command")
        );
        let capability = control["capabilities"]
            .as_array()
            .expect("capability catalog")
            .iter()
            .find(|capability| capability["id"] == "planning.typed_commands")
            .expect("planning native capability");
        assert_eq!(
            capability["identity"],
            "current_person_and_personal_workspace"
        );
        assert_eq!(capability["scope"], "native_ipc");
        assert_eq!(capability["background_polling"], false);
    }

    #[test]
    fn beichen_bridge_uses_native_commands_and_rejects_caller_identity() {
        let request = parse_body::<AgentBeichenConversationSendRequest>(
            r#"{"request_id":"request-01","session_id":"session-01","text":"hello"}"#,
        )
        .expect("plain-text send request");
        let native = request.into_native_request();
        assert!(native.validate().is_ok());
        assert_eq!(
            native.activity_context.projection.surface.surface_id,
            "desktop:agent-bridge"
        );
        assert!(native.activity_context.projection.workspace.is_none());
        assert!(native.activity_context.authorized_objects.is_empty());
        assert!(native.attachments.is_empty());
        assert!(native.context_attachments.is_empty());
        assert!(native.context_text.is_empty());
        assert!(!native.speech_input && !native.speech_output);

        for injected in [
            r#"{"request_id":"request-01","session_id":"session-01","text":"hello","person_id":"foreign"}"#,
            r#"{"request_id":"request-01","session_id":"session-01","text":"hello","workspace_id":"foreign"}"#,
            r#"{"request_id":"request-01","session_id":"session-01","text":"hello","activity_context":{}}"#,
            r#"{"request_id":"request-01","session_id":"session-01","text":"hello","attachments":[]}"#,
        ] {
            assert!(parse_body::<AgentBeichenConversationSendRequest>(injected).is_err());
        }

        assert!(
            parse_body::<AgentBeichenConversationTerminalPullRequest>(
                r#"{"request_id":"request-01","person_id":"foreign"}"#
            )
            .is_err()
        );
        assert!(
            parse_body::<AgentBeichenConversationTerminalAckRequest>(
                r#"{"delivery_id":"request-01","workspace_id":"foreign"}"#
            )
            .is_err()
        );
        assert!(parse_body::<AgentDesktopExitConfirmRequest>(
            r#"{"confirmation":{"plan_id":"plan-01","plan_version":1,"target_type":"desktop.application","target_id":"yichen-desktop","expected_revision":null,"person_id":"foreign"}}"#
        )
        .is_err());

        let control = handle_control();
        let endpoints = control["endpoints"].as_array().expect("endpoint catalog");
        for path in [
            "/api/agent/v1/beichen/runtime-status",
            "/api/agent/v1/beichen/conversation/send",
            "/api/agent/v1/beichen/conversation/sessions/list",
            "/api/agent/v1/beichen/conversation/sessions/create",
            "/api/agent/v1/beichen/conversation/sessions/rename",
            "/api/agent/v1/beichen/conversation/sessions/close",
            "/api/agent/v1/beichen/conversation/terminal-pull",
            "/api/agent/v1/beichen/conversation/terminal-ack",
            "/api/agent/v1/desktop/exit-plan",
            "/api/agent/v1/desktop/exit-confirm",
        ] {
            assert!(
                endpoints.iter().any(|endpoint| endpoint["path"] == path),
                "missing bridge endpoint {path}"
            );
        }
    }

    #[test]
    fn native_session_bridge_requests_reject_owner_injection() {
        let request = json!({"mutation_id":"1".repeat(32),
            "target":{"kind":"beichen"},"title":"Chat"});
        let parsed = parse_body::<yichen_contracts::ConversationSessionCreateRequestV1>(
            &request.to_string(),
        ).expect("exact shared create payload");
        parsed.validate().expect("valid session mutation");
        for field in ["actor_id", "owner_person_id", "source_workspace_id"] {
            let mut forged = request.clone();
            forged[field] = json!("2".repeat(32));
            assert!(parse_body::<yichen_contracts::ConversationSessionCreateRequestV1>(
                &forged.to_string(),
            ).is_err(), "caller supplied {field}");
        }
    }

    #[test]
    fn file_import_inbox_accepts_only_fenced_single_segment_text_files() {
        for rejected in [
            "",
            ".",
            "..",
            "../book.txt",
            "nested/book.txt",
            "C:\\book.txt",
        ] {
            assert!(
                validate_agent_import_file_name(rejected).is_err(),
                "accepted unsafe inbox name: {rejected}"
            );
        }
        validate_agent_import_file_name("book.txt").expect("single segment");

        let (root, layout) = test_layout("file-import");
        let inbox = ensure_agent_import_inbox(&layout).expect("private import inbox");
        let source = inbox.join("book.txt");
        let bytes = b"A short public-domain text fixture.";
        std::fs::write(&source, bytes).expect("write source fixture");
        let digest = format!("{:x}", Sha256::digest(bytes));
        verify_agent_import_source(&inbox, &source, bytes.len() as u64, &digest)
            .expect("fenced source");
        assert_eq!(
            verify_agent_import_source(&inbox, &source, bytes.len() as u64, &"0".repeat(64))
                .expect_err("digest drift"),
            "agent.resource_file_import_source_changed"
        );
        assert_eq!(
            stable_agent_error_code("resource.manager_file_source_changed"),
            "resource.manager_file_source_changed"
        );
        let control = handle_control();
        assert!(control["endpoints"].as_array().is_some_and(|endpoints| {
            endpoints
                .iter()
                .any(|endpoint| endpoint["path"] == "/api/agent/v1/resource/file/import")
        }));
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[cfg(feature = "temporary-auth-bypass")]
    #[test]
    fn test_directory_import_requires_an_exact_sorted_manifest_and_inventory() {
        let (root, layout) = test_layout("directory-import");
        let inbox = ensure_agent_import_inbox(&layout).expect("private import inbox");
        let directory = inbox.join("mixed-fixture");
        std::fs::create_dir(&directory).expect("fixture directory");
        std::fs::create_dir(directory.join("media")).expect("nested directory");
        let text = b"UTF-8 text fixture";
        let image = b"stable-png-fixture";
        std::fs::write(directory.join("chapter.txt"), text).expect("text fixture");
        std::fs::write(directory.join("media").join("cover.png"), image).expect("image fixture");
        let request = AgentResourceTestDirectoryImportRequest {
            inbox_directory_name: "mixed-fixture".to_owned(),
            expected_file_count: 2,
            expected_total_size_bytes: (text.len() + image.len()) as u64,
            files: vec![
                AgentResourceTestDirectoryImportFile {
                    relative_path: "chapter.txt".to_owned(),
                    expected_size_bytes: text.len() as u64,
                    expected_sha256: format!("{:x}", Sha256::digest(text)),
                },
                AgentResourceTestDirectoryImportFile {
                    relative_path: "media/cover.png".to_owned(),
                    expected_size_bytes: image.len() as u64,
                    expected_sha256: format!("{:x}", Sha256::digest(image)),
                },
            ],
        };
        validate_agent_test_directory_manifest(&request).expect("valid manifest");
        let verified = verify_agent_test_directory_source(&inbox, &directory, &request)
            .expect("exact inventory");
        assert_eq!(verified.len(), 2);
        assert_eq!(verified[0].media_type.as_deref(), Some("text/plain"));
        assert_eq!(verified[1].media_type.as_deref(), Some("image/png"));

        std::fs::write(directory.join("unexpected.bin"), b"extra").expect("unexpected file");
        assert_eq!(
            verify_agent_test_directory_source(&inbox, &directory, &request)
                .expect_err("unexpected file must fail"),
            "agent.resource_directory_import_manifest_mismatch"
        );
        let control = handle_control();
        assert!(control["endpoints"].as_array().is_some_and(|endpoints| {
            endpoints
                .iter()
                .any(|endpoint| endpoint["path"] == "/api/agent/v1/resource/test-directory/import")
        }));
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    fn test_layout(label: &str) -> (std::path::PathBuf, DataRootLayout) {
        let root = std::env::temp_dir().join(format!(
            "yichen-agent-bridge-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("test root");
        let executable = root.join("yichen.exe");
        std::fs::write(&executable, b"test").expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.join("data"))).expect("data layout");
        (root, layout)
    }

    #[test]
    fn workbench_v2_task_projection_is_bounded_and_omits_internal_content() {
        let task = json!({
            "execution_ref": format!("task:{}", "a".repeat(64)),
            "lifecycle_state": "terminal", "terminal_disposition": "failed",
            "phase": null, "origin_kind": "component", "error_count": 1,
            "display": {"title": "private goal", "model": "private model"},
            "task_port_ref": "private port", "owner_id": "private owner",
            "artifacts": [{"content": "private output"}],
            "errors": [{"code": "llm.failed", "message": "private message", "safe_params": {"input": "private input"}}],
        });
        let page = json!({"schema_version": "2.0", "tasks": [task], "next_cursor": "next"});
        let safe = redacted_workbench_task_list(&page, 1).expect("safe V2 page");
        assert_eq!(safe["tasks"][0]["terminal_disposition"], "failed");
        assert_eq!(safe["tasks"][0]["errors"][0]["code"], "llm.failed");
        assert_eq!(safe["next_cursor"], "next");
        assert!(!safe.to_string().contains("private"));
        assert!(redacted_workbench_task_list(&page, 0).is_err());
        assert!(
            redacted_workbench_task_list(&json!({"schema_version": "1.0", "runs": []}), 50)
                .is_err()
        );
        assert!(
            redacted_workbench_task(
                &json!({"execution_ref": "run-old", "lifecycle_state": "terminal"})
            )
            .is_err()
        );
    }

    #[test]
    fn workbench_v2_queries_reject_identity_injection_and_legacy_run_ids() {
        assert!(parse_query::<WorkbenchTaskQuery>("run_id=old").is_err());
        assert!(parse_query::<WorkbenchTaskListQuery>("limit=5&person_id=other").is_err());
        assert!(parse_query::<WorkbenchTaskQuery>(
            "execution_ref=task%3Aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&person_id=other"
        )
        .is_err());
        assert!(valid_workbench_task_ref(&format!(
            "task:{}",
            "a".repeat(64)
        )));
        assert!(!valid_workbench_task_ref(&format!(
            "task:{}",
            "A".repeat(64)
        )));
        assert!(!valid_workbench_task_ref("task:abc"));
    }

    #[test]
    fn workbench_task_cancel_body_is_bounded_and_rejects_authority_injection() {
        let execution_ref = format!("task:{}", "a".repeat(64));
        let valid = json!({
            "execution_ref": execution_ref,
            "reason": "explicit test cleanup",
        });
        assert!(serde_json::from_value::<WorkbenchTaskCancelBody>(valid.clone()).is_ok());
        for field in [
            "caller",
            "person_id",
            "workspace_id",
            "component_id",
            "owner_id",
        ] {
            let mut forged = valid.clone();
            forged[field] = json!("forged");
            assert!(serde_json::from_value::<WorkbenchTaskCancelBody>(forged).is_err());
        }
        assert!(valid_workbench_task_cancel_reason("explicit test cleanup"));
        assert!(!valid_workbench_task_cancel_reason(""));
        assert!(!valid_workbench_task_cancel_reason(" padded "));
        assert!(!valid_workbench_task_cancel_reason("contains\ncontrol"));
        assert!(!valid_workbench_task_cancel_reason(&"x".repeat(2_049)));
    }

    #[test]
    fn workbench_task_cancel_preserves_the_standard_control_result() {
        let execution_ref = format!("task:{}", "b".repeat(64));
        let result = json!({
            "schema_version": "2.0",
            "operation": "llm.control.task.cancel.result",
            "execution_ref": execution_ref,
            "disposition": "cancelling",
            "lifecycle_state": "cancelling",
            "receipt": {"replayed": false},
            "error": null,
        });
        assert_eq!(
            validate_workbench_task_cancel_response(result.clone(), &execution_ref)
                .expect("standard cancellation result"),
            result
        );
        let mut forged = result;
        forged["execution_ref"] = json!(format!("task:{}", "c".repeat(64)));
        assert!(validate_workbench_task_cancel_response(forged, &execution_ref).is_err());
    }

    #[test]
    fn workbench_delivery_projection_is_allowlisted_and_keeps_owner_scope_distinct() {
        let execution_ref = format!("task:{}", "a".repeat(64));
        let input = json!({
            "schema_version": "1.0",
            "execution_ref": execution_ref,
            "owner_sweep": {
                "correlation_scope": "owner-sweep",
                "state": "degraded",
                "last_attempt_at_unix_ms": MAX_JSON_SAFE_INTEGER,
                "last_successful_stage": "scope",
                "failure_stage": "pull",
                "error_class": "storage",
                "error_code": "beichen.workbench.delivery_storage_unavailable",
                "attempt_count": 7,
                "success_count": 3,
                "failure_count": 4,
                "person_id": "private-person",
                "raw_error": "private message",
            },
            "task": null,
            "private_context": "must not escape",
        });
        let safe = redacted_workbench_delivery_diagnostics(&input, &execution_ref)
            .expect("safe delivery projection");
        assert_eq!(safe["owner_sweep"]["correlation_scope"], "owner-sweep");
        for error_code in [
            "beichen.runtime_degraded_ingress_denied",
            "beichen.input_queue_full",
            "beichen.workbench_feedback_thread_not_found",
            "beichen.workbench_feedback_thread_conflict",
            "beichen.workbench_terminal_invalid",
            "sidecar.handler_failed",
        ] {
            let mut candidate = input.clone();
            candidate["owner_sweep"]["error_code"] = Value::String(error_code.to_owned());
            assert!(
                redacted_workbench_delivery_diagnostics(&candidate, &execution_ref).is_ok(),
                "closed delivery code rejected: {error_code}"
            );
        }
        assert_eq!(
            safe["owner_sweep"]["last_attempt_at_unix_ms"],
            MAX_JSON_SAFE_INTEGER
        );
        assert_eq!(
            safe["owner_sweep"]["error_code"],
            "beichen.workbench.delivery_storage_unavailable"
        );
        assert!(safe["task"].is_null());
        assert!(!safe.to_string().contains("private"));

        let healthy = json!({
            "schema_version": "1.0",
            "execution_ref": execution_ref,
            "owner_sweep": null,
            "task": {
                "correlation_scope": "task",
                "state": "healthy",
                "last_attempt_at_unix_ms": 5,
                "last_successful_stage": "ack",
                "failure_stage": null,
                "error_class": null,
                "error_code": null,
                "attempt_count": 2,
                "success_count": 2,
                "failure_count": 0,
            },
        });
        assert!(redacted_workbench_delivery_diagnostics(&healthy, &execution_ref).is_ok());
        let mut cleanup_failed = healthy.clone();
        cleanup_failed["task"]["post_ack_release"] = json!({
            "status": "failed", "thread_status": null, "release_requested": null,
            "error_code": "beichen.workbench_post_ack_release_failed",
            "local_task_id": format!("batk_{}", "a".repeat(32)), "observed_at_unix_ms": 5,
            "raw_error": "private details",
        });
        let cleanup_projection =
            redacted_workbench_delivery_diagnostics(&cleanup_failed, &execution_ref).expect("expected a value in test workbench delivery projection is allowlisted and keeps owner scope distinct");
        assert_eq!(cleanup_projection["task"]["state"], "healthy");
        assert_eq!(
            cleanup_projection["task"]["post_ack_release"]["status"],
            "failed"
        );
        assert_eq!(
            cleanup_projection["task"]["post_ack_release"]["local_task_id"],
            cleanup_failed["task"]["post_ack_release"]["local_task_id"]
        );
        assert!(!cleanup_projection.to_string().contains("private"));
        cleanup_failed["task"]["post_ack_release"] = Value::Null;
        assert_eq!(
            redacted_workbench_delivery_diagnostics(&cleanup_failed, &execution_ref).expect("expected a value in test workbench delivery projection is allowlisted and keeps owner scope distinct")["task"]
                ["post_ack_release"]["status"],
            "unavailable"
        );

        let mut invalid = input.clone();
        invalid["owner_sweep"]["error_code"] = json!("llm.workbench.private_message");
        assert!(redacted_workbench_delivery_diagnostics(&invalid, &execution_ref).is_err());
        let mut overflow = input.clone();
        overflow["owner_sweep"]["last_attempt_at_unix_ms"] = json!(MAX_JSON_SAFE_INTEGER + 1);
        assert!(redacted_workbench_delivery_diagnostics(&overflow, &execution_ref).is_err());
        let mut inconsistent = healthy.clone();
        inconsistent["task"]["failure_stage"] = json!("pull");
        assert!(redacted_workbench_delivery_diagnostics(&inconsistent, &execution_ref).is_err());
        let mut degraded_without_failure = healthy;
        degraded_without_failure["task"]["state"] = json!("degraded");
        assert!(
            redacted_workbench_delivery_diagnostics(&degraded_without_failure, &execution_ref)
                .is_err()
        );
        let mut count_overflow = input;
        count_overflow["owner_sweep"]["attempt_count"] = json!(2);
        count_overflow["owner_sweep"]["success_count"] = json!(3);
        assert!(redacted_workbench_delivery_diagnostics(&count_overflow, &execution_ref).is_err());
    }

    #[test]
    fn cognition_chain_request_defaults_to_conversation_and_rejects_open_scope() {
        let request: CognitionChainRequest =
            serde_json::from_value(json!({"request_id": "r17:planned"})).expect("expected a value in test cognition chain request defaults to conversation and rejects open scope");
        assert_eq!(
            serde_json::to_value(request.target).expect("expected a value in test cognition chain request defaults to conversation and rejects open scope"),
            "conversation"
        );
        for target in ["conversation", "formal_commit", "recovery_cache"] {
            let request: CognitionChainRequest =
                serde_json::from_value(json!({"request_id": "r17:planned", "target": target}))
                    .expect("expected a value in test cognition chain request defaults to conversation and rejects open scope");
            assert_eq!(serde_json::to_value(request.target).expect("expected a value in test cognition chain request defaults to conversation and rejects open scope"), target);
        }
        for invalid in [
            json!({"request_id": "r17:planned", "target": "repair_admin"}),
            json!({"request_id": "r17:planned", "person_id": "foreign"}),
            json!({"request_id": "r17:planned", "target": null}),
        ] {
            assert!(serde_json::from_value::<CognitionChainRequest>(invalid).is_err());
        }
    }

    #[test]
    fn r21_xingshi_agent_bridge_is_typed_and_owner_scoped() {
        let request: AgentXingshiFormalRunOnceRequest = serde_json::from_value(json!({
            "request_id": "r21:xingshi-daily-event",
            "task_kind": "daily_event",
            "period_key": "2026-09-12"
        }))
        .expect("typed formal run request");
        assert_eq!(request.request_id, "r21:xingshi-daily-event");
        assert_eq!(
            request.task_kind,
            yichen_xingshi_runtime::FormalTaskKind::DailyEvent
        );
        for forged in [
            json!({"request_id":"r21:test", "task_kind":"daily_event",
                "period_key":"2026-09-12", "person_id":"foreign"}),
            json!({"request_id":"r21:test", "task_kind":"daily_event",
                "period_key":"2026-09-12", "workspace_id":"foreign"}),
            json!({"request_id":"r21:test", "task_kind":"daily_event",
                "period_key":"2026-09-12", "now_unix_ms":1}),
            json!({"request_id":"r21:test", "task_kind":"daily_event",
                "period_key":"2026-09-12", "source_selection":{}}),
        ] {
            assert!(serde_json::from_value::<AgentXingshiFormalRunOnceRequest>(forged).is_err());
        }
        assert!(parse_query::<AgentXingshiFormalRunQuery>("run_id=formal-01").is_ok());
        for forged in [
            "run_id=formal-01&person_id=foreign",
            "run_id=formal-01&workspace_id=foreign",
            "run_id=formal-01&actor_id=foreign",
            "run_id=formal-01&beichen_run_id=run_00000000000000000000000000000000",
            "run_id=formal-01&now_unix_ms=1",
            "run_id=formal-01&run_id=formal-02",
        ] {
            assert!(parse_query::<AgentXingshiFormalRunQuery>(forged).is_err());
        }

        let business_query: AgentXingshiFormalBusinessQueryRequest =
            serde_json::from_value(json!({
                "dataset": "cognition_records",
                "query_text": "r21-continuity-marker",
                "limit": 20,
                "offset": 0,
                "max_output_bytes": 40960
            }))
            .expect("typed formal business query");
        assert!(valid_agent_xingshi_formal_business_query(&business_query));
        let dialogue_query: AgentXingshiFormalBusinessQueryRequest =
            serde_json::from_value(json!({
                "dataset":"formal_memory_dialogue", "query_text":null,
                "limit":20, "offset":20, "max_output_bytes":40960
            }))
            .expect("typed dialogue page query");
        assert!(valid_agent_xingshi_formal_business_query(&dialogue_query));
        for invalid in [
            json!({"dataset":"business_mutation_receipts", "query_text":null,
                "limit":20, "offset":0, "max_output_bytes":40960}),
            json!({"dataset":"formal_memory", "query_text":null,
                "limit":21, "offset":0, "max_output_bytes":40960}),
            json!({"dataset":"formal_memory", "query_text":null,
                "limit":20, "offset":0, "max_output_bytes":40961}),
            json!({"dataset":"formal_memory", "query_text":null,
                "limit":20, "offset":1, "max_output_bytes":40960}),
        ] {
            let request: AgentXingshiFormalBusinessQueryRequest =
                serde_json::from_value(invalid).expect("typed but bounded query");
            assert!(!valid_agent_xingshi_formal_business_query(&request));
        }
        assert!(
            serde_json::from_value::<AgentXingshiFormalBusinessQueryRequest>(json!({
                "dataset":"formal_memory", "query_text":null,
                "limit":20, "offset":0, "max_output_bytes":40960,
                "person_id":"foreign"
            }))
            .is_err()
        );

        let source = include_str!("agent_bridge.rs");
        let handlers = source
            .split_once("fn handle_xingshi_formal_run_once(")
            .expect("formal bridge handlers")
            .1
            .split_once("fn cognition_diagnostic_unavailable(")
            .expect("handler boundary")
            .0;
        for marker in [
            "xingshi_agent_owner_context(&app)?",
            "require_unchanged_xingshi_agent_owner(&app, &owner)?",
            "xingshi_formal_run_once(",
            "xingshi_formal_get(",
            "xingshi_formal_failure_diagnostic_for_authenticated_owner(",
            "xingshi_organizer_schedule_status(",
            "xingshi_formal_integrity_for_authenticated_owner(",
            "xingshi_m01_watermark_for_authenticated_owner(",
            "xingshi_formal_business_query(",
            "source_selection: None",
        ] {
            assert!(
                handlers.contains(marker),
                "missing formal bridge contract {marker}"
            );
        }
        assert_eq!(
            handlers
                .matches("run_xingshi_formal_blocking(move ||")
                .count(),
            7,
            "every formal bridge handler must use the common blocking boundary"
        );

        let routes = source
            .split_once("async fn handle_connection(")
            .expect("agent bridge connection handler")
            .1
            .split_once("fn stable_agent_error_code(")
            .expect("route boundary")
            .0;
        for awaited_handler in [
            "handle_xingshi_formal_run_once(app, body).await",
            "handle_xingshi_formal_get(app, query).await",
            "handle_xingshi_formal_failure_diagnostic(app, query).await",
            "handle_xingshi_organizer_schedule_status(app).await",
            "handle_xingshi_m01_watermark(app).await",
            "handle_xingshi_formal_integrity(app, query).await",
            "handle_xingshi_formal_business_query(app, body).await",
        ] {
            assert!(
                routes.contains(awaited_handler),
                "formal route does not await blocking handler {awaited_handler}"
            );
        }

        let catalog = handle_control().to_string();
        for endpoint in [
            "/api/agent/v1/xingshi/formal/run-once",
            "/api/agent/v1/xingshi/formal/run?run_id=...",
            "/api/agent/v1/xingshi/formal/failure-diagnostic?run_id=...",
            "/api/agent/v1/xingshi/organizer/schedule-status",
            "/api/agent/v1/xingshi/formal/m01-watermark",
            "/api/agent/v1/xingshi/formal/integrity?run_id=...",
            "/api/agent/v1/xingshi/formal/business-query",
        ] {
            assert!(catalog.contains(endpoint), "missing endpoint {endpoint}");
        }
        let control = handle_control();
        let capability = control["capabilities"]
            .as_array()
            .expect("control capabilities")
            .iter()
            .find(|item| item["id"] == "xingshi.formal_control")
            .expect("formal control capability");
        assert_eq!(capability["identity"], "current_person_and_workspace");
        assert_eq!(capability["arbitrary_scope"], false);
        assert_eq!(
            capability["business_projection"],
            "authenticated_public_formal_rows"
        );
        assert_eq!(
            capability["integrity_projection"],
            "content_free_route_hashes_receipt_row_counts_period_head_source_marker_and_m01_watermark"
        );
    }

    #[test]
    fn xingshi_notice_failure_query_defaults_external_typed_read_and_closes_scope() {
        let external =
            parse_query::<AgentXingshiFormalFailureDiagnosticQuery>("run_id=xrun%3Aformal-01")
                .expect("external diagnostic query");
        assert!(external.include_typed_terminal);
        let model_safe = parse_query::<AgentXingshiFormalFailureDiagnosticQuery>(
            "run_id=xrun%3Aformal-01&include_typed_terminal=false",
        )
        .expect("model-safe diagnostic query");
        assert!(!model_safe.include_typed_terminal);
        let explicit_external = parse_query::<AgentXingshiFormalFailureDiagnosticQuery>(
            "run_id=xrun%3Aformal-01&include_typed_terminal=true",
        )
        .expect("explicit external diagnostic query");
        assert!(explicit_external.include_typed_terminal);
        for forged in [
            "run_id=xrun%3Aformal-01&person_id=foreign",
            "run_id=xrun%3Aformal-01&workspace_id=foreign",
            "run_id=xrun%3Aformal-01&queue_job_id=foreign",
            "run_id=xrun%3Aformal-01&include_typed_terminal=false&include_typed_terminal=true",
            "run_id=xrun%3Aformal-01&include_typed_terminal=0",
            "run_id=xrun%3Aformal-01&include_typed_terminal=False",
            "run_id=xrun%3Aformal-01&include_typed_terminal=yes",
            "run_id=xrun%3Aformal-01&include_typed_terminal=",
        ] {
            assert!(parse_query::<AgentXingshiFormalFailureDiagnosticQuery>(forged).is_err());
        }
        for scope_error in [
            "agent.identity_changed",
            "agent.identity_unavailable",
            "agent.authentication_required",
            "identity.authentication_required",
            "identity.session_changed",
            "resource.manager_session_interrupted",
        ] {
            assert!(xingshi_formal_failure_diagnostic_scope_error(scope_error));
        }
        assert!(!xingshi_formal_failure_diagnostic_scope_error(
            "beichen.read_diagnostics_busy"
        ));

        let source = include_str!("agent_bridge.rs");
        let handler = source
            .split_once("async fn handle_xingshi_formal_failure_diagnostic(")
            .expect("failure diagnostic handler")
            .1
            .split_once("async fn handle_xingshi_organizer_schedule_status(")
            .expect("failure diagnostic handler boundary")
            .0;
        let skip = handler
            .find("if !query.include_typed_terminal")
            .expect("model-safe sidecar skip");
        let sidecar = handler
            .find("xingshi_formal_failure_diagnostic_for_authenticated_owner(")
            .expect("external typed sidecar read");
        assert!(
            skip < sidecar,
            "the in-process model path must return before the sidecar read"
        );
        assert!(handler.contains("let expected_owner = owner.clone();"));
        assert_eq!(
            handler
                .matches("require_unchanged_xingshi_agent_owner")
                .count(),
            4,
            "snapshot and typed reads must remain fenced to the original owner before and after await"
        );
    }

    #[test]
    fn xingshi_notice_no_model_failure_keeps_queue_details_without_sidecar_reentry() {
        let snapshot: crate::xingshi_formal::XingshiFormalGetResult =
            serde_json::from_value(json!({
                "run": {
                    "run_id": "xrun:formal-01",
                    "job_id": "xjob:formal-01",
                    "workspace_id": "database-workspace-01",
                    "task_kind": "daily_event",
                    "period_key": "2026-09-14",
                    "generation": 1,
                    "supersedes_run_id": null,
                    "supersession_kind": null,
                    "trigger_kind": "scheduled",
                    "status": "failed",
                    "timezone_name": "Asia/Hong_Kong",
                    "window_start_unix_ms": 1,
                    "window_end_exclusive_unix_ms": 2,
                    "graph_id": "xingshi.formal.daily_event",
                    "graph_hash": "graph-hash",
                    "binding_version": 1,
                    "prompt_bundle_hash": "prompt-hash",
                    "output_contract_version": 1,
                    "route": {},
                    "source_manifest_sha256": null,
                    "source_fingerprint_sha256": null,
                    "error_code": "xingshi.formal.source_load_failed",
                    "revision": 4,
                    "created_at_unix_ms": 1,
                    "updated_at_unix_ms": 2
                },
                "job": {
                    "trace": {
                        "trace_id": "0123456789abcdef0123456789abcdef",
                        "span_id": "0123456789abcdef"
                    },
                    "job_id": "xjob:formal-01",
                    "job_type": "xingshi.formal.daily_event",
                    "workspace_id": "database-workspace-01",
                    "created_by": "person-01",
                    "state": "failed",
                    "steps": [{
                        "step_id": "load-source",
                        "operation": "xingshi.formal.source.load",
                        "state": "failed",
                        "replay_policy": "checkpointed",
                        "checkpoint_ref": null,
                        "attempt": 2,
                        "max_attempts": 3,
                        "progress": {"completed_units": 0, "total_units": 1},
                        "error": {
                            "code": "xingshi.formal.source_load_failed",
                            "category": "dependency_unavailable",
                            "message_key": "error.xingshi.formal.source_load_failed",
                            "safe_params": {"module": "source", "formal_attempt": 2},
                            "retryability": "automatic",
                            "severity": "error",
                            "trace_id": "0123456789abcdef0123456789abcdef"
                        },
                        "started_at_unix_ms": 1,
                        "finished_at_unix_ms": 2
                    }],
                    "current_step_id": "load-source",
                    "progress": {"completed_units": 0, "total_units": 1},
                    "cancellation": null,
                    "error": {
                        "code": "xingshi.formal.source_load_failed",
                        "category": "dependency_unavailable",
                        "message_key": "error.xingshi.formal.source_load_failed",
                        "safe_params": {"module": "source", "formal_attempt": 2},
                        "retryability": "automatic",
                        "severity": "error",
                        "trace_id": "fedcba9876543210fedcba9876543210"
                    },
                    "created_at_unix_ms": 1,
                    "updated_at_unix_ms": 2,
                    "revision": 7
                }
            }))
            .expect("formal failure snapshot");
        let projected =
            project_xingshi_formal_failure_diagnostic(snapshot.clone(), "person-01", None, None)
                .expect("model-safe projection");
        assert_eq!(projected["schema_version"], 1);
        assert_eq!(projected["formal_run_id"], "xrun:formal-01");
        assert_eq!(projected["queue_job_id"], "xjob:formal-01");
        assert_eq!(projected["run_revision"], 4);
        assert_eq!(projected["queue_revision"], 7);
        assert_eq!(projected["step_id"], "load-source");
        assert_eq!(projected["formal_attempt"], 2);
        assert_eq!(projected["max_attempts"], 3);
        assert_eq!(projected["queue_error"]["safe_params"]["module"], "source");
        assert_eq!(projected["step_error"]["safe_params"]["formal_attempt"], 2);
        assert!(projected["queue_error"].get("trace_id").is_none());
        assert!(projected["step_error"].get("trace_id").is_none());
        assert!(projected["typed_terminal"].is_null());
        assert_eq!(projected["typed_terminal_read_state"], "not_read");
        assert_eq!(
            projected["typed_terminal_unavailable_reason"],
            "sidecar_read_skipped_to_avoid_in_process_reentry"
        );
        assert!(projected["cognition_chain"].is_null());
        assert_eq!(
            projected["cognition_chain_unavailable_reason"],
            "not_captured_by_formal_failure_diagnostic"
        );
        let sidecar_unavailable = project_xingshi_formal_failure_diagnostic(
            snapshot.clone(),
            "person-01",
            None,
            Some("beichen.read_diagnostics_busy".to_owned()),
        )
        .expect("PG snapshot survives a sidecar diagnostic failure");
        assert_eq!(sidecar_unavailable["queue_revision"], 7);
        assert_eq!(
            sidecar_unavailable["typed_terminal_read_state"],
            "unavailable"
        );
        assert_eq!(
            sidecar_unavailable["typed_terminal_read_error_code"],
            "beichen.read_diagnostics_busy"
        );
        assert_eq!(
            sidecar_unavailable["typed_terminal_unavailable_reason"],
            "sidecar_busy"
        );
        assert_eq!(sidecar_unavailable["typed_terminal_read_stage"], "sidecar_rpc");
        for (code, stage, reason, read_state) in [
            ("xingshi.formal_failure_diagnostic_checkpoint_unavailable", "checkpoint", "checkpoint_unavailable", "unavailable"),
            ("xingshi.formal_failure_diagnostic_sidecar_rpc_failed", "sidecar_rpc", "sidecar_rpc_failed", "unavailable"),
            ("xingshi.formal_failure_diagnostic_no_model_ticket", "model_ticket", "no_model_ticket", "not_applicable"),
            ("xingshi.formal_failure_diagnostic_not_applicable", "formal_run", "model_failure_not_applicable", "not_applicable"),
        ] {
            let safe = project_xingshi_formal_failure_diagnostic(snapshot.clone(), "person-01", None, Some(code.to_owned())).unwrap();
            assert_eq!(safe["typed_terminal_read_stage"], stage);
            assert_eq!(safe["typed_terminal_unavailable_reason"], reason);
            assert_eq!(safe["typed_terminal_read_state"], read_state);
            assert!(safe["beichen_status"].is_null(), "never infer the model status from a formal run");
            if read_state == "not_applicable" { assert!(safe["typed_terminal_read_error_code"].is_null()); }
        }
        assert!(
            project_xingshi_formal_failure_diagnostic(snapshot, "other-person", None, None)
                .is_err(),
            "queue ownership must remain bound to the authenticated actor"
        );
    }

    #[test]
    fn formal_blocking_boundary_moves_sync_runtime_work_off_async_executor() {
        use std::{
            panic::{AssertUnwindSafe, catch_unwind},
            sync::{Arc, Mutex},
        };

        let direct_lock = Arc::new(Mutex::new(()));
        let direct_call_lock = Arc::clone(&direct_lock);
        let direct = catch_unwind(AssertUnwindSafe(|| {
            tauri::async_runtime::block_on(async move {
                let _guard = direct_call_lock.lock().expect("direct test lock");
                let nested_runtime = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("nested runtime");
                nested_runtime.block_on(async {});
            });
        }));
        assert!(
            direct.is_err(),
            "direct sync work must reproduce nested-runtime panic"
        );
        assert!(
            direct_lock.is_poisoned(),
            "the direct reproduction must demonstrate why the boundary precedes store locking"
        );

        let bounded_lock = Arc::new(Mutex::new(()));
        let blocking_call_lock = Arc::clone(&bounded_lock);
        let result = tauri::async_runtime::block_on(async move {
            run_xingshi_formal_blocking(move || {
                let _guard = blocking_call_lock.lock().expect("blocking test lock");
                let nested_runtime = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .map_err(|_| "test.runtime_build_failed".to_owned())?;
                nested_runtime.block_on(async {});
                Ok("completed")
            })
            .await
        });
        assert_eq!(result.as_deref(), Ok("completed"));
        assert!(
            !bounded_lock.is_poisoned(),
            "blocking execution must complete without poisoning the protected test store"
        );
    }

    #[test]
    fn formal_blocking_boundary_returns_bounded_safe_worker_panic() {
        let error = tauri::async_runtime::block_on(run_xingshi_formal_blocking(
            || -> Result<(), String> { panic!("private formal worker detail") },
        ))
        .expect_err("worker panic must become a safe error");
        assert_eq!(error, "agent.xingshi_formal_worker_panicked");
        assert_eq!(stable_agent_error_code(&error), error);
        assert!(!error.contains("private"));
        assert!(error.len() <= 128);

        let next = tauri::async_runtime::block_on(run_xingshi_formal_blocking(|| Ok(7)))
            .expect("blocking pool remains usable after worker panic");
        assert_eq!(next, 7);
    }

    #[test]
    fn personal_link_diagnostics_preserve_partial_unknown_and_reject_false_ready() {
        use crate::personal_identity_link::{
            PersonalLinkDiagnosticSnapshot, PersonalLinkDiagnosticStage,
        };
        let mut snapshot = PersonalLinkDiagnosticSnapshot {
            link_id: "personal-link:test-1".to_owned(),
            stage: PersonalLinkDiagnosticStage::PeerAssociated,
            local_binding_ready: None,
            peer_binding_acknowledged: true,
            credential_pair_ready: true,
            revoked: false,
            generation: 1,
            observed_at_unix_ms: 10,
            error_code: Some("personal.link_store_busy".to_owned()),
        };
        let partial = personal_link_diagnostic_projection(Ok(snapshot.clone())).expect("expected a value in test personal link diagnostics preserve partial unknown and reject false ready");
        assert_eq!(partial["status"], "partial");
        assert!(partial["local_binding_ready"].is_null());
        assert!(partial.get("person_id").is_none());
        assert!(partial.get("device_id").is_none());
        snapshot.stage = PersonalLinkDiagnosticStage::Ready;
        assert!(personal_link_diagnostic_projection(Ok(snapshot.clone())).is_err());
        snapshot.local_binding_ready = Some(true);
        snapshot.error_code = None;
        assert_eq!(
            personal_link_diagnostic_projection(Ok(snapshot.clone())).expect("expected a value in test personal link diagnostics preserve partial unknown and reject false ready")["stage"],
            "ready"
        );
        snapshot.revoked = true;
        assert!(personal_link_diagnostic_projection(Ok(snapshot)).is_err());
        let missing = personal_link_diagnostic_projection(Err("personal.link_not_found")).expect("expected a value in test personal link diagnostics preserve partial unknown and reject false ready");
        assert_eq!(missing["status"], "not_found");
        assert!(missing["local_binding_ready"].is_null());
        assert!(
            parse_query::<PersonalLinkDiagnosticsQuery>("link_ref=abc&person_id=foreign").is_err()
        );
        assert!(parse_query::<PersonalLinkDiagnosticsQuery>("link_ref=abc&link_ref=def").is_err());
        assert!(!valid_conversation_request_id("../foreign/link"));
    }

    #[test]
    fn cognition_diagnostics_redact_content_and_do_not_invent_current_counts() {
        let mut health: crate::xingshi_formal::XingshiFormalHealth = serde_json::from_value(json!({
            "task_group_id":"secret-group", "task_group_title":"secret-title", "binding_profile_id":"secret-profile",
            "runtime_ready":true, "ready_node_ids":["secret-node"], "worker_alive":true,
            "scheduler_alive":true, "postgres_ready":true, "beichen_analysis_ready":true,
            "backup_ready":true, "analysis_tasks_ready":true,
            "cognition_retrieval_mode":"lexical_fallback", "cognition_retrieval_degraded":true,
            "settings_revision":2, "last_heartbeat_unix_ms":10, "last_worker_heartbeat_unix_ms":9,
            "last_success_unix_ms":8, "last_error_code":"secret contents",
            "current_run_id":"secret-run", "current_job_id":"secret-job", "current_lease_observed_unix_ms":10,
            "next_due_at_unix_ms":20, "pending_runs":4, "running_runs":1, "blocked_runs":2, "failed_runs":3,
            "oldest_active_updated_at_unix_ms":7, "blocked_reason":"xingshi.formal.gateway_unavailable"
        })).expect("expected a value in test cognition diagnostics redact content and do not invent current counts");
        let fresh = cognition_formal_diagnostic_projection(Ok(health.clone()), 12);
        assert_eq!(fresh["status"], "observed");
        assert_eq!(fresh["pending_runs"], 4);
        assert!(!fresh.to_string().contains("secret"));
        health.scheduler_alive = false;
        let stale = cognition_formal_diagnostic_projection(Ok(health), 1000);
        assert_eq!(stale["status"], "stale");
        assert!(stale["pending_runs"].is_null());
        assert!(stale["runtime_ready"].is_null());
        assert_eq!(stale["last_heartbeat_unix_ms"], 10);
        let unavailable =
            cognition_formal_diagnostic_projection(Err("xingshi.formal.diagnostics_busy"), 1000);
        assert_eq!(unavailable["status"], "unavailable");
        assert!(unavailable.get("pending_runs").is_none());
    }

    #[test]
    fn cognition_cache_diagnostics_require_valid_metadata_and_hide_raw_identifiers() {
        let mut raw = json!({"contract":"beichen.cognition-recovery-cache.v1",
            "state":"active", "active":true, "watermark":3, "pending_entry_count":2,
            "confirmed_entry_count":1, "unlinked_entry_count":0, "confirmed_through_sequence":1,
            "replay_resume_after_sequence":1, "activation_id":"secret", "incident_id":"secret",
            "last_owner_probe_receipt_id":"secret", "content":"secret"});
        let safe = cognition_recovery_diagnostic_projection(Ok(raw.clone()), 10);
        assert_eq!(safe["status"], "observed");
        assert_eq!(safe["pending_entry_count"], 2);
        assert!(!safe.to_string().contains("secret"));
        raw["active"] = json!(false);
        assert_eq!(
            cognition_recovery_diagnostic_projection(Ok(raw.clone()), 10)["status"],
            "unavailable"
        );
        raw["active"] = json!(true);
        raw["pending_entry_count"] = Value::Null;
        assert_eq!(
            cognition_recovery_diagnostic_projection(Ok(raw), 10)["status"],
            "unavailable"
        );
    }

    #[test]
    fn recovery_diagnostics_project_owned_safe_failure_code() {
        let unavailable = cognition_recovery_diagnostic_projection(
            Err("beichen.recovery_cache_status_invalid".to_owned()),
            10,
        );
        assert_eq!(unavailable["status"], "unavailable");
        assert_eq!(
            unavailable["error_code"],
            "beichen.recovery_cache_status_invalid"
        );
    }

    #[test]
    fn live_thread_release_projection_keeps_unknown_distinct_from_released() {
        let execution_ref = format!("task:{}", "a".repeat(64));
        let released = json!({
            "schema_version": 1,
            "status": "released",
            "thread_status": "RELEASED",
            "release_requested": true,
            "error_code": null,
            "observed_at_unix_ms": 7,
            "source": "live_sidecar_runtime",
            "thread_id": "private",
        });
        let safe = redacted_workbench_thread_release_diagnostics(&released, &execution_ref)
            .expect("released projection");
        assert_eq!(safe["status"], "released");
        assert!(safe.get("thread_id").is_none());

        for (status, error_code) in [
            ("not_found", "beichen.agent_task_not_found"),
            ("unavailable", "beichen.logical_work_threads_unavailable"),
        ] {
            let unknown = json!({
                "schema_version": 1, "status": status, "thread_status": null,
                "release_requested": null, "error_code": error_code,
                "observed_at_unix_ms": 8, "source": "live_sidecar_runtime",
            });
            let projection =
                redacted_workbench_thread_release_diagnostics(&unknown, &execution_ref)
                    .expect("unknown projection");
            assert_eq!(projection["status"], status);
            assert_ne!(projection["status"], "released");
        }
        let binding_missing = json!({
            "schema_version": 1, "status": "not_found", "thread_status": null,
            "release_requested": null, "error_code": "beichen.workbench.binding_not_found",
            "observed_at_unix_ms": 9, "source": "desktop_delivery_binding",
        });
        assert_eq!(
            redacted_workbench_thread_release_diagnostics(&binding_missing, &execution_ref)
                .expect("missing binding projection")["status"],
            "not_found"
        );
        let gateway_busy = json!({
            "schema_version": 1, "status": "unavailable", "thread_status": null,
            "release_requested": null,
            "error_code": "beichen.workbench_thread_diagnostics_unavailable",
            "observed_at_unix_ms": 10, "source": "desktop_sidecar_gateway",
        });
        assert_eq!(
            redacted_workbench_thread_release_diagnostics(&gateway_busy, &execution_ref)
                .expect("busy gateway projection")["status"],
            "unavailable"
        );
        let mut invalid = released;
        invalid["status"] = json!("pending");
        assert!(redacted_workbench_thread_release_diagnostics(&invalid, &execution_ref).is_err());
    }

    #[test]
    fn live_capability_catalog_projection_exposes_only_binding_and_counts() {
        let input = json!({
            "availability": "available",
            "generation": 9,
            "catalog_hash": "a".repeat(64),
            "workspace_scope": "personal",
            "identity_kind": "formal_device",
            "visibility_mode": "allowlist",
            "visible_provider_module_count": 4,
            "visible_package_count": 7,
            "visible_tool_count": 19,
            "granted_permissions": ["private.permission"],
            "tools": [{"definition": "private"}],
        });
        let safe =
            redacted_capability_registry_diagnostics(&input).expect("live catalog projection");
        assert_eq!(safe["generation"], 9);
        assert_eq!(safe["source"], "live_tool_gateway_visible_catalog");
        assert!(safe.get("granted_permissions").is_none());
        assert!(safe.get("tools").is_none());
        assert!(!safe.to_string().contains("private"));

        let mut invalid = input;
        invalid["catalog_hash"] = json!("prompt-snapshot-hash");
        assert!(redacted_capability_registry_diagnostics(&invalid).is_err());

        let unavailable = json!({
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
        });
        let safe_unavailable = redacted_capability_registry_diagnostics(&unavailable)
            .expect("unavailable catalog projection");
        assert_eq!(safe_unavailable["availability"], "unavailable");
        assert!(safe_unavailable["catalog_hash"].is_null());
    }

    #[test]
    fn query_parser_accepts_typed_numeric_fields_and_rejects_invalid_values() {
        let diagnostics: DiagnosticsQuery =
            parse_query("limit=25&cursor=42&code=component.discovery_failed")
                .expect("diagnostics query");
        assert_eq!(diagnostics.limit, Some(25));
        assert_eq!(diagnostics.cursor, Some(42));
        assert_eq!(
            diagnostics.code.as_deref(),
            Some("component.discovery_failed")
        );

        let runs: WorkbenchTaskListQuery =
            parse_query("limit=10&cursor=next%2Fpage").expect("task query");
        assert_eq!(runs.limit, Some(10));
        assert_eq!(runs.cursor.as_deref(), Some("next/page"));

        let components: ComponentInstancesQuery =
            parse_query("instance_id=instance-01").expect("component query");
        assert_eq!(components.instance_id.as_deref(), Some("instance-01"));

        assert_eq!(
            parse_query::<DiagnosticsQuery>("limit=not-a-number")
                .err()
                .expect("invalid numeric query"),
            "agent.query_invalid"
        );
        assert_eq!(
            stable_agent_error_code("agent.body_invalid: expected value"),
            "agent.body_invalid"
        );
        assert_eq!(
            stable_agent_error_code("llm.workbench.runtime_unavailable"),
            "llm.workbench.runtime_unavailable"
        );
        assert_eq!(
            stable_agent_error_code("llm.workbench.runtime_unavailable/unsafe"),
            "agent.request_failed"
        );
    }

    #[test]
    fn component_workbench_delivery_projects_only_its_typed_status_fields() {
        let mut fields = vec![
            (
                "execution_ref",
                InstanceSafeFieldValue::String(format!("task:{}", "a".repeat(64))),
            ),
            ("poll_count", InstanceSafeFieldValue::Integer(12)),
            ("pull_retry_count", InstanceSafeFieldValue::Integer(1)),
            ("ack_retry_count", InstanceSafeFieldValue::Integer(2)),
            (
                "validation_outcome",
                InstanceSafeFieldValue::String("accepted".into()),
            ),
            (
                "result_state_committed",
                InstanceSafeFieldValue::Boolean(true),
            ),
            (
                "result_state_emitted",
                InstanceSafeFieldValue::Boolean(true),
            ),
            ("ack_committed", InstanceSafeFieldValue::Boolean(false)),
        ];
        for key in [
            "terminal_first_observed_at",
            "pull_started_at",
            "pull_completed_at",
            "result_state_committed_at",
            "result_state_emitted_at",
            "ack_started_at",
            "ack_completed_at",
        ] {
            fields.push((
                key,
                InstanceSafeFieldValue::String("2026-09-08T01:00:00.000Z".into()),
            ));
        }
        let mut status = yichen_contracts::InstanceStatusSnapshot {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            instance_id: "instance-inspiration".into(),
            revision: 1,
            title: None,
            summary: None,
            dirty: false,
            current_object_ref: None,
            selection_ref: None,
            safe_fields: fields
                .into_iter()
                .map(|(key, value)| yichen_contracts::InstanceSafeField {
                    key: format!("yichen.inspiration_generator.delivery_{key}"),
                    value,
                })
                .collect(),
            available_commands: Vec::new(),
        };
        status
            .safe_fields
            .push(yichen_contracts::InstanceSafeField {
                key: "yichen.inspiration_generator.delivery_prompt".into(),
                value: InstanceSafeFieldValue::String("not part of diagnostic schema".into()),
            });
        let projection = serde_json::to_value(component_workbench_delivery(
            "yichen.inspiration_generator",
            Some(&status),
        ))
        .expect("expected a value in test component workbench delivery projects only its typed status fields");
        assert_eq!(projection.as_object().expect("expected a value in test component workbench delivery projects only its typed status fields").len(), 15);
        assert_eq!(projection["poll_count"], 12);
        assert_eq!(projection["result_state_emitted"], true);
        assert_eq!(projection["ack_committed"], false);
        assert_eq!(projection["pull_completed_at"], "2026-09-08T01:00:00.000Z");
        assert!(projection.get("prompt").is_none());
        assert!(component_workbench_delivery("yichen.reader", Some(&status)).is_none());
        assert!(component_workbench_delivery("yichen.inspiration_generator", None).is_none());
    }

    #[test]
    fn agent_component_observation_cold_driver_read_preserves_host_locks() {
        use std::sync::{Arc, Mutex};

        let locks = Arc::new((Mutex::new(()), Mutex::new(())));
        let worker_locks = Arc::clone(&locks);
        let result = tauri::async_runtime::block_on(async move {
            component_observation_worker(move || {
                let _metadata = worker_locks.0.lock().unwrap();
                let _source = worker_locks.1.lock().unwrap();
                // With no host, the real synchronous driver enters its runtime but cannot dial.
                assert!(postgres::Config::new().connect(postgres::NoTls).is_err());
                Ok(serde_json::Value::Null)
            }).await
        });
        assert_eq!(result, Ok(serde_json::Value::Null));
        assert!(locks.0.lock().is_ok() && locks.1.lock().is_ok());
    }

    #[test]
    fn agent_component_observation_contract_is_supported_and_contains_only_redacted_fields() {
        let catalog = handle_control();
        let capability = catalog["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .find(|entry| entry["id"] == "component.instances_status_queue")
            .expect("component observation capability");
        assert_eq!(capability["status"], "supported");

        let value = serde_json::to_value(ComponentInstancesProjection {
            schema_version: 1,
            instances: vec![
                ComponentInstanceProjection {
                    instance_id: "instance-01".to_owned(),
                    component_id: "fixture.legacy_audio".to_owned(),
                    observed_state: ComponentInstanceState::Active,
                    desired_state: ComponentInstanceState::Active,
                    lifecycle: Some(InstanceLifecycle::Active),
                    instance_revision: 1,
                    runtime_revision: Some(2),
                    status_projection_available: true,
                    status_revision: Some(2),
                    playback_state: Some("error".to_owned()),
                    error_code: Some("media.source_unavailable".to_owned()),
                    queue_count: Some(1),
                    danmaku: None,
                    workbench_delivery: None,
                    pending_command_count: 1,
                    delivered_command_count: 0,
                },
                ComponentInstanceProjection {
                    instance_id: "instance-02".to_owned(),
                    component_id: "fixture.legacy_video".to_owned(),
                    observed_state: ComponentInstanceState::Active,
                    desired_state: ComponentInstanceState::Active,
                    lifecycle: Some(InstanceLifecycle::Active),
                    instance_revision: 3,
                    runtime_revision: Some(4),
                    status_projection_available: true,
                    status_revision: Some(4),
                    playback_state: None,
                    error_code: None,
                    queue_count: None,
                    danmaku: Some(VideoDanmakuProjection {
                        enabled: Some(true),
                        fetch_state: Some("ready".to_owned()),
                        cue_count: Some(42),
                        error_code: None,
                        density_percent: Some(60),
                        direction: Some("right_to_left".to_owned()),
                        region_percent: Some(50),
                        opacity_percent: Some(80),
                    }),
                    workbench_delivery: None,
                    pending_command_count: 0,
                    delivered_command_count: 1,
                },
            ],
        })
        .expect("component projection");
        let encoded = serde_json::to_string(&value).expect("encoded projection");
        for forbidden in [
            "\"payload\"",
            "\"command\"",
            "\"path\"",
            "\"token\"",
            "\"prompt\"",
            "\"person_id\"",
            "\"workspace_id\"",
            "\"cid\"",
            "\"cues\"",
            "\"cookie\"",
            "\"stream_url\"",
        ] {
            assert!(!encoded.contains(forbidden), "leaked field: {forbidden}");
        }
        assert_eq!(value["instances"][0]["playback_state"], "error");
        assert_eq!(
            value["instances"][0]["error_code"],
            "media.source_unavailable"
        );
        assert_eq!(value["instances"][0]["queue_count"], 1);
        assert_eq!(value["instances"][1]["danmaku"]["enabled"], true);
        assert_eq!(value["instances"][1]["danmaku"]["cue_count"], 42);
        assert_eq!(
            value["instances"][1]["danmaku"]["direction"],
            "right_to_left"
        );
    }

    #[test]
    fn agent_resource_use_projection_is_partial_and_excludes_source_authority() {
        let catalog = handle_control();
        let capability = catalog["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .find(|entry| entry["id"] == "resource.use")
            .expect("resource use capability");
        assert_eq!(capability["status"], "partial");
        assert_eq!(capability["component_projection"], "ui_required");

        let snapshot = ResourceUseSnapshot {
            contract_version: 2,
            use_id: "resource-use-01".to_owned(),
            target: yichen_contracts::ResourceUseTarget::Local {
                resource_id: 7,
                item_id: Some("private-item-reference".to_owned()),
            },
            pipeline_id: "resource.local.image/v1".to_owned(),
            route: yichen_contracts::ResourceUseRoute::Component,
            capabilities: vec!["open".to_owned(), "play".to_owned()],
            phase: yichen_contracts::ResourceUsePhase::Prepared,
            component_id: Some("yichen.reader".to_owned()),
            tool_id: Some("yichen.reader.content.control".to_owned()),
            instance_id: Some("instance-01".to_owned()),
            created_instance: true,
            browser_instance_id: None,
            component_command_id: Some("command-private".to_owned()),
            module_id: None,
            module_open_ticket: None,
            module_open_result: None,
            error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 2,
        };
        let value = safe_resource_use_snapshot(&snapshot);
        assert_eq!(value["component_projection"], "ui_required");
        let encoded = serde_json::to_string(&value).expect("safe resource use projection");
        for forbidden in [
            "\"target\"",
            "private-item-reference",
            "component_command_id",
            "command-private",
            "browser_instance_id",
            "reference_id",
            "provider_url",
            "\"path\"",
            "\"token\"",
        ] {
            assert!(!encoded.contains(forbidden), "leaked field: {forbidden}");
        }

        let list_value = safe_resource_use_list_entry(&snapshot);
        assert_eq!(list_value["phase"], "prepared");
        assert_eq!(list_value["error_code"], Value::Null);
        let list_encoded =
            serde_json::to_string(&list_value).expect("safe resource use list projection");
        for forbidden in [
            "use_id",
            "resource-use-01",
            "target",
            "private-item-reference",
            "provider_ref",
            "component_command_id",
            "command-private",
            "browser_instance_id",
            "reference_id",
            "provider_url",
            "\"url\"",
            "\"path\"",
            "\"token\"",
            "\"body\"",
        ] {
            assert!(
                !list_encoded.contains(forbidden),
                "list leaked field: {forbidden}"
            );
        }
    }

    fn diagnostic_record(sequence: u64, failed: bool) -> Value {
        if failed {
            json!({
                "contract_version": 1,
                "sequence": sequence,
                "recorded_at_unix_ms": 1000 + sequence,
                "code": "component.discovery_failed",
                "severity": "error",
                "subsystem": "component_runtime",
                "operation": "discovery",
                "phase": "startup",
                "result": "failed",
                "retryable": true,
                "correlation_id": format!("{sequence:032x}"),
                "trace_id": null,
                "component_id": null,
                "instance_id": null,
                "cause_code": null
            })
        } else {
            json!({
                "contract_version": 1,
                "sequence": sequence,
                "recorded_at_unix_ms": 1000 + sequence,
                "code": "component.discovery_completed",
                "severity": "info",
                "subsystem": "component_runtime",
                "operation": "discovery",
                "phase": "startup",
                "result": "succeeded",
                "retryable": false,
                "correlation_id": format!("{sequence:032x}"),
                "trace_id": null,
                "component_id": null,
                "instance_id": null,
                "cause_code": null
            })
        }
    }

    #[test]
    fn diagnostics_are_bounded_typed_filtered_and_cursor_paged() {
        let (root, layout) = test_layout("diagnostics");
        let file = diagnostics_file(&layout);
        std::fs::create_dir_all(file.parent().expect("diagnostics parent")).expect("parent");
        let lines = [
            serde_json::to_string(&diagnostic_record(1, true)).expect("record one"),
            "not-json".to_owned(),
            serde_json::to_string(&diagnostic_record(2, false)).expect("record two"),
            serde_json::to_string(&diagnostic_record(3, true)).expect("record three"),
        ];
        std::fs::write(&file, format!("{}\n", lines.join("\n"))).expect("diagnostics");

        let first = handle_diagnostics(
            &layout,
            &DiagnosticsQuery {
                limit: Some(2),
                ..DiagnosticsQuery::default()
            },
        )
        .expect("first page");
        assert_eq!(first["entries"].as_array().expect("entries").len(), 2);
        assert_eq!(first["entries"][0]["sequence"], 2);
        assert_eq!(first["entries"][1]["sequence"], 3);
        assert_eq!(first["malformed_record_count"], 1);

        let cursor = first["next_cursor"].as_u64().expect("next cursor");
        let second = handle_diagnostics(
            &layout,
            &DiagnosticsQuery {
                limit: Some(2),
                cursor: Some(cursor),
                ..DiagnosticsQuery::default()
            },
        )
        .expect("second page");
        assert_eq!(second["entries"].as_array().expect("entries").len(), 1);
        assert_eq!(second["entries"][0]["sequence"], 1);

        let filtered = handle_diagnostics(
            &layout,
            &DiagnosticsQuery {
                limit: Some(10),
                code: Some("component.discovery_failed".to_owned()),
                severity: Some("error".to_owned()),
                ..DiagnosticsQuery::default()
            },
        )
        .expect("filtered page");
        let filtered_entries = filtered["entries"].as_array().expect("filtered entries");
        assert_eq!(filtered_entries.len(), 2);
        assert!(
            filtered_entries
                .iter()
                .all(|entry| entry["code"] == "component.discovery_failed")
        );
        assert!(
            first["scanned_bytes"].as_u64().expect("scanned bytes") <= MAX_DIAGNOSTICS_READ_BYTES
        );

        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn workbench_diagnostic_redaction_removes_protected_payloads_recursively() {
        let input = json!({
            "active": true,
            "person_id": "person-private",
            "process_diagnostic": {
                "error_code": "llm.workbench.sidecar_failed",
                "frame_owner": "core.yichen_llm_workbench.v2.production_config",
                "frame_function": "validate_workbench_v2_production_settings",
                "frame_line": 726,
                "stderr_tail": "traceback with a private path",
                "nested": {"token": "secret", "stage": "runtime"}
            },
            "crash_history": [{"message": "private", "exit_code": 1}]
        });
        let redacted = redact_protected_json(&input);
        assert!(redacted.get("person_id").is_none());
        assert!(
            redacted
                .pointer("/process_diagnostic/stderr_tail")
                .is_none()
        );
        assert!(
            redacted
                .pointer("/process_diagnostic/nested/token")
                .is_none()
        );
        assert!(redacted.pointer("/crash_history/0/message").is_none());
        for key in ["frame_owner", "frame_function", "frame_line"] {
            assert_eq!(
                redacted["process_diagnostic"][key],
                input["process_diagnostic"][key]
            );
        }
        assert_eq!(
            redacted.pointer("/process_diagnostic/error_code"),
            Some(&json!("llm.workbench.sidecar_failed"))
        );
    }

    #[test]
    fn workbench_timing_projection_keeps_only_bounded_safe_measurements() {
        let input = json!({
            "state": "complete",
            "captured_at_unix_ms": 1000,
            "completed_at_unix_ms": 1500,
            "spans": [{
                "sequence": 1, "stage": "worker.activate", "started_offset_ms": 0,
                "duration_ms": 500, "outcome": "completed", "prompt": "private",
            }],
            "counters": [{
                "operation": "store.fsync", "count": 2, "total_ms": 100, "max_ms": 80,
                "path": "C:\\private\\data",
            }],
            "probe_metrics": [], "probe_global_truncated": false,
            "probe_subject_truncated": false, "release_probes": [],
            "truncated": false,
            "task_state": {"goal_summary": "private"},
        });
        let safe = redacted_workbench_timing(&input).expect("safe timing projection");
        assert_eq!(safe["spans"][0]["stage"], "worker.activate");
        assert_eq!(safe["counters"][0]["count"], 2);
        assert!(safe.get("task_state").is_none());
        assert!(safe["spans"][0].get("prompt").is_none());
        assert!(safe["counters"][0].get("path").is_none());
        assert_eq!(
            redacted_workbench_timing(&Value::Null).expect("expected a value in test workbench timing projection keeps only bounded safe measurements"),
            Value::Null
        );
        for pointer in ["/spans/0/stage", "/counters/0/operation"] {
            let mut invalid = input.clone();
            *invalid.pointer_mut(pointer).expect("expected a value in test workbench timing projection keeps only bounded safe measurements") = json!("C:\\private\\data");
            assert!(redacted_workbench_timing(&invalid).is_err());
        }
        let mut invalid = input.clone();
        invalid["spans"] = json!(vec![input["spans"][0].clone(); 65]);
        assert!(redacted_workbench_timing(&invalid).is_err());
        let mut invalid = input.clone();
        invalid["spans"][0]["duration_ms"] = json!(1_800_001);
        assert!(redacted_workbench_timing(&invalid).is_err());
        let mut invalid = input.clone();
        invalid["counters"][0]["max_ms"] = json!(101);
        assert!(redacted_workbench_timing(&invalid).is_err());
        let mut invalid = input;
        invalid["state"] = json!("capturing");
        assert!(redacted_workbench_timing(&invalid).is_err());
    }

    #[test]
    fn workbench_timing_projection_preserves_r23_split_probes_without_raw_identities() {
        let subject = "a".repeat(64);
        let input = json!({
            "state": "complete", "captured_at_unix_ms": 1000, "completed_at_unix_ms": 1500,
            "spans": [], "counters": [], "profile": null, "truncated": false,
            "probe_metrics": [
                {
                    "operation": "composition.provider-bundle", "origin": "business",
                    "subject_sha256": null, "count": 2, "total_ms": 12, "max_ms": 8,
                    "total_units": 0, "max_units": 0, "step_id": "private"
                },
                {
                    "operation": "provider.bundle.model-read", "origin": "diagnostic",
                    "subject_sha256": subject, "count": 1, "total_ms": 5, "max_ms": 5,
                    "total_units": 9, "max_units": 9, "attempt_id": "private"
                }
            ],
            "probe_global_truncated": false, "probe_subject_truncated": false,
            "release_probes": [
                {"sequence": 1, "resource": "provider-session", "phase": "before-terminal", "outcome": "started", "offset_ms": 10},
                {"sequence": 2, "resource": "provider-session", "phase": "before-terminal", "outcome": "released", "offset_ms": 20},
                {"sequence": 3, "resource": "managed-inputs", "phase": "after-terminal-report-ack", "outcome": "started", "offset_ms": 30},
                {"sequence": 4, "resource": "managed-inputs", "phase": "after-terminal-report-ack", "outcome": "released", "offset_ms": 40}
            ]
        });
        let safe = redacted_workbench_timing(&input).expect("safe R23 timing projection");
        assert_eq!(safe["probe_metrics"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            safe["probe_metrics"][1]["subject_sha256"],
            input["probe_metrics"][1]["subject_sha256"]
        );
        assert_eq!(safe["release_probes"][3]["outcome"], "released");
        assert!(!safe.to_string().contains("private"));

        for (pointer, replacement) in [
            ("/probe_metrics/1/subject_sha256", json!("step-private")),
            ("/probe_metrics/1/operation", json!("store.private")),
            ("/probe_metrics/1/total_units", json!(8)),
            ("/release_probes/3/outcome", json!("returned")),
        ] {
            let mut invalid = input.clone();
            *invalid.pointer_mut(pointer).expect("expected a value in test workbench timing projection preserves r23 split probes without raw identities") = replacement;
            assert!(redacted_workbench_timing(&invalid).is_err(), "{pointer}");
        }
        let mut missing = input.clone();
        missing.as_object_mut().expect("expected a value in test workbench timing projection preserves r23 split probes without raw identities").remove("probe_metrics");
        assert!(redacted_workbench_timing(&missing).is_err());
        let mut truncation_inconsistent = input;
        truncation_inconsistent["probe_global_truncated"] = json!(true);
        assert!(redacted_workbench_timing(&truncation_inconsistent).is_err());
    }

    #[test]
    fn workbench_timing_projection_preserves_long_task_timeline() {
        let mut timeline = crate::workbench_timeline::TaskTimeline::new(
            std::time::Duration::from_millis(1_800_000),
        );
        timeline.record("delivery.pull", "begin", None, true);
        let timeline = serde_json::to_value(timeline.projection()).expect(
            "expected a value in test workbench timing projection preserves long task timeline",
        );
        let input = json!({
            "state": "capturing", "captured_at_unix_ms": 1000,
            "completed_at_unix_ms": null, "spans": [{
                "sequence": 1, "stage": "worker.activate", "started_offset_ms": 0,
                "duration_ms": 840000, "outcome": "completed"
            }], "counters": [], "probe_metrics": [], "probe_global_truncated": false,
            "probe_subject_truncated": false, "release_probes": [], "truncated": false, "timeline": timeline
        });
        let projection = redacted_workbench_timing(&input).expect(
            "expected a value in test workbench timing projection preserves long task timeline",
        );
        assert_eq!(projection["timeline"], input["timeline"]);
        assert_eq!(projection["spans"][0]["duration_ms"], 840000);
    }

    #[test]
    fn workbench_worker_failures_projection_preserves_coordinates_not_values() {
        let input = json!([{
            "stage": "driver.worker.primary", "occurred_at_unix_ms": 1234,
            "exception_type": "ValidationError", "validation_model": "StandardTaskSubmitRequest",
            "frame_owner": "core.yichen_llm_workbench.v2.task_driver", "frame_function": "_drive", "frame_line": 100,
            "issues": [{"location": ["context", "private-key", 2], "type": "value_error", "input": "private"}],
            "fence_rejection": {"head_mismatch": true, "expected_sequence": 4, "raw": "private"},
            "errno": null, "winerror": 5, "message": "private", "path": "C:\\private",
        }]);
        let safe = redacted_workbench_worker_failures(&input).expect("expected a value in test workbench worker failures projection preserves coordinates not values");
        assert_eq!(
            safe[0]["issues"][0]["location"],
            json!(["context", "field", 2])
        );
        assert_eq!(safe[0]["fence_rejection"]["head_mismatch"], true);
        assert!(!safe.to_string().contains("private"));
        assert_eq!(
            redacted_workbench_worker_failures(&Value::Null).expect("expected a value in test workbench worker failures projection preserves coordinates not values"),
            Value::Null
        );
        assert_eq!(
            redacted_workbench_worker_failures(&json!([])).expect("expected a value in test workbench worker failures projection preserves coordinates not values"),
            json!([])
        );
        for (pointer, replacement) in [
            ("/0/stage", json!("driver.other")),
            ("/0/exception_type", json!("PrivateException")),
            ("/0/frame_owner", json!("thirdparty.code")),
            ("/0/frame_owner", json!("unknown")),
            ("/0/frame_line", json!(0)),
            ("/0/validation_model", json!("C:\\private")),
            ("/0/issues/0/location", json!([4097])),
            ("/0/fence_rejection/head_mismatch", json!("true")),
            ("/0/fence_rejection/expected_sequence", json!(-1)),
            ("/0/winerror", json!(2147483648_u64)),
        ] {
            let mut invalid = input.clone();
            *invalid.pointer_mut(pointer).expect("expected a value in test workbench worker failures projection preserves coordinates not values") = replacement;
            assert!(
                redacted_workbench_worker_failures(&invalid).is_err(),
                "{pointer}"
            );
        }
        assert!(redacted_workbench_worker_failures(&json!([input[0], input[0]])).is_err());
        let mut unknown = input;
        unknown[0]["frame_owner"] = json!("unknown");
        unknown[0]["frame_function"] = json!("unknown");
        unknown[0]["frame_line"] = json!(0);
        assert!(redacted_workbench_worker_failures(&unknown).is_ok());
    }

    #[test]
    fn workbench_timing_projection_preserves_worker_cpu_and_unattributed_wall() {
        let input = json!({
            "state": "complete", "captured_at_unix_ms": 1000, "completed_at_unix_ms": 1500,
            "spans": [], "counters": [], "probe_metrics": [], "probe_global_truncated": false,
            "probe_subject_truncated": false, "release_probes": [], "profile": null, "truncated": false,
            "worker_wall_ms": 500, "worker_thread_cpu_ms": 90,
            "provider_submit_and_wait_wall_ms": 120, "unattributed_worker_wall_ms": 380,
        });
        let projection = redacted_workbench_timing(&input).expect("expected a value in test workbench timing projection preserves worker cpu and unattributed wall");
        for key in [
            "worker_wall_ms",
            "worker_thread_cpu_ms",
            "provider_submit_and_wait_wall_ms",
            "unattributed_worker_wall_ms",
        ] {
            assert_eq!(projection[key], input[key], "{key}");
        }
        for (key, invalid_value) in [
            ("worker_wall_ms", json!(-1)),
            ("worker_thread_cpu_ms", json!(1_800_001)),
            ("provider_submit_and_wait_wall_ms", json!("120")),
            ("unattributed_worker_wall_ms", json!(381)),
        ] {
            let mut invalid = input.clone();
            invalid[key] = invalid_value;
            assert!(redacted_workbench_timing(&invalid).is_err(), "{key}");
        }
        let mut unavailable_cpu = input;
        unavailable_cpu["worker_thread_cpu_ms"] = Value::Null;
        assert!(
            redacted_workbench_timing(&unavailable_cpu).expect("expected a value in test workbench timing projection preserves worker cpu and unattributed wall")["worker_thread_cpu_ms"].is_null()
        );
        unavailable_cpu["worker_wall_ms"] = Value::Null;
        assert!(redacted_workbench_timing(&unavailable_cpu).is_err());
    }

    #[test]
    fn workbench_stack_profile_preserves_tick_coverage_separate_from_observation_loss() {
        let input = json!({
            "mode": "first-party-stacks", "sample_interval_ms": 100, "sample_count": 4,
            "grouping": "role-state-function-stack", "represented_sample_count": 2,
            "first_sample_offset_ms": 100, "last_sample_offset_ms": 400,
            "dropped_sample_count": 3, "evicted_observation_count": 2, "profile_truncated": true,
            "lock_links": [],
            "groups": [{
                "role": "worker", "state": "observed", "sample_count": 2,
                "first_offset_ms": 300, "last_offset_ms": 400, "estimated_wall_ms": 200,
                "frames": [{"module": "core.yichen_llm_workbench.v2.task_driver",
                    "function": "drive", "line": 100}],
            }, {
                "role": "writer-lock-holder", "state": "observed", "sample_count": 1,
                "first_offset_ms": 300, "last_offset_ms": 300, "estimated_wall_ms": 100,
                "frames": [{"module": "core.yichen_llm_workbench.v2.store.store",
                    "function": "write", "line": 50}],
            }],
        });
        let projection = redacted_workbench_stack_profile(&input).expect("expected a value in test workbench stack profile preserves tick coverage separate from observation loss");
        for key in [
            "grouping",
            "represented_sample_count",
            "first_sample_offset_ms",
            "last_sample_offset_ms",
            "evicted_observation_count",
        ] {
            assert_eq!(projection[key], input[key], "{key}");
        }
        for (key, invalid_value) in [
            ("grouping", json!("raw-lines")),
            ("represented_sample_count", json!(3)),
            ("first_sample_offset_ms", json!(401)),
            ("last_sample_offset_ms", Value::Null),
            ("evicted_observation_count", json!(4)),
        ] {
            let mut invalid = input.clone();
            invalid[key] = invalid_value;
            assert!(redacted_workbench_stack_profile(&invalid).is_err(), "{key}");
        }
    }

    #[test]
    fn workbench_empty_stack_profile_has_no_invented_sample_interval() {
        let input = json!({
            "mode": "first-party-stacks", "sample_interval_ms": 100, "sample_count": 0,
            "grouping": "role-state-function-stack", "represented_sample_count": 0,
            "first_sample_offset_ms": null, "last_sample_offset_ms": null,
            "dropped_sample_count": 0, "evicted_observation_count": 0,
            "profile_truncated": false, "lock_links": [], "groups": [],
        });
        let projection = redacted_workbench_stack_profile(&input).expect("expected a value in test workbench empty stack profile has no invented sample interval");
        assert!(projection["first_sample_offset_ms"].is_null());
        assert!(projection["last_sample_offset_ms"].is_null());
        let mut invalid = input;
        invalid["first_sample_offset_ms"] = json!(0);
        assert!(redacted_workbench_stack_profile(&invalid).is_err());
    }

    #[test]
    fn workbench_stack_lock_links_keep_only_bounded_probe_operations() {
        let input = json!({
            "mode": "first-party-stacks", "sample_interval_ms": 100, "sample_count": 7,
            "grouping": "role-state-function-stack", "represented_sample_count": 7,
            "first_sample_offset_ms": 100, "last_sample_offset_ms": 700,
            "dropped_sample_count": 0, "evicted_observation_count": 0,
            "profile_truncated": false,
            "groups": [{
                "role": "writer-lock-waiter", "state": "observed", "sample_count": 7,
                "first_offset_ms": 100, "last_offset_ms": 700, "estimated_wall_ms": 700,
                "frames": [{"module": "core.yichen_llm_workbench.v2.store.store", "function": "read_transactions", "line": 1}]
            }],
            "lock_links": [{
                "waiter_operation": "store.read-transactions",
                "holder_operation": "unattributed", "sample_count": 7,
                "thread_id": "private"
            }]
        });
        let safe = redacted_workbench_stack_profile(&input).expect("safe lock link");
        assert_eq!(safe["lock_links"][0]["sample_count"], 7);
        assert!(!safe.to_string().contains("private"));
        for (pointer, replacement) in [
            ("/lock_links/0/waiter_operation", json!("store.private")),
            ("/lock_links/0/holder_operation", json!("private")),
            ("/lock_links/0/sample_count", json!(0)),
        ] {
            let mut invalid = input.clone();
            *invalid.pointer_mut(pointer).expect("expected a value in test workbench stack lock links keep only bounded probe operations") = replacement;
            assert!(
                redacted_workbench_stack_profile(&invalid).is_err(),
                "{pointer}"
            );
        }
        let mut duplicate = input;
        duplicate["lock_links"] = json!(vec![
            duplicate["lock_links"][0].clone(),
            duplicate["lock_links"][0].clone(),
        ]);
        assert!(redacted_workbench_stack_profile(&duplicate).is_err());
    }

    #[test]
    fn workbench_stack_profile_is_bounded_first_party_and_content_free() {
        let input = json!({
            "mode": "first-party-stacks", "sample_interval_ms": 100, "sample_count": 3,
            "dropped_sample_count": 0, "profile_truncated": false, "thread_id": "private",
            "lock_links": [],
            "groups": [{
                "role": "writer-lock-holder", "state": "observed", "sample_count": 2,
                "first_offset_ms": 100, "last_offset_ms": 200, "estimated_wall_ms": 200,
                "frames": [{"module": "core.yichen_llm_workbench.v2.store.store",
                    "function": "read_transactions", "line": 100, "locals": "private", "filename": "C:\\private"}],
            }],
        });
        let safe = redacted_workbench_stack_profile(&input).expect("expected a value in test workbench stack profile is bounded first party and content free");
        assert!(!safe.to_string().contains("private"));
        assert!(safe.get("thread_id").is_none());
        assert_eq!(
            safe["groups"][0]["frames"][0]["function"],
            "read_transactions"
        );
        let mut legacy = input.clone();
        for key in [
            "grouping",
            "represented_sample_count",
            "first_sample_offset_ms",
            "last_sample_offset_ms",
            "evicted_observation_count",
        ] {
            legacy[key] = Value::Null;
        }
        assert_eq!(redacted_workbench_stack_profile(&legacy).expect("expected a value in test workbench stack profile is bounded first party and content free"), safe);
        for (pointer, replacement) in [
            ("/mode", json!("all-threads")),
            ("/sample_interval_ms", json!(1)),
            ("/sample_count", json!(9217)),
            ("/dropped_sample_count", json!(27649)),
            ("/groups/0/role", json!("private")),
            ("/groups/0/state", json!("unknown")),
            (
                "/groups/0/frames/0/module",
                json!("core.yichen_llm_workbench.v2evil"),
            ),
            ("/groups/0/frames/0/function", json!("C:\\private")),
            ("/groups/0/frames/0/line", json!(0)),
            ("/groups/0/sample_count", json!(4)),
            ("/groups/0/last_offset_ms", json!(99)),
            ("/groups/0/estimated_wall_ms", json!(900001)),
        ] {
            let mut invalid = input.clone();
            *invalid.pointer_mut(pointer).expect("expected a value in test workbench stack profile is bounded first party and content free") = replacement;
            assert!(
                redacted_workbench_stack_profile(&invalid).is_err(),
                "{pointer}"
            );
        }
        let mut invalid = input.clone();
        invalid["groups"] = json!(vec![input["groups"][0].clone(); 65]);
        assert!(redacted_workbench_stack_profile(&invalid).is_err());
        let mut unknown = input;
        unknown["groups"][0]["frames"] = json!([]);
        unknown["groups"][0]["role"] = json!("holder-unobserved");
        unknown["groups"][0]["state"] = json!("unobserved");
        assert!(redacted_workbench_stack_profile(&unknown).is_ok());
    }

    #[test]
    fn workbench_late_stack_edges_preserve_order_and_remove_raw_fields() {
        let observation = json!({"role":"worker", "state":"observed", "frames":[{
            "module":"core.yichen_llm_workbench.v2.task_driver", "function":"drive",
            "line":42, "locals":"private", "filename":"C:\\private"
        }]});
        let samples = json!([
            {"offset_ms":899_900, "observations":[observation.clone()], "raw":"private"},
            {"offset_ms":900_000, "observations":[observation.clone()]}
        ]);
        let safe = redacted_stack_edge_samples(&samples, 16).expect("expected a value in test workbench late stack edges preserve order and remove raw fields");
        assert_eq!(safe[1]["offset_ms"], 900_000);
        assert!(!safe.to_string().contains("private"));
        assert!(redacted_stack_edge_samples(&samples, 1).is_err());
        for invalid in [
            json!([{"offset_ms":900_001,"observations":[observation.clone()]}]),
            json!([{"offset_ms":1,"observations":[observation.clone(),observation.clone(),observation.clone()]}]),
            json!([samples[1].clone(), samples[0].clone()]),
        ] {
            assert!(redacted_stack_edge_samples(&invalid, 16).is_err());
        }
    }

    #[test]
    fn workbench_progress_projection_has_only_bounded_structural_facts() {
        let mut input = json!({"cycle_phase":"controller_cycle", "latest_controller_yield":"continue",
            "blocked_head_sha256_prefix":"0123456789abcdef", "goal":"private",
            "open_prepared_step_count":1, "closed_step_count":2,
            "provider_intent_count":2, "provider_completed_count":2,
            "provider_outcome_unknown_count":0, "child_result_count":1,
            "child_review_pending_count":1, "child_reviewed_count":0,
            "child_reconciled_count":0, "plan_ready_count":1,
            "plan_active_count":1, "plan_eligible_count":1});
        let safe = redacted_workbench_progress(&input).expect("expected a value in test workbench progress projection has only bounded structural facts");
        assert!(!safe.to_string().contains("private"));
        assert_eq!(safe["child_review_pending_count"], 1);
        assert!(safe["latest_decoded_proposal_kind"].is_null());
        assert!(safe["latest_decoded_proposal_state"].is_null());
        for kind in ["progress", "consultation", "terminal"] {
            for state in ["pending", "applied"] {
                input["latest_decoded_proposal_kind"] = json!(kind);
                input["latest_decoded_proposal_state"] = json!(state);
                let safe = redacted_workbench_progress(&input).expect("expected a value in test workbench progress projection has only bounded structural facts");
                assert_eq!(safe["latest_decoded_proposal_kind"], kind);
                assert_eq!(safe["latest_decoded_proposal_state"], state);
            }
        }
        input["latest_decoded_proposal_kind"] = Value::Null;
        input["latest_decoded_proposal_state"] = json!("none");
        assert_eq!(
            redacted_workbench_progress(&input).expect("expected a value in test workbench progress projection has only bounded structural facts")["latest_decoded_proposal_state"],
            "none"
        );
        for key in [
            "latest_decoded_proposal_kind",
            "latest_decoded_proposal_state",
        ] {
            let mut invalid = input.clone();
            invalid[key] = json!("private-model-text");
            assert!(redacted_workbench_progress(&invalid).is_err());
        }
        input["plan_eligible_count"] = json!(-1);
        assert!(redacted_workbench_progress(&input).is_err());
        assert!(redacted_workbench_progress(&Value::Null).expect("expected a value in test workbench progress projection has only bounded structural facts").is_null());
    }

    #[test]
    fn workbench_transcript_diagnostics_redacts_values_and_checks_state() {
        let task_ref = format!("task:{}", "c".repeat(64));
        let mut input = json!({
            "schema_version": "2.0", "operation": "llm.control.observation.task.transcript.result",
            "execution_ref": task_ref, "disposition": "final", "history_state": "unavailable",
            "events": [], "head_event_id": null, "next_cursor": null, "reset_required": false,
            "error": {"code": "control_transcript_unavailable", "message": "private", "retryable": false},
            "read_failure": {
                "stage": "transcript.read", "exception_type": "ValidationError",
                "validation_model": "StandardTranscriptFact",
                "frame_owner": "core.yichen_llm_workbench.v2.transcript",
                "frame_function": "_fact", "frame_line": 123,
                "issues": [{"location": ["value"], "type": "value_error", "input": "private"}],
                "message": "private", "path": "C:\\private",
            },
        });
        let safe = redacted_workbench_transcript_diagnostics(&input, &task_ref).expect("expected a value in test workbench transcript diagnostics redacts values and checks state");
        assert_eq!(
            safe["read_failure"]["issues"][0]["location"],
            json!(["value"])
        );
        assert!(!safe.to_string().contains("private"));
        assert!(safe.get("events").is_none());
        assert!(redacted_workbench_transcript_diagnostics(&input, "foreign").is_err());
        for (pointer, replacement) in [
            ("/read_failure/frame_owner", json!("pydantic.main")),
            ("/read_failure/exception_type", json!("private")),
            ("/read_failure/validation_model", json!("private")),
            ("/read_failure/stage", json!("arbitrary")),
            ("/history_state", json!("live")),
            ("/disposition", json!("not_found")),
            ("/error/code", json!("control_task_not_found")),
        ] {
            let mut invalid = input.clone();
            *invalid.pointer_mut(pointer).expect("expected a value in test workbench transcript diagnostics redacts values and checks state") = replacement;
            assert!(redacted_workbench_transcript_diagnostics(&invalid, &task_ref).is_err());
        }
        input["read_failure"] = Value::Null;
        assert!(redacted_workbench_transcript_diagnostics(&input, &task_ref).is_ok());
        input["history_state"] = json!("live");
        input["error"] = Value::Null;
        input["events"] = json!([{"summary": "private"}]);
        let safe = redacted_workbench_transcript_diagnostics(&input, &task_ref).expect("expected a value in test workbench transcript diagnostics redacts values and checks state");
        assert_eq!(safe["page_event_count"], 1);
        assert!(!safe.to_string().contains("private"));
    }

    #[test]
    fn workbench_request_failures_projection_is_bounded_and_has_no_values() {
        let entry = json!({
            "occurred_at_unix_ms": 1000,
            "operation": "llm.task.submit",
            "trace_ref": "a0123456789abcdef012",
            "error_code": "llm.workbench.request_invalid",
            "exception_type": "ValidationError",
            "validation_model": "StandardTaskSubmitRequest",
            "frame_owner": "core.yichen_llm_workbench.v2.standard_port_contracts",
            "frame_function": "_require_trimmed_text",
            "frame_line": 80,
            "issues": [{"location": ["goal"], "type": "value_error", "input": "private"}],
            "message": "private input",
            "path": "C:\\private\\secret",
        });
        let mut input = json!({
            "schema_version": "2.0",
            "operation": "llm.observation.request.failures.result",
            "failures": [entry], "truncated": false,
            "raw_trace": "private",
        });
        let safe = redacted_workbench_request_failures(&input, 8).expect("expected a value in test workbench request failures projection is bounded and has no values");
        assert_eq!(
            safe["failures"][0]["issues"][0]["location"],
            json!(["goal"])
        );
        assert!(!safe.to_string().contains("private"));
        input["failures"][0]["issues"][0]["location"] = json!(["context", "private-key", -1, 0]);
        let safe = redacted_workbench_request_failures(&input, 1).expect("expected a value in test workbench request failures projection is bounded and has no values");
        assert_eq!(
            safe["failures"][0]["issues"][0]["location"],
            json!(["context", "field", "field", 0])
        );
        for (pointer, replacement) in [
            ("/failures/0/trace_ref", json!("not-a-trace")),
            ("/failures/0/frame_owner", json!("C:\\private")),
            ("/failures/0/exception_type", json!("private")),
            ("/failures/0/validation_model", json!("private")),
            ("/failures/0/issues/0/type", json!("private value")),
            ("/failures/0/frame_line", json!(-1)),
        ] {
            let mut invalid = input.clone();
            *invalid.pointer_mut(pointer).expect("expected a value in test workbench request failures projection is bounded and has no values") = replacement;
            assert!(redacted_workbench_request_failures(&invalid, 8).is_err());
        }
        let mut invalid = input.clone();
        invalid["failures"] = json!(vec![input["failures"][0].clone(); 9]);
        assert!(redacted_workbench_request_failures(&invalid, 8).is_err());
        assert!(redacted_workbench_request_failures(&input, 0).is_err());
        input["failures"][0]["issues"] = json!(vec![input["failures"][0]["issues"][0].clone(); 9]);
        assert!(redacted_workbench_request_failures(&input, 8).is_err());
    }

    #[test]
    fn workbench_request_failures_management_projection_keeps_safe_reasons() {
        let entry = json!({
            "occurred_at_unix_ms": 1000,
            "operation": "llm.management.providers.apply",
            "trace_ref": "a0123456789abcdef012",
            "error_code": "llm.workbench.providers.models_required",
            "exception_type": "ConfigError",
            "validation_model": "ProviderCatalogApplyRequest",
            "frame_owner": "core.yichen_llm_workbench.v2.provider_management",
            "frame_function": "validate_as_secret_free_channel",
            "frame_line": 145,
            "issues": [{"location": ["mutation", "channel", "models"],
                "type": "provider_models_required", "input": "private"}],
            "message": "private", "request": {"credential_value": "private"},
        });
        let mut input = json!({
            "schema_version": "2.0",
            "operation": "llm.observation.request.failures.result",
            "failures": [entry], "truncated": false,
        });
        let safe = redacted_workbench_request_failures(&input, 8)
            .expect("management failure should remain observable");
        assert_eq!(
            safe["failures"][0]["error_code"],
            "llm.workbench.providers.models_required"
        );
        assert_eq!(
            safe["failures"][0]["issues"][0]["location"],
            json!(["mutation", "channel", "models"])
        );
        assert!(!safe.to_string().contains("private"));

        input["failures"][0]["issues"][0]["location"] =
            json!(["mutation", "channel", "options", "private-key", 0]);
        let safe = redacted_workbench_request_failures(&input, 8)
            .expect("arbitrary dictionary keys should be redacted");
        assert_eq!(
            safe["failures"][0]["issues"][0]["location"],
            json!(["mutation", "channel", "options", "field", 0])
        );

        for (pointer, replacement) in [
            ("/failures/0/operation", json!("llm.task.other")),
            (
                "/failures/0/error_code",
                json!("llm.workbench.providers.private_key"),
            ),
            (
                "/failures/0/error_code",
                json!("llm.workbench.web.request_invalid"),
            ),
            (
                "/failures/0/validation_model",
                json!("OcrSettingsUpdateRequest"),
            ),
            ("/failures/0/exception_type", json!("PrivateError")),
            ("/failures/0/issues/0/type", json!("private_value")),
            ("/failures/0/issues/0/location/4", json!(4096)),
        ] {
            let mut invalid = input.clone();
            *invalid
                .pointer_mut(pointer)
                .expect("fixture pointer should exist") = replacement;
            assert!(redacted_workbench_request_failures(&invalid, 8).is_err());
        }

        for (operation, code, model) in [
            (
                "llm.control.apply",
                "settings_model_unavailable",
                Value::Null,
            ),
            (
                "llm.management.web.apply",
                "llm.workbench.web.persisted_rebuild_failed",
                json!("DesktopWebManagementApplyRequest"),
            ),
            (
                "llm.ocr.settings.update",
                "llm.workbench.ocr.settings_conflict",
                json!("OcrSettingsUpdateRequest"),
            ),
        ] {
            let mut business = input.clone();
            business["failures"][0]["operation"] = json!(operation);
            business["failures"][0]["error_code"] = json!(code);
            business["failures"][0]["validation_model"] = model;
            business["failures"][0]["exception_type"] = json!("UnknownError");
            business["failures"][0]["issues"] = json!([]);
            let safe = redacted_workbench_request_failures(&business, 8)
                .expect("known business rejection should retain its code");
            assert_eq!(safe["failures"][0]["operation"], operation);
            assert_eq!(safe["failures"][0]["error_code"], code);
            assert!(!safe.to_string().contains("private"));
        }
    }

    #[test]
    fn workbench_request_failures_query_rejects_identity_selection() {
        assert!(parse_query::<WorkbenchRequestFailuresQuery>("limit=8").is_ok());
        for query in [
            "person_id=foreign",
            "limit=8&task_id=foreign",
            "limit=-1",
            "limit=true",
        ] {
            assert!(parse_query::<WorkbenchRequestFailuresQuery>(query).is_err());
        }
    }

    #[test]
    fn workbench_timing_capture_payload_selects_task_but_never_identity() {
        let payload = json!({"action": "arm-next-task", "window_ms": 120_000});
        assert!(serde_json::from_value::<WorkbenchTimingCaptureBody>(payload.clone()).is_ok());
        for mode in ["timing", "first-party-stacks"] {
            let mut profiled = payload.clone();
            profiled["profile_mode"] = json!(mode);
            assert!(serde_json::from_value::<WorkbenchTimingCaptureBody>(profiled).is_ok());
        }
        for mode in [json!("all-threads"), Value::Null, json!(true)] {
            let mut invalid = payload.clone();
            invalid["profile_mode"] = mode;
            assert!(serde_json::from_value::<WorkbenchTimingCaptureBody>(invalid).is_err());
        }
        for field in ["person_id", "task_id", "caller_scope", "data_root"] {
            let mut forged = payload.clone();
            forged[field] = json!("foreign");
            assert!(serde_json::from_value::<WorkbenchTimingCaptureBody>(forged).is_err());
        }
        let mut invalid = payload;
        invalid["window_ms"] = Value::Null;
        assert!(serde_json::from_value::<WorkbenchTimingCaptureBody>(invalid).is_err());
        let targeted: WorkbenchTimingCaptureBody = serde_json::from_value(json!({
            "action": "arm-task", "execution_ref": format!("task:{}", "a".repeat(64)),
            "window_ms": 1_800_000,
        }))
        .expect("expected a value in test workbench timing capture payload selects task but never identity");
        assert!(targeted.valid());
        for value in [
            json!({"action":"arm-task","window_ms":1}),
            json!({"action":"arm-next-task","execution_ref":format!("task:{}", "a".repeat(64)),"window_ms":1}),
            json!({"action":"arm-next-task","window_ms":1_800_001}),
            json!({"action":"arm-next-task","window_ms":900_001,"profile_mode":"first-party-stacks"}),
        ] {
            assert!(
                !serde_json::from_value::<WorkbenchTimingCaptureBody>(value)
                    .expect("expected a value in test workbench timing capture payload selects task but never identity")
                    .valid()
            );
        }
    }

    #[test]
    fn run_error_summary_keeps_safe_stage1_cause_and_protocol_correction_kinds() {
        let summary = safe_error_summary(Some(&json!({
            "code": "llm.tool_package_host_failed",
            "message": "private provider message",
            "cause_code": "resource.stage1_host.storage_rejected.invalidrecord.a.fact_write.i.tool_receipt_revision_mismatch.f.current_revision",
            "session_checkpoint_available": true,
            "usage": {
                "input_tokens": 23539,
                "output_tokens": 1645,
                "provider_calls": 5,
                "total_tokens": 25184,
                "private_metric": "must not escape"
            },
            "retry_admission_error": {
                "code": "llm.workbench.run_admission_failed",
                "message": "private validation detail"
            },
            "protocol_corrections": {
                "count": 4,
                "kinds": [
                    "non_protocol",
                    "tool_request_invalid",
                    "arguments_invalid",
                    "finalize_required"
                ],
                "details": [
                    {
                        "kind": "non_protocol",
                        "reason_code": "non_protocol_text",
                        "response_len": 20,
                        "raw": "must not escape"
                    },
                    {
                        "kind": "tool_request_invalid",
                        "reason_code": "native_call_id_invalid",
                        "tool_name": "resource_stage1_boundary_write",
                        "response_len": 100
                    },
                    {
                        "kind": "arguments_invalid",
                        "reason_code": "schema.required",
                        "tool_name": "resource_stage1_boundary_write",
                        "action_kind": "upsert_candidate_batch",
                        "schema_path": "$/oneOf/0/properties/action/required",
                        "validator": "required",
                        "response_len": 240
                    },
                    {
                        "kind": "finalize_required",
                        "reason_code": "finalize_required",
                        "response_len": 70
                    }
                ]
            }
        })))
        .expect("safe summary");

        assert_eq!(summary["code"], "llm.tool_package_host_failed");
        assert_eq!(
            summary["cause_code"],
            "resource.stage1_host.storage_rejected.invalidrecord.a.fact_write.i.tool_receipt_revision_mismatch.f.current_revision"
        );
        assert_eq!(summary["protocol_corrections"]["count"], 4);
        assert_eq!(summary["session_checkpoint_available"], true);
        assert_eq!(summary["usage"]["input_tokens"], 23539);
        assert_eq!(summary["usage"]["total_tokens"], 25184);
        assert!(summary["usage"].get("private_metric").is_none());
        assert_eq!(
            summary["retry_admission_error"]["code"],
            "llm.workbench.run_admission_failed"
        );
        assert!(summary["retry_admission_error"].get("message").is_none());
        assert_eq!(
            summary["protocol_corrections"]["details"][2]["schema_path"],
            "$/oneOf/0/properties/action/required"
        );
        assert!(
            summary["protocol_corrections"]["details"][0]
                .get("raw")
                .is_none()
        );
        assert!(summary.get("message").is_none());
    }

    #[test]
    fn activity_observability_recognizes_structure_parents_without_reclassifying_legacy_runs() {
        use ResourceIndexBatchEngineSelector::{Legacy, Stage1DirectV1, Stage3KnowledgeV1};
        let parent = "resource-index-run-76dff6602f6957f83ae9e60974d287e7";
        assert!(has_stage1_parent_diagnostic(Stage1DirectV1, parent));
        assert!(has_stage1_parent_diagnostic(Stage1DirectV1, "stage1_run_old"));
        assert!(!has_stage1_parent_diagnostic(Legacy, parent));
        assert!(!has_stage1_parent_diagnostic(Stage3KnowledgeV1, parent));
        assert!(!has_stage1_parent_diagnostic(Stage1DirectV1, "structure_task_child"));
    }

    #[test]
    fn activity_observability_projects_structure_phase_without_task_identifiers() {
        use yichen_contracts::{
            ResourceStage1RunBinding, ResourceStage1RunBindingStage, ResourceStage1RunBindingState,
        };
        use yichen_resource::{ResourceStructureTaskDiagnostic, ResourceStructureTaskPhase};

        let binding = ResourceStage1RunBinding {
            binding_id: "structure-binding-sensitive".to_owned(),
            session_id: "stage1-session-synthetic".to_owned(),
            target_id: "package-root".to_owned(),
            stage: ResourceStage1RunBindingStage::Boundary,
            semantic_revision: 1,
            public_run_id: "structure_task_sensitive".to_owned(),
            internal_job_id: format!("task:{}", "1".repeat(64)),
            input_sha256: "2".repeat(64),
            prompt_sha256: "3".repeat(64),
            private_token_sha256: "4".repeat(64),
            expires_at_unix_ms: 100,
            state: ResourceStage1RunBindingState::Submitted,
            agent_finalize_sha256: None,
            workbench_terminal_state: None,
            workbench_error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        };
        let mut diagnostic = Stage1DirectParentRuntimeDiagnostic {
            batch_runtime_session_id: Some("runtime-1".to_owned()),
            parent_run_status: ResourceManagerIndexRunStatus::Running,
            parent_attempt_count: 1,
            parent_worker_id: None,
            parent_lease_expires_at_unix_ms: None,
            parent_run_updated_at_unix_ms: 1,
            session: None,
            live_bindings: vec![binding.clone()],
            last_binding: Some(binding.clone()),
            structure_task: Some(ResourceStructureTaskDiagnostic {
                phase: ResourceStructureTaskPhase::DispatchStartedAcceptanceUnknown,
                ack_recorded: None,
                publication_recorded: Some(false),
            }),
        };
        let safe = safe_stage1_parent_runtime_diagnostic(&diagnostic, "runtime-1");
        assert_eq!(safe["structure_task"], json!({
            "phase":"dispatch_started_acceptance_unknown","ack_recorded":null,"publication_recorded":false
        }));
        assert_eq!(safe["last_binding"]["state"], "submitted");
        for hidden in [&binding.binding_id, &binding.public_run_id, &binding.internal_job_id,
            &binding.private_token_sha256, &binding.prompt_sha256] {
            assert!(!safe.to_string().contains(hidden.as_str()));
        }

        diagnostic.structure_task = None;
        diagnostic.last_binding.as_mut().unwrap().public_run_id = "stage1_run_legacy".to_owned();
        let legacy = safe_stage1_parent_runtime_diagnostic(&diagnostic, "runtime-1");
        assert!(legacy.get("structure_task").is_none());
        assert_eq!(legacy["last_binding"]["public_run_id"], "stage1_run_legacy");
    }

    #[test]
    fn activity_observability_selects_current_or_first_terminal_failure() {
        let progress =
            |run_id: &str, status: ResourceManagerIndexRunStatus, updated_at_unix_ms: u64| {
                ResourceManagerIndexRunProgress {
                    run_id: run_id.to_owned(),
                    batch_id: "batch-01".to_owned(),
                    entry_id: format!("entry-{run_id}"),
                    status,
                    current_stage_id: "stage1".to_owned(),
                    current_stage_label: "Stage 1".to_owned(),
                    total_steps: 1,
                    completed_steps: u32::from(index_status_is_terminal(status)),
                    progress_basis_points: if index_status_is_terminal(status) {
                        10_000
                    } else {
                        5_000
                    },
                    attempt_count: 1,
                    max_attempts: 3,
                    waiting_reason: None,
                    last_feedback_code: (status == ResourceManagerIndexRunStatus::Failed)
                        .then(|| "resource.stage1_failed".to_owned()),
                    next_retry_at_unix_ms: None,
                    exact_error_path: None,
                    revision: 1,
                    updated_at_unix_ms,
                }
            };
        let runs = vec![
            progress(
                "stage1_run_first_failed",
                ResourceManagerIndexRunStatus::Failed,
                10,
            ),
            progress(
                "stage1_run_current",
                ResourceManagerIndexRunStatus::Running,
                30,
            ),
            progress(
                "stage1_run_later_failed",
                ResourceManagerIndexRunStatus::Failed,
                20,
            ),
        ];

        let (selected, source) =
            select_observability_run(Some("stage1_run_current"), &runs).expect("current run");
        assert_eq!(selected.run_id, "stage1_run_current");
        assert_eq!(source, "current");

        let (selected, source) = select_observability_run(None, &runs).expect("terminal failure");
        assert_eq!(selected.run_id, "stage1_run_first_failed");
        assert_eq!(source, "first_failed");
        assert!(index_status_is_terminal(
            ResourceManagerIndexRunStatus::Failed
        ));
        assert!(!index_status_is_terminal(
            ResourceManagerIndexRunStatus::Running
        ));
    }

    #[test]
    fn native_control_catalog_exposes_no_legacy_stage3_execution_or_review_routes() {
        let catalog = handle_control();
        let endpoints = catalog["endpoints"].as_array().expect("endpoints");
        for path in [
            "/api/agent/v1/resource/stage3/settings",
            "/api/agent/v1/resource/stage3/classifications",
            "/api/agent/v1/resource/stage3/classification-bindings",
            "/api/agent/v1/resource/stage3/knowledge-batch/start",
            "/api/agent/v1/resource/stage3/targets?entry_id=...",
            "/api/agent/v1/resource/stage3/ocr-capabilities",
        ] {
            assert!(
                endpoints.iter().any(|endpoint| endpoint["path"] == path),
                "missing route: {path}"
            );
        }
        for path in [
            "/api/agent/v1/resource/stage3/start",
            "/api/agent/v1/resource/stage3/status?session_id=...",
            "/api/agent/v1/resource/stage3/cancel",
            "/api/agent/v1/resource/stage3/review-detail?pending_id=...",
            "/api/agent/v1/resource/stage3/test-query",
            "/api/agent/v1/resource/stage3/publish",
            "/api/agent/v1/resource/stage3/return",
            "/api/agent/v1/resource/stage3/reject",
        ] {
            assert!(!endpoints.iter().any(|endpoint| endpoint["path"] == path));
        }
        let capability = catalog["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .find(|entry| entry["id"] == "resource.stage3")
            .expect("Stage 3 capability");
        assert_eq!(capability["status"], "supported");
        assert_eq!(capability["execution"], "knowledge-batch/start");
        assert_eq!(capability["task_observation"], "resource.index/activity");
        assert_eq!(capability["task_cancel"], "resource.index/cancel");
        assert_eq!(capability["review_actions"], "none");
        assert!(
            capability["endpoints"]
                .as_array()
                .expect("Stage 3 endpoint names")
                .iter()
                .any(|entry| entry == "targets")
        );
    }

    #[test]
    fn stage3_current_control_requests_are_strict_and_cannot_supply_identity() {
        let binding = serde_json::from_value::<AgentStage3ClassificationBindingSetRequest>(json!({
            "entry_id": "entry-01",
            "item_id": "item-01",
            "classification_id": "knowledge.argumentative"
        }))
        .expect("binding request");
        let binding = binding.into_contract().expect("binding contract");
        assert_eq!(binding.entry_id, "entry-01");
        assert_eq!(
            binding.classification_id.as_deref(),
            Some("knowledge.argumentative")
        );

        let clear = serde_json::from_value::<AgentStage3ClassificationBindingSetRequest>(json!({
            "entry_id": "entry-01",
            "item_id": "item-01",
            "classification_id": null
        }))
        .expect("explicit clear")
        .into_contract()
        .expect("clear contract");
        assert_eq!(clear.classification_id, None);

        for invalid in [
            json!({"entry_id": "entry-01", "item_id": "item-01"}),
            json!({
                "entry_id": "entry-01",
                "item_id": "item-01",
                "classification_id": null,
                "owner_id": "forged-owner"
            }),
        ] {
            assert!(
                serde_json::from_value::<AgentStage3ClassificationBindingSetRequest>(invalid)
                    .is_err()
            );
        }

        let start = serde_json::from_value::<AgentStage3KnowledgeBatchStartRequest>(json!({
            "selections": [{
                "source_kind": "local",
                "entry_id": "entry-01",
                "selected_item_ids": ["item-01"]
            }],
            "reindex": false
        }))
        .expect("knowledge batch request")
        .into_contract()
        .expect("knowledge batch contract");
        assert_eq!(start.selections.len(), 1);

        for invalid in [
            json!({
                "selections": [{
                    "source_kind": "local",
                    "entry_id": "entry-01",
                    "selected_item_ids": ["item-01"],
                    "absolute_path": "C:\\private\\paper.docx"
                }],
                "reindex": false
            }),
            json!({
                "selections": [{
                    "source_kind": "local",
                    "entry_id": "entry-01",
                    "selected_item_ids": ["item-01"]
                }],
                "reindex": false,
                "workspace_id": "forged-workspace"
            }),
        ] {
            assert!(
                serde_json::from_value::<AgentStage3KnowledgeBatchStartRequest>(invalid).is_err()
            );
        }
    }

    #[test]
    fn stage3_bridge_handlers_are_thin_adapters_to_current_business_commands() {
        let source = include_str!("agent_bridge.rs");
        let classification_handler = source
            .split("async fn handle_stage3_classifications")
            .nth(1)
            .expect("classification handler")
            .split("async fn handle_stage3_classification_bindings")
            .next()
            .expect("classification handler body");
        assert!(classification_handler.contains("resource_manager_stage3_classification_list"));
        assert!(classification_handler.contains("app.state::<DesktopIdentityState>()"));

        let start_handler = source
            .split("async fn handle_stage3_knowledge_batch_start")
            .nth(1)
            .expect("knowledge batch handler")
            .split("async fn handle_stage3_targets")
            .next()
            .expect("knowledge batch handler body");
        assert!(start_handler.contains("resource_manager_stage3_knowledge_batch_start"));
        assert!(start_handler.contains("app.state::<DesktopIdentityState>()"));
        assert!(start_handler.contains("app.state::<DesktopResourceManagerState>()"));
        assert!(start_handler.contains("app.state::<DesktopLlmWorkbenchState>()"));
        assert!(start_handler.contains("app.state::<DesktopResourceStage3ClassificationState>()"));
    }

    #[test]
    fn ready_resource_projection_contains_stage_facts_without_source_authority() {
        let projection = IndexReadyResourceProjection {
            entry_id: "entry-01".to_owned(),
            package_name: "Republic".to_owned(),
            record_revision: 4,
            boundary_kind: yichen_contracts::ResourceBoundaryKind::SingleFile,
            primary_entry_ref: "republic.txt".to_owned(),
            completed_stages: vec!["stage1".to_owned()],
            items: vec![IndexReadyItemProjection {
                item_id: "item-01".to_owned(),
                stage1_classification_id: Some("resource.document".to_owned()),
            }],
        };
        let value = serde_json::to_value(projection).expect("ready projection");
        assert_eq!(value["boundary_kind"], "single_file");
        assert_eq!(value["primary_entry_ref"], "republic.txt");
        assert_eq!(value["completed_stages"], json!(["stage1"]));
        assert_eq!(
            value["items"][0]["stage1_classification_id"],
            "resource.document"
        );
        let encoded = serde_json::to_string(&value).expect("ready projection JSON");
        for forbidden in [
            "absolute_folder_path",
            "credential_absolute_path",
            "credential_file_name",
            "credential_revision",
            "source_refs",
            "controlled_file_reference_id",
        ] {
            assert!(!encoded.contains(forbidden), "leaked field: {forbidden}");
        }
    }

    #[test]
    fn stage3_projection_removes_identity_capabilities_paths_and_default_previews() {
        let source = json!({
            "owner_id": "person-private",
            "workspace_id": "workspace-private",
            "credential_revision": 8,
            "controlled_file_reference_id": "file-capability-private",
            "absolute_folder_path": "C:\\private\\books",
            "primary_entry_ref": "books/republic.txt",
            "preview": "source excerpt",
            "nested": {
                "managed_ref": "managed/private/path",
                "detail": "worker missing at C:\\private\\worker.py",
                "source_fence_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }
        });
        let redacted = redact_stage3_json(&source, false);
        for pointer in [
            "/owner_id",
            "/workspace_id",
            "/credential_revision",
            "/controlled_file_reference_id",
            "/absolute_folder_path",
            "/preview",
            "/nested/managed_ref",
            "/nested/detail",
        ] {
            assert!(redacted.pointer(pointer).is_none(), "leaked: {pointer}");
        }
        assert_eq!(
            redacted["primary_entry_ref"], "books/republic.txt",
            "controlled relative refs are part of the safe resource projection"
        );
        assert_eq!(
            redact_stage3_json(&source, true)["preview"],
            "source excerpt"
        );
        assert_eq!(
            stable_agent_error_code("resource.stage3.unsupported_file_type"),
            "resource.stage3.unsupported_file_type"
        );
    }

    #[test]
    fn native_control_registers_unified_review_and_stage2_commands() {
        let catalog = handle_control();
        let endpoints = catalog["endpoints"].as_array().expect("endpoints");
        for path in [
            "/api/agent/v1/resource/review/list",
            "/api/agent/v1/resource/review/batch/plan",
            "/api/agent/v1/resource/review/batch/execute",
            "/api/agent/v1/resource/review/detail?review_id=...",
            "/api/agent/v1/resource/review/events",
            "/api/agent/v1/resource/review/claim",
            "/api/agent/v1/resource/review/release",
            "/api/agent/v1/resource/review/draft-save",
            "/api/agent/v1/resource/review/return",
            "/api/agent/v1/resource/review/reject",
            "/api/agent/v1/resource/review/publish",
            "/api/agent/v1/resource/review/reconcile",
            "/api/agent/v1/resource/review/quarantine",
            "/api/agent/v1/resource/stage2/start",
            "/api/agent/v1/resource/stage2/status?session_id=...",
            "/api/agent/v1/resource/stage2/cancel",
            "/api/agent/v1/resource/stage2/pause",
            "/api/agent/v1/resource/stage2/resume",
            "/api/agent/v1/resource/stage2/retry",
        ] {
            assert!(
                endpoints.iter().any(|endpoint| endpoint["path"] == path),
                "missing route: {path}"
            );
        }
        let capability = catalog["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .find(|entry| entry["id"] == "resource.review")
            .expect("review capability");
        assert_eq!(capability["status"], "supported");
        assert_eq!(capability["cas"], "full_header_revision_fence");
        assert_eq!(capability["batch_actions"], json!(["claim", "release"]));
        assert!(
            capability["endpoints"]
                .as_array()
                .expect("review endpoints")
                .iter()
                .any(|endpoint| endpoint == "batch-plan")
        );
        let stage2 = catalog["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .find(|entry| entry["id"] == "resource.stage2")
            .expect("Stage 2 capability");
        assert_eq!(stage2["status"], "supported");
    }

    #[test]
    fn native_control_registers_digest_only_split_merge_mutation() {
        let catalog = handle_control();
        let endpoints = catalog["endpoints"].as_array().expect("endpoints");
        for path in [
            "/api/agent/v1/resource/mutation/plan",
            "/api/agent/v1/resource/mutation/execute",
        ] {
            assert!(
                endpoints
                    .iter()
                    .any(|endpoint| endpoint["method"] == "POST" && endpoint["path"] == path),
                "missing mutation route: {path}"
            );
        }
        let capability = catalog["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .find(|entry| entry["id"] == "resource.mutation")
            .expect("resource mutation capability");
        assert_eq!(capability["status"], "supported");
        assert_eq!(capability["operations"], json!(["split", "merge"]));
        assert_eq!(capability["execute_input"], "plan_sha256_only");
        assert_eq!(capability["plan_cache"], "shared_desktop_cache");
        assert_eq!(
            stable_agent_error_code("resource.mutation.source_changed"),
            "resource.mutation.source_changed"
        );
    }

    #[test]
    fn mutation_transport_rejects_client_authority_and_full_plans() {
        let request = parse_resource_mutation_plan_body(
            &json!({
                "expected_catalog_revision": 7,
                "targets": [{
                    "resource_id": 12,
                    "expected_resource_revision": 3
                }],
                "operation": {
                    "kind": "split",
                    "outputs": [{
                        "container_name": "second-volume",
                        "item_ids": ["chapter-2"]
                    }]
                }
            })
            .to_string(),
        )
        .expect("safe mutation intent");
        assert_eq!(request.expected_catalog_revision, 7);

        for forged in [
            json!({
                "expected_catalog_revision": 7,
                "targets": [{
                    "resource_id": 12,
                    "expected_resource_revision": 3,
                    "expected_source_fence_sha256": "a".repeat(64)
                }],
                "operation": {
                    "kind": "split",
                    "outputs": [{
                        "container_name": "second-volume",
                        "credential_file_name": "forged.ycr",
                        "item_ids": ["chapter-2"]
                    }]
                }
            }),
            json!({
                "plan": {"owner_id": "forged-owner"},
                "planned_at_unix_ms": 1
            }),
        ] {
            assert_eq!(
                parse_resource_mutation_plan_body(&forged.to_string()),
                Err("resource.mutation.request_invalid".to_owned())
            );
        }

        parse_resource_mutation_execute_body(&json!({"plan_sha256": "b".repeat(64)}).to_string())
            .expect("digest-only mutation execution request");
        assert_eq!(
            parse_resource_mutation_execute_body(
                &json!({
                    "plan_sha256": "b".repeat(64),
                    "owner_id": "forged-owner",
                    "plan": {"owner_id": "forged-owner"}
                })
                .to_string(),
            ),
            Err("resource.mutation.execute_request_invalid".to_owned())
        );
    }

    #[test]
    fn review_batch_transport_keeps_owner_and_time_server_authoritative() {
        let query_sha256 = "b".repeat(64);
        let plan_request: ResourceReviewBatchPlanRequest = serde_json::from_value(json!({
            "query_sha256": query_sha256,
            "action": {"kind": "claim", "lease_duration_ms": 300_000},
            "review_ids": ["12", "20"]
        }))
        .expect("bounded batch plan request");
        plan_request.validate().expect("valid batch plan request");
        assert!(
            serde_json::from_value::<ResourceReviewBatchPlanRequest>(json!({
                "query_sha256": "b".repeat(64),
                "action": {"kind": "release"},
                "review_ids": ["12"],
                "owner_id": "forged-owner"
            }))
            .is_err()
        );

        let plan: ResourceReviewBatchPlan = serde_json::from_value(json!({
            "plan_sha256": "a".repeat(64),
            "owner_id": "person-private",
            "query_sha256": "b".repeat(64),
            "action": {"kind": "claim", "lease_duration_ms": 300_000},
            "items": [{
                "review_id": "12",
                "disposition": "not_found",
                "fence": null,
                "code": "resource.review.not_found"
            }],
            "created_at_unix_ms": 1
        }))
        .expect("server-authored batch plan");
        plan.validate().expect("valid server-authored batch plan");
        let safe_plan = safe_resource_review_batch_plan(&plan);
        assert_eq!(safe_plan["plan_sha256"], "a".repeat(64));
        assert!(safe_plan.get("owner_id").is_none());
        assert!(safe_plan.get("created_at_unix_ms").is_none());

        serde_json::from_value::<AgentResourceReviewBatchExecuteRequest>(json!({
            "plan_sha256": "a".repeat(64)
        }))
        .expect("digest-only batch execution request");
        assert!(
            serde_json::from_value::<AgentResourceReviewBatchExecuteRequest>(json!({
                "plan_sha256": "a".repeat(64),
                "actor_id": "forged-actor",
                "created_at_unix_ms": 1
            }))
            .is_err()
        );
    }

    #[test]
    fn review_transport_rejects_actor_filter_and_redacts_identity_recursively() {
        let parsed: AgentResourceReviewListRequest = serde_json::from_value(json!({
            "stages": ["stage2"],
            "states": ["pending"],
            "page_size": 20
        }))
        .expect("restricted review filter");
        assert!(parsed.into_filter().claimed_by.is_none());
        assert!(
            serde_json::from_value::<AgentResourceReviewListRequest>(json!({
                "stages": [],
                "states": [],
                "page_size": 20,
                "claimed_by": "forged-actor"
            }))
            .is_err()
        );
        let complete_close = json!({
            "review_id": "12",
            "expected_revision": 7,
            "expected_draft_revision": 2,
            "expected_decision_revision": 1,
            "expected_publication_revision": 0,
            "reason_code": "needs_revision",
            "note": "bounded note"
        });
        serde_json::from_value::<ResourceManagerReviewCloseRequest>(complete_close.clone())
            .expect("complete review close fence");
        let mut incomplete_close = complete_close;
        incomplete_close
            .as_object_mut()
            .expect("close object")
            .remove("expected_publication_revision");
        assert!(
            serde_json::from_value::<ResourceManagerReviewCloseRequest>(incomplete_close).is_err()
        );

        let source = json!({
            "header": {
                "review_id": "12",
                "owner_id": "person-private",
                "claimed_by": "actor-private",
                "credential": "private-credential",
                "credential_revision": 3,
                "candidate_sha256": "a".repeat(64)
            },
            "payload": {
                "kind": "stage3_corpus",
                "payload": {
                    "pending_id": "stage3-pending-01",
                    "actor_id": "actor-private",
                    "note": "structured draft remains visible"
                }
            },
            "events": [{
                "event_id": "1",
                "owner_id": "person-private",
                "actor_id": "person-private",
                "payload": {"reason_code": "accepted"}
            }]
        });
        let redacted = redact_resource_review_json(&source);
        for pointer in [
            "/header/owner_id",
            "/header/claimed_by",
            "/header/credential",
            "/header/credential_revision",
            "/payload/payload/actor_id",
            "/events/0/owner_id",
            "/events/0/actor_id",
        ] {
            assert!(redacted.pointer(pointer).is_none(), "leaked: {pointer}");
        }
        assert_eq!(redacted["payload"]["kind"], "stage3_corpus");
        assert_eq!(
            redacted["payload"]["payload"]["note"],
            "structured draft remains visible"
        );
        assert_eq!(MAX_RESOURCE_REVIEW_DRAFT_BODY_BYTES, 524_288);
        assert_eq!(
            stable_agent_error_code("resource.review.revision_conflict"),
            "resource.review.revision_conflict"
        );
    }

    #[test]
    fn resource_control_plane_native_routes_inject_owner_and_bound_typed_cursors() {
        let catalog = handle_control();
        let endpoints = catalog["endpoints"].as_array().expect("endpoints");
        for (method, path) in [
            ("POST", "/api/agent/v1/resource/control-plane/list"),
            (
                "GET",
                "/api/agent/v1/resource/control-plane/detail?resource_id=...",
            ),
            ("POST", "/api/agent/v1/resource/control-plane/tasks"),
        ] {
            assert!(
                endpoints
                    .iter()
                    .any(|endpoint| endpoint["method"] == method && endpoint["path"] == path),
                "missing control-plane route: {path}"
            );
        }

        let list = serde_json::from_value::<AgentResourceControlPlaneListRequest>(json!({
            "resource_id": null,
            "complete": null,
            "action_required": true,
            "review_states": ["published"],
            "review_slots": [{"slot": "facts", "states": ["published"]}],
            "task_states": ["running"],
            "task_stages": ["stage2"],
            "page_size": 20,
            "before": {
                "updated_at_unix_ms": 10,
                "resource_id": 7,
                "projection_revision": 3
            }
        }))
        .expect("bounded list request")
        .into_contract("person-current".to_owned());
        list.validate().expect("injected list contract");
        assert_eq!(list.owner_id, "person-current");
        assert_eq!(
            list.filter
                .before
                .as_ref()
                .map(|cursor| cursor.owner_id.as_str()),
            Some("person-current")
        );

        let tasks = serde_json::from_value::<AgentResourceControlPlaneTaskListRequest>(json!({
            "resource_id": 7,
            "states": ["running"],
            "stages": ["stage3"],
            "attention": ["dependency"],
            "page_size": 200,
            "before": {
                "updated_at_unix_ms": 11,
                "resource_id": 7,
                "task_id": "stage3-session:1"
            }
        }))
        .expect("bounded task request")
        .into_contract("person-current".to_owned());
        tasks.validate().expect("injected task contract");
        assert_eq!(tasks.owner_id, "person-current");
        assert_eq!(tasks.page_size, 200);
        assert_eq!(
            tasks.before.as_ref().map(|cursor| cursor.owner_id.as_str()),
            Some("person-current")
        );

        assert!(
            serde_json::from_value::<AgentResourceControlPlaneListRequest>(json!({
                "owner_id": "caller-owned",
                "review_states": [],
                "review_slots": [],
                "task_states": [],
                "task_stages": [],
                "page_size": 20,
                "before": null
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<AgentResourceControlPlaneTaskListRequest>(json!({
                "states": [],
                "stages": [],
                "attention": [],
                "page_size": 20,
                "before": {
                    "owner_id": "caller-owned",
                    "updated_at_unix_ms": 11,
                    "resource_id": 7,
                    "task_id": "task-1"
                }
            }))
            .is_err()
        );
        assert!(
            parse_query::<AgentResourceControlPlaneDetailQuery>("resource_id=7&owner_id=caller")
                .is_err()
        );
    }

    #[test]
    fn stage1_formal_review_routes_are_bounded_identity_injected_and_redacted() {
        let catalog = handle_control();
        let endpoints = catalog["endpoints"].as_array().expect("endpoints");
        for path in [
            "/api/agent/v1/resource/stage1/review/load",
            "/api/agent/v1/resource/stage1/review/save",
        ] {
            assert!(
                endpoints
                    .iter()
                    .any(|endpoint| { endpoint["method"] == "POST" && endpoint["path"] == path })
            );
        }
        let request = serde_json::from_value::<AgentStage1ReviewLoadRequest>(json!({
            "entry_id": "entry-1",
            "unit_id": "unit-1",
            "session_id": "session-1",
            "target_id": "item-1",
            "limit": 64
        }))
        .expect("Stage 1 review selector");
        request.validate().expect("bounded selector");
        assert_eq!(request.limit(), 64);
        assert!(
            serde_json::from_value::<AgentStage1ReviewLoadRequest>(json!({
                "owner_id": "caller-owned",
                "limit": 1
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<AgentStage1ReviewLoadRequest>(json!({"limit": 257}))
                .expect("shape")
                .validate()
                .is_err()
        );
        assert!(
            parse_stage1_review_save_body(
                &json!({
                    "units": [],
                    "stage1_direct_decisions": [{
                        "decision": {"value": {"path": "C:/private"}}
                    }]
                })
                .to_string()
            )
            .is_err()
        );
        let redacted = redact_resource_review_json(&json!({
            "review_required": true,
            "owner_id": "person-private",
            "frozen_schema": {"field_id": "title", "path": "C:/private"},
            "review_draft": {"credential": "secret", "operator_revision": 2}
        }));
        assert!(redacted.get("owner_id").is_none());
        assert!(redacted.pointer("/frozen_schema/path").is_none());
        assert!(redacted.pointer("/review_draft/credential").is_none());
        assert_eq!(redacted["review_draft"]["operator_revision"], 2);
    }

    #[test]
    fn resource_control_plane_projection_is_recursively_redacted_but_keeps_status_contract() {
        let source = json!({
            "owner_id": "person-private",
            "workspace_id": "workspace-private",
            "resource_id": 7,
            "facts_state": "published",
            "information_state": "review",
            "knowledge_state": "running",
            "controlled_file_reference_id": "controlled/private",
            "nested": {
                "absolute_source_path": "C:\\private\\book.txt",
                "managed_ref": "managed/private",
                "credential_revision": 4,
                "source_preview": "private excerpt"
            },
            "tasks": [{
                "task_id": "stage3-session:1",
                "stage": "stage3",
                "state": "running",
                "attention": "dependency",
                "progress": {"completed_units": 2, "total_units": 5, "basis_points": 4000},
                "review_id": "review-1",
                "error_code": "resource.stage3.dependency_unavailable"
            }]
        });
        let redacted = redact_resource_control_plane_json(&source);
        for pointer in [
            "/owner_id",
            "/workspace_id",
            "/controlled_file_reference_id",
            "/nested/absolute_source_path",
            "/nested/managed_ref",
            "/nested/credential_revision",
            "/nested/source_preview",
        ] {
            assert!(redacted.pointer(pointer).is_none(), "leaked: {pointer}");
        }
        assert_eq!(redacted["resource_id"], 7);
        assert_eq!(redacted["facts_state"], "published");
        assert_eq!(redacted["tasks"][0]["task_id"], "stage3-session:1");
        assert_eq!(redacted["tasks"][0]["stage"], "stage3");
        assert_eq!(redacted["tasks"][0]["state"], "running");
        assert_eq!(redacted["tasks"][0]["attention"], "dependency");
        assert_eq!(redacted["tasks"][0]["progress"]["basis_points"], 4000);
        assert_eq!(redacted["tasks"][0]["review_id"], "review-1");
        assert_eq!(
            stable_agent_error_code("resource.control_plane.storage_unavailable"),
            "resource.control_plane.storage_unavailable"
        );
    }

    #[test]
    fn stage2_native_requests_are_bounded_and_results_are_recursively_redacted() {
        let start = serde_json::from_value::<AgentStage2StartRequest>(json!({
            "selections": [{
                "entry_id": "entry-1",
                "expected_revision": 7,
                "target_item_ids": ["item-1"]
            }]
        }))
        .expect("Stage 2 start request");
        start.validate().expect("valid Stage 2 start request");
        assert!(
            serde_json::from_value::<AgentStage2StartRequest>(json!({
                "entry_id": "entry-1",
                "item_id": "item-1",
                "force": false
            }))
            .is_err()
        );
        let missing_revision = serde_json::from_value::<AgentStage2StartRequest>(json!({
            "selections": [{
                "entry_id": "entry-1",
                "target_item_ids": ["item-1"]
            }]
        }));
        assert!(missing_revision.is_err());
        let status: AgentStage2StatusQuery =
            parse_query("session_id=42").expect("Stage 2 status query");
        assert_eq!(status.session_id, "42");
        serde_json::from_value::<AgentStage2RevisionControlRequest>(json!({
            "session_id": 42,
            "expected_revision": 7
        }))
        .expect("Stage 2 revision control");
        assert!(
            serde_json::from_value::<AgentStage2RevisionControlRequest>(json!({
                "session_id": 42
            }))
            .is_err()
        );
        serde_json::from_value::<AgentStage2RetryRequest>(json!({
            "session_id": 42,
            "expected_revision": 7,
            "node_id": "comment"
        }))
        .expect("Stage 2 exact retry");

        let source = json!({
            "session": {
                "session_id": 42,
                "owner_id": "private-owner",
                "stage1_fact_context": {
                    "resolved_classification": "resource.text",
                    "source_authority": "private-authority",
                    "nested": {"absolute_source_path": "I:/private/book.txt"}
                }
            },
            "review": {
                "state": "pending",
                "credential": "private-credential"
            }
        });
        let redacted = redact_resource_review_json(&source);
        assert_eq!(redacted["session"]["session_id"], 42);
        assert_eq!(
            redacted["session"]["stage1_fact_context"]["resolved_classification"],
            "resource.text"
        );
        for pointer in [
            "/session/owner_id",
            "/session/stage1_fact_context/source_authority",
            "/session/stage1_fact_context/nested/absolute_source_path",
            "/review/credential",
        ] {
            assert!(redacted.pointer(pointer).is_none(), "leaked: {pointer}");
        }
        assert_eq!(
            stable_agent_error_code("resource.stage2.session_missing"),
            "resource.stage2.session_missing"
        );
    }

    #[test]
    fn vision_session_state_is_identity_workspace_and_lifecycle_bound() {
        let state = DesktopVisionControlState::default();
        state
            .replace(VisionSession {
                person_id: "person-a".to_owned(),
                workspace_id: "workspace-a".to_owned(),
                target_kind: "display".to_owned(),
                target_id: "display:one".to_owned(),
                mode_name: "vision_only".to_owned(),
                resolution: "720p".to_owned(),
                session_id: "1".repeat(32),
                generation: 1,
                identity_epoch: "test-epoch".to_owned(),
                native_principal_id: "test-native".to_owned(),
                #[cfg(windows)]
                control_target: None,
                input_revision: 0,
                input_grant: None,
                staged_captures: VecDeque::new(),
            })
            .expect("activate session");
        assert!(state.authorized_session("person-a", "workspace-a").is_ok());
        let status = state
            .session_for("person-a", "workspace-a")
            .expect("read status")
            .expect("active session");
        assert_eq!(status.target_id, "display:one");
        assert!(state.authorized_session("person-b", "workspace-a").is_err());
        assert!(!state.stop_for("person-a", "workspace-b", None).expect("stop"));
        assert!(state.stop_for("person-a", "workspace-a", None).expect("stop"));
        assert!(state.authorized_session("person-a", "workspace-a").is_err());
        state
            .replace(VisionSession {
                person_id: "person-a".to_owned(),
                workspace_id: "workspace-a".to_owned(),
                target_kind: "display".to_owned(),
                target_id: "display:two".to_owned(),
                mode_name: "full_control".to_owned(),
                resolution: "1080p".to_owned(),
                session_id: "2".repeat(32),
                generation: 1,
                identity_epoch: "test-epoch".to_owned(),
                native_principal_id: "test-native".to_owned(),
                #[cfg(windows)]
                control_target: None,
                input_revision: 0,
                input_grant: None,
                staged_captures: VecDeque::new(),
            })
            .expect("reactivate session");
        state.clear().expect("clear session");
        assert!(
            state
                .session_for("person-a", "workspace-a")
                .expect("read cleared status")
                .is_none()
        );
    }

    #[test]
    fn vision_target_ids_are_typed_and_bounded() {
        assert!(validate_vision_control_target("display", "display:one").is_ok());
        assert!(validate_vision_control_target("window", "window:0000000000000001:42").is_ok());
        assert!(validate_vision_control_target("display", "window:1:42").is_err());
        assert!(validate_vision_control_target("window", "").is_err());
        assert_eq!(
            stable_agent_error_code("vision_control.target_not_focused"),
            "vision_control.target_not_focused"
        );
    }

    #[test]
    fn stopped_or_superseded_enable_requests_cannot_reactivate_vision() {
        let state = DesktopVisionControlState::default();
        let next = state.test_activate("person-a", "workspace-a", "vision_only", &"1".repeat(32));
        let pending = state.begin_apply().expect("begin enable");
        state
            .stop_for("person-a", "workspace-a", None)
            .expect("stop pending enable");
        assert_eq!(
            state.commit_apply(pending, next.clone()),
            Err("vision_control.session_ended")
        );
        let first = state.begin_apply().expect("begin old enable");
        let second = state.begin_apply().expect("begin new enable");
        assert_eq!(
            state.commit_apply(first, next.clone()),
            Err("vision_control.session_ended")
        );
        state
            .commit_apply(second, next)
            .expect("only latest enable commits");
    }

    #[test]
    fn vision_poll_uses_only_single_use_evidence_from_the_exact_observation() {
        let state = DesktopVisionControlState::default();
        let first = state.test_activate("person-a", "workspace-a", "vision_only", "old-observation");
        state.record_staged_capture(&first, "passive", None).unwrap();
        state.record_staged_capture(&first, "staged", Some("request-one")).unwrap();
        let deny = |attachment, request| {
            state.admit_staged_poll_capture::<()>(&first, request, attachment, || panic!("invalid poll evidence"))
        };
        assert_eq!(deny("passive", "request-one"), Err("vision_control.poll_snapshot_unverified"));
        assert_eq!(deny("staged", "request-two"), Err("vision_control.poll_snapshot_unverified"));
        assert_eq!(deny("other", "request-one"),
            Err("vision_control.poll_snapshot_unverified"));
        assert_eq!(state.admit_staged_poll_capture::<()>(&first, "request-one", "staged", || Err("not admitted")),
            Err("not admitted"));
        assert_eq!(state.admit_staged_poll_capture(&first, "request-one", "staged", || Ok("admitted")), Ok("admitted"));
        assert_eq!(deny("staged", "request-one"),
            Err("vision_control.poll_snapshot_unverified"));
        state.record_staged_capture(&first, "old-frame", Some("request-three")).unwrap();
        let next = state.test_activate("person-a", "workspace-a", "vision_only", "new-observation");
        assert_eq!(state.admit_staged_poll_capture::<()>(&first, "request-three", "old-frame", || panic!("old target")),
            Err("vision_control.session_ended"));
        assert_eq!(state.admit_staged_poll_capture::<()>(&next, "request-three", "old-frame", || panic!("old evidence")),
            Err("vision_control.poll_snapshot_unverified"));
        assert!(!state.stop_for("person-a", "workspace-a", Some(&first.session_id)).unwrap());
        assert!(state.session_is_current(&next));
        assert!(state.stop_for("person-a", "workspace-a", Some(&next.session_id)).unwrap());
        assert_eq!(state.with_current_observation(&next, || Ok(())), Err("vision_control.session_ended"));
    }

    #[test]
    fn unqualified_native_input_never_inherits_legacy_full_control() {
        let state = DesktopVisionControlState::default();
        let legacy = state.test_activate("person-a", "workspace-a", "full_control", &"1".repeat(32));
        let result = vision_observation_status(&state, Some(&legacy));
        assert!(result.enabled);
        assert_eq!(result.observation_id.as_deref(), Some(legacy.session_id.as_str()));
        assert!(!result.input_grant_supported && !result.input_supported && !result.input_authorized && !result.input_active);
        assert_eq!(result.input_unavailable_reason, Some("vision_control.input_window_required"));
        let replacement = state.test_activate("person-a", "workspace-a", "vision_only", &"2".repeat(32));
        assert!(!replacement.matches_input_target(&legacy.session_id, "display", "display:one"));
        assert!(replacement.matches_input_target(&replacement.session_id, "display", "display:one"));
        assert!(!state.session_is_current(&legacy));
    }

    #[test]
    fn computer_use_grant_status_checks_are_not_renewals_and_revocation_fences_async_checks() {
        let state = DesktopVisionControlState::default();
        let initial = state.test_activate("person-a", "workspace-a", "vision_only", &"1".repeat(32));
        let granted_at = Instant::now();
        let checked_at = granted_at + COMPUTER_USE_GRANT_TTL - Duration::from_secs(1);
        let grant = VisionInputGrant { governance_revision: 3, granted_at, checked_at };
        assert!(grant.authority_fresh_at(granted_at + COMPUTER_USE_GRANT_TTL));
        assert!(grant.unexpired_at(checked_at));
        assert!(!grant.unexpired_at(granted_at + COMPUTER_USE_GRANT_TTL));

        let approved = state.change_input_grant(&initial, Some(grant), true).expect("grant");
        assert!(approved.input_grant.is_some());
        assert!(!vision_observation_status(&state, Some(&approved)).input_active,
            "an approval cannot activate unaudited input");
        let revoked = state.change_input_grant(&approved, None, false).expect("revoke");
        assert!(revoked.input_grant.is_none());
        assert_eq!(
            state.change_input_grant(&approved, Some(grant), true).unwrap_err(),
            "computer_use.authorization_stale"
        );
        let replacement = state.test_activate("person-a", "workspace-a", "vision_only", &"2".repeat(32));
        assert_eq!(
            state.change_input_grant(&revoked, Some(grant), true).unwrap_err(),
            "vision_control.session_ended"
        );
        assert!(replacement.input_grant.is_none());
    }

    #[test]
    fn user_capture_resolution_is_independent_but_target_must_match_session() {
        let state = DesktopVisionControlState::default();
        let session =
            state.test_activate("person-a", "workspace-a", "vision_only", &"1".repeat(32));
        assert!(session.matches_capture_request("1080p", "display", Some("display:one")));
        assert!(!session.matches_capture_request("720p", "display", Some("display:other")));
        assert!(!session.matches_capture_request("720p", "display", None));
        assert!(!session.matches_capture_request("native", "display", Some("display:one")));
    }

    #[test]
    fn vision_capture_snapshot_is_same_target_png_dimensions_and_session_bound() {
        let state = DesktopVisionControlState::default();
        let session =
            state.test_activate("person-a", "workspace-a", "full_control", &"1".repeat(32));
        let mut png = [0_u8; 32];
        png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png[12..16].copy_from_slice(b"IHDR");
        png[16..20].copy_from_slice(&100_u32.to_be_bytes());
        png[20..24].copy_from_slice(&80_u32.to_be_bytes());
        let metadata = json!({"ok": true, "target": {
            "kind": "display", "target_id": "display:one", "native_handle": 10,
            "bounds": {"x": -100, "y": 0, "width": 200, "height": 160},
            "frame_geometry": {"kind": "bounds"}
        }, "frame_width": 100, "frame_height": 80});
        let snapshot = DesktopVisionControlState::validate_capture(
            &session,
            metadata.to_string().as_bytes(),
            &png,
        )
        .expect("bound snapshot");
        assert_eq!((snapshot.frame_width, snapshot.frame_height), (100, 80));
        assert!(state.session_is_current(&session));
        for (pointer, value) in [
            ("/target/target_id", json!("display:other")),
            ("/target/native_handle", json!(0)),
            ("/target/bounds/width", json!(0)),
            ("/frame_width", json!(99)),
            ("/frame_height", json!(true)),
            ("/ok", json!(false)),
        ] {
            let mut invalid = metadata.clone();
            *invalid.pointer_mut(pointer).expect("metadata field") = value;
            assert!(
                DesktopVisionControlState::validate_capture(
                    &session,
                    invalid.to_string().as_bytes(),
                    &png
                )
                .is_err()
            );
        }
        state.test_activate("person-a", "workspace-a", "vision_only", &"2".repeat(32));
        DesktopVisionControlState::validate_capture(
            &session,
            metadata.to_string().as_bytes(),
            &png,
        )
        .expect("validation alone does not authorize commit");
        assert!(!state.session_is_current(&session));
    }

    #[test]
    fn vision_caption_modes_only_follow_natively_staged_captures_in_current_session() {
        let state = DesktopVisionControlState::default();
        let session =
            state.test_activate("person-a", "workspace-a", "full_control", &"1".repeat(32));
        state.record_staged_capture(&session, "att-native", None).expect("native capture staged");
        let modes = |owner, workspace, generation| {
            state
                .staged_capture_modes(owner, workspace, generation, ["att-native", "att-user"].into_iter())
                .expect("caption mode lookup")
        };
        assert_eq!(
            modes("person-a", "workspace-a", 1),
            BTreeMap::from([("att-native".to_owned(), "vision_only".to_owned())]),
        );
        assert!(modes("person-b", "workspace-a", 1).is_empty());
        assert!(modes("person-a", "workspace-b", 1).is_empty());
        assert!(modes("person-a", "workspace-a", 2).is_empty());
        state.test_activate("person-a", "workspace-a", "vision_only", &"2".repeat(32));
        assert!(modes("person-a", "workspace-a", 1).is_empty());
    }

    #[test]
    fn vision_capture_rejects_ambiguous_or_invalid_window_frame_geometry() {
        let state = DesktopVisionControlState::default();
        let mut session =
            state.test_activate("person-a", "workspace-a", "full_control", &"1".repeat(32));
        session.target_kind = "window".to_owned();
        session.target_id = "window:000000000000000a:20".to_owned();
        let mut png = [0_u8; 32];
        png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png[12..16].copy_from_slice(b"IHDR");
        png[16..20].copy_from_slice(&100_u32.to_be_bytes());
        png[20..24].copy_from_slice(&80_u32.to_be_bytes());
        let mut metadata = json!({"ok": true, "target": {
            "kind": "window", "target_id": session.target_id, "native_handle": 10,
            "process_id": 20, "bounds": {"x": -200, "y": 0, "width": 200, "height": 160}
        }, "frame_width": 100, "frame_height": 80});
        assert!(
            DesktopVisionControlState::validate_capture(
                &session,
                metadata.to_string().as_bytes(),
                &png
            )
            .is_err(),
            "legacy snapshot has no way to identify which window region was captured"
        );
        let geometry = json!({
            "kind": "client", "bounds": {"x": -192, "y": 30, "width": 184, "height": 120}
        });
        metadata["target"]["frame_geometry"] = geometry.clone();
        let snapshot = DesktopVisionControlState::validate_capture(
            &session,
            metadata.to_string().as_bytes(),
            &png,
        )
        .expect("client snapshot");
        assert_eq!(
            serde_json::to_value(&snapshot.target).unwrap()["frame_geometry"],
            geometry,
        );
        for (field, value) in [("x", -201), ("height", 131), ("width", 99)] {
            metadata["target"]["frame_geometry"] = geometry.clone();
            metadata["target"]["frame_geometry"]["bounds"][field] = json!(value);
            assert!(
                DesktopVisionControlState::validate_capture(
                    &session,
                    metadata.to_string().as_bytes(),
                    &png
                )
                .is_err()
            );
        }
    }

    #[test]
    fn vision_operation_gate_is_shared_rejects_concurrency_and_never_blocks_stop() {
        let state = DesktopVisionControlState::default();
        let shared = state.clone();
        state.test_activate("person-a", "workspace-a", "full_control", &"1".repeat(32));
        let operation = state.try_operation().expect("first input or capture");
        assert!(matches!(shared.try_operation(), Err("vision_control.busy")));
        state.clear().expect("stop need not acquire operation gate");
        assert!(matches!(shared.try_operation(), Err("vision_control.busy")));
        drop(operation);
        assert!(shared.try_operation().is_ok());
    }

    #[test]
    fn conversation_diagnostics_projection_is_bounded_and_strictly_redacted() {
        let input = json!({
            "schema_version": 2,
            "lookup_status": "found",
            "flow": "message",
            "run_id": "run_0123456789abcdef0123456789abcdef",
            "run_status": "failed",
            "source": {
                "adapter_status": "matched",
                "instance_status": "matched",
                "stored_worker_generation": 2,
                "current_worker_generation": 9,
                "generation_match": false,
                "generation_policy": "historical_same_owner"
            },
            "trace": {
                "read_status": "available",
                "record_limit": 128,
                "records_read": 4,
                "truncated": false,
                "tool_records_returned": 4,
                "tool_records_truncated": false
            },
            "failure": {
                "failure_code": "HUB-PROCESSOR-FAILED",
                "stage": "run.processor_failed",
                "exception_type": "RuntimeError",
                "diagnostic_code": "beichen.conversation_history_read_failed",
                "component": "conversation_history",
                "structured_stage": "runtime.conversation_history.read",
                "diagnostic_stack_fingerprint": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "origin": {
                    "module_basename": "conversation_history.py",
                    "function": "messages_for_session",
                    "line": 321
                },
                "origin_gap": null,
                "failure_record_count": 2,
                "truncated": false,
                "incomplete": false,
                "root_cause_gap": null
            },
            "tools": [{
                "attempt_ordinal": 1,
                "tool_name": "yichen_invoke_tool",
                "tool_id": "yichen.workbench.task_submit",
                "request_record_count": 2,
                "result_record_count": 2,
                "replayed": true,
                "result_status": "failed",
                "error_code": "HUB-CAPABILITY-UNKNOWN",
                "safe_field_paths": ["/acceptance_contract/output_schema_ref"]
            }],
            "browser_lifecycle": []
        });
        let safe = redacted_conversation_diagnostics(&input, "message").expect("safe projection");
        assert_eq!(safe, input);
        assert_eq!(
            redacted_conversation_diagnostics(&input, "interaction"),
            Err("header_invariant")
        );
        let mut missing_status = input.clone();
        missing_status["run_status"] = Value::Null;
        assert_eq!(
            redacted_conversation_diagnostics(&missing_status, "message"),
            Err("lookup_invariant")
        );

        let mut legacy = input.clone();
        legacy.as_object_mut().expect("expected a value in test conversation diagnostics projection is bounded and strictly redacted").remove("failure");
        assert_eq!(
            redacted_conversation_diagnostics(&legacy, "message").expect("expected a value in test conversation diagnostics projection is bounded and strictly redacted"),
            legacy
        );

        let mut legacy_failure = input.clone();
        for field in [
            "diagnostic_code",
            "component",
            "structured_stage",
            "diagnostic_stack_fingerprint",
            "origin",
            "origin_gap",
        ] {
            legacy_failure["failure"]
                .as_object_mut()
                .expect("expected a value in test conversation diagnostics projection is bounded and strictly redacted")
                .remove(field);
        }
        legacy_failure["failure"]["incomplete"] = json!(true);
        legacy_failure["failure"]["root_cause_gap"] = json!("structured_root_cause_unavailable");
        let normalized_legacy =
            redacted_conversation_diagnostics(&legacy_failure, "message").expect("expected a value in test conversation diagnostics projection is bounded and strictly redacted");
        assert!(normalized_legacy["failure"]["diagnostic_code"].is_null());
        assert!(normalized_legacy["failure"]["origin"].is_null());

        let mut workbench_unknown = normalized_legacy;
        workbench_unknown["failure"]["failure_code"] = json!("HUB-AGENT-PROTOCOL-INVALID");
        workbench_unknown["failure"]["stage"] = json!("agent.workbench_send_outcome_unknown");
        workbench_unknown["failure"]["exception_type"] = Value::Null;
        assert_eq!(
            redacted_conversation_diagnostics(&workbench_unknown, "message"),
            Ok(workbench_unknown.clone())
        );
        for (field, value, error) in [
            ("incomplete", json!(false), "failure_invariant"),
            ("root_cause_gap", Value::Null, "failure_invariant"),
            ("root_cause_gap", json!("invented_gap"), "projection_schema"),
            ("operation_id", json!("private operation id"), "projection_schema"),
        ] {
            let mut invalid = workbench_unknown.clone();
            invalid["failure"][field] = value;
            assert_eq!(redacted_conversation_diagnostics(&invalid, "message"), Err(error));
        }
        workbench_unknown["run_status"] = json!("timed_out");
        assert_eq!(
            redacted_conversation_diagnostics(&workbench_unknown, "message"),
            Err("failure_invariant")
        );

        for (field, value) in [
            ("exception_type", json!("PRIVATE.Error")),
            ("failure_code", json!("PRIVATE error C:/trace.db")),
            ("diagnostic_code", json!("PRIVATE error C:/trace.db")),
            ("component", json!("C:/private")),
            ("structured_stage", json!("PRIVATE.STAGE")),
            ("diagnostic_stack_fingerprint", json!("A".repeat(64))),
            ("failure_record_count", json!(129)),
            ("stage", json!("private.unknown_stage")),
            ("origin_gap", json!("private_gap")),
        ] {
            let mut invalid_failure = input.clone();
            invalid_failure["failure"][field] = value;
            assert!(redacted_conversation_diagnostics(&invalid_failure, "message").is_err());
        }
        let mut leaked_failure = input.clone();
        leaked_failure["failure"]["exception_message"] = json!("private error");
        assert_eq!(
            redacted_conversation_diagnostics(&leaked_failure, "message"),
            Err("projection_schema")
        );
        let mut mismatched_truncation = input.clone();
        mismatched_truncation["failure"]["truncated"] = json!(true);
        assert_eq!(
            redacted_conversation_diagnostics(&mismatched_truncation, "message"),
            Err("failure_invariant")
        );
        for (field, value) in [
            ("module_basename", json!("C:/private/source.py")),
            ("function", json!("private.function")),
            ("line", json!(0)),
        ] {
            let mut invalid_origin = input.clone();
            invalid_origin["failure"]["origin"][field] = value;
            assert!(redacted_conversation_diagnostics(&invalid_origin, "message").is_err());
        }
        let mut leaked_origin = input.clone();
        leaked_origin["failure"]["origin"]["source_line"] = json!("private source");
        assert!(redacted_conversation_diagnostics(&leaked_origin, "message").is_err());

        let mut lowercase = input.clone();
        lowercase["tools"][0]["error_code"] = json!("hub.capability_arguments_invalid");
        assert!(redacted_conversation_diagnostics(&lowercase, "message").is_ok());

        let mut leaked = input.clone();
        leaked["tools"][0]["error_message"] = json!("private error");
        assert!(redacted_conversation_diagnostics(&leaked, "message").is_err());
        let mut invalid_code = input.clone();
        invalid_code["tools"][0]["error_code"] = json!("PRIVATE path C:/trace.db");
        assert_eq!(
            redacted_conversation_diagnostics(&invalid_code, "message"),
            Err("tools_invariant")
        );

        let mut unmatched_journal = input.clone();
        unmatched_journal["journal_mutations"] = json!([{
            "attempt_ordinal": 2,
            "request": null,
            "result": null,
            "request_records": 1,
            "result_records": 0,
            "result_status": null,
            "complete_evidence": false,
            "explicit_empty_source_refs_succeeded": false
        }]);
        assert_eq!(
            redacted_conversation_diagnostics(&unmatched_journal, "message"),
            Err("b3_invariant")
        );

        let mut browser = input.clone();
        browser["tools"][0]["tool_id"] = json!("browser.service.browser_release");
        browser["tools"][0]["result_status"] = json!("succeeded");
        browser["tools"][0]["error_code"] = Value::Null;
        browser["tools"][0]["safe_field_paths"] = json!([]);
        browser["browser_lifecycle"] = json!([{
            "attempt_ordinal": 1,
            "operation": "release",
            "request_lease_type": "object",
            "request_generation_type": "integer",
            "returned_generation_type": "not_applicable",
            "same_observed_acquire": true,
            "service_disposition": "succeeded",
            "cleanup_disposition": "released",
            "cleanup_matches_request": true
        }]);
        assert_eq!(
            redacted_conversation_diagnostics(&browser, "message").expect("expected a value in test conversation diagnostics projection is bounded and strictly redacted"),
            browser
        );
        for field in ["lease_ref", "owner", "error_message"] {
            let mut leaked = browser.clone();
            leaked["browser_lifecycle"][0][field] = json!("private-value");
            assert!(redacted_conversation_diagnostics(&leaked, "message").is_err());
        }
        for (field, value) in [
            ("attempt_ordinal", json!(2)),
            ("request_generation_type", json!("private-token")),
            ("service_disposition", json!("failed")),
            ("cleanup_disposition", json!("outcome_unknown")),
            ("cleanup_matches_request", json!(false)),
            ("cleanup_disposition", Value::Null),
            ("request_generation_type", json!("string")),
        ] {
            let mut invalid = browser.clone();
            invalid["browser_lifecycle"][0][field] = value;
            assert!(redacted_conversation_diagnostics(&invalid, "message").is_err());
        }
        let mut duplicate = browser.clone();
        duplicate["browser_lifecycle"] = json!([
            browser["browser_lifecycle"][0],
            browser["browser_lifecycle"][0]
        ]);
        assert_eq!(
            redacted_conversation_diagnostics(&duplicate, "message"),
            Err("browser_invariant")
        );
        let mut not_observed = browser.clone();
        for field in [
            "same_observed_acquire",
            "service_disposition",
            "cleanup_disposition",
            "cleanup_matches_request",
        ] {
            not_observed["browser_lifecycle"][0][field] = Value::Null;
        }
        not_observed["browser_lifecycle"][0]["request_generation_type"] = json!("string");
        not_observed["tools"][0]["result_status"] = json!("failed");
        assert!(redacted_conversation_diagnostics(&not_observed, "message").is_ok());
        let mut mismatched_cleanup = browser.clone();
        mismatched_cleanup["browser_lifecycle"][0]["cleanup_matches_request"] = json!(false);
        mismatched_cleanup["browser_lifecycle"][0]["service_disposition"] = Value::Null;
        assert_eq!(
            redacted_conversation_diagnostics(&mismatched_cleanup, "message").expect("expected a value in test conversation diagnostics projection is bounded and strictly redacted"),
            mismatched_cleanup
        );
        let mut acquire = browser.clone();
        acquire["tools"][0]["tool_id"] = json!("browser.service.browser_acquire");
        let lifecycle = &mut acquire["browser_lifecycle"][0];
        lifecycle["operation"] = json!("acquire");
        lifecycle["request_lease_type"] = json!("not_applicable");
        lifecycle["request_generation_type"] = json!("not_applicable");
        lifecycle["returned_generation_type"] = json!("integer");
        for field in [
            "same_observed_acquire",
            "cleanup_disposition",
            "cleanup_matches_request",
        ] {
            lifecycle[field] = Value::Null;
        }
        assert!(redacted_conversation_diagnostics(&acquire, "message").is_ok());
        for generation_type in ["missing", "string", "boolean"] {
            acquire["browser_lifecycle"][0]["returned_generation_type"] = json!(generation_type);
            assert!(redacted_conversation_diagnostics(&acquire, "message").is_err());
        }
    }

    #[test]
    fn network_timing_query_cannot_select_identity_or_start_a_capture() {
        use crate::interconnect_network_timing::{
            NetworkTimingArmRequest, NetworkTimingReadRequest, valid_network_timing_command_id,
        };
        assert!(parse_body::<NetworkTimingArmRequest>("{}").is_ok());
        assert!(parse_body::<NetworkTimingArmRequest>("").is_err());
        assert!(parse_body::<NetworkTimingArmRequest>(r#"{"person_id":"foreign"}"#).is_err());
        assert!(parse_query::<NetworkTimingReadRequest>("command_id=network-01").is_ok());
        for query in [
            "",
            "command_id=network-01&person_id=foreign",
            "command_id=network-01&workspace_id=foreign",
            "command_id=network-01&arm=true",
        ] {
            assert!(parse_query::<NetworkTimingReadRequest>(query).is_err());
        }
        assert!(valid_network_timing_command_id("network:01"));
        assert!(!valid_network_timing_command_id("../private"));
        assert_eq!(
            stable_agent_error_code("interconnect.network_timing.busy"),
            "interconnect.network_timing.busy"
        );
    }

    #[test]
    fn conversation_diagnostics_not_found_and_query_identity_are_explicit() {
        let missing = json!({
            "schema_version": 2,
            "lookup_status": "not_found",
            "flow": "interaction",
            "run_id": null,
            "run_status": null,
            "source": {
                "adapter_status": "unavailable",
                "instance_status": "unavailable",
                "stored_worker_generation": null,
                "current_worker_generation": null,
                "generation_match": null,
                "generation_policy": "historical_same_owner"
            },
            "trace": {
                "read_status": "unavailable",
                "record_limit": 128,
                "records_read": 0,
                "truncated": null,
                "tool_records_returned": 0,
                "tool_records_truncated": null
            },
            "tools": [],
            "browser_lifecycle": []
        });
        assert!(redacted_conversation_diagnostics(&missing, "interaction").is_ok());
        assert!(
            parse_query::<ConversationDiagnosticsQuery>("request_id=conversation-01&flow=message")
                .is_ok()
        );
        for forged in [
            "request_id=conversation-01&flow=message&person_id=foreign",
            "request_id=conversation-01&flow=message&workspace_id=foreign",
            "request_id=conversation-01&flow=message&run_id=foreign",
        ] {
            assert!(
                parse_query::<ConversationDiagnosticsQuery>(forged).is_err(),
                "{forged}"
            );
        }
        let invalid_flow =
            parse_query::<ConversationDiagnosticsQuery>("request_id=conversation-01&flow=invalid")
                .expect("structurally valid query");
        assert!(!matches!(
            invalid_flow.flow.as_str(),
            "message" | "interaction"
        ));
    }
}
