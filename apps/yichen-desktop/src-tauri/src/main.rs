#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent_bridge;
mod anonymous_web_transport;
mod agent_control_tools;
mod ai_avatar_control;
mod ai_avatar_model_library;
mod annotation_store;
mod auth;
mod baidu_baike_credentials;
mod beichen;
mod beichen_activity;
mod beichen_computer_use;
mod beichen_conversation_inbox;
mod beichen_conversation_queue;
mod beichen_conversation_sessions;
#[cfg(all(test, windows))]
#[path = "beichen_provider_closure_app_fixture.rs"]
mod beichen_provider_closure_app_fixture;
mod beichen_recovery;
mod beichen_settings;
mod beichen_sovits_import;
mod beichen_visible_text;
mod beichen_workbench_delivery;
mod beichen_workbench_delivery_diagnostics;
mod browser;
mod browser_financial_policy;
mod browser_service;
mod capability_registry;
mod channel_catalog;
mod channel_state;
mod conversation_attachment_ingress;
mod conversation_desktop_targets;
mod private_composer;
mod conversation_workbench;
mod conversation_project_pages;
mod workbench_settings_commands;
mod cognition_chain_diagnostics;
mod component_activation;
mod component_blank;
mod component_commands;
mod component_content;
mod component_host;
mod component_instance_persistence;
mod component_llm_workbench;
mod component_local_activation;
mod component_local_profile_cache;
mod component_local_realm;
mod component_local_runtime;
mod component_member_data;
mod component_member_data_scope;
mod component_package_install;
mod component_source_snapshot;
mod component_tools;
mod component_user_data;
mod computer_use_preview;
mod conversation_sticker_commands;
mod conversation_sticker_library;
mod desktop_instance;
mod desktop_startup_progress;
mod diagnostics;
mod document_io_native;
mod note_import;
mod external_cover_cache;
mod external_platform;
mod file_picker;
mod framework_connector;
mod framework_standard_tasks;
mod frontend_smoke;
mod governance_commands;
mod governance_credentials;
mod hourly_weather;
mod identity_export;
mod inspiration_owner;
mod interconnect_commands;
mod interconnect_debug;
mod interconnect_network;
mod interconnect_network_timing;
mod interconnect_preferences;
mod interconnect_runtime;
mod ipc;
mod ipc_caller;
mod jobs;
mod layout;
mod lifecycle;
mod live2d;
mod llm_workbench;
#[path = "commands/local_files.rs"]
mod local_file_commands;
mod local_file_move_tasks;
mod local_file_recycle_tasks;
mod local_file_runtime;
mod local_server_capability;
mod media_source;
mod mod_store;
mod mod_store_installation_runtime;
mod mod_store_owned_archive;
mod mod_store_review_workbench;
mod mode;
mod module_llm_workbench;
mod module_local_file_media;
mod multimedia_store;
mod network_addresses;
mod notebook;
mod notebook_source;
mod page_capture;
mod personal_conversation_commands;
mod personal_device_trust_runtime;
mod personal_device_trust_store;
mod personal_identity_link;
mod personal_identity_link_store;
mod personal_pixel_room;
mod personal_tls_material;
mod pixel_ai_appearance_cache;
mod pixel_room_map_commands;
mod planning;
mod postgres;
mod private_tool_host;
mod private_tool_measurements;
mod private_tool_runtime;
mod conversation_html;
mod private_tool_worker_assets;
mod remote_capability_adapter;
mod remote_capability_commands;
mod remote_component_file_assets;
mod remote_component_instances;
mod remote_component_ports;
mod remote_component_task_scope;
mod remote_human_display_cache;
mod resource;
mod resource_control_plane;
mod resource_database_query_runtime;
mod resource_index_commands;
mod resource_index_executor;
mod resource_index_sources;
mod resource_manager;
mod resource_mutation;
mod resource_parsing;
mod resource_save;
mod resource_stage1_direct_runtime;
mod resource_stage1_tool_gateway;
mod resource_stage2_direct_runtime;
mod resource_stage2_tool_gateway;
mod resource_stage3_classification_runtime;
mod resource_stage3_knowledge_runtime;
mod resource_stage3_ocr_checkpoint;
mod resource_standard_tasks;
mod resource_tools;
mod resource_use;
mod resource_workbench_cancel_runtime;
mod server_account_credentials;
mod server_appearance_placement;
mod server_authorization_commands;
mod server_health;
mod server_init;
mod server_pixel_room_appearance;
mod server_pixel_room_presence;
mod server_runtime_binding;
mod server_runtime_material;
mod standard_guidance;
mod standard_tasks;
mod startup_diagnostics;
mod system_job_status;
mod system_observation;
#[cfg(feature = "temporary-auth-bypass")]
mod temporary_auth_bypass;
mod terminal;
mod version_maintenance;
mod dependencies;
mod desktop_update;
mod vision_poll;
mod vision_utility;
mod visual_assets;
mod voice_wake;
mod vrm3d;
mod webview2;
mod windows_firewall;
mod workbench_assets;
mod workbench_gateway;
mod workbench_timeline;
mod workbench_tools;
mod workspace_catalog;
mod workspace_connections;
mod workspace_directory;
mod workspace_page;
mod xingshi_backup_reader;
mod xingshi_formal;
mod xingshi_migration;
mod xingshi_migration_admission;
#[cfg(windows)]
mod xingshi_migration_broker;
mod xingshi_migration_package;
mod xingshi_migration_workspace;
mod xingshi_notice;
mod xingshi_recovery;
mod xingshi_repair;
mod xingshi_review;
mod xingshi_tables;
mod xingshi_task_boundary;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use annotation_store::DesktopAnnotationStoreState;
use auth::{DesktopIdentityState, read_and_remove_dev_passphrase_file};
use base64ct::{Base64, Encoding};
use beichen::{BeichenConversationRunInput, DesktopBeichenState, DesktopOutboundNotification};
use browser::{BROWSER_RUNTIME_CHANGED_CHANNEL, DesktopBrowserState};
use capability_registry::DesktopCapabilityRegistryState;
use component_commands::ComponentCommandPublisher;
use component_host::DesktopComponentState;
use component_llm_workbench::{
    DesktopComponentLlmWorkbenchState, component_llm_workbench_task_cancel,
    component_llm_workbench_task_get, component_llm_workbench_task_list,
    component_llm_workbench_delivered_image_read,
    component_llm_workbench_task_submit, component_llm_workbench_terminal_report_ack,
    component_llm_workbench_terminal_report_pull,
};
use component_tools::ComponentPatchPublisher;
use component_user_data::{
    DesktopComponentUserDataState, component_user_data_atomic_replace, component_user_data_delete,
    component_user_data_list, component_user_data_read,
};
use desktop_startup_progress::{Stage as StartupStage, Status as StartupStatus};
use diagnostics::DesktopDiagnosticsState;
use diagnostics::support_log::{LifecycleOperation, SchedulerOperation, SchedulerOutcome};
use file_picker::DesktopFilePickerState;
use frontend_smoke::{FrontendSmokeStage, mark_frontend_smoke_stage};
use hourly_weather::{
    DesktopHourlyWeatherState, HourlyWeatherCurrent, HourlyWeatherCurrentRequest,
};
use interconnect_network::DesktopInterconnectNetworkState;
use interconnect_runtime::DesktopInterconnectState;
use ipc::{DesktopBootstrapHealth, DesktopBootstrapHealthRequest, DesktopRuntimeState};
use layout::DesktopLayoutState;
use lifecycle::DesktopLifecycleState;
use live2d::DesktopLive2dState;
use llm_workbench::{
    DesktopLlmWorkbenchState, LlmWorkbenchControlApplyPayload, LlmWorkbenchControlSnapshotPayload,
    LlmWorkbenchProviderApplyPayload, LlmWorkbenchProviderTestPayload, LlmWorkbenchTaskGetPayload, LlmWorkbenchTaskListPayload,
    LlmWorkbenchTaskTranscriptPayload, LlmWorkbenchWebManagementApplyPayload,
};
use media_source::DesktopMediaSourceState;
use mode::DesktopModeState;
use postgres::DesktopPostgresState;
use resource::DesktopResourceState;
use resource_manager::DesktopResourceManagerState;
use server_health::DesktopServerHealthState;
use server_init::DesktopServerInitializationState;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Emitter, Manager, State, Url, WindowEvent};
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_dialog::DialogExt;
use visual_assets::DesktopVisualAssetState;
use windows_firewall::DesktopWindowsFirewallState;
use workbench_assets::{
    DesktopWorkbenchAssetState, component_file_picker_prepare_asset_reference,
    workbench_asset_protocol,
};
use workbench_tools::WorkbenchToolService;
use workspace_directory::DesktopWorkspaceState;
use xingshi_review::DesktopKnowledgeReviewState;
use yichen_contracts::FilePreview;
use yichen_contracts::FileReadChunk;
use yichen_contracts::YichenDiagnosticCode;
use yichen_contracts::{
    BEICHEN_CONVERSATION_EVENT, BeichenConversationAccepted,
    BeichenConversationAttachmentDiscardRequest, BeichenConversationAttachmentDiscardResult,
    BeichenConversationAttachmentFavoriteRequest, BeichenConversationAttachmentFavoriteResult,
    BeichenConversationAttachmentPreviewOpenRequest,
    BeichenConversationAttachmentPreviewOpenResult,
    BeichenConversationAttachmentPreviewReleaseRequest,
    BeichenConversationAttachmentPreviewReleaseResult, BeichenConversationAttachmentSaveAsRequest,
    BeichenConversationAttachmentSaveAsResult, BeichenConversationAttachmentSaveAsStatus,
    BeichenConversationAttachmentStageRequest, BeichenConversationAttachmentStageResult,
    BeichenConversationCancelRequest, BeichenConversationCancelResult,
    BeichenConversationHistoryListRequest, BeichenConversationHistoryListResult,
    BeichenConversationHistoryMessagesRequest, BeichenConversationHistoryMessagesResult,
    BeichenConversationInteraction, BeichenConversationInteractionKind,
    BeichenConversationProgress, BeichenConversationProgressKind, BeichenConversationProgressState,
    BeichenConversationReasoning, BeichenConversationSendRequest,
    BeichenConversationTerminalAckRequest, BeichenConversationTerminalAckResult,
    BeichenConversationTerminalDelivery, BeichenConversationTerminalPullRequest,
    BeichenConversationTerminalPullResult, BeichenConversationUpdate,
    BeichenConversationUpdateKind, BeichenConversationVoiceStageRequest,
    BeichenConversationVoiceStageResult, BeichenFrontendEmbedInfo, BeichenFrontendEmbedInfoRequest,
    BeichenLlmRoleStatus, BeichenLlmRoleStatusRequest, BeichenRestartMode, BeichenRestartRequest,
    BeichenRestartResult, EventEnvelope, LlmWorkbenchOcrPolicyUpdateRequest,
    LlmWorkbenchOcrSettingsUpdateRequest, SidecarStreamEventKind, TraceContext,
};
use yichen_contracts::{
    BrowserBlockedPopupNotice, BrowserCloseRequest, BrowserCreateRequest,
    BrowserExecutionReconcileRequest, BrowserExecutionReconcileResult, BrowserNavigateRequest,
    BrowserPopupBlockedRequest, BrowserRefreshRequest, BrowserRestoreRequest,
    BrowserRuntimeSnapshot, BrowserSnapshotRequest, BrowserSurfaceActionResult,
    BrowserSurfaceReleaseRequest, BrowserSurfaceSyncRequest, BrowserSurfaceUnloadRequest,
};
use yichen_contracts::{
    COMPONENT_CONTENT_PATCH_EVENT, COMPONENT_INSTANCE_COMMAND_EVENT, ComponentCatalogRequest,
    ComponentCatalogSnapshot, ComponentContentGetRequest, ComponentContentPatchRejectRequest,
    ComponentContentPublishRequest, ComponentContentState, ComponentInstanceCommandAckRequest,
    ComponentInstanceCommandAckResult, ComponentInstanceCommandPullRequest,
    ComponentInstanceCommandPullResult, ComponentInstanceControlRequest,
    ComponentInstanceControlResult, ComponentInstanceCreateRequest, ComponentInstanceCreateResult,
    ComponentInstanceListRequest, ComponentInstanceListResult,
    ComponentInstanceMetadataUpdateRequest, ComponentInstanceMetadataUpdateResult,
    ComponentInstanceStatusGetRequest, ComponentInstanceStatusPublishRequest,
    ComponentViewActivateRequest, ComponentViewBinding, ComponentViewReleaseRequest,
    InstanceRuntimeEntry,
};
use yichen_contracts::{
    CollectionQueryRequest, CollectionQueryResult, XingshiNodeExecutionRequest,
    XingshiNodeExecutionResult,
};
use yichen_contracts::{
    CommandEnvelope, CommandOutcome, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope,
    ErrorSeverity, Retryability, SafeValue,
};
use yichen_contracts::{
    ConfirmedResourceBoundary, ResourceBoundaryConfirmRequest, ResourceBoundaryPreview,
    ResourceBoundaryPreviewRequest, ResourceIndexAuthorizationBatch,
    ResourceIndexAuthorizationConfirmRequest, ResourceIndexAuthorizationPlan,
    ResourceIndexAuthorizationPlanRequest, ResourceOpenLocalLocationRequest,
    ResourceOpenLocalLocationResult, ResourcePreviewRequest, ResourceTextParseRunRequest,
    ResourceTextParseRunResult,
};
use yichen_contracts::{
    DesktopAutostartChangeRequest, DesktopAutostartStatus, DesktopAutostartStatusRequest,
    DesktopCloseBehavior, DesktopCloseDecisionRequest,
    DesktopCloseDecisionResult, DesktopClosePreference, DesktopClosePreferenceChangeRequest,
    DesktopClosePreferenceStatusRequest, DesktopExitConfirmRequest, DesktopExitConfirmResult,
    DesktopExitPlan, DesktopExitPlanRequest,
};
use yichen_contracts::{
    DesktopLayoutInstanceProjectionRemoveRequest, DesktopLayoutLoadRequest,
    DesktopLayoutSaveRequest, DesktopLayoutSnapshot,
};
use yichen_contracts::{
    IdentityAuthResult, IdentityAuthStatus, IdentityAuthStatusRequest,
    IdentityBackupConfirmRequest, IdentityCreateRequest, IdentityImportRequest,
    IdentityLoginRequest, IdentityLogoutRequest,
};
use yichen_contracts::{
    InterconnectNetworkSettings, InterconnectNetworkSettingsRequest,
    InterconnectNetworkSettingsUpdateRequest, PersonalDeviceApplicationDecisionRequest,
    PersonalDeviceTrustSnapshot, PersonalDeviceTrustSnapshotRequest, PersonalHostingSetRequest,
    PersonalJoinPasswordDisableRequest, PersonalJoinPasswordSetRequest,
    PersonalTrustedDeviceRevokeRequest, ServerApplicationReviewRequest,
    ServerContentAvailabilitySetRequest, ServerControlSnapshot, ServerControlSnapshotRequest,
    ServerForumControlCreateBoardRequest, ServerForumControlCreateTagRequest,
    ServerForumControlMergeBoardRequest, ServerForumControlSetBoardRolesRequest,
    ServerForumControlSnapshot, ServerForumControlSnapshotRequest,
    ServerJoinPasswordDisableRequest, ServerJoinPasswordSetRequest,
    ServerListenerEnabledSetRequest, ServerMemberDeviceRevokeRequest, ServerMemberRoleSetRequest,
    ServerMemberStatusSetRequest, ServerRegistrationPolicySetRequest, ServerRolesSetRequest,
    WorkspaceForgetRequest, WorkspaceInterconnectSnapshot, WorkspaceInterconnectSnapshotRequest,
    WorkspaceJoinRequest, WorkspaceLocalAliasSetRequest, WorkspaceReconnectRequest,
    WorkspaceServerJoinPrepareRequest, WorkspaceServerJoinPrepareResult,
};
use yichen_contracts::{JobControlRequest, JobListRequest, JobListResult, JobRecord};
use yichen_contracts::{
    LocalServerWorkspacePageRequest, WorkspaceListRequest, WorkspaceListResult,
    WorkspacePageDeclaration, WorkspacePageRequest, WorkspaceRemoteCapabilityInvokeRequest,
    WorkspaceRemoteCapabilityInvokeResult, WorkspaceRemoteResourceRequest,
    WorkspaceRemoteResourceResult, WorkspaceSwitchRequest,
};
use yichen_contracts::{
    MediaSourceKind, MediaSourceOpenRequest, MediaSourceOpenResult, MediaSourceReleaseRequest,
    MediaSourceReleaseResult, NetworkMediaSourceOpenRequest, NetworkMediaSourceOpenResult,
};
use yichen_contracts::{
    ModInstallHandbookListRequest, ModInstallHandbookListResult, ModInstallPlanDraft,
    ModInstallPlanDraftRequest, ModOfficialRepositoryHealthRequest,
    ModOfficialRepositoryHealthResult, ModPendingListRequest, ModPendingListResult,
    ModRepositoryDownloadRequest, ModRepositoryDownloadResult, ModRepositoryPackageListRequest,
    ModRepositoryPackageListResult,
};
use yichen_contracts::{
    RESOURCE_MANAGER_KNOWLEDGE_ENTRIES_LIST_OPERATION, RESOURCE_MANAGER_KNOWLEDGE_SEARCH_OPERATION,
    RESOURCE_MANAGER_KNOWLEDGE_SLICE_PAGE_OPERATION, XingshiKnowledgeMaterialEntryInput,
    XingshiKnowledgeMaterialEntryListRequest, XingshiKnowledgeMaterialEntryListResult,
    XingshiKnowledgeMaterialSliceEntry, XingshiKnowledgeMaterialSlicePageRequest,
    XingshiKnowledgeMaterialSlicePageResult, XingshiKnowledgeReviewBatchResult,
    XingshiKnowledgeReviewConfirmRequest, XingshiKnowledgeReviewPlan,
    XingshiKnowledgeReviewPlanRequest, XingshiKnowledgeSearchRequest, XingshiKnowledgeSearchResult,
};
use yichen_contracts::{
    RuntimeModeChangeRequest, RuntimeModeChangeResult, RuntimeModeStatus, RuntimeModeStatusRequest,
};
use yichen_contracts::{
    ServerInitializationReadiness, ServerInitializationReadinessRequest,
    ServerInitializationStartRequest, ServerInitializationStartResult,
};
use yichen_contracts::{
    SystemFilePickerEnumerateRequest, SystemFilePickerEnumerateResult, SystemFilePickerReadRequest,
    SystemFilePickerRegisterRequest, SystemFilePickerReleaseRequest, SystemFilePickerReleaseResult,
    SystemFilePickerRenewRequest, SystemFilePickerRenewResult, SystemFilePickerSelection,
    SystemSaveFileCommandRequest, SystemSaveFileFailure, SystemSaveFileResult,
};
use yichen_contracts::{SystemResourceSnapshot, SystemResourceSnapshotRequest};
use yichen_contracts::{
    WindowsFirewallServiceEnabledSetRequest, WindowsFirewallStatus, WindowsFirewallStatusRequest,
};
use yichen_contracts::{
    YichenCapabilityExposureUpdateRequest, YichenCapabilityPromptPreview,
    YichenCapabilityRegistryRefreshRequest, YichenCapabilityRegistrySnapshot,
    YichenCapabilityRegistrySnapshotRequest,
};
use yichen_platform_windows::WindowsSystemResourceSampler;
use yichen_resource::{
    PostgresResourceIdentityStore, ResourceDatabaseAuthorityError,
    ResourceDatabaseAuthorityErrorKind, read_resource_database_published_document,
};
use yichen_runtime::{DataDirectory, DataRootLayout};
use yichen_transfer::{ConversationAttachmentStore, TransferErrorKind};

const BEICHEN_CONVERSATION_SEND_COMMAND: &str = "beichen.conversation_send";
const BEICHEN_CONVERSATION_CANCEL_COMMAND: &str = "beichen.conversation_cancel";
const BEICHEN_CONVERSATION_HISTORY_LIST_COMMAND: &str = "beichen.conversation_history_list";
const BEICHEN_CONVERSATION_HISTORY_MESSAGES_COMMAND: &str = "beichen.conversation_history_messages";
const BEICHEN_CONVERSATION_ATTACHMENT_STAGE_COMMAND: &str = "beichen.conversation_attachment_stage";
const BEICHEN_CONVERSATION_VOICE_STAGE_COMMAND: &str = "beichen.conversation_voice_stage";
const BEICHEN_CONVERSATION_SCREEN_CAPTURE_STAGE_COMMAND: &str =
    "beichen.conversation_screen_capture_stage";
const VISION_CONTROL_TARGETS_LIST_COMMAND: &str = "beichen.vision_control_targets_list";
const VISION_CONTROL_TARGET_VALIDATE_COMMAND: &str = "beichen.vision_control_target_validate";
const VISION_CONTROL_TARGET_ID_MAX_BYTES: usize = 256;
const VISION_CONTROL_TARGETS_MAX_OUTPUT_BYTES: usize = 1_048_576;

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BeichenVisionControlTargetsListPayload {}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BeichenVisionControlTargetValidatePayload {
    target_kind: String,
    target_id: String,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct BeichenVisionControlTargetBounds {
    x: i64,
    y: i64,
    width: i64,
    height: i64,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct BeichenVisionControlCaptureTarget {
    kind: String,
    target_id: String,
    label: String,
    bounds: BeichenVisionControlTargetBounds,
    #[serde(skip_serializing_if = "Option::is_none")]
    primary: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    process_id: Option<u32>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct BeichenVisionControlTargetCatalog {
    displays: Vec<BeichenVisionControlCaptureTarget>,
    windows: Vec<BeichenVisionControlCaptureTarget>,
}

#[derive(Debug, serde::Serialize)]
struct BeichenVisionControlTargetValidateResult {
    kind: String,
    target_id: String,
    available: bool,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BeichenConversationScreenCaptureStagePayload {
    resolution: String,
    #[serde(default = "default_vision_control_target_kind")]
    target_kind: String,
    #[serde(default)]
    target_id: Option<String>,
    poll: Option<vision_poll::VisionPollStageBinding>,
}

const VISION_CONTROL_CACHE_CAPTURE_COMMAND: &str = "beichen.vision_control_cache_capture";
const VISION_CONTROL_CACHE_MAX_FILES: u32 = 10;

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BeichenVisionControlCacheCapturePayload {
    resolution: String,
    purpose: String,
    max_files: u32,
    cleanup_count: u32,
    #[serde(default = "default_vision_control_target_kind")]
    target_kind: String,
    #[serde(default)]
    target_id: Option<String>,
}

#[derive(Debug, serde::Serialize)]
struct BeichenVisionControlCacheCaptureResult {
    ok: bool,
}
const BEICHEN_CONVERSATION_ATTACHMENT_SAVE_AS_COMMAND: &str =
    "beichen.conversation_attachment_save_as";
const BEICHEN_CONVERSATION_ATTACHMENT_DISCARD_COMMAND: &str =
    "beichen.conversation_attachment_discard";
const BEICHEN_CONVERSATION_ATTACHMENT_FAVORITE_COMMAND: &str =
    "beichen.conversation_attachment_favorite";
const BEICHEN_CONVERSATION_ATTACHMENT_PREVIEW_OPEN_COMMAND: &str =
    "beichen.conversation_attachment_preview_open";
const BEICHEN_CONVERSATION_ATTACHMENT_PREVIEW_RELEASE_COMMAND: &str =
    "beichen.conversation_attachment_preview_release";
const BEICHEN_CONVERSATION_CHANNEL: &str = "beichen:conversation-update";
const BEICHEN_OUTBOUND_NOTIFICATION_EVENT: &str = "beichen.outbound_notification";
const BEICHEN_OUTBOUND_NOTIFICATION_CHANNEL: &str = "beichen:outbound-notification";
const BEICHEN_CONVERSATION_TERMINAL_WAKE_EVENT: &str = "beichen.conversation_terminal_wake";
const BEICHEN_CONVERSATION_TERMINAL_WAKE_CHANNEL: &str = "beichen:conversation-terminal-wake";
const BEICHEN_CONVERSATION_TERMINAL_PULL_COMMAND: &str = "beichen.conversation_terminal_pull";
const BEICHEN_CONVERSATION_TERMINAL_ACK_COMMAND: &str = "beichen.conversation_terminal_ack";
const BEICHEN_FRONTEND_EMBED_INFO_COMMAND: &str = "beichen.frontend_embed_info";
const BEICHEN_TERMINAL_SNAPSHOT_COMMAND: &str = "beichen.terminal_snapshot";
const BEICHEN_ACTIVE_SUBAGENTS_COMMAND: &str = "beichen.active_subagents";
const LLM_WORKBENCH_CONTROL_SNAPSHOT_COMMAND: &str = "llm.control.snapshot";
const LLM_WORKBENCH_CONTROL_APPLY_COMMAND: &str = "llm.control.apply";
const LLM_WORKBENCH_PROVIDER_SNAPSHOT_COMMAND: &str = "llm.management.providers.snapshot";
const LLM_WORKBENCH_PROVIDER_TEST_COMMAND: &str = "llm.management.providers.test";
const LLM_WORKBENCH_PROVIDER_APPLY_COMMAND: &str = "llm.management.providers.apply";
const LLM_WORKBENCH_MANAGED_CATALOG_SNAPSHOT_COMMAND: &str = "llm.management.catalog.snapshot";
const LLM_WORKBENCH_WEB_SNAPSHOT_COMMAND: &str = "llm.management.web.snapshot";
const LLM_WORKBENCH_WEB_APPLY_COMMAND: &str = "llm.management.web.apply";
const LLM_WORKBENCH_OCR_SETTINGS_GET_COMMAND: &str = "llm.ocr.settings.get";
const LLM_WORKBENCH_OCR_SETTINGS_UPDATE_COMMAND: &str = "llm.ocr.settings.update";
const LLM_WORKBENCH_OCR_CATALOG_COMMAND: &str = "llm.ocr.catalog";
const LLM_WORKBENCH_OCR_POLICY_UPDATE_COMMAND: &str = "llm.ocr.policy.update";
const LLM_WORKBENCH_TASK_LIST_COMMAND: &str = "llm.task.list";
const LLM_WORKBENCH_TASK_GET_COMMAND: &str = "llm.task.get";
const LLM_WORKBENCH_TASK_TRANSCRIPT_COMMAND: &str = "llm.task.transcript";
const LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE: &str = "llm.workbench.request_worker_unavailable";
const BEICHEN_RESTART_COMMAND: &str = "beichen.restart";
const BEICHEN_RUNTIME_STATUS_COMMAND: &str = "beichen.runtime_status";
const BEICHEN_REPAIR_CHANNEL_CONTROL_COMMAND: &str = "beichen.repair_channel_control";
const BEICHEN_LLM_ROLE_STATUS_COMMAND: &str = "beichen.llm_role_status";
const BEICHEN_REPAIR_CHANNEL_CONTROL_CONTRACT: &str = "beichen.repair-channel-control.v1";
const BEICHEN_REPAIR_CHANNEL_CONTROL_MAX_BYTES: usize = 16 * 1024;

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BeichenRuntimeStatusRequest {}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BeichenRepairChannelControlRequest {
    contract: String,
    command: String,
    channel: Option<BeichenRepairChannelSaveRequest>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BeichenRepairChannelSaveRequest {
    template_id: String,
    base_url: String,
    api_key: String,
    model_id: String,
    provider_model: String,
}

impl BeichenRepairChannelControlRequest {
    fn into_private_payload(self) -> Result<serde_json::Value, &'static str> {
        if self.contract != BEICHEN_REPAIR_CHANNEL_CONTROL_CONTRACT {
            return Err("beichen.repair_channel_request_invalid");
        }
        let mut payload = serde_json::Map::new();
        payload.insert(
            "contract".to_owned(),
            serde_json::Value::String(self.contract),
        );
        payload.insert(
            "command".to_owned(),
            serde_json::Value::String(self.command.clone()),
        );
        match (self.command.as_str(), self.channel) {
            ("catalog", None) => {}
            ("save", Some(channel)) if channel.is_valid() => {
                let mut channel_payload = serde_json::Map::new();
                channel_payload.insert(
                    "template_id".to_owned(),
                    serde_json::Value::String(channel.template_id),
                );
                channel_payload.insert(
                    "base_url".to_owned(),
                    serde_json::Value::String(channel.base_url),
                );
                channel_payload.insert(
                    "api_key".to_owned(),
                    serde_json::Value::String(channel.api_key),
                );
                channel_payload.insert(
                    "model_id".to_owned(),
                    serde_json::Value::String(channel.model_id),
                );
                channel_payload.insert(
                    "provider_model".to_owned(),
                    serde_json::Value::String(channel.provider_model),
                );
                payload.insert(
                    "channel".to_owned(),
                    serde_json::Value::Object(channel_payload),
                );
            }
            _ => return Err("beichen.repair_channel_request_invalid"),
        }
        let payload = serde_json::Value::Object(payload);
        if serde_json::to_vec(&payload)
            .map_err(|_| "beichen.repair_channel_request_invalid")?
            .len()
            > BEICHEN_REPAIR_CHANNEL_CONTROL_MAX_BYTES
        {
            return Err("beichen.repair_channel_request_too_large");
        }
        Ok(payload)
    }
}

impl BeichenRepairChannelSaveRequest {
    fn is_valid(&self) -> bool {
        valid_repair_channel_field(&self.template_id, 128)
            && valid_repair_channel_base_url(&self.base_url)
            && self.api_key.len() <= 8_192
            && !self.api_key.chars().any(char::is_control)
            && valid_repair_channel_field(&self.model_id, 128)
            && valid_repair_channel_field(&self.provider_model, 256)
    }
}

fn valid_repair_channel_field(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && !value.chars().any(char::is_control)
}

fn valid_repair_channel_base_url(value: &str) -> bool {
    if !valid_repair_channel_field(value, 2_048) {
        return false;
    }
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn repair_channel_response_is_safe(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(object) => {
            !object.contains_key("api_key") && object.values().all(repair_channel_response_is_safe)
        }
        serde_json::Value::Array(values) => values.iter().all(repair_channel_response_is_safe),
        _ => true,
    }
}
#[tauri::command]
fn desktop_bootstrap_health(
    app: AppHandle,
    state: State<'_, DesktopRuntimeState>,
    request: CommandEnvelope<DesktopBootstrapHealthRequest>,
) -> Result<CommandResponseEnvelope<DesktopBootstrapHealth>, &'static str> {
    mark_frontend_smoke_stage(FrontendSmokeStage::Invoked);
    let exchange = state.handle_health(request)?;
    mark_frontend_smoke_stage(FrontendSmokeStage::Ready);
    if let Some(event) = exchange.event {
        app.emit_to("main", ipc::DESKTOP_RUNTIME_READY_CHANNEL, event)
            .map_err(|_| "desktop.event_delivery_failed")?;
    }
    Ok(exchange.response)
}

#[tauri::command]
async fn desktop_authenticated_startup_status(
    app: AppHandle,
    webview: tauri::Webview,
    identity: State<'_, DesktopIdentityState>,
    person_id: String,
) -> Result<Option<desktop_startup_progress::Snapshot>, &'static str> {
    if webview.label() != "main" {
        return Err("desktop.startup_scope_unavailable");
    }
    let scope = identity.try_authenticated_interconnect_scope()?
        .filter(|scope| scope.native.owner_person_id == person_id)
        .ok_or("desktop.startup_scope_unavailable")?;
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    let generation = coordinator.generation.load(std::sync::atomic::Ordering::Acquire);
    let mut snapshot = coordinator.startup_progress.snapshot(generation, &person_id);
    if let Some(snapshot) = snapshot.as_mut()
        && snapshot.stages[&StartupStage::Beichen] == StartupStatus::Unknown
    {
        snapshot.stages.insert(
            StartupStage::Beichen,
            published_beichen_startup_status(&app.state::<DesktopBeichenState>(), &person_id),
        );
    }
    let current = identity.try_authenticated_interconnect_scope()?;
    if !coordinator.is_current(generation) || !current.is_some_and(|current| {
        current.epoch == scope.epoch && current.native == scope.native && current.profile == scope.profile
    }) {
        return Err("desktop.startup_scope_unavailable");
    }
    Ok(snapshot)
}

#[tauri::command]
async fn notebook_native_command(
    app: AppHandle,
    request: CommandEnvelope<serde_json::Value>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    notebook::native_command(app, request).await
}

#[tauri::command]
async fn hourly_weather_current(
    identity: State<'_, DesktopIdentityState>,
    weather: State<'_, DesktopHourlyWeatherState>,
    request: CommandEnvelope<HourlyWeatherCurrentRequest>,
) -> Result<CommandResponseEnvelope<HourlyWeatherCurrent>, &'static str> {
    identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    weather.handle_current(request).await
}

#[tauri::command]
fn identity_auth_status(
    state: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<IdentityAuthStatusRequest>,
) -> Result<CommandResponseEnvelope<IdentityAuthStatus>, &'static str> {
    state.handle_status(request)
}

#[tauri::command]
async fn identity_create(
    app: AppHandle,
    request: CommandEnvelope<IdentityCreateRequest>,
) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || identity_create_blocking(&app, request))
        .await
        .map_err(|_| "identity.authentication_worker_unavailable")?
}

fn identity_create_blocking(
    app: &AppHandle,
    request: CommandEnvelope<IdentityCreateRequest>,
) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
    auth::validate_identity_request(&request, auth::IDENTITY_CREATE_COMMAND)?;
    let trace_id = request.trace.trace_id.clone();
    let state = app.state::<DesktopIdentityState>();
    let formal = app.state::<xingshi_formal::DesktopXingshiFormalState>();
    let transition = formal.begin_identity_transition(app, Duration::from_secs(5))?;
    if let Err(error) = app
        .state::<xingshi_recovery::DesktopXingshiRecoveryState>()
        .wait_for_verification_idle(Duration::from_secs(5))
    {
        finish_failed_identity_transition(app, transition, &trace_id);
        return Err(error);
    }
    let preparation = match state.prepare_create(request) {
        Ok(preparation) => preparation,
        Err(error) => {
            finish_failed_identity_transition(app, transition, &trace_id);
            return Err(error);
        }
    };
    complete_identity_auth_preparation(app, preparation, transition, &trace_id)
}

#[tauri::command]
async fn identity_import(
    app: AppHandle,
    request: CommandEnvelope<IdentityImportRequest>,
) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || identity_import_blocking(&app, request))
        .await
        .map_err(|_| "identity.authentication_worker_unavailable")?
}

fn identity_import_blocking(
    app: &AppHandle,
    request: CommandEnvelope<IdentityImportRequest>,
) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
    auth::validate_identity_request(&request, auth::IDENTITY_IMPORT_COMMAND)?;
    let trace_id = request.trace.trace_id.clone();
    let state = app.state::<DesktopIdentityState>();
    let formal = app.state::<xingshi_formal::DesktopXingshiFormalState>();
    let transition = formal.begin_identity_transition(app, Duration::from_secs(5))?;
    if let Err(error) = app
        .state::<xingshi_recovery::DesktopXingshiRecoveryState>()
        .wait_for_verification_idle(Duration::from_secs(5))
    {
        finish_failed_identity_transition(app, transition, &trace_id);
        return Err(error);
    }
    let preparation = match state.prepare_import(request) {
        Ok(preparation) => preparation,
        Err(error) => {
            finish_failed_identity_transition(app, transition, &trace_id);
            return Err(error);
        }
    };
    complete_identity_auth_preparation(app, preparation, transition, &trace_id)
}

#[tauri::command]
async fn identity_login(
    app: AppHandle,
    request: CommandEnvelope<IdentityLoginRequest>,
) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
    // Transition waits, KDF work and existing runtime shutdown belong on the
    // blocking pool, never the async continuation or UI dispatch thread.
    tauri::async_runtime::spawn_blocking(move || identity_login_blocking(&app, request))
        .await
        .map_err(|_| "identity.authentication_worker_unavailable")?
}

fn identity_login_blocking(
    app: &AppHandle,
    request: CommandEnvelope<IdentityLoginRequest>,
) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
    auth::validate_identity_request(&request, auth::IDENTITY_LOGIN_COMMAND)?;
    let trace_id = request.trace.trace_id.clone();
    let state = app.state::<DesktopIdentityState>();
    let formal = app.state::<xingshi_formal::DesktopXingshiFormalState>();
    let transition = formal.begin_identity_transition(app, Duration::from_secs(5))?;
    if let Err(error) = app
        .state::<xingshi_recovery::DesktopXingshiRecoveryState>()
        .wait_for_verification_idle(Duration::from_secs(5))
    {
        finish_failed_identity_transition(app, transition, &trace_id);
        return Err(error);
    }
    let preparation = match state.prepare_login(request) {
        Ok(preparation) => preparation,
        Err(error) => {
            finish_failed_identity_transition(app, transition, &trace_id);
            return Err(error);
        }
    };
    complete_identity_auth_preparation(app, preparation, transition, &trace_id)
}

fn complete_identity_auth_preparation(
    app: &AppHandle,
    preparation: auth::IdentityAuthPreparation,
    transition: xingshi_formal::XingshiIdentityTransitionToken,
    trace_id: &str,
) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
    let formal = app.state::<xingshi_formal::DesktopXingshiFormalState>();
    let candidate = match preparation {
        auth::IdentityAuthPreparation::Rejected(response) => {
            formal.finish_identity_transition(app, transition)?;
            return Ok(response);
        }
        auth::IdentityAuthPreparation::Prepared(candidate) => candidate,
    };
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    coordinator.advance_generation();
    if let Err(error) = coordinator.cleanup_identity_scopes(|person_id| {
        clear_identity_scoped_runtime_state(app, person_id, trace_id)
    }) {
        record_identity_cleanup_failure(app, trace_id, error);
        finish_failed_identity_transition(app, transition, trace_id);
        return Err("component.identity_cleanup_failed");
    }
    let identity = app.state::<DesktopIdentityState>();
    let publication = match identity.begin_publication(candidate) {
        Ok(publication) => publication,
        Err(error) => {
            record_identity_cleanup_failure(app, trace_id, error);
            finish_failed_identity_transition(app, transition, trace_id);
            return Err("identity.initialization_publication_failed");
        }
    };
    // All runtime cleanup is complete before this short lock can expose the new session.
    let response = match publication.finish(formal.finish_identity_transition(app, transition)) {
        Ok(response) => response,
        Err(error) => {
            record_identity_cleanup_failure(app, trace_id, error);
            return Err("identity.initialization_transition_failed");
        }
    };
    schedule_authenticated_runtime_warmup(app, &response);
    Ok(response)
}

fn finish_failed_identity_transition(
    app: &AppHandle,
    transition: xingshi_formal::XingshiIdentityTransitionToken,
    trace_id: &str,
) {
    if let Err(error) = app
        .state::<xingshi_formal::DesktopXingshiFormalState>()
        .finish_identity_transition(app, transition)
    {
        record_identity_cleanup_failure(app, trace_id, error);
    }
}

#[tauri::command]
fn identity_confirm_backup(
    app: AppHandle,
    state: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<IdentityBackupConfirmRequest>,
) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
    let response = state.handle_confirm_backup(request)?;
    schedule_authenticated_runtime_warmup(&app, &response);
    Ok(response)
}

#[tauri::command]
async fn identity_logout(
    app: AppHandle,
    request: CommandEnvelope<IdentityLogoutRequest>,
) -> Result<CommandResponseEnvelope<IdentityAuthStatus>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || identity_logout_blocking(&app, request))
        .await
        .map_err(|_| "identity.authentication_worker_unavailable")?
}

fn identity_logout_blocking(
    app: &AppHandle,
    request: CommandEnvelope<IdentityLogoutRequest>,
) -> Result<CommandResponseEnvelope<IdentityAuthStatus>, &'static str> {
    auth::validate_identity_request(&request, auth::IDENTITY_LOGOUT_COMMAND)?;
    let trace_id = request.trace.trace_id.clone();
    let state = app.state::<DesktopIdentityState>();
    let formal = app.state::<xingshi_formal::DesktopXingshiFormalState>();
    let transition = formal.begin_identity_transition(app, Duration::from_secs(5))?;
    if let Err(error) = app
        .state::<xingshi_recovery::DesktopXingshiRecoveryState>()
        .wait_for_verification_idle(Duration::from_secs(5))
    {
        finish_failed_identity_transition(app, transition, &trace_id);
        return Err(error);
    }
    let attempt = match state.revoke_for_logout(request) {
        Ok(attempt) => attempt,
        Err(error) => {
            finish_failed_identity_transition(app, transition, &trace_id);
            return Err(error);
        }
    };
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    coordinator.remember_cleanup_person(attempt.previous_person.as_deref());
    coordinator.advance_generation();
    let cleanup_result = coordinator.cleanup_identity_scopes(|person_id| {
        clear_identity_scoped_runtime_state(app, person_id, &attempt.trace_id)
    });
    if let Err(error) = cleanup_result {
        record_identity_cleanup_failure(app, &attempt.trace_id, error);
    }
    let finish_result = formal.finish_identity_transition(app, transition);
    if let Err(error) = finish_result {
        record_identity_cleanup_failure(app, &attempt.trace_id, error);
    }
    if let Err(error) = &attempt.response {
        record_identity_cleanup_failure(app, &attempt.trace_id, error);
    }
    revoked_identity_logout_result(attempt.response, cleanup_result, finish_result)
}

fn revoked_identity_logout_result<T>(
    response: Result<T, &'static str>,
    cleanup: Result<(), &'static str>,
    finish: Result<(), &'static str>,
) -> Result<T, &'static str> {
    // Only the caller that has already revoked its session uses this code.
    // The original causes remain correlated in native diagnostics.
    if cleanup.is_err() || finish.is_err() || response.is_err() {
        return Err("identity.logout_recovery_required");
    }
    response
}

#[tauri::command]
fn system_file_picker_register(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    file_picker: State<'_, DesktopFilePickerState>,
    request: CommandEnvelope<SystemFilePickerRegisterRequest>,
) -> Result<CommandResponseEnvelope<SystemFilePickerSelection>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let Some(component_scope) = request.payload.component_scope.clone() else {
        let Some(scope) = identity.authenticated_interconnect_scope()? else {
            return file_picker.handle_register(request, person_id.as_deref());
        };
        identity.check_interconnect_scope(&scope)?;
        let response = file_picker.handle_register(request, Some(&scope.native.owner_person_id))?;
        identity.check_interconnect_scope(&scope)?;
        if let yichen_contracts::CommandOutcome::Succeeded { data } = &response.outcome {
            file_picker.bind_native_selection_epoch(
                data,
                &scope.native.owner_person_id,
                &scope.epoch,
            )?;
        }
        identity.check_interconnect_scope(&scope)?;
        return Ok(response);
    };
    let person_id = person_id.ok_or("identity.authentication_required")?;
    let features = picker_selection_features(&components, &component_scope, &person_id, &request)?;
    components.with_authorized_standard_tool_scope(
        &component_scope.component_id,
        &component_scope.instance_id,
        &person_id,
        "yichen.system_file_picker",
        &features,
        || file_picker.handle_register(request, Some(&person_id)),
    )
}

#[tauri::command]
async fn system_file_picker_save_file(
    app: AppHandle,
    window: tauri::Window,
    request: CommandEnvelope<SystemSaveFileCommandRequest>,
) -> Result<CommandResponseEnvelope<SystemSaveFileResult>, &'static str> {
    #[cfg(windows)]
    let scope = app.state::<DesktopIdentityState>().try_authenticated_interconnect_scope()?;
    tauri::async_runtime::spawn_blocking(move || system_file_picker_save_file_blocking(
        &app, &window, request,
        #[cfg(windows)]
        scope,
    )).await.map_err(|_| "file_picker.effect_uncertain")?
}

fn system_file_picker_save_file_blocking(
    app: &AppHandle,
    window: &tauri::Window,
    request: CommandEnvelope<SystemSaveFileCommandRequest>,
    #[cfg(windows)] scope: Option<auth::AuthenticatedInterconnectScope>,
) -> Result<CommandResponseEnvelope<SystemSaveFileResult>, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let components = app.state::<DesktopComponentState>();
    let file_picker = app.state::<DesktopFilePickerState>();
    let component_scope = request.payload.component_scope.clone();
    let select = |payload: &yichen_contracts::SystemSaveFileRequest| {
        let extension = payload.format.as_str();
        app.dialog().file().set_parent(window).set_title("Save As")
            .set_file_name(file_picker::suggested_save_name(payload))
            .add_filter(extension.to_ascii_uppercase(), &[extension])
            .blocking_save_file().map(|value| value.into_path().map_err(|_| SystemSaveFileFailure::TargetInvalid))
            .transpose()
    };
    #[cfg(windows)]
    {
        use file_picker::NativeLocalSaveAuthority;
        if component_scope.is_some() && scope.is_none() { return Err("identity.authentication_required"); }
        let authority = scope.as_ref().map(|scope| match component_scope.as_ref() {
            Some(component) => NativeLocalSaveAuthority::component(&identity, scope, &components, component),
            None => NativeLocalSaveAuthority::personal(&identity, scope),
        });
        file_picker.handle_native_save_file(request, window, authority, select)
    }
    #[cfg(not(windows))]
    {
        let person_id = identity.authenticated_person_id()?;
        let operation = || file_picker.handle_save_file(request, person_id.as_deref(), select);
        let Some(component_scope) = component_scope else { return operation(); };
        components.with_authorized_standard_tool_scope(
            &component_scope.component_id, &component_scope.instance_id,
            person_id.as_deref().ok_or("identity.authentication_required")?,
            "yichen.system_file_picker", &["file_picker.save_destination"], operation,
        )
    }
}

#[tauri::command]
fn system_file_picker_save_resource_file(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    saves: State<'_, resource_save::DesktopResourceSaveState>,
    request: CommandEnvelope<SystemSaveFileCommandRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::SystemResourceSaveResult>, &'static str> {
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let Some(scope) = request.payload.component_scope.clone() else {
        return saves.save(request, &person_id);
    };
    components.with_authorized_standard_tool_scope(
        &scope.component_id,
        &scope.instance_id,
        &person_id,
        "yichen.system_file_picker",
        &["file_picker.save_resource_data"],
        || saves.save(request, &person_id),
    )
}

#[tauri::command]
fn system_file_picker_read(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    file_picker: State<'_, DesktopFilePickerState>,
    request: CommandEnvelope<SystemFilePickerReadRequest>,
) -> Result<CommandResponseEnvelope<FileReadChunk>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let Some(component_scope) = request.payload.component_scope.clone() else {
        return file_picker.handle_read(request, person_id.as_deref());
    };
    let person_id = person_id.ok_or("identity.authentication_required")?;
    components.with_authorized_standard_tool_scope(
        &component_scope.component_id,
        &component_scope.instance_id,
        &person_id,
        "yichen.system_file_picker",
        &["file_picker.read_bytes"],
        || file_picker.handle_read(request, Some(&person_id)),
    )
}

#[tauri::command]
fn system_file_picker_enumerate(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    file_picker: State<'_, DesktopFilePickerState>,
    request: CommandEnvelope<SystemFilePickerEnumerateRequest>,
) -> Result<CommandResponseEnvelope<SystemFilePickerEnumerateResult>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let Some(component_scope) = request.payload.component_scope.clone() else {
        return file_picker.handle_enumerate(request, person_id.as_deref());
    };
    let person_id = person_id.ok_or("identity.authentication_required")?;
    components.with_authorized_standard_tool_scope(
        &component_scope.component_id,
        &component_scope.instance_id,
        &person_id,
        "yichen.system_file_picker",
        &["file_picker.enumerate"],
        || file_picker.handle_enumerate(request, Some(&person_id)),
    )
}

#[tauri::command]
fn system_file_picker_release(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    file_picker: State<'_, DesktopFilePickerState>,
    request: CommandEnvelope<SystemFilePickerReleaseRequest>,
) -> Result<CommandResponseEnvelope<SystemFilePickerReleaseResult>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let Some(component_scope) = request.payload.component_scope.clone() else {
        return file_picker.handle_release(request, person_id.as_deref());
    };
    let person_id = person_id.ok_or("identity.authentication_required")?;
    components.with_authorized_standard_tool_scope(
        &component_scope.component_id,
        &component_scope.instance_id,
        &person_id,
        "yichen.system_file_picker",
        &["file_picker.release"],
        || file_picker.handle_release(request, Some(&person_id)),
    )
}

#[tauri::command]
fn system_file_picker_renew(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    file_picker: State<'_, DesktopFilePickerState>,
    request: CommandEnvelope<SystemFilePickerRenewRequest>,
) -> Result<CommandResponseEnvelope<SystemFilePickerRenewResult>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let Some(component_scope) = request.payload.component_scope.clone() else {
        return file_picker.handle_renew(request, person_id.as_deref());
    };
    let person_id = person_id.ok_or("identity.authentication_required")?;
    components.with_authorized_standard_tool_scope(
        &component_scope.component_id,
        &component_scope.instance_id,
        &person_id,
        "yichen.system_file_picker",
        &["file_picker.renew"],
        || file_picker.handle_renew(request, Some(&person_id)),
    )
}

fn picker_selection_features(
    components: &DesktopComponentState,
    component_scope: &yichen_contracts::SystemFilePickerComponentScope,
    person_id: &str,
    request: &CommandEnvelope<SystemFilePickerRegisterRequest>,
) -> Result<Vec<&'static str>, &'static str> {
    let broad_slice = "file_picker.files_and_directories";
    let mode_slice = match request.payload.request.mode {
        yichen_contracts::SystemFilePickerMode::Files => "file_picker.files",
        yichen_contracts::SystemFilePickerMode::Directories => "file_picker.directories",
    };
    let selection_slice = if components
        .with_authorized_standard_tool_scope(
            &component_scope.component_id,
            &component_scope.instance_id,
            person_id,
            "yichen.system_file_picker",
            &[broad_slice],
            || Ok(()),
        )
        .is_ok()
    {
        broad_slice
    } else {
        mode_slice
    };
    let mut features = vec![selection_slice];
    if request.payload.request.multiple {
        features.push("file_picker.multiple");
    }
    if request.payload.request.recursive {
        features.push("file_picker.recursive");
    }
    Ok(features)
}

fn authorize_any_standard_tool_scope(
    components: &DesktopComponentState,
    component_id: &str,
    instance_id: &str,
    person_id: &str,
    alternatives: &[(&str, &[&str])],
) -> Result<(), &'static str> {
    for (package_id, slices) in alternatives {
        if components
            .with_authorized_standard_tool_scope(
                component_id,
                instance_id,
                person_id,
                package_id,
                slices,
                || Ok(()),
            )
            .is_ok()
        {
            return Ok(());
        }
    }
    Err("component.standard_tool_scope_denied")
}

fn authorize_media_source_scope(
    components: &DesktopComponentState,
    component_id: &str,
    instance_id: &str,
    person_id: &str,
    kind: MediaSourceKind,
    source_kind: &str,
) -> Result<(), &'static str> {
    let media_slice = match kind {
        MediaSourceKind::Audio => "media.audio",
        MediaSourceKind::Video => "media.video",
    };
    let (video_source_slice, music_source_slice, media_source_slice) = match source_kind {
        "network" => (
            "video.source.network",
            "music.source.network",
            "media.source.network",
        ),
        _ => (
            "video.source.local",
            "music.source.local",
            "media.source.reference",
        ),
    };
    authorize_any_standard_tool_scope(
        components,
        component_id,
        instance_id,
        person_id,
        &[
            ("yichen.video", &["video.playback", video_source_slice]),
            ("yichen.music", &["music.playback", music_source_slice]),
            ("yichen.media_player", &[media_slice, media_source_slice]),
        ],
    )
}

fn authorize_media_release_scope(
    components: &DesktopComponentState,
    component_id: &str,
    instance_id: &str,
    person_id: &str,
) -> Result<(), &'static str> {
    authorize_any_standard_tool_scope(
        components,
        component_id,
        instance_id,
        person_id,
        &[
            ("yichen.video", &["video.playback"]),
            ("yichen.music", &["music.playback"]),
            (
                "yichen.media_player",
                &["media.lifecycle", "media.source.reference"],
            ),
        ],
    )
}

#[tauri::command]
async fn media_source_open(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    file_picker: State<'_, DesktopFilePickerState>,
    media_sources: State<'_, DesktopMediaSourceState>,
    request: CommandEnvelope<MediaSourceOpenRequest>,
) -> Result<CommandResponseEnvelope<MediaSourceOpenResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != media_source::MEDIA_SOURCE_OPEN_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "media_source.request_invalid")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    authorize_media_source_scope(
        &components,
        &request.payload.component_id,
        &request.payload.instance_id,
        &person_id,
        request.payload.kind,
        "local",
    )?;
    let prepared = {
        let now = ipc::unix_time_ms()?;
        if !file_picker.component_owns_reference(
            &request.payload.reference_id,
            &person_id,
            &request.payload.component_id,
            &request.payload.instance_id,
            now,
        )? {
            return Err("media_source.reference_scope_mismatch");
        }
        media_sources.prepare_open(&request.payload, &person_id, now)
    }?;
    let fingerprint_source = prepared.clone();
    let content_fingerprint =
        tauri::async_runtime::spawn_blocking(move || fingerprint_source.fingerprint())
            .await
            .map_err(|_| "media_source.fingerprint_unavailable")??;
    authorize_media_source_scope(
        &components,
        &request.payload.component_id,
        &request.payload.instance_id,
        &person_id,
        request.payload.kind,
        "local",
    )?;
    let result = {
        let now = ipc::unix_time_ms()?;
        if !file_picker.component_owns_reference(
            &request.payload.reference_id,
            &person_id,
            &request.payload.component_id,
            &request.payload.instance_id,
            now,
        )? {
            return Err("media_source.reference_scope_mismatch");
        }
        media_sources.open_prepared(
            &request.payload,
            &prepared,
            content_fingerprint,
            &person_id,
            now,
        )
    }?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
async fn media_source_open_local_file(
    app: tauri::AppHandle,
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    request: CommandEnvelope<yichen_contracts::LocalFileMediaSourceOpenRequest>,
) -> Result<CommandResponseEnvelope<MediaSourceOpenResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != media_source::MEDIA_SOURCE_OPEN_LOCAL_FILE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "media_source.request_invalid")?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let person_id = scope.native.owner_person_id.clone();
    authorize_media_source_scope(
        &components,
        &request.payload.component_id,
        &request.payload.instance_id,
        &person_id,
        request.payload.kind,
        "local",
    )?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let payload = request.payload.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let domain = local_file_runtime::captured_owner_domain(&app, &scope)
            .map_err(local_file_commands::error_code)?;
        let sources = app.state::<DesktopMediaSourceState>();
        let prepared = sources.prepare_local_file_open(
            &payload,
            domain,
            &person_id,
            ipc::unix_time_ms()?.max(1),
        )?;
        let authorize = || {
            authorize_media_source_scope(
                &app.state::<DesktopComponentState>(),
                &payload.component_id,
                &payload.instance_id,
                &person_id,
                payload.kind,
                "local",
            )
        };
        authorize()?;
        let result = sources.open_local_file_prepared(
            &payload,
            &prepared,
            &person_id,
            ipc::unix_time_ms()?.max(1),
        )?;
        if let Err(error) = authorize() {
            let _ = sources.release(
                &MediaSourceReleaseRequest {
                    component_id: payload.component_id.clone(),
                    instance_id: payload.instance_id.clone(),
                    source_id: result.source_id.clone(),
                },
                &person_id,
            );
            return Err(error);
        }
        Ok(result)
    })
    .await
    .map_err(|_| "media_source.worker_unavailable")??;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
async fn media_source_open_network(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    media_sources: State<'_, DesktopMediaSourceState>,
    request: CommandEnvelope<NetworkMediaSourceOpenRequest>,
) -> Result<CommandResponseEnvelope<NetworkMediaSourceOpenResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != media_source::MEDIA_SOURCE_OPEN_NETWORK_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "media_source.request_invalid")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    authorize_media_source_scope(
        &components,
        &request.payload.component_id,
        &request.payload.instance_id,
        &person_id,
        request.payload.kind,
        "network",
    )?;
    let token = {
        let now = ipc::unix_time_ms()?;
        media_sources.take_network_stream_token(&request.payload, &person_id, now)
    }?;
    let probe = media_sources.probe_network_source(&token).await?;
    authorize_media_source_scope(
        &components,
        &request.payload.component_id,
        &request.payload.instance_id,
        &person_id,
        request.payload.kind,
        "network",
    )?;
    let result = {
        let now = ipc::unix_time_ms()?;
        media_sources.open_network_prepared(&request.payload, &token, &probe, &person_id, now)
    }?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn media_source_release(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    media_sources: State<'_, DesktopMediaSourceState>,
    request: CommandEnvelope<MediaSourceReleaseRequest>,
) -> Result<CommandResponseEnvelope<MediaSourceReleaseResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != media_source::MEDIA_SOURCE_RELEASE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "media_source.request_invalid")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    authorize_media_release_scope(
        &components,
        &request.payload.component_id,
        &request.payload.instance_id,
        &person_id,
    )?;
    let result = media_sources.release(&request.payload, &person_id)?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
async fn video_danmaku_fetch(
    identity: State<'_, DesktopIdentityState>,
    app: tauri::AppHandle,
    cid: u64,
) -> Result<Vec<crate::external_platform::ExternalDanmakuCue>, &'static str> {
    let owner_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let platform = app.state::<crate::external_platform::ExternalPlatformServices>();
    platform
        .fetch_danmaku_cues(&owner_id, cid)
        .await
        .map_err(|error| error.code)
}

#[tauri::command]
fn annotation_store_list(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    annotations: State<'_, DesktopAnnotationStoreState>,
    request: CommandEnvelope<annotation_store::AnnotationScopeRequest>,
) -> Result<CommandResponseEnvelope<annotation_store::AnnotationPage>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let person_id = person_id
        .as_deref()
        .ok_or("identity.authentication_required")?;
    let component_id = request.payload.component_id.clone();
    let instance_id = request.payload.instance_id.clone();
    components.with_authorized_standard_tool_scope(
        &component_id,
        &instance_id,
        person_id,
        "yichen.annotation_store",
        &["annotation.records"],
        || annotations.handle_list(request, Some(person_id)),
    )
}

#[tauri::command]
fn annotation_store_upsert(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    annotations: State<'_, DesktopAnnotationStoreState>,
    request: CommandEnvelope<annotation_store::AnnotationMutationRequest>,
) -> Result<CommandResponseEnvelope<annotation_store::AnnotationRecord>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let person_id = person_id
        .as_deref()
        .ok_or("identity.authentication_required")?;
    let component_id = request.payload.component_id.clone();
    let instance_id = request.payload.instance_id.clone();
    components.with_authorized_standard_tool_scope(
        &component_id,
        &instance_id,
        person_id,
        "yichen.annotation_store",
        &["annotation.records", "annotation.cas"],
        || annotations.handle_upsert(request, Some(person_id)),
    )
}

#[tauri::command]
fn annotation_store_delete(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    annotations: State<'_, DesktopAnnotationStoreState>,
    request: CommandEnvelope<annotation_store::AnnotationDeleteRequest>,
) -> Result<CommandResponseEnvelope<annotation_store::AnnotationRecord>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let person_id = person_id
        .as_deref()
        .ok_or("identity.authentication_required")?;
    let component_id = request.payload.component_id.clone();
    let instance_id = request.payload.instance_id.clone();
    components.with_authorized_standard_tool_scope(
        &component_id,
        &instance_id,
        person_id,
        "yichen.annotation_store",
        &["annotation.records", "annotation.cas"],
        || annotations.handle_delete(request, Some(person_id)),
    )
}

#[tauri::command]
fn resource_boundary_preview(
    identity: State<'_, DesktopIdentityState>,
    resource: State<'_, DesktopResourceState>,
    request: CommandEnvelope<ResourceBoundaryPreviewRequest>,
) -> Result<CommandResponseEnvelope<ResourceBoundaryPreview>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    resource.handle_preview(request, person_id.as_deref())
}

#[tauri::command]
fn resource_boundary_confirm(
    identity: State<'_, DesktopIdentityState>,
    resource: State<'_, DesktopResourceState>,
    request: CommandEnvelope<ResourceBoundaryConfirmRequest>,
) -> Result<CommandResponseEnvelope<ConfirmedResourceBoundary>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    resource.handle_confirm(request, person_id.as_deref())
}

#[tauri::command]
fn xingshi_pending_knowledge_query(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    request: CommandEnvelope<CollectionQueryRequest>,
) -> Result<CommandResponseEnvelope<CollectionQueryResult>, &'static str> {
    let access = xingshi_formal::external_access::require_authenticated(&app)?;
    let workspace_id = identity.authenticated_workspace_id()?;
    let store = workspace_id
        .as_ref()
        .map(|_| postgres.xingshi_knowledge())
        .transpose()?;
    let result = xingshi_tables::query_pending(store.as_deref(), request, workspace_id.as_deref())?;
    access.recheck(&app)?;
    Ok(result)
}

#[tauri::command]
fn xingshi_knowledge_base_query(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    request: CommandEnvelope<CollectionQueryRequest>,
) -> Result<CommandResponseEnvelope<CollectionQueryResult>, &'static str> {
    let access = xingshi_formal::external_access::require_authenticated(&app)?;
    let workspace_id = identity.authenticated_workspace_id()?;
    let store = workspace_id
        .as_ref()
        .map(|_| postgres.xingshi_knowledge())
        .transpose()?;
    let result =
        xingshi_tables::query_knowledge(store.as_deref(), request, workspace_id.as_deref())?;
    access.recheck(&app)?;
    Ok(result)
}

#[tauri::command]
fn resource_manager_knowledge_entries_list(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<XingshiKnowledgeMaterialEntryListRequest>,
) -> Result<CommandResponseEnvelope<XingshiKnowledgeMaterialEntryListResult>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let workspace_id = identity.authenticated_workspace_id()?;
    let authenticated = person_id.as_ref().zip(workspace_id.as_ref());
    let store = authenticated
        .map(|_| postgres.xingshi_knowledge())
        .transpose()?;
    if request.command == RESOURCE_MANAGER_KNOWLEDGE_ENTRIES_LIST_OPERATION
        && request.validate().is_ok()
        && request.payload.validate().is_ok()
        && workspace_id.as_deref() == Some(request.payload.workspace_id.as_str())
        && authenticated.is_some()
    {
        let (person_id, workspace_id, store) = authenticated
            .zip(store.as_deref())
            .map(|((person_id, workspace_id), store)| (person_id, workspace_id, store))
            .ok_or("identity.authentication_required")?;
        let identities = postgres.resources()?;
        if let Err(error) = resource_database_query_runtime::refresh_database_query_cache(
            &identities,
            store,
            &diagnostics,
            person_id,
            workspace_id,
            &request.trace.trace_id,
        ) {
            return resource_database_query_runtime::failed_response(request, error);
        }
    }
    xingshi_tables::list_knowledge_material_entries(
        store.as_deref(),
        request,
        workspace_id.as_deref(),
    )
}

fn knowledge_slice_failed<T>(
    trace: TraceContext,
    command_id: String,
    code: &'static str,
    category: ErrorCategory,
    retryability: Retryability,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Warning,
        trace.trace_id.clone(),
    )
    .map_err(|_| "desktop.error_envelope_unavailable")?;
    CommandResponseEnvelope::failed(trace, command_id, error)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn knowledge_slice_authority_error_code(error: &ResourceDatabaseAuthorityError) -> &'static str {
    match error.kind() {
        ResourceDatabaseAuthorityErrorKind::CredentialUnavailable
        | ResourceDatabaseAuthorityErrorKind::ArtifactUnavailable => {
            "resource.database_index.credential_unavailable"
        }
        ResourceDatabaseAuthorityErrorKind::CredentialMismatch
        | ResourceDatabaseAuthorityErrorKind::FormalItemChanged => {
            "resource.database_index.knowledge_changed"
        }
        ResourceDatabaseAuthorityErrorKind::FormalItemMissing => {
            "resource.database_index.item_not_found"
        }
        ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid
        | ResourceDatabaseAuthorityErrorKind::SectionInvalid
        | ResourceDatabaseAuthorityErrorKind::DatabaseDocumentInvalid
        | ResourceDatabaseAuthorityErrorKind::ArtifactDigestMismatch => {
            "resource.database_index.document_invalid"
        }
        _ => "resource.database_index.slice_read_failed",
    }
}

fn knowledge_slice_preorder(
    entries: &[XingshiKnowledgeMaterialEntryInput],
) -> Result<Vec<&XingshiKnowledgeMaterialEntryInput>, &'static str> {
    let mut by_key = BTreeMap::new();
    for entry in entries {
        if by_key.insert(entry.node_key.as_str(), entry).is_some() {
            return Err("resource.database_index.slice_tree_invalid");
        }
    }

    let mut children: BTreeMap<Option<&str>, Vec<&XingshiKnowledgeMaterialEntryInput>> =
        BTreeMap::new();
    for entry in entries {
        if let Some(parent) = entry.parent_node_key.as_deref()
            && !by_key.contains_key(parent)
        {
            return Err("resource.database_index.slice_tree_invalid");
        }
        children
            .entry(entry.parent_node_key.as_deref())
            .or_default()
            .push(entry);
    }

    for siblings in children.values_mut() {
        siblings.sort_by_key(|entry| entry.ordinal);
        if siblings
            .windows(2)
            .any(|pair| pair[0].ordinal == pair[1].ordinal)
        {
            return Err("resource.database_index.slice_tree_invalid");
        }
    }

    let mut states = BTreeMap::<&str, u8>::new();
    let mut stack = Vec::<(&str, bool)>::new();
    if let Some(roots) = children.get(&None) {
        for entry in roots.iter().rev() {
            stack.push((entry.node_key.as_str(), false));
        }
    }
    let mut ordered = Vec::with_capacity(entries.len());
    while let Some((node_key, leaving)) = stack.pop() {
        if leaving {
            states.insert(node_key, 2);
            continue;
        }
        match states.get(node_key).copied() {
            Some(1) => return Err("resource.database_index.slice_tree_invalid"),
            Some(2) => continue,
            _ => {}
        }
        states.insert(node_key, 1);
        let entry = *by_key
            .get(node_key)
            .ok_or("resource.database_index.slice_tree_invalid")?;
        ordered.push(entry);
        stack.push((node_key, true));
        if let Some(children) = children.get(&Some(node_key)) {
            for child in children.iter().rev() {
                stack.push((child.node_key.as_str(), false));
            }
        }
    }
    if states.len() != entries.len() {
        return Err("resource.database_index.slice_tree_invalid");
    }

    Ok(ordered)
}

#[cfg(test)]
mod knowledge_slice_tests {
    use super::knowledge_slice_preorder;
    use yichen_contracts::XingshiKnowledgeMaterialEntryInput;

    fn entry(
        node_key: &str,
        parent_node_key: Option<&str>,
        ordinal: u64,
    ) -> XingshiKnowledgeMaterialEntryInput {
        XingshiKnowledgeMaterialEntryInput {
            node_key: node_key.to_owned(),
            parent_node_key: parent_node_key.map(str::to_owned),
            ordinal,
            node_type: "paragraph".to_owned(),
            title: node_key.to_owned(),
            content_text: format!("content-{node_key}"),
            summary: None,
            attributes: serde_json::json!({}),
            tags: Vec::new(),
            source_locator: serde_json::json!({}),
        }
    }

    #[test]
    fn preorder_keeps_sibling_ordinal_in_tree_order() {
        let entries = vec![
            entry("child-b", Some("root"), 2),
            entry("root", None, 1),
            entry("child-a", Some("root"), 1),
            entry("other-root", None, 2),
        ];
        let projected = knowledge_slice_preorder(&entries).expect("valid tree");
        assert_eq!(
            projected
                .iter()
                .map(|entry| entry.node_key.as_str())
                .collect::<Vec<_>>(),
            ["root", "child-a", "child-b", "other-root"]
        );
    }

    #[test]
    fn preorder_rejects_cycles_and_duplicate_sibling_ordinals() {
        assert!(
            knowledge_slice_preorder(&[entry("a", Some("b"), 1), entry("b", Some("a"), 1),])
                .is_err()
        );
        assert!(
            knowledge_slice_preorder(&[
                entry("root", None, 1),
                entry("a", Some("root"), 1),
                entry("b", Some("root"), 1),
            ])
            .is_err()
        );
    }
}

#[tauri::command]
fn resource_manager_knowledge_slice_page(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    request: CommandEnvelope<XingshiKnowledgeMaterialSlicePageRequest>,
) -> Result<CommandResponseEnvelope<XingshiKnowledgeMaterialSlicePageResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != RESOURCE_MANAGER_KNOWLEDGE_SLICE_PAGE_OPERATION {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "resource.database_index.slice_request_invalid")?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let person_id = identity.authenticated_person_id()?;
    let workspace_id = identity.authenticated_workspace_id()?;
    let (Some(person_id), Some(workspace_id)) = (person_id, workspace_id) else {
        return knowledge_slice_failed(
            trace,
            request.command_id,
            "identity.authentication_required",
            ErrorCategory::Authentication,
            Retryability::AfterCondition,
        );
    };
    if request.payload.workspace_id != workspace_id {
        return knowledge_slice_failed(
            trace,
            request.command_id,
            "xingshi.query_scope_mismatch",
            ErrorCategory::Authorization,
            Retryability::Never,
        );
    }

    let identities = postgres.resources()?;
    let catalog = identities
        .load_catalog(&person_id)
        .map_err(|_| "resource.catalog_unavailable")?
        .ok_or("resource.catalog_unavailable")?;
    let resource = catalog
        .resources
        .iter()
        .find(|resource| resource.resource_id == request.payload.resource_id)
        .ok_or("resource.database_index.resource_not_found")?;
    if !resource
        .items
        .iter()
        .any(|item| item.item_id == request.payload.item_id)
    {
        return Err("resource.database_index.item_not_found");
    }

    let published = match read_resource_database_published_document(
        Path::new(&resource.credential_absolute_path),
        resource.resource_id,
        &request.payload.item_id,
    ) {
        Ok(Some(published)) => published,
        Ok(None) => {
            if request.payload.expected_knowledge_version.is_some() {
                return knowledge_slice_failed(
                    trace,
                    request.command_id,
                    "resource.database_index.knowledge_changed",
                    ErrorCategory::Conflict,
                    Retryability::AfterCondition,
                );
            }
            return CommandResponseEnvelope::succeeded(
                trace,
                request.command_id,
                XingshiKnowledgeMaterialSlicePageResult {
                    knowledge_version: None,
                    indexed_at_unix_ms: None,
                    total_entries: 0,
                    entries: Vec::new(),
                    next_offset: None,
                },
            )
            .map_err(|_| "desktop.response_envelope_unavailable");
        }
        Err(error) => {
            let code = knowledge_slice_authority_error_code(&error);
            let category = if code.ends_with("knowledge_changed") {
                ErrorCategory::Conflict
            } else if code.ends_with("not_found") {
                ErrorCategory::NotFound
            } else if code.ends_with("document_invalid") {
                ErrorCategory::Integrity
            } else {
                ErrorCategory::TemporarilyUnavailable
            };
            return knowledge_slice_failed(
                trace,
                request.command_id,
                code,
                category,
                Retryability::Manual,
            );
        }
    };
    if request
        .payload
        .expected_knowledge_version
        .is_some_and(|expected| expected != published.section.publication_revision)
    {
        return knowledge_slice_failed(
            trace,
            request.command_id,
            "resource.database_index.knowledge_changed",
            ErrorCategory::Conflict,
            Retryability::AfterCondition,
        );
    }
    let ordered = knowledge_slice_preorder(&published.document.entries)
        .map_err(|_| "resource.database_index.slice_tree_invalid")?;
    let total_entry_count = ordered.len();
    let offset = usize::try_from(request.payload.offset)
        .map_err(|_| "resource.database_index.slice_request_invalid")?;
    let limit = request.payload.limit as usize;
    let entries = ordered
        .iter()
        .skip(offset)
        .take(limit)
        .enumerate()
        .map(|(index, entry)| XingshiKnowledgeMaterialSliceEntry {
            node_key: entry.node_key.clone(),
            parent_node_key: entry.parent_node_key.clone(),
            ordinal: entry.ordinal,
            reading_ordinal: request.payload.offset + index as u64 + 1,
            node_type: entry.node_type.clone(),
            title: entry.title.clone(),
            content_text: entry.content_text.clone(),
            summary: entry.summary.clone(),
            attributes: entry.attributes.clone(),
            tags: entry.tags.clone(),
            source_locator: entry.source_locator.clone(),
        })
        .collect::<Vec<_>>();
    let next_offset = offset
        .checked_add(entries.len())
        .filter(|next| *next < total_entry_count)
        .map(|next| next as u64);
    CommandResponseEnvelope::succeeded(
        trace,
        request.command_id,
        XingshiKnowledgeMaterialSlicePageResult {
            knowledge_version: Some(published.section.publication_revision),
            indexed_at_unix_ms: Some(published.section.indexed_at_unix_ms),
            total_entries: total_entry_count as u64,
            entries,
            next_offset,
        },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn resource_manager_knowledge_search(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<XingshiKnowledgeSearchRequest>,
) -> Result<CommandResponseEnvelope<XingshiKnowledgeSearchResult>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let workspace_id = identity.authenticated_workspace_id()?;
    let authenticated = person_id.as_ref().zip(workspace_id.as_ref());
    let store = authenticated
        .map(|_| postgres.xingshi_knowledge())
        .transpose()?;
    if request.command == RESOURCE_MANAGER_KNOWLEDGE_SEARCH_OPERATION
        && request.validate().is_ok()
        && request.payload.validate().is_ok()
        && workspace_id.as_deref() == Some(request.payload.workspace_id.as_str())
        && authenticated.is_some()
    {
        let (person_id, workspace_id, store) = authenticated
            .zip(store.as_deref())
            .map(|((person_id, workspace_id), store)| (person_id, workspace_id, store))
            .ok_or("identity.authentication_required")?;
        let identities = postgres.resources()?;
        if let Err(error) = resource_database_query_runtime::refresh_database_query_cache(
            &identities,
            store,
            &diagnostics,
            person_id,
            workspace_id,
            &request.trace.trace_id,
        ) {
            return resource_database_query_runtime::failed_response(request, error);
        }
    }
    xingshi_tables::search_knowledge_material_entries(
        store.as_deref(),
        request,
        workspace_id.as_deref(),
    )
}

#[tauri::command]
fn xingshi_knowledge_review_plan(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    review: State<'_, DesktopKnowledgeReviewState>,
    request: CommandEnvelope<XingshiKnowledgeReviewPlanRequest>,
) -> Result<CommandResponseEnvelope<XingshiKnowledgeReviewPlan>, &'static str> {
    xingshi_formal::external_access::require_authenticated(&app)?;
    let workspace_id = identity.authenticated_workspace_id()?;
    review.plan(request, workspace_id.as_deref())
}

#[tauri::command]
fn xingshi_knowledge_review_confirm(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    review: State<'_, DesktopKnowledgeReviewState>,
    request: CommandEnvelope<XingshiKnowledgeReviewConfirmRequest>,
) -> Result<CommandResponseEnvelope<XingshiKnowledgeReviewBatchResult>, &'static str> {
    let access = xingshi_formal::external_access::require_authenticated(&app)?;
    let workspace_id = identity.authenticated_workspace_id()?;
    let store = workspace_id
        .as_ref()
        .map(|_| postgres.xingshi_knowledge())
        .transpose()?;
    access.recheck(&app)?;
    review.confirm(request, workspace_id.as_deref(), store.as_deref())
}

#[tauri::command]
fn xingshi_node_execute(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    beichen: State<'_, DesktopBeichenState>,
    request: CommandEnvelope<XingshiNodeExecutionRequest>,
) -> Result<CommandResponseEnvelope<XingshiNodeExecutionResult>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let workspace_id = identity.authenticated_workspace_id()?;
    ensure_personal_beichen_available(&mode)?;
    xingshi_tables::execute_node(
        &beichen,
        request,
        person_id.as_deref(),
        workspace_id.as_deref(),
    )
}

#[tauri::command]
fn resource_preview(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    resource: State<'_, DesktopResourceState>,
    request: CommandEnvelope<ResourcePreviewRequest>,
) -> Result<CommandResponseEnvelope<FilePreview>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let workspace_id = identity.authenticated_workspace_id()?;
    let record = match (workspace_id.as_deref(), person_id.as_deref()) {
        (Some(workspace_id), Some(_)) => postgres
            .xingshi_resources()?
            .resource(workspace_id, request.payload.resource_id)
            .map_err(|_| "xingshi.resource_query_failed")?,
        _ => None,
    };
    resource.handle_file_preview(
        request,
        person_id.as_deref(),
        record.as_ref().map(|record| record.credential_ref.as_str()),
    )
}

#[tauri::command]
fn resource_open_local_location(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    resource: State<'_, DesktopResourceState>,
    request: CommandEnvelope<ResourceOpenLocalLocationRequest>,
) -> Result<CommandResponseEnvelope<ResourceOpenLocalLocationResult>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    let workspace_id = identity.authenticated_workspace_id()?;
    let record = match (workspace_id.as_deref(), person_id.as_deref()) {
        (Some(workspace_id), Some(_)) => postgres
            .xingshi_resources()?
            .resource(workspace_id, request.payload.resource_id)
            .map_err(|_| "xingshi.resource_query_failed")?,
        _ => None,
    };
    resource.handle_open_local_location(
        request,
        person_id.as_deref(),
        record.as_ref().map(|record| record.credential_ref.as_str()),
    )
}

#[tauri::command]
fn resource_index_authorization_plan(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    resource: State<'_, DesktopResourceState>,
    request: CommandEnvelope<ResourceIndexAuthorizationPlanRequest>,
) -> Result<CommandResponseEnvelope<ResourceIndexAuthorizationPlan>, &'static str> {
    let workspace_id = identity.authenticated_workspace_id()?;
    let store = workspace_id
        .as_ref()
        .map(|_| postgres.xingshi_resources())
        .transpose()?;
    resource.handle_index_authorization_plan(request, workspace_id.as_deref(), store.as_deref())
}

#[tauri::command]
fn resource_index_authorization_confirm(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    resource: State<'_, DesktopResourceState>,
    request: CommandEnvelope<ResourceIndexAuthorizationConfirmRequest>,
) -> Result<CommandResponseEnvelope<ResourceIndexAuthorizationBatch>, &'static str> {
    let workspace_id = identity.authenticated_workspace_id()?;
    let store = workspace_id
        .as_ref()
        .map(|_| postgres.xingshi_resources())
        .transpose()?;
    resource.handle_index_authorization_confirm(request, workspace_id.as_deref(), store.as_deref())
}

#[tauri::command]
fn resource_text_parse_run(
    identity: State<'_, DesktopIdentityState>,
    resource: State<'_, DesktopResourceState>,
    beichen: State<'_, DesktopBeichenState>,
    request: CommandEnvelope<ResourceTextParseRunRequest>,
) -> Result<CommandResponseEnvelope<ResourceTextParseRunResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != resource_parsing::RESOURCE_TEXT_PARSE_RUN_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = identity
        .authenticated_workspace_id()?
        .ok_or("identity.authentication_required")?;
    let result = resource_parsing::run(
        &request.payload,
        &person_id,
        &workspace_id,
        &trace,
        &*beichen,
        &resource.text_source_service(),
        &resource.parse_artifact_service(),
    )?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn desktop_layout_load(
    identity: State<'_, DesktopIdentityState>,
    layout: State<'_, DesktopLayoutState>,
    request: CommandEnvelope<DesktopLayoutLoadRequest>,
) -> Result<CommandResponseEnvelope<DesktopLayoutSnapshot>, &'static str> {
    let directory = identity.authenticated_layout_directory()?;
    layout.handle_load(request, directory.as_deref())
}

#[tauri::command]
fn desktop_layout_save(
    identity: State<'_, DesktopIdentityState>,
    layout: State<'_, DesktopLayoutState>,
    request: CommandEnvelope<DesktopLayoutSaveRequest>,
) -> Result<CommandResponseEnvelope<DesktopLayoutSnapshot>, &'static str> {
    let directory = identity.authenticated_layout_directory()?;
    layout.handle_save(request, directory.as_deref())
}

#[tauri::command]
fn desktop_layout_remove_instance_projection(
    identity: State<'_, DesktopIdentityState>,
    layout: State<'_, DesktopLayoutState>,
    request: CommandEnvelope<DesktopLayoutInstanceProjectionRemoveRequest>,
) -> Result<CommandResponseEnvelope<DesktopLayoutSnapshot>, &'static str> {
    let directory = identity.authenticated_layout_directory()?;
    layout.handle_remove_instance_projection(request, directory.as_deref())
}

#[tauri::command]
async fn job_list(
    app: AppHandle,
    request: CommandEnvelope<JobListRequest>,
) -> Result<CommandResponseEnvelope<JobListResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let postgres = app.state::<DesktopPostgresState>();
        jobs::handle_list(&postgres, request, identity.is_authenticated()?)
    })
    .await
    .map_err(|_| "job.runtime_worker_unavailable")?
}

#[tauri::command]
async fn job_control(
    app: AppHandle,
    request: CommandEnvelope<JobControlRequest>,
) -> Result<CommandResponseEnvelope<JobRecord>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let postgres = app.state::<DesktopPostgresState>();
        let person_id = identity.authenticated_person_id()?;
        let operation = match request.payload.action {
            yichen_contracts::JobControlAction::Pause => SchedulerOperation::FrameworkJobPause,
            yichen_contracts::JobControlAction::Resume => SchedulerOperation::FrameworkJobResume,
            yichen_contracts::JobControlAction::Cancel => SchedulerOperation::FrameworkJobCancel,
        };
        let trace_id = request.trace.trace_id.clone();
        let started = std::time::Instant::now();
        let result = jobs::handle_control(&app, &postgres, request, person_id.as_deref());
        let error_code = match &result {
            Ok(response) => match &response.outcome {
                yichen_contracts::CommandOutcome::Succeeded { .. } => None,
                yichen_contracts::CommandOutcome::Failed { error } => Some(error.code.as_str()),
            },
            Err(code) => Some(*code),
        };
        app.state::<DesktopDiagnosticsState>().support_log().record_scheduler(
            operation,
            if error_code.is_some() { SchedulerOutcome::Failed } else { SchedulerOutcome::Completed },
            started,
            Some(&trace_id),
            error_code,
        );
        result
    })
    .await
    .map_err(|_| "job.runtime_worker_unavailable")?
}

#[tauri::command]
async fn capability_registry_snapshot(
    app: AppHandle,
    request: CommandEnvelope<YichenCapabilityRegistrySnapshotRequest>,
) -> Result<CommandResponseEnvelope<YichenCapabilityRegistrySnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let registry = app.state::<DesktopCapabilityRegistryState>();
        capability_registry::snapshot(&identity, &registry, request)
    })
    .await
    .map_err(|_| "capability.registry_worker_unavailable")?
}

#[tauri::command]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri injects independently managed states without changing the command wire payload"
)]
fn capability_registry_refresh(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    registry: State<'_, DesktopCapabilityRegistryState>,
    components: State<'_, DesktopComponentState>,
    beichen: State<'_, DesktopBeichenState>,
    workbench: State<'_, DesktopLlmWorkbenchState>,
    browser_service: State<'_, browser_service::BrowserServiceHost>,
    mode: State<'_, mode::DesktopModeState>,
    interconnect: State<'_, DesktopInterconnectState>,
    request: CommandEnvelope<YichenCapabilityRegistryRefreshRequest>,
) -> Result<CommandResponseEnvelope<YichenCapabilityRegistrySnapshot>, &'static str> {
    let response = capability_registry::refresh(
        &identity,
        &registry,
        &components,
        &beichen,
        &workbench,
        browser_service.current_runtime(&identity, &mode).is_ok(),
        request,
    )?;
    identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let component_snapshot = components.catalog_snapshot()?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let catalog = remote_component_ports::with_captured_ports(&app, &scope, |ports| {
        Ok(workspace_page::server_content_catalog_with_standard_tools(
            component_snapshot.components,
            &components.remote_instance_service(),
            ports,
        ))
    })?;
    interconnect.refresh_server_content_catalog(catalog)?;
    Ok(response)
}

#[tauri::command]
async fn capability_prompt_preview(
    app: AppHandle,
    request: CommandEnvelope<YichenCapabilityRegistrySnapshotRequest>,
) -> Result<CommandResponseEnvelope<YichenCapabilityPromptPreview>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let registry = app.state::<DesktopCapabilityRegistryState>();
        capability_registry::prompt_preview(&identity, &registry, request)
    })
    .await
    .map_err(|_| "capability.registry_worker_unavailable")?
}

fn inject_capability_registry(
    activity: &impl serde::Serialize,
    snapshot: Option<capability_registry::ScopedCapabilityRegistryPromptSnapshot>,
) -> serde_json::Value {
    let mut value = serde_json::to_value(activity).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(snapshot) = snapshot
        && let Ok(snapshot) = serde_json::to_value(snapshot)
    {
        if let Some(fields) = value
            .get_mut("projection")
            .and_then(|projection| projection.get_mut("fields"))
            .and_then(|fields| fields.as_array_mut())
        {
            for name in [
                "person_id",
                "workspace_id",
                "generation",
                "catalog_hash",
                "availability",
                "content",
            ] {
                let Some(field_value) = snapshot.get(name).filter(|value| !value.is_null()) else {
                    continue;
                };
                let value_type = if field_value.is_number() {
                    "integer"
                } else {
                    "string"
                };
                fields.push(serde_json::json!({
                    "key": format!("capability_registry.{name}"),
                    "value": {"type": value_type, "value": field_value},
                    "source": "system",
                    "committed_revision": null,
                }));
            }
        }
    }
    value
}

#[tauri::command]
fn capability_registry_exposure_update(
    identity: State<'_, DesktopIdentityState>,
    registry: State<'_, DesktopCapabilityRegistryState>,
    beichen: State<'_, DesktopBeichenState>,
    request: CommandEnvelope<YichenCapabilityExposureUpdateRequest>,
) -> Result<CommandResponseEnvelope<YichenCapabilityRegistrySnapshot>, &'static str> {
    capability_registry::update_exposure(&identity, &registry, &beichen, request)
}

#[tauri::command]
fn capability_registry_save(
    identity: State<'_, DesktopIdentityState>,
    registry: State<'_, DesktopCapabilityRegistryState>,
    beichen: State<'_, DesktopBeichenState>,
    request: CommandEnvelope<YichenCapabilityRegistrySnapshotRequest>,
) -> Result<CommandResponseEnvelope<YichenCapabilityRegistrySnapshot>, &'static str> {
    capability_registry::save(&identity, &registry, &beichen, beichen.data_root(), request)
}

#[tauri::command]
async fn beichen_llm_role_status(
    app: AppHandle,
    request: CommandEnvelope<BeichenLlmRoleStatusRequest>,
) -> Result<CommandResponseEnvelope<BeichenLlmRoleStatus>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != BEICHEN_LLM_ROLE_STATUS_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let beichen = app.state::<DesktopBeichenState>();
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        ensure_personal_beichen_available(&mode)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result = beichen
            .llm_role_status(&person_id, &trace)
            .map_err(|_| "beichen.llm_role_status_unavailable")?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "beichen.llm_role_status_worker_unavailable")?
}

#[tauri::command]
fn beichen_activity_snapshot(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    beichen: State<'_, DesktopBeichenState>,
    request: CommandEnvelope<yichen_contracts::BeichenActivitySnapshotRequest>,
) -> Result<CommandResponseEnvelope<Option<yichen_contracts::BeichenActivitySnapshot>>, &'static str>
{
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "beichen.activity_snapshot" {
        return Err("desktop.invalid_command_name");
    }
    let owner_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = identity
        .authenticated_workspace_id()?
        .ok_or("identity.authentication_required")?;
    ensure_personal_beichen_available(&mode)?;
    let snapshot = beichen.activity_snapshot(&owner_id, &workspace_id)?;
    CommandResponseEnvelope::succeeded(request.trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
async fn beichen_conversation_live_ready(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::BeichenConversationLiveReadyRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::BeichenConversationLiveReady>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != "beichen.conversation_live_ready" {
            return Err("desktop.invalid_command_name");
        }
        let identity = app.state::<DesktopIdentityState>();
        let owner_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        let workspace_id = identity
            .authenticated_workspace_id()?
            .ok_or("identity.authentication_required")?;
        ensure_personal_beichen_available(&app.state::<DesktopModeState>())?;
        let ready = app.state::<DesktopBeichenState>().conversation_live_ready(
            request.trace.clone(),
            &owner_id,
            &workspace_id,
            &request.payload,
        )?;
        CommandResponseEnvelope::succeeded(request.trace, request.command_id, ready)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "beichen.live_worker_unavailable")?
}

#[tauri::command]
async fn system_resource_snapshot(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<SystemResourceSnapshotRequest>,
) -> Result<CommandResponseEnvelope<SystemResourceSnapshot>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "system.resource_snapshot" {
        return Err("desktop.invalid_command_name");
    }
    if !identity.is_authenticated()? {
        return Err("identity.authentication_required");
    }
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let snapshot = tauri::async_runtime::spawn_blocking(move || {
        app.state::<WindowsSystemResourceSampler>().sample()
    })
    .await
    .map_err(|_| "system.resources_unavailable")??;
    CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[expect(
    clippy::too_many_arguments,
    reason = "the diagnostic boundary records the complete immutable component command context"
)]
fn finish_component_command<T>(
    diagnostics: &DesktopDiagnosticsState,
    authenticated: bool,
    request_trace: &TraceContext,
    command_id: &str,
    code: YichenDiagnosticCode,
    component_id: Option<&str>,
    instance_id: Option<&str>,
    result: Result<CommandResponseEnvelope<T>, &'static str>,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    match result {
        Ok(response) => {
            if let CommandOutcome::Failed { error } = &response.outcome
                && authenticated
            {
                let _ = diagnostics.record_with_context(
                    code,
                    component_id,
                    instance_id,
                    Some(&response.trace.trace_id),
                    Some(&error.code),
                );
            }
            Ok(response)
        }
        Err(error) => {
            if authenticated {
                let _ = diagnostics.record_with_context(
                    code,
                    component_id,
                    instance_id,
                    Some(&request_trace.trace_id),
                    Some(error),
                );
            }
            if component_transport_error_is_fatal(error) {
                return Err(error);
            }
            let (category, retryability, severity) = component_error_disposition(error);
            let envelope = ErrorEnvelope::new(
                error,
                category,
                format!("error.{error}"),
                retryability,
                severity,
                request_trace.trace_id.clone(),
            )
            .map_err(|_| "desktop.response_envelope_unavailable")?;
            CommandResponseEnvelope::failed(request_trace.clone(), command_id, envelope)
                .map_err(|_| "desktop.response_envelope_unavailable")
        }
    }
}

fn attach_component_create_capacity_limit<T>(
    response: &mut CommandResponseEnvelope<T>,
    max_instances: usize,
) -> Result<(), &'static str> {
    let CommandOutcome::Failed { error } = &mut response.outcome else {
        return Ok(());
    };
    if error.code != "component.instance_create_capacity_reached" {
        return Ok(());
    }
    error.safe_params.insert(
        "max_instances".to_owned(),
        SafeValue::Integer(
            i64::try_from(max_instances).map_err(|_| "desktop.response_envelope_unavailable")?,
        ),
    );
    error
        .validate()
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn diagnostic_component_for_authenticated_instance(
    components: &DesktopComponentState,
    context: &Result<Option<(String, String)>, &'static str>,
    instance_id: &str,
) -> Option<String> {
    let Ok(Some((person_id, workspace_id))) = context else {
        return None;
    };
    components.diagnostic_component_for_instance(instance_id, person_id, workspace_id)
}

fn diagnostic_context_for_authenticated_binding(
    components: &DesktopComponentState,
    context: &Result<Option<(String, String)>, &'static str>,
    binding_id: &str,
) -> Option<(String, String)> {
    let Ok(Some((person_id, workspace_id))) = context else {
        return None;
    };
    components.diagnostic_context_for_binding(binding_id, person_id, workspace_id)
}

fn component_transport_error_is_fatal(error: &str) -> bool {
    matches!(
        error,
        "desktop.invalid_command_envelope"
            | "desktop.invalid_command_name"
            | "desktop.trace_unavailable"
            | "desktop.response_envelope_unavailable"
    )
}

fn component_error_disposition(error: &str) -> (ErrorCategory, Retryability, ErrorSeverity) {
    match error {
        "identity.authentication_required" => (
            ErrorCategory::Authentication,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "component.catalog_stale"
        | "component.content_patch_busy"
        | "component.content_patch_duplicate"
        | "component.content_patch_revision_invalid"
        | "component.content_revision_conflict"
        | "component.instance_command_revision_busy"
        | "component.instance_command_revision_conflict"
        | "component.instance_control_revision_conflict"
        | "component.instance_metadata_revision_conflict"
        | "component.instance_create_component_disabled"
        | "component.instance_create_conflict"
        | "component.instance_status_revision_conflict"
        | "component.view_binding_revision_conflict"
        | "component.view_instance_revision_conflict"
        | "component.workspace_context_switch_unsupported" => (
            ErrorCategory::Conflict,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "component.content_patch_capacity_reached"
        | "component.instance_create_capacity_reached"
        | "component.instance_control_capacity_reached"
        | "component.instance_command_capacity_reached"
        | "component.instance_command_global_capacity_reached"
        | "component.instance_status_capacity_reached" => (
            ErrorCategory::RateLimited,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "component.content_instance_unavailable"
        | "component.content_patch_reject_unknown"
        | "component.content_patch_status_unknown"
        | "component.instance_control_not_found"
        | "component.instance_metadata_not_found"
        | "component.instance_command_ack_unknown"
        | "component.instance_command_instance_unavailable"
        | "component.instance_status_not_found"
        | "component.instance_unavailable"
        | "component.view_binding_not_found"
        | "component.view_definition_not_found"
        | "component.view_instance_not_found"
        | "component.view_style_not_found" => (
            ErrorCategory::NotFound,
            Retryability::Manual,
            ErrorSeverity::Error,
        ),
        "component.instance_command_control_revision_unavailable" => (
            ErrorCategory::TemporarilyUnavailable,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "component.author_catalog_unavailable"
        | "component.catalog_unavailable"
        | "component.content_snapshot_unavailable"
        | "component.content_state_unavailable"
        | "component.instance_metadata_store_unavailable"
        | "component.instance_control_unavailable"
        | "component.instance_create_unavailable"
        | "component.instance_metadata_unavailable"
        | "component.instance_runtime_unavailable"
        | "component.instance_status_unavailable"
        | "component.metadata_snapshot_unavailable"
        | "component.metadata_state_unavailable"
        | "component.view_unavailable"
        | "component.viewport_style_unavailable" => (
            ErrorCategory::TemporarilyUnavailable,
            Retryability::Manual,
            ErrorSeverity::Error,
        ),
        "component.author_manifest_invalid"
        | "component.content_get_invalid"
        | "component.content_owner_invalid"
        | "component.content_patch_ack_invalid"
        | "component.content_patch_invalid"
        | "component.content_patch_reject_invalid"
        | "component.content_patch_status_invalid"
        | "component.content_publish_invalid"
        | "component.content_scope_mismatch"
        | "component.instance_command_ack_invalid"
        | "component.instance_command_invalid"
        | "component.instance_command_owner_invalid"
        | "component.instance_command_pull_invalid"
        | "component.instance_command_scope_mismatch"
        | "component.instance_context_mismatch"
        | "component.instance_create_invalid_request"
        | "component.instance_control_invalid_request"
        | "component.instance_control_invalid"
        | "component.instance_metadata_invalid"
        | "component.instance_metadata_result_invalid"
        | "component.instance_list_invalid"
        | "component.instance_status_owner_invalid"
        | "component.instance_status_invalid_request"
        | "component.instance_status_request_invalid"
        | "component.instance_status_schema_invalid"
        | "component.instance_status_schema_mismatch"
        | "component.view_invalid_request" => (
            ErrorCategory::Validation,
            Retryability::Never,
            ErrorSeverity::Error,
        ),
        "component.instance_status_access_denied" | "component.view_access_denied" => (
            ErrorCategory::Authorization,
            Retryability::Never,
            ErrorSeverity::Error,
        ),
        "component.instance_create_invalid_state"
        | "component.instance_control_invalid_state"
        | "component.instance_metadata_invalid_state"
        | "component.instance_status_invalid_state"
        | "component.view_instance_invalid_state" => (
            ErrorCategory::Conflict,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "component.instance_command_control_revision_mismatch_cleared"
        | "component.instance_control_revision_exhausted"
        | "component.instance_metadata_revision_exhausted"
        | "component.instance_status_revision_exhausted"
        | "component.view_revision_exhausted" => (
            ErrorCategory::Integrity,
            Retryability::Never,
            ErrorSeverity::Error,
        ),
        _ => (
            ErrorCategory::Internal,
            Retryability::Manual,
            ErrorSeverity::Error,
        ),
    }
}

#[cfg(test)]
mod component_command_boundary_tests {
    use std::fs;

    use super::*;

    #[test]
    fn component_error_codes_have_explicit_safe_dispositions() {
        let cases = [
            (
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            ),
            (
                "component.content_revision_conflict",
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
            ),
            (
                "component.instance_status_revision_conflict",
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
            ),
            (
                "component.instance_metadata_revision_conflict",
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
            ),
            (
                "component.instance_command_capacity_reached",
                ErrorCategory::RateLimited,
                Retryability::AfterCondition,
            ),
            (
                "component.instance_create_capacity_reached",
                ErrorCategory::RateLimited,
                Retryability::AfterCondition,
            ),
            (
                "component.instance_create_component_disabled",
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
            ),
            (
                "component.instance_unavailable",
                ErrorCategory::NotFound,
                Retryability::Manual,
            ),
            (
                "component.metadata_state_unavailable",
                ErrorCategory::TemporarilyUnavailable,
                Retryability::Manual,
            ),
            (
                "component.instance_control_invalid",
                ErrorCategory::Validation,
                Retryability::Never,
            ),
            (
                "component.instance_status_access_denied",
                ErrorCategory::Authorization,
                Retryability::Never,
            ),
            (
                "component.view_revision_exhausted",
                ErrorCategory::Integrity,
                Retryability::Never,
            ),
            (
                "component.instance_destroy_cleanup_failed",
                ErrorCategory::Internal,
                Retryability::Manual,
            ),
        ];
        for (code, expected_category, expected_retryability) in cases {
            let (category, retryability, severity) = component_error_disposition(code);
            assert_eq!(category, expected_category, "{code}");
            assert_eq!(retryability, expected_retryability, "{code}");
            let error = ErrorEnvelope::new(
                code,
                category,
                format!("error.{code}"),
                retryability,
                severity,
                "0123456789abcdef0123456789abcdef",
            )
            .expect("valid structured component error");
            assert!(error.validate().is_ok());
        }
    }

    #[test]
    fn component_create_capacity_response_carries_the_effective_limit() {
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("test trace");
        let mut response = CommandResponseEnvelope::<String>::failed(
            trace.clone(),
            "component-capacity-test",
            ErrorEnvelope::new(
                "component.instance_create_capacity_reached",
                ErrorCategory::RateLimited,
                "error.component.instance_create_capacity_reached",
                Retryability::AfterCondition,
                ErrorSeverity::Warning,
                trace.trace_id,
            )
            .expect("capacity error"),
        )
        .expect("capacity response");

        attach_component_create_capacity_limit(&mut response, 4).expect("capacity limit attaches");
        let CommandOutcome::Failed { error } = response.outcome else {
            panic!("capacity response should fail")
        };
        assert_eq!(
            error.safe_params.get("max_instances"),
            Some(&SafeValue::Integer(4))
        );
    }

    #[test]
    fn signed_out_component_failure_cannot_write_the_diagnostic_ledger() {
        let logs = std::env::temp_dir().join(format!(
            "yichen-component-auth-diagnostics-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&logs);
        let diagnostics = DesktopDiagnosticsState::new(&logs);
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("test trace");

        let response: CommandResponseEnvelope<String> = finish_component_command(
            &diagnostics,
            false,
            &trace,
            "component-auth-test",
            YichenDiagnosticCode::ComponentInstanceControlFailed,
            Some("yichen.forged"),
            Some("forged-instance"),
            Err("identity.authentication_required"),
        )
        .expect("auth failure is returned as a structured response");

        assert!(matches!(response.outcome, CommandOutcome::Failed { .. }));
        assert!(!logs.join("yichen").join("diagnostics-v1.jsonl").exists());
        let _ = fs::remove_dir_all(logs);
    }

    #[test]
    fn signed_out_transport_failures_and_forged_create_identity_never_reach_the_ledger() {
        let logs = std::env::temp_dir().join(format!(
            "yichen-component-auth-transport-diagnostics-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&logs);
        let diagnostics = DesktopDiagnosticsState::new(&logs);
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("test trace");

        for (index, error) in [
            "desktop.invalid_command_name",
            "desktop.invalid_command_envelope",
        ]
        .into_iter()
        .cycle()
        .take(64)
        .enumerate()
        {
            let result: Result<CommandResponseEnvelope<String>, _> = finish_component_command(
                &diagnostics,
                false,
                &trace,
                &format!("signed-out-invalid-{index}"),
                YichenDiagnosticCode::ComponentInstanceCreateFailed,
                Some("yichen.forged_create_payload"),
                Some("forged-instance"),
                Err(error),
            );
            assert_eq!(result.expect_err("transport failures stay fatal"), error);
        }

        assert!(!logs.join("yichen").join("diagnostics-v1.jsonl").exists());
        let _ = fs::remove_dir_all(logs);
    }

    #[test]
    fn signed_out_invalid_catalog_command_is_identity_only_and_writes_no_ledger() {
        let logs = std::env::temp_dir().join(format!(
            "yichen-component-auth-catalog-diagnostics-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&logs);
        let diagnostics = DesktopDiagnosticsState::new(&logs);
        let host = DesktopComponentState::new().expect("component host");
        let request = CommandEnvelope::new(
            TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("test trace"),
            "signed-out-invalid-catalog",
            "component.catalog.forged",
            ComponentCatalogRequest {},
        )
        .expect("well-formed forged catalog command");
        let trace = request.trace.clone();
        let command_id = request.command_id.clone();
        let result = host.handle_catalog(request, false);
        assert_eq!(result, Err("identity.authentication_required"));

        let response = finish_component_command(
            &diagnostics,
            false,
            &trace,
            &command_id,
            YichenDiagnosticCode::ComponentDiscoveryFailed,
            None,
            None,
            result,
        )
        .expect("signed-out catalog failure is structured");
        assert!(matches!(response.outcome, CommandOutcome::Failed { .. }));
        assert!(!logs.join("yichen").join("diagnostics-v1.jsonl").exists());
        let _ = fs::remove_dir_all(logs);
    }
}

#[tauri::command]
fn component_catalog(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentCatalogRequest>,
) -> Result<CommandResponseEnvelope<ComponentCatalogSnapshot>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let result = context.and_then(|context| components.handle_local_catalog(request, context));
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentDiscoveryFailed,
        None,
        None,
        result,
    )
}

#[tauri::command]
fn component_activation_list(
    caller: tauri::Webview,
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    request: CommandEnvelope<component_activation::ComponentActivationListRequest>,
) -> Result<CommandResponseEnvelope<component_activation::ComponentActivationProjection>, &'static str> {
    if !ipc_caller::is_main_renderer(&caller) {
        return Err("component.owner_window_required");
    }
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    components.handle_activation_list(request, &identity, &scope)
}

#[tauri::command]
fn component_activation_set(
    caller: tauri::Webview,
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    request: CommandEnvelope<component_activation::ComponentActivationSetRequest>,
) -> Result<CommandResponseEnvelope<component_activation::ComponentActivationProjection>, &'static str> {
    if !ipc_caller::is_main_renderer(&caller) {
        return Err("component.owner_window_required");
    }
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    components.handle_activation_set(request, &identity, &scope)
}

#[tauri::command]
fn component_instance_create(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentInstanceCreateRequest>,
) -> Result<CommandResponseEnvelope<ComponentInstanceCreateResult>, &'static str> {
    let component_id = request.payload.component_id.clone();
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let result = match context {
        Ok(context) => components.handle_create(request, context),
        Err(code) => Err(code.into()),
    };
    let capacity_limit = result
        .as_ref()
        .err()
        .and_then(|failure| failure.max_instances);
    if authenticated
        && let Ok(response) = &result
        && let CommandOutcome::Succeeded { data } = &response.outcome
    {
        let instance = data.instance.as_ref();
        let recorded_component_id =
            instance.map_or(component_id.as_str(), |value| value.component_id.as_str());
        let _ = diagnostics.record_with_context(
            YichenDiagnosticCode::ComponentInstanceCreated,
            Some(recorded_component_id),
            instance.map(|value| value.instance_id.as_str()),
            Some(&response.trace.trace_id),
            None,
        );
    }
    let mut response = finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentInstanceCreateFailed,
        Some(&component_id),
        None,
        result.map_err(|failure| failure.code),
    )?;
    if let Some(max_instances) = capacity_limit {
        attach_component_create_capacity_limit(&mut response, max_instances)?;
    }
    Ok(response)
}

#[tauri::command]
fn component_instance_list(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentInstanceListRequest>,
) -> Result<CommandResponseEnvelope<ComponentInstanceListResult>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let result = context.and_then(|context| components.handle_instance_list(request, context));
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentDiscoveryFailed,
        None,
        None,
        result,
    )
}

#[tauri::command]
fn component_instance_metadata_update(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentInstanceMetadataUpdateRequest>,
) -> Result<CommandResponseEnvelope<ComponentInstanceMetadataUpdateResult>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let instance_id = request.payload.instance_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let component_id =
        diagnostic_component_for_authenticated_instance(&components, &context, &instance_id);
    let result =
        context.and_then(|context| components.handle_instance_metadata_update(request, context));
    if authenticated
        && let Ok(response) = &result
        && let CommandOutcome::Succeeded { data } = &response.outcome
    {
        let _ = diagnostics.record_with_context(
            YichenDiagnosticCode::ComponentInstanceControlled,
            Some(&data.instance.component_id),
            Some(&data.instance.instance_id),
            Some(&response.trace.trace_id),
            None,
        );
    }
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentInstanceControlFailed,
        component_id.as_deref(),
        Some(&instance_id),
        result,
    )
}

#[tauri::command]
fn component_instance_control(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentInstanceControlRequest>,
) -> Result<CommandResponseEnvelope<ComponentInstanceControlResult>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let instance_id = request.payload.instance_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let component_id =
        diagnostic_component_for_authenticated_instance(&components, &context, &instance_id);
    let result = context.and_then(|context| components.handle_instance_control(request, context));
    if authenticated
        && let Ok(response) = &result
        && let CommandOutcome::Succeeded { data } = &response.outcome
    {
        let _ = diagnostics.record_with_context(
            YichenDiagnosticCode::ComponentInstanceControlled,
            Some(&data.instance.component_id),
            Some(&data.instance.instance_id),
            Some(&response.trace.trace_id),
            None,
        );
    }
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentInstanceControlFailed,
        component_id.as_deref(),
        Some(&instance_id),
        result,
    )
}

#[tauri::command]
fn component_instance_status_get(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentInstanceStatusGetRequest>,
) -> Result<CommandResponseEnvelope<InstanceRuntimeEntry>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let instance_id = request.payload.instance_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let component_id =
        diagnostic_component_for_authenticated_instance(&components, &context, &instance_id);
    let result = context.and_then(|context| components.handle_status_get(request, context));
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentStatusReadFailed,
        component_id.as_deref(),
        Some(&instance_id),
        result,
    )
}

#[tauri::command]
fn component_instance_status_publish(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentInstanceStatusPublishRequest>,
) -> Result<CommandResponseEnvelope<InstanceRuntimeEntry>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let instance_id = request.payload.instance_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let component_id =
        diagnostic_component_for_authenticated_instance(&components, &context, &instance_id);
    let result = context.and_then(|context| components.handle_status_publish(request, context));
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentStatusPublishFailed,
        component_id.as_deref(),
        Some(&instance_id),
        result,
    )
}

#[tauri::command]
fn component_content_get(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentContentGetRequest>,
) -> Result<CommandResponseEnvelope<ComponentContentState>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let instance_id = request.payload.instance_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let component_id =
        diagnostic_component_for_authenticated_instance(&components, &context, &instance_id);
    let result = context.and_then(|context| components.handle_content_get(request, context));
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentContentReadFailed,
        component_id.as_deref(),
        Some(&instance_id),
        result,
    )
}

#[tauri::command]
fn component_content_publish(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentContentPublishRequest>,
) -> Result<CommandResponseEnvelope<ComponentContentState>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let component_id = request.payload.component_id.clone();
    let instance_id = request.payload.instance_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let result = context.and_then(|context| components.handle_content_publish(request, context));
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentContentPublishFailed,
        Some(&component_id),
        Some(&instance_id),
        result,
    )
}

#[tauri::command]
fn component_content_patch_reject(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentContentPatchRejectRequest>,
) -> Result<CommandResponseEnvelope<ComponentContentState>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let component_id = request.payload.component_id.clone();
    let instance_id = request.payload.instance_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let result =
        context.and_then(|context| components.handle_content_patch_reject(request, context));
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentContentPublishFailed,
        Some(&component_id),
        Some(&instance_id),
        result,
    )
}

#[tauri::command]
fn component_instance_command_pull(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentInstanceCommandPullRequest>,
) -> Result<CommandResponseEnvelope<ComponentInstanceCommandPullResult>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let instance_id = request.payload.instance_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let component_id =
        diagnostic_component_for_authenticated_instance(&components, &context, &instance_id);
    let result = context.and_then(|context| components.handle_command_pull(request, context));
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentCommandPullFailed,
        component_id.as_deref(),
        Some(&instance_id),
        result,
    )
}

#[tauri::command]
fn component_instance_command_ack(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentInstanceCommandAckRequest>,
) -> Result<CommandResponseEnvelope<ComponentInstanceCommandAckResult>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let instance_id = request.payload.instance_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let component_id =
        diagnostic_component_for_authenticated_instance(&components, &context, &instance_id);
    let result = context.and_then(|context| components.handle_command_ack(request, context));
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentCommandAckFailed,
        component_id.as_deref(),
        Some(&instance_id),
        result,
    )
}

#[tauri::command]
fn component_view_activate(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentViewActivateRequest>,
) -> Result<CommandResponseEnvelope<ComponentViewBinding>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let instance_id = request.payload.instance_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let component_id =
        diagnostic_component_for_authenticated_instance(&components, &context, &instance_id);
    let result = context.and_then(|context| components.handle_activate(request, context));
    if authenticated
        && let Ok(response) = &result
        && let CommandOutcome::Succeeded { data } = &response.outcome
    {
        let _ = diagnostics.record_with_context(
            YichenDiagnosticCode::ComponentProjectionBound,
            Some(&data.component_id),
            Some(&data.instance_id),
            Some(&response.trace.trace_id),
            None,
        );
    }
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentProjectionBindFailed,
        component_id.as_deref(),
        Some(&instance_id),
        result,
    )
}

#[tauri::command]
fn component_view_release(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<ComponentViewReleaseRequest>,
) -> Result<CommandResponseEnvelope<ComponentViewBinding>, &'static str> {
    let request_trace = request.trace.clone();
    let command_id = request.command_id.clone();
    let binding_id = request.payload.binding_id.clone();
    let context = identity.authenticated_component_context();
    let authenticated = matches!(&context, Ok(Some(_)));
    let diagnostic_context =
        diagnostic_context_for_authenticated_binding(&components, &context, &binding_id);
    let result = context.and_then(|context| components.handle_release(request, context));
    if authenticated
        && let Ok(response) = &result
        && let CommandOutcome::Succeeded { data } = &response.outcome
    {
        let _ = diagnostics.record_with_context(
            YichenDiagnosticCode::ComponentProjectionReleased,
            Some(&data.component_id),
            Some(&data.instance_id),
            Some(&response.trace.trace_id),
            None,
        );
    }
    finish_component_command(
        &diagnostics,
        authenticated,
        &request_trace,
        &command_id,
        YichenDiagnosticCode::ComponentProjectionReleaseFailed,
        diagnostic_context
            .as_ref()
            .map(|(component_id, _)| component_id.as_str()),
        diagnostic_context
            .as_ref()
            .map(|(_, instance_id)| instance_id.as_str()),
        result,
    )
}

#[tauri::command]
fn runtime_mode_status(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    request: CommandEnvelope<RuntimeModeStatusRequest>,
) -> Result<CommandResponseEnvelope<RuntimeModeStatus>, &'static str> {
    mode.handle_status(request, identity.is_authenticated()?)
}

#[tauri::command]
fn runtime_mode_change(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    request: CommandEnvelope<RuntimeModeChangeRequest>,
) -> Result<CommandResponseEnvelope<RuntimeModeChangeResult>, &'static str> {
    let formal = app.state::<xingshi_formal::DesktopXingshiFormalState>();
    let transition = formal.enter_offline_recovery(&app, Duration::from_secs(5))?;
    let result = (|| {
        let response = mode.handle_change(request, identity.is_authenticated()?)?;
        if let CommandOutcome::Succeeded { data } = &response.outcome {
            let beichen = app.state::<DesktopBeichenState>();
            let person_id = identity.authenticated_person_id()?;
            let beichen_ready = reconcile_beichen_for_runtime_mode(
                &beichen,
                person_id.as_deref(),
                data.status.capability_policy.personal_beichen,
            );
            if beichen_ready && let Some(person_id) = person_id.as_deref() {
                recover_beichen_conversation_ingress(&app, person_id);
            }
            if !data.status.capability_policy.personal_browser {
                conversation_project_pages::invalidate_identity(&app);
                let mut cleanup_error = app
                    .state::<browser_service::BrowserServiceHost>()
                    .invalidate(&app)
                    .err();
                let browser = app.state::<DesktopBrowserState>();
                match browser.release_all_surfaces(&app) {
                    Ok(()) => {
                        if let Err(code) = browser.clear() {
                            cleanup_error.get_or_insert(code);
                        }
                    }
                    Err(code) => {
                        cleanup_error.get_or_insert(code);
                    }
                }
                if let Some(code) = cleanup_error {
                    return Err(code);
                }
            }
            let interconnect = app.state::<DesktopInterconnectState>();
            let revision = data.status.revision;
            let mode_is_current = || {
                if mode.listener_hosting_revision()?.0 != revision {
                    return Err(interconnect_runtime::LISTENER_START_SUPERSEDED);
                }
                Ok(())
            };
            if !data.status.capability_policy.personal_device_service {
                match interconnect.stop_personal_listener_checked(&mode_is_current) {
                    Ok(()) | Err(interconnect_runtime::LISTENER_START_SUPERSEDED) => {}
                    Err(error) => return Err(error),
                }
            }
            if !data.status.capability_policy.circle_service {
                match interconnect.stop_server_listener_checked(&mode_is_current) {
                    Ok(()) | Err(interconnect_runtime::LISTENER_START_SUPERSEDED) => {}
                    Err(error) => return Err(error),
                }
            }
            if (data.status.capability_policy.personal_device_service
                || data.status.capability_policy.circle_service)
                && let Some(identity) = identity.authenticated_interconnect_scope()?
            {
                let restore_app = app.clone();
                let scope = ListenerRestoreScope { identity, mode_revision: revision, startup_generation: None };
                std::thread::spawn(move || {
                    let _ = restore_personal_listener(&restore_app, &scope);
                    let _ = restore_desired_server_listener_with_scope(&restore_app, &scope);
                });
            }
        }
        Ok(response)
    })();
    formal.exit_offline_recovery_and_restart(&app, transition)?;
    result
}

#[tauri::command]
async fn server_initialization_readiness(
    app: AppHandle,
    request: CommandEnvelope<ServerInitializationReadinessRequest>,
) -> Result<CommandResponseEnvelope<ServerInitializationReadiness>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let server = app.state::<DesktopServerInitializationState>();
        server_init::readiness(&identity, &mode, &server, request)
    })
    .await
    .map_err(|_| "server.initialization_worker_unavailable")?
}

#[tauri::command]
async fn server_initialization_start(
    app: AppHandle,
    request: CommandEnvelope<ServerInitializationStartRequest>,
) -> Result<CommandResponseEnvelope<ServerInitializationStartResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let server = app.state::<DesktopServerInitializationState>();
        let postgres = app.state::<DesktopPostgresState>();
        let network = app.state::<DesktopInterconnectNetworkState>();
        server_init::start(&identity, &mode, &server, &postgres, &network, request)
    })
    .await
    .map_err(|_| "server.initialization_worker_unavailable")?
}

#[tauri::command]
async fn interconnect_network_settings_status(
    app: AppHandle,
    request: CommandEnvelope<InterconnectNetworkSettingsRequest>,
) -> Result<CommandResponseEnvelope<InterconnectNetworkSettings>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let network = app.state::<DesktopInterconnectNetworkState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let server = app.state::<DesktopServerInitializationState>();
        interconnect_network::status(&identity, &network, &runtime, &server, request)
    })
    .await
    .map_err(|_| "interconnect.network_worker_unavailable")?
}

#[tauri::command]
async fn interconnect_network_settings_update(
    app: AppHandle,
    request: CommandEnvelope<InterconnectNetworkSettingsUpdateRequest>,
) -> Result<CommandResponseEnvelope<InterconnectNetworkSettings>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let network = app.state::<DesktopInterconnectNetworkState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let server = app.state::<DesktopServerInitializationState>();
        let firewall = app.state::<DesktopWindowsFirewallState>();
        let components = app.state::<DesktopComponentState>();
        let postgres = app.state::<DesktopPostgresState>();
        interconnect_network::update(
            &identity,
            &network,
            &runtime,
            &server,
            &firewall,
            &components,
            &postgres,
            request,
        )
    })
    .await
    .map_err(|_| "interconnect.network.runtime_unavailable")?
}

#[tauri::command]
async fn windows_firewall_status(
    app: AppHandle,
    request: CommandEnvelope<WindowsFirewallStatusRequest>,
) -> Result<CommandResponseEnvelope<WindowsFirewallStatus>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let firewall = app.state::<DesktopWindowsFirewallState>();
        let network = app.state::<DesktopInterconnectNetworkState>();
        network.with_stable_listen_settings(|configured| {
            let ports = windows_firewall::DesktopInterconnectFirewallPorts::new(
                configured.ports.personal_device_port,
                configured.ports.circle_server_port,
            )?;
            windows_firewall::status(&identity, &firewall, ports, configured.scope, request)
        })
    })
    .await
    .map_err(|_| "windows.firewall.runtime_unavailable")?
}

#[tauri::command]
async fn windows_firewall_set_service_enabled(
    app: AppHandle,
    request: CommandEnvelope<WindowsFirewallServiceEnabledSetRequest>,
) -> Result<CommandResponseEnvelope<WindowsFirewallStatus>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let firewall = app.state::<DesktopWindowsFirewallState>();
        let network = app.state::<DesktopInterconnectNetworkState>();
        network.with_stable_listen_settings(|configured| {
            let ports = windows_firewall::DesktopInterconnectFirewallPorts::new(
                configured.ports.personal_device_port,
                configured.ports.circle_server_port,
            )?;
            windows_firewall::set_service_enabled(&identity, &firewall, ports, configured.scope, request)
        })
    })
    .await
    .map_err(|_| "windows.firewall.runtime_unavailable")?
}

#[tauri::command]
async fn workspace_interconnect_debug_export(app: AppHandle) -> Result<String, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_debug::export(&app.state::<DesktopIdentityState>())
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_interconnect_snapshot(
    app: AppHandle,
    request: CommandEnvelope<WorkspaceInterconnectSnapshotRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let workspaces = app.state::<DesktopWorkspaceState>();
        interconnect_commands::workspace_snapshot(&identity, &mode, &runtime, &workspaces, request)
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_interconnect_join(
    app: AppHandle,
    request: CommandEnvelope<WorkspaceJoinRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let components = app.state::<DesktopComponentState>();
        let network = app.state::<DesktopInterconnectNetworkState>();
        let workspaces = app.state::<DesktopWorkspaceState>();
        interconnect_commands::workspace_join(
            &identity,
            &mode,
            &runtime,
            &components,
            &network,
            &workspaces,
            request,
        )
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_interconnect_prepare_server_join(
    app: AppHandle,
    request: CommandEnvelope<WorkspaceServerJoinPrepareRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceServerJoinPrepareResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_commands::workspace_server_join_prepare(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopModeState>(),
            request,
        )
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_server_account_register(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspaceServerAccountRegisterRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_commands::workspace_server_account_register(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopModeState>(),
            &app.state::<DesktopInterconnectState>(),
            &app.state::<DesktopComponentState>(),
            &app.state::<DesktopInterconnectNetworkState>(),
            &app.state::<DesktopWorkspaceState>(),
            request,
        )
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_server_account_login(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspaceServerAccountLoginRequest>,
) -> Result<
    CommandResponseEnvelope<yichen_contracts::WorkspaceServerAccountLoginResult>,
    &'static str,
> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_commands::workspace_server_account_login(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopModeState>(),
            &app.state::<DesktopInterconnectState>(),
            &app.state::<DesktopWorkspaceState>(),
            request,
        )
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_server_account_manage(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspaceServerAccountManageRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_commands::workspace_server_account_manage(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopModeState>(),
            &app.state::<DesktopInterconnectState>(),
            &app.state::<DesktopWorkspaceState>(),
            request,
        )
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_server_authorization_manage(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspaceServerAuthorizationManageRequest>,
) -> Result<
    CommandResponseEnvelope<yichen_contracts::ServerAuthorizationManagementResponse>,
    &'static str,
> {
    let scope = app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let (workspace_scope, _) = app.state::<DesktopWorkspaceState>().capture_remote_scope(
        scope.profile.personal_workspace_id(),
        &request.payload.workspace_id,
        false,
    )?;
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_commands::workspace_server_authorization_manage(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopModeState>(),
            &app.state::<DesktopInterconnectState>(),
            &app.state::<DesktopWorkspaceState>(),
            request,
            &scope,
            &workspace_scope,
        )
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn server_control_account_password_reset(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::ServerAccountPasswordResetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let components = app.state::<DesktopComponentState>();
        let postgres = app.state::<DesktopPostgresState>();
        let health = app.state::<DesktopServerHealthState>();
        interconnect_commands::server_account_password_reset(
            server_control_context(
                &identity, &mode, &runtime, &components, &postgres, &health,
                &app.state::<DesktopInterconnectNetworkState>(),
            ),
            request,
        )
    })
    .await
    .map_err(|_| "server.control_worker_unavailable")?
}

#[tauri::command]
async fn server_control_set_listener_capacity(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::ServerListenerCapacitySetRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::ServerListenerStatus>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let components = app.state::<DesktopComponentState>();
        let postgres = app.state::<DesktopPostgresState>();
        let health = app.state::<DesktopServerHealthState>();
        interconnect_commands::server_listener_capacity_set(
            server_control_context(
                &identity, &mode, &runtime, &components, &postgres, &health,
                &app.state::<DesktopInterconnectNetworkState>(),
            ),
            request,
        )
    })
    .await
    .map_err(|_| "server.control_worker_unavailable")?
}

#[tauri::command]
async fn workspace_interconnect_reconnect(
    app: AppHandle,
    request: CommandEnvelope<WorkspaceReconnectRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let workspaces = app.state::<DesktopWorkspaceState>();
        interconnect_commands::workspace_reconnect(&identity, &mode, &runtime, &workspaces, request)
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_interconnect_get_target_locator(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspaceTargetLocatorGetRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::WorkspaceTargetLocatorResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_commands::workspace_target_locator_get(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopModeState>(),
            &app.state::<DesktopInterconnectState>(),
            request,
        )
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn personal_conversation_invoke(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspaceRemoteCapabilityInvokeRequest>,
) -> Result<
    CommandResponseEnvelope<yichen_contracts::WorkspaceRemoteCapabilityInvokeResult>,
    &'static str,
> {
    tauri::async_runtime::spawn_blocking(move || {
        let _span = interconnect_debug::Span::new("conversation.personal.invoke");
        interconnect_debug::record_command_trace(&request.trace.trace_id);
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != personal_conversation_commands::PROTOCOL_COMMAND {
            return Err("ipc.unknown_command");
        }
        let _work = interconnect_runtime::pdi::register_native_request(&app)?;
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        match personal_conversation_commands::invoke(&app, &scope, &request.payload) {
            Ok((data, idempotency)) => CommandResponseEnvelope::succeeded(request.trace, request.command_id, data)
                .and_then(|response| match idempotency {
                    Some(result) => response.with_idempotency(result),
                    None => Ok(response),
                }).map_err(|_| "desktop.response_envelope_unavailable"),
            Err((code, unknown)) => {
                interconnect_debug::record("conversation.personal.failed", Some(code), 0, None, None);
                let category = if unknown {
                    yichen_contracts::ErrorCategory::TemporarilyUnavailable
                } else if code.contains("invalid") {
                    yichen_contracts::ErrorCategory::Validation
                } else if code.contains("denied") {
                    yichen_contracts::ErrorCategory::Authorization
                } else {
                    yichen_contracts::ErrorCategory::Internal
                };
                let mut error = yichen_contracts::ErrorEnvelope::new(
                    code,
                    category,
                    format!("error.{code}"),
                    yichen_contracts::Retryability::Manual,
                    yichen_contracts::ErrorSeverity::Warning,
                    request.trace.trace_id.clone(),
                )
                .map_err(|_| "desktop.error_envelope_unavailable")?;
                error.safe_params.insert(
                    "outcome_unknown".into(),
                    yichen_contracts::SafeValue::Boolean(unknown),
                );
                CommandResponseEnvelope::failed(request.trace, request.command_id, error)
                    .map_err(|_| "desktop.response_envelope_unavailable")
            }
        }
    })
    .await
    .map_err(|_| "workspace.outcome_unknown")?
}

#[tauri::command]
async fn workspace_interconnect_set_target_locator(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspaceTargetLocatorSetRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::WorkspaceTargetLocatorResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_commands::workspace_target_locator_set(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopModeState>(),
            &app.state::<DesktopInterconnectState>(),
            request,
        )
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_activate(
    app: AppHandle,
    request: CommandEnvelope<WorkspaceSwitchRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceListResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let workspaces = app.state::<DesktopWorkspaceState>();
        interconnect_commands::workspace_activate(&identity, &mode, &runtime, &workspaces, request)
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_interconnect_forget(
    app: AppHandle,
    request: CommandEnvelope<WorkspaceForgetRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_commands::workspace_forget(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopModeState>(),
            &app.state::<DesktopInterconnectState>(),
            &app.state::<DesktopWorkspaceState>(),
            request,
        )
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
fn workspace_interconnect_set_local_alias(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    workspaces: State<'_, DesktopWorkspaceState>,
    request: CommandEnvelope<WorkspaceLocalAliasSetRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    interconnect_commands::workspace_local_alias_set(
        &identity,
        &mode,
        &runtime,
        &workspaces,
        request,
    )
}

#[tauri::command]
fn workspace_interconnect_set_personal_beichen(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    workspaces: State<'_, DesktopWorkspaceState>,
    request: CommandEnvelope<PersonalHostingSetRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    interconnect_commands::personal_beichen_set(&identity, &mode, &runtime, &workspaces, request)
}

#[tauri::command]
fn workspace_interconnect_set_personal_hosting(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    network: State<'_, DesktopInterconnectNetworkState>,
    components: State<'_, DesktopComponentState>,
    workspaces: State<'_, DesktopWorkspaceState>,
    request: CommandEnvelope<PersonalHostingSetRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    interconnect_commands::personal_hosting_set(
        &identity,
        &mode,
        &runtime,
        &network,
        &components,
        &workspaces,
        request,
    )
}

#[tauri::command]
async fn workspace_interconnect_set_personal_name(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::PersonalWorkspaceNameSetRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_commands::personal_workspace_name_set(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopModeState>(),
            &app.state::<DesktopInterconnectState>(),
            &app.state::<DesktopInterconnectNetworkState>(),
            &app.state::<DesktopComponentState>(),
            &app.state::<DesktopWorkspaceState>(),
            request,
        )
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn server_control_set_profile(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::ServerProfileSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_commands::server_profile_set(
            server_control_context(
                &app.state::<DesktopIdentityState>(),
                &app.state::<DesktopModeState>(),
                &app.state::<DesktopInterconnectState>(),
                &app.state::<DesktopComponentState>(),
                &app.state::<DesktopPostgresState>(),
                &app.state::<DesktopServerHealthState>(),
                &app.state::<DesktopInterconnectNetworkState>(),
            ),
            &app.state::<DesktopInterconnectNetworkState>(),
            request,
        )
    })
    .await
    .map_err(|_| "server.control_worker_unavailable")?
}

#[tauri::command]
fn workspace_interconnect_set_personal_join_password(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    network: State<'_, DesktopInterconnectNetworkState>,
    components: State<'_, DesktopComponentState>,
    workspaces: State<'_, DesktopWorkspaceState>,
    request: CommandEnvelope<PersonalJoinPasswordSetRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    interconnect_commands::personal_join_password_set(
        &identity,
        &mode,
        &runtime,
        &network,
        &components,
        &workspaces,
        request,
    )
}

#[tauri::command]
fn workspace_interconnect_disable_personal_join_password(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    network: State<'_, DesktopInterconnectNetworkState>,
    components: State<'_, DesktopComponentState>,
    workspaces: State<'_, DesktopWorkspaceState>,
    request: CommandEnvelope<PersonalJoinPasswordDisableRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    interconnect_commands::personal_join_password_disable(
        &identity,
        &mode,
        &runtime,
        &network,
        &components,
        &workspaces,
        request,
    )
}

#[tauri::command]
fn personal_device_trust_snapshot(
    identity: State<'_, DesktopIdentityState>,
    runtime: State<'_, DesktopInterconnectState>,
    request: CommandEnvelope<PersonalDeviceTrustSnapshotRequest>,
) -> Result<CommandResponseEnvelope<PersonalDeviceTrustSnapshot>, &'static str> {
    interconnect_commands::personal_device_trust_snapshot(&identity, &runtime, request)
}

#[tauri::command]
fn personal_device_application_approve(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    runtime: State<'_, DesktopInterconnectState>,
    request: CommandEnvelope<PersonalDeviceApplicationDecisionRequest>,
) -> Result<CommandResponseEnvelope<PersonalDeviceTrustSnapshot>, &'static str> {
    let sync_target_device_id = identity
        .authenticated_interconnect_profile()
        .ok()
        .flatten()
        .and_then(|profile| runtime.personal_trust_snapshot(&profile).ok())
        .and_then(|snapshot| {
            snapshot
                .applications
                .into_iter()
                .find(|application| application.application_id == request.payload.application_id)
                .map(|application| application.device_id)
        });
    let response =
        interconnect_commands::personal_device_application_approve(&identity, &runtime, request)?;
    if matches!(&response.outcome, CommandOutcome::Succeeded { .. })
        && let Some(sync_target_device_id) = sync_target_device_id
    {
        let background_app = app.clone();
        let _ = std::thread::Builder::new()
            .name("personal-trust-sync".to_owned())
            .spawn(move || {
                let identity = background_app.state::<DesktopIdentityState>();
                let runtime = background_app.state::<DesktopInterconnectState>();
                let _ = interconnect_runtime::best_effort_sync_personal_trust(
                    &identity,
                    &runtime,
                    &sync_target_device_id,
                );
                let _ = interconnect_commands::synchronize_personal_connection_store(
                    &identity, &runtime,
                );
            });
    }
    Ok(response)
}

#[tauri::command]
fn personal_device_application_reject(
    identity: State<'_, DesktopIdentityState>,
    runtime: State<'_, DesktopInterconnectState>,
    request: CommandEnvelope<PersonalDeviceApplicationDecisionRequest>,
) -> Result<CommandResponseEnvelope<PersonalDeviceTrustSnapshot>, &'static str> {
    interconnect_commands::personal_device_application_reject(&identity, &runtime, request)
}

#[tauri::command]
fn personal_trusted_device_revoke(
    identity: State<'_, DesktopIdentityState>,
    runtime: State<'_, DesktopInterconnectState>,
    request: CommandEnvelope<PersonalTrustedDeviceRevokeRequest>,
) -> Result<CommandResponseEnvelope<PersonalDeviceTrustSnapshot>, &'static str> {
    interconnect_commands::personal_trusted_device_revoke(&identity, &runtime, request)
}

fn server_control_context<'a>(
    identity: &'a DesktopIdentityState,
    mode: &'a DesktopModeState,
    runtime: &'a DesktopInterconnectState,
    components: &'a DesktopComponentState,
    postgres: &'a DesktopPostgresState,
    health: &'a DesktopServerHealthState,
    network: &'a DesktopInterconnectNetworkState,
) -> interconnect_commands::ServerControlContext<'a> {
    interconnect_commands::ServerControlContext {
        identity,
        mode,
        runtime,
        components,
        postgres,
        health,
        network,
    }
}

#[tauri::command]
async fn server_authorization_manage(
    app: AppHandle,
    request: yichen_contracts::ServerAuthorizationManagementRequest,
) -> Result<yichen_contracts::ServerAuthorizationManagementResponse, &'static str> {
    let scope = app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let source_root = app.state::<DesktopPostgresState>().primary_server_root();
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let postgres = app.state::<DesktopPostgresState>();
        let components = app.state::<DesktopComponentState>();
        server_authorization_commands::manage_local(
            &app,
            &identity,
            &postgres,
            &components,
            request,
            &scope,
            &source_root,
        )
    })
    .await
    .map_err(|_| "server.control_worker_unavailable")?
}

#[tauri::command]
async fn server_control_snapshot(
    app: AppHandle,
    request: CommandEnvelope<ServerControlSnapshotRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let components = app.state::<DesktopComponentState>();
        let postgres = app.state::<DesktopPostgresState>();
        let health = app.state::<DesktopServerHealthState>();
        interconnect_commands::server_snapshot(
            server_control_context(
                &identity, &mode, &runtime, &components, &postgres, &health,
                &app.state::<DesktopInterconnectNetworkState>(),
            ),
            request,
        )
    })
    .await
    .map_err(|_| "server.control_worker_unavailable")?
}

#[tauri::command]
async fn server_control_health_refresh(
    app: AppHandle,
    request: CommandEnvelope<ServerControlSnapshotRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let components = app.state::<DesktopComponentState>();
        let postgres = app.state::<DesktopPostgresState>();
        let health = app.state::<DesktopServerHealthState>();
        interconnect_commands::server_health_refresh(
            server_control_context(
                &identity, &mode, &runtime, &components, &postgres, &health,
                &app.state::<DesktopInterconnectNetworkState>(),
            ),
            request,
        )
    })
    .await
    .map_err(|_| "server.control_worker_unavailable")?
}

#[tauri::command]
async fn server_control_repair(
    app: AppHandle,
    request: CommandEnvelope<ServerControlSnapshotRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let components = app.state::<DesktopComponentState>();
        let postgres = app.state::<DesktopPostgresState>();
        let network = app.state::<DesktopInterconnectNetworkState>();
        let firewall = app.state::<DesktopWindowsFirewallState>();
        let health = app.state::<DesktopServerHealthState>();
        interconnect_commands::server_repair(
            server_control_context(&identity, &mode, &runtime, &components, &postgres, &health, &network),
            &network,
            &firewall,
            request,
        )
    })
    .await
    .map_err(|_| "server.control_worker_unavailable")?
}

#[tauri::command]
async fn server_control_forum_snapshot(
    app: AppHandle,
    request: CommandEnvelope<ServerForumControlSnapshotRequest>,
) -> Result<CommandResponseEnvelope<ServerForumControlSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let postgres = app.state::<DesktopPostgresState>();
        interconnect_commands::server_forum_snapshot(&identity, &mode, &postgres, request)
    })
    .await
    .map_err(|_| "server.control_worker_unavailable")?
}

#[tauri::command]
fn server_control_create_forum_board(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    postgres: State<'_, DesktopPostgresState>,
    request: CommandEnvelope<ServerForumControlCreateBoardRequest>,
) -> Result<CommandResponseEnvelope<ServerForumControlSnapshot>, &'static str> {
    interconnect_commands::server_forum_board_create(&identity, &mode, &postgres, request)
}

#[tauri::command]
fn server_control_create_forum_tag(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    postgres: State<'_, DesktopPostgresState>,
    request: CommandEnvelope<ServerForumControlCreateTagRequest>,
) -> Result<CommandResponseEnvelope<ServerForumControlSnapshot>, &'static str> {
    interconnect_commands::server_forum_tag_create(&identity, &mode, &postgres, request)
}

#[tauri::command]
fn server_control_merge_forum_board(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    postgres: State<'_, DesktopPostgresState>,
    request: CommandEnvelope<ServerForumControlMergeBoardRequest>,
) -> Result<CommandResponseEnvelope<ServerForumControlSnapshot>, &'static str> {
    interconnect_commands::server_forum_board_merge(&identity, &mode, &postgres, request)
}

#[tauri::command]
fn server_control_set_forum_board_roles(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    postgres: State<'_, DesktopPostgresState>,
    request: CommandEnvelope<ServerForumControlSetBoardRolesRequest>,
) -> Result<CommandResponseEnvelope<ServerForumControlSnapshot>, &'static str> {
    interconnect_commands::server_forum_board_roles_set(&identity, &mode, &postgres, request)
}

// Tauri injects these managed states independently at the IPC boundary.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn server_control_review_application(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    components: State<'_, DesktopComponentState>,
    postgres: State<'_, DesktopPostgresState>,
    health: State<'_, DesktopServerHealthState>,
    network: State<'_, DesktopInterconnectNetworkState>,
    request: CommandEnvelope<ServerApplicationReviewRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    interconnect_commands::server_application_review(
        server_control_context(&identity, &mode, &runtime, &components, &postgres, &health, &network),
        request,
    )
}

// Tauri injects these managed states independently at the IPC boundary.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn server_control_set_registration_policy(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    components: State<'_, DesktopComponentState>,
    postgres: State<'_, DesktopPostgresState>,
    health: State<'_, DesktopServerHealthState>,
    network: State<'_, DesktopInterconnectNetworkState>,
    request: CommandEnvelope<ServerRegistrationPolicySetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    interconnect_commands::server_registration_policy_set(
        server_control_context(&identity, &mode, &runtime, &components, &postgres, &health, &network),
        request,
    )
}

// Tauri injects these managed states independently at the IPC boundary.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn server_control_set_roles(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    components: State<'_, DesktopComponentState>,
    postgres: State<'_, DesktopPostgresState>,
    health: State<'_, DesktopServerHealthState>,
    network: State<'_, DesktopInterconnectNetworkState>,
    request: CommandEnvelope<ServerRolesSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    interconnect_commands::server_roles_set(
        server_control_context(&identity, &mode, &runtime, &components, &postgres, &health, &network),
        request,
    )
}

// Tauri injects these managed states independently at the IPC boundary.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn server_control_set_member_role(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    components: State<'_, DesktopComponentState>,
    postgres: State<'_, DesktopPostgresState>,
    health: State<'_, DesktopServerHealthState>,
    network: State<'_, DesktopInterconnectNetworkState>,
    request: CommandEnvelope<ServerMemberRoleSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    interconnect_commands::server_member_role_set(
        server_control_context(&identity, &mode, &runtime, &components, &postgres, &health, &network),
        request,
    )
}

// Tauri injects these managed states independently at the IPC boundary.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn server_control_set_member_status(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    components: State<'_, DesktopComponentState>,
    postgres: State<'_, DesktopPostgresState>,
    health: State<'_, DesktopServerHealthState>,
    network: State<'_, DesktopInterconnectNetworkState>,
    request: CommandEnvelope<ServerMemberStatusSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    interconnect_commands::server_member_status_set(
        server_control_context(&identity, &mode, &runtime, &components, &postgres, &health, &network),
        request,
    )
}

#[tauri::command]
async fn server_control_set_member_profile(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::ServerMemberProfileSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let components = app.state::<DesktopComponentState>();
        let postgres = app.state::<DesktopPostgresState>();
        let health = app.state::<DesktopServerHealthState>();
        interconnect_commands::server_member_profile_set(
            server_control_context(
                &identity, &mode, &runtime, &components, &postgres, &health,
                &app.state::<DesktopInterconnectNetworkState>(),
            ),
            request,
        )
    })
    .await
    .map_err(|_| "server.control_worker_unavailable")?
}

// Tauri injects these managed states independently at the IPC boundary.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn server_control_revoke_member_device(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    components: State<'_, DesktopComponentState>,
    postgres: State<'_, DesktopPostgresState>,
    health: State<'_, DesktopServerHealthState>,
    network: State<'_, DesktopInterconnectNetworkState>,
    request: CommandEnvelope<ServerMemberDeviceRevokeRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    interconnect_commands::server_member_device_revoke(
        server_control_context(&identity, &mode, &runtime, &components, &postgres, &health, &network),
        request,
    )
}

// Tauri injects these managed states independently at the IPC boundary.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn server_control_set_content_availability(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    components: State<'_, DesktopComponentState>,
    postgres: State<'_, DesktopPostgresState>,
    health: State<'_, DesktopServerHealthState>,
    network: State<'_, DesktopInterconnectNetworkState>,
    request: CommandEnvelope<ServerContentAvailabilitySetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    interconnect_commands::server_content_availability_set(
        server_control_context(&identity, &mode, &runtime, &components, &postgres, &health, &network),
        request,
    )
}

#[tauri::command]
async fn server_control_set_listener_enabled(
    app: AppHandle,
    request: CommandEnvelope<ServerListenerEnabledSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let components = app.state::<DesktopComponentState>();
        let network = app.state::<DesktopInterconnectNetworkState>();
        let postgres = app.state::<DesktopPostgresState>();
        let health = app.state::<DesktopServerHealthState>();
        interconnect_commands::server_listener_enabled_set(
            server_control_context(&identity, &mode, &runtime, &components, &postgres, &health, &network),
            &network,
            request,
        )
    })
    .await
    .map_err(|_| "server.control_worker_unavailable")?
}

#[tauri::command]
async fn server_control_set_pdi_exposure(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::ServerPdiExposureSetRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::ServerPdiExposureStatus>, &'static str> {
    let scope = app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    tauri::async_runtime::spawn_blocking(move || {
        let mode = app.state::<DesktopModeState>();
        interconnect_commands::server_pdi_exposure_set(&app, &mode, &scope, request)
    })
    .await
    .map_err(|_| "server.control_worker_unavailable")?
}

// Tauri injects these managed states independently at the IPC boundary.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn server_control_join_password_set(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    components: State<'_, DesktopComponentState>,
    postgres: State<'_, DesktopPostgresState>,
    health: State<'_, DesktopServerHealthState>,
    network: State<'_, DesktopInterconnectNetworkState>,
    request: CommandEnvelope<ServerJoinPasswordSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    interconnect_commands::server_join_password_set(
        server_control_context(&identity, &mode, &runtime, &components, &postgres, &health, &network),
        request,
    )
}

// Tauri injects these managed states independently at the IPC boundary.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn server_control_disable_join_password(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    runtime: State<'_, DesktopInterconnectState>,
    components: State<'_, DesktopComponentState>,
    postgres: State<'_, DesktopPostgresState>,
    health: State<'_, DesktopServerHealthState>,
    network: State<'_, DesktopInterconnectNetworkState>,
    request: CommandEnvelope<ServerJoinPasswordDisableRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    interconnect_commands::server_join_password_disable(
        server_control_context(&identity, &mode, &runtime, &components, &postgres, &health, &network),
        request,
    )
}

#[tauri::command]
fn workspace_list(
    identity: State<'_, DesktopIdentityState>,
    workspaces: State<'_, DesktopWorkspaceState>,
    request: CommandEnvelope<WorkspaceListRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceListResult>, &'static str> {
    workspace_catalog::handle_list(&identity, &workspaces, request)
}

#[tauri::command]
fn workspace_switch(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    workspaces: State<'_, DesktopWorkspaceState>,
    request: CommandEnvelope<WorkspaceSwitchRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceListResult>, &'static str> {
    if !mode.workspace_client_available()? {
        return Err("workspace.client_unavailable");
    }
    workspace_catalog::handle_switch(&identity, &workspaces, request)
}

#[tauri::command]
async fn workspace_page(
    app: AppHandle,
    request: CommandEnvelope<WorkspacePageRequest>,
) -> Result<CommandResponseEnvelope<WorkspacePageDeclaration>, &'static str> {
    // The personal catalog can refresh installed components from the database.
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let workspaces = app.state::<DesktopWorkspaceState>();
        workspace_page::handle_page(&identity, &components, &workspaces, request)
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn server_local_workspace_page(
    app: AppHandle,
    request: CommandEnvelope<LocalServerWorkspacePageRequest>,
) -> Result<CommandResponseEnvelope<Option<WorkspacePageDeclaration>>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let postgres = app.state::<DesktopPostgresState>();
        local_server_capability::page(&identity, &components, &postgres, request)
    })
    .await
    .map_err(|_| "server.local_worker_unavailable")?
}

#[tauri::command]
async fn server_local_capability_invoke(
    app: AppHandle,
    request: CommandEnvelope<WorkspaceRemoteCapabilityInvokeRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceRemoteCapabilityInvokeResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let postgres = app.state::<DesktopPostgresState>();
        local_server_capability::invoke(app.clone(), &identity, &components, &postgres, request)
    })
    .await
    .map_err(|_| "server.local_worker_unavailable")?
}

#[tauri::command]
async fn server_local_resource_invoke(
    app: AppHandle,
    request: CommandEnvelope<WorkspaceRemoteResourceRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceRemoteResourceResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let postgres = app.state::<DesktopPostgresState>();
        local_server_capability::invoke_resource(
            app.clone(),
            &identity,
            &components,
            &postgres,
            request,
        )
    })
    .await
    .map_err(|_| "server.local_worker_unavailable")?
}

#[tauri::command]
async fn workspace_remote_capability_invoke(
    app: AppHandle,
    request: CommandEnvelope<WorkspaceRemoteCapabilityInvokeRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceRemoteCapabilityInvokeResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let workspaces = app.state::<DesktopWorkspaceState>();
        if !mode.workspace_client_available()? {
            return Err("workspace.client_unavailable");
        }
        remote_capability_commands::invoke(&app, &identity, &runtime, &workspaces, request)
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_pixel_room_map_binding_read(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspacePixelRoomMapBindingReadRequest>,
) -> Result<
    CommandResponseEnvelope<Option<yichen_contracts::WorkspacePixelRoomMapBinding>>,
    &'static str,
> {
    tauri::async_runtime::spawn_blocking(move || {
        if !app
            .state::<DesktopModeState>()
            .workspace_client_available()?
        {
            return Err("workspace.client_unavailable");
        }
        pixel_room_map_commands::capture(
            &app,
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopInterconnectState>(),
            &app.state::<DesktopWorkspaceState>(),
            request,
        )
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_pixel_room_map_write_part(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspacePixelRoomMapWriteRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceRemoteCapabilityInvokeResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        if !app
            .state::<DesktopModeState>()
            .workspace_client_available()?
        {
            return Err("workspace.client_unavailable");
        }
        pixel_room_map_commands::write(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopInterconnectState>(),
            &app.state::<DesktopWorkspaceState>(),
            request,
        )
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_remote_resource_invoke(
    app: AppHandle,
    request: CommandEnvelope<WorkspaceRemoteResourceRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceRemoteResourceResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let runtime = app.state::<DesktopInterconnectState>();
        let workspaces = app.state::<DesktopWorkspaceState>();
        if !mode.workspace_client_available()? {
            return Err("workspace.client_unavailable");
        }
        remote_capability_commands::invoke_resource(&identity, &runtime, &workspaces, request)
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_transfer_queue(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspaceTransferQueueRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::WorkspaceTransferQueuePage>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_runtime::workspace_transfer_queue(&app, request)
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_transfer_query(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspaceTransferTaskRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::WorkspaceTransferTaskView>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_runtime::workspace_transfer_query(&app, request)
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_transfer_cancel_download(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspaceTransferCancelDownloadRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::WorkspaceTransferTaskView>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_runtime::workspace_transfer_cancel_download(&app, request)
    })
    .await
    .map_err(|_| "workspace.interconnect_worker_unavailable")?
}

#[tauri::command]
async fn workspace_transfer_upload(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspaceTransferUploadRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::WorkspaceTransferTaskView>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_runtime::workspace_transfer_upload(&app, request)
    })
    .await
    .map_err(|_| "transfer.storage_unavailable".to_owned())?
    .map_err(str::to_owned)
}

#[tauri::command]
async fn workspace_transfer_download(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::WorkspaceTransferDownloadRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::WorkspaceTransferTaskView>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        interconnect_runtime::workspace_transfer_download(&app, request)
    })
    .await
    .map_err(|_| "transfer.storage_unavailable".to_owned())?
    .map_err(str::to_owned)
}

#[tauri::command]
fn mod_store_pending_list(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    request: CommandEnvelope<ModPendingListRequest>,
) -> Result<CommandResponseEnvelope<ModPendingListResult>, &'static str> {
    let store = postgres.mod_store()?;
    mod_store::pending_list(&store, request, identity.is_authenticated()?)
}

#[tauri::command]
fn mod_store_handbook_list(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    request: CommandEnvelope<ModInstallHandbookListRequest>,
) -> Result<CommandResponseEnvelope<ModInstallHandbookListResult>, &'static str> {
    let store = postgres.mod_store()?;
    mod_store::handbook_list(&store, request, identity.is_authenticated()?)
}

#[tauri::command]
fn mod_store_install_plan_draft(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    request: CommandEnvelope<ModInstallPlanDraftRequest>,
) -> Result<CommandResponseEnvelope<ModInstallPlanDraft>, &'static str> {
    let store = postgres.mod_store()?;
    mod_store::install_plan_draft(&store, request, identity.is_authenticated()?)
}

#[tauri::command]
fn mod_store_repository_package_list(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    request: CommandEnvelope<ModRepositoryPackageListRequest>,
) -> Result<CommandResponseEnvelope<ModRepositoryPackageListResult>, &'static str> {
    let store = postgres.mod_store()?;
    mod_store::repository_package_list(&store, request, identity.is_authenticated()?)
}

#[tauri::command]
fn mod_store_repository_package_download(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    request: CommandEnvelope<ModRepositoryDownloadRequest>,
) -> Result<CommandResponseEnvelope<ModRepositoryDownloadResult>, &'static str> {
    let store = postgres.mod_store()?;
    mod_store::repository_package_download(&store, request, identity.is_authenticated()?)
}

#[tauri::command]
fn mod_store_official_repository_health(
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<ModOfficialRepositoryHealthRequest>,
) -> Result<CommandResponseEnvelope<ModOfficialRepositoryHealthResult>, &'static str> {
    mod_store::official_repository_health(request, identity.is_authenticated()?)
}

#[tauri::command]
fn browser_snapshot(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser: State<'_, DesktopBrowserState>,
    request: CommandEnvelope<BrowserSnapshotRequest>,
) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
    browser.handle_snapshot(
        request,
        browser_context(&identity)?,
        mode.personal_browser_available()?,
    )
}

#[tauri::command]
fn browser_create(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser: State<'_, DesktopBrowserState>,
    request: CommandEnvelope<BrowserCreateRequest>,
) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
    let response = browser.handle_create(
        request,
        browser_context(&identity)?,
        mode.personal_browser_available()?,
    )?;
    emit_browser_snapshot_response(&app, &response);
    Ok(response)
}

#[tauri::command]
fn browser_restore(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser: State<'_, DesktopBrowserState>,
    request: CommandEnvelope<BrowserRestoreRequest>,
) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
    let response = browser.handle_restore(
        request,
        browser_context(&identity)?,
        mode.personal_browser_available()?,
    )?;
    emit_browser_snapshot_response(&app, &response);
    Ok(response)
}

#[tauri::command]
fn browser_navigate(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser: State<'_, DesktopBrowserState>,
    request: CommandEnvelope<BrowserNavigateRequest>,
) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
    let browser_instance_id = request.payload.browser_instance_id.clone();
    let url = request.payload.url.clone();
    let response = browser.handle_navigate(
        request,
        browser_context(&identity)?,
        mode.personal_browser_available()?,
    )?;
    browser.navigate_surface(&app, &browser_instance_id, &url)?;
    emit_browser_snapshot_response(&app, &response);
    Ok(response)
}

#[tauri::command]
fn browser_refresh(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser: State<'_, DesktopBrowserState>,
    request: CommandEnvelope<BrowserRefreshRequest>,
) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
    let browser_instance_id = request.payload.browser_instance_id.clone();
    let response = browser.handle_refresh(
        request,
        browser_context(&identity)?,
        mode.personal_browser_available()?,
    )?;
    browser.refresh_surface(&app, &browser_instance_id)?;
    emit_browser_snapshot_response(&app, &response);
    Ok(response)
}

#[tauri::command]
fn browser_close(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser: State<'_, DesktopBrowserState>,
    request: CommandEnvelope<BrowserCloseRequest>,
) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
    let browser_instance_id = request.payload.browser_instance_id.clone();
    let context = browser_context(&identity)?;
    let personal_browser_available = mode.personal_browser_available()?;
    browser.validate_close_request(&request, context.clone(), personal_browser_available)?;
    browser.release_surface(&app, &browser_instance_id)?;
    let response = browser.handle_close(request, context, personal_browser_available)?;
    emit_browser_snapshot_response(&app, &response);
    Ok(response)
}

#[tauri::command]
async fn browser_end_controlled_instance(
    app: AppHandle,
    webview: tauri::Webview,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser_service: State<'_, browser_service::BrowserServiceHost>,
    request: CommandEnvelope<BrowserCloseRequest>,
) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
    if webview.label() != "main" {
        return Err("browser.controlled_instance_local_owner_required");
    }
    let response = browser_service
        .end_local_controlled_instance(&app, &identity, &mode, request)
        .await?;
    emit_browser_snapshot_response(&app, &response);
    Ok(response)
}

#[tauri::command]
fn browser_popup_blocked(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser: State<'_, DesktopBrowserState>,
    request: CommandEnvelope<BrowserPopupBlockedRequest>,
) -> Result<CommandResponseEnvelope<BrowserBlockedPopupNotice>, &'static str> {
    browser.handle_popup_blocked(
        request,
        browser_context(&identity)?,
        mode.personal_browser_available()?,
    )
}

#[tauri::command]
async fn browser_execution_reconcile(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser: State<'_, DesktopBrowserState>,
    request: CommandEnvelope<BrowserExecutionReconcileRequest>,
) -> Result<CommandResponseEnvelope<BrowserExecutionReconcileResult>, &'static str> {
    browser.handle_execution_reconcile(
        &app,
        request,
        browser_context(&identity)?,
        mode.personal_browser_available()?,
    )
}

#[tauri::command]
async fn browser_surface_sync(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser: State<'_, DesktopBrowserState>,
    request: CommandEnvelope<BrowserSurfaceSyncRequest>,
) -> Result<CommandResponseEnvelope<BrowserSurfaceActionResult>, &'static str> {
    browser.handle_surface_sync(
        &app,
        request,
        browser_context(&identity)?,
        mode.personal_browser_available()?,
    )
}

#[tauri::command]
fn browser_surface_release(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser: State<'_, DesktopBrowserState>,
    request: CommandEnvelope<BrowserSurfaceReleaseRequest>,
) -> Result<CommandResponseEnvelope<BrowserSurfaceActionResult>, &'static str> {
    browser.handle_surface_release(
        &app,
        request,
        browser_context(&identity)?,
        mode.personal_browser_available()?,
    )
}

#[tauri::command]
fn browser_surface_unload(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser: State<'_, DesktopBrowserState>,
    request: CommandEnvelope<BrowserSurfaceUnloadRequest>,
) -> Result<CommandResponseEnvelope<BrowserSurfaceActionResult>, &'static str> {
    browser.handle_surface_unload(
        &app,
        request,
        browser_context(&identity)?,
        mode.personal_browser_available()?,
    )
}

#[tauri::command]
fn browser_service_site_policy_snapshot(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser_service: State<'_, browser_service::BrowserServiceHost>,
    request: CommandEnvelope<browser_service::settings::BrowserSitePolicySnapshotRequest>,
) -> Result<
    CommandResponseEnvelope<browser_service::settings::BrowserSitePolicySnapshot>,
    &'static str,
> {
    validate_browser_service_management_request(
        &request,
        browser_service::settings::BROWSER_SERVICE_SITE_POLICY_SNAPSHOT_COMMAND,
    )?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let snapshot = browser_service.site_policy_snapshot(&identity, &mode)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn browser_service_site_policy_set(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser_service: State<'_, browser_service::BrowserServiceHost>,
    request: CommandEnvelope<browser_service::settings::BrowserSitePolicySetRequest>,
) -> Result<
    CommandResponseEnvelope<browser_service::settings::BrowserSitePolicySnapshot>,
    &'static str,
> {
    validate_browser_service_management_request(
        &request,
        browser_service::settings::BROWSER_SERVICE_SITE_POLICY_SET_COMMAND,
    )?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let payload = request.payload;
    let snapshot = browser_service.set_site_policy(
        &identity,
        &mode,
        payload.expected_generation,
        &payload.origin,
        payload.policy,
    )?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn browser_service_site_policy_delete(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    browser_service: State<'_, browser_service::BrowserServiceHost>,
    request: CommandEnvelope<browser_service::settings::BrowserSitePolicyDeleteRequest>,
) -> Result<
    CommandResponseEnvelope<browser_service::settings::BrowserSitePolicyDeleteResult>,
    &'static str,
> {
    validate_browser_service_management_request(
        &request,
        browser_service::settings::BROWSER_SERVICE_SITE_POLICY_DELETE_COMMAND,
    )?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let payload = request.payload;
    let (deleted, snapshot) = browser_service.delete_site_policy(
        &identity,
        &mode,
        payload.expected_generation,
        &payload.origin,
    )?;
    CommandResponseEnvelope::succeeded(
        trace,
        request.command_id,
        browser_service::settings::BrowserSitePolicyDeleteResult { deleted, snapshot },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

fn validate_browser_service_management_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<(), &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    Ok(())
}

fn browser_context(
    identity: &DesktopIdentityState,
) -> Result<Option<browser::BrowserContext>, &'static str> {
    browser::authenticated_browser_context(identity)
}

fn emit_browser_snapshot_response(
    app: &AppHandle,
    response: &CommandResponseEnvelope<BrowserRuntimeSnapshot>,
) {
    if let CommandOutcome::Succeeded { data } = &response.outcome {
        let _ = app.emit_to("main", BROWSER_RUNTIME_CHANGED_CHANNEL, data.clone());
    }
}

fn authenticated_native_projection<P, R>(
    app: &AppHandle,
    request: CommandEnvelope<P>,
    command: &str,
    run: impl FnOnce(&auth::AuthenticatedInterconnectScope, P) -> Result<R, &'static str>,
) -> Result<CommandResponseEnvelope<R>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != command {
        return Err("desktop.invalid_command_name");
    }
    let identity = app.state::<DesktopIdentityState>();
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let result = run(&scope, request.payload)?;
    identity.check_interconnect_scope(&scope)?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn remote_human_display_cache_list(
    app: AppHandle,
    request: CommandEnvelope<remote_human_display_cache::ListRequest>,
) -> Result<CommandResponseEnvelope<remote_human_display_cache::ListResult>, &'static str> {
    authenticated_native_projection(
        &app,
        request,
        remote_human_display_cache::LIST_COMMAND,
        |scope, payload| remote_human_display_cache::list(&app, scope, &payload),
    )
}
#[tauri::command]
fn remote_human_display_cache_read(
    app: AppHandle,
    request: CommandEnvelope<remote_human_display_cache::ReadRequest>,
) -> Result<CommandResponseEnvelope<remote_human_display_cache::ReadResult>, &'static str> {
    authenticated_native_projection(
        &app,
        request,
        remote_human_display_cache::READ_COMMAND,
        |scope, payload| remote_human_display_cache::read(&app, scope, &payload),
    )
}
#[tauri::command]
fn remote_human_display_cache_write(
    app: AppHandle,
    request: CommandEnvelope<remote_human_display_cache::WriteRequest>,
) -> Result<CommandResponseEnvelope<remote_human_display_cache::ReadResult>, &'static str> {
    authenticated_native_projection(
        &app,
        request,
        remote_human_display_cache::WRITE_COMMAND,
        |scope, payload| remote_human_display_cache::write(&app, scope, payload),
    )
}
#[tauri::command]
fn remote_human_display_cache_drop(
    app: AppHandle,
    request: CommandEnvelope<remote_human_display_cache::DropRequest>,
) -> Result<CommandResponseEnvelope<remote_human_display_cache::DropResult>, &'static str> {
    authenticated_native_projection(
        &app,
        request,
        remote_human_display_cache::DROP_COMMAND,
        |scope, payload| remote_human_display_cache::drop_cache(&app, scope, &payload),
    )
}
#[tauri::command]
fn beichen_conversation_file_prepare(
    app: AppHandle,
    request: CommandEnvelope<yichen_contracts::NativeConversationFilePrepareRequestV1>,
) -> Result<
    CommandResponseEnvelope<yichen_contracts::NativeConversationFilePrepareResultV1>,
    &'static str,
> {
    authenticated_native_projection(
        &app,
        request,
        interconnect_runtime::conversation_files_native::PREPARE_COMMAND,
        |scope, payload| {
            interconnect_runtime::conversation_files_native::prepare(&app, scope, &payload)
        },
    )
}
#[tauri::command]
async fn beichen_conversation_file_download(
    app: AppHandle,
    caller: tauri::Webview,
    request: CommandEnvelope<interconnect_runtime::conversation_files_native::DesktopConversationFileDownloadRequest>,
) -> Result<
    CommandResponseEnvelope<yichen_contracts::NativeConversationFileDownloadResultV1>,
    &'static str,
> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != interconnect_runtime::conversation_files_native::DOWNLOAD_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let scope = app.state::<DesktopIdentityState>().try_authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let main_renderer = ipc_caller::is_main_renderer(&caller);
    let window = caller.window();
    let trace = request.trace.child(ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(&scope)?;
        let result = interconnect_runtime::conversation_files_native::download_from_desktop(
            &app, &window, &scope, request.payload, main_renderer, &request.command_id,
        )?;
        let saved = result.status == yichen_contracts::ConversationFileDownloadStatusV1::Saved;
        identity.check_interconnect_scope(&scope)
            .map_err(|code| if saved { "file_picker.effect_uncertain" } else { code })?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result).map_err(|_|
            if saved { "file_picker.effect_uncertain" } else { "desktop.response_envelope_unavailable" })
    }).await.map_err(|_| "file_picker.effect_uncertain")?
}

#[tauri::command]
fn beichen_conversation_attachment_stage(
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    file_picker: State<'_, DesktopFilePickerState>,
    attachments: State<'_, ConversationAttachmentStore>,
    request: CommandEnvelope<BeichenConversationAttachmentStageRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationAttachmentStageResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_ATTACHMENT_STAGE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "beichen.attachment_request_invalid")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let now = ipc::unix_time_ms()?;
    let native = if request.payload.session_id.is_some() {
        Some(identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?)
    } else { None };
    let authority = match (request.payload.session_id.as_deref(), native.as_ref()) {
        (Some(session), Some(scope)) if scope.native.owner_person_id == person_id => {
            identity.check_interconnect_scope(scope)?;
            beichen.validate_native_attachment_session(&person_id, &scope.native.personal_workspace_id,
                session, response_trace.clone())?;
            Some(yichen_transfer::BeichenLocalAttachmentScope::new(&person_id, &scope.native.personal_workspace_id,
                &scope.native.native_principal_id, session).map_err(map_conversation_transfer_error)?)
        }
        (None, None) => None,
        _ => return Err("identity.native_principal_mismatch"),
    };
    let _profile = beichen.try_normal_profile_read(&person_id)?;
    let items = request.payload.item_refs.iter().map(|item| {
        let source = match native.as_ref() {
            Some(scope) => file_picker.resolve_beichen_borrow_source(&person_id, &scope.epoch, item, now)?,
            None => None,
        };
        Ok((item.clone(), source))
    }).collect::<Result<Vec<_>, &'static str>>()?;
    let values = attachments
        .stage_local_conversation_user_files(&person_id, authority.as_ref(), &items, now)
        .map_err(map_conversation_transfer_error)?;
    if let Some(scope) = native.as_ref() {
        if let Err(error) = identity.check_interconnect_scope(scope) {
            for item in &values {
                if matches!(attachments.discard_local_borrowed_attachment(&person_id, &scope.native.native_principal_id,
                    &scope.native.personal_workspace_id, &item.attachment_id), Ok(false)) {
                    let _ = attachments.discard(&person_id, &item.attachment_id, now);
                }
            }
            return Err(error);
        }
    }
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        BeichenConversationAttachmentStageResult {
            attachments: values,
        },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn beichen_conversation_voice_stage(
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    attachments: State<'_, ConversationAttachmentStore>,
    request: CommandEnvelope<BeichenConversationVoiceStageRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationVoiceStageResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_VOICE_STAGE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "beichen.voice_request_invalid")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let wav = Base64::decode_vec(&request.payload.wav_base64)
        .map_err(|_| "beichen.voice_request_invalid")?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let _profile = beichen.try_normal_profile_read(&person_id)?;
    let attachment = attachments
        .stage_voice_wav(&person_id, &wav, ipc::unix_time_ms()?)
        .map_err(map_conversation_transfer_error)?;
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        BeichenConversationVoiceStageResult { attachment },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

fn default_vision_control_target_kind() -> String {
    "display".to_owned()
}

fn validate_vision_control_target_fields(
    target_kind: &str,
    target_id: Option<&str>,
    require_target_id: bool,
) -> Result<(), &'static str> {
    if !matches!(target_kind, "display" | "window") {
        return Err("beichen.vision_control_target_invalid");
    }
    let Some(target_id) = target_id else {
        return if require_target_id {
            Err("beichen.vision_control_target_invalid")
        } else {
            Ok(())
        };
    };
    if target_id.is_empty()
        || target_id.len() > VISION_CONTROL_TARGET_ID_MAX_BYTES
        || target_id.contains('\0')
    {
        return Err("beichen.vision_control_target_invalid");
    }
    Ok(())
}

fn map_vision_control_cli_status(
    status: &std::process::ExitStatus,
    failed_error: &'static str,
) -> &'static str {
    if status.code() == Some(5) {
        "beichen.vision_control_target_unavailable"
    } else {
        failed_error
    }
}

fn map_vision_utility_error(
    error: vision_utility::VisionUtilityError,
    platform_error: &'static str,
    runtime_error: &'static str,
    failed_error: &'static str,
    output_error: &'static str,
) -> &'static str {
    match error {
        vision_utility::VisionUtilityError::PlatformUnsupported => platform_error,
        vision_utility::VisionUtilityError::RuntimeUnavailable => runtime_error,
        vision_utility::VisionUtilityError::OutputTooLarge => output_error,
        vision_utility::VisionUtilityError::SpawnFailed
        | vision_utility::VisionUtilityError::TimedOut
        | vision_utility::VisionUtilityError::Cancelled
        | vision_utility::VisionUtilityError::OutputUnavailable => failed_error,
    }
}

#[tauri::command]
fn beichen_vision_control_targets_list(
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    request: CommandEnvelope<BeichenVisionControlTargetsListPayload>,
) -> Result<CommandResponseEnvelope<BeichenVisionControlTargetCatalog>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != VISION_CONTROL_TARGETS_LIST_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let _profile = beichen.try_normal_profile_read(&person_id)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let output = vision_utility::run(
        &beichen,
        "quick-capture",
        [std::ffi::OsString::from("--list-targets")],
        Duration::from_secs(8),
        VISION_CONTROL_TARGETS_MAX_OUTPUT_BYTES as u64,
    )
    .map_err(|error| {
        map_vision_utility_error(
            error,
            "beichen.vision_control_targets_platform",
            "beichen.vision_control_targets_module",
            "beichen.vision_control_targets_failed",
            "beichen.vision_control_targets_output_too_large",
        )
    })?;
    if !output.status.success() {
        return Err(map_vision_control_cli_status(
            &output.status,
            "beichen.vision_control_targets_failed",
        ));
    }
    let catalog = serde_json::from_slice::<BeichenVisionControlTargetCatalog>(&output.stdout)
        .map_err(|_| "beichen.vision_control_targets_invalid_output")?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, catalog)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn beichen_vision_control_target_validate(
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    request: CommandEnvelope<BeichenVisionControlTargetValidatePayload>,
) -> Result<CommandResponseEnvelope<BeichenVisionControlTargetValidateResult>, &'static str> {
    use yichen_webview_native::VisionCaptureTargetError;

    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != VISION_CONTROL_TARGET_VALIDATE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    validate_vision_control_target_fields(
        &request.payload.target_kind,
        Some(&request.payload.target_id),
        true,
    )?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let _profile = beichen.try_normal_profile_read(&person_id)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    yichen_webview_native::validate_vision_capture_target(
        &request.payload.target_kind,
        &request.payload.target_id,
    )
    .map_err(|error| match error {
        VisionCaptureTargetError::PlatformUnsupported => {
            "beichen.vision_control_targets_platform"
        }
        VisionCaptureTargetError::Unavailable => "beichen.vision_control_target_unavailable",
        VisionCaptureTargetError::ProbeFailed => "beichen.vision_control_target_validate_failed",
    })?;
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        BeichenVisionControlTargetValidateResult {
            kind: request.payload.target_kind,
            target_id: request.payload.target_id,
            available: true,
        },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn beichen_conversation_screen_capture_stage(
    webview: tauri::Webview,
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    vision_control: State<'_, agent_bridge::DesktopVisionControlState>,
    attachments: State<'_, ConversationAttachmentStore>,
    request: CommandEnvelope<BeichenConversationScreenCaptureStagePayload>,
) -> Result<CommandResponseEnvelope<BeichenConversationVoiceStageResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_SCREEN_CAPTURE_STAGE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let poll = request.payload.poll.as_ref();
    if let Some(poll) = poll {
        if !ipc_caller::is_main_renderer(&webview) {
            return Err("vision_control.native_panel_required");
        }
        vision_poll::validate_request_id(&poll.request_id)?;
    }
    if !matches!(
        request.payload.resolution.as_str(),
        "720p" | "1080p" | "2k" | "4k"
    ) {
        return Err("beichen.conversation_screen_capture_invalid");
    }
    validate_vision_control_target_fields(
        &request.payload.target_kind,
        request.payload.target_id.as_deref(),
        false,
    )?;
    let scope = identity.authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let person_id = &scope.native.owner_person_id;
    let workspace_id = &scope.native.personal_workspace_id;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let _profile = beichen.try_normal_profile_read(person_id)?;
    let _operation = vision_control.try_operation()?;
    let session = vision_control.authorized_session(person_id, workspace_id)?;
    if !session.matches_scope(&scope) || poll.is_some_and(|binding| binding.observation_id != session.session_id)
        || !session.matches_capture_request(
        &request.payload.resolution,
        &request.payload.target_kind,
        request.payload.target_id.as_deref(),
    ) || session.generation != agent_bridge::vision_runtime_generation(&beichen, person_id)?
    {
        return Err("vision_control.session_ended");
    }
    let capture = vision_utility::capture_conversation_png(
        &beichen,
        person_id,
        &request.payload.resolution,
        &request.payload.target_kind,
        request.payload.target_id.as_deref(),
    )
    .map_err(|error| {
        use vision_utility::ConversationPngCaptureError as CaptureError;
        match error {
            CaptureError::CacheUnavailable => "beichen.conversation_screen_capture_cache",
            CaptureError::NonceUnavailable(code) => code,
            CaptureError::Utility(error) => map_vision_utility_error(
                error,
                "beichen.conversation_screen_capture_platform",
                "beichen.conversation_screen_capture_module",
                "beichen.conversation_screen_capture_failed",
                "beichen.conversation_screen_capture_failed",
            ),
            CaptureError::UtilityExit(status) => {
                map_vision_control_cli_status(&status, "beichen.conversation_screen_capture_failed")
            }
            CaptureError::PngUnavailable => "beichen.conversation_screen_capture_failed",
        }
    })?;
    if session.generation != agent_bridge::vision_runtime_generation(&beichen, person_id)?
        || !vision_control.session_is_current(&session)
    {
        return Err("vision_control.session_ended");
    }
    agent_bridge::DesktopVisionControlState::validate_capture(
        &session,
        &capture.metadata_json,
        &capture.png_bytes,
    )?;
    identity.check_interconnect_scope(&scope)?;
    if !vision_control.session_is_current(&session) {
        return Err("vision_control.session_ended");
    }
    let now = ipc::unix_time_ms()?;
    let attachment = attachments
        .stage_image_png(person_id, &capture.png_bytes, now)
        .map_err(map_conversation_transfer_error)?;
    if let Err(code) = vision_control.record_staged_capture(
        &session, &attachment.attachment_id, poll.map(|binding| binding.request_id.as_str()),
    ) {
        let _ = attachments.discard(person_id, &attachment.attachment_id, now);
        return Err(code);
    }
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        BeichenConversationVoiceStageResult { attachment },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn beichen_vision_control_cache_capture(
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    vision_control: State<'_, agent_bridge::DesktopVisionControlState>,
    request: CommandEnvelope<BeichenVisionControlCacheCapturePayload>,
) -> Result<CommandResponseEnvelope<BeichenVisionControlCacheCaptureResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != VISION_CONTROL_CACHE_CAPTURE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    if !matches!(
        request.payload.resolution.as_str(),
        "720p" | "1080p" | "2k" | "4k"
    ) {
        return Err("beichen.vision_control_cache_invalid");
    }
    if request.payload.purpose.is_empty() || request.payload.purpose.len() > 64 {
        return Err("beichen.vision_control_cache_invalid");
    }
    // Keep the module cache bounded even when an older frontend submits a
    // larger persisted setting.  Normalization here is the final enforcement
    // point for all Tauri callers.
    let max_files = request
        .payload
        .max_files
        .min(VISION_CONTROL_CACHE_MAX_FILES);
    let cleanup_count = request.payload.cleanup_count.min(max_files);
    if max_files == 0 || cleanup_count == 0 {
        return Err("beichen.vision_control_cache_invalid");
    }
    validate_vision_control_target_fields(
        &request.payload.target_kind,
        request.payload.target_id.as_deref(),
        false,
    )?;
    let (person_id, workspace_id) = identity
        .authenticated_component_context()?
        .ok_or("identity.authentication_required")?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let _profile = beichen.try_normal_profile_read(&person_id)?;
    let session = vision_control.authorized_session(&person_id, &workspace_id)?;
    if !session.matches_capture_request(
        &request.payload.resolution,
        &request.payload.target_kind,
        request.payload.target_id.as_deref(),
    ) || !vision_control.session_is_current(&session)
        || session.generation != agent_bridge::vision_runtime_generation(&beichen, &person_id)?
    {
        return Err("vision_control.session_ended");
    }
    let mut arguments = vec![
        std::ffi::OsString::from("--cache"),
        std::ffi::OsString::from("--cache-scope"),
        std::ffi::OsString::from(person_id.as_str()),
        std::ffi::OsString::from("--resolution"),
        std::ffi::OsString::from(&request.payload.resolution),
        std::ffi::OsString::from("--purpose"),
        std::ffi::OsString::from(&request.payload.purpose),
        std::ffi::OsString::from("--max-files"),
        std::ffi::OsString::from(max_files.to_string()),
        std::ffi::OsString::from("--cleanup-count"),
        std::ffi::OsString::from(cleanup_count.to_string()),
        std::ffi::OsString::from("--target-kind"),
        std::ffi::OsString::from(&request.payload.target_kind),
    ];
    if let Some(target_id) = request.payload.target_id.as_deref() {
        arguments.push(std::ffi::OsString::from("--target-id"));
        arguments.push(std::ffi::OsString::from(target_id));
    }
    let output = vision_utility::run(
        &beichen,
        "quick-capture",
        arguments,
        Duration::from_secs(20),
        4_096,
    )
    .map_err(|error| {
        map_vision_utility_error(
            error,
            "beichen.vision_control_cache_platform",
            "beichen.vision_control_cache_module",
            "beichen.vision_control_cache_failed",
            "beichen.vision_control_cache_failed",
        )
    })?;
    if !output.status.success() {
        return Err(map_vision_control_cli_status(
            &output.status,
            "beichen.vision_control_cache_failed",
        ));
    }
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        BeichenVisionControlCacheCaptureResult { ok: true },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
async fn beichen_conversation_attachment_save_as(
    app: AppHandle,
    window: tauri::Window,
    request: CommandEnvelope<BeichenConversationAttachmentSaveAsRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationAttachmentSaveAsResult>, &'static str> {
    #[cfg(windows)]
    let scope = app.state::<DesktopIdentityState>().try_authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    tauri::async_runtime::spawn_blocking(move || beichen_attachment_save_blocking(
        &app, &window, request,
        #[cfg(windows)]
        scope,
    )).await.map_err(|_| "file_picker.effect_uncertain")?
}

fn beichen_attachment_save_blocking(
    app: &AppHandle,
    window: &tauri::Window,
    request: CommandEnvelope<BeichenConversationAttachmentSaveAsRequest>,
    #[cfg(windows)] scope: auth::AuthenticatedInterconnectScope,
) -> Result<CommandResponseEnvelope<BeichenConversationAttachmentSaveAsResult>, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let beichen = app.state::<DesktopBeichenState>();
    let attachments = app.state::<ConversationAttachmentStore>();
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_ATTACHMENT_SAVE_AS_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "beichen.attachment_request_invalid")?;
    #[cfg(windows)]
    identity.check_interconnect_scope(&scope)?;
    #[cfg(windows)]
    let person_id = scope.native.owner_person_id.clone();
    #[cfg(not(windows))]
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let now_unix_ms = ipc::unix_time_ms()?;
    let attachment = {
        let _profile = beichen.try_normal_profile_read(&person_id)?;
        attachments
            .attachment(&person_id, &request.payload.attachment_id, now_unix_ms)
            .map_err(map_conversation_transfer_error)?
    };
    #[cfg(windows)]
    let picker = app.state::<DesktopFilePickerState>();
    #[cfg(windows)]
    let dialog_permit = picker.begin_native_save_dialog()?;
    #[cfg(windows)]
    identity.check_interconnect_scope(&scope)?;
    let target = app
        .dialog()
        .file()
        .set_parent(window)
        .set_title("保存北辰中枢（AI）发来的文件")
        .set_file_name(&attachment.display_name)
        .blocking_save_file();
    let cancelled = || CommandResponseEnvelope::succeeded(
            response_trace.clone(),
            request.command_id.clone(),
            BeichenConversationAttachmentSaveAsResult {
                status: BeichenConversationAttachmentSaveAsStatus::Cancelled,
                transfer_id: None,
                target_display_name: None,
                size_bytes: None,
            },
        )
        .map_err(|_| "desktop.response_envelope_unavailable");
    let Some(target) = target else { return cancelled(); };
    let target_path = target
        .into_path()
        .map_err(|_| "beichen.attachment_target_invalid")?;
    #[cfg(windows)]
    let result = {
        let mut authority = file_picker::NativeLocalSaveAuthority::beichen(&identity, &scope, &beichen);
        let selected = yichen_files::local_save::LocalSaveTarget::from_native_file_dialog(target_path)
            .map_err(|_| "beichen.attachment_target_invalid")?;
        let Some(selected) = file_picker::NativeLocalSaveSelection::confirm(selected, window, &authority)? else {
            return cancelled();
        };
        drop(dialog_permit);
        let result = attachments.save_qualified_as(
            &person_id, &request.payload.attachment_id, selected.target, selected.owner.as_ref(),
            &format!("beichen-save/{}", request.command_id), ipc::unix_time_ms()?, &mut authority,
        ).map_err(|error| {
            if error.effect_uncertain() { "file_picker.effect_uncertain" } else { map_conversation_transfer_error(error) }
        })?;
        authority.check().map_err(|_| "file_picker.effect_uncertain")?;
        result
    };
    #[cfg(not(windows))]
    let result = {
        let _profile = beichen.try_normal_profile_read(&person_id)?;
        attachments
            .save_as(
                &person_id,
                &request.payload.attachment_id,
                &target_path,
                ipc::unix_time_ms()?,
            )
            .map_err(map_conversation_transfer_error)?
    };
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn beichen_conversation_attachment_discard(
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    attachments: State<'_, ConversationAttachmentStore>,
    request: CommandEnvelope<BeichenConversationAttachmentDiscardRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationAttachmentDiscardResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_ATTACHMENT_DISCARD_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "beichen.attachment_request_invalid")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let _profile = beichen.try_normal_profile_read(&person_id)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let attachment_id = request.payload.attachment_id;
    let native = identity.authenticated_native_identity_context()?.ok_or("identity.authentication_required")?;
    if native.owner_person_id != person_id { return Err("identity.native_principal_mismatch"); }
    if !attachments.discard_local_borrowed_attachment(&person_id, &native.native_principal_id,
        &native.personal_workspace_id, &attachment_id).map_err(map_conversation_transfer_error)? {
        attachments.discard(&person_id, &attachment_id, ipc::unix_time_ms()?).map_err(map_conversation_transfer_error)?;
    }
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        BeichenConversationAttachmentDiscardResult { attachment_id },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn beichen_conversation_attachment_favorite(
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    attachments: State<'_, ConversationAttachmentStore>,
    request: CommandEnvelope<BeichenConversationAttachmentFavoriteRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationAttachmentFavoriteResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_ATTACHMENT_FAVORITE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "beichen.attachment_request_invalid")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let _profile = beichen.try_normal_profile_read(&person_id)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let attachment = attachments
        .favorite(
            &person_id,
            &request.payload.attachment_id,
            ipc::unix_time_ms()?,
        )
        .map_err(map_conversation_transfer_error)?;
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        BeichenConversationAttachmentFavoriteResult { attachment },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn beichen_conversation_attachment_preview_open(
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    attachments: State<'_, ConversationAttachmentStore>,
    request: CommandEnvelope<BeichenConversationAttachmentPreviewOpenRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationAttachmentPreviewOpenResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_ATTACHMENT_PREVIEW_OPEN_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "beichen.attachment_request_invalid")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let _profile = beichen.try_normal_profile_read(&person_id)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let lease = attachments
        .open_preview(
            &person_id,
            &request.payload.attachment_id,
            ipc::unix_time_ms()?,
        )
        .map_err(map_conversation_transfer_error)?;
    let result = BeichenConversationAttachmentPreviewOpenResult {
        url: conversation_attachment_preview_url(&lease.preview_id),
        preview_id: lease.preview_id,
        mime_type: lease.mime_type,
        size_bytes: lease.size_bytes,
    };
    result
        .validate()
        .map_err(|_| "beichen.attachment_preview_unavailable")?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn beichen_conversation_attachment_preview_release(
    identity: State<'_, DesktopIdentityState>,
    beichen: State<'_, DesktopBeichenState>,
    attachments: State<'_, ConversationAttachmentStore>,
    request: CommandEnvelope<BeichenConversationAttachmentPreviewReleaseRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationAttachmentPreviewReleaseResult>, &'static str>
{
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_ATTACHMENT_PREVIEW_RELEASE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "beichen.attachment_request_invalid")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let _profile = beichen.try_normal_profile_read(&person_id)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let preview_id = request.payload.preview_id;
    attachments
        .release_preview(&person_id, &preview_id)
        .map_err(map_conversation_transfer_error)?;
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        BeichenConversationAttachmentPreviewReleaseResult { preview_id },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

fn conversation_attachment_preview_url(preview_id: &str) -> String {
    #[cfg(any(windows, target_os = "android"))]
    {
        format!("http://yichen-attachment.localhost/{preview_id}")
    }
    #[cfg(not(any(windows, target_os = "android")))]
    {
        format!("yichen-attachment://localhost/{preview_id}")
    }
}

fn conversation_attachment_protocol(
    context: tauri::UriSchemeContext<'_, tauri::Wry>,
    request: tauri::http::Request<Vec<u8>>,
    responder: tauri::UriSchemeResponder,
) {
    let webview_label = context.webview_label().to_owned();
    let app = context.app_handle().clone();
    std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
        responder.respond(conversation_attachment_protocol_response(
            &webview_label,
            &app,
            request,
        ));
    }));
}

fn conversation_attachment_protocol_response(
    webview_label: &str,
    app: &AppHandle,
    request: tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::{Method, StatusCode, header};

    if webview_label != "main" {
        return preview_protocol_error(StatusCode::FORBIDDEN);
    }
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return tauri::http::Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "GET, HEAD")
            .body(Vec::new())
            .unwrap_or_else(|_| preview_protocol_error(StatusCode::INTERNAL_SERVER_ERROR));
    }
    let preview_id = request.uri().path().trim_matches('/');
    if preview_id.is_empty()
        || !preview_id.starts_with("preview-")
        || !preview_id.is_ascii()
        || preview_id.chars().any(char::is_whitespace)
    {
        return preview_protocol_error(StatusCode::NOT_FOUND);
    }
    let now_unix_ms = match ipc::unix_time_ms() {
        Ok(value) => value,
        Err(_) => return preview_protocol_error(StatusCode::SERVICE_UNAVAILABLE),
    };
    let identity = app.state::<DesktopIdentityState>();
    let Ok(Some(person_id)) = identity.authenticated_person_id() else {
        return preview_protocol_error(StatusCode::FORBIDDEN);
    };
    let beichen = app.state::<DesktopBeichenState>();
    let Ok(_profile) = beichen.try_normal_profile_read(&person_id) else {
        return preview_protocol_error(StatusCode::SERVICE_UNAVAILABLE);
    };
    let attachments = app.state::<ConversationAttachmentStore>();
    if request.method() == Method::HEAD {
        let metadata = match attachments.preview_metadata(preview_id, now_unix_ms) {
            Ok(value) => value,
            Err(_) => return preview_protocol_error(StatusCode::NOT_FOUND),
        };
        return tauri::http::Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, metadata.mime_type)
            .header(header::CONTENT_LENGTH, metadata.size_bytes.to_string())
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CACHE_CONTROL, "no-store")
            .header("x-content-type-options", "nosniff")
            .header(header::CONTENT_DISPOSITION, "inline")
            .body(Vec::new())
            .unwrap_or_else(|_| preview_protocol_error(StatusCode::INTERNAL_SERVER_ERROR));
    }
    let requested_range = match parse_attachment_preview_range(
        request
            .headers()
            .get(header::RANGE)
            .and_then(|value| value.to_str().ok()),
    ) {
        Ok(value) => value,
        Err(()) => return preview_protocol_error(StatusCode::RANGE_NOT_SATISFIABLE),
    };
    let content = match attachments.read_preview(preview_id, requested_range, now_unix_ms) {
        Ok(value) => value,
        Err(error)
            if requested_range.is_some() && error.kind() == TransferErrorKind::InvalidRequest =>
        {
            return preview_protocol_error(StatusCode::RANGE_NOT_SATISFIABLE);
        }
        Err(_) => return preview_protocol_error(StatusCode::NOT_FOUND),
    };
    preview_protocol_response(
        if requested_range.is_some() {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        },
        &content.mime_type,
        content.total_size_bytes,
        requested_range.map(|_| (content.range_start, content.range_end)),
        content.bytes,
    )
}

fn parse_attachment_preview_range(value: Option<&str>) -> Result<Option<(u64, Option<u64>)>, ()> {
    let Some(value) = value else {
        return Ok(None);
    };
    let bytes = value.strip_prefix("bytes=").ok_or(())?;
    if bytes.contains(',') {
        return Err(());
    }
    let (start, end) = bytes.split_once('-').ok_or(())?;
    if start.is_empty() || !start.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(());
    }
    let start = start.parse::<u64>().map_err(|_| ())?;
    let end = if end.is_empty() {
        None
    } else if end.bytes().all(|byte| byte.is_ascii_digit()) {
        Some(end.parse::<u64>().map_err(|_| ())?)
    } else {
        return Err(());
    };
    if end.is_some_and(|end| end < start) {
        return Err(());
    }
    Ok(Some((start, end)))
}

fn preview_protocol_response(
    status: tauri::http::StatusCode,
    mime_type: &str,
    total_size_bytes: u64,
    range: Option<(u64, u64)>,
    body: Vec<u8>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::header;

    let mut builder = tauri::http::Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime_type)
        .header(header::CONTENT_LENGTH, body.len().to_string())
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .header(header::CONTENT_DISPOSITION, "inline");
    if let Some((start, end)) = range {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total_size_bytes}"),
        );
    }
    builder
        .body(body)
        .unwrap_or_else(|_| preview_protocol_error(tauri::http::StatusCode::INTERNAL_SERVER_ERROR))
}

fn preview_protocol_error(status: tauri::http::StatusCode) -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder()
        .status(status)
        .header(tauri::http::header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .body(Vec::new())
        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
}

#[cfg(test)]
mod conversation_attachment_protocol_tests {
    use super::{ensure_local_personal_beichen_workspace, parse_attachment_preview_range};

    #[test]
    fn parses_single_bounded_and_open_ranges() {
        assert_eq!(parse_attachment_preview_range(None), Ok(None));
        assert_eq!(
            parse_attachment_preview_range(Some("bytes=2-8")),
            Ok(Some((2, Some(8))))
        );
        assert_eq!(
            parse_attachment_preview_range(Some("bytes=9-")),
            Ok(Some((9, None)))
        );
    }

    #[test]
    fn rejects_suffix_multiple_and_reverse_ranges() {
        for value in ["bytes=-8", "bytes=1-2,4-5", "bytes=8-2", "items=0-1"] {
            assert!(
                parse_attachment_preview_range(Some(value)).is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn personal_beichen_rejects_remote_workspace_history_and_sends() {
        let local = "local.personal.workspace";
        assert_eq!(
            ensure_local_personal_beichen_workspace(local, local),
            Ok(())
        );
        assert_eq!(
            ensure_local_personal_beichen_workspace(local, "server.workspace"),
            Err("beichen.remote_workspace_unsupported")
        );
        assert_eq!(
            ensure_local_personal_beichen_workspace(local, "trusted.device.workspace"),
            Err("beichen.remote_workspace_unsupported")
        );
    }
}

fn map_conversation_transfer_error(error: yichen_transfer::TransferError) -> &'static str {
    match error.kind() {
        TransferErrorKind::InvalidRequest | TransferErrorKind::FileRequired => {
            "beichen.attachment_request_invalid"
        }
        TransferErrorKind::ReferenceRejected => "beichen.attachment_reference_rejected",
        TransferErrorKind::StorageIntegrity | TransferErrorKind::SourceChanged => {
            "beichen.attachment_integrity_failed"
        }
        TransferErrorKind::RandomUnavailable
        | TransferErrorKind::IoFailure
        | TransferErrorKind::CommitFailed
        | TransferErrorKind::StorageUnavailable
        | TransferErrorKind::ControlUnavailable
        | TransferErrorKind::RequestNotFound
        | TransferErrorKind::NetworkInterrupted
        | TransferErrorKind::CheckpointInvalid
        | TransferErrorKind::CheckpointConflict
        | TransferErrorKind::ConcurrencyUnavailable => "beichen.attachment_transfer_failed",
    }
}

fn ensure_local_personal_beichen_workspace(
    local_workspace_id: &str,
    requested_workspace_id: &str,
) -> Result<(), &'static str> {
    if local_workspace_id == requested_workspace_id {
        Ok(())
    } else {
        Err("beichen.remote_workspace_unsupported")
    }
}

fn repair_evidence_session_id(session_id: &str) -> String {
    use sha2::{Digest, Sha256};

    format!("repair-{:x}", Sha256::digest(session_id.as_bytes()))
}

fn repair_evidence_activity_scope(session_id: &str) -> String {
    format!("conversation:{}", repair_evidence_session_id(session_id))
}

#[cfg(test)]
mod repair_evidence_projection_tests {
    use super::{repair_evidence_activity_scope, repair_evidence_session_id};

    #[test]
    fn legal_session_with_path_characters_projects_to_bounded_safe_ids() {
        let session_id = repair_evidence_session_id("page/chat/room?thread=1");
        let activity_scope = repair_evidence_activity_scope("page/chat/room?thread=1");
        assert!(session_id.starts_with("repair-"));
        assert_eq!(session_id.len(), 71);
        assert_eq!(activity_scope, format!("conversation:{session_id}"));
        assert!(
            activity_scope
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric()
                    || matches!(byte, b'.' | b'_' | b':' | b'-'))
        );
    }
}

struct BeichenConversationWorkerInput {
    request_id: String,
    trace: TraceContext,
    payload: serde_json::Value,
    user_attachments: Vec<yichen_contracts::BeichenConversationAttachment>,
    tool_visibility: Option<yichen_tool_registry::YichenToolVisibilityContext>,
    native_browser_identity: Option<auth::AuthenticatedInterconnectScope>,
    host_command_operator: bool,
    cancellation: std::sync::Arc<std::sync::atomic::AtomicBool>,
    repair_mode: bool,
    vision_poll: Option<vision_poll::VisionPollRunBinding>,
}

fn sidecar_conversation_interaction(
    payload: &serde_json::Value,
) -> Result<BeichenConversationInteraction, &'static str> {
    let kind = match payload.get("kind").and_then(serde_json::Value::as_str) {
        Some("input_request") => BeichenConversationInteractionKind::Input,
        Some("confirmation_request") => BeichenConversationInteractionKind::Confirmation,
        _ => return Err("beichen.interaction_payload_invalid"),
    };
    let interaction = BeichenConversationInteraction {
        run_id: payload
            .get("run_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        interaction_id: payload
            .get("interaction_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        kind,
        prompt: payload
            .get("prompt")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        subject: payload
            .get("subject")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        options: payload
            .get("options")
            .map(|value| {
                serde_json::from_value(value.clone())
                    .map_err(|_| "beichen.interaction_payload_invalid")
            })
            .transpose()?,
        expected_format: payload
            .get("expected_format")
            .filter(|value| !value.is_null())
            .cloned(),
        expires_at_unix_ms: payload
            .get("expires_at_unix_ms")
            .and_then(serde_json::Value::as_u64),
        metadata: payload
            .get("metadata")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({})),
    };
    interaction
        .validate()
        .map_err(|_| "beichen.interaction_payload_invalid")?;
    Ok(interaction)
}

#[cfg(test)]
#[test]
fn sidecar_conversation_interaction_projects_only_typed_input_options() {
    let mut payload = serde_json::json!({
        "kind": "input_request", "run_id": "run-1", "interaction_id": "input-1",
        "prompt": "请选择交付格式", "options": ["保留原格式", "Markdown"]
    });
    assert_eq!(
        sidecar_conversation_interaction(&payload)
            .unwrap()
            .options
            .unwrap(),
        vec!["保留原格式".to_owned(), "Markdown".to_owned()]
    );
    payload["options"] = serde_json::json!(["保留原格式", 2]);
    assert!(sidecar_conversation_interaction(&payload).is_err());
    payload["subject"] = serde_json::json!("原操作");
    payload["kind"] = serde_json::json!("confirmation_request");
    payload["options"] = serde_json::json!(["替换操作"]);
    assert!(sidecar_conversation_interaction(&payload).is_err());
    payload.as_object_mut().unwrap().remove("options");
    assert!(sidecar_conversation_interaction(&payload).is_ok());
}

fn local_beichen_attachment_gateway(
    app: &AppHandle, request_id: &str, payload: &serde_json::Value,
) -> Option<beichen::BeichenLocalAttachmentGateway> {
    let identity = app.state::<DesktopIdentityState>();
    let native = identity.authenticated_interconnect_scope().ok().flatten()?;
    let session = payload.get("session_id")?.as_str()?;
    if payload.get("actor_id")?.as_str()? != native.native.owner_person_id
        || payload.get("workspace_id")?.as_str()? != native.native.personal_workspace_id
        || payload.get("native_principal_id")?.as_str()? != native.native.native_principal_id {
        return None;
    }
    let scope = yichen_transfer::BeichenLocalAttachmentScope::new(&native.native.owner_person_id,
        &native.native.personal_workspace_id, &native.native.native_principal_id, session).ok()?;
    let app = app.clone();
    let expected_request = request_id.to_owned();
    Some(std::sync::Arc::new(move |request: &yichen_contracts::SidecarHostRequest| {
        const DENIED: &str = "beichen.attachment_unavailable";
        if request.parent_request_id != expected_request { return Err(DENIED); }
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(&native).map_err(|_| DENIED)?;
        let store = app.state::<ConversationAttachmentStore>();
        let values = request.payload.as_object().ok_or(DENIED)?;
        let number = |key| values.get(key).and_then(serde_json::Value::as_u64).ok_or(DENIED);
        let result = match request.operation.as_str() {
            "beichen.local_attachment.describe" if values.len() == 1 => {
                let id = values.get("attachment_id").and_then(serde_json::Value::as_str).ok_or(DENIED)?;
                let (path, size) = store.describe_local_borrowed_attachment(&scope, id).map_err(|_| DENIED)?;
                serde_json::json!({"path": path, "size_bytes": size})
            }
            "beichen.local_attachment.read_text" if values.len() == 4 => {
                let path = values.get("path").and_then(serde_json::Value::as_str).ok_or(DENIED)?;
                let read = store.read_local_borrowed_text(&scope, path, number("start_line")?,
                    number("max_lines")?, number("max_bytes")?).map_err(|_| DENIED)?;
                serde_json::json!({"read": read})
            }
            "beichen.local_attachment.read_note_range" if values.len() == 5 || values.len() == 6 => {
                use base64::{Engine as _, engine::general_purpose::STANDARD};
                let id = values.get("attachment_id").and_then(serde_json::Value::as_str).ok_or(DENIED)?;
                let transfer_id = values.get("transfer_id").and_then(serde_json::Value::as_str).ok_or(DENIED)?;
                let size = number("size_bytes")?;
                let offset = number("offset")?;
                let length = u32::try_from(number("length")?).map_err(|_| DENIED)?;
                let signature = if values.len() == 6 {
                    Some(values.get("cached_signature").and_then(serde_json::Value::as_str).ok_or(DENIED)?)
                } else { None };
                let bytes = store.read_local_note_range(&scope, id, transfer_id, size, offset, length, signature, ipc::unix_time_ms()?)
                    .map_err(|_| DENIED)?;
                serde_json::json!({"attachment_id": id, "offset": offset, "bytes_base64": STANDARD.encode(bytes)})
            }
            _ => return Err(DENIED),
        };
        identity.check_interconnect_scope(&native).map_err(|_| DENIED)?;
        Ok(result)
    }))
}

fn spawn_beichen_conversation_worker(app: AppHandle, input: BeichenConversationWorkerInput) {
    let BeichenConversationWorkerInput {
        request_id,
        trace,
        payload,
        user_attachments,
        tool_visibility,
        native_browser_identity,
        host_command_operator,
        cancellation,
        repair_mode,
        vision_poll,
    } = input;
    std::thread::spawn(move || {
        let state = app.state::<DesktopBeichenState>();
        let event_sequence = std::cell::Cell::new(0_u64);
        let delivery_updates = std::cell::RefCell::new(Vec::<BeichenConversationUpdate>::new());
        let pending_interaction = std::cell::RefCell::new(None::<BeichenConversationInteraction>);
        let worker_person_id = payload
            .get("actor_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let worker_session_id = payload
            .get("session_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let worker_user_text = beichen_conversation_inbox::conversation_user_display_text(&payload);
        let attachment_error = std::cell::RefCell::new(None::<String>);
        let response_identity = native_browser_identity.as_ref().filter(|scope| {
            worker_person_id == scope.native.owner_person_id
                && payload.get("workspace_id").and_then(serde_json::Value::as_str) == Some(scope.native.personal_workspace_id.as_str())
                && payload.get("native_principal_id").and_then(serde_json::Value::as_str) == Some(scope.native.native_principal_id.as_str())
        }).cloned();
        let staged_response_ids = std::cell::RefCell::new(std::collections::HashSet::<String>::new());
        let attachment_gateway = if repair_mode || vision_poll.is_some() {
            None
        } else {
            local_beichen_attachment_gateway(&app, &request_id, &payload)
        };
        let result = state.run_conversation_with_local_attachments(
            BeichenConversationRunInput {
                request_id: request_id.clone(),
                trace: trace.clone(),
                payload,
                visibility: tool_visibility,
                cancellation,
            },
            attachment_gateway,
            native_browser_identity.map(|scope| (app.clone(), scope)),
            host_command_operator,
            vision_poll.as_ref().map(|binding| (app.clone(), binding.clone())),
            || {
                let mut sequence = event_sequence.get();
                let update = BeichenConversationUpdate {
                    request_id: request_id.clone(),
                    sidecar_sequence: None,
                    kind: BeichenConversationUpdateKind::Started,
                    completion_reason: None,
                    cot_enabled: None,
                    text: None,
                    code: None,
                    attachment: None,
                    progress: None,
                    interaction: None,
                };
                if host_command_operator && !repair_mode && vision_poll.is_none() && response_identity.is_some() {
                    // The renderer may miss the admission event while closed.
                    // Its exact approval/resume is retired on durable replay too.
                    delivery_updates.borrow_mut().push(update.clone());
                }
                let _ = emit_beichen_update(&app, &trace, &mut sequence, update);
                event_sequence.set(sequence);
            },
            |event| {
                let mut sequence = event_sequence.get();
                if matches!(
                    event
                        .payload
                        .get("kind")
                        .and_then(serde_json::Value::as_str),
                    Some("input_request" | "confirmation_request")
                ) {
                    match sidecar_conversation_interaction(&event.payload) {
                        Ok(interaction) => {
                            pending_interaction.replace(Some(interaction));
                        }
                        Err(code) => {
                            attachment_error
                                .borrow_mut()
                                .get_or_insert_with(|| code.to_owned());
                        }
                    }
                    return;
                }
                let frame_kind = event.payload.get("kind").and_then(serde_json::Value::as_str);
                if matches!(frame_kind, Some("attachment" | "native_attachment_replay")) {
                    let delivered_replay = frame_kind == Some("native_attachment_replay");
                    let record_failure = |code: String| {
                        // A missing historical handle is not a new failure of the original Run.
                        if !delivered_replay {
                            attachment_error.borrow_mut().get_or_insert(code);
                        }
                    };
                    if repair_mode {
                        record_failure("beichen.repair_attachments_forbidden".to_owned());
                        return;
                    }
                    let item = &event.payload["attachment"];
                    let local_path = if delivered_replay {
                        None
                    } else if let Some(path) = sidecar_attachment_local_path(item) {
                        Some(path)
                    } else {
                        record_failure("beichen.attachment_payload_invalid".to_owned());
                        return;
                    };
                    let attachment_state = app.state::<ConversationAttachmentStore>();
                    let _profile = match state.try_normal_profile_read(&worker_person_id) {
                        Ok(profile) => profile,
                        Err(code) => {
                            record_failure(code.to_owned());
                            return;
                        }
                    };
                    let now_unix_ms = match ipc::unix_time_ms() {
                        Ok(value) => value,
                        Err(code) => {
                            record_failure(code.to_owned());
                            return;
                        }
                    };
                    let attachment_result = match local_path.as_deref() {
                        Some(_) if item["metadata"].get("meme").is_some() =>
                            interconnect_runtime::conversation_media_native::archive_sidecar_attachment(
                                &attachment_state, &worker_person_id, item, now_unix_ms,
                            ).map(Some).map_err(str::to_owned),
                        // Generated charts have their own source owner, not a generic file binding.
                        Some(path) if item["metadata"].get("_native_generated_chart_v1").is_some() =>
                            attachment_state.stage_sidecar_file(
                                &worker_person_id, std::path::Path::new(path),
                                item.get("filename").and_then(serde_json::Value::as_str), now_unix_ms,
                            ).map(Some).map_err(|error| map_conversation_transfer_error(error).to_owned()),
                        source => (|| -> Result<_, String> {
                            let owner = response_identity.as_ref().ok_or("identity.native_principal_mismatch")?;
                            let identity = app.state::<DesktopIdentityState>();
                            identity.check_interconnect_scope(owner)?;
                            let scope = yichen_transfer::BeichenLocalAttachmentScope::new(
                                &worker_person_id, &owner.native.personal_workspace_id, &owner.native.native_principal_id, &worker_session_id,
                            ).map_err(map_conversation_transfer_error)?;
                            let staged = if let Some(path) = source {
                                let producer_id = item.get("attachment_id").and_then(serde_json::Value::as_str)
                                    .ok_or("beichen.attachment_payload_invalid")?;
                                let staged = attachment_state.stage_native_response_file(
                                    &scope, &owner.epoch, &request_id, producer_id, std::path::Path::new(path),
                                    item.get("filename").and_then(serde_json::Value::as_str),
                                    staged_response_ids.borrow().contains(producer_id), now_unix_ms,
                                ).map_err(map_conversation_transfer_error)?;
                                staged_response_ids.borrow_mut().insert(producer_id.to_owned());
                                Some(staged)
                            } else {
                                let producer_id = event.payload.get("attachment_id").and_then(serde_json::Value::as_str)
                                    .ok_or("beichen.attachment_payload_invalid")?;
                                staged_response_ids.borrow_mut().insert(producer_id.to_owned());
                                attachment_state.replay_delivered_native_response(
                                    &scope, &owner.epoch, &request_id, producer_id, now_unix_ms,
                                ).map_err(map_conversation_transfer_error)?
                            };
                            identity.check_interconnect_scope(owner)?;
                            Ok(staged)
                        })(),
                    };
                    let attachment = match attachment_result {
                        Ok(Some(value)) => value,
                        Ok(None) => return,
                        Err(error) => {
                            record_failure(error);
                            return;
                        }
                    };
                    let update = BeichenConversationUpdate {
                        request_id: request_id.clone(),
                        sidecar_sequence: Some(event.sequence),
                        kind: BeichenConversationUpdateKind::Attachment,
                        completion_reason: None,
                        cot_enabled: None,
                        text: None,
                        code: None,
                        attachment: Some(attachment),
                        progress: None,
                        interaction: None,
                    };
                    delivery_updates.borrow_mut().push(update.clone());
                    if emit_beichen_update(&app, &trace, &mut sequence, update).is_err() {
                        record_failure("beichen.attachment_delivery_failed".to_owned());
                    }
                    event_sequence.set(sequence);
                    return;
                }
                match map_ai_avatar_action_update(
                    event.event,
                    &event.payload,
                    &request_id,
                    event.sequence,
                ) {
                    SidecarAiAvatarActionMapping::NotAction => {}
                    SidecarAiAvatarActionMapping::DropMalformed => return,
                    SidecarAiAvatarActionMapping::Action(update) => {
                        let _ = emit_beichen_update(&app, &trace, &mut sequence, update);
                        event_sequence.set(sequence);
                        return;
                    }
                }
                if event.event == SidecarStreamEventKind::Status
                    && event
                        .payload
                        .get("kind")
                        .and_then(serde_json::Value::as_str)
                        == Some("conversation_debug")
                {
                    if let Some(cot_enabled) = event
                        .payload
                        .get("cot_enabled")
                        .and_then(serde_json::Value::as_bool)
                    {
                        let update = BeichenConversationUpdate {
                            request_id: request_id.clone(),
                            sidecar_sequence: Some(event.sequence),
                            kind: BeichenConversationUpdateKind::Status,
                            completion_reason: None,
                            cot_enabled: Some(cot_enabled),
                            text: None,
                            code: None,
                            attachment: None,
                            progress: None,
                            interaction: None,
                        };
                        let _ = emit_beichen_update(&app, &trace, &mut sequence, update);
                        event_sequence.set(sequence);
                    }
                    return;
                }
                let text = event
                    .payload
                    .get("text")
                    .and_then(|value| value.as_str())
                    .map(str::to_owned)
                    .or_else(|| {
                        event
                            .payload
                            .get("status")
                            .and_then(|value| value.as_str())
                            .map(|_| "正在处理".to_owned())
                    });
                let Some(text) = text else {
                    return;
                };
                let (kind, progress) = match event.event {
                    SidecarStreamEventKind::Status => (
                        BeichenConversationUpdateKind::Status,
                        Some(sidecar_conversation_progress(
                            &event.payload,
                            event.sequence,
                            &text,
                        )),
                    ),
                    SidecarStreamEventKind::Delta => (BeichenConversationUpdateKind::Delta, None),
                };
                let update = BeichenConversationUpdate {
                    request_id: request_id.clone(),
                    sidecar_sequence: Some(event.sequence),
                    completion_reason: None,
                    cot_enabled: None,
                    kind,
                    text: Some(text),
                    code: None,
                    attachment: None,
                    progress,
                    interaction: None,
                };
                if update
                    .progress
                    .as_ref()
                    .is_none_or(|progress| progress.reasoning.is_none())
                {
                    delivery_updates.borrow_mut().push(update.clone());
                }
                let _ = emit_beichen_update(&app, &trace, &mut sequence, update);
                event_sequence.set(sequence);
            },
            |snapshot| {
                let Some(owner) = &response_identity else { return; };
                if repair_mode || vision_poll.is_some() || !host_command_operator
                    || ensure_personal_beichen_available(&app.state::<DesktopModeState>()).is_err()
                {
                    return;
                }
                let Some(watches) = app.try_state::<beichen_visible_text::VisibleTextWatches>() else { return; };
                let _ = app.state::<DesktopIdentityState>().with_current_interconnect_scope(owner, |_| {
                    watches.publish(&owner.epoch, &worker_session_id, snapshot);
                    Ok(())
                });
            },
            |result| {
                let (kind, code, interaction) =
                    if let Some(code) = attachment_error.borrow().as_ref() {
                        (
                            BeichenConversationUpdateKind::Failed,
                            Some(code.clone()),
                            None,
                        )
                    } else {
                        match result {
                            Ok(value)
                                if value.get("status").and_then(serde_json::Value::as_str)
                                    == Some("waiting_for_interaction") =>
                            {
                                match pending_interaction.borrow().clone() {
                                    Some(interaction) => (
                                        BeichenConversationUpdateKind::Interaction,
                                        None,
                                        Some(interaction),
                                    ),
                                    None => (
                                        BeichenConversationUpdateKind::Failed,
                                        Some("beichen.interaction_payload_invalid".to_owned()),
                                        None,
                                    ),
                                }
                            }
                            Ok(value)
                                if value.get("status").and_then(serde_json::Value::as_str)
                                    == Some("cancelled") =>
                            {
                                (BeichenConversationUpdateKind::Cancelled, None, None)
                            }
                            Ok(_) => (BeichenConversationUpdateKind::Completed, None, None),
                            Err(code)
                                if code == "beichen.request_cancelled"
                                    || code == "sidecar.request_cancelled" =>
                            {
                                (BeichenConversationUpdateKind::Cancelled, None, None)
                            }
                            Err(code) => (
                                BeichenConversationUpdateKind::Failed,
                                Some(code.clone()),
                                None,
                            ),
                        }
                    };
                let terminal_kind = kind;
                let terminal_code = code.clone();
                let mut sequence = event_sequence.get();
                let terminal_update = BeichenConversationUpdate {
                    request_id: request_id.clone(),
                    sidecar_sequence: None,
                    cot_enabled: None,
                    kind,
                    completion_reason: result
                        .as_ref()
                        .ok()
                        .and_then(|value| value.get("completion_reason"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                    text: None,
                    code,
                    attachment: None,
                    progress: None,
                    interaction,
                };
                let mut updates = delivery_updates.borrow().clone();
                if repair_mode {
                    let occurred_at_unix_ms = ipc::unix_time_ms()?;
                    let assistant_text = updates
                        .iter()
                        .filter(|update| update.kind == BeichenConversationUpdateKind::Delta)
                        .filter_map(|update| update.text.as_deref())
                        .collect::<String>();
                    if !assistant_text.trim().is_empty() {
                        app.state::<beichen_conversation_inbox::ConversationTerminalInbox>()
                            .store_repair_evidence(
                                beichen_conversation_inbox::RepairConversationEvidenceInput {
                                    evidence_id: format!("{request_id}:assistant"),
                                    request_id: request_id.clone(),
                                    person_id: worker_person_id.clone(),
                                    actor_external_id: worker_person_id.clone(),
                                    session_id: repair_evidence_session_id(&worker_session_id),
                                    source_instance_id: "beichen-global".to_owned(),
                                    activity_scope: repair_evidence_activity_scope(
                                        &worker_session_id,
                                    ),
                                    role: beichen_conversation_inbox::RepairEvidenceRole::Assistant,
                                    kind: "assistant_message".to_owned(),
                                    text: assistant_text,
                                    code: None,
                                    occurred_at_unix_ms,
                                },
                            )?;
                    }
                    if matches!(
                        terminal_kind,
                        BeichenConversationUpdateKind::Failed
                            | BeichenConversationUpdateKind::Cancelled
                    ) {
                        let explanation = updates
                            .iter()
                            .rev()
                            .find(|update| {
                                update.kind == BeichenConversationUpdateKind::Status
                                    && update.text.as_deref().is_some_and(|text| !text.is_empty())
                            })
                            .and_then(|update| update.text.clone())
                            .unwrap_or_else(|| match terminal_kind {
                                BeichenConversationUpdateKind::Cancelled => {
                                    "repair conversation cancelled".to_owned()
                                }
                                _ => "repair conversation failed".to_owned(),
                            });
                        app.state::<beichen_conversation_inbox::ConversationTerminalInbox>()
                            .store_repair_evidence(
                                beichen_conversation_inbox::RepairConversationEvidenceInput {
                                    evidence_id: format!("{request_id}:terminal"),
                                    request_id: request_id.clone(),
                                    person_id: worker_person_id.clone(),
                                    actor_external_id: worker_person_id.clone(),
                                    session_id: repair_evidence_session_id(&worker_session_id),
                                    source_instance_id: "beichen-global".to_owned(),
                                    activity_scope: repair_evidence_activity_scope(
                                        &worker_session_id,
                                    ),
                                    role: beichen_conversation_inbox::RepairEvidenceRole::System,
                                    kind: "terminal".to_owned(),
                                    text: explanation,
                                    code: terminal_code,
                                    occurred_at_unix_ms,
                                },
                            )?;
                    }
                }
                updates.push(terminal_update.clone());
                let delivery = beichen_conversation_inbox::ConversationTerminalDelivery {
                    delivery_id: request_id.clone(),
                    person_id: worker_person_id.clone(),
                    session_id: worker_session_id.clone(),
                    user_text: worker_user_text.clone(),
                    attachments: user_attachments.clone(),
                    trace: trace.clone(),
                    updates,
                    created_at_unix_ms: ipc::unix_time_ms()?,
                };
                app.state::<beichen_conversation_inbox::ConversationTerminalInbox>()
                    .store(&delivery)?;
                let _ = emit_beichen_terminal_delivery(&app, &delivery);
                let _ = emit_beichen_update(&app, &trace, &mut sequence, terminal_update);
                event_sequence.set(sequence);
                Ok(())
            },
        );
        drop(result);
        if let Some(binding) = vision_poll {
            binding.retire_snapshot(&app);
        }
    });
}

pub(crate) fn import_pending_repair_evidence_into_m01(
    app: &AppHandle,
    beichen: &DesktopBeichenState,
    person_id: &str,
) -> Result<
    (
        beichen_conversation_inbox::RepairEvidenceImportSummary,
        serde_json::Value,
    ),
    &'static str,
> {
    let authenticated_person_id = app
        .state::<DesktopIdentityState>()
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    if authenticated_person_id != person_id {
        return Err("beichen.repair_evidence_owner_mismatch");
    }
    let expected_status = beichen
        .cognition_recovery_cache_status(
            &ipc::fresh_trace()?,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .map_err(|_| "beichen.repair_evidence_cache_status_failed")?;
    let expected_activation_id =
        xingshi_formal::cognition_recovery_cache_activation_id(&expected_status)?;
    let inbox = app.state::<beichen_conversation_inbox::ConversationTerminalInbox>();
    let checked_status = std::cell::RefCell::new(None::<serde_json::Value>);
    let summary = inbox.import_pending_repair_evidence(
        person_id,
        |evidence| {
            if evidence.person_id != person_id {
                return Err("beichen.repair_evidence_owner_mismatch");
            }
            let receipt = beichen
                .import_repair_conversation_evidence(
                    &ipc::fresh_trace()?,
                    person_id,
                    evidence,
                    &std::sync::atomic::AtomicBool::new(false),
                )
                .map_err(|_| "beichen.repair_evidence_import_failed")?;
            if !repair_evidence_receipt_matches_cache_activation(
                &receipt,
                expected_activation_id.as_deref(),
            ) {
                return Err("beichen.repair_evidence_cache_generation_mismatch");
            }
            Ok(receipt)
        },
        || {
            let status = beichen
                .cognition_recovery_cache_status(
                    &ipc::fresh_trace()?,
                    &std::sync::atomic::AtomicBool::new(false),
                )
                .map_err(|_| "beichen.repair_evidence_cache_status_failed")?;
            if xingshi_formal::cognition_recovery_cache_activation_id(&status)?
                != expected_activation_id
            {
                return Err("beichen.repair_evidence_cache_generation_mismatch");
            }
            checked_status.replace(Some(status));
            Ok(())
        },
    )?;
    let status = checked_status
        .into_inner()
        .ok_or("beichen.repair_evidence_cache_status_failed")?;
    Ok((summary, status))
}

fn repair_evidence_receipt_matches_cache_activation(
    receipt: &beichen_conversation_inbox::RepairEvidenceImportReceipt,
    expected_activation_id: Option<&str>,
) -> bool {
    match (
        expected_activation_id,
        receipt.recovery_cache_observed,
        receipt.recovery_cache_activation_id.as_deref(),
    ) {
        (Some(expected), true, Some(actual)) => actual == expected,
        (None, false, None) => true,
        _ => false,
    }
}

fn pending_normal_ingress_generation(
    last_recovered: &mut Option<(String, u64)>,
    person_id: &str,
    phase: &str,
    worker_mode: &str,
    worker_generation: Option<u64>,
) -> Option<(String, u64)> {
    let Some(worker_generation) =
        worker_generation.filter(|_| phase == "normal_ready" && worker_mode == "normal")
    else {
        *last_recovered = None;
        return None;
    };
    let observed = (person_id.to_owned(), worker_generation);
    if last_recovered.as_ref() == Some(&observed) {
        return None;
    }
    Some(observed)
}

#[cfg(test)]
#[test]
fn repair_evidence_receipt_requires_the_preobserved_cache_generation() {
    let mut receipt = beichen_conversation_inbox::RepairEvidenceImportReceipt {
        schema_version: 1,
        evidence_id: "repair-request-1-user".to_owned(),
        sequence: 1,
        information_id: "repair-evidence-1".to_owned(),
        final_hash: "a".repeat(64),
        journal_source: "m01_experience_journal".to_owned(),
        recovery_cache_observed: true,
        recovery_cache_activation_id: Some("cache-generation-1".to_owned()),
    };
    assert!(repair_evidence_receipt_matches_cache_activation(
        &receipt,
        Some("cache-generation-1")
    ));
    assert!(!repair_evidence_receipt_matches_cache_activation(
        &receipt,
        Some("cache-generation-2")
    ));
    assert!(!repair_evidence_receipt_matches_cache_activation(
        &receipt, None
    ));

    receipt.recovery_cache_observed = false;
    receipt.recovery_cache_activation_id = None;
    assert!(repair_evidence_receipt_matches_cache_activation(
        &receipt, None
    ));
    assert!(!repair_evidence_receipt_matches_cache_activation(
        &receipt,
        Some("cache-generation-1")
    ));
}

#[cfg(test)]
#[test]
fn normal_ingress_recovery_runs_once_per_ready_worker_generation() {
    let mut last = None;
    let generation =
        pending_normal_ingress_generation(&mut last, "person-1", "normal_ready", "normal", Some(7))
            .expect("first attempt");
    // A failed evidence import must not consume the generation.
    assert_eq!(
        pending_normal_ingress_generation(&mut last, "person-1", "normal_ready", "normal", Some(7)),
        Some(generation.clone())
    );
    // Only a successful evidence import commits the generation marker.
    last = Some(generation);
    assert_eq!(
        pending_normal_ingress_generation(&mut last, "person-1", "normal_ready", "normal", Some(7)),
        None
    );
    assert_eq!(
        pending_normal_ingress_generation(&mut last, "person-1", "failed", "normal", None),
        None
    );
    assert_eq!(
        pending_normal_ingress_generation(&mut last, "person-1", "normal_ready", "normal", Some(8)),
        Some(("person-1".to_owned(), 8))
    );
}

fn import_pending_repair_evidence_for_normal(
    app: &AppHandle,
    beichen: &DesktopBeichenState,
    person_id: &str,
) -> bool {
    match import_pending_repair_evidence_into_m01(app, beichen, person_id) {
        Ok(_) => true,
        Err(code) => {
            eprintln!("YICHEN-BEICHEN-REPAIR-EVIDENCE-IMPORT-PENDING:{code}");
            false
        }
    }
}

fn recover_beichen_repair_conversation_ingress(
    app: &AppHandle,
    person_id: &str,
    beichen: &DesktopBeichenState,
) -> bool {
    let (recovered, complete) = match beichen.recover_repair_conversations(person_id) {
        Ok(records) => records,
        Err(code) => {
            eprintln!("YICHEN-BEICHEN-CONVERSATION-RECOVERY-ADMISSION-FAILED:{code}");
            return false;
        }
    };
    for pending in recovered {
        let record = pending.record();
        debug_assert_eq!(record.person_id, person_id);
        debug_assert!(record.repair_mode);
        let (record, cancellation) = pending.commit();
        spawn_beichen_conversation_worker(
            app.clone(),
            BeichenConversationWorkerInput {
                request_id: record.request_id,
                trace: record.trace,
                payload: record.payload,
                user_attachments: Vec::new(),
                tool_visibility: None,
                native_browser_identity: None,
                host_command_operator: false,
                cancellation,
                repair_mode: record.repair_mode,
                vision_poll: None,
            },
        );
    }
    complete
}

fn recover_beichen_conversation_ingress(app: &AppHandle, person_id: &str) -> bool {
    let beichen = app.state::<DesktopBeichenState>();
    let status = match beichen.runtime_status_for_person(person_id) {
        Ok(status) => status,
        Err(code) => {
            eprintln!("YICHEN-BEICHEN-CONVERSATION-RECOVERY-STATUS-FAILED:{code}");
            return false;
        }
    };
    match (status.phase.as_str(), status.worker_mode.as_str()) {
        ("normal_ready", "normal") => import_pending_repair_evidence_for_normal(app, &beichen, person_id),
        ("repair_ready", "repair") => recover_beichen_repair_conversation_ingress(app, person_id, &beichen),
        _ => false,
    }
}

#[tauri::command]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri injects independently managed states without changing the command wire payload"
)]
fn beichen_conversation_send(
    app: AppHandle,
    webview: tauri::Webview,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    beichen: State<'_, DesktopBeichenState>,
    workspaces: State<'_, DesktopWorkspaceState>,
    attachments: State<'_, ConversationAttachmentStore>,
    inbox: State<'_, beichen_conversation_inbox::ConversationTerminalInbox>,
    request: CommandEnvelope<BeichenConversationSendRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationAccepted>, &'static str> {
    accept_beichen_conversation(
        app, identity, mode, beichen, workspaces, attachments, inbox,
        ipc_caller::is_main_renderer(&webview), request,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Separate browser and internal entrypoints share exact admission"
)]
fn accept_beichen_conversation(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    beichen: State<'_, DesktopBeichenState>,
    workspaces: State<'_, DesktopWorkspaceState>,
    attachments: State<'_, ConversationAttachmentStore>,
    inbox: State<'_, beichen_conversation_inbox::ConversationTerminalInbox>,
    host_command_operator: bool,
    request: CommandEnvelope<BeichenConversationSendRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationAccepted>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_SEND_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "beichen.conversation_request_invalid")?;
    let native_scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let native_identity = &native_scope.native;
    let person_id = native_identity.owner_person_id.clone();
    let runtime_status = beichen.runtime_status_for_person(&person_id)?;
    let repair_mode = match (
        runtime_status.phase.as_str(),
        runtime_status.worker_mode.as_str(),
        runtime_status.person_id.as_deref(),
        runtime_status.worker_generation,
    ) {
        ("normal_ready", "normal", Some(owner), Some(_)) if owner == person_id.as_str() => false,
        ("repair_ready", "repair", Some(owner), Some(_)) if owner == person_id.as_str() => true,
        _ => return Err("beichen.not_ready"),
    };
    let actor_name = native_identity.display_name.clone();
    let local_workspace_id = native_identity.personal_workspace_id.clone();
    ensure_personal_beichen_available(&mode)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let request_id = request.payload.request_id.clone();
    let conversation = request.payload;
    let (activity_workspace_id, tool_visibility, sidecar_attachments, sidecar_context_attachments) =
        if repair_mode {
            if !conversation.attachments.is_empty() || !conversation.context_attachments.is_empty()
            {
                return Err("beichen.repair_attachments_forbidden");
            }
            if !conversation.context_text.trim().is_empty() {
                return Err("beichen.repair_mode_restricted");
            }
            if conversation.speech_input {
                return Err("beichen.repair_speech_forbidden");
            }
            (local_workspace_id.clone(), None, Vec::new(), Vec::new())
        } else {
            let activity_workspace_id = conversation
                .activity_context
                .projection
                .workspace
                .as_ref()
                .map(|workspace| workspace.workspace_id.clone())
                .unwrap_or_else(|| local_workspace_id.clone());
            ensure_local_personal_beichen_workspace(&local_workspace_id, &activity_workspace_id)?;
            workspaces.resolve_page(&local_workspace_id, &activity_workspace_id)?;
            let tool_visibility =
                beichen.personal_tool_visibility(&person_id, Some(&local_workspace_id))?;
            let (sidecar_attachments, sidecar_context_attachments) = {
                let _profile = beichen.try_normal_profile_read(&person_id)?;
                let visible_attachment_count = conversation.attachments.len();
                let combined_attachments = conversation
                    .attachments
                    .iter()
                    .chain(&conversation.context_attachments)
                    .cloned()
                    .collect::<Vec<_>>();
                let local_attachment_scope = yichen_transfer::BeichenLocalAttachmentScope::new(&person_id,
                    &local_workspace_id, &native_identity.native_principal_id, &conversation.session_id)
                    .map_err(map_conversation_transfer_error)?;
                let mut materialized = attachments
                    .materialize_local_conversation_attachments(
                        &local_attachment_scope,
                        &combined_attachments,
                        ipc::unix_time_ms()?,
                    )
                    .map_err(map_conversation_transfer_error)?;
                let context = materialized.split_off(visible_attachment_count);
                (materialized, context)
            };
            (
                activity_workspace_id,
                Some(tool_visibility),
                sidecar_attachments,
                sidecar_context_attachments,
            )
        };
    let activity_context_value = if repair_mode {
        serde_json::to_value(&conversation.activity_context)
            .map_err(|_| "beichen.activity_context_invalid")?
    } else {
        inject_capability_registry(
            &conversation.activity_context,
            beichen.capability_registry_prompt_snapshot(&person_id, &local_workspace_id),
        )
    };
    let has_sidecar_attachments =
        !sidecar_attachments.is_empty() || !sidecar_context_attachments.is_empty();
    let mut payload = serde_json::json!({
        "text": conversation.text,
        "session_id": conversation.session_id,
        "actor_id": person_id,
        "actor_name": actor_name,
        "workspace_id": activity_workspace_id,
        "activity_context": activity_context_value,
        "attachments": sidecar_attachments,
        "speech_input": conversation.speech_input,
        "speech_output": conversation.speech_output,
        "speech_voice_id": conversation.speech_voice_id,
        "interaction_response": conversation.interaction_response,
    });
    if !repair_mode {
        payload["native_principal_id"] = serde_json::json!(native_identity.native_principal_id);
        payload["context_text"] = serde_json::json!(conversation.context_text);
        payload["context_attachments"] = serde_json::json!(sidecar_context_attachments);
        if has_sidecar_attachments && conversation.interaction_response.is_none() {
            let modes = beichen.vision_control().staged_capture_modes(
                &person_id,
                &local_workspace_id,
                runtime_status.worker_generation.unwrap_or_default(),
                conversation
                    .attachments
                    .iter()
                    .chain(&conversation.context_attachments)
                    .map(|attachment| attachment.attachment_id.as_str()),
            )?;
            if !modes.is_empty() {
                payload["vision_capture_modes"] = serde_json::json!(modes);
            }
        }
    }
    if repair_mode {
        inbox.store_repair_evidence(
            beichen_conversation_inbox::RepairConversationEvidenceInput {
                evidence_id: format!("{request_id}:user"),
                request_id: request_id.clone(),
                person_id: person_id.clone(),
                actor_external_id: person_id.clone(),
                session_id: repair_evidence_session_id(&conversation.session_id),
                source_instance_id: "beichen-global".to_owned(),
                activity_scope: repair_evidence_activity_scope(&conversation.session_id),
                role: beichen_conversation_inbox::RepairEvidenceRole::User,
                kind: "user_message".to_owned(),
                text: conversation.text.clone(),
                code: None,
                occurred_at_unix_ms: ipc::unix_time_ms()?,
            },
        )?;
    }
    identity.check_interconnect_scope(&native_scope)?;
    let cancellation = if !repair_mode {
        let (cancellation, admission) = beichen.begin_native_session_conversation(
            &request_id,
            &person_id,
            &local_workspace_id,
            response_trace.clone(),
            &payload,
            ipc::unix_time_ms()?,
            !has_sidecar_attachments,
        )?;
        if admission == beichen_conversation_queue::DurableAdmission::Existing {
            return CommandResponseEnvelope::succeeded(
                response_trace,
                request.command_id,
                BeichenConversationAccepted { request_id },
            )
            .map_err(|_| "desktop.response_envelope_unavailable");
        }
        cancellation.ok_or("beichen.state_unavailable")?
    } else if !has_sidecar_attachments {
        let (cancellation, admission) = beichen.begin_durable_conversation(
            &request_id,
            &person_id,
            repair_mode,
            response_trace.clone(),
            payload.clone(),
            ipc::unix_time_ms()?,
        )?;
        if admission == beichen_conversation_queue::DurableAdmission::Existing {
            return CommandResponseEnvelope::succeeded(
                response_trace,
                request.command_id,
                BeichenConversationAccepted { request_id },
            )
            .map_err(|_| "desktop.response_envelope_unavailable");
        }
        cancellation.ok_or("beichen.state_unavailable")?
    } else {
        // Visible and model-context attachment payloads intentionally stay in memory: they contain a
        // capability-checked local path whose lifetime is owned by the transfer
        // subsystem and must never be copied into the conversation ledger.
        beichen.begin_conversation(&request_id, &person_id, repair_mode)?
    };
    spawn_beichen_conversation_worker(
        app,
        BeichenConversationWorkerInput {
            request_id: request_id.clone(),
            trace: response_trace.clone(),
            payload,
            user_attachments: conversation.attachments,
            tool_visibility,
            native_browser_identity: (!repair_mode).then_some(native_scope),
            // This fact belongs to the live IPC entry, never the durable inbox.
            host_command_operator: host_command_operator && !repair_mode,
            cancellation,
            repair_mode,
            vision_poll: None,
        },
    );
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        BeichenConversationAccepted { request_id },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn beichen_conversation_cancel(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    beichen: State<'_, DesktopBeichenState>,
    request: CommandEnvelope<BeichenConversationCancelRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationCancelResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_CANCEL_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "beichen.conversation_request_invalid")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    ensure_personal_beichen_available(&mode)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let accepted = beichen.cancel_conversation(&request.payload.request_id, &person_id)?;
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        BeichenConversationCancelResult { accepted },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command(rename = "beichen_conversation_terminal_pull")]
async fn beichen_conversation_terminal_pull_ipc(
    app: AppHandle,
    request: CommandEnvelope<BeichenConversationTerminalPullRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationTerminalPullResult>, &'static str> {
    let scope = capture_beichen_read_scope(
        &app.state::<DesktopIdentityState>(),
        &app.state::<DesktopModeState>(),
        &request,
        BEICHEN_CONVERSATION_TERMINAL_PULL_COMMAND,
    )?;
    tauri::async_runtime::spawn_blocking(move || {
        beichen_conversation_terminal_pull_for_scope(app.state(), app.state(), app.state(), request, &scope)
    })
    .await
    .map_err(|_| "beichen.conversation_terminal_worker_unavailable")?
}

fn capture_beichen_read_scope<T>(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<auth::AuthenticatedInterconnectScope, &'static str> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    let scope = identity
        .try_authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    ensure_personal_beichen_available(mode)?;
    Ok(scope)
}

fn observe_scoped_beichen_read<T>(
    verify: impl Fn() -> Result<(), &'static str>,
    read: impl FnOnce() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    verify()?;
    let result = read();
    verify()?;
    result
}

#[cfg(test)]
#[test]
fn beichen_queued_read_scope_checks_original_epoch_before_and_after_observation() {
    let current_epoch = std::cell::Cell::new(2);
    let original_epoch = 1;
    let verify = || {
        if current_epoch.get() == original_epoch { Ok(()) }
        else { Err("identity.session_scope_changed") }
    };
    assert_eq!(
        observe_scoped_beichen_read(verify, || -> Result<(), _> { panic!("stale read admitted") }),
        Err("identity.session_scope_changed"),
    );
    current_epoch.set(original_epoch);
    assert_eq!(
        observe_scoped_beichen_read(verify, || {
            current_epoch.set(2);
            Ok("original scope result")
        }),
        Err("identity.session_scope_changed"),
    );
    current_epoch.set(original_epoch);
    assert_eq!(observe_scoped_beichen_read(verify, || Ok("current")), Ok("current"));
}

#[cfg(test)]
fn beichen_conversation_terminal_pull(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    inbox: State<'_, beichen_conversation_inbox::ConversationTerminalInbox>,
    request: CommandEnvelope<BeichenConversationTerminalPullRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationTerminalPullResult>, &'static str> {
    let scope = capture_beichen_read_scope(&identity, &mode, &request, BEICHEN_CONVERSATION_TERMINAL_PULL_COMMAND)?;
    beichen_conversation_terminal_pull_for_scope(identity, mode, inbox, request, &scope)
}

fn beichen_conversation_terminal_pull_for_scope(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    inbox: State<'_, beichen_conversation_inbox::ConversationTerminalInbox>,
    request: CommandEnvelope<BeichenConversationTerminalPullRequest>,
    scope: &auth::AuthenticatedInterconnectScope,
) -> Result<CommandResponseEnvelope<BeichenConversationTerminalPullResult>, &'static str> {
    observe_scoped_beichen_read(
        || {
            identity.check_interconnect_scope(scope)?;
            ensure_personal_beichen_available(&mode)
        },
        || {
            let response_trace = request.trace.child(ipc::random_hex(8)?)
                .map_err(|_| "desktop.trace_unavailable")?;
            let deliveries = inbox.pending_for_person(&scope.native.owner_person_id)?.into_iter()
                .map(|delivery| BeichenConversationTerminalDelivery {
                    delivery_id: delivery.delivery_id,
                    session_id: delivery.session_id,
                    user_text: delivery.user_text,
                    attachments: delivery.attachments,
                    updates: delivery.updates,
                    created_at_unix_ms: delivery.created_at_unix_ms,
                })
                .collect();
            CommandResponseEnvelope::succeeded(
                response_trace, request.command_id, BeichenConversationTerminalPullResult { deliveries },
            )
            .map_err(|_| "desktop.response_envelope_unavailable")
        },
    )
}

#[tauri::command]
fn beichen_conversation_terminal_ack(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    inbox: State<'_, beichen_conversation_inbox::ConversationTerminalInbox>,
    request: CommandEnvelope<BeichenConversationTerminalAckRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationTerminalAckResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_TERMINAL_ACK_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    ensure_personal_beichen_available(&mode)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let acknowledged = inbox.acknowledge(&person_id, &request.payload.delivery_id)?;
    if acknowledged {
        let recovery_app = app.clone();
        let recovery_person_id = person_id.clone();
        std::thread::spawn(move || {
            recover_beichen_conversation_ingress(&recovery_app, &recovery_person_id);
        });
    }
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        BeichenConversationTerminalAckResult { acknowledged },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
async fn beichen_conversation_history_list(
    app: AppHandle,
    request: CommandEnvelope<BeichenConversationHistoryListRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationHistoryListResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let beichen = app.state::<DesktopBeichenState>();
        let workspaces = app.state::<DesktopWorkspaceState>();
        beichen_conversation_history_list_blocking(&identity, &mode, &beichen, &workspaces, request)
    })
    .await
    .map_err(|_| "beichen.conversation_history_worker_unavailable")?
}

fn beichen_conversation_history_list_blocking(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    beichen: &DesktopBeichenState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<BeichenConversationHistoryListRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationHistoryListResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_HISTORY_LIST_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "beichen.conversation_history_query_invalid")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let local_workspace_id = identity
        .authenticated_workspace_id()?
        .ok_or("identity.authentication_required")?;
    ensure_personal_beichen_available(mode)?;
    ensure_local_personal_beichen_workspace(&local_workspace_id, &request.payload.workspace_id)?;
    workspaces.resolve_page(&local_workspace_id, &request.payload.workspace_id)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let result =
        beichen.conversation_history_list(response_trace.clone(), &person_id, &request.payload)?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
async fn beichen_conversation_history_messages(
    app: AppHandle,
    request: CommandEnvelope<BeichenConversationHistoryMessagesRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationHistoryMessagesResult>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let beichen = app.state::<DesktopBeichenState>();
        let workspaces = app.state::<DesktopWorkspaceState>();
        beichen_conversation_history_messages_blocking(
            &identity,
            &mode,
            &beichen,
            &workspaces,
            request,
        )
    })
    .await
    .map_err(|_| "beichen.conversation_history_worker_unavailable")?
}

fn beichen_conversation_history_messages_blocking(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    beichen: &DesktopBeichenState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<BeichenConversationHistoryMessagesRequest>,
) -> Result<CommandResponseEnvelope<BeichenConversationHistoryMessagesResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_CONVERSATION_HISTORY_MESSAGES_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "beichen.conversation_history_query_invalid")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let local_workspace_id = identity
        .authenticated_workspace_id()?
        .ok_or("identity.authentication_required")?;
    ensure_personal_beichen_available(mode)?;
    ensure_local_personal_beichen_workspace(&local_workspace_id, &request.payload.workspace_id)?;
    workspaces.resolve_page(&local_workspace_id, &request.payload.workspace_id)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let result = beichen.conversation_history_messages(
        response_trace.clone(),
        &person_id,
        &request.payload,
    )?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn beichen_frontend_embed_info(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    beichen: State<'_, DesktopBeichenState>,
    request: CommandEnvelope<BeichenFrontendEmbedInfoRequest>,
) -> Result<CommandResponseEnvelope<BeichenFrontendEmbedInfo>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_FRONTEND_EMBED_INFO_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    ensure_personal_beichen_available(&mode)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let info = beichen.frontend_embed_info(
        &person_id,
        format!("frontend-{}", request.command_id),
        response_trace.clone(),
        request.payload.force,
    )?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, info)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command(rename = "beichen_runtime_status")]
async fn beichen_runtime_status_ipc(
    app: AppHandle,
    request: CommandEnvelope<BeichenRuntimeStatusRequest>,
) -> Result<CommandResponseEnvelope<beichen::DesktopBeichenRuntimeStatus>, &'static str> {
    let scope = capture_beichen_read_scope(
        &app.state::<DesktopIdentityState>(),
        &app.state::<DesktopModeState>(),
        &request,
        BEICHEN_RUNTIME_STATUS_COMMAND,
    )?;
    tauri::async_runtime::spawn_blocking(move || {
        beichen_runtime_status(app.clone(), app.state(), app.state(), app.state(), request, &scope)
    })
    .await
    .map_err(|_| "beichen.runtime_status_worker_unavailable")?
}

fn beichen_runtime_status(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    beichen: State<'_, DesktopBeichenState>,
    request: CommandEnvelope<BeichenRuntimeStatusRequest>,
    scope: &auth::AuthenticatedInterconnectScope,
) -> Result<CommandResponseEnvelope<beichen::DesktopBeichenRuntimeStatus>, &'static str> {
    observe_scoped_beichen_read(
        || {
            identity.check_interconnect_scope(scope)?;
            ensure_personal_beichen_available(&mode)
        },
        || {
            let response_trace = request.trace.child(ipc::random_hex(8)?)
                .map_err(|_| "desktop.trace_unavailable")?;
            let workspace_id = scope.profile.workspace_database_key();
            let postgres = app.state::<DesktopPostgresState>();
            let formal_check =
                if postgres.active_workspace_database_key()?.as_deref() == Some(workspace_id) {
                    let state = match postgres.xingshi_formal() {
                        Ok(_) => beichen_recovery::BeichenRecoveryCheckState::Healthy,
                        Err("xingshi.formal_quarantined" | "xingshi.formal_not_initialized") => {
                            beichen_recovery::BeichenRecoveryCheckState::NeedsAttention
                        }
                        Err(_) => beichen_recovery::BeichenRecoveryCheckState::NeedsAttention,
                    };
                    Some(beichen_recovery::BeichenRecoveryCheck {
                        unit_id: "xingshi_basic_store",
                        state,
                    })
                } else {
                    None
                };
            let status = beichen.runtime_status_for_person_with_owner_checks(
                &scope.native.owner_person_id, formal_check.as_slice(),
            )?;
            CommandResponseEnvelope::succeeded(response_trace, request.command_id, status)
                .map_err(|_| "desktop.response_envelope_unavailable")
        },
    )
}

#[tauri::command]
async fn beichen_repair_channel_control(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    request: CommandEnvelope<BeichenRepairChannelControlRequest>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_REPAIR_CHANNEL_CONTROL_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    ensure_personal_beichen_available(&mode)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let command_id = request.command_id;
    let payload = request.payload.into_private_payload()?;
    let repair_app = app.clone();
    let operation_person_id = person_id.clone();
    let response = tauri::async_runtime::spawn_blocking(move || {
        repair_app
            .state::<DesktopBeichenState>()
            .repair_channel_control(&operation_person_id, payload)
    })
    .await
    .map_err(|_| "beichen.repair_channel_unavailable")??;
    if identity.authenticated_person_id()?.as_deref() != Some(person_id.as_str()) {
        return Err("beichen.request_owner_mismatch");
    }
    if response.get("contract").and_then(serde_json::Value::as_str)
        != Some(BEICHEN_REPAIR_CHANNEL_CONTROL_CONTRACT)
        || !repair_channel_response_is_safe(&response)
    {
        return Err("beichen.repair_channel_response_invalid");
    }
    CommandResponseEnvelope::succeeded(response_trace, command_id, response)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
async fn beichen_terminal_snapshot(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    beichen: State<'_, DesktopBeichenState>,
    request: CommandEnvelope<terminal::BeichenTerminalSnapshotRequest>,
) -> Result<CommandResponseEnvelope<terminal::BeichenTerminalSnapshot>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_TERMINAL_SNAPSHOT_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    ensure_personal_beichen_available(&mode)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let info = beichen.terminal_frontend_embed_info(&person_id)?;
    let snapshot = terminal::read_beichen_terminal(&info).await?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
fn beichen_active_subagents(
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    beichen: State<'_, DesktopBeichenState>,
    request: CommandEnvelope<terminal::BeichenTerminalSnapshotRequest>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_ACTIVE_SUBAGENTS_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    ensure_personal_beichen_available(&mode)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let result = beichen.active_workbench_tasks(&person_id)?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
async fn llm_workbench_control_snapshot(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchControlSnapshotPayload>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != LLM_WORKBENCH_CONTROL_SNAPSHOT_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        workbench.ensure_person_active(&person_id)?;
        let response_trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let snapshot = workbench.control_snapshot(&person_id, response_trace.clone())?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[tauri::command]
async fn llm_workbench_control_apply(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchControlApplyPayload>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != LLM_WORKBENCH_CONTROL_APPLY_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        workbench.ensure_person_active(&person_id)?;
        let response_trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let caller_idempotency_key = format!("desktop-control-{}", request.command_id);
        let result = workbench.control_apply(
            &person_id,
            response_trace.clone(),
            caller_idempotency_key,
            request.payload,
        )?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[tauri::command]
async fn llm_workbench_provider_management_snapshot(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchControlSnapshotPayload>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != LLM_WORKBENCH_PROVIDER_SNAPSHOT_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        workbench.ensure_person_active(&person_id)?;
        let response_trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let snapshot =
            workbench.provider_management_snapshot(&person_id, response_trace.clone())?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[tauri::command]
async fn llm_workbench_provider_management_test(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchProviderTestPayload>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != LLM_WORKBENCH_PROVIDER_TEST_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    app.state::<DesktopIdentityState>().authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    Err("llm.workbench.providers.beichen_managed")
}

#[tauri::command]
async fn llm_workbench_provider_management_apply(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchProviderApplyPayload>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != LLM_WORKBENCH_PROVIDER_APPLY_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    app.state::<DesktopIdentityState>().authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    Err("llm.workbench.providers.beichen_managed")
}

#[tauri::command]
async fn llm_workbench_managed_catalog_snapshot(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchControlSnapshotPayload>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != LLM_WORKBENCH_MANAGED_CATALOG_SNAPSHOT_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        workbench.ensure_person_active(&person_id)?;
        let response_trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result = workbench.managed_catalog_snapshot(&person_id, response_trace.clone())?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[tauri::command]
async fn llm_workbench_web_management_snapshot(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchControlSnapshotPayload>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != LLM_WORKBENCH_WEB_SNAPSHOT_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        workbench.ensure_person_active(&person_id)?;
        let response_trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result = workbench.web_management_snapshot(&person_id, response_trace.clone())?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[tauri::command]
async fn llm_workbench_web_management_apply(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchWebManagementApplyPayload>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != LLM_WORKBENCH_WEB_APPLY_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    app.state::<DesktopIdentityState>().authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    Err("llm.workbench.web.beichen_managed")
}

#[tauri::command]
async fn llm_workbench_ocr_settings_get(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchControlSnapshotPayload>,
) -> Result<CommandResponseEnvelope<yichen_contracts::LlmWorkbenchOcrSettingsSnapshot>, &'static str>
{
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != LLM_WORKBENCH_OCR_SETTINGS_GET_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        workbench.ensure_person_active(&person_id)?;
        let response_trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result = workbench.ocr_settings_snapshot(&person_id, response_trace.clone())?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[tauri::command]
async fn llm_workbench_ocr_settings_update(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchOcrSettingsUpdateRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::LlmWorkbenchOcrSettingsSnapshot>, &'static str>
{
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != LLM_WORKBENCH_OCR_SETTINGS_UPDATE_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        workbench.ensure_person_active(&person_id)?;
        let response_trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result =
            workbench.ocr_settings_update(&person_id, response_trace.clone(), request.payload)?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkbenchOcrDefaultPayload {
    model_id: Option<String>,
}

#[tauri::command]
async fn llm_workbench_ocr_default(
    app: AppHandle,
    request: CommandEnvelope<WorkbenchOcrDefaultPayload>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != "desktop.llm_workbench.ocr_default" {
            return Err("desktop.invalid_command_name");
        }
        let person_id = app.state::<DesktopIdentityState>().authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        workbench.ensure_person_active(&person_id)?;
        let trace = request.trace.child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result = workbench.ocr_default(&person_id, trace.clone(), request.payload.model_id)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[tauri::command]
async fn llm_workbench_ocr_catalog(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchControlSnapshotPayload>,
) -> Result<CommandResponseEnvelope<yichen_contracts::LlmWorkbenchOcrCatalogSnapshot>, &'static str>
{
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != LLM_WORKBENCH_OCR_CATALOG_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        workbench.ensure_person_active(&person_id)?;
        let response_trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result = workbench.ocr_catalog_snapshot(&person_id, response_trace.clone())?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[tauri::command]
async fn llm_workbench_ocr_policy_update(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchOcrPolicyUpdateRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::LlmWorkbenchOcrModelDescriptor>, &'static str>
{
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != LLM_WORKBENCH_OCR_POLICY_UPDATE_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        workbench.ensure_person_active(&person_id)?;
        let response_trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result =
            workbench.ocr_policy_update(&person_id, response_trace.clone(), request.payload)?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[tauri::command]
async fn llm_workbench_task_list(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchTaskListPayload>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != LLM_WORKBENCH_TASK_LIST_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        let response_trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result = workbench.task_list(&person_id, response_trace.clone(), request.payload)?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[tauri::command]
async fn llm_workbench_task_get(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchTaskGetPayload>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != LLM_WORKBENCH_TASK_GET_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        let response_trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result = workbench.task_get(&person_id, response_trace.clone(), request.payload)?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[tauri::command]
async fn llm_workbench_task_transcript(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchTaskTranscriptPayload>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != LLM_WORKBENCH_TASK_TRANSCRIPT_COMMAND {
            return Err("desktop.invalid_command_name");
        }
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        let response_trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result =
            workbench.task_transcript(&person_id, response_trace.clone(), request.payload)?;
        CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| LLM_WORKBENCH_REQUEST_WORKER_UNAVAILABLE)?
}

#[tauri::command]
async fn beichen_restart(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    request: CommandEnvelope<BeichenRestartRequest>,
) -> Result<CommandResponseEnvelope<BeichenRestartResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_RESTART_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    ensure_personal_beichen_available(&mode)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let restart_mode = request.payload.mode;
    let recovery_scope = if matches!(restart_mode, BeichenRestartMode::Normal) {
        let generation = app
            .state::<DesktopAuthenticatedRuntimeWarmupState>()
            .generation
            .load(std::sync::atomic::Ordering::Acquire);
        identity
            .authenticated_interconnect_scope()
            .ok()
            .flatten()
            .filter(|scope| scope.native.owner_person_id == person_id)
            .map(|scope| (generation, scope))
    } else {
        None
    };
    let restart_app = app.clone();
    let operating_system_pid = tauri::async_runtime::spawn_blocking(move || {
        let beichen = restart_app.state::<DesktopBeichenState>();
        match restart_mode {
            BeichenRestartMode::Normal => {
                let pid = beichen.restart_for_person(&person_id)?;
                if let Some((generation, scope)) = recovery_scope {
                    resume_authenticated_startup_after_beichen_recovery(
                        &restart_app, generation, &scope, None,
                    );
                }
                Ok(pid)
            }
            BeichenRestartMode::Repair => beichen.enter_repair_for_person(&person_id),
        }
    })
    .await
    .map_err(|_| "beichen.restart_failed")??;
    let result = BeichenRestartResult {
        operating_system_pid,
    };
    result.validate().map_err(|_| "beichen.restart_failed")?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn emit_beichen_update(
    app: &AppHandle,
    trace: &TraceContext,
    sequence: &mut u64,
    update: BeichenConversationUpdate,
) -> Result<(), &'static str> {
    update
        .validate()
        .map_err(|_| "beichen.conversation_update_invalid")?;
    *sequence = sequence.saturating_add(1);
    let event = EventEnvelope::new(
        trace.clone(),
        ipc::random_hex(16)?,
        BEICHEN_CONVERSATION_EVENT,
        *sequence,
        ipc::unix_time_ms()?,
        update,
    )
    .map_err(|_| "beichen.conversation_event_invalid")?;
    app.emit_to("main", BEICHEN_CONVERSATION_CHANNEL, event)
        .map_err(|_| "beichen.conversation_event_delivery_failed")
}

fn emit_beichen_terminal_delivery(
    app: &AppHandle,
    delivery: &beichen_conversation_inbox::ConversationTerminalDelivery,
) -> Result<(), &'static str> {
    let event = EventEnvelope::new(
        delivery.trace.clone(),
        ipc::random_hex(16)?,
        BEICHEN_CONVERSATION_TERMINAL_WAKE_EVENT,
        1,
        ipc::unix_time_ms()?,
        (),
    )
    .map_err(|_| "beichen.conversation_terminal_event_invalid")?;
    app.emit_to("main", BEICHEN_CONVERSATION_TERMINAL_WAKE_CHANNEL, event)
        .map_err(|_| "beichen.conversation_terminal_event_delivery_failed")
}

#[allow(clippy::large_enum_variant)]
enum SidecarAiAvatarActionMapping {
    NotAction,
    DropMalformed,
    Action(BeichenConversationUpdate),
}

fn map_ai_avatar_action_update(
    event: SidecarStreamEventKind,
    payload: &serde_json::Value,
    request_id: &str,
    sidecar_sequence: u32,
) -> SidecarAiAvatarActionMapping {
    if !matches!(event, SidecarStreamEventKind::Status)
        || payload.get("kind").and_then(|value| value.as_str()) != Some("ai_avatar_action")
    {
        return SidecarAiAvatarActionMapping::NotAction;
    }
    let Some(text) = payload.get("text").and_then(|value| value.as_str()) else {
        return SidecarAiAvatarActionMapping::DropMalformed;
    };
    if text.is_empty() || text.len() > 512 {
        return SidecarAiAvatarActionMapping::DropMalformed;
    }
    SidecarAiAvatarActionMapping::Action(BeichenConversationUpdate {
        completion_reason: None,
        cot_enabled: None,
        request_id: request_id.to_owned(),
        sidecar_sequence: Some(sidecar_sequence),
        kind: BeichenConversationUpdateKind::Status,
        text: Some(text.to_owned()),
        code: Some("ai_avatar.action".to_owned()),
        attachment: None,
        progress: None,
        interaction: None,
    })
}

#[cfg(test)]
mod ai_avatar_action_mapping_tests {
    use super::*;

    #[test]
    fn structured_avatar_action_maps_to_hidden_frontend_status() {
        let payload = serde_json::json!({
            "kind": "ai_avatar_action",
            "text": "{\"channel\":\"ai_avatar\",\"action\":\"desktop_pet.wave\"}"
        });
        let SidecarAiAvatarActionMapping::Action(update) =
            map_ai_avatar_action_update(SidecarStreamEventKind::Status, &payload, "request-1", 17)
        else {
            panic!("expected mapped AI avatar action");
        };
        assert_eq!(update.request_id, "request-1");
        assert_eq!(update.sidecar_sequence, Some(17));
        assert!(matches!(update.kind, BeichenConversationUpdateKind::Status));
        assert_eq!(update.code.as_deref(), Some("ai_avatar.action"));
        assert_eq!(
            update.text.as_deref(),
            Some("{\"channel\":\"ai_avatar\",\"action\":\"desktop_pet.wave\"}")
        );
        assert!(update.attachment.is_none());
        assert!(update.progress.is_none());
        assert!(update.validate().is_ok());
    }

    #[test]
    fn non_status_and_malformed_avatar_events_never_map() {
        let valid_payload = serde_json::json!({
            "kind": "ai_avatar_action",
            "text": "{\"channel\":\"ai_avatar\",\"action\":\"desktop_pet.wave\"}"
        });
        assert!(matches!(
            map_ai_avatar_action_update(
                SidecarStreamEventKind::Delta,
                &valid_payload,
                "request-1",
                1,
            ),
            SidecarAiAvatarActionMapping::NotAction
        ));
        for malformed in [
            serde_json::json!({"kind": "ai_avatar_action"}),
            serde_json::json!({"kind": "ai_avatar_action", "text": 1}),
            serde_json::json!({"kind": "ai_avatar_action", "text": ""}),
            serde_json::json!({"kind": "ai_avatar_action", "text": "x".repeat(513)}),
        ] {
            assert!(matches!(
                map_ai_avatar_action_update(
                    SidecarStreamEventKind::Status,
                    &malformed,
                    "request-1",
                    1,
                ),
                SidecarAiAvatarActionMapping::DropMalformed
            ));
        }
        assert!(matches!(
            map_ai_avatar_action_update(
                SidecarStreamEventKind::Status,
                &serde_json::json!({"kind": "status", "text": "working"}),
                "request-1",
                1,
            ),
            SidecarAiAvatarActionMapping::NotAction
        ));
    }
}

fn sidecar_conversation_progress(
    payload: &serde_json::Value,
    sequence: u32,
    label: &str,
) -> BeichenConversationProgress {
    let kind = match payload.get("phase").and_then(|value| value.as_str()) {
        Some("thinking") => BeichenConversationProgressKind::Thinking,
        Some("tool_call") => BeichenConversationProgressKind::ToolCall,
        Some("tool_result") => BeichenConversationProgressKind::ToolResult,
        _ => BeichenConversationProgressKind::Status,
    };
    let state = match payload.get("status").and_then(|value| value.as_str()) {
        Some("success" | "notice") => BeichenConversationProgressState::Completed,
        Some("warning" | "error") => BeichenConversationProgressState::Failed,
        _ => BeichenConversationProgressState::Running,
    };
    let item_id = payload
        .get("item_id")
        .and_then(|value| value.as_str())
        .or_else(|| payload.get("tool_call_id").and_then(|value| value.as_str()))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("progress-{sequence}"));
    BeichenConversationProgress {
        item_id,
        kind,
        state,
        label: label.to_owned(),
        detail: payload
            .get("tool_name")
            .and_then(|value| value.as_str())
            .map(str::to_owned),
        subagent_task: payload
            .get("subagent_task")
            .and_then(|value| value.as_str())
            .map(str::to_owned),
        reasoning: payload
            .get("reasoning")
            .and_then(|value| {
                serde_json::from_value::<BeichenConversationReasoning>(value.clone()).ok()
            })
            .filter(|reasoning| {
                kind == BeichenConversationProgressKind::Thinking && reasoning.validate().is_ok()
            }),
    }
}

#[cfg(test)]
mod sidecar_conversation_progress_tests {
    use super::*;

    #[test]
    fn explicit_budget_item_id_is_stable_across_updates() {
        let progress = sidecar_conversation_progress(
            &serde_json::json!({
                "phase": "budget",
                "status": "notice",
                "item_id": "agent-budget"
            }),
            17,
            "工具调用 2 / 240，估算输入余量 42,000 tokens",
        );

        assert_eq!(progress.item_id, "agent-budget");
        assert!(matches!(
            progress.kind,
            BeichenConversationProgressKind::Status
        ));
        assert!(matches!(
            progress.state,
            BeichenConversationProgressState::Completed
        ));
    }

    #[test]
    fn debug_reasoning_is_typed_and_separate_from_normal_status_text() {
        let mut payload = serde_json::json!({
            "phase": "thinking", "status": "success", "item_id": "reasoning:inv-main",
            "reasoning": {
                "text": "Provider reasoning", "invocation_id": "inv-main", "scope": "reply",
                "tool_call_ids": [], "observed_at_unix_ms": 10, "truncated": false
            }
        });
        let progress = sidecar_conversation_progress(&payload, 2, "Model thinking");
        assert_eq!(progress.label, "Model thinking");
        assert_eq!(progress.reasoning.unwrap().text, "Provider reasoning");
        payload["phase"] = serde_json::json!("tool_result");
        assert!(
            sidecar_conversation_progress(&payload, 3, "Tool finished")
                .reasoning
                .is_none()
        );
        payload["phase"] = serde_json::json!("thinking");
        payload["reasoning"]["truncated"] = serde_json::json!("false");
        assert!(
            sidecar_conversation_progress(&payload, 4, "Model thinking")
                .reasoning
                .is_none()
        );
    }
}

fn sidecar_attachment_local_path(value: &serde_json::Value) -> Option<String> {
    value
        .get("locators")?
        .as_array()?
        .iter()
        .find(|locator| locator.get("kind").and_then(|kind| kind.as_str()) == Some("local_path"))?
        .get("value")?
        .as_str()
        .map(str::to_owned)
}

#[tauri::command]
fn desktop_autostart_status(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    lifecycle: State<'_, DesktopLifecycleState>,
    request: CommandEnvelope<DesktopAutostartStatusRequest>,
) -> Result<CommandResponseEnvelope<DesktopAutostartStatus>, &'static str> {
    lifecycle.handle_autostart_status(&app, request, identity.is_authenticated()?)
}

#[tauri::command]
fn desktop_autostart_change(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    lifecycle: State<'_, DesktopLifecycleState>,
    request: CommandEnvelope<DesktopAutostartChangeRequest>,
) -> Result<CommandResponseEnvelope<DesktopAutostartStatus>, &'static str> {
    lifecycle.handle_autostart_change(&app, request, identity.is_authenticated()?)
}

#[tauri::command]
fn desktop_close_preference_status(
    lifecycle: State<'_, DesktopLifecycleState>,
    request: CommandEnvelope<DesktopClosePreferenceStatusRequest>,
) -> Result<CommandResponseEnvelope<DesktopClosePreference>, &'static str> {
    lifecycle.handle_close_preference_status(request)
}

#[tauri::command]
fn desktop_close_preference_change(
    lifecycle: State<'_, DesktopLifecycleState>,
    request: CommandEnvelope<DesktopClosePreferenceChangeRequest>,
) -> Result<CommandResponseEnvelope<DesktopClosePreference>, &'static str> {
    lifecycle.handle_close_preference_change(request)
}

#[tauri::command]
fn desktop_close_decide(
    app: AppHandle,
    lifecycle: State<'_, DesktopLifecycleState>,
    request: CommandEnvelope<DesktopCloseDecisionRequest>,
) -> Result<CommandResponseEnvelope<DesktopCloseDecisionResult>, &'static str> {
    lifecycle.handle_close_decision(&app, request)
}

#[tauri::command]
async fn desktop_exit_plan(
    app: tauri::AppHandle,
    request: CommandEnvelope<DesktopExitPlanRequest>,
) -> Result<CommandResponseEnvelope<DesktopExitPlan>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let trace = request.trace.clone();
        app.state::<DesktopLifecycleState>()
            .handle_exit_plan(request, |observed_at_unix_ms| {
                system_job_status::collect_exit_activity(
                    observed_at_unix_ms,
                    trace,
                    &app.state::<DesktopBeichenState>(),
                    &app.state::<DesktopLlmWorkbenchState>(),
                )
            })
    })
    .await
    .map_err(|_| "system_activity.worker_failed")?
}

fn shutdown_authenticated_postgres(app: &AppHandle) {
    app.state::<xingshi_formal::DesktopXingshiFormalState>()
        .stop_active();
    app.state::<DesktopBeichenState>()
        .detach_xingshi_cognition_reader();
    // The App-scoped gateway retains no store; its current-scope/offline gates
    // remain authoritative while an authenticated store is stopped or replaced.
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    let postgres = app.state::<DesktopPostgresState>();
    match coordinator.postgres_operation.lock() {
        Ok(mut operation) => {
            operation.clear();
            postgres.shutdown();
        }
        Err(_) => postgres.shutdown(),
    }
}

#[tauri::command]
async fn desktop_exit_confirm(
    app: AppHandle,
    request: CommandEnvelope<DesktopExitConfirmRequest>,
) -> Result<CommandResponseEnvelope<DesktopExitConfirmResult>, &'static str> {
    desktop_exit_confirm_for(app, request, None).await
}

pub(crate) async fn desktop_exit_confirm_for(
    app: AppHandle,
    request: CommandEnvelope<DesktopExitConfirmRequest>,
    update: Option<desktop_update::ExitForUpdate>,
) -> Result<CommandResponseEnvelope<DesktopExitConfirmResult>, &'static str> {
    let failure_app = app.clone();
    let failure_trace = request.trace.clone();
    let failure_command_id = request.command_id.clone();
    match tauri::async_runtime::spawn_blocking(move || {
        let span = interconnect_debug::Span::new("desktop.exit.confirm");
        interconnect_debug::record_command_trace(&request.trace.trace_id);
        let result = (|| {
            let trace = request.trace.clone();
            let (response, should_exit) = {
                let lifecycle = app.state::<DesktopLifecycleState>();
                let (response, preparation) = desktop_exit_confirm_response(&lifecycle, request)?;
                if let Some(preparation) = preparation {
                    let prepare = || prepare_desktop_owned_shutdown(&app);
                    let result = match update {
                        Some(update) => app.state::<dependencies::DesktopDependencyJobs>()
                            .begin_upgrade(|| desktop_update::launch_from_confirmed_exit(&app, update, trace, prepare)),
                        None => prepare(),
                    };
                    if let Err(code) = result {
                        interconnect_debug::record("desktop.exit.preparation_failed", Some(code), 0, None, None);
                        let terminal = app.state::<DesktopInterconnectState>().is_stopped();
                        if terminal {
                            interconnect_debug::record("desktop.exit.terminal_pending", Some(code), 0, None, None);
                        }
                        let _ = lifecycle::restore_main_window(&app);
                        return preparation.fail(response, code, terminal);
                    }
                    preparation.approve();
                    (response, true)
                } else {
                    (response, false)
                }
            };
            if should_exit {
                schedule_desktop_exit(app);
            }
            Ok(response)
        })();
        span.finish(result)
    })
    .await
    {
        Ok(response) => response,
        Err(_) => lifecycle::exit_preparation_failed(failure_trace, failure_command_id,
            "desktop.exit_worker_failed", failure_app.state::<DesktopInterconnectState>().is_stopped()),
    }
}

fn desktop_exit_confirm_response(
    lifecycle: &DesktopLifecycleState,
    request: CommandEnvelope<DesktopExitConfirmRequest>,
) -> Result<
    (
        CommandResponseEnvelope<DesktopExitConfirmResult>,
        Option<lifecycle::DesktopExitPreparation<'_>>,
    ),
    &'static str,
> {
    lifecycle.handle_exit_confirm(request)
}

fn prepare_desktop_owned_shutdown(app: &AppHandle) -> Result<(), &'static str> {
    desktop_shutdown_stage("desktop.exit.voice", || app.state::<voice_wake::VoiceWakeState>().stop_all())?;
    let interconnect = app.state::<DesktopInterconnectState>();
    let deadline = interconnect.terminal_deadline()?;
    desktop_shutdown_stage("desktop.exit.interconnect", || interconnect.shutdown_before(deadline))?;
    desktop_shutdown_stage("desktop.exit.local_files", || app.state::<local_file_runtime::DesktopLocalFilesState>()
        .try_terminal(deadline))
}

fn desktop_shutdown_stage(stage: &'static str, action: impl FnOnce() -> Result<(), &'static str>) -> Result<(), &'static str> {
    let started = std::time::Instant::now();
    interconnect_debug::record(stage, Some("interconnect.operation_started"), 0, None, None);
    let result = action();
    interconnect_debug::record(stage, Some(result.as_ref().err().copied().unwrap_or("interconnect.command_returned")),
        started.elapsed().as_millis() as u64, None, None);
    result
}

pub(crate) fn schedule_desktop_exit(app: AppHandle) {
    if !app.state::<DesktopLifecycleState>().exit_approved() {
        return;
    }
    app.state::<DesktopAuthenticatedRuntimeWarmupState>()
        .advance_generation();
    // Return control to the webview immediately. Graceful sidecar shutdown may
    // legitimately wait for its timeout, but it must not make the close button
    // look frozen.
    let _ = lifecycle::hide_main_window(&app);
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let resource_manager = app.state::<DesktopResourceManagerState>().inner().clone();
        resource_manager.request_index_worker_shutdown();
        if let Some(index) = app.try_state::<resource_index_commands::DesktopResourceIndexState>() {
            index.shutdown();
        }
        app.state::<xingshi_formal::DesktopXingshiFormalState>()
            .shutdown();
        app.state::<DesktopBeichenState>()
            .detach_xingshi_cognition_reader();
        app.state::<DesktopBeichenState>()
            .detach_xingshi_formal_gateway();
        app.state::<DesktopBeichenState>().shutdown();
        app.state::<DesktopLlmWorkbenchState>().shutdown();
        let _ = resource_manager.join_index_worker(std::time::Duration::from_secs(2));
        shutdown_authenticated_postgres(&app);
        let _ = app
            .state::<browser_service::BrowserServiceHost>()
            .invalidate(&app);
        app.state::<DesktopDiagnosticsState>().support_log().record_lifecycle(
            LifecycleOperation::ExitReady, None, Some(started.elapsed()), None,
        );
        app.exit(0);
    });
}

#[derive(Default)]
struct AuthenticatedPostgresOperationState {
    database_key: Option<String>,
    ready: bool,
    last_error: Option<&'static str>,
}

impl AuthenticatedPostgresOperationState {
    fn store_is_reusable(&self, database_key: &str) -> bool {
        self.ready && self.database_key.as_deref() == Some(database_key)
    }

    fn requires_workspace_deactivation(&self, database_key: &str) -> bool {
        self.database_key
            .as_deref()
            .is_some_and(|current| current != database_key)
    }

    fn begin_activation(&mut self, database_key: &str) {
        self.database_key = Some(database_key.to_owned());
        self.ready = false;
        self.last_error = None;
    }

    fn record_failure(&mut self, error: &'static str) {
        self.ready = false;
        self.last_error = Some(error);
    }

    fn record_ready(&mut self, database_key: String) {
        self.database_key = Some(database_key);
        self.ready = true;
        self.last_error = None;
    }

    fn clear(&mut self) {
        self.database_key = None;
        self.ready = false;
        self.last_error = None;
    }
}

#[derive(Default)]
struct DesktopAuthenticatedRuntimeWarmupState {
    generation: std::sync::atomic::AtomicU64,
    startup_progress: desktop_startup_progress::StartupProgress,
    pending_identity_cleanup: std::sync::Mutex<std::collections::BTreeSet<String>>,
    beichen_operation: std::sync::Mutex<()>,
    beichen_post_upgrade: version_maintenance::BeichenPostUpgradeAttempt,
    llm_workbench_operation: std::sync::Mutex<()>,
    capability_readiness: std::sync::Mutex<CapabilityReadinessRefresh>,
    postgres_operation: std::sync::Mutex<AuthenticatedPostgresOperationState>,
}

#[derive(Default)]
struct CapabilityReadinessRefresh {
    observed: Option<(u64, llm_workbench::LlmWorkbenchReadiness)>,
    attempts: u8,
    published: bool,
}

impl CapabilityReadinessRefresh {
    fn begin(&mut self, generation: u64, readiness: llm_workbench::LlmWorkbenchReadiness) -> bool {
        let observed = (generation, readiness);
        if self.observed.as_ref() != Some(&observed) {
            self.observed = Some(observed);
            self.attempts = 0;
            self.published = false;
        }
        // Transient persistence errors get bounded retries; manual refresh remains available.
        if self.published || self.attempts >= 3 {
            return false;
        }
        self.attempts += 1;
        true
    }
}

impl DesktopAuthenticatedRuntimeWarmupState {
    fn with_beichen_identity_operation<T>(
        &self,
        deadline: std::time::Instant,
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let _guard = loop {
            match self.beichen_operation.try_lock() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    return Err("beichen.state_unavailable");
                }
                Err(std::sync::TryLockError::WouldBlock)
                    if std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    return Err("beichen.shutdown_timed_out");
                }
            }
        };
        operation()
    }

    fn advance_generation(&self) -> u64 {
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            .wrapping_add(1)
    }

    fn is_current(&self, generation: u64) -> bool {
        self.generation.load(std::sync::atomic::Ordering::Acquire) == generation
    }

    fn record_beichen_startup_recovery(
        &self,
        generation: u64,
        person_id: &str,
        worker_generation: u64,
        observed_worker_generation: Option<u64>,
    ) -> Option<bool> {
        if !self.is_current(generation)
            || observed_worker_generation.is_some_and(|observed| observed != worker_generation)
            || !self.startup_progress.needs_beichen_recovery(generation, person_id)
        {
            return None;
        }
        Some(self.startup_progress.record_beichen_recovery(generation, person_id))
    }

    fn remember_cleanup_person(&self, person_id: Option<&str>) {
        if let Some(person_id) = person_id {
            self.pending_identity_cleanup
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(person_id.to_owned());
        }
    }

    fn cleanup_identity_scopes(
        &self,
        mut cleanup: impl FnMut(Option<&str>) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let people: Vec<_> = self
            .pending_identity_cleanup
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect();
        if people.is_empty() {
            return cleanup(None);
        }
        let mut first_error = None;
        for person_id in people {
            match cleanup(Some(&person_id)) {
                Ok(()) => {
                    self.pending_identity_cleanup
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&person_id);
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
#[path = "authenticated_postgres_supervisor_tests.rs"]
mod supervisor_shutdown_regression;

#[cfg(test)]
mod authenticated_runtime_warmup_state_tests {
    use super::{
        AuthenticatedPostgresOperationState, DesktopAuthenticatedRuntimeWarmupState,
        RESOURCE_INDEX_WORKER_POOL_SIZE, RESOURCE_STAGE1_WATCHDOG_INTERVAL,
        ResourceIndexWorkerPass, resource_cancel_worker_wait,
        resource_index_worker_blocked_by_identity_transition, resource_index_worker_wait,
    };
    use super::{StartupStage, StartupStatus};

    #[test]
    fn beichen_startup_recovery_accepts_manual_restart_and_current_maintenance_observation() {
        for observed_worker in [None, Some(42)] {
            let coordinator = DesktopAuthenticatedRuntimeWarmupState::default();
            let generation = coordinator.advance_generation();
            let progress = &coordinator.startup_progress;
            progress.begin(generation, "person-a");
            assert!(progress.record_beichen_repair(generation, "person-a"));
            let status = || progress.snapshot(generation, "person-a").unwrap().stages;
            assert_eq!(status()[&StartupStage::Beichen], StartupStatus::Repair);
            assert_eq!(status()[&StartupStage::Workbench], StartupStatus::Unavailable);

            assert_eq!(
                coordinator.record_beichen_startup_recovery(generation, "person-a", 42, observed_worker),
                Some(true)
            );
            assert_eq!(status()[&StartupStage::Beichen], StartupStatus::Ready);
            assert_eq!(status()[&StartupStage::Workbench], StartupStatus::Unavailable);
            assert!(progress.claim_workbench_loading(generation, "person-a", true));
            assert_eq!(status()[&StartupStage::Workbench], StartupStatus::Loading);
            assert_eq!(
                coordinator.record_beichen_startup_recovery(generation, "person-a", 42, Some(42)),
                None
            );
            assert!(!progress.claim_workbench_loading(generation, "person-a", true));
            let ready = crate::desktop_startup_progress::WorkbenchStartupObservation::Ready;
            assert!(!progress.observe_workbench(generation, "person-a", "manager-a", ready));
            assert!(progress.record_workbench_activation(generation, "person-a", "manager-a".to_owned()));
            assert!(progress.observe_workbench(generation, "person-a", "manager-a", ready));
            assert_eq!(status()[&StartupStage::Workbench], StartupStatus::Ready);
        }
    }

    #[test]
    fn beichen_startup_recovery_ignores_stale_desktop_worker_and_person_observations() {
        let coordinator = DesktopAuthenticatedRuntimeWarmupState::default();
        let old_generation = coordinator.advance_generation();
        let generation = coordinator.advance_generation();
        let progress = &coordinator.startup_progress;
        progress.begin(generation, "person-a");
        assert!(progress.record_beichen_repair(generation, "person-a"));

        for (generation, person, observed_worker) in [
            (old_generation, "person-a", Some(42)),
            (generation, "person-b", Some(42)),
            (generation, "person-a", Some(41)),
        ] {
            assert_eq!(
                coordinator.record_beichen_startup_recovery(generation, person, 42, observed_worker),
                None
            );
        }
        let status = progress.snapshot(generation, "person-a").unwrap().stages;
        assert_eq!(status[&StartupStage::Beichen], StartupStatus::Repair);
        assert_eq!(status[&StartupStage::Workbench], StartupStatus::Unavailable);
    }

    #[test]
    fn post_revocation_logout_errors_have_a_distinct_recovery_boundary() {
        for (response, cleanup, finish) in [
            (Err("identity.registry_unavailable"), Ok(()), Ok(())),
            (Ok(1), Err("synthetic.cleanup_failed"), Ok(())),
            (Ok(1), Ok(()), Err("synthetic.transition_failed")),
        ] {
            assert_eq!(
                super::revoked_identity_logout_result(response, cleanup, finish),
                Err("identity.logout_recovery_required")
            );
        }
        assert_eq!(
            super::revoked_identity_logout_result(Ok(1), Ok(()), Ok(())),
            Ok(1)
        );
        let request = yichen_contracts::CommandEnvelope::new(
            crate::ipc::fresh_trace().expect("trace"),
            "invalid-logout-request",
            crate::auth::IDENTITY_STATUS_COMMAND,
            yichen_contracts::IdentityLogoutRequest {},
        )
        .expect("request");
        assert_eq!(
            crate::auth::validate_identity_request(&request, crate::auth::IDENTITY_LOGOUT_COMMAND),
            Err("desktop.invalid_command_name")
        );
    }

    #[test]
    fn identity_cleanup_keeps_failed_old_scope_until_a_successful_locked_retry() {
        let coordinator = DesktopAuthenticatedRuntimeWarmupState::default();
        coordinator.remember_cleanup_person(Some("old-a"));
        coordinator.remember_cleanup_person(Some("old-b"));
        let mut attempted = Vec::new();
        assert_eq!(
            coordinator.cleanup_identity_scopes(|person_id| {
                attempted.push(person_id.map(str::to_owned));
                if person_id == Some("old-a") {
                    Err("synthetic.old_scope_failed")
                } else {
                    Ok(())
                }
            }),
            Err("synthetic.old_scope_failed")
        );
        assert_eq!(
            attempted,
            vec![Some("old-a".to_owned()), Some("old-b".to_owned())]
        );
        attempted.clear();
        coordinator
            .cleanup_identity_scopes(|person_id| {
                attempted.push(person_id.map(str::to_owned));
                Ok(())
            })
            .expect("old scope retry");
        assert_eq!(attempted, vec![Some("old-a".to_owned())]);
        attempted.clear();
        coordinator
            .cleanup_identity_scopes(|person_id| {
                attempted.push(person_id.map(str::to_owned));
                Ok(())
            })
            .expect("fresh cleanup still runs");
        assert_eq!(attempted, vec![None]);
    }

    #[test]
    fn beichen_identity_operation_wait_is_bounded_and_does_not_execute_on_timeout() {
        let coordinator = DesktopAuthenticatedRuntimeWarmupState::default();
        let locked = coordinator.beichen_operation.lock().unwrap();
        let started = std::time::Instant::now();
        let mut executed = false;
        assert_eq!(
            coordinator.with_beichen_identity_operation(
                started + std::time::Duration::from_millis(40),
                || {
                    executed = true;
                    Ok(())
                }
            ),
            Err("beichen.shutdown_timed_out")
        );
        assert!(!executed);
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        drop(locked);
        coordinator
            .with_beichen_identity_operation(std::time::Instant::now(), || {
                executed = true;
                Ok(())
            })
            .unwrap();
        assert!(executed);
    }

    #[test]
    fn beichen_identity_operation_serializes_delayed_warmup_with_logout() {
        use std::sync::{Arc, Barrier, Mutex};
        use std::time::{Duration, Instant};
        let coordinator = Arc::new(DesktopAuthenticatedRuntimeWarmupState::default());
        let authenticated = Arc::new(Mutex::new(Some("old-person")));
        let bound = Arc::new(Mutex::new(Some("old-person")));
        let ready = Arc::new(Barrier::new(2));
        let cleanup_guard = coordinator.beichen_operation.lock().unwrap();
        let worker_coordinator = Arc::clone(&coordinator);
        let worker_authenticated = Arc::clone(&authenticated);
        let worker_bound = Arc::clone(&bound);
        let worker_ready = Arc::clone(&ready);
        let delayed = std::thread::spawn(move || {
            worker_ready.wait();
            worker_coordinator.with_beichen_identity_operation(
                Instant::now() + Duration::from_secs(2),
                || {
                    if *worker_authenticated.lock().unwrap() == Some("old-person") {
                        *worker_bound.lock().unwrap() = Some("old-person");
                    }
                    Ok(())
                },
            )
        });
        ready.wait();
        *authenticated.lock().unwrap() = None;
        *bound.lock().unwrap() = None;
        drop(cleanup_guard);
        delayed.join().unwrap().unwrap();
        assert!(
            bound.lock().unwrap().is_none(),
            "stale warmup must recheck identity after the cleanup fence"
        );
    }

    #[test]
    fn a_new_authentication_or_logout_invalidates_older_warmup_work() {
        let state = DesktopAuthenticatedRuntimeWarmupState::default();
        let first = state.advance_generation();
        assert!(state.is_current(first));
        let second = state.advance_generation();
        assert!(
            !state.is_current(first),
            "superseded warmup work has no authority to stop or publish runtime state"
        );
        assert!(state.is_current(second));
    }

    #[test]
    fn authenticated_server_restore_follows_postgres_before_optional_credentials() {
        let steps = std::cell::RefCell::new(Vec::new());
        let result = super::warm_authenticated_postgres_in_order(
            || true,
            || {
                steps.borrow_mut().push("postgres_ready");
                Ok(())
            },
            || steps.borrow_mut().push("server_restore"),
            || {
                steps.borrow_mut().push("installation_root");
                Err("synthetic.credential_warning")
            },
        );
        assert_eq!(result, Err("synthetic.credential_warning"));
        assert_eq!(
            *steps.borrow(),
            vec!["postgres_ready", "server_restore", "installation_root"]
        );
    }

    #[test]
    fn authenticated_server_restore_does_not_run_when_postgres_activation_fails() {
        assert_eq!(
            super::warm_authenticated_postgres_in_order(
                || true,
                || Err("postgres.runtime_start_failed"),
                || panic!("server restore requires the real authenticated store"),
                || panic!("later warmup must not run after activation failure"),
            ),
            Err("postgres.runtime_start_failed")
        );
    }

    #[test]
    fn authenticated_server_restore_does_not_run_after_generation_change() {
        let state = DesktopAuthenticatedRuntimeWarmupState::default();
        let generation = state.advance_generation();
        super::warm_authenticated_postgres_in_order(
            || state.is_current(generation),
            || {
                state.advance_generation();
                Ok(())
            },
            || panic!("an old activation cannot restore a new identity's listener"),
            || panic!("an old activation cannot finish a new identity's warmup"),
        )
        .unwrap();
        super::warm_authenticated_postgres_in_order(
            || state.is_current(generation),
            || panic!("a previously invalidated worker must not activate storage"),
            || panic!("a previously invalidated worker must not restore a listener"),
            || panic!("a previously invalidated worker must not finish warmup"),
        )
        .unwrap();
    }

    #[test]
    fn capability_refresh_tracks_readiness_identity_and_legacy_ready_once() {
        let mut gate = super::CapabilityReadinessRefresh::default();
        let mut readiness = super::llm_workbench::LlmWorkbenchReadiness {
            person_id: "person-a".to_owned(),
            manager_instance_ref: "runtime-a".to_owned(),
            available: false,
        };
        assert!(gate.begin(1, readiness.clone()));
        gate.published = true;
        assert!(
            !gate.begin(1, readiness.clone()),
            "Starting does not repeatedly refresh"
        );
        readiness.available = true;
        assert!(
            gate.begin(1, readiness.clone()),
            "Ready republishes the registry"
        );
        gate.published = true;
        assert!(!gate.begin(1, readiness.clone()));
        readiness.person_id = "person-b".to_owned();
        assert!(
            gate.begin(2, readiness.clone()),
            "a new identity gets its own projection"
        );
        gate.published = true;
        assert!(
            gate.begin(3, readiness.clone()),
            "reauthentication invalidates the old projection"
        );
        let mut legacy = super::CapabilityReadinessRefresh::default();
        assert!(
            legacy.begin(1, readiness.clone()),
            "already-Ready startup still publishes"
        );
        legacy.published = true;
        assert!(!legacy.begin(1, readiness.clone()));
        readiness.available = false;
        assert!(
            legacy.begin(1, readiness),
            "a stopped runtime withdraws its capability"
        );
    }

    #[test]
    fn capability_refresh_failures_have_bounded_retries_per_transition() {
        let mut gate = super::CapabilityReadinessRefresh::default();
        let mut readiness = super::llm_workbench::LlmWorkbenchReadiness {
            person_id: "person-a".to_owned(),
            manager_instance_ref: "runtime-a".to_owned(),
            available: false,
        };
        for _ in 0..3 {
            assert!(gate.begin(1, readiness.clone()));
        }
        assert!(!gate.begin(1, readiness.clone()));
        readiness.available = true;
        assert!(gate.begin(1, readiness));
    }

    #[test]
    fn postgres_readiness_is_scoped_to_the_authenticated_database() {
        let mut state = AuthenticatedPostgresOperationState::default();
        state.begin_activation("workspace-a");
        assert!(!state.store_is_reusable("workspace-a"));
        assert!(!state.requires_workspace_deactivation("workspace-a"));

        state.record_ready("workspace-a".to_owned());
        assert!(state.store_is_reusable("workspace-a"));
        assert!(state.requires_workspace_deactivation("workspace-b"));

        state.record_failure("postgres.runtime_start_failed");
        assert!(!state.store_is_reusable("workspace-a"));
        assert_eq!(state.last_error, Some("postgres.runtime_start_failed"));

        state.clear();
        assert!(state.database_key.is_none());
        assert!(!state.ready);
        assert!(state.last_error.is_none());
    }

    #[test]
    fn resource_index_worker_errors_back_off_independently_and_success_resets() {
        assert_eq!(RESOURCE_INDEX_WORKER_POOL_SIZE, 2);
        assert_eq!(
            RESOURCE_STAGE1_WATCHDOG_INTERVAL,
            std::time::Duration::from_secs(5)
        );
        let mut first_worker_errors = 0;
        for expected_seconds in [1, 2, 5, 10, 30, 30] {
            assert_eq!(
                resource_index_worker_wait(
                    ResourceIndexWorkerPass::Error,
                    &mut first_worker_errors,
                ),
                Some(std::time::Duration::from_secs(expected_seconds))
            );
        }
        let mut second_worker_errors = 0;
        assert_eq!(
            resource_index_worker_wait(ResourceIndexWorkerPass::Error, &mut second_worker_errors),
            Some(std::time::Duration::from_secs(1))
        );
        assert_eq!(first_worker_errors, 6);
        assert_eq!(second_worker_errors, 1);
        assert_eq!(
            resource_index_worker_wait(ResourceIndexWorkerPass::Idle, &mut first_worker_errors),
            Some(std::time::Duration::from_secs(30))
        );
        assert_eq!(first_worker_errors, 0);
        assert_eq!(second_worker_errors, 1);
        assert_eq!(
            resource_index_worker_wait(ResourceIndexWorkerPass::Error, &mut first_worker_errors),
            Some(std::time::Duration::from_secs(1))
        );
        assert_eq!(
            resource_index_worker_wait(ResourceIndexWorkerPass::Error, &mut second_worker_errors),
            Some(std::time::Duration::from_secs(2))
        );
        assert_eq!(
            resource_index_worker_wait(
                ResourceIndexWorkerPass::Outcome(
                    crate::resource_index_executor::ResourceIndexConsumerOutcome::Contended,
                ),
                &mut second_worker_errors,
            ),
            Some(std::time::Duration::from_millis(250))
        );
        assert_eq!(second_worker_errors, 0);
    }

    #[test]
    fn cancellation_cleanup_has_its_own_short_poll_and_error_backoff() {
        let mut errors = 0;
        assert_eq!(
            resource_cancel_worker_wait(ResourceIndexWorkerPass::Idle, &mut errors),
            Some(std::time::Duration::from_secs(1))
        );
        assert_eq!(errors, 0);
        assert_eq!(
            resource_cancel_worker_wait(
                ResourceIndexWorkerPass::Outcome(
                    super::resource_index_executor::ResourceIndexConsumerOutcome::Deferred,
                ),
                &mut errors,
            ),
            Some(std::time::Duration::from_millis(100))
        );
        assert_eq!(
            resource_cancel_worker_wait(ResourceIndexWorkerPass::Error, &mut errors),
            Some(std::time::Duration::from_secs(1))
        );
    }

    #[test]
    fn resource_index_schedule_wait_is_silent_without_changing_backoff_or_task_observations() {
        use crate::diagnostics::support_log::SchedulerOutcome;
        use crate::resource_index_executor::ResourceIndexConsumerOutcome as Outcome;
        for outcome in [Outcome::Idle, Outcome::Contended, Outcome::AwaitingSchedule] {
            assert!(super::resource_index_log_observation(&Ok(outcome)).is_none());
        }
        for (outcome, logged) in [
            (Outcome::Deferred, SchedulerOutcome::Deferred),
            (Outcome::Advanced, SchedulerOutcome::Advanced),
            (Outcome::Completed, SchedulerOutcome::Completed),
            (Outcome::Failed, SchedulerOutcome::Failed),
        ] {
            assert_eq!(super::resource_index_log_observation(&Ok(outcome)), Some((logged, None)));
        }
        assert_eq!(super::resource_index_log_observation(&Err("resource.index_storage_unavailable")),
            Some((SchedulerOutcome::Failed, Some("resource.index_storage_unavailable"))));
        for outcome in [Outcome::Deferred, Outcome::AwaitingSchedule] {
            let mut errors = 2;
            assert_eq!(resource_index_worker_wait(ResourceIndexWorkerPass::Outcome(outcome), &mut errors),
                Some(std::time::Duration::from_secs(5)));
            assert_eq!(errors, 0);
        }
    }

    #[test]
    fn resource_index_worker_stays_idle_during_identity_transition() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("test clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "yichen-resource-index-identity-transition-{}-{unique}",
            std::process::id()
        ));
        let formal =
            super::xingshi_formal::DesktopXingshiFormalState::new_with_offline_recovery_gate(
                root.clone(),
                true,
            )
            .expect("formal transition gate");

        assert!(resource_index_worker_blocked_by_identity_transition(
            &formal
        ));

        drop(formal);
        std::fs::remove_dir_all(root).expect("cleanup transition gate test root");
    }
}

fn schedule_authenticated_runtime_warmup(
    app: &AppHandle,
    response: &CommandResponseEnvelope<IdentityAuthResult>,
) {
    let CommandOutcome::Succeeded { data } = &response.outcome else {
        return;
    };
    let Some(person_id) = authenticated_runtime_warmup_person_id(data) else {
        return;
    };
    schedule_authenticated_runtime_warmup_for_person(app, person_id);
}

fn authenticated_runtime_warmup_person_id(result: &IdentityAuthResult) -> Option<String> {
    (result.status.phase == yichen_contracts::IdentityAuthPhase::Authenticated)
        .then(|| result.status.person_id.clone())
        .flatten()
}

fn record_authenticated_startup(
    app: &AppHandle,
    generation: u64,
    stage: StartupStage,
    status: StartupStatus,
) -> bool {
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    if coordinator.is_current(generation)
        && coordinator.startup_progress.update(generation, stage, status)
    {
        let _ = app.emit_to("main", desktop_startup_progress::CHANGED_EVENT, ());
        true
    } else {
        false
    }
}

fn observe_workbench_startup(
    app: &AppHandle,
    generation: u64,
    person_id: &str,
    workbench: &DesktopLlmWorkbenchState,
) {
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    if !coordinator.is_current(generation) {
        return;
    }
    let Some(manager_instance_ref) = coordinator.startup_progress.workbench_observation_manager(generation, person_id) else {
        return;
    };
    let identity = app.state::<DesktopIdentityState>();
    let Ok(Some(scope)) = identity.try_authenticated_interconnect_scope() else {
        return;
    };
    if scope.native.owner_person_id != person_id {
        return;
    }
    let Some(observation) = workbench.published_startup_observation(person_id, &manager_instance_ref) else {
        return;
    };
    let changed = identity.with_current_interconnect_scope(&scope, |_| {
        Ok(coordinator.is_current(generation)
            && coordinator.startup_progress.observe_workbench(
                generation, person_id, &manager_instance_ref, observation,
            ))
    });
    if changed == Ok(true) {
        let _ = app.emit_to("main", desktop_startup_progress::CHANGED_EVENT, ());
    }
}

fn schedule_authenticated_runtime_warmup_for_person(app: &AppHandle, person_id: String) {
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    let binding = coordinator.with_beichen_identity_operation(
        std::time::Instant::now() + beichen::BEICHEN_DESKTOP_SHUTDOWN_BUDGET,
        || {
            let Some(scope) = app
                .state::<DesktopIdentityState>()
                .authenticated_interconnect_scope()?
            else {
                return Ok(None);
            };
            if scope.native.owner_person_id != person_id {
                return Ok(None);
            }
            let bound = match app.state::<DesktopBeichenState>().bind_person(&person_id) {
                Ok(_) => true,
                Err(code) => {
                    eprintln!("YICHEN-BEICHEN-IDENTITY-BIND-FAILED:{code}");
                    false
                }
            };
            let generation = coordinator.advance_generation();
            coordinator.startup_progress.begin(generation, &person_id);
            Ok(Some((generation, bound, scope)))
        },
    );
    let (generation, beichen_bound, runtime_scope) = match binding {
        Ok(Some(binding)) => binding,
        Ok(None) => return,
        Err(code) => {
            eprintln!("YICHEN-BEICHEN-IDENTITY-BIND-FAILED:{code}");
            return;
        }
    };
    let _ = app.emit_to("main", desktop_startup_progress::CHANGED_EVENT, ());

    let runtime_app = app.clone();
    let runtime_person_id = person_id.clone();
    let listener_scope = app.state::<DesktopModeState>().listener_hosting_revision().ok()
        .map(|(revision, _, _)| ListenerRestoreScope {
            identity: runtime_scope.clone(), mode_revision: revision, startup_generation: Some(generation),
        });
    let _runtime_task = tauri::async_runtime::spawn_blocking(move || {
        if let Err(code) = warm_authenticated_postgres(
            runtime_app.clone(),
            generation,
            runtime_person_id.clone(),
            &runtime_scope,
            listener_scope.as_ref(),
        ) {
            eprintln!("YICHEN-POSTGRES-WARMUP-FAILED:{code}");
        } else if runtime_app.state::<DesktopModeState>().personal_beichen_available() == Ok(true) {
            let database_app = runtime_app.clone();
            let database_scope = runtime_scope.clone();
            let _resource_worker = tauri::async_runtime::spawn_blocking(move || {
                if database_app.state::<DesktopAuthenticatedRuntimeWarmupState>().is_current(generation)
                    && let Some(database) = database_app.try_state::<resource_index_commands::DesktopResourceIndexState>()
                    && let Err(code) = database.warm_owner(&database_app, &database_scope)
                {
                    eprintln!("YICHEN-RESOURCE-DATABASE-WORKER-WARMUP-FAILED:{code}");
                }
            });
        }
        for stage in [StartupStage::Postgres, StartupStage::PersonalListener, StartupStage::ServerListener, StartupStage::WorkspaceServices] {
            // Stages skipped by the original dependency or scope check did not run.
            record_authenticated_startup(&runtime_app, generation, stage, StartupStatus::Unavailable);
        }
        if beichen_bound {
            record_authenticated_startup(&runtime_app, generation, StartupStage::Beichen, StartupStatus::Loading);
            let mut workbench_scheduled = false;
            let status = warm_authenticated_beichen(
                runtime_app.clone(),
                generation,
                runtime_person_id.clone(),
                &mut |worker_generation| {
                    workbench_scheduled |= schedule_workbench_from_shared_owner(
                        &runtime_app, generation, &runtime_scope, worker_generation, false,
                    );
                },
            );
            if status == StartupStatus::Repair {
                let coordinator = runtime_app.state::<DesktopAuthenticatedRuntimeWarmupState>();
                if coordinator.is_current(generation)
                    && coordinator.startup_progress.record_beichen_repair(generation, &runtime_person_id)
                {
                    let _ = runtime_app.emit_to("main", desktop_startup_progress::CHANGED_EVENT, ());
                }
            } else {
                record_authenticated_startup(&runtime_app, generation, StartupStage::Beichen, status);
                if !workbench_scheduled {
                    let workbench = if status == StartupStatus::NotApplicable {
                        StartupStatus::NotApplicable
                    } else {
                        StartupStatus::Unavailable
                    };
                    record_authenticated_startup(&runtime_app, generation, StartupStage::Workbench, workbench);
                }
            }
        } else {
            record_authenticated_startup(&runtime_app, generation, StartupStage::Beichen, StartupStatus::Failed);
            record_authenticated_startup(&runtime_app, generation, StartupStage::Workbench, StartupStatus::Unavailable);
        }
    });
}

fn workbench_startup_scope_is_current(
    app: &AppHandle,
    generation: u64,
    scope: &auth::AuthenticatedInterconnectScope,
) -> bool {
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    coordinator.is_current(generation)
        && coordinator.startup_progress.snapshot(generation, &scope.native.owner_person_id)
            .is_some_and(|snapshot| snapshot.stages[&StartupStage::Postgres] == StartupStatus::Ready)
        && app.state::<DesktopPostgresState>().active_workspace_database_key()
            .is_ok_and(|key| key.as_deref() == Some(scope.profile.workspace_database_key()))
        && app.state::<DesktopModeState>().personal_beichen_available() == Ok(true)
        && app.state::<DesktopIdentityState>().check_interconnect_scope(scope).is_ok()
}

fn schedule_workbench_from_shared_owner(
    app: &AppHandle,
    generation: u64,
    scope: &auth::AuthenticatedInterconnectScope,
    worker_generation: u64,
    recovering: bool,
) -> bool {
    if !workbench_startup_scope_is_current(app, generation, scope) {
        return false;
    }
    let Some((_, furnace)) = app.state::<DesktopBeichenState>()
        .workbench_furnace_port(&scope.native.owner_person_id, &scope.epoch)
        .filter(|(owner, _)| owner.worker_generation == worker_generation)
    else {
        return false;
    };
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    let claimed = app.state::<DesktopIdentityState>().with_current_interconnect_scope(scope, |_| {
        Ok(coordinator.is_current(generation)
            && coordinator.startup_progress.claim_workbench_loading(
                generation, &scope.native.owner_person_id, recovering,
            ))
    });
    if claimed != Ok(true) {
        return false;
    }
    let _ = app.emit_to("main", desktop_startup_progress::CHANGED_EVENT, ());
    let app = app.clone();
    let scope = scope.clone();
    // Do not wait on Workbench while the Beichen activation fence is held.
    let _task = tauri::async_runtime::spawn_blocking(move || {
        if let Err(code) = warm_authenticated_llm_workbench(app.clone(), generation, scope, furnace) {
            record_authenticated_startup(&app, generation, StartupStage::Workbench, StartupStatus::Failed);
            eprintln!("YICHEN-LLM-WORKBENCH-WARMUP-FAILED:{code}");
        }
    });
    true
}

fn resume_authenticated_startup_after_beichen_recovery(
    app: &AppHandle,
    generation: u64,
    scope: &auth::AuthenticatedInterconnectScope,
    observed_worker_generation: Option<u64>,
) {
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    let person_id = &scope.native.owner_person_id;
    if !coordinator.is_current(generation)
        || !coordinator.startup_progress.needs_beichen_recovery(generation, person_id)
        || app.state::<DesktopModeState>().personal_beichen_available() != Ok(true)
    {
        return;
    }
    let Some(worker_generation) = app.state::<DesktopBeichenState>()
        .published_normal_worker_generation(person_id)
    else {
        return;
    };
    let recovery = app.state::<DesktopIdentityState>().with_current_interconnect_scope(scope, |_| {
        Ok(coordinator.record_beichen_startup_recovery(
            generation, person_id, worker_generation, observed_worker_generation,
        ))
    });
    let Ok(Some(changed)) = recovery else {
        return;
    };
    if changed {
        let _ = app.emit_to("main", desktop_startup_progress::CHANGED_EVENT, ());
    }
    if coordinator.startup_progress.needs_beichen_recovery(generation, person_id) {
        schedule_workbench_from_shared_owner(app, generation, scope, worker_generation, true);
    }
}

fn warm_authenticated_llm_workbench(
    app: AppHandle,
    generation: u64,
    scope: auth::AuthenticatedInterconnectScope,
    furnace: yichen_managed_sidecar::ManagedSidecarFurnacePort,
) -> Result<(), &'static str> {
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    let Ok(_operation) = coordinator.llm_workbench_operation.lock() else {
        return Err("llm.workbench.state_unavailable");
    };
    let person_id = &scope.native.owner_person_id;
    let shared_worker_is_current = || {
        workbench_startup_scope_is_current(&app, generation, &scope)
            && app.state::<DesktopBeichenState>().workbench_furnace_port(person_id, &scope.epoch)
                .is_some_and(|(_, current)| current.is_same_worker(&furnace))
    };
    if !shared_worker_is_current() {
        record_authenticated_startup(&app, generation, StartupStage::Workbench, StartupStatus::Unavailable);
        return Ok(());
    }
    let workbench = app.state::<DesktopLlmWorkbenchState>();
    let activation = workbench.activate_person_for_startup(person_id);
    if shared_worker_is_current() {
        if let Ok(activation) = &activation {
            // An initial error can leave this manager authorized to retry; neither
            // that nor staged core startup is proof of runtime readiness.
            let tracked = app.state::<DesktopIdentityState>().with_current_interconnect_scope(&scope, |_| {
                Ok(coordinator.is_current(generation)
                    && coordinator.startup_progress.record_workbench_activation(
                        generation, person_id, activation.manager_instance_ref.clone(),
                    ))
            });
            if tracked == Ok(true) {
                observe_workbench_startup(&app, generation, person_id, &workbench);
                if let Some(code) = activation.retry_error {
                    eprintln!("YICHEN-LLM-WORKBENCH-WARMUP-RETRYING:{code}");
                } else {
                    if let Err(code) = auto_refresh_authenticated_capability_registry(&app, generation, person_id, &workbench) {
                        eprintln!("YICHEN-CAPABILITY-REGISTRY-AUTO-REFRESH-FAILED:{code}");
                    }
                    let _ = app.state::<DesktopResourceManagerState>().wake_index_worker();
                }
            }
        }
    } else {
        record_authenticated_startup(&app, generation, StartupStage::Workbench, StartupStatus::Unavailable);
    }
    if !coordinator.is_current(generation)
        || app.state::<DesktopIdentityState>().check_interconnect_scope(&scope).is_err()
    {
        let _ = workbench.deactivate(yichen_runtime::StopReason::UserRequest);
    }
    activation.map(|_| ())
}

fn auto_refresh_authenticated_capability_registry(
    app: &AppHandle,
    generation: u64,
    person_id: &str,
    workbench: &DesktopLlmWorkbenchState,
) -> Result<(), &'static str> {
    if !authenticated_runtime_generation_is_current(app, generation, person_id) {
        return Ok(());
    }
    let Some(readiness) = workbench.readiness(person_id) else {
        return Ok(());
    };
    if readiness.person_id != person_id {
        return Ok(());
    }
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    // Maintenance must not wait behind Beichen startup or count lock contention as failure.
    let _projection = match coordinator.beichen_operation.try_lock() {
        Ok(projection) => projection,
        Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
        Err(std::sync::TryLockError::Poisoned(_)) => {
            return Err("capability.registry_state_unavailable");
        }
    };
    let workbench_available = readiness.available;
    {
        let mut refresh = coordinator
            .capability_readiness
            .lock()
            .map_err(|_| "capability.registry_state_unavailable")?;
        if !refresh.begin(generation, readiness.clone()) {
            return Ok(());
        }
    }
    let components = app.state::<DesktopComponentState>().catalog_snapshot();
    let browser_available = app
        .state::<browser_service::BrowserServiceHost>()
        .current_runtime(
            &app.state::<DesktopIdentityState>(),
            &app.state::<mode::DesktopModeState>(),
        )
        .is_ok();

    if !authenticated_runtime_generation_is_current(app, generation, person_id) {
        return Ok(());
    }
    let registry = app.state::<DesktopCapabilityRegistryState>();
    let snapshot = registry.refresh(
        person_id,
        components,
        workbench_available,
        browser_available,
        ipc::unix_time_ms()?,
    )?;
    if !authenticated_runtime_generation_is_current(app, generation, person_id) {
        return Ok(());
    }
    let published = capability_registry::apply_if_current(
        &registry,
        &app.state::<DesktopBeichenState>(),
        person_id,
        &snapshot,
    )?;
    let mut refresh = coordinator
        .capability_readiness
        .lock()
        .map_err(|_| "capability.registry_state_unavailable")?;
    if refresh.observed.as_ref() == Some(&(generation, readiness)) {
        refresh.published = published;
    }
    Ok(())
}

fn published_beichen_startup_status(beichen: &DesktopBeichenState, person_id: &str) -> StartupStatus {
    use beichen::DesktopBeichenLifecycle as Lifecycle;
    match beichen.published_startup_lifecycle(person_id) {
        Some(Lifecycle::NormalReady) => StartupStatus::Ready,
        Some(Lifecycle::RepairReady) => StartupStatus::Repair,
        Some(Lifecycle::Inactive | Lifecycle::Stopping) => StartupStatus::Unavailable,
        Some(Lifecycle::Failed) => StartupStatus::Failed,
        _ => StartupStatus::Unknown,
    }
}

fn warm_authenticated_beichen(
    app: AppHandle,
    generation: u64,
    person_id: String,
    on_shared_ready: &mut dyn FnMut(u64),
) -> StartupStatus {
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    let Ok(_operation) = coordinator.beichen_operation.lock() else {
        return StartupStatus::Unknown;
    };
    if !authenticated_runtime_generation_is_current(&app, generation, &person_id) {
        return StartupStatus::Unknown;
    }
    let beichen = app.state::<DesktopBeichenState>();
    let registry = app.state::<DesktopCapabilityRegistryState>();
    if capability_registry::apply_person_snapshot(&registry, &beichen, &person_id).is_err() {
        // A persisted exposure policy must never fail open. The user can recover
        // through the startup refresh or the retained manual refresh action.
        let _ = capability_registry::clear_person_projection(&beichen);
        let _ = beichen.set_personal_visible_provider_modules(
            &person_id,
            Some(std::collections::BTreeSet::new()),
        );
    }
    let mode = app.state::<DesktopModeState>();
    let personal_available = mode.personal_beichen_available();
    let beichen_ready = if personal_available == Ok(true) {
        let post_upgrade_reset = match coordinator.beichen_post_upgrade.claim(beichen.data_root()) {
            Ok(claimed) => claimed,
            Err(code) => {
                eprintln!("YICHEN-BEICHEN-POST-UPGRADE-ATTEMPT-UNAVAILABLE:{code}");
                None
            }
        };
        if !authenticated_runtime_generation_is_current(&app, generation, &person_id) {
            return StartupStatus::Unknown;
        }
        let complete_reset = || post_upgrade_reset.as_ref().map_or(Ok(()), |attempt| attempt.complete());
        let reset_callback = post_upgrade_reset.as_ref().map(|_| &complete_reset as &dyn Fn() -> Result<(), &'static str>);
        beichen.activate_person_with_shared_ready(&person_id, reset_callback, on_shared_ready).is_ok()
    } else {
        reconcile_beichen_for_runtime_mode(&beichen, Some(&person_id), false)
    };
    if beichen_ready
        && authenticated_runtime_generation_is_current(&app, generation, &person_id)
        && let Ok(governance) = app.state::<DesktopPostgresState>().governance()
    {
        let _ = governance_commands::recover_content_apply(&governance, &beichen);
    }
    recover_beichen_conversation_ingress(&app, &person_id);
    app.state::<xingshi_formal::DesktopXingshiFormalState>()
        .wake();
    // A superseded activation is fenced and cleaned up by DesktopBeichenState.
    // Never issue an unscoped stop here: a newer owner may already be active.
    match personal_available {
        Ok(false) => StartupStatus::NotApplicable,
        Ok(true) if beichen_ready => published_beichen_startup_status(&beichen, &person_id),
        _ => StartupStatus::Failed,
    }
}

fn authenticated_workspace_database_key_for_person(
    app: &AppHandle,
    expected_person_id: &str,
) -> Result<String, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    match identity.authenticated_workspace_database_context() {
        Ok(Some((person_id, database_key))) if person_id == expected_person_id => Ok(database_key),
        Ok(Some(_)) | Ok(None) => Err("resource.manager_session_interrupted"),
        Err(error) => Err(error),
    }
}

fn freeze_authenticated_resource_runtime(
    app: &AppHandle,
    expected_person_id: &str,
    store: &std::sync::Arc<PostgresResourceIdentityStore>,
) -> Result<(), &'static str> {
    let manager = app.state::<DesktopResourceManagerState>();
    let (person_id, workspace_id) = app
        .state::<DesktopIdentityState>()
        .authenticated_component_context()?
        .ok_or("resource.manager_session_interrupted")?;
    if person_id != expected_person_id {
        return Err("resource.manager_session_interrupted");
    }
    authenticated_workspace_database_key_for_person(app, expected_person_id)?;
    manager.bind_authenticated_resource_workspace(expected_person_id, &workspace_id)?;
    if manager.runtime_owner_is_frozen(expected_person_id)? {
        return Ok(());
    }
    let now_unix_ms = ipc::unix_time_ms()?;
    store
        .freeze_foreign_session_structure_index_work(
            expected_person_id,
            &manager.runtime_session_id(),
            now_unix_ms,
        )
        .map_err(|_| "resource.index_restart_freeze_failed")?;
    resource_manager::reconcile_invalid_credentials_before_resource_runtime(
        store,
        expected_person_id,
        now_unix_ms,
    )?;
    authenticated_workspace_database_key_for_person(app, expected_person_id)?;
    if app
        .state::<DesktopIdentityState>()
        .authenticated_component_context()?
        != Some((person_id, workspace_id.clone()))
    {
        return Err("resource.manager_session_interrupted");
    }
    if let Some(catalog) = store
        .load_catalog(expected_person_id)
        .map_err(|_| "resource.manager_catalog_load_failed")?
    {
        manager.enqueue_catalog_authority_refresh(
            app.clone(),
            std::sync::Arc::clone(store),
            expected_person_id.to_owned(),
            workspace_id,
            catalog,
        )?;
    }
    manager.mark_runtime_owner_frozen(expected_person_id.to_owned())?;
    Ok(())
}

pub(crate) fn ensure_authenticated_resource_store(
    app: &AppHandle,
    expected_person_id: &str,
) -> Result<std::sync::Arc<PostgresResourceIdentityStore>, &'static str> {
    authenticated_workspace_database_key_for_person(app, expected_person_id)?;

    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    let mut operation = coordinator
        .postgres_operation
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let database_key = authenticated_workspace_database_key_for_person(app, expected_person_id)?;
    let postgres = app.state::<DesktopPostgresState>();

    if operation.store_is_reusable(&database_key) {
        match postgres.resources() {
            Ok(store) => {
                if postgres.is_healthy() {
                    freeze_authenticated_resource_runtime(app, expected_person_id, &store)?;
                    return Ok(store);
                }
                // The database exited while the activation state still looked
                // reusable. Fall through to the activation path so PostgreSQL
                // is restarted and every stale client is recreated.
                operation.record_failure("postgres.runtime_unavailable");
            }
            Err(error) => operation.record_failure(error),
        }
    }

    if operation.requires_workspace_deactivation(&database_key) {
        if let Err(error) = postgres.deactivate_workspace() {
            operation.record_failure(error);
            return Err(error);
        }
    }
    operation.begin_activation(&database_key);

    if let Err(error) = postgres.activate_workspace(&database_key) {
        let _ = postgres.reset_workspace_services();
        operation.record_failure(error);
        return Err(error);
    }

    let current_database_key =
        match authenticated_workspace_database_key_for_person(app, expected_person_id) {
            Ok(current_database_key) => current_database_key,
            Err(error) => {
                operation.clear();
                operation.record_failure(error);
                let _ = postgres.deactivate_workspace();
                return Err(error);
            }
        };
    if current_database_key != database_key {
        operation.clear();
        operation.record_failure("resource.manager_session_interrupted");
        let _ = postgres.deactivate_workspace();
        return Err("resource.manager_session_interrupted");
    }

    let store = match postgres.resources() {
        Ok(store) => store,
        Err(error) => {
            operation.record_failure(error);
            let _ = postgres.reset_workspace_services();
            return Err(error);
        }
    };
    if let Err(error) = freeze_authenticated_resource_runtime(app, expected_person_id, &store) {
        operation.record_failure(error);
        let _ = postgres.reset_workspace_services();
        return Err(error);
    }
    operation.record_ready(database_key);
    drop(operation);
    let _ = app
        .state::<DesktopResourceManagerState>()
        .wake_index_worker();
    Ok(store)
}

/// Returns only an already-authenticated, fully warmed resource store.
/// Admission gates use this fail-fast path so a button click cannot start
/// workspace activation, migrations, or backup work.
pub(crate) fn authenticated_resource_store_if_ready(
    app: &AppHandle,
    expected_person_id: &str,
) -> Result<std::sync::Arc<PostgresResourceIdentityStore>, &'static str> {
    let database_key = authenticated_workspace_database_key_for_person(app, expected_person_id)?;
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    observe_authenticated_postgres_readiness(&coordinator.postgres_operation, &database_key, || {
        let postgres = app.state::<DesktopPostgresState>();
        if !postgres.is_healthy() {
            return Err("postgres.runtime_unavailable");
        }
        let store = postgres.resources()?;
        if authenticated_workspace_database_key_for_person(app, expected_person_id)? != database_key
        {
            return Err("resource.manager_session_interrupted");
        }
        Ok(store)
    })
}

fn observe_authenticated_postgres_readiness<T>(
    operation: &std::sync::Mutex<AuthenticatedPostgresOperationState>,
    database_key: &str,
    observe: impl FnOnce() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let operation = match operation.try_lock() {
        Ok(operation) => operation,
        Err(std::sync::TryLockError::WouldBlock) => {
            return Err("resource.database_index.admission_busy");
        }
        Err(std::sync::TryLockError::Poisoned(_)) => {
            return Err("resource.manager_storage_worker_unavailable");
        }
    };
    if !operation.store_is_reusable(database_key) {
        return Err(operation
            .last_error
            .unwrap_or("resource.database_index.admission_busy"));
    }
    observe()
}

/// Passive formal supervision only consumes an already-published owner/store.
/// Unlike a business admission, it must not wait for a process health probe.
pub(crate) fn authenticated_resource_store_observation_if_ready(
    app: &AppHandle,
    expected_person_id: &str,
) -> Result<std::sync::Arc<PostgresResourceIdentityStore>, &'static str> {
    let database_key = authenticated_workspace_database_key_for_person(app, expected_person_id)?;
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    observe_authenticated_postgres_readiness(&coordinator.postgres_operation, &database_key, || {
        let postgres = app.state::<DesktopPostgresState>();
        match postgres.runtime_readiness_observation() {
            Ok(true) => {}
            Ok(false) => return Err("resource.database_index.admission_busy"),
            Err("postgres.runtime_observation_busy") => {
                return Err("resource.database_index.admission_busy");
            }
            Err(error) => return Err(error),
        }
        let store = postgres
            .resources_observation()
            .map_err(|error| match error {
                "resource.task_observation.busy" | "resource.task_observation.not_ready" => {
                    "resource.database_index.admission_busy"
                }
                _ => error,
            })?;
        if authenticated_workspace_database_key_for_person(app, expected_person_id)? != database_key
        {
            return Err("resource.manager_session_interrupted");
        }
        Ok(store)
    })
}

fn warm_authenticated_postgres(
    app: AppHandle,
    generation: u64,
    person_id: String,
    scope: &auth::AuthenticatedInterconnectScope,
    listener_scope: Option<&ListenerRestoreScope>,
) -> Result<(), &'static str> {
    warm_authenticated_postgres_in_order(
        || {
            authenticated_runtime_generation_is_current(&app, generation, &person_id)
                && app
                    .state::<DesktopIdentityState>()
                    .check_interconnect_scope(scope)
                    .is_ok()
        },
        || {
            // Activation owns the real transfer ledger as well as resources.
            record_authenticated_startup(&app, generation, StartupStage::Postgres, StartupStatus::Loading);
            let result = ensure_authenticated_resource_store(&app, &person_id).map(|_| ());
            record_authenticated_startup(&app, generation, StartupStage::Postgres, StartupStatus::from_result(&result));
            result
        },
        || {
            let Some(listener_scope) = listener_scope else { return; };
            if listener_scope.hosting_policy(&app).is_err() { return; }
            record_authenticated_startup(&app, generation, StartupStage::PersonalListener, StartupStatus::Loading);
            let personal_status = restore_personal_listener(&app, listener_scope).unwrap_or(StartupStatus::Failed);
            if listener_scope.hosting_policy(&app).is_err() { return; }
            record_authenticated_startup(&app, generation, StartupStage::PersonalListener, personal_status);
            // Restore records its own failure in the existing recovery snapshot.
            record_authenticated_startup(&app, generation, StartupStage::ServerListener, StartupStatus::Loading);
            let status = restore_desired_server_listener_with_scope(&app, listener_scope)
                .unwrap_or(StartupStatus::Failed);
            if listener_scope.hosting_policy(&app).is_ok() {
                record_authenticated_startup(&app, generation, StartupStage::ServerListener, status);
            }
        },
        || {
            record_authenticated_startup(&app, generation, StartupStage::WorkspaceServices, StartupStatus::Loading);
            let component = component_local_runtime::bind_authenticated_workspace(&app, scope);
            if let Err(code) = component {
                eprintln!("YICHEN-COMPONENT-RUNTIME-BIND-FAILED:{code}");
            }
            let result = governance_credentials::ensure_native_installation_root(&app, &person_id);
            if result.is_ok() {
                app.state::<xingshi_formal::DesktopXingshiFormalState>().wake();
            }
            let status = if component.is_ok() {
                StartupStatus::from_result(&result)
            } else {
                StartupStatus::Failed
            };
            record_authenticated_startup(&app, generation, StartupStage::WorkspaceServices, status);
            result
        },
    )
}

fn warm_authenticated_postgres_in_order(
    is_current: impl Fn() -> bool,
    activate: impl FnOnce() -> Result<(), &'static str>,
    restore_server: impl FnOnce(),
    finish: impl FnOnce() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    if !is_current() {
        return Ok(());
    }
    activate()?;
    if !is_current() {
        return Ok(());
    }
    restore_server();
    if !is_current() {
        return Ok(());
    }
    finish()
}

enum ResourceIndexWorkerPass {
    Shutdown,
    Idle,
    Outcome(resource_index_executor::ResourceIndexConsumerOutcome),
    Error,
}

const RESOURCE_INDEX_WORKER_POOL_SIZE: usize = 2;
const RESOURCE_STAGE1_WATCHDOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

fn resource_index_worker_blocked_by_identity_transition(
    formal: &xingshi_formal::DesktopXingshiFormalState,
) -> bool {
    formal.offline_recovery_active()
}

fn consume_resource_index_worker_pass(
    app: &AppHandle,
    manager: &DesktopResourceManagerState,
    worker_id: &str,
) -> ResourceIndexWorkerPass {
    if resource_index_worker_blocked_by_identity_transition(
        &app.state::<xingshi_formal::DesktopXingshiFormalState>(),
    ) {
        return ResourceIndexWorkerPass::Idle;
    }
    let workbench = app.state::<DesktopLlmWorkbenchState>();
    if workbench.is_shutting_down() {
        return ResourceIndexWorkerPass::Shutdown;
    }
    let person_id = match app
        .state::<DesktopIdentityState>()
        .authenticated_person_id()
    {
        Ok(Some(person_id)) => person_id,
        Ok(None) => return ResourceIndexWorkerPass::Idle,
        Err(_) => return ResourceIndexWorkerPass::Error,
    };
    let store = match ensure_authenticated_resource_store(app, &person_id) {
        Ok(store) => store,
        Err(_) => return ResourceIndexWorkerPass::Error,
    };
    // Keep durable index execution on its dedicated PostgreSQL connection so
    // catalog, activity, and control commands remain responsive while a worker
    // owns a long transaction or waits on an external model.
    let store = std::sync::Arc::new(store.worker_lane());
    let (Ok(trace_id), Ok(span_id)) = (ipc::random_hex(16), ipc::random_hex(8)) else {
        return ResourceIndexWorkerPass::Error;
    };
    let Ok(trace) = TraceContext::root(trace_id, span_id) else {
        return ResourceIndexWorkerPass::Error;
    };
    let started = std::time::Instant::now();
    let result = resource_index_executor::consume_resource_index_once(
        &store, &workbench, &app.state::<DesktopIdentityState>(), manager, &person_id, worker_id, &trace,
    );
    if let Some((outcome, code)) = resource_index_log_observation(&result) {
        app.state::<DesktopDiagnosticsState>().support_log().record_scheduler(
            SchedulerOperation::ResourceIndex, outcome, started, Some(&trace.trace_id), code,
        );
    }
    match result {
        Ok(outcome) => ResourceIndexWorkerPass::Outcome(outcome),
        Err(error) => {
            resource_index_executor::resource_index_debug("worker_pass", error);
            ResourceIndexWorkerPass::Error
        }
    }
}

fn resource_index_log_observation(
    result: &Result<resource_index_executor::ResourceIndexConsumerOutcome, &'static str>,
) -> Option<(SchedulerOutcome, Option<&'static str>)> {
    use resource_index_executor::ResourceIndexConsumerOutcome as IndexOutcome;
    match result {
        Ok(IndexOutcome::Idle | IndexOutcome::Contended | IndexOutcome::AwaitingSchedule) => None,
        Ok(IndexOutcome::Deferred) => Some((SchedulerOutcome::Deferred, None)),
        Ok(IndexOutcome::Advanced) => Some((SchedulerOutcome::Advanced, None)),
        Ok(IndexOutcome::Completed) => Some((SchedulerOutcome::Completed, None)),
        Ok(IndexOutcome::Failed) => Some((SchedulerOutcome::Failed, None)),
        Err(code) => Some((SchedulerOutcome::Failed, Some(*code))),
    }
}

fn consume_resource_cancel_worker_pass(
    app: &AppHandle,
    worker_id: &str,
) -> ResourceIndexWorkerPass {
    if resource_index_worker_blocked_by_identity_transition(
        &app.state::<xingshi_formal::DesktopXingshiFormalState>(),
    ) {
        return ResourceIndexWorkerPass::Idle;
    }
    let workbench = app.state::<DesktopLlmWorkbenchState>();
    if workbench.is_shutting_down() {
        return ResourceIndexWorkerPass::Shutdown;
    }
    let person_id = match app
        .state::<DesktopIdentityState>()
        .authenticated_person_id()
    {
        Ok(Some(person_id)) => person_id,
        Ok(None) => return ResourceIndexWorkerPass::Idle,
        Err(_) => return ResourceIndexWorkerPass::Error,
    };
    let manager = app.state::<DesktopResourceManagerState>();
    let runtime_session_id = manager.runtime_session_id();
    let store = match ensure_authenticated_resource_store(app, &person_id) {
        Ok(store) => store,
        Err(_) => return ResourceIndexWorkerPass::Error,
    };
    let bridge = workbench.runtime_bridge();
    let stage1 = match manager.stage1_direct_runtime(&person_id, &runtime_session_id, &store, bridge.clone()) {
        Ok(runtime) => runtime,
        Err(_) => return ResourceIndexWorkerPass::Error,
    };
    let cleanup_store = std::sync::Arc::new(store.worker_lane());
    let stage2 = resource_manager::schedule_stage2_cancel_cleanup_pumps(
        &manager,
        cleanup_store.clone(),
        bridge.clone(),
        &person_id,
    );
    let outbox = resource_workbench_cancel_runtime::process_resource_workbench_cancel_outbox_once(
        &store.control_lane(),
        &bridge,
        &stage1,
        &app.state::<DesktopIdentityState>(),
        &person_id,
        worker_id,
    );
    let database = match app.state::<DesktopIdentityState>().authenticated_workspace_id() {
        Ok(Some(workspace_id)) => {
            resource_stage3_knowledge_runtime::consume_stage3_knowledge_cancellation_once(
                &manager,
                &cleanup_store,
                &person_id,
                &workspace_id,
                worker_id,
            )
        }
        Ok(None) => Ok(false),
        Err(_) => Err("resource.index_session_interrupted"),
    };
    match (outbox, database, stage2) {
        (Ok(0), Ok(false), Ok(())) => ResourceIndexWorkerPass::Idle,
        (Ok(_), Ok(_), Ok(())) => ResourceIndexWorkerPass::Outcome(
            resource_index_executor::ResourceIndexConsumerOutcome::Deferred,
        ),
        _ => ResourceIndexWorkerPass::Error,
    }
}

fn consume_retired_index_cancellation_pass(
    app: &AppHandle,
    manager: &DesktopResourceManagerState,
    worker_id: &str,
) -> ResourceIndexWorkerPass {
    if resource_index_worker_blocked_by_identity_transition(
        &app.state::<xingshi_formal::DesktopXingshiFormalState>(),
    ) {
        return ResourceIndexWorkerPass::Idle;
    }
    let workbench = app.state::<DesktopLlmWorkbenchState>();
    if workbench.is_shutting_down() {
        return ResourceIndexWorkerPass::Shutdown;
    }
    let person_id = match app
        .state::<DesktopIdentityState>()
        .authenticated_person_id()
    {
        Ok(Some(person_id)) => person_id,
        Ok(None) => return ResourceIndexWorkerPass::Idle,
        Err(_) => return ResourceIndexWorkerPass::Error,
    };
    let store = match ensure_authenticated_resource_store(app, &person_id) {
        Ok(store) => store,
        Err(_) => return ResourceIndexWorkerPass::Error,
    };
    let store = std::sync::Arc::new(store.worker_lane());
    match resource_index_executor::consume_retired_index_cancellation_once(
        &store,
        &workbench,
        manager,
        &person_id,
        worker_id,
    ) {
        Ok(outcome) => ResourceIndexWorkerPass::Outcome(outcome),
        Err(error) => {
            resource_index_executor::resource_index_debug("retired_index_cancellation", error);
            ResourceIndexWorkerPass::Error
        }
    }
}

fn resource_index_worker_wait(
    pass: ResourceIndexWorkerPass,
    consecutive_errors: &mut u32,
) -> Option<std::time::Duration> {
    let wait = match pass {
        ResourceIndexWorkerPass::Shutdown => return None,
        ResourceIndexWorkerPass::Idle
        | ResourceIndexWorkerPass::Outcome(
            resource_index_executor::ResourceIndexConsumerOutcome::Idle,
        ) => {
            *consecutive_errors = 0;
            std::time::Duration::from_secs(30)
        }
        ResourceIndexWorkerPass::Outcome(
            resource_index_executor::ResourceIndexConsumerOutcome::Deferred
            | resource_index_executor::ResourceIndexConsumerOutcome::AwaitingSchedule,
        ) => {
            *consecutive_errors = 0;
            std::time::Duration::from_secs(5)
        }
        ResourceIndexWorkerPass::Outcome(
            resource_index_executor::ResourceIndexConsumerOutcome::Contended,
        ) => {
            *consecutive_errors = 0;
            std::time::Duration::from_millis(250)
        }
        ResourceIndexWorkerPass::Outcome(
            resource_index_executor::ResourceIndexConsumerOutcome::Advanced
            | resource_index_executor::ResourceIndexConsumerOutcome::Completed
            | resource_index_executor::ResourceIndexConsumerOutcome::Failed,
        ) => {
            *consecutive_errors = 0;
            std::time::Duration::ZERO
        }
        ResourceIndexWorkerPass::Error => {
            *consecutive_errors = consecutive_errors.saturating_add(1);
            match *consecutive_errors {
                1 => std::time::Duration::from_secs(1),
                2 => std::time::Duration::from_secs(2),
                3 => std::time::Duration::from_secs(5),
                4 => std::time::Duration::from_secs(10),
                _ => std::time::Duration::from_secs(30),
            }
        }
    };
    Some(wait)
}

fn run_resource_index_worker(
    app: &AppHandle,
    manager: &DesktopResourceManagerState,
    worker_id: &str,
) {
    let mut consecutive_errors = 0_u32;
    while let Ok((observed_generation, shutdown)) = manager.index_worker_signal_snapshot() {
        if shutdown {
            break;
        }
        let pass = consume_resource_index_worker_pass(app, manager, worker_id);
        let Some(wait) = resource_index_worker_wait(pass, &mut consecutive_errors) else {
            break;
        };
        match manager.wait_for_index_worker_signal(observed_generation, wait) {
            Ok(false) => {}
            Ok(true) | Err(_) => break,
        }
    }
}

fn resource_cancel_worker_wait(
    pass: ResourceIndexWorkerPass,
    consecutive_errors: &mut u32,
) -> Option<std::time::Duration> {
    match pass {
        ResourceIndexWorkerPass::Shutdown => None,
        ResourceIndexWorkerPass::Idle
        | ResourceIndexWorkerPass::Outcome(
            resource_index_executor::ResourceIndexConsumerOutcome::Idle,
        ) => {
            *consecutive_errors = 0;
            Some(std::time::Duration::from_secs(1))
        }
        ResourceIndexWorkerPass::Outcome(_) => {
            *consecutive_errors = 0;
            Some(std::time::Duration::from_millis(100))
        }
        ResourceIndexWorkerPass::Error => {
            *consecutive_errors = consecutive_errors.saturating_add(1);
            Some(std::time::Duration::from_secs(match *consecutive_errors {
                1 => 1,
                2 => 2,
                3 => 5,
                _ => 10,
            }))
        }
    }
}

fn run_resource_cancel_worker(
    app: &AppHandle,
    manager: &DesktopResourceManagerState,
    worker_id: &str,
) {
    let mut consecutive_errors = 0_u32;
    while let Ok((observed_generation, shutdown)) = manager.index_worker_signal_snapshot() {
        if shutdown {
            break;
        }
        let pass = consume_resource_cancel_worker_pass(app, worker_id);
        let Some(wait) = resource_cancel_worker_wait(pass, &mut consecutive_errors) else {
            break;
        };
        match manager.wait_for_index_worker_signal(observed_generation, wait) {
            Ok(false) => {}
            Ok(true) | Err(_) => break,
        }
    }
}

fn run_retired_index_cancel_worker(
    app: &AppHandle,
    manager: &DesktopResourceManagerState,
    worker_id: &str,
) {
    let mut next_scan_at = std::time::Instant::now();
    while let Ok((observed_generation, shutdown)) = manager.index_worker_signal_snapshot() {
        if shutdown {
            break;
        }
        let now = std::time::Instant::now();
        if now >= next_scan_at {
            if matches!(
                consume_retired_index_cancellation_pass(app, manager, worker_id),
                ResourceIndexWorkerPass::Shutdown
            ) {
                break;
            }
            next_scan_at = std::time::Instant::now() + RESOURCE_STAGE1_WATCHDOG_INTERVAL;
        }
        let wait = next_scan_at.saturating_duration_since(std::time::Instant::now());
        match manager.wait_for_index_worker_signal(observed_generation, wait) {
            Ok(false) => {}
            Ok(true) | Err(_) => break,
        }
    }
}

fn spawn_resource_index_worker_pool(
    app: AppHandle,
    manager: DesktopResourceManagerState,
) -> Result<std::thread::JoinHandle<()>, &'static str> {
    let worker_ids = (0..RESOURCE_INDEX_WORKER_POOL_SIZE)
        .map(|slot| {
            ipc::random_hex(16)
                .map(|random| format!("resource-index-worker-{slot}-{random}"))
                .map_err(|_| "resource.index_worker_identity_unavailable")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let retired_cancel_worker_id = ipc::random_hex(16)
        .map(|random| format!("resource-retired-index-cancel-{random}"))
        .map_err(|_| "resource.index_worker_identity_unavailable")?;
    let cancel_worker_id = ipc::random_hex(16)
        .map(|random| format!("resource-cancel-worker-{random}"))
        .map_err(|_| "resource.index_worker_identity_unavailable")?;
    let (startup_sender, startup_receiver) = std::sync::mpsc::sync_channel(1);
    let coordinator_manager = manager.clone();
    let coordinator = std::thread::Builder::new()
        .name("yichen-resource-index-coordinator".to_owned())
        .spawn(move || {
            std::thread::scope(|scope| {
                let mut workers = Vec::with_capacity(RESOURCE_INDEX_WORKER_POOL_SIZE);
                for (slot, worker_id) in worker_ids.into_iter().enumerate() {
                    let worker_app = app.clone();
                    let worker_manager = coordinator_manager.clone();
                    match std::thread::Builder::new()
                        .name(format!("yichen-resource-index-worker-{slot}"))
                        .spawn_scoped(scope, move || {
                            run_resource_index_worker(&worker_app, &worker_manager, &worker_id);
                        }) {
                        Ok(worker) => workers.push(worker),
                        Err(_) => {
                            coordinator_manager.request_index_worker_shutdown();
                            break;
                        }
                    }
                }
                let retired_cancel_app = app.clone();
                let retired_cancel_manager = coordinator_manager.clone();
                let retired_cancel_worker = std::thread::Builder::new()
                    .name("yichen-resource-retired-index-cancel".to_owned())
                    .spawn_scoped(scope, move || {
                        run_retired_index_cancel_worker(
                            &retired_cancel_app,
                            &retired_cancel_manager,
                            &retired_cancel_worker_id,
                        );
                    });
                let cancel_app = app.clone();
                let cancel_manager = coordinator_manager.clone();
                let cancel_worker = std::thread::Builder::new()
                    .name("yichen-resource-cancel-worker".to_owned())
                    .spawn_scoped(scope, move || {
                        run_resource_cancel_worker(&cancel_app, &cancel_manager, &cancel_worker_id);
                    });
                let started = workers.len();
                let startup = if started == RESOURCE_INDEX_WORKER_POOL_SIZE
                    && retired_cancel_worker.is_ok()
                    && cancel_worker.is_ok()
                {
                    Ok(started)
                } else {
                    Err("resource.index_worker_pool_unavailable")
                };
                let _ = startup_sender.send(startup);
                for worker in workers {
                    let _ = worker.join();
                }
                if let Ok(worker) = retired_cancel_worker {
                    let _ = worker.join();
                }
                if let Ok(cancel_worker) = cancel_worker {
                    let _ = cancel_worker.join();
                }
            });
        })
        .map_err(|_| "resource.index_worker_pool_unavailable")?;
    match startup_receiver.recv_timeout(std::time::Duration::from_secs(2)) {
        Ok(Ok(RESOURCE_INDEX_WORKER_POOL_SIZE)) => Ok(coordinator),
        Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {
            manager.request_index_worker_shutdown();
            let _ = coordinator.join();
            Err("resource.index_worker_pool_unavailable")
        }
    }
}

struct ListenerRestoreScope {
    identity: auth::AuthenticatedInterconnectScope,
    mode_revision: u64,
    startup_generation: Option<u64>,
}

impl ListenerRestoreScope {
    fn hosting_policy(&self, app: &AppHandle) -> Result<(bool, bool), &'static str> {
        let (revision, personal, server) = app.state::<DesktopModeState>().listener_hosting_revision()?;
        if revision != self.mode_revision
            || self.startup_generation.is_some_and(|generation| {
                !app.state::<DesktopAuthenticatedRuntimeWarmupState>().is_current(generation)
            })
            || app.state::<DesktopIdentityState>().check_interconnect_scope(&self.identity).is_err()
        {
            return Err(interconnect_runtime::LISTENER_START_SUPERSEDED);
        }
        Ok((personal, server))
    }
}

fn restore_personal_listener(app: &AppHandle, scope: &ListenerRestoreScope) -> Result<StartupStatus, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    if !scope.hosting_policy(app)?.0
        || !interconnect_preferences::PersonalHostingPreferenceStore::load(&scope.identity.profile)?
    {
        return Ok(StartupStatus::NotApplicable);
    }
    app
        .state::<DesktopInterconnectState>()
        .start_personal_listener_for_restore(
            &identity,
            &app.state::<DesktopComponentState>(),
            &app.state::<DesktopInterconnectNetworkState>(),
            &scope.identity,
            &|| scope.hosting_policy(app).map(|_| ()),
        )?;
    Ok(StartupStatus::Ready)
}

const SERVER_LISTENER_RECOVERY_CHANGED_CHANNEL: &str = "yichen://server-listener-recovery-changed";

fn restore_desired_server_listener_with_scope(
    app: &AppHandle,
    scope: &ListenerRestoreScope,
) -> Result<StartupStatus, &'static str> {
    let result = restore_desired_server_listener_inner(app, scope);
    if scope.hosting_policy(app).is_ok() {
        let _ = app.emit_to("main", SERVER_LISTENER_RECOVERY_CHANGED_CHANNEL, ());
    }
    result
}

fn restore_desired_server_listener_inner(
    app: &AppHandle,
    scope: &ListenerRestoreScope,
) -> Result<StartupStatus, &'static str> {
    if !scope.hosting_policy(app)?.1 {
        return Ok(StartupStatus::NotApplicable);
    }
    let postgres = app.state::<DesktopPostgresState>();
    let root = postgres.primary_server_root();
    let runtime = app.state::<DesktopInterconnectState>();
    let check = || scope.hosting_policy(app).map(|_| ());
    let now = ipc::unix_time_ms()?;
    let material = match server_runtime_material::DesktopServerRuntimeMaterial::load(&root, now) {
        Ok(material) => material,
        // The original result also covers unreadable material, not only an unconfigured listener.
        Err("server.runtime_material_unavailable") => return Ok(StartupStatus::Unknown),
        Err(error) => return Err(error),
    };
    let listener_desired = match interconnect_preferences::ServerListenerPreferenceStore::load(
        &root,
        &material.license.claims.workspace_id,
    ) {
        Ok(listener_desired) => listener_desired,
        Err(error) => {
            let generation = runtime.begin_server_listener_restore_checked(&check)?;
            runtime.finish_server_listener_restore(generation, Some(error))?;
            return Err(error);
        }
    };
    if !listener_desired {
        return Ok(StartupStatus::NotApplicable);
    }
    let restore_generation = runtime.begin_server_listener_restore_checked(&check)?;
    let result = (|| {
        let identity = app.state::<DesktopIdentityState>();
        check()?;
        let components = app.state::<DesktopComponentState>().catalog_snapshot()?;
        let catalog = workspace_page::server_content_catalog(components.components);
        runtime.start_server_listener_for_restore_checked(
            &identity,
            &postgres,
            catalog,
            &app.state::<DesktopInterconnectNetworkState>(),
            restore_generation,
            &scope.identity,
            &check,
        )
    })();
    runtime.finish_server_listener_restore(
        restore_generation,
        result.err().filter(|error| *error != interconnect_runtime::LISTENER_START_SUPERSEDED && check().is_ok()),
    )?;
    result.map(|_| StartupStatus::Ready)
}

fn rebind_postgres_host_listeners(app: &AppHandle) -> Result<(), &'static str> {
    let Some(identity) = app.state::<DesktopIdentityState>().authenticated_interconnect_scope()? else {
        return Ok(());
    };
    let (mode_revision, _, _) = app.state::<DesktopModeState>().listener_hosting_revision()?;
    let scope = ListenerRestoreScope { identity, mode_revision, startup_generation: None };
    ensure_authenticated_resource_store(app, &scope.identity.native.owner_person_id)?;
    let personal = restore_personal_listener(app, &scope);
    let server = restore_desired_server_listener_with_scope(app, &scope);
    personal.and(server).map(|_| ())
}

fn authenticated_runtime_generation_is_current(
    app: &AppHandle,
    generation: u64,
    person_id: &str,
) -> bool {
    app.state::<DesktopAuthenticatedRuntimeWarmupState>()
        .is_current(generation)
        && app
            .state::<DesktopIdentityState>()
            .authenticated_person_id()
            .ok()
            .flatten()
            .as_deref()
            == Some(person_id)
}

fn reconcile_beichen_for_runtime_mode(
    beichen: &DesktopBeichenState,
    person_id: Option<&str>,
    personal_beichen_available: bool,
) -> bool {
    if personal_beichen_available {
        if let Some(person_id) = person_id {
            return beichen.activate_person(person_id).is_ok();
        }
    } else {
        let _ = beichen.deactivate(yichen_runtime::StopReason::ModeChange);
    }
    false
}

fn ensure_personal_beichen_available(mode: &DesktopModeState) -> Result<(), &'static str> {
    if mode.personal_beichen_available()? {
        Ok(())
    } else {
        Err("beichen.personal_mode_required")
    }
}

fn clear_identity_scoped_runtime_state(
    app: &AppHandle,
    person_id: Option<&str>,
    trace_id: &str,
) -> Result<(), &'static str> {
    if !app
        .state::<xingshi_formal::DesktopXingshiFormalState>()
        .offline_recovery_active()
    {
        return Err("xingshi.runtime_transition_gate_required");
    }
    let conversation_attachments = app.state::<ConversationAttachmentStore>();
    let media_sources = app.state::<DesktopMediaSourceState>();
    let file_picker = app.state::<DesktopFilePickerState>();
    let resource = app.state::<DesktopResourceState>();
    let resource_manager = app.state::<DesktopResourceManagerState>();
    let resource_use = app.state::<resource_use::DesktopResourceUseState>();
    let knowledge_review = app.state::<DesktopKnowledgeReviewState>();
    let browser = app.state::<DesktopBrowserState>();
    let browser_service = app.state::<browser_service::BrowserServiceHost>();
    let workspaces = app.state::<DesktopWorkspaceState>();
    let interconnect = app.state::<DesktopInterconnectState>();
    let workbench_assets = app.state::<DesktopWorkbenchAssetState>();
    let beichen = app.state::<DesktopBeichenState>();
    let vision_control = app.state::<agent_bridge::DesktopVisionControlState>();
    let mut first_error = capability_registry::clear_person_projection(&beichen).err();
    if let Some(index) = app.try_state::<resource_index_commands::DesktopResourceIndexState>() {
        index.reset_owner();
    }
    if let Err(code) = app
        .state::<xingshi_repair::DesktopRepairState>()
        .clear_pending()
    {
        first_error.get_or_insert(code);
    }
    if let Err(code) = app
        .state::<xingshi_backup_reader::DesktopBackupReaderState>()
        .clear()
    {
        first_error.get_or_insert(code);
    }
    if let Err(code) = app.state::<voice_wake::VoiceWakeState>().stop_all() {
        first_error.get_or_insert(code);
    }
    if let Err(code) = interconnect.clear_remote_sessions() {
        first_error.get_or_insert(code);
    }
    if let Err(code) = app
        .state::<ai_avatar_control::AiAvatarControlState>()
        .clear()
    {
        first_error.get_or_insert(code);
    }
    if let Err(code) = vision_control.clear() {
        first_error.get_or_insert(code);
    }
    let coordinator = app.state::<DesktopAuthenticatedRuntimeWarmupState>();
    let profile_deadline = std::time::Instant::now() + beichen::BEICHEN_DESKTOP_SHUTDOWN_BUDGET;
    if let Err(code) = coordinator.with_beichen_identity_operation(profile_deadline, || {
        let mut cleanup_error = beichen.unbind_person_until(profile_deadline).err();
        if let Err(code) =
            beichen.deactivate_until(yichen_runtime::StopReason::UserRequest, profile_deadline)
        {
            cleanup_error.get_or_insert(code);
        }
        match beichen.profile_exclusive_for_identity_cleanup(profile_deadline) {
            Ok(_profile_cleanup) => {
                if let Err(error) = conversation_attachments.clear() {
                    cleanup_error.get_or_insert(map_conversation_transfer_error(error));
                }
            }
            Err(code) => {
                cleanup_error.get_or_insert(code);
            }
        }
        cleanup_error.map_or(Ok(()), Err)
    }) {
        first_error.get_or_insert(code);
    }
    match coordinator.llm_workbench_operation.lock() {
        Ok(_operation) => {
            if let Err(code) = app
                .state::<DesktopLlmWorkbenchState>()
                .deactivate(yichen_runtime::StopReason::UserRequest)
            {
                first_error.get_or_insert(code);
            }
        }
        Err(_) => {
            first_error.get_or_insert("llm.workbench.state_unavailable");
        }
    }
    conversation_project_pages::invalidate_identity(app);
    if let Some(person_id) = person_id {
        if let Err(code) = component_local_runtime::retire_person(app, person_id) {
            first_error.get_or_insert(code);
        }
    }
    let component_result = person_id.map_or(Ok(()), |person_id| {
        resource_use.clear_person_and_components(app, person_id)
    });
    for result in [
        app.state::<notebook_source::DesktopNotebookSourceState>()
            .clear(),
        media_sources.clear(),
        file_picker.clear(),
        resource.clear(),
        resource_manager.clear(),
    ] {
        if let Err(code) = result {
            first_error.get_or_insert(code);
        }
    }
    if let Err(code) = browser_service.invalidate(app) {
        first_error.get_or_insert(code);
    }
    for result in [
        browser
            .release_all_surfaces(app)
            .and_then(|()| browser.clear()),
        workspaces.clear(),
        interconnect.stop_personal_listener(),
        interconnect.deactivate_personal_trust(),
    ] {
        if let Err(code) = result {
            first_error.get_or_insert(code);
        }
    }
    if let Some(person_id) = person_id {
        if let Err(code) = beichen.set_personal_visible_provider_modules(person_id, None) {
            record_identity_cleanup_failure(app, trace_id, code);
        }
        if let Err(code) = workbench_assets.clear_actor(person_id) {
            first_error.get_or_insert(code);
        }
    }
    // These local read-only projections fail closed on a poisoned lock and
    // retain no active runtime, authority, or resource lease.
    for result in [
        app.state::<DesktopServerHealthState>().clear(),
        knowledge_review.clear(),
    ] {
        if let Err(code) = result {
            record_identity_cleanup_failure(app, trace_id, code);
        }
    }
    let postgres_result = coordinator
        .postgres_operation
        .lock()
        .map(|mut operation| {
            operation.clear();
            app.state::<DesktopPostgresState>().deactivate_workspace()
        })
        .unwrap_or_else(|poisoned| {
            let mut operation = poisoned.into_inner();
            operation.clear();
            app.state::<DesktopPostgresState>().deactivate_workspace()
        });
    if let Err(code) = component_result {
        first_error.get_or_insert(code);
    }
    if let Err(code) = postgres_result {
        first_error.get_or_insert(code);
    }
    first_error.map_or(Ok(()), Err)
}

fn record_identity_cleanup_failure(app: &AppHandle, trace_id: &str, cause_code: &str) {
    let diagnostics = app.state::<DesktopDiagnosticsState>();
    let _ = diagnostics.record_with_context(
        YichenDiagnosticCode::ComponentIdentityCleanupFailed,
        None,
        None,
        Some(trace_id),
        Some(cause_code),
    );
}

fn apply_requested_dev_auto_login(identity: &DesktopIdentityState) -> Result<(), &'static str> {
    if std::env::var("YICHEN_DEV_AUTO_LOGIN").ok().as_deref() != Some("1") {
        return Ok(());
    }
    let account_name = std::env::var("YICHEN_DEV_AUTO_LOGIN_ACCOUNT")
        .map_err(|_| "identity.dev_auto_login_account_missing")?;
    let passphrase_file = std::env::var_os("YICHEN_DEV_AUTO_LOGIN_PASSPHRASE_FILE")
        .map(std::path::PathBuf::from)
        .ok_or("identity.dev_auto_login_passphrase_file_missing")?;
    let passphrase = read_and_remove_dev_passphrase_file(&passphrase_file)?;
    let trace = TraceContext::root(
        ipc::random_hex(16).map_err(|_| "identity.dev_auto_login_trace_unavailable")?,
        ipc::random_hex(8).map_err(|_| "identity.dev_auto_login_trace_unavailable")?,
    )
    .map_err(|_| "identity.dev_auto_login_trace_unavailable")?;
    let request = CommandEnvelope::new(
        trace,
        "desktop-dev-auto-login",
        auth::IDENTITY_LOGIN_COMMAND,
        IdentityLoginRequest {
            account_name,
            passphrase,
        },
    )
    .map_err(|_| "identity.dev_auto_login_request_invalid")?;
    let response = publish_fresh_startup_identity(identity, identity.prepare_login(request)?)?;
    match response.outcome {
        CommandOutcome::Succeeded { .. } if identity.is_authenticated()? => Ok(()),
        CommandOutcome::Succeeded { .. } => {
            Err("identity.dev_auto_login_backup_confirmation_required")
        }
        CommandOutcome::Failed { .. } => Err("identity.dev_auto_login_failed"),
    }
}

// Used only before main constructs or registers any identity-scoped runtime host.
fn publish_fresh_startup_identity(
    identity: &DesktopIdentityState,
    preparation: auth::IdentityAuthPreparation,
) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
    match preparation {
        auth::IdentityAuthPreparation::Rejected(response) => Ok(response),
        auth::IdentityAuthPreparation::Prepared(candidate) => {
            identity.begin_publication(candidate)?.finish(Ok(()))
        }
    }
}

#[cfg(test)]
mod dev_auto_login_tests {
    use super::{authenticated_runtime_warmup_person_id, read_and_remove_dev_passphrase_file};
    use yichen_contracts::{
        IdentityAuthPhase, IdentityAuthResult, IdentityAuthStatus, IdentitySetupState,
    };

    fn warmup_result(phase: IdentityAuthPhase, person_id: Option<&str>) -> IdentityAuthResult {
        let mut status = IdentityAuthStatus::locked(IdentitySetupState::Ready, 1, None);
        status.phase = phase;
        status.person_id = person_id.map(str::to_owned);
        IdentityAuthResult {
            status,
            device_created: false,
            package_location: None,
        }
    }

    #[test]
    fn runtime_warmup_requires_an_authenticated_person() {
        assert_eq!(
            authenticated_runtime_warmup_person_id(&warmup_result(
                IdentityAuthPhase::Authenticated,
                Some("person-a"),
            )),
            Some("person-a".to_owned())
        );
        assert_eq!(
            authenticated_runtime_warmup_person_id(&warmup_result(
                IdentityAuthPhase::Authenticated,
                None,
            )),
            None
        );
        assert_eq!(
            authenticated_runtime_warmup_person_id(&warmup_result(
                IdentityAuthPhase::Locked,
                Some("person-a"),
            )),
            None
        );
    }

    #[test]
    fn passphrase_file_is_consumed_before_login_work_begins() {
        let path = std::env::temp_dir().join(format!(
            "yichen-dev-auto-login-{}",
            crate::ipc::random_hex(8).expect("random fixture suffix")
        ));
        std::fs::write(&path, b"test-passphrase").expect("write passphrase fixture");

        assert_eq!(
            read_and_remove_dev_passphrase_file(&path).expect("consume passphrase"),
            "test-passphrase"
        );
        assert!(!path.exists());
    }

    #[test]
    fn invalid_utf8_passphrase_is_still_removed() {
        let path = std::env::temp_dir().join(format!(
            "yichen-dev-auto-login-invalid-{}",
            crate::ipc::random_hex(8).expect("random fixture suffix")
        ));
        std::fs::write(&path, [0xff, 0xfe]).expect("write invalid passphrase fixture");

        assert_eq!(
            read_and_remove_dev_passphrase_file(&path),
            Err("identity.dev_auto_login_passphrase_file_read_failed")
        );
        assert!(!path.exists());
    }
}

fn spawn_workbench_terminal_supervisor(
    mut maintain_once: impl FnMut() -> bool + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("beichen-workbench-terminal-inbox".to_owned())
        .spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let keep_running =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut maintain_once))
                        .unwrap_or(true);
                if !keep_running {
                    break;
                }
            }
        })
}

#[cfg(test)]
mod workbench_terminal_supervisor_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::spawn_workbench_terminal_supervisor;

    #[test]
    fn terminal_supervisor_continues_after_one_maintenance_panic() {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&calls);
        let supervisor = spawn_workbench_terminal_supervisor(move || {
            let call = observed.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                panic!("injected callback maintenance panic");
            }
            false
        })
        .expect("spawn callback supervisor");

        supervisor.join().expect("supervisor exits cleanly");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}

fn exit_startup_failure(
    failure: startup_diagnostics::StartupFailureCode,
    cause_code: Option<&str>,
) -> ! {
    startup_diagnostics::record_failure(failure, cause_code);
    std::process::exit(78);
}

macro_rules! desktop_ipc_name {
    ($wire:literal => $($path:ident)::+) => { $wire };
    (=> $module:ident :: $($rest:ident)::+) => { desktop_ipc_name!(=> $($rest)::+) };
    (=> $name:ident) => { stringify!($name) };
}

// WebView2 can deliver IPC while it pumps the Windows UI thread during child
// creation. Keep each Tauri wrapper out of the shared dispatch stack frame.
macro_rules! desktop_invoke_handler {
    ($($($command:ident)::+ $(=> $wire:literal)?),+ $(,)?) => {
        |invoke: tauri::ipc::Invoke<tauri::Wry>| {
            #[deny(unreachable_patterns)]
            let dispatch: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = match invoke.message.command() {
                $(desktop_ipc_name!($($wire)? => $($command)::+) => {
                    #[inline(never)]
                    fn dispatch_one(invoke: tauri::ipc::Invoke<tauri::Wry>) -> bool {
                        let handle: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool =
                            tauri::generate_handler![$($command)::+];
                        handle(invoke)
                    }
                    dispatch_one
                },)+
                _ => return false,
            };
            dispatch(invoke)
        }
    };
}

fn main() {
    #[cfg(windows)]
    if let Err(error) = yichen_maintenance::release_platform::admit_current_release() {
        let message = format!("{}\n\n{}", error.message(), error.code());
        eprintln!("{message}");
        if !lifecycle::is_background_launch() {
            yichen_webview_native::show_native_startup_error("易辰 YiChen", &message);
        }
        std::process::exit(78);
    }
    let startup_started = std::time::Instant::now();
    let executable = std::env::current_exe().unwrap_or_else(|_| {
        eprintln!("YICHEN-DESKTOP-EXECUTABLE-UNAVAILABLE");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::ExecutableUnavailable,
            None,
        );
    });
    let startup = version_maintenance::startup_context(&executable).unwrap_or_else(|code| {
        eprintln!("YICHEN-MAINTENANCE-STARTUP-BLOCKED:{code}");
        std::process::exit(78);
    });
    if startup.forward_to_active {
        if let Err(code) = version_maintenance::forward_to_active(&startup) {
            eprintln!("YICHEN-MAINTENANCE-ACTIVATION-FAILED:{code}");
            std::process::exit(78);
        }
        return;
    }
    if yichen_ai_avatar_vrm_runtime::is_embedded_renderer_invocation() {
        yichen_ai_avatar_vrm_runtime::run_embedded_renderer_and_exit();
    }
    let webview2_runtime = webview2::select_runtime(&startup.resource_root).unwrap_or_else(|message| {
        eprintln!("{message}");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::Webview2Unavailable,
            None,
        );
    });
    let state = DesktopRuntimeState::new(DesktopBootstrapHealth::ready(webview2_runtime.version.clone()));
    let background_launch = lifecycle::is_background_launch();
    let installation_instance =
        desktop_instance::DesktopInstallationInstanceGuard::acquire_for_installation(
            &startup.installation_root,
            !background_launch,
        )
        .unwrap_or_else(|code| {
            eprintln!("YICHEN-DESKTOP-INSTALLATION-INSTANCE-UNAVAILABLE:{code}");
            exit_startup_failure(
                startup_diagnostics::StartupFailureCode::InstallationInstanceUnavailable,
                Some(code),
            );
        });
    let installation_instance = match installation_instance {
        desktop_instance::InstallationInstanceAcquire::Primary(guard) => std::sync::Arc::new(guard),
        desktop_instance::InstallationInstanceAcquire::ExistingInstance => return,
    };
    let data_root = DataRootLayout::resolve(
        &executable,
        startup
            .use_explicit_data_root
            .then_some(startup.data_root.as_path()),
    )
    .unwrap_or_else(|_| {
        eprintln!("YICHEN-DESKTOP-DATA-ROOT-UNAVAILABLE");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::DataRootResolveUnavailable,
            None,
        );
    });
    let data_root_writer_lease =
        desktop_instance::DesktopDataRootWriterLease::acquire(data_root.data_root())
            .unwrap_or_else(|code| {
                eprintln!("YICHEN-DESKTOP-DATA-ROOT-IN-USE:{code}");
                exit_startup_failure(
                    startup_diagnostics::StartupFailureCode::DataRootWriterLeaseUnavailable,
                    Some(code),
                );
            });
    yichen_maintenance::activation::recheck_startup(&executable, &startup).unwrap_or_else(|code| {
        eprintln!("YICHEN-MAINTENANCE-STARTUP-BLOCKED:{code}");
        std::process::exit(78);
    });
    let dependency_snapshot = dependencies::begin_capture_startup(&startup);
    data_root.materialize().unwrap_or_else(|_| {
        eprintln!("YICHEN-DESKTOP-DATA-ROOT-UNAVAILABLE");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::DataRootMaterializationUnavailable,
            None,
        );
    });
    let diagnostics_state = DesktopDiagnosticsState::new(&data_root.directory(DataDirectory::Logs));
    diagnostics::support_log::register_process_log(diagnostics_state.support_log().clone());
    diagnostics::support_log::register_process_workbench_log(
        diagnostics_state.workbench_support_log().clone(),
    );
    let release_slot = startup.resource_root.parent().and_then(std::path::Path::file_name)
        .filter(|name| *name == std::ffi::OsStr::new(yichen_maintenance::activation::SHORT_RELEASES_DIRECTORY)
            || *name == std::ffi::OsStr::new(yichen_maintenance::activation::RELEASES_DIRECTORY))
        .and_then(|_| startup.resource_root.file_name())
        .and_then(std::ffi::OsStr::to_str);
    diagnostics_state.support_log().record_lifecycle(
        LifecycleOperation::DataRootReady, release_slot, Some(startup_started.elapsed()), None,
    );
    mark_frontend_smoke_stage(FrontendSmokeStage::DataRootReady);
    let mode_state = DesktopModeState::new(&data_root).unwrap_or_else(|_| {
        eprintln!("YICHEN-DESKTOP-MODE-CONFIGURATION-UNAVAILABLE");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::ModeConfigurationUnavailable,
            None,
        );
    });
    let identity_state = DesktopIdentityState::new(data_root.clone());
    #[cfg(feature = "temporary-auth-bypass")]
    match temporary_auth_bypass::apply_requested(&identity_state, &data_root) {
        Ok(temporary_auth_bypass::StartupAction::Continue) => {}
        Ok(temporary_auth_bypass::StartupAction::ExitSuccess) => return,
        Err(code) => {
            eprintln!("YICHEN-TEMPORARY-AUTH-BYPASS-FAILED:{code}");
            exit_startup_failure(
                startup_diagnostics::StartupFailureCode::TemporaryAuthBypassFailed,
                Some(code),
            );
        }
    }
    if let Err(code) = apply_requested_dev_auto_login(&identity_state) {
        eprintln!("YICHEN-DEV-AUTO-LOGIN-FAILED:{code}");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::DevAutoLoginFailed,
            Some(code),
        );
    }
    let hourly_weather_state = DesktopHourlyWeatherState::new();
    let postgres_state = DesktopPostgresState::new(data_root.clone());
    let local_files_state =
        local_file_runtime::DesktopLocalFilesState::new(data_root.program_root().to_path_buf());
    let conversation_sticker_state =
        conversation_sticker_library::ConversationStickerLibraryState::new(
            data_root.program_root(),
        );
    let xingshi_migration_state = xingshi_migration::DesktopXingshiMigrationState::new(&data_root);
    let xingshi_backup_reader_state = xingshi_backup_reader::DesktopBackupReaderState::new(
        data_root.data_root().join("runtime_state"),
    );
    let xingshi_repair_state = xingshi_repair::DesktopRepairState::new(
        data_root
            .data_root()
            .join("runtime_state")
            .join("xingshi-repair-proposals.sqlite3"),
    );
    let external_platform_state = match external_platform::ExternalPlatformServices::new(
        data_root.directory(DataDirectory::Identities),
    ) {
        Ok(state) => state,
        Err(_) => {
            eprintln!("YICHEN-EXTERNAL-PLATFORM-UNAVAILABLE");
            exit_startup_failure(
                startup_diagnostics::StartupFailureCode::ExternalPlatformUnavailable,
                None,
            );
        }
    };
    let authenticated_runtime_warmup_state = DesktopAuthenticatedRuntimeWarmupState {
        beichen_post_upgrade: version_maintenance::BeichenPostUpgradeAttempt::new(&startup),
        ..DesktopAuthenticatedRuntimeWarmupState::default()
    };
    let server_initialization_state = DesktopServerInitializationState::new(data_root.clone());
    let interconnect_network_state = DesktopInterconnectNetworkState::new(&data_root)
        .unwrap_or_else(|_| {
            eprintln!("YICHEN-INTERCONNECT-NETWORK-SETTINGS-UNAVAILABLE");
            exit_startup_failure(
                startup_diagnostics::StartupFailureCode::InterconnectNetworkSettingsUnavailable,
                None,
            );
        });
    let local_test_instance_identifier = requested_local_test_instance_identifier();
    interconnect_debug::initialize(
        &data_root.directory(DataDirectory::Logs),
        local_test_instance_identifier
            .as_ref()
            .ok()
            .and_then(|identifier| identifier.as_deref())
            .is_some_and(|identifier| {
                interconnect_debug::verified_conversation_test_scope(identifier, &startup, &data_root)
            }),
    );
    let component_state = DesktopComponentState::new_persistent(
        data_root.directory(DataDirectory::Identities),
        diagnostics_state.clone(),
    )
    .unwrap_or_else(|_| {
        eprintln!("YICHEN-COMPONENT-REGISTRY-UNAVAILABLE");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::ComponentRegistryUnavailable,
            None,
        );
    });
    let component_user_data_state =
        DesktopComponentUserDataState::new(data_root.directory(DataDirectory::Identities))
            .unwrap_or_else(|_| {
                eprintln!("YICHEN-COMPONENT-USER-DATA-UNAVAILABLE");
                exit_startup_failure(
                    startup_diagnostics::StartupFailureCode::ComponentUserDataUnavailable,
                    None,
                );
            });
    let component_llm_workbench_state = DesktopComponentLlmWorkbenchState::default();
    let _ = diagnostics_state.record(YichenDiagnosticCode::ComponentDiscoveryCompleted, None);
    let _ = diagnostics_state.record(YichenDiagnosticCode::ComponentInitializationCompleted, None);
    mark_frontend_smoke_stage(FrontendSmokeStage::ComponentsReady);
    let lifecycle_state = DesktopLifecycleState::new(&data_root).unwrap_or_else(|_| {
        eprintln!("YICHEN-DESKTOP-LIFECYCLE-CONFIGURATION-UNAVAILABLE");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::LifecycleConfigurationUnavailable,
            None,
        );
    });
    let live2d_state = DesktopLive2dState::default();
    let vrm3d_state = vrm3d::Vrm3dState::new();
    let file_picker_state = DesktopFilePickerState::default();
    let resource_save_state =
        resource_save::DesktopResourceSaveState::initialize(&startup.installation_root);
    let workbench_asset_state =
        DesktopWorkbenchAssetState::new(data_root.clone(), file_picker_state.registry())
            .unwrap_or_else(|_| {
                eprintln!("YICHEN-WORKBENCH-ASSET-STORE-UNAVAILABLE");
                exit_startup_failure(
                    startup_diagnostics::StartupFailureCode::WorkbenchAssetStoreUnavailable,
                    None,
                );
            });
    let media_source_state = DesktopMediaSourceState::new(file_picker_state.registry());
    let notebook_state =
        notebook::DesktopNotebookState::new(data_root.directory(DataDirectory::Identities))
            .unwrap_or_else(|code| {
                eprintln!("YICHEN-NOTEBOOK-STORE-UNAVAILABLE");
                exit_startup_failure(
                    startup_diagnostics::StartupFailureCode::NotebookStoreUnavailable,
                    Some(code),
                );
            });
    let annotation_store_state =
        DesktopAnnotationStoreState::new(data_root.directory(DataDirectory::Identities))
            .unwrap_or_else(|_| {
                eprintln!("YICHEN-ANNOTATION-STORE-UNAVAILABLE");
                exit_startup_failure(
                    startup_diagnostics::StartupFailureCode::AnnotationStoreUnavailable,
                    None,
                );
            });
    let visual_asset_state = DesktopVisualAssetState::new(
        data_root.directory(DataDirectory::Identities),
        file_picker_state.registry(),
    )
    .unwrap_or_else(|_| {
        eprintln!("YICHEN-VISUAL-ASSET-STORAGE-UNAVAILABLE");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::VisualAssetStorageUnavailable,
            None,
        );
    });
    let resource_manager_state = DesktopResourceManagerState::new(
        file_picker_state.registry(),
        data_root
            .directory(DataDirectory::System)
            .join("resource-manager"),
    );
    let resource_stage3_classification_state =
        resource_stage3_classification_runtime::DesktopResourceStage3ClassificationState::new(
            data_root
                .directory(DataDirectory::System)
                .join("resource-manager"),
        );
    let resource_use_state = resource_use::DesktopResourceUseState::new().unwrap_or_else(|_| {
        eprintln!("YICHEN-RESOURCE-USE-COORDINATOR-UNAVAILABLE");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::ResourceUseCoordinatorUnavailable,
            None,
        );
    });
    let resource_state = DesktopResourceState::new(file_picker_state.registry());
    mark_frontend_smoke_stage(FrontendSmokeStage::ResourcesReady);
    let conversation_attachment_state = ConversationAttachmentStore::new(
        data_root.directory(DataDirectory::BeichenSidecar),
        file_picker_state.registry(),
    )
    .unwrap_or_else(|_| {
        eprintln!("YICHEN-CONVERSATION-ATTACHMENTS-UNAVAILABLE");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::ConversationAttachmentsUnavailable,
            None,
        );
    });
    let page_capture_state = page_capture::DesktopPageCaptureState::new(
        data_root
            .directory(DataDirectory::BeichenSidecar)
            .join("page-captures"),
    )
    .unwrap_or_else(|_| {
        eprintln!("YICHEN-PAGE-CAPTURE-UNAVAILABLE");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::PageCaptureUnavailable,
            None,
        );
    });
    let capability_registry_state =
        DesktopCapabilityRegistryState::new(&data_root).unwrap_or_else(|_| {
            eprintln!("YICHEN-CAPABILITY-REGISTRY-UNAVAILABLE");
            exit_startup_failure(
                startup_diagnostics::StartupFailureCode::CapabilityRegistryUnavailable,
                None,
            );
        });
    let llm_workbench_state = DesktopLlmWorkbenchState::new(data_root.clone());
    let (workbench_host_wakeup, workbench_host_notifications) = std::sync::mpsc::sync_channel(1);
    llm_workbench_state.attach_background_host_wakeup(workbench_host_wakeup);
    let channel_state = std::sync::Arc::new(channel_state::ChannelStateCoordinator::new());
    llm_workbench_state.attach_channel_state(std::sync::Arc::clone(&channel_state))
        .expect("channel-state coordinator is attached once before startup");
    let document_sidecar_root = llm_workbench_state.runtime_root();
    let document_ocr_root = document_sidecar_root
        .parent()
        .unwrap_or(&document_sidecar_root)
        .join("ocr-runtime");
    let document_io_state = document_io_native::DesktopDocumentIoNativeState::new(
        document_sidecar_root,
        document_ocr_root,
    );
    mark_frontend_smoke_stage(FrontendSmokeStage::CapabilitiesReady);
    let xingshi_recovery_state = xingshi_recovery::DesktopXingshiRecoveryState::new(
        data_root
            .directory(DataDirectory::System)
            .join("xingshi-formal")
            .join("recovery"),
    )
    .unwrap_or_else(|_| {
        eprintln!("YICHEN-XINGSHI-RECOVERY-UNAVAILABLE");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::XingshiRecoveryUnavailable,
            None,
        );
    });
    let xingshi_recovery_blocked = xingshi_recovery_state
        .startup_restore_pending()
        .unwrap_or_else(|_| {
            eprintln!("YICHEN-XINGSHI-RECOVERY-FENCE-UNAVAILABLE");
            exit_startup_failure(
                startup_diagnostics::StartupFailureCode::XingshiRecoveryFenceUnavailable,
                None,
            );
        });
    let xingshi_formal_state =
        xingshi_formal::DesktopXingshiFormalState::new_with_offline_recovery_gate(
            data_root
                .directory(DataDirectory::System)
                .join("xingshi-formal")
                .join("host-artifacts"),
            xingshi_recovery_blocked,
        )
        .unwrap_or_else(|_| {
            eprintln!("YICHEN-XINGSHI-FORMAL-RUNTIME-UNAVAILABLE");
            exit_startup_failure(
                startup_diagnostics::StartupFailureCode::XingshiFormalRuntimeUnavailable,
                None,
            );
        });
    mark_frontend_smoke_stage(FrontendSmokeStage::XingshiReady);
    let agent_bridge_data_root = data_root.clone();
    let beichen_conversation_inbox_state =
        beichen_conversation_inbox::ConversationTerminalInbox::new(
            agent_bridge_data_root
                .data_root()
                .join("runtime_state")
                .join("beichen_hub")
                .join("desktop_conversation_terminal_inbox.json"),
        );
    let local_component_data_root = data_root.clone();
    let beichen_state = DesktopBeichenState::new(data_root)
        .with_startup_dependency_capture(dependency_snapshot);
    beichen_state.attach_channel_state(channel_state)
        .expect("channel-state coordinator is attached once before startup");
    let vision_control_state = beichen_state.vision_control();
    let ai_avatar_control_state = beichen_state.ai_avatar_control();
    beichen_state
        .attach_workbench_tools(WorkbenchToolService::new(
            llm_workbench_state.runtime_bridge(),
            workbench_asset_state.clone(),
        ))
        .unwrap_or_else(|_| {
            eprintln!("YICHEN-WORKBENCH-TOOLS-UNAVAILABLE");
            exit_startup_failure(
                startup_diagnostics::StartupFailureCode::WorkbenchToolsUnavailable,
                None,
            );
        });
    let component_event_app = std::sync::Arc::new(std::sync::Mutex::new(None::<AppHandle>));
    let component_event_cleanup = component_event_app.clone();
    let reset_app = component_event_app.clone();
    beichen_state
        .attach_native_conversation_reset_sink(move |record| {
            let app = reset_app
                .lock()
                .map_err(|_| "beichen.state_unavailable")?
                .clone()
                .ok_or("beichen.native_conversation_reset_sink_unavailable")?;
            let inbox = app.state::<beichen_conversation_inbox::ConversationTerminalInbox>();
            let delivery = inbox.store_reload_cancellation(record, ipc::unix_time_ms()?)?;
            let _ = emit_beichen_terminal_delivery(&app, &delivery);
            Ok(())
        })
        .unwrap_or_else(|code| panic!("{code}"));
    let memory_app = component_event_app.clone();
    beichen_state
        .attach_formal_memory_read_sync(move |person_id, request_id, trace| {
            let app = memory_app
                .lock()
                .map_err(|_| "beichen.state_unavailable".to_owned())?
                .clone()
                .ok_or_else(|| "beichen.not_ready".to_owned())?;
            // Keep the established nonfatal outage/recovery behavior, but synchronize
            // at the read boundary rather than before an input waits in the Run queue.
            if let Err(code) = xingshi_formal::sync_formal_memory_before_conversation(
                &app, person_id, request_id, trace,
            ) {
                eprintln!("YICHEN-BEICHEN-FORMAL-MEMORY-CONTEXT-SYNC-PENDING:{code}");
            }
            Ok(())
        })
        .unwrap_or_else(|code| panic!("{code}"));
    let patch_app = component_event_app.clone();
    let command_app = component_event_app.clone();
    let outbound_app = component_event_app.clone();
    let activity_app = component_event_app.clone();
    let (room_activity_sender, room_activity_receiver) = std::sync::mpsc::sync_channel::<()>(1);
    let live_body_app = component_event_app.clone();
    beichen_state
        .attach_live_body_sink(move |event| {
            let app = live_body_app
                .lock()
                .map_err(|_| "beichen.state_unavailable")?
                .clone()
                .ok_or("beichen.not_ready")?;
            if app
                .state::<DesktopIdentityState>()
                .authenticated_person_id()?
                .as_deref()
                != Some(event.owner_id.as_str())
            {
                return Ok(());
            }
            app.emit_to(
                "main",
                yichen_contracts::BEICHEN_CONVERSATION_LIVE_EVENT,
                event,
            )
            .map_err(|_| "beichen.live_event_unavailable")
        })
        .unwrap_or_else(|code| panic!("{code}"));
    beichen_state
        .attach_activity_sink(move || {
            let _ = room_activity_sender.try_send(());
            let app = activity_app
                .lock()
                .map_err(|_| "beichen.state_unavailable")?
                .clone()
                .ok_or("beichen.not_ready")?;
            let identity = app.state::<DesktopIdentityState>();
            let Some(owner_id) = identity.authenticated_person_id()? else {
                return Ok(());
            };
            let Some(workspace_id) = identity.authenticated_workspace_id()? else {
                return Ok(());
            };
            if let Some(snapshot) = app
                .state::<DesktopBeichenState>()
                .activity_snapshot(&owner_id, &workspace_id)?
            {
                app.emit_to("main", yichen_contracts::BEICHEN_ACTIVITY_EVENT, snapshot)
                    .map_err(|_| "beichen.activity_event_unavailable")?;
            }
            Ok(())
        })
        .unwrap_or_else(|code| panic!("{code}"));
    beichen_state
        .attach_desktop_outbound_sink(move |trace_id, intent_id, session_id, text| {
            let app = outbound_app
                .lock()
                .map_err(|_| "beichen.outbound.desktop_unavailable")?
                .clone()
                .ok_or("beichen.outbound.desktop_unavailable")?;
            let delivery_id = format!(
                "desktop_{}",
                ipc::random_hex(16).map_err(|_| "beichen.outbound.desktop_delivery_failed")?
            );
            let trace = TraceContext::root(
                trace_id,
                ipc::random_hex(8).map_err(|_| "beichen.outbound.desktop_delivery_failed")?,
            )
            .map_err(|_| "beichen.outbound.desktop_delivery_failed")?;
            let event = EventEnvelope::new(
                trace,
                ipc::random_hex(16).map_err(|_| "beichen.outbound.desktop_delivery_failed")?,
                BEICHEN_OUTBOUND_NOTIFICATION_EVENT,
                1,
                ipc::unix_time_ms().map_err(|_| "beichen.outbound.desktop_delivery_failed")?,
                DesktopOutboundNotification {
                    delivery_id: delivery_id.clone(),
                    intent_id: intent_id.starts_with("out_").then(|| intent_id.to_owned()),
                    response_id: intent_id.starts_with("resp_").then(|| intent_id.to_owned()),
                    session_id: session_id.to_owned(),
                    text: text.to_owned(),
                },
            )
            .map_err(|_| "beichen.outbound.desktop_delivery_failed")?;
            app.emit_to("main", BEICHEN_OUTBOUND_NOTIFICATION_CHANNEL, event)
                .map_err(|_| "beichen.outbound.desktop_delivery_failed")?;
            Ok(delivery_id)
        })
        .unwrap_or_else(|_| {
            eprintln!("YICHEN-DESKTOP-OUTBOUND-UNAVAILABLE");
            exit_startup_failure(
                startup_diagnostics::StartupFailureCode::DesktopOutboundUnavailable,
                None,
            );
        });
    beichen_state
        .install_desktop_tools(beichen::DesktopToolServices {
            app: component_event_app.clone(),
            resource_service: resource_state.tool_service(),
            component_instances: component_state.instance_manager_service(),
            instance_runtime: component_state.runtime_service(),
            component_content: component_state.content_service(),
            component_commands: component_state.command_service(),
            patch_publisher: ComponentPatchPublisher::new(move |patch| {
                let app = patch_app
                    .lock()
                    .map_err(|_| "component.patch_publisher_unavailable")?
                    .clone()
                    .ok_or("component.patch_publisher_unavailable")?;
                app.emit_to("main", COMPONENT_CONTENT_PATCH_EVENT, patch)
                    .map_err(|_| "component.patch_event_delivery_failed")
            }),
            command_publisher: ComponentCommandPublisher::new(move |command| {
                let app = command_app
                    .lock()
                    .map_err(|_| "component.command_publisher_unavailable")?
                    .clone()
                    .ok_or("component.command_publisher_unavailable")?;
                app.emit_to("main", COMPONENT_INSTANCE_COMMAND_EVENT, command)
                    .map_err(|_| "component.command_event_delivery_failed")
            }),
        })
        .unwrap_or_else(|_| {
            eprintln!("YICHEN-DESKTOP-TOOLS-UNAVAILABLE");
            exit_startup_failure(
                startup_diagnostics::StartupFailureCode::DesktopToolsUnavailable,
                None,
            );
        });
    mark_frontend_smoke_stage(FrontendSmokeStage::BeichenReady);
    let layout_state = DesktopLayoutState::default();
    let knowledge_review_state = DesktopKnowledgeReviewState::default();
    let browser_state = DesktopBrowserState::default();
    let browser_service_host = browser_service::BrowserServiceHost::default();
    let workspace_state = DesktopWorkspaceState::default();
    let interconnect_state = DesktopInterconnectState::default();
    let server_health_state = DesktopServerHealthState::default();
    let windows_firewall_state = interconnect_network_state
        .with_listen_settings(|configured| {
            if !configured.scope.is_all_interfaces()
                || interconnect_network_state.reject_pending_scope_change().is_err()
            {
                return DesktopWindowsFirewallState::new();
            }
            let ports = windows_firewall::DesktopInterconnectFirewallPorts::new(
                configured.ports.personal_device_port,
                configured.ports.circle_server_port,
            )?;
            DesktopWindowsFirewallState::new_initialized(ports)
        })
        .unwrap_or_else(|_| {
            eprintln!("YICHEN-WINDOWS-FIREWALL-STATE-UNAVAILABLE");
            exit_startup_failure(
                startup_diagnostics::StartupFailureCode::WindowsFirewallStateUnavailable,
                None,
            );
        });
    let system_resource_sampler = WindowsSystemResourceSampler::default();
    let mut tauri_context = tauri::generate_context!();
    webview2_runtime.configure(tauri_context.config_mut());
    if let Some(identifier) = local_test_instance_identifier.unwrap_or_else(|code| {
        eprintln!("YICHEN-LOCAL-TEST-INSTANCE-IDENTIFIER-INVALID:{code}");
        exit_startup_failure(
            startup_diagnostics::StartupFailureCode::LocalTestInstanceIdentifierInvalid,
            Some(code),
        );
    }) {
        tauri_context.config_mut().identifier = identifier;
    }
    let private_worker_assets =
        private_tool_worker_assets::DesktopPrivateToolWorkerAssets::from_assets(
            tauri_context.assets(),
        );
    if let Some(reason) = private_worker_assets.unavailable_reason() {
        eprintln!("YICHEN-PRIVATE-TOOL-WORKER-UNAVAILABLE:{reason}");
    }
    let private_worker_response_assets = private_worker_assets.snapshot();
    mark_frontend_smoke_stage(FrontendSmokeStage::BuilderReady);

    let builder = tauri::Builder::default()
        .register_asynchronous_uri_scheme_protocol(
            "yichen-attachment",
            conversation_attachment_protocol,
        )
        .register_asynchronous_uri_scheme_protocol(
            "yichen-media",
            media_source::media_source_protocol,
        )
        .register_asynchronous_uri_scheme_protocol(
            "yichen-visual",
            visual_assets::visual_asset_protocol,
        )
        .register_asynchronous_uri_scheme_protocol(
            "yichen-cover",
            external_cover_cache::external_cover_protocol,
        )
        .register_asynchronous_uri_scheme_protocol(
            "yichen-avatar",
            ai_avatar_model_library::ai_avatar_model_protocol,
        )
        .register_asynchronous_uri_scheme_protocol("yichen-asset", workbench_asset_protocol)
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--background"]),
        ))
        .plugin(tauri_plugin_dialog::init())
        .manage(installation_instance.clone())
        .manage(data_root_writer_lease)
        .manage(state)
        .manage(identity_state)
        .manage(hourly_weather_state)
        .manage(external_platform_state)
        .manage(beichen_conversation_inbox_state)
        .manage(beichen_visible_text::VisibleTextWatches::default())
        .manage(beichen_state)
        .manage(ai_avatar_control_state)
        .manage(llm_workbench_state)
        .manage(document_io_state)
        .manage(note_import::ImportState::default())
        .manage(capability_registry_state)
        .manage(postgres_state)
        .manage(local_files_state)
        .manage(interconnect_runtime::DesktopTransferHostState::default())
        .manage(standard_tasks::DesktopStandardTaskState::default())
        .manage(xingshi_formal_state)
        .manage(xingshi_migration_state)
        .manage(xingshi_backup_reader_state)
        .manage(xingshi_repair_state)
        .manage(xingshi_recovery_state)
        .manage(authenticated_runtime_warmup_state)
        .manage(server_initialization_state)
        .manage(diagnostics_state)
        .manage(component_state)
        .manage(component_user_data_state)
        .manage(component_llm_workbench_state)
        .manage(module_llm_workbench::DesktopModuleLlmWorkbenchState::default())
        .manage(conversation_workbench::ProjectPluginTaskState::default())
        .manage(mod_store_installation_runtime::DesktopModStoreInstallationState::default())
        .manage(private_tool_runtime::DesktopPrivateToolState::new())
        .manage(private_worker_assets)
        .manage(workbench_asset_state)
        .manage(mode_state)
        .manage(lifecycle_state)
        .manage(live2d_state)
        .manage(vrm3d_state)
        .manage(file_picker_state)
        .manage(resource_save_state)
        .manage(media_source_state)
        .manage(notebook_state)
        .manage(notebook_source::DesktopNotebookSourceState::default())
        .manage(annotation_store_state)
        .manage(visual_asset_state)
        .manage(conversation_attachment_state)
        .manage(conversation_attachment_ingress::ConversationAttachmentIngress::default())
        .manage(conversation_sticker_state)
        .manage(page_capture_state)
        .manage(computer_use_preview::DesktopComputerUsePreviewState::default())
        .manage(vision_control_state)
        .manage(vision_poll::DesktopVisionPollAdmissions::default())
        .manage(voice_wake::VoiceWakeState::default())
        .manage(resource_manager_state)
        .manage(resource_stage3_classification_state)
        .manage(resource_index_commands::DesktopResourceIndexState::default())
        .manage(resource_manager::content_workbench::DesktopResourceContentState::default())
        .manage(resource_mutation::DesktopResourceMutationPlanState::default())
        .manage(version_maintenance::DesktopMaintenanceState::default())
        .manage(desktop_update::DesktopUpdateState::default())
        .manage(dependencies::DesktopDependencyJobs::default())
        .manage(resource_use_state)
        .manage(resource_state)
        .manage(layout_state)
        .manage(knowledge_review_state)
        .manage(browser_service_host)
        .manage(browser_state)
        .manage(workspace_state)
        .manage(interconnect_state)
        .manage(server_health_state)
        .manage(interconnect_network_state)
        .manage(windows_firewall_state)
        .manage(system_resource_sampler)
        .setup(move |app| {
            webview2_runtime.install(app.handle())?;
            component_local_runtime::install(app.handle(), &local_component_data_root)?;
            let main_window_config = app
                .config()
                .app
                .windows
                .iter()
                .find(|window| window.label == "main")
                .ok_or("desktop.main_window_configuration_missing")?
                .clone();
            let main_window = tauri::WebviewWindowBuilder::from_config(app, &main_window_config)?
                .on_web_resource_request(move |request, response| {
                    conversation_html::apply_worker_policy(&request, response);
                    private_tool_worker_assets::protect_private_tool_worker_response(
                        &request,
                        response,
                        private_worker_response_assets.as_deref(),
                    );
                });
            #[cfg(all(feature = "browser-service-real-e2e", windows))]
            let main_window = match browser_service::real_e2e::isolated_shell_profile(app.handle())? {
                Some(profile) => main_window.data_directory(profile),
                None => main_window,
            };
            let main_window = main_window.build()?;
            webview2::check_created_webview(main_window.as_ref())?;
            #[cfg(all(feature = "browser-service-real-e2e", windows))]
            if browser_service::real_e2e::requested() {
                return Ok(());
            }
            xingshi_migration::install_gateway(app.handle())
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            xingshi_formal::install_gateway(app.handle())
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            app.state::<interconnect_runtime::DesktopInterconnectState>()
                .install_app_handle(app.handle().clone())
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            app.state::<DesktopLlmWorkbenchState>()
                .attach_browser_service(app.handle().clone())
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            app.manage(llm_workbench::sequence_transport::NativeSequenceMcpBroker::default());
            app.manage(llm_workbench::sequence_transport::NativeSequenceEditBroker::default());
            app.state::<DesktopBeichenState>()
                .attach_sequence_host(app.handle().clone())
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            let resource_use_reaper_app = app.handle().clone();
            std::thread::Builder::new()
                .name("yichen-resource-use-reaper".to_owned())
                .spawn(move || {
                    resource_use::run_expired_resource_use_reaper(resource_use_reaper_app);
                })
                .map_err(|_| -> Box<dyn std::error::Error> {
                    "resource use reaper unavailable".into()
                })?;
            mark_frontend_smoke_stage(FrontendSmokeStage::NativeSetup);
            let activation_app = app.handle().clone();
            let activation_guard = installation_instance.clone();
            std::thread::Builder::new()
                .name("yichen-installation-activation".to_owned())
                .spawn(move || {
                    loop {
                        match activation_guard
                            .wait_for_activation(std::time::Duration::from_secs(60))
                        {
                            Ok(true) => {
                                let _ = lifecycle::restore_main_window(&activation_app);
                            }
                            Ok(false) => {}
                            Err(_) => break,
                        }
                    }
                })
                .map_err(|_| -> Box<dyn std::error::Error> {
                    "desktop installation activation worker unavailable".into()
                })?;
            *component_event_app
                .lock()
                .map_err(|_| -> Box<dyn std::error::Error> {
                    "component patch publisher unavailable".into()
                })? = Some(app.handle().clone());
            app.state::<private_tool_runtime::DesktopPrivateToolState>()
                .bind_native_event_target(&component_event_app)
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            component_local_runtime::bind_instance_retirement(app.handle(), &component_event_app)
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            lifecycle::setup_tray(app)?;
            agent_bridge::start(app.handle().clone(), &agent_bridge_data_root)
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            let xingshi_recovery = app.state::<xingshi_recovery::DesktopXingshiRecoveryState>();
            if xingshi_recovery_blocked {
                let started = xingshi_recovery
                    .start_unresolved_restore_resume(app.handle())
                    .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
                if !started {
                    return Err("xingshi.recovery.startup_resume_not_started".into());
                }
            } else {
                app.state::<xingshi_formal::DesktopXingshiFormalState>()
                    .start_supervisor(app.handle().clone())
                    .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            }
            let maintenance_app = app.handle().clone();
            std::thread::spawn(move || {
                let mut last_recovered_normal_generation = None::<(String, u64)>;
                let mut next_evidence_retry =
                    None::<((String, u64), std::time::Instant)>;
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    let state = maintenance_app.state::<DesktopBeichenState>();
                    if state.is_shutting_down() {
                        break;
                    }
                    let _ = state.maintain();
                    let coordinator = maintenance_app.state::<DesktopAuthenticatedRuntimeWarmupState>();
                    let startup_generation = coordinator.generation.load(std::sync::atomic::Ordering::Acquire);
                    let identity = maintenance_app.state::<DesktopIdentityState>();
                    let Some(person_id) = identity.authenticated_person_id().ok().flatten() else {
                        last_recovered_normal_generation = None;
                        next_evidence_retry = None;
                        continue;
                    };
                    let Ok(status) = state.runtime_status_for_person(&person_id) else {
                        last_recovered_normal_generation = None;
                        next_evidence_retry = None;
                        continue;
                    };
                    if status.person_id.as_deref() != Some(person_id.as_str()) {
                        last_recovered_normal_generation = None;
                        next_evidence_retry = None;
                        continue;
                    }
                    if status.phase == "normal_ready"
                        && status.worker_mode == "normal"
                        && let Some(worker_generation) = status.worker_generation
                        && coordinator.startup_progress.needs_beichen_recovery(startup_generation, &person_id)
                        && let Ok(Some(scope)) = identity.try_authenticated_interconnect_scope()
                        && scope.native.owner_person_id == person_id
                    {
                        resume_authenticated_startup_after_beichen_recovery(
                            &maintenance_app, startup_generation, &scope, Some(worker_generation),
                        );
                    }
                    maintenance_app
                        .state::<xingshi_formal::DesktopXingshiFormalState>()
                        .maintain_terminal_notices(&maintenance_app);
                    let Some(generation) = pending_normal_ingress_generation(
                        &mut last_recovered_normal_generation,
                        &person_id,
                        &status.phase,
                        &status.worker_mode,
                        status.worker_generation,
                    ) else {
                        next_evidence_retry = None;
                        continue;
                    };
                    let now = std::time::Instant::now();
                    if next_evidence_retry.as_ref().is_some_and(
                        |(retry_generation, retry_at)| {
                            retry_generation == &generation && now < *retry_at
                        },
                    ) {
                        continue;
                    }
                    if import_pending_repair_evidence_for_normal(
                        &maintenance_app,
                        &state,
                        &person_id,
                    ) {
                        last_recovered_normal_generation = Some(generation);
                        next_evidence_retry = None;
                    } else {
                        next_evidence_retry = Some((
                            generation,
                            now + std::time::Duration::from_secs(5),
                        ));
                    }
                }
            });
            let workbench_terminal_app = app.handle().clone();
            if let Err(error) = spawn_workbench_terminal_supervisor(move || {
                let state = workbench_terminal_app.state::<DesktopBeichenState>();
                if state.is_shutting_down() {
                    return false;
                }
                match state.maintain_workbench_terminal_inbox(&workbench_terminal_app) {
                    Ok(()) => {}
                    Err(_recorded_by_delivery_diagnostics) => {
                        // The maintenance owner retains the bounded stage fact.
                    }
                }
                true
            }) {
                eprintln!("YICHEN-SUBAGENT-CALLBACK-SUPERVISOR-UNAVAILABLE:{error}");
            }
            let framework_pump_app = app.handle().clone();
            std::thread::Builder::new()
                .name("yichen-server-framework-pump".to_owned())
                .spawn(move || {
                    let mut framework = framework_connector::FrameworkPump::default();
                    let mut reported_framework_errors = std::collections::HashSet::new();
                    let mut next_remote_instance_cleanup = std::time::Instant::now();
                    loop {
                        std::thread::sleep(std::time::Duration::from_secs(1));
                        let beichen = framework_pump_app.state::<DesktopBeichenState>();
                        if beichen.is_shutting_down() {
                            break;
                        }
                        if std::time::Instant::now() >= next_remote_instance_cleanup {
                            next_remote_instance_cleanup = std::time::Instant::now() + std::time::Duration::from_secs(60);
                            if let Ok(now) = ipc::unix_time_ms() {
                                let _ = framework_pump_app.state::<DesktopComponentState>()
                                    .remote_instance_service().cleanup_idle(now);
                            }
                        }
                        let Ok(now_unix_ms) = ipc::unix_time_ms() else {
                            continue;
                        };
                        let identity = framework_pump_app.state::<DesktopIdentityState>();
                        let postgres = framework_pump_app.state::<DesktopPostgresState>();
                        if let Err(code) = framework.tick(&framework_pump_app, &identity, &beichen, &postgres, now_unix_ms) {
                            // Keep the first failure of each kind without logging every pump tick.
                            if reported_framework_errors.insert(code) {
                                interconnect_debug::record("framework.pump", Some(code), 0, None, None);
                            }
                        }
                    }
                })
                .map_err(|_| -> Box<dyn std::error::Error> {
                    "server framework pump unavailable".into()
                })?;
            let pixel_room_presence_app = app.handle().clone();
            std::thread::Builder::new()
                .name("yichen-server-pixel-room-presence".to_owned())
                .spawn(move || {
                    let mut gate = server_pixel_room_presence::BeichenPresencePublishGate::default();
                    let mut force = true;
                    loop {
                        let beichen = pixel_room_presence_app.state::<DesktopBeichenState>();
                        if beichen.is_shutting_down() { break; }
                        if let Ok(now_unix_ms) = ipc::unix_time_ms() {
                            let identity = pixel_room_presence_app.state::<DesktopIdentityState>();
                            let postgres = pixel_room_presence_app.state::<DesktopPostgresState>();
                            let _ = server_pixel_room_presence::publish_beichen_presence_once(
                                &identity, &beichen, &postgres, &mut gate, now_unix_ms, force,
                            );
                        }
                        force = room_activity_receiver.recv_timeout(std::time::Duration::from_millis(
                            gate.read_interval_ms(),
                        )).is_ok();
                    }
                })
                .map_err(|_| -> Box<dyn std::error::Error> {
                    "server pixel room presence worker unavailable".into()
                })?;
            let workbench_maintenance_app = app.handle().clone();
            let workbench_host_app = app.handle().clone();
            std::thread::spawn(move || {
                use std::sync::mpsc::RecvTimeoutError;
                use std::time::{Duration, Instant};
                loop {
                    let workbench = workbench_host_app.state::<DesktopLlmWorkbenchState>();
                    if workbench.is_shutting_down() { break; }
                    match workbench_host_notifications.recv_timeout(Duration::from_millis(500)) {
                        Ok(()) => {},
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    // A foreground owner may already be servicing the same pipe.
                    // Give it priority and bound the extra contention retry window.
                    let deadline = Instant::now() + Duration::from_millis(850);
                    loop {
                        if workbench.is_shutting_down() { return; }
                        let identity = workbench_host_app.state::<DesktopIdentityState>();
                        match identity.try_authenticated_interconnect_scope() {
                            Ok(Some(scope)) if workbench.drain_notified_background_requests(&scope.native.owner_person_id) => break,
                            Ok(None) | Err("identity.session_unavailable") => break,
                            _ => {},
                        }
                        if Instant::now() >= deadline { break; }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            });
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    let workbench = workbench_maintenance_app.state::<DesktopLlmWorkbenchState>();
                    if workbench.is_shutting_down() {
                        break;
                    }
                    workbench.poll_conversation_schedules(&workbench_maintenance_app);
                    let identity = workbench_maintenance_app.state::<DesktopIdentityState>();
                    let Ok(Some(person_id)) = identity.authenticated_person_id() else {
                        continue;
                    };
                    let _ = workbench.maintain();
                    let coordinator = workbench_maintenance_app
                        .state::<DesktopAuthenticatedRuntimeWarmupState>();
                    let Ok(_operation) = coordinator.llm_workbench_operation.try_lock() else {
                        continue;
                    };
                    let generation = coordinator.generation.load(std::sync::atomic::Ordering::Acquire);
                    observe_workbench_startup(&workbench_maintenance_app, generation, &person_id, &workbench);
                    if let Err(code) = auto_refresh_authenticated_capability_registry(
                        &workbench_maintenance_app,
                        generation,
                        &person_id,
                        &workbench,
                    ) {
                        eprintln!("YICHEN-CAPABILITY-REGISTRY-READINESS-REFRESH-FAILED:{code}");
                    }
                }
            });
            let postgres_maintenance_app = app.handle().clone();
            std::thread::spawn(move || {
                let mut rebind_after = None;
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(1000));
                    let state = postgres_maintenance_app.state::<DesktopPostgresState>();
                    let interconnect = postgres_maintenance_app.state::<DesktopInterconnectState>();
                    if interconnect.is_stopped() { break; }
                    match state.maintain() {
                        Ok(true) => { rebind_after.get_or_insert(Instant::now()); }
                        Ok(false) => {}
                        Err(error) => eprintln!("YICHEN-POSTGRES-MAINTENANCE-FAILED {error}"),
                    }
                    if interconnect.retire_stale_database_listeners() == Ok(true) {
                        rebind_after.get_or_insert(Instant::now());
                    }
                    if rebind_after.is_some_and(|deadline| Instant::now() >= deadline)
                        && state.runtime_readiness_observation() == Ok(true)
                    {
                        rebind_after = match rebind_postgres_host_listeners(&postgres_maintenance_app) {
                            Ok(()) => None,
                            Err(error) => {
                                eprintln!("YICHEN-POSTGRES-HOST-REBIND-FAILED {error}");
                                Some(Instant::now() + Duration::from_secs(5))
                            }
                        };
                    }
                    postgres_maintenance_app.state::<DesktopDiagnosticsState>().support_log()
                        .maintain_retention();
                    postgres_maintenance_app.state::<DesktopDiagnosticsState>().workbench_support_log()
                        .maintain_retention();
                    planning::maintenance_tick(&postgres_maintenance_app);
                }
            });
            let resource_index_app = app.handle().clone();
            let resource_index_manager = app.state::<DesktopResourceManagerState>().inner().clone();
            let resource_index_worker = spawn_resource_index_worker_pool(
                resource_index_app,
                resource_index_manager.clone(),
            )
            .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            resource_index_manager
                .install_index_worker(resource_index_worker)
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            if let Some(person_id) = app
                .state::<DesktopIdentityState>()
                .authenticated_person_id()
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?
            {
                schedule_authenticated_runtime_warmup_for_person(app.handle(), person_id);
            }
            voice_wake::install_main_lifecycle(app.handle());
            if !background_launch {
                lifecycle::restore_main_window(app.handle())
                    .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
                mark_frontend_smoke_stage(FrontendSmokeStage::NativeWindowShown);
            }
            app.state::<DesktopDiagnosticsState>().support_log().record_lifecycle(
                LifecycleOperation::StartupReady, None, Some(startup_started.elapsed()), None,
            );
            Ok(())
        })
        .on_page_load(|webview, payload| {
            if payload.event() == PageLoadEvent::Started {
                inspiration_owner::main_renderer_started(&webview);
            }
            if webview.label() == "main" && payload.event() == PageLoadEvent::Finished {
                mark_frontend_smoke_stage(FrontendSmokeStage::PageLoaded);
            }
        })
        .on_webview_event(conversation_attachment_ingress::receive_webview_drop)
        .on_window_event(|window, event| {
            if window.label() == "main" && matches!(event, WindowEvent::Destroyed) {
                voice_wake::main_webview_destroyed(window.app_handle());
            }
            if window.label() == "main"
                && let WindowEvent::CloseRequested { api, .. } = event
            {
                let lifecycle = window.app_handle().state::<DesktopLifecycleState>();
                if !lifecycle.exit_approved() {
                    api.prevent_close();
                    match lifecycle.close_behavior() {
                        Ok(DesktopCloseBehavior::Ask) => {
                            let _ = lifecycle.emit_exit_request(
                                window.app_handle(),
                                yichen_contracts::DesktopExitRequestSource::WindowClose,
                            );
                        }
                        Ok(DesktopCloseBehavior::Background) => {
                            let _ = window.hide();
                        }
                        Ok(DesktopCloseBehavior::Exit) => {
                            let _ = lifecycle.emit_exit_request(
                                window.app_handle(),
                                yichen_contracts::DesktopExitRequestSource::WindowCloseExit,
                            );
                        }
                        Err(_) => {
                            let _ = lifecycle.emit_exit_request(
                                window.app_handle(),
                                yichen_contracts::DesktopExitRequestSource::WindowClose,
                            );
                        }
                    }
                }
            } else if window.label() == "live2d"
                && matches!(event, WindowEvent::CloseRequested { .. })
            {
                let closed_detail = window
                    .app_handle()
                    .state::<DesktopLive2dState>()
                    .closed_detail();
                let _ =
                    window
                        .app_handle()
                        .emit_to("main", "yichen://live2d-closed", closed_detail);
            }
        })
        .invoke_handler(desktop_invoke_handler![
            notebook_native_command,
            multimedia_store::multimedia_playlists_load,
            multimedia_store::multimedia_playlists_save,
            notebook_source::notebook_source_prepare_selected,
            notebook_source::notebook_source_open,
            notebook_source::notebook_source_read,
            notebook_source::notebook_source_save_begin,
            notebook_source::notebook_source_save_chunk,
            notebook_source::notebook_source_save_commit,
            notebook_source::notebook_source_save_status,
            notebook_source::notebook_source_close,
            version_maintenance::desktop_version_maintenance,
            dependencies::desktop_dependencies,
            desktop_update::desktop_update,
            desktop_update::desktop_update_exit_confirm,
            xingshi_migration::xingshi_migration_export,
            xingshi_migration::xingshi_migration_status,
            xingshi_migration::xingshi_migration_import,
            xingshi_migration::xingshi_migration_confirm,
            xingshi_migration::xingshi_migration_save,
            xingshi_backup_reader::xingshi_backup_reference_open,
            xingshi_backup_reader::xingshi_backup_reference,
            xingshi_repair::xingshi_repair_owner,
            xingshi_repair::xingshi_repair_confirm,
            xingshi_repair::xingshi_repair_proposals,
            desktop_bootstrap_health,
            desktop_authenticated_startup_status,
            hourly_weather_current,
            identity_auth_status,
            identity_create,
            identity_import,
            identity_login,
            identity_confirm_backup,
            identity_export::identity_export_credential,
            identity_logout,
            document_io_native::document_io_export_pdf_pages,
            computer_use_preview::computer_use_preview_list,
            computer_use_preview::computer_use_preview_read,
            note_import::notebook_import_pick,
            note_import::notebook_import_photo,
            note_import::notebook_import_save,
            note_import::notebook_import_cancel,
            system_file_picker_register,
            system_file_picker_save_file,
            system_file_picker_save_resource_file,
            system_file_picker_read,
            system_file_picker_enumerate,
            system_file_picker_release,
            system_file_picker_renew,
            media_source_open,
            media_source_open_local_file,
            module_local_file_media::media_source_open_module_local_file,
            media_source_open_network,
            media_source_release,
            annotation_store_list,
            annotation_store_upsert,
            annotation_store_delete,
            visual_assets::visual_asset_import,
            visual_assets::visual_asset_import_directory,
            visual_assets::visual_asset_delete,
            visual_assets::visual_asset_delete_owner,
            resource_boundary_preview,
            resource_boundary_confirm,
            xingshi_pending_knowledge_query,
            xingshi_knowledge_base_query,
            resource_manager_knowledge_entries_list,
            resource_manager_knowledge_slice_page,
            resource_manager_knowledge_search,
            xingshi_knowledge_review_plan,
            xingshi_knowledge_review_confirm,
            xingshi_node_execute,
            xingshi_formal::xingshi_formal_health,
            xingshi_formal::xingshi_formal_basic_store_probe,
            xingshi_formal::xingshi_formal_basic_store_recover,
            xingshi_formal::xingshi_formal_settings_get,
            xingshi_formal::xingshi_formal_settings_update,
            xingshi_formal::xingshi_formal_run_once,
            xingshi_formal::xingshi_formal_get,
            xingshi_formal::xingshi_formal_cancel,
            xingshi_formal::xingshi_formal_followup_retry,
            xingshi_formal::xingshi_formal_business_query,
            xingshi_formal::external_access::xingshi_external_access_status,
            xingshi_formal::xingshi_formal_business_get,
            xingshi_formal::xingshi_formal_business_save,
            xingshi_formal::xingshi_formal_prompt_read,
            beichen_settings::beichen_settings_work_mode_read,
            beichen_settings::beichen_settings_work_mode_switch,
            beichen_settings::beichen_settings_sequence_monitoring,
            beichen_settings::beichen_settings_sequence_edit,
            beichen_settings::beichen_settings_sequence_skill_reveal,
            beichen_sovits_import::beichen_settings_sovits_import,
            xingshi_formal::xingshi_formal_graph_read,
            xingshi_formal::xingshi_formal_notebook_read,
            xingshi_formal::xingshi_formal_notebook_save,
            xingshi_formal::xingshi_formal_memory_maintenance_target,
            xingshi_formal::xingshi_formal_memory_maintain,
            xingshi_formal::xingshi_organizer_schedule_status,
            xingshi_formal::manual::xingshi_manual_status,
            xingshi_formal::xingshi_organizer_activity_record,
            xingshi_formal::xingshi_organizer_plan_claim,
            xingshi_formal::xingshi_organizer_plan_complete,
            xingshi_formal::xingshi_organizer_plan_fail,
            xingshi_formal::xingshi_organizer_plan_recover,
            xingshi_formal::xingshi_reading_increment_fence_acquire,
            xingshi_formal::xingshi_reading_increment_fence_release,
            xingshi_formal::xingshi_reading_increment_snapshot,
            xingshi_recovery::xingshi_recovery_health,
            xingshi_recovery::xingshi_restore_backup_offline,
            governance_credentials::governance_credential_status,
            governance_credentials::governance_credential_register,
            governance_credentials::governance_credential_bootstrap_installation_root,
            governance_credentials::governance_credential_rotate,
            governance_credentials::governance_credential_lock,
            governance_credentials::governance_credential_revoke,
            governance_credentials::governance_credential_cast_vote,
            governance_credentials::governance_credential_override_adopt,
            governance_credentials::governance_root_set_beichen_core_enabled,
            governance_credentials::governance_beichen_core_status,
            ai_avatar_control::ai_avatar_control_snapshot_report,
            ai_avatar_control::ai_avatar_control_authorize,
            ai_avatar_control::ai_avatar_control_ack,
            ai_avatar_control::ai_avatar_control_release,
            governance_credentials::governance_tool_approval_settings,
            governance_credentials::governance_root_set_tool_auto_approve,
            governance_credentials::governance_root_force_add_core_admin,
            governance_commands::governance_group_list,
            governance_commands::governance_group_create,
            governance_commands::governance_settings_save,
            governance_commands::governance_settings_page,
            governance_commands::governance_group_update,
            governance_commands::governance_group_delete,
            governance_commands::governance_person_group_assign,
            governance_commands::governance_core_list,
            governance_commands::governance_native_device_bind,
            governance_commands::governance_proposal_create,
            governance_commands::governance_proposal_list,
            governance_commands::governance_proposal_get,
            governance_commands::governance_proposal_apply_governance_change,
            resource_preview,
            resource_open_local_location,
            resource_manager::resource_manager_catalog_load,
            resource_index_commands::resource_manager_index_command,
            resource_manager::content_workbench::resource_manager_content_command,
            resource_manager::resource_manager_local_item_icon_preview,
            resource_manager::resource_manager_logic_load,
            resource_manager::resource_manager_logic_folder_catalog_load,
            resource_manager::resource_manager_external_logic_load,
            resource_manager::resource_manager_logic_package_tree_load,
            resource_manager::resource_manager_logic_folder_create,
            resource_manager::resource_manager_logic_folder_rename,
            resource_manager::resource_manager_logic_folder_move,
            resource_manager::resource_manager_logic_folder_delete,
            resource_manager::resource_manager_logic_package_move,
            resource_manager::resource_manager_logic_reveal,
            resource_manager::resource_manager_logic_index_target,
            resource_manager::resource_manager_index_review_load,
            resource_manager::resource_manager_index_review_draft_save,
            resource_manager::resource_manager_index_review_refill,
            resource_manager::resource_manager_index_review_refill_cancel,
            resource_manager::resource_manager_index_review_save,
            resource_manager::resource_manager_stage2_settings_load,
            resource_manager::resource_manager_stage2_additional_prompt_save,
            resource_manager::resource_manager_stage2_prompt_save,
            resource_manager::resource_manager_stage2_start,
            resource_manager::resource_manager_stage2_tick,
            resource_manager::resource_manager_stage2_cancel,
            resource_manager::resource_manager_stage2_pause,
            resource_manager::resource_manager_stage2_resume,
            resource_manager::resource_manager_stage2_retry,
            resource_manager::resource_manager_stage2_package_pause,
            resource_manager::resource_manager_stage2_package_resume,
            resource_manager::resource_manager_stage2_package_cancel,
            resource_manager::resource_manager_stage2_review_load,
            resource_manager::resource_manager_stage2_review_sheet_load,
            resource_manager::resource_manager_stage2_review_cell_save,
            resource_manager::resource_manager_stage2_review_sheet_approve,
            resource_manager::resource_manager_stage2_detail,
            baidu_baike_credentials::resource_stage2_baidu_baike_credential_status,
            baidu_baike_credentials::resource_stage2_baidu_baike_credential_save,
            baidu_baike_credentials::resource_stage2_baidu_baike_credential_delete,
            resource_manager::resource_manager_review_list,
            resource_manager::resource_manager_review_quarantine,
            resource_manager::resource_manager_review_detail,
            resource_manager::resource_manager_review_events,
            resource_manager::resource_manager_review_batch_plan,
            resource_manager::resource_manager_review_batch_execute,
            resource_manager::resource_manager_review_claim,
            resource_manager::resource_manager_review_release,
            resource_manager::resource_manager_review_draft_save,
            resource_manager::resource_manager_review_return,
            resource_manager::resource_manager_review_reject,
            resource_manager::resource_manager_review_publish,
            resource_manager::resource_manager_review_reconcile,
            resource_control_plane::resource_manager_control_plane_list,
            resource_control_plane::resource_manager_control_plane_detail,
            resource_control_plane::resource_manager_control_plane_task_list,
            resource_mutation::resource_manager_mutation_plan,
            resource_mutation::resource_manager_mutation_execute,
            resource_manager::resource_manager_stage3_settings,
            resource_manager::resource_manager_stage3_targets,
            resource_manager::resource_manager_stage3_slice_classification_list,
            resource_manager::resource_manager_stage3_slice_classification_set,
            resource_manager::resource_manager_stage3_ocr_capabilities,
            resource_stage3_classification_runtime::resource_manager_stage3_classification_list,
            resource_stage3_classification_runtime::resource_manager_stage3_classification_canvas,
            resource_stage3_classification_runtime::resource_manager_stage3_classification_design_start,
            resource_stage3_classification_runtime::resource_manager_stage3_classification_design_status,
            resource_stage3_classification_runtime::resource_manager_stage3_classification_delete,
            resource_stage3_knowledge_runtime::resource_manager_stage3_knowledge_batch_start,
            resource_manager::resource_manager_external_index_catalog,
            resource_manager::resource_manager_external_index_load,
            resource_manager::resource_manager_external_index_import,
            resource_manager::resource_manager_external_logic_package_move,
            resource_manager::resource_manager_external_v2_list,
            resource_manager::resource_manager_external_v2_rebuild,
            resource_manager::resource_manager_external_v2_get_detail,
            resource_manager::resource_manager_external_v2_import,
            resource_manager::resource_manager_external_v2_merge,
            resource_manager::resource_manager_external_v2_split,
            resource_manager::resource_manager_external_v2_delete,
            resource_manager::resource_manager_external_v2_create_web_page,
            resource_manager::resource_manager_external_v2_probe_web_page,
            resource_manager::resource_manager_external_v2_browser_detect,
            resource_manager::resource_manager_external_v2_browser_import_bookmarks,
            resource_manager::resource_manager_external_v2_browser_capture_active_tab,
            resource_manager::resource_manager_external_v2_import_sources,
            resource_manager::resource_manager_external_v2_cover_cache_clean,
            resource_manager::resource_manager_external_v2_prepare_launch,
            resource_manager::resource_manager_external_v2_launch,
            resource_manager::resource_manager_external_v2_launch_component,
            resource_manager::resource_manager_external_v2_component_play,
            resource_manager::resource_manager_external_v2_danmaku_fetch,
            resource_manager::resource_manager_local_detail_get,
            resource_manager::resource_manager_local_item_user_metadata_update,
            resource_manager::resource_manager_local_use_prepare,
            resource_manager::resource_manager_local_source_write,
            resource_use::resource_manager_use_prepare,
            resource_use::resource_manager_use_component_projection,
            resource_use::resource_manager_use_commit,
            resource_use::resource_manager_use_module_open_result,
            resource_use::media::resource_manager_use_module_media_open,
            resource_use::media::resource_manager_use_module_media_release,
            resource_use::resource_manager_use_module_references_release,
            resource_use::resource_manager_use_cancel,
            resource_use::resource_manager_use_status,
            video_danmaku_fetch,
            resource_manager::resource_manager_external_v2_catalog,
            resource_manager::resource_manager_external_v2_search,
            resource_manager::resource_manager_external_v2_login_start,
            resource_manager::resource_manager_external_v2_login_poll,
            resource_manager::resource_manager_external_v2_login_cancel,
            resource_manager::resource_manager_external_v2_login_status,
            resource_manager::resource_manager_external_v2_login_logout,
            resource_manager::resource_manager_external_v2_update,
            resource_manager::resource_manager_index_read,
            resource_manager::resource_manager_index_artifact_read,
            resource_manager::resource_manager_index_fact_patch,
            resource_manager::resource_manager_obsolete_fields_cleanup,
            resource_manager::resource_manager_index_fact_rerun,
            resource_manager::resource_manager_stage1_structure_load,
            resource_manager::resource_manager_stage1_structure_replace,
            resource_manager::resource_manager_stage1_candidate_reject,
            resource_manager::resource_manager_index_activity_load,
            resource_manager::resource_manager_index_control,
            resource_manager::resource_manager_index_classification_confirm,
            resource_manager::resource_manager_credential_acquire,
            resource_manager::resource_manager_index_scheme_load,
            resource_manager::resource_manager_index_scheme_save,
            resource_manager::resource_manager_execution_binding_load,
            resource_manager::resource_manager_execution_binding_save,
            resource_manager::resource_manager_register_file,
            resource_manager::resource_manager_scan,
            resource_manager::resource_manager_refresh,
            resource_manager::resource_manager_remove_missing,
            resource_manager::resource_manager_invalid_credential_resolve,
            resource_manager::resource_manager_index,
            resource_manager::resource_manager_force_update,
            resource_manager::resource_manager_pipeline_catalog,
            resource_index_authorization_plan,
            resource_index_authorization_confirm,
            resource_text_parse_run,
            desktop_layout_load,
            desktop_layout_save,
            desktop_layout_remove_instance_projection,
            job_list,
            job_control,
            planning::planning_inspect,
            planning::planning_calendar_list,
            planning::planning_items_list,
            planning::planning_item_get,
            planning::planning_task_tree_get,
            planning::planning_item_delete,
            planning::planning_operation_get,
            planning::planning_event_create,
            planning::planning_event_update,
            planning::planning_task_create,
            planning::planning_task_update,
            planning::planning_task_complete,
            planning::planning_archive,
            planning::planning_restore,
            planning::planning_local_time_resolve,
            planning::planning_recurrence_set,
            planning::planning_recurrence_state,
            planning::planning_recurrence_list,
            planning::planning_recurrence_preview,
            planning::planning_occurrence_change,
            planning::planning_schedule_operation_get,
            planning::planning_finance_settings_get,
            planning::planning_finance_settings_update,
            planning::planning_finance_record_create,
            planning::planning_finance_record_update,
            planning::planning_finance_records_list,
            planning::planning_finance_get,
            planning::planning_finance_archive,
            planning::planning_finance_restore,
            planning::planning_finance_budget_create,
            planning::planning_finance_budget_update,
            planning::planning_finance_budgets_list,
            planning::planning_finance_projection,
            planning::planning_finance_categories,
            planning::planning_finance_statistics,
            planning::planning_finance_operation_get,
            capability_registry_snapshot,
            capability_registry_refresh,
            capability_registry_exposure_update,
            capability_registry_save,
            capability_prompt_preview,
            beichen_llm_role_status,
            beichen_activity_snapshot,
            beichen_conversation_live_ready,
            system_resource_snapshot,
            system_job_status::system_job_status_workbench_default_route,
            system_job_status::system_job_status_observe_beichen,
            system_observation::job_status_observe_jobs,
            system_observation::system_job_status_observe_resources,
            system_observation::system_job_status_observe_capability_registry,
            component_catalog,
            component_blank::component_blank_create,
            component_blank::component_blank_info,
            component_activation_list,
            component_activation_set,
            inspiration_owner::inspiration_session,
            component_llm_workbench::inspiration_task_admission,
            component_llm_workbench::inspiration_task_submit,
            component_local_realm::component_local_surface_open,
            component_local_realm::component_local_surface_layout,
            component_local_realm::component_local_surface_hide,
            component_local_realm::component_local_surface_focus,
            component_local_realm::component_local_realm_reply,
            component_local_realm::component_local_realm_notify,
            component_instance_create,
            component_instance_list,
            component_instance_metadata_update,
            component_instance_control,
            component_instance_status_get,
            component_instance_status_publish,
            component_content_get,
            component_content_publish,
            component_content_patch_reject,
            component_user_data_list,
            component_user_data_read,
            component_user_data_atomic_replace,
            component_user_data_delete,
            component_llm_workbench_task_submit,
            component_llm_workbench_task_get,
            component_llm_workbench_delivered_image_read,
            component_llm_workbench_task_list,
            component_llm_workbench_task_cancel,
            component_llm_workbench_terminal_report_pull,
            component_llm_workbench_terminal_report_ack,
            component_llm_workbench::component_llm_workbench_private_tools_prepare,
            component_llm_workbench::component_llm_workbench_private_task_submit,
            private_tool_runtime::private_tool_host_status,
            private_tool_runtime::private_tool_host_claim,
            private_tool_runtime::private_tool_host_result,
            private_tool_runtime::private_tool_host_measurement,
            private_tool_runtime::private_tool_host_resource,
            private_tool_runtime::private_tool_host_worker_module,
            private_tool_runtime::private_tool_host_module_readonly_execution,
            private_tool_runtime::private_tool_host_release_unused,
            private_tool_runtime::private_tool_host_prepare_recover,
            private_tool_runtime::owner::private_tool_owner_status,
            private_tool_runtime::owner::private_tool_owner_task,
            private_tool_runtime::owner::private_tool_owner_resource,
            private_tool_runtime::owner::private_tool_owner_consume,
            private_tool_runtime::owner::private_tool_owner_finish,
            component_file_picker_prepare_asset_reference,
            component_instance_command_pull,
            component_instance_command_ack,
            component_view_activate,
            component_view_release,
            diagnostics::yichen_diagnostics_append,
            diagnostics::yichen_diagnostics_recent,
            diagnostics::yichen_support_logs_open,
            runtime_mode_status,
            runtime_mode_change,
            server_initialization_readiness,
            server_initialization_start,
            interconnect_network_settings_status,
            interconnect_network_settings_update,
            windows_firewall_status,
            windows_firewall_set_service_enabled,
            workspace_interconnect_snapshot,
            workspace_interconnect_debug_export,
            workspace_interconnect_join,
            workspace_server_account_register,
            workspace_server_account_login,
            workspace_server_account_manage,
            workspace_server_authorization_manage,
            server_control_account_password_reset,
            server_control_set_listener_capacity,
            workspace_interconnect_prepare_server_join,
            workspace_interconnect_reconnect,
            workspace_interconnect_get_target_locator,
            workspace_interconnect_set_target_locator,
            personal_conversation_invoke,
            workspace_activate,
            workspace_interconnect_forget,
            workspace_interconnect_set_local_alias,
            workspace_interconnect_set_personal_hosting,
            workspace_interconnect_set_personal_beichen,
            workspace_interconnect_set_personal_join_password,
            workspace_interconnect_disable_personal_join_password,
            personal_device_trust_snapshot,
            personal_device_application_approve,
            personal_device_application_reject,
            personal_trusted_device_revoke,
            server_control_snapshot,
            server_authorization_manage,
            standard_tasks::standard_task_list,
            standard_tasks::standard_task_get,
            standard_tasks::standard_task_control,
            standard_tasks::standard_task_report,
            local_file_commands::local_files_roots,
            local_file_commands::local_files_known_roots,
            local_file_commands::local_files_enter_root,
            local_file_commands::local_files_list,
            local_file_commands::local_files_qualify,
            local_file_commands::local_files_shortcut_lookup,
            local_file_commands::local_files_read_preview,
            local_file_commands::local_files_mutate,
            local_file_commands::local_files_lookup_effect,
            local_file_commands::local_files_lookup_move_acceptance,
            local_file_commands::recycle::local_files_recycle_list,
            local_file_commands::recycle::local_files_recycle_restore,
            local_file_commands::recycle::local_files_recycle_restore_original,
            local_file_commands::recycle::local_files_recycle_purge,
            local_file_commands::recycle::local_files_recycle_purge_lookup,
            local_file_commands::recycle::local_files_recycle_purge_cancel,
            local_file_commands::local_files_register_directory_binding,
            local_file_commands::local_files_lookup_directory_binding,
            local_file_commands::local_files_publish_directory,
            local_file_commands::local_files_lookup_directory_publication,
            local_file_commands::local_files_directory_targets,
            local_file_commands::local_files_enter_published_directory,
            local_file_commands::local_files_publish_root,
            local_file_commands::local_files_lookup_root_publication,
            local_file_commands::local_files_pending_publications,
            local_file_commands::local_files_set_directory_sharing,
            local_file_commands::local_files_lookup_directory_sharing,
            local_file_commands::local_files_view_open,
            local_file_commands::local_files_view_home,
            local_file_commands::local_files_window_close,
            local_file_commands::workspace_local_files_window_close,
            local_file_commands::local_files_shortcuts,
            local_file_commands::local_files_shortcut_save,
            local_file_commands::local_files_shortcut_delete,
            local_file_commands::local_files_shortcut_open,
            local_file_commands::local_files_view_replace,
            local_file_commands::local_files_view_close,
            local_file_commands::local_files_view_refresh,
            local_file_commands::local_files_view_fork,
            local_file_commands::local_files_view_navigate,
            local_file_commands::local_files_view_navigate_display,
            local_file_commands::local_files_view_parent,
            local_file_commands::local_files_enter_published_entry,
            server_control_health_refresh,
            server_control_repair,
            server_control_forum_snapshot,
            server_control_create_forum_board,
            server_control_create_forum_tag,
            server_control_merge_forum_board,
            server_control_set_forum_board_roles,
            server_control_review_application,
            server_control_set_registration_policy,
            server_control_set_roles,
            server_control_set_member_role,
            server_control_set_member_profile,
            server_control_set_profile,
            workspace_interconnect_set_personal_name,
            server_control_set_member_status,
            server_control_revoke_member_device,
            server_control_set_content_availability,
            server_control_set_listener_enabled,
            server_control_set_pdi_exposure,
            server_control_join_password_set,
            server_control_disable_join_password,
            workspace_list,
            workspace_switch,
            workspace_page,
            server_local_workspace_page,
            server_local_capability_invoke,
            server_local_resource_invoke,
            workspace_remote_capability_invoke,
            workspace_pixel_room_map_binding_read,
            workspace_pixel_room_map_write_part,
            personal_pixel_room::personal_pixel_room_invoke,
            personal_pixel_room::pixel_ai_avatar_read,
            personal_pixel_room::pixel_ai_avatar_select,
            workspace_remote_resource_invoke,
            workspace_transfer_queue,
            workspace_transfer_query,
            workspace_transfer_cancel_download,
            workspace_transfer_upload,
            workspace_transfer_download,
            mod_store_pending_list,
            mod_store_installation_runtime::mod_store_runtime_review_capture,
            mod_store_installation_runtime::mod_store_runtime_review_list,
            mod_store_installation_runtime::mod_store_runtime_review_prepare,
            mod_store_installation_runtime::mod_store_runtime_review_submit,
            mod_store_installation_runtime::mod_store_runtime_review_get,
            mod_store_installation_runtime::mod_store_runtime_review_persist,
            mod_store_installation_runtime::mod_store_runtime_review_release_unsubmitted,
            mod_store_installation_runtime::mod_store_runtime_review_finish_unsuccessful,
            mod_store_installation_runtime::mod_store_runtime_import_zip,
            mod_store_installation_runtime::distribution::mod_store_distribution_import,
            mod_store_installation_runtime::distribution::mod_store_distribution_export,
            mod_store_installation_runtime::mod_store_runtime_preview_conversation_plugin,
            mod_store_owned_archive::mod_store_owned_archive_status,
            mod_store_owned_archive::mod_store_owned_archive_deliver,
            mod_store_installation_runtime::mod_store_owned_archive_import_zip,
            mod_store_installation_runtime::mod_store_runtime_saved_reviews,
            mod_store_installation_runtime::mod_store_runtime_review_material,
            mod_store_installation_runtime::mod_store_runtime_confirm_local,
            mod_store_installation_runtime::mod_store_runtime_activate_confirmed,
            mod_store_handbook_list,
            mod_store_install_plan_draft,
            mod_store_repository_package_list,
            mod_store_repository_package_download,
            mod_store_official_repository_health,
            browser_snapshot,
            browser::chat_scoped::chat_browser_action,
            browser_create,
            browser_restore,
            browser_navigate,
            browser_refresh,
            browser_close,
            browser_end_controlled_instance,
            browser_popup_blocked,
            browser_execution_reconcile,
            browser_surface_sync,
            browser_surface_release,
            browser_surface_unload,
            browser_service_site_policy_snapshot,
            browser_service_site_policy_set,
            browser_service_site_policy_delete,
            beichen_conversation_attachment_stage,
            remote_human_display_cache_list,
            remote_human_display_cache_read,
            remote_human_display_cache_write,
            remote_human_display_cache_drop,
            beichen_conversation_file_prepare,
            beichen_conversation_file_download,
            conversation_sticker_commands::conversation_sticker_query,
            conversation_sticker_commands::conversation_sticker_import,
            conversation_sticker_commands::conversation_sticker_update,
            conversation_sticker_commands::conversation_sticker_delete,
            conversation_sticker_commands::conversation_sticker_stage,
            conversation_sticker_commands::conversation_sticker_preview_open,
            beichen_conversation_screen_capture_stage,
            vision_poll::beichen_vision_control_poll_send,
            vision_poll::beichen_vision_control_poll_admission,
            beichen_vision_control_cache_capture,
            beichen_vision_control_targets_list,
            beichen_vision_control_target_validate,
            agent_bridge::beichen_vision_session_apply,
            agent_bridge::beichen_vision_session_status,
            agent_bridge::beichen_vision_session_stop,
            agent_bridge::beichen_vision_session_set_input_authorized,
            agent_bridge::beichen_vision_session_exit_input,
            beichen_conversation_voice_stage,
            voice_wake::speech_wake_probe,
            voice_wake::speech_wake_start,
            voice_wake::speech_wake_poll,
            voice_wake::speech_wake_stop,
            voice_wake::speech_wake_cue_generate,
            beichen_conversation_attachment_save_as,
            conversation_desktop_targets::beichen_conversation_attachment_read_text,
            conversation_desktop_targets::beichen_conversation_message_preview_open,
            conversation_desktop_targets::beichen_conversation_attachment_desktop,
            conversation_desktop_targets::conversation_framework_attachment_desktop,
            conversation_desktop_targets::conversation_open_external_url,
            private_composer::desktop_private_composer,
            beichen_conversation_attachment_discard,
            beichen_conversation_attachment_favorite,
            beichen_conversation_attachment_preview_open,
            interconnect_runtime::conversation_media_native::beichen_conversation_media_preview_open,
            interconnect_runtime::conversation_media_native::beichen_conversation_image_prepare,
            conversation_attachment_ingress::conversation_clipboard_image_prepare,
            interconnect_runtime::conversation_media_native::beichen_conversation_file_preview_open,
            beichen_conversation_attachment_preview_release,
            beichen_conversation_send,
            beichen_conversation_cancel,
            beichen_visible_text::beichen_visible_text_subscribe,
            beichen_visible_text::beichen_visible_text_read,
            beichen_visible_text::beichen_visible_text_unsubscribe,
            beichen_conversation_terminal_pull_ipc => "beichen_conversation_terminal_pull",
            beichen_conversation_terminal_ack,
            beichen_conversation_history_list,
            beichen_conversation_history_messages,
            browser_service::public_read::beichen_conversation_citations,
            beichen_conversation_sessions::beichen_conversation_session_list,
            beichen_conversation_sessions::beichen_conversation_session_create,
            beichen_conversation_sessions::beichen_conversation_session_rename,
            beichen_conversation_sessions::beichen_conversation_session_close,
            beichen_frontend_embed_info,
            standard_guidance::standard_guidance_read,
            beichen_runtime_status_ipc => "beichen_runtime_status",
            beichen_repair_channel_control,
            beichen_terminal_snapshot,
            beichen_active_subagents,
            llm_workbench_control_snapshot,
            llm_workbench_control_apply,
            llm_workbench_provider_management_snapshot,
            llm_workbench_provider_management_test,
            llm_workbench_provider_management_apply,
            llm_workbench_managed_catalog_snapshot,
            workbench_settings_commands::llm_workbench_channel_cache_status,
            workbench_settings_commands::llm_workbench_channel_cache_refresh,
            workbench_settings_commands::llm_workbench_child_model_notes_get,
            workbench_settings_commands::llm_workbench_child_model_notes_set,
            workbench_settings_commands::beichen_channels_snapshot,
            workbench_settings_commands::beichen_channels_apply,
            workbench_settings_commands::beichen_channels_test,
            workbench_settings_commands::beichen_search_channels_snapshot,
            workbench_settings_commands::beichen_search_channels_apply,
            conversation_workbench::conversation_framework_project_directory_select,
            conversation_workbench::conversation_framework_project_directory_update,
            conversation_workbench::conversation_framework_project_list,
            conversation_workbench::conversation_framework_project_create,
            conversation_workbench::conversation_framework_project_rename,
            conversation_workbench::conversation_framework_project_delete,
            conversation_workbench::conversation_framework_project_usage,
            conversation_workbench::conversation_framework_project_plugin_view,
            conversation_workbench::conversation_framework_project_plugin_create,
            conversation_workbench::conversation_framework_project_plugin_convert,
            conversation_workbench::conversation_framework_project_plugin_update,
            conversation_workbench::conversation_framework_project_plugin_release,
            conversation_workbench::conversation_framework_project_plugin_delete,
            conversation_workbench::conversation_framework_project_plugin_receipt,
            conversation_workbench::conversation_framework_project_plugin_skill_limit_get,
            conversation_workbench::conversation_framework_project_plugin_skill_limit_set,
            conversation_workbench::conversation_framework_project_plugin_skill_add,
            conversation_workbench::conversation_framework_project_plugin_skill_remove,
            conversation_workbench::conversation_framework_project_plugin_skill_receipt,
            conversation_workbench::conversation_framework_project_plugin_pages_list,
            conversation_workbench::conversation_framework_project_plugin_pages_preview,
            conversation_workbench::conversation_framework_project_plugin_pages_commit,
            conversation_workbench::conversation_framework_project_plugin_pages_reorder,
            conversation_workbench::conversation_framework_project_plugin_pages_remove,
            conversation_project_pages::conversation_project_page_open,
            conversation_project_pages::conversation_project_page_layout,
            conversation_project_pages::conversation_project_page_close,
            conversation_project_pages::conversation_project_page_focus,
            conversation_workbench::conversation_framework_project_plugin_archive_preview_export,
            conversation_workbench::conversation_framework_project_plugin_archive_export,
            conversation_workbench::conversation_framework_project_plugin_archive_preview_import,
            conversation_workbench::conversation_framework_project_plugin_archive_import,
            conversation_workbench::conversation_framework_project_plugin_archive_inspect_skill,
            conversation_workbench::conversation_framework_schedule_list,
            conversation_workbench::conversation_framework_schedule_get,
            conversation_workbench::conversation_framework_schedule_create,
            conversation_workbench::conversation_framework_schedule_update,
            conversation_workbench::conversation_framework_schedule_set_enabled,
            conversation_workbench::conversation_framework_schedule_remove,
            conversation_workbench::conversation_framework_session_list,
            conversation_workbench::conversation_framework_session_link_copy,
            conversation_workbench::conversation_framework_session_link_resolve,
            conversation_workbench::conversation_framework_session_sidebar,
            conversation_workbench::conversation_framework_session_history_read,
            conversation_workbench::conversation_framework_citations_list,
            conversation_workbench::conversation_framework_design_list,
            conversation_workbench::conversation_framework_design_create,
            conversation_workbench::conversation_framework_design_view,
            conversation_workbench::conversation_framework_design_select,
            conversation_workbench::conversation_framework_design_session,
            conversation_workbench::conversation_framework_design_sessions_list,
            conversation_workbench::conversation_framework_design_sessions_create,
            conversation_workbench::conversation_framework_design_settings_get,
            conversation_workbench::conversation_framework_design_settings_save,
            conversation_workbench::conversation_framework_design_materials_list,
            conversation_workbench::conversation_framework_design_materials_select,
            conversation_workbench::conversation_framework_design_materials_remove,
            conversation_workbench::conversation_framework_design_materials_read,
            conversation_workbench::conversation_framework_session_create,
            conversation_workbench::conversation_framework_session_branch,
            conversation_workbench::conversation_framework_session_rename,
            conversation_workbench::conversation_framework_session_delete,
            conversation_workbench::conversation_framework_session_policy_update,
            conversation_workbench::conversation_framework_mutation_receipt,
            conversation_workbench::conversation_framework_approval_resolve,
            conversation_workbench::conversation_framework_agent_view,
            conversation_workbench::conversation_framework_plugin_list,
            conversation_workbench::conversation_framework_sequence_preferences_get,
            conversation_workbench::conversation_framework_sequence_preferences_set,
            conversation_workbench::conversation_framework_compaction_preferences_get,
            conversation_workbench::conversation_framework_compaction_preferences_set,
            conversation_workbench::conversation_framework_permissions_get,
            conversation_workbench::conversation_framework_permissions_set,
            conversation_workbench::conversation_framework_permissions_defaults,
            conversation_workbench::conversation_framework_session_directories_list,
            conversation_workbench::conversation_framework_session_directories_revoke,
            conversation_workbench::conversation_framework_plugin_import_preview,
            conversation_workbench::conversation_framework_plugin_builtin_preview,
            conversation_workbench::conversation_framework_plugin_create_generic,
            conversation_workbench::conversation_framework_plugin_environment_get,
            conversation_workbench::conversation_framework_plugin_environment_update,
            conversation_workbench::conversation_framework_plugin_import_commit,
            conversation_workbench::conversation_framework_plugin_upgrade_commit,
            conversation_workbench::conversation_framework_plugin_enable,
            conversation_workbench::conversation_framework_plugin_remove,
            conversation_workbench::conversation_framework_plugin_page,
            conversation_workbench::conversation_framework_plugin_interactive_open,
            conversation_workbench::conversation_framework_plugin_interactive_update,
            conversation_workbench::conversation_framework_plugin_interactive_session,
            conversation_workbench::conversation_framework_plugin_interactive_close,
            conversation_workbench::conversation_framework_plugin_component_open,
            conversation_workbench::conversation_framework_plugin_component_check,
            conversation_workbench::conversation_framework_plugin_component_close,
            conversation_workbench::conversation_framework_plugin_selection_read,
            conversation_workbench::conversation_framework_plugin_selection_update,
            conversation_workbench::conversation_framework_plugin_mutation_receipt,
            conversation_workbench::conversation_framework_plugin_mcp_list,
            conversation_workbench::conversation_framework_plugin_mcp_probe,
            conversation_workbench::conversation_framework_plugin_mcp_commit,
            conversation_workbench::conversation_framework_plugin_mcp_revoke,
            conversation_workbench::conversation_framework_attachment_select,
            conversation_workbench::conversation_framework_attachment_add,
            conversation_workbench::conversation_framework_attachment_list,
            conversation_workbench::conversation_framework_attachment_remove,
            conversation_workbench::conversation_framework_attachment_preview,
            conversation_workbench::conversation_framework_attachment_visual_preview,
            conversation_workbench::conversation_framework_presentation_read,
            conversation_workbench::conversation_framework_presentation_ack,
            conversation_workbench::conversation_framework_presentation_close,
            conversation_workbench::conversation_framework_engineering_backups_list,
            conversation_workbench::conversation_framework_engineering_backup_export,
            conversation_workbench::conversation_framework_engineering_originals_list,
            conversation_workbench::conversation_framework_engineering_original_reveal,
            conversation_workbench::conversation_framework_engineering_original_open,
            conversation_workbench::conversation_framework_engineering_command_status,
            conversation_workbench::llm_interactive_model_options,
            conversation_workbench::llm_interactive_turn_start,
            conversation_workbench::llm_interactive_turn_queue,
            conversation_workbench::llm_interactive_turn_steer,
            conversation_workbench::llm_interactive_turn_interrupt,
            conversation_workbench::llm_interactive_voice_status,
            conversation_workbench::llm_interactive_queue_list,
            conversation_workbench::llm_interactive_queue_receipt,
            conversation_workbench::llm_interactive_context_compact,
            conversation_workbench::llm_interactive_context_receipt,
            conversation_workbench::llm_interactive_queue_update,
            conversation_workbench::llm_interactive_queue_remove,
            conversation_workbench::llm_interactive_queue_reorder,
            conversation_workbench::llm_interactive_queue_start,
            conversation_workbench::llm_interactive_voice_stage_chunk,
            conversation_workbench::llm_interactive_voice_transcribe,
            conversation_workbench::llm_interactive_voice_discard,
            conversation_workbench::llm_interactive_voice_speak,
            conversation_workbench::llm_interactive_voice_settings_get,
            conversation_workbench::llm_interactive_voice_settings_set,
            conversation_workbench::llm_interactive_events_read,
            llm_workbench_web_management_snapshot,
            llm_workbench_web_management_apply,
            llm_workbench_ocr_settings_get,
            llm_workbench_ocr_settings_update,
            llm_workbench_ocr_default,
            llm_workbench_ocr_catalog,
            llm_workbench_ocr_policy_update,
            llm_workbench_task_list,
            llm_workbench_task_get,
            llm_workbench_task_transcript,
            beichen_restart,
            desktop_autostart_status,
            desktop_autostart_change,
            desktop_close_preference_status,
            desktop_close_preference_change,
            desktop_close_decide,
            desktop_exit_plan,
            system_job_status::system_job_status_activity_snapshot,
            desktop_exit_confirm,
            live2d::live2d_lifecycle_begin,
            live2d::live2d_window_apply,
            live2d::live2d_bubbles_apply,
            live2d::live2d_bubbles_close,
            live2d::live2d_window_close,
            live2d::live2d_window_start_drag,
            live2d::live2d_window_set_position,
            live2d::live2d_window_set_input_region,
            live2d::live2d_visible_window_rects,
            live2d::live2d_surface_set_geometry,
            live2d::live2d_window_reset_position,
            live2d::live2d_surface_geometry,
            live2d::live2d_bubbles_geometry,
            live2d::live2d_surface_hide,
            live2d::live2d_bubbles_edit,
            live2d::live2d_window_control,
            live2d::live2d_window_ready,
            vrm3d::ai_avatar_vrm3d_start,
            vrm3d::ai_avatar_vrm3d_stop,
            vrm3d::ai_avatar_vrm3d_force_stop,
            vrm3d::ai_avatar_vrm3d_action,
            vrm3d::ai_avatar_vrm3d_mouth,
            vrm3d::ai_avatar_vrm3d_status,
            ai_avatar_model_library::ai_avatar_model_library_status,
            ai_avatar_model_library::ai_avatar_model_directory_open,
            ai_avatar_model_library::ai_avatar_model_library_refresh,
            ai_avatar_model_library::ai_avatar_model_runtime_resolve
        ]);

    #[cfg(all(feature = "browser-service-real-e2e", windows))]
    if browser_service::real_e2e::requested() {
        let app = builder
            .build(tauri_context)
            .expect("failed to build YiChen browser real-E2E shell");
        let mut started = false;
        app.run(move |app_handle, event| {
            if !started && matches!(event, tauri::RunEvent::Ready) {
                started = true;
                browser_service::real_e2e::start(app_handle.clone());
            }
        });
        clear_component_event_target(&component_event_cleanup);
        return;
    }

    let result = builder.run(tauri_context);
    clear_component_event_target(&component_event_cleanup);
    result.expect("failed to run YiChen desktop shell");
}

fn clear_component_event_target(target: &std::sync::Mutex<Option<AppHandle>>) {
    let app = target
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    // Release the app after unlocking: state retirement may notify this target.
    drop(app);
}

const LOCAL_TEST_INSTANCE_IDENTIFIER_PREFIX: &str = "io.yichen.desktop.localtest.";

fn requested_local_test_instance_identifier() -> Result<Option<String>, &'static str> {
    let Some(identifier) = std::env::var_os("YICHEN_LOCAL_TEST_INSTANCE_IDENTIFIER") else {
        return Ok(None);
    };
    let identifier = identifier
        .into_string()
        .map_err(|_| "identifier_not_utf8")?;
    let Some(suffix) = identifier.strip_prefix(LOCAL_TEST_INSTANCE_IDENTIFIER_PREFIX) else {
        return Err("identifier_prefix_invalid");
    };
    if suffix.len() != 16
        || !suffix
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err("identifier_suffix_invalid");
    }
    Ok(Some(identifier))
}
