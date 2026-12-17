// ts-rs generates decimal repr parsing with `from_str_radix`; the call is in
// derive output and cannot be rewritten in this crate.
#![cfg_attr(feature = "typescript", allow(clippy::from_str_radix_10))]

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::resource_index_pipeline::{
    RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS, RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES,
    RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID, RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION,
    RESOURCE_INDEX_PIPELINE_MAX_PIPELINES, RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
    RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH, RESOURCE_INDEX_PIPELINE_PROFILE_STUDY,
    RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS, ResourceIndexClassificationDefinition,
    ResourceIndexPipelineBatchSnapshot, ResourceIndexPipelineCategory,
    ResourceIndexPipelineFieldContract, default_resource_index_classification_definitions,
    validate_resource_index_classification_definitions, validate_resource_index_max_output_tokens,
    validate_resource_stage1_task_timeout_seconds,
};
use crate::resource_index_prompt::{
    RESOURCE_INDEX_PROMPT_CATALOG_MAX_TEMPLATES, ResourceIndexPromptCatalog,
    ResourceIndexPromptStagePreview, ResourceIndexPromptTemplateEdit,
    default_resource_index_prompt_catalog,
};
use crate::resource_index_stage::{
    RESOURCE_INDEX_FACT_MAX_ITEMS, ResourceIndexFactKey, ResourceIndexGeneratedFactValue,
    ResourceIndexHumanFactOverride, ResourceIndexScriptFactValue, ResourceIndexStageExecutionMode,
    ResourceIndexStageState,
};
use crate::resource_stage1_prompt::{
    ResourceStage1DirectPromptCatalog, ResourceStage1DirectPromptTemplateEdit,
    default_resource_stage1_direct_prompt_catalog,
};
use crate::resource_stage1_workflow::Stage1WorkflowPresentation;
use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, ExternalIndexV2ModuleStatus, LlmToolboxOperation, LlmToolboxRoute,
    LlmToolboxRouteCatalogSnapshot, LlmToolboxSubmitRequest, ResourceBoundaryEntryKind,
    ResourceBoundaryKind, ResourceIndexArtifactDocument, ResourceIndexArtifactOrphan,
    ResourceIndexArtifactRef, ResourceIndexFactReplacementTarget,
    validate_resource_index_artifact_associations,
};

pub const RESOURCE_INDEX_DOCUMENT_SCHEMA_ID: &str = "yichen.resource_index_document";
pub const RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION: u16 = 2;
pub const RESOURCE_MANAGER_MAX_ITEMS: usize = 16_384;
pub const RESOURCE_MANAGER_MAX_ITEM_SUMMARY: usize = 32;
pub const RESOURCE_MANAGER_MAX_KEYWORDS: usize = 64;
pub const RESOURCE_MANAGER_MAX_TAGS: usize = 128;
pub const RESOURCE_MANAGER_MAX_EXTERNAL_REFERENCES: usize = 128;
pub const RESOURCE_MANAGER_MAX_PIPELINE_FIELDS: usize = 512;
pub const RESOURCE_MANAGER_MAX_FORCE_SELECTIONS: usize = 512;
pub const RESOURCE_MANAGER_MAX_REMOVE_SELECTIONS: usize = 512;
pub const RESOURCE_MANAGER_MAX_FORCE_PROMPT_BYTES: usize = 8_192;
pub const RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS: u32 = 3;
pub const RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS: u32 = 4;
pub const RESOURCE_MANAGER_INDEX_LOGICAL_LLM_MAX_CALLS: u32 = 3;
pub const RESOURCE_MANAGER_INDEX_LEGACY_LOGICAL_LLM_MAX_CALLS: u32 = 4;
pub const RESOURCE_MANAGER_INDEX_INVOCATION_CONTEXT_MAX_BYTES: usize = 262_144;
pub const RESOURCE_MANAGER_INDEX_STAGED_EXECUTION_CONTEXT_SCHEMA_ID: &str =
    "yichen.resource_staged_execution_envelope";
pub const RESOURCE_MANAGER_INDEX_STAGED_EXECUTION_CONTEXT_MAX_BYTES: usize =
    RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES + 5 * 1_048_576;
pub const RESOURCE_MANAGER_INDEX_ACTIVITY_MAX_TERMINAL_BATCHES: u32 = 64;
pub const RESOURCE_MANAGER_INDEX_PROGRESS_BASIS_POINTS: u32 = 10_000;
pub const RESOURCE_MANAGER_INDEX_MAX_PROGRESS_STEPS: u32 = 4_096;
pub const RESOURCE_MANAGER_INDEX_MAX_PENDING_CONFIRMATIONS: usize = 32;
pub const RESOURCE_MANAGER_INDEX_ACTIVITY_CONFIRMATION_WINDOW: usize = 4;
/// Maximum number of per-item progress rows carried by one high-frequency
/// activity snapshot. The total count is projected separately so the UI can
/// disclose truncation without pulling the complete run payload.
pub const RESOURCE_MANAGER_INDEX_ACTIVITY_ITEM_WINDOW: usize = 512;
pub const RESOURCE_INDEX_SCHEME_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_INDEX_SCHEME_MAX_CUSTOM_FIELDS: usize = 64;
pub const RESOURCE_INDEX_SCHEME_MAX_OPTIONS: usize = 64;
pub const RESOURCE_INDEX_SCHEME_MAX_LIST_VALUES: usize = 64;
pub const RESOURCE_INDEX_SCHEME_MAX_REVIEW_ACKNOWLEDGEMENTS: usize = 4_096;
pub const RESOURCE_INDEX_EXECUTION_TARGET_ID: &str =
    "temporary.direct_index/semantic-index-route-group";
pub const RESOURCE_INDEX_EXECUTION_PIPELINE_ID: &str = "temporary.direct_index";
pub const RESOURCE_INDEX_EXECUTION_ROUTE_GROUP_ID: &str = "semantic-index-route-group";
pub const RESOURCE_INDEX_EXECUTION_DEFINITION_VERSION: u64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export, repr(enum)))]
#[repr(u8)]
pub enum ResourceManagerIndexStatus {
    Unindexed = 0,
    Indexing = 1,
    Indexed = 2,
    UpdatePending = 3,
    Updating = 4,
    Failed = 5,
    Unavailable = 6,
    WaitingForChannel = 7,
}

impl ResourceManagerIndexStatus {
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }
}

impl TryFrom<u8> for ResourceManagerIndexStatus {
    type Error = ();

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Unindexed),
            1 => Ok(Self::Indexing),
            2 => Ok(Self::Indexed),
            3 => Ok(Self::UpdatePending),
            4 => Ok(Self::Updating),
            5 => Ok(Self::Failed),
            6 => Ok(Self::Unavailable),
            7 => Ok(Self::WaitingForChannel),
            _ => Err(()),
        }
    }
}

impl Serialize for ResourceManagerIndexStatus {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u8(self.code())
    }
}

impl<'de> Deserialize<'de> for ResourceManagerIndexStatus {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let code = u8::deserialize(deserializer)?;
        Self::try_from(code).map_err(|()| {
            serde::de::Error::custom("resource manager index status must be between 0 and 7")
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerDialogStatus {
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerSnapshotKind {
    Discovery,
    KnownCredentialRefresh,
    CatalogRestore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerSourceIssue {
    CredentialMissing,
    ContainerMissing,
    /// Historical catch-all retained for older catalog snapshots.
    CredentialInvalid,
    CredentialEmpty,
    CredentialNotRecognized,
    CredentialArchiveTooLarge,
    CredentialArchiveInvalid,
    CredentialChecksumMismatch,
    CredentialContentInvalid,
    CredentialVersionUnsupported,
    SourceUnreadable,
}

impl ResourceManagerSourceIssue {
    #[must_use]
    pub const fn is_missing(self) -> bool {
        matches!(self, Self::CredentialMissing | Self::ContainerMissing)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerFactCompleteness {
    Complete,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerIndexRunStatus {
    Queued,
    Running,
    WaitingForChannel,
    Completed,
    Failed,
    Cancelled,
}

/// Durable batch-level operator control. Run status remains the factual work
/// state; this state gates whether a worker may claim, resume, or publish it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerIndexControlState {
    #[default]
    Active,
    PauseRequested,
    Paused,
    CancelRequested,
    Cancelled,
    /// A persisted, non-interruptible fence between draft validation and the
    /// atomic credential/catalog commit.
    Committing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerIndexControlAction {
    Pause,
    Resume,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerIndexControlDisposition {
    Applied,
    PendingWorkerCheckpoint,
    AlreadyApplied,
    CommitInProgress,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexControlRequest {
    pub batch_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_control_revision: u64,
    pub action: ResourceManagerIndexControlAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexControlSnapshot {
    pub batch_id: String,
    pub state: ResourceManagerIndexControlState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub last_feedback_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerCredentialAcquireRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerScanRequest {
    pub directory_reference_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerRegisterFileRequest {
    /// Identity-scoped, read-only reference issued by the system file picker.
    pub file_reference_id: String,
    /// Caller-observed source size. The desktop rechecks it before and after
    /// the bounded copy so a changed selection cannot be imported silently.
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_size_bytes: u64,
    pub expected_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerRefreshRequest {
    pub scan_scope_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_generation: u64,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub selections: Option<Vec<ResourceManagerForceUpdateSelection>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerRemoveMissingSelection {
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerRemoveMissingRequest {
    pub scan_scope_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_generation: u64,
    pub selections: Vec<ResourceManagerRemoveMissingSelection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerInvalidCredentialAction {
    Delete,
    ReplaceEmpty,
}

pub const RESOURCE_MANAGER_INVALID_CREDENTIAL_RESOLUTION_SCHEMA_ID: &str =
    "yichen.resource_manager.invalid_credential_resolution";
pub const RESOURCE_MANAGER_INVALID_CREDENTIAL_RESOLUTION_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerCredentialFileStamp {
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub modified_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceManagerInvalidCredentialTargetProjection {
    Delete {
        credential_absolute_path: String,
    },
    ReplaceEmpty {
        credential_absolute_path: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        resource_id: u64,
        package_name: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        credential_revision: u64,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        credential_updated_at_unix_ms: u64,
        archive_sha256: String,
    },
}

/// Stable, replayable intent prepared before any selected credential file is
/// changed. The complete selected catalog record is retained so a restart does
/// not depend on a mutable UI snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerInvalidCredentialResolutionIntent {
    pub schema_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub schema_version: u32,
    pub token: String,
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_record_revision: u64,
    pub action: ResourceManagerInvalidCredentialAction,
    pub source_resource: ResourceManagerResourceInfo,
    pub old_file_stamp: ResourceManagerCredentialFileStamp,
    pub target: ResourceManagerInvalidCredentialTargetProjection,
    pub source_scope: ResourceManagerScanScope,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub prepared_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerInvalidCredentialResolutionStatus {
    Active,
    Completed,
    Conflict,
    FrozenFailed,
    Superseded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerInvalidCredentialResolutionRecord {
    pub owner_id: String,
    pub intent: ResourceManagerInvalidCredentialResolutionIntent,
    pub intent_sha256: String,
    pub status: ResourceManagerInvalidCredentialResolutionStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerInvalidCredentialResolutionReceipt {
    pub owner_id: String,
    pub token: String,
    pub entry_id: String,
    pub action: ResourceManagerInvalidCredentialAction,
    pub intent_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub catalog_generation_before: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub catalog_generation_after: u64,
    pub removed_pending_review_unit_ids: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resolved_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerInvalidCredentialReconcileDisposition {
    FinalizeDb,
    Conflict,
    FreezeFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerInvalidCredentialResolveRequest {
    pub scan_scope_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_generation: u64,
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_record_revision: u64,
    pub action: ResourceManagerInvalidCredentialAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexRequest {
    pub scan_scope_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_generation: u64,
    pub prompt: String,
    /// New interactive requests use the staged engine. The serde fallback is
    /// automatic for older frontends; persisted historical batches have a
    /// separate legacy-compatible default.
    #[serde(default = "default_resource_index_request_execution_mode")]
    pub execution_mode: ResourceIndexStageExecutionMode,
    /// Structure-only batches run only the boundary determination and write
    /// the formal structure directly into the credential; facts run later.
    #[serde(default)]
    pub stage1_structure_only: bool,
    /// Explicit structure maintenance; normal structure admission skips existing items.
    #[serde(default)]
    pub force: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_scheme_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_binding_revision: u64,
    /// Optional package-level admission set. Empty keeps the automatic
    /// whole-scope behavior used by existing callers. Item IDs only narrow the
    /// facts processed inside that package run; they never create item runs or
    /// replace the package's formal structure.
    #[serde(default)]
    pub selections: Vec<ResourceManagerStage1PackageSelection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage1PackageSelection {
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    /// Empty means every formal item in this package. A non-empty list is a
    /// sorted, unique subset processed by the same package Stage 1 flow.
    #[serde(default)]
    pub target_item_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceIndexModelBindingIntent {
    UseDefault,
    Explicit {
        channel_id: String,
        model_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexExecutionTarget {
    pub target_id: String,
    pub pipeline_id: String,
    pub route_group_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub definition_version: u64,
    pub operation: LlmToolboxOperation,
    pub required_capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexExecutionBinding {
    pub target_id: String,
    pub intent: ResourceIndexModelBindingIntent,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexExecutionBindingLoadRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexExecutionBindingLoadResult {
    pub target: ResourceIndexExecutionTarget,
    pub binding: ResourceIndexExecutionBinding,
    pub route_catalog: Option<LlmToolboxRouteCatalogSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexExecutionBindingSaveRequest {
    pub target_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub intent: ResourceIndexModelBindingIntent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexExecutionBindingSaveResult {
    pub binding: ResourceIndexExecutionBinding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexExecutionRouteState {
    /// The dedicated Task port owns model selection and execution policy.
    WorkbenchManaged,
    LegacyUnresolved,
    /// A route selected by the pre-binding indexer and recovered without
    /// inventing a modern binding revision or route-catalog version.
    LegacyFrozen,
    AwaitingCatalog,
    AwaitingDefault,
    AwaitingExplicit,
    Frozen,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexExecutionSnapshot {
    pub target_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub definition_version: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub binding_revision: u64,
    pub binding_intent: ResourceIndexModelBindingIntent,
    pub operation: LlmToolboxOperation,
    pub required_capabilities: Vec<String>,
    pub route_state: ResourceIndexExecutionRouteState,
    pub route_catalog_version: Option<String>,
    pub resolved_route: Option<LlmToolboxRoute>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexCustomFieldFormat {
    Paragraph,
    SingleTerm,
    TermList,
    SingleChoice,
    MultiChoice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexCustomFieldDefinition {
    pub field_id: String,
    pub display_name: String,
    #[serde(default)]
    pub explanation: String,
    pub instructions: String,
    pub format: ResourceIndexCustomFieldFormat,
    pub min_values: u16,
    pub max_values: u16,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexFieldProducer {
    Script,
    Llm,
    NetworkLlm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexSystemFieldDefinition {
    pub field_id: String,
    pub display_name: String,
    pub producer: ResourceIndexFieldProducer,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewAcknowledgement {
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub fact_snapshot_revision: u64,
    /// Item rows already accepted for this exact fact revision. The list is
    /// canonical and may contain only complete containment groups.
    #[serde(default)]
    pub reviewed_item_ids: Vec<String>,
    /// Old acknowledgement records omitted item IDs because they represented
    /// a whole-resource save. Deserialization keeps that meaning, while new
    /// partial saves set this flag only after every current item is covered.
    #[serde(default = "default_review_complete")]
    pub complete: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub reviewed_at_unix_ms: u64,
}

const fn default_review_complete() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexScheme {
    pub schema_version: u16,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[serde(default = "default_resource_index_profile_id")]
    pub profile_id: String,
    #[serde(default = "default_resource_index_max_output_tokens")]
    pub default_max_output_tokens: u32,
    #[serde(default = "default_resource_stage1_task_timeout_seconds")]
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub stage1_task_timeout_seconds: u64,
    /// Authoritative actual prompt templates shown by settings and used by
    /// newly created staged tasks. Historical schemes receive the built-ins.
    #[serde(default = "default_resource_index_prompt_catalog")]
    pub prompt_catalog: ResourceIndexPromptCatalog,
    /// Direct-write A/B/C business templates.  This additive catalog is kept
    /// separate from the legacy staged-index prompt protocol and is frozen by
    /// each Stage 1 direct session before its first Workbench run.
    #[serde(default = "default_resource_stage1_direct_prompt_catalog")]
    pub stage1_direct_prompt_catalog: ResourceStage1DirectPromptCatalog,
    /// Compatibility-only global prompt. New staged tasks leave it empty and
    /// use item-owned guidance plus the prompt catalog.
    pub prompt: String,
    pub custom_fields: Vec<ResourceIndexCustomFieldDefinition>,
    #[serde(default = "default_resource_index_classification_definitions")]
    pub classification_definitions: Vec<ResourceIndexClassificationDefinition>,
    #[serde(default)]
    pub review_acknowledgements: Vec<ResourceIndexReviewAcknowledgement>,
    pub system_fields: Vec<ResourceIndexSystemFieldDefinition>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexSchemeLoadRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexSchemeLoadResult {
    pub scheme: ResourceIndexScheme,
    pub prompt_previews: Vec<ResourceIndexPromptStagePreview>,
    /// Current classification-independent Stage 1 facts shown by settings.
    /// The list is runtime-authored and is not copied into editable scheme data.
    pub stage1_field_contracts: Vec<ResourceIndexPipelineFieldContract>,
    /// Immutable presentation only.  It has no command or editable graph
    /// payload, so settings can visualize the actual direct Stage 1 flow
    /// without gaining an execution path.
    pub stage1_workflow: Stage1WorkflowPresentation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexSchemeSaveRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    #[serde(default = "default_resource_index_profile_id")]
    pub profile_id: String,
    #[serde(default = "default_resource_index_max_output_tokens")]
    pub default_max_output_tokens: u32,
    #[serde(default = "default_resource_stage1_task_timeout_seconds")]
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub stage1_task_timeout_seconds: u64,
    /// Optimistic per-template edits. Protected protocol/schema blocks never
    /// cross this write contract.
    #[serde(default)]
    pub prompt_edits: Vec<ResourceIndexPromptTemplateEdit>,
    /// Optimistic edits for the five Stage 1 business templates.
    /// Tool and schema constraints never cross this user-editable contract.
    #[serde(default)]
    pub stage1_direct_prompt_edits: Vec<ResourceStage1DirectPromptTemplateEdit>,
    /// Restores all five direct Stage 1 business templates through the same
    /// optimistic scheme save. It is mutually exclusive with template edits.
    #[serde(default)]
    pub reset_stage1_direct_prompts: bool,
    pub prompt: String,
    pub custom_fields: Vec<ResourceIndexCustomFieldDefinition>,
    #[serde(default = "default_resource_index_classification_definitions")]
    pub classification_definitions: Vec<ResourceIndexClassificationDefinition>,
    #[serde(default)]
    pub review_acknowledgements: Vec<ResourceIndexReviewAcknowledgement>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexSchemeSaveResult {
    pub scheme: ResourceIndexScheme,
    pub prompt_previews: Vec<ResourceIndexPromptStagePreview>,
    pub stage1_field_contracts: Vec<ResourceIndexPipelineFieldContract>,
    pub stage1_workflow: Stage1WorkflowPresentation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerSourceRef {
    pub relative_ref: String,
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceManagerTechnicalFacet {
    Image {
        width_px: u32,
        height_px: u32,
        bit_depth: Option<u16>,
        color_space: Option<String>,
        has_alpha: Option<bool>,
        frame_count: Option<u32>,
    },
    Audio {
        #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
        duration_ms: Option<u64>,
        container: Option<String>,
        codec: Option<String>,
        sample_rate_hz: Option<u32>,
        bit_depth: Option<u16>,
        channels: Option<u16>,
        #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
        bitrate_bps: Option<u64>,
        lossless: Option<bool>,
    },
    Video {
        #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
        duration_ms: Option<u64>,
        width_px: Option<u32>,
        height_px: Option<u32>,
        container: Option<String>,
        video_codec: Option<String>,
        audio_codec: Option<String>,
        frame_rate_numerator: Option<u32>,
        frame_rate_denominator: Option<u32>,
        #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
        bitrate_bps: Option<u64>,
        hdr: Option<bool>,
    },
    Document {
        format: String,
        page_count: Option<u32>,
        encrypted: Option<bool>,
    },
    Archive {
        format: String,
        #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
        compressed_bytes: Option<u64>,
        #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
        expanded_bytes: Option<u64>,
        #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
        entry_count: Option<u64>,
        encrypted: Option<bool>,
    },
    Software {
        platforms: Vec<String>,
        architectures: Vec<String>,
        version: Option<String>,
        installer_kind: Option<String>,
    },
    Generic {
        namespace: String,
        #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
        data: Value,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerItemLightweightTechnicalFacts {
    pub kind: ResourceBoundaryEntryKind,
    pub file_extension: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub file_size_bytes: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub modified_at_unix_ms: Option<u64>,
    pub direct_child_count: Option<u32>,
    pub probe_version: u16,
    pub source_fingerprint_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerItemScriptFacts {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub total_size_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub modified_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub inspected_at_unix_ms: u64,
    pub detected_formats: Vec<String>,
    pub facets: Vec<ResourceManagerTechnicalFacet>,
    pub completeness: ResourceManagerFactCompleteness,
    /// Stage-one facts collected from OS metadata and one direct directory
    /// enumeration only. Historical records omit this field.
    #[serde(default)]
    pub lightweight_technical: Option<ResourceManagerItemLightweightTechnicalFacts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerExternalReference {
    pub source_kind: String,
    pub label: String,
    pub url: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub observed_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerExternalEvaluation {
    pub source_name: String,
    pub source_url: Option<String>,
    pub score: Option<String>,
    pub short_review: Option<String>,
    pub long_review: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub observed_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceManagerItemNameSemantics {
    pub origin_regions: Vec<String>,
    pub official_original_names: Vec<String>,
    pub chinese_names: Vec<String>,
    pub english_names: Vec<String>,
    pub aliases: Vec<String>,
    pub edition_and_version_labels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceManagerItemLlmSemantics {
    pub names: ResourceManagerItemNameSemantics,
    /// Compatibility input for v1/v2 index documents. New writers derive the
    /// display name from `names` and leave this field empty.
    pub name: Option<String>,
    /// Compatibility input for v1/v2 index documents. New writers use
    /// `names.aliases`.
    pub aliases: Vec<String>,
    pub description: Option<String>,
    pub short_summary: Option<String>,
    pub long_summary: Option<String>,
    pub category: Option<String>,
    pub keywords: Vec<String>,
    pub tags: Vec<String>,
    pub creators: Vec<String>,
    pub series: Option<String>,
    pub languages: Vec<String>,
    pub external_references: Vec<ResourceManagerExternalReference>,
    pub external_evaluations: Vec<ResourceManagerExternalEvaluation>,
    /// Versioned pipeline fields that do not belong to the legacy common
    /// projection. Values retain their node and evidence metadata so adding a
    /// registered field never requires another fixed item-schema branch.
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub pipeline_fields: BTreeMap<String, Value>,
    pub provenance: Option<ResourceManagerSemanticProvenance>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerResourceItem {
    pub item_id: String,
    /// Exact user-visible labels collected at the frozen resource boundary.
    /// New writers persist these labels instead of a concrete descendant file
    /// inventory. Historical records may derive them from `source_refs`.
    #[serde(default)]
    pub source_labels: Vec<String>,
    /// The resource item itself is a file or directory boundary. `None` is
    /// retained only for pre-v3 records that did not persist this distinction.
    #[serde(default)]
    pub boundary_kind: Option<ResourceBoundaryKind>,
    /// Optional one-level containment label shared by sibling resource items,
    /// such as "画集". This is a relationship label, never a local path.
    #[serde(default)]
    pub containing_group: Option<String>,
    /// Optional user-authored guidance for this item only. It is inserted
    /// after the protected prompt rules and never leaks to sibling packages.
    #[serde(default)]
    pub indexing_note: String,
    /// Legacy/runtime source inventory. New durable writes may leave it empty;
    /// item identity is represented by source labels plus containment.
    #[serde(default)]
    pub source_refs: Vec<ResourceManagerSourceRef>,
    pub script_facts: ResourceManagerItemScriptFacts,
    pub llm_semantics: ResourceManagerItemLlmSemantics,
    /// Read-only projection of whether the current formal source revision has
    /// an active knowledge-material head. This is never stored with the item.
    #[serde(default)]
    pub knowledge_indexed: bool,
    /// Read-only projection of whether a validated information publication is
    /// still bound to this item's current Stage 1 source. This is never stored
    /// with the item.
    #[serde(default)]
    pub information_indexed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerItemSummary {
    pub item_id: String,
    pub name: String,
    pub category: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerPackageScriptFacts {
    pub boundary_kind: ResourceBoundaryKind,
    pub primary_entry_ref: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub folder_modified_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub indexed_folder_modified_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub total_size_bytes: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub observed_at_unix_ms: u64,
    pub extractor_id: String,
    pub extractor_version: String,
    pub completeness: ResourceManagerFactCompleteness,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceManagerPackageLlmSemantics {
    pub category: Option<ResourceIndexPipelineCategory>,
    pub keywords: Vec<String>,
    pub short_summary: Option<String>,
    pub long_summary: Option<String>,
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
    pub creators: Vec<String>,
    pub series: Option<String>,
    pub languages: Vec<String>,
    pub external_references: Vec<ResourceManagerExternalReference>,
    pub external_evaluations: Vec<ResourceManagerExternalEvaluation>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub custom_fields: BTreeMap<String, Value>,
    pub provenance: Option<ResourceManagerSemanticProvenance>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerSemanticProvenance {
    pub run_id: String,
    pub producer: String,
    pub model_ref: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generated_at_unix_ms: u64,
}

/// Durable, user-visible execution feedback for the current package-level
/// indexing checkpoint. This records control state only, never partial LLM
/// output or an incomplete index document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceManagerIndexExecution {
    pub attempt_count: u32,
    pub max_attempts: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_retry_at_unix_ms: Option<u64>,
    pub last_feedback_code: Option<String>,
    /// Human-reviewed stages that have reached a terminal save. Values use the
    /// stable stage identifiers "stage1", "stage2", "stage3".
    #[serde(default)]
    pub completed_stages: Vec<String>,
}

impl Default for ResourceManagerIndexExecution {
    fn default() -> Self {
        Self {
            attempt_count: 0,
            max_attempts: RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS,
            next_retry_at_unix_ms: None,
            last_feedback_code: None,
            completed_stages: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerQuotedSourcePreview {
    pub kind: String,
    pub title: String,
    pub author: Option<String>,
    pub url: String,
    /// Bounded preview of the source's formal `full_text`; the formal Stage 2
    /// publication remains the authority for the complete text.
    pub full_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceManagerItemInformationPreview {
    pub resource_definition: Option<String>,
    pub encyclopedia_article: Option<String>,
    /// First formally accepted `comment` value. The detail reader retains the
    /// complete array and full text.
    pub comment: Option<ResourceManagerQuotedSourcePreview>,
    /// First formally accepted `text_academic_assessment` value.
    pub text_academic_assessment: Option<ResourceManagerQuotedSourcePreview>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerResourceInfo {
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub record_revision: u64,
    pub package_name: String,
    pub absolute_folder_path: String,
    pub credential_absolute_path: String,
    pub credential_file_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub credential_modified_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub credential_size_bytes: Option<u64>,
    pub status: ResourceManagerIndexStatus,
    #[serde(default)]
    pub source_issue: Option<ResourceManagerSourceIssue>,
    #[serde(default)]
    pub index_execution: ResourceManagerIndexExecution,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub total_size_bytes: Option<u64>,
    pub is_latest: Option<bool>,
    pub category: Option<ResourceIndexPipelineCategory>,
    pub keywords: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub item_count: u64,
    pub item_summary: Vec<ResourceManagerItemSummary>,
    pub script_facts: ResourceManagerPackageScriptFacts,
    pub llm_semantics: ResourceManagerPackageLlmSemantics,
    pub items: Vec<ResourceManagerResourceItem>,
    /// Rebuildable catalog projection of the authoritative YCR user-metadata
    /// extension. Missing keys follow the formal item presentation.
    #[serde(default)]
    pub user_metadata_by_item_id: BTreeMap<String, ResourceManagerItemUserMetadata>,
    /// Rebuildable, non-authoritative presentation projection from the YCR
    /// user-metadata extension and each formal item's source suffix.
    #[serde(default)]
    pub icon_descriptors_by_item_id: BTreeMap<String, ResourceManagerItemIconDescriptor>,
    /// Bounded, rebuildable projection of representative current formal Stage
    /// 2 fields. Missing keys mean none of these fields has a usable value in
    /// the latest publication bound to the current Stage 1 source.
    #[serde(default)]
    pub information_preview_by_item_id: BTreeMap<String, ResourceManagerItemInformationPreview>,
    /// Credential-derived Stage 2 qualification for every formal item. This
    /// is a rebuildable catalog projection, never an execution checkpoint or
    /// a second source of truth. Older catalog rows deserialize an empty list
    /// and are hydrated from their YCR before use.
    #[serde(default)]
    pub stage2_admissions: Vec<ResourceManagerStage2ItemAdmission>,
    #[serde(default)]
    pub artifact_refs: Vec<ResourceIndexArtifactRef>,
    /// Item-owned artifacts whose stable item ID is currently absent. They are
    /// kept separate from package artifacts and can be rebound if that exact
    /// item ID reappears.
    #[serde(default)]
    pub orphaned_artifacts: Vec<ResourceIndexArtifactOrphan>,
    /// Revision of the authoritative embedded index document. This is
    /// projected only so clients can construct a fact-patch CAS; it is not a
    /// catalog record revision.
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub index_document_revision: Option<u64>,
    /// Additive staged-index projection. Historical and current v2 writers
    /// omit it and therefore remain explicit `LegacyMonolith` documents.
    #[serde(default)]
    pub index_stage: ResourceIndexStageState,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub indexed_at_unix_ms: Option<u64>,
    pub update_detected: Option<bool>,
    /// Read-only formal knowledge projection for the current source version.
    /// It is populated at the catalog load boundary and is not catalog state.
    #[serde(default)]
    pub knowledge_indexed: bool,
    /// Read-only aggregate information projection for the current item roster.
    /// It is true only when this resource has items and each one has a current
    /// validated information publication.
    #[serde(default)]
    pub information_indexed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerStage2AdmissionStatus {
    Eligible,
    FactsNotPublished,
    IdentityIncomplete,
    ClassificationUnresolved,
    HistoricalTerminal,
    PublicationInvalid,
}

impl ResourceManagerStage2AdmissionStatus {
    #[must_use]
    pub const fn reason_code(self) -> &'static str {
        match self {
            Self::Eligible => "resource.stage2.admission.eligible",
            Self::FactsNotPublished => "resource.stage2.admission.facts_not_published",
            Self::IdentityIncomplete => "resource.stage2.admission.identity_incomplete",
            Self::ClassificationUnresolved => "resource.stage2.admission.classification_unresolved",
            Self::HistoricalTerminal => "resource.stage2.admission.historical_terminal",
            Self::PublicationInvalid => "resource.stage2.admission.publication_invalid",
        }
    }

    #[must_use]
    pub const fn is_eligible(self) -> bool {
        matches!(self, Self::Eligible)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ItemAdmission {
    pub item_id: String,
    pub status: ResourceManagerStage2AdmissionStatus,
    pub reason_code: String,
}

impl ResourceManagerStage2ItemAdmission {
    #[must_use]
    pub fn new(item_id: String, status: ResourceManagerStage2AdmissionStatus) -> Self {
        Self {
            item_id,
            status,
            reason_code: status.reason_code().to_owned(),
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("resource_stage2_admission.item_id", &self.item_id)?;
        if self.reason_code != self.status.reason_code() {
            return Err(invalid(
                "resource_stage2_admission.reason_code",
                "must be the canonical code for its status",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexSourceSnapshot {
    pub package_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub folder_modified_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub total_size_bytes: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub captured_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexDocumentProvenance {
    pub run_id: String,
    pub pipeline_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pipeline_version: u64,
    pub script_producers: Vec<String>,
    pub semantic_producers: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub committed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexDocument {
    pub schema_id: String,
    pub schema_version: u16,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub document_revision: u64,
    pub source_snapshot: ResourceIndexSourceSnapshot,
    pub package_script_facts: ResourceManagerPackageScriptFacts,
    pub package_semantics: ResourceManagerPackageLlmSemantics,
    pub items: Vec<ResourceManagerResourceItem>,
    #[serde(default)]
    pub artifact_refs: Vec<ResourceIndexArtifactRef>,
    /// Backward-compatible tombstones for item-owned artifacts whose stable
    /// item ID is absent from this document's current item projection.
    #[serde(default)]
    pub orphaned_artifacts: Vec<ResourceIndexArtifactOrphan>,
    /// Stage-neutral formal publication segments. Raw JSON is intentional:
    /// unknown historic stage schemas remain preservable and readable by the
    /// unified adapter instead of invalidating this whole YCR document.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub published_sections: Vec<Value>,
    /// Staged facts and terminal receipts. The default is compatibility-only
    /// legacy state so existing v2 constructors and old serialized JSON remain
    /// valid without claiming stages they never executed.
    #[serde(default)]
    pub index_stage: ResourceIndexStageState,
    pub provenance: ResourceIndexDocumentProvenance,
}

#[derive(Serialize)]
struct ResourceIndexPackageFactsDigest<'a> {
    schema_id: &'static str,
    schema_version: u16,
    source_snapshot: &'a ResourceIndexSourceSnapshot,
    package_script_facts: &'a ResourceManagerPackageScriptFacts,
    package_semantics: &'a ResourceManagerPackageLlmSemantics,
    required_facts: Vec<&'a ResourceIndexFactKey>,
    script_values: Vec<&'a ResourceIndexScriptFactValue>,
    generated_values: Vec<&'a ResourceIndexGeneratedFactValue>,
    human_overrides: Vec<&'a ResourceIndexHumanFactOverride>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerCredentialAcquireResult {
    pub status: ResourceManagerDialogStatus,
    pub credential_file_name: Option<String>,
    pub output_directory: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerCredentialRejection {
    pub issue: ResourceManagerSourceIssue,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub count: u64,
}

/// Bounded discovery facts, not an error log or a list of source paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerImportDiagnostics {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub candidate_credential_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub accepted_credential_count: u64,
    pub source_rejections: Vec<ResourceManagerCredentialRejection>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub protected_template_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub duplicate_credential_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerScanReport {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub scanned_directory_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_candidate_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub rejected_credential_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub scan_issue_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub changed_resource_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub unchanged_resource_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub import_diagnostics: Option<ResourceManagerImportDiagnostics>,
    pub resources: Vec<ResourceManagerResourceInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerScanScope {
    pub scan_scope_id: String,
    pub root_display_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub activated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerSnapshot {
    pub kind: ResourceManagerSnapshotKind,
    pub scope: ResourceManagerScanScope,
    pub report: ResourceManagerScanReport,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub refreshed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerScanResult {
    pub status: ResourceManagerDialogStatus,
    pub snapshot: Option<ResourceManagerSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerRegisterFileDisposition {
    Imported,
    AlreadyImported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerRegisterFileResult {
    pub disposition: ResourceManagerRegisterFileDisposition,
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub boundary_kind: ResourceBoundaryKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerRefreshResult {
    pub snapshot: ResourceManagerSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerRemoveMissingResult {
    pub scope: ResourceManagerScanScope,
    pub resources: Vec<ResourceManagerResourceInfo>,
    pub removed_entry_ids: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub removed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerInvalidCredentialResolveResult {
    pub scope: ResourceManagerScanScope,
    pub resources: Vec<ResourceManagerResourceInfo>,
    pub entry_id: String,
    pub action: ResourceManagerInvalidCredentialAction,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resolved_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerCatalogLoadRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerCatalogLoadResult {
    pub scope: ResourceManagerScanScope,
    pub resources: Vec<ResourceManagerResourceInfo>,
    /// The locator inventory is not yet fully represented by the read projection.
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub credential_read_pending: Option<bool>,
    /// Latest formal database publication among heads that still match the
    /// resources' current source revisions.
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub database_published_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub loaded_at_unix_ms: u64,
}

/// User-authored item presentation stored beside, but never inside, the
/// generated index document. `None` follows the formal item value while an
/// empty `tags` list clears all user tags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceManagerItemUserMetadata {
    pub display_name: Option<String>,
    pub tags: Vec<String>,
    /// Exact local image selected by the user. This value is stored only in
    /// the portable YCR presentation extension; callers must use a picker
    /// reference when changing it and must not manufacture filesystem paths.
    pub icon_source_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceManagerItemIconChange {
    #[default]
    Keep,
    Clear,
    PickerItemRef {
        item_ref: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum ResourceManagerIconFallbackKind {
    Music,
    Video,
    Text,
    Archive,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerItemIconDescriptor {
    pub fallback_kind: ResourceManagerIconFallbackKind,
    pub has_custom_icon: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub presentation_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLocalDetailGetRequest {
    pub entry_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLocalDetailResult {
    pub resource: ResourceManagerResourceInfo,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub catalog_generation: u64,
    pub user_metadata_by_item_id: BTreeMap<String, ResourceManagerItemUserMetadata>,
    pub icon_descriptors_by_item_id: BTreeMap<String, ResourceManagerItemIconDescriptor>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub presentation_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLocalItemUserMetadataUpdateRequest {
    pub entry_id: String,
    pub item_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_catalog_generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_record_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_credential_revision: u64,
    /// Full replacement for this item's user-authored presentation layer.
    pub user_metadata: ResourceManagerItemUserMetadata,
    /// Filesystem paths are never accepted from the client. A selected picker
    /// reference is resolved and authorized by the desktop host.
    #[serde(default)]
    pub icon_change: ResourceManagerItemIconChange,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLocalItemUserMetadataUpdateResult {
    pub resource: ResourceManagerResourceInfo,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub catalog_generation: u64,
    pub user_metadata_by_item_id: BTreeMap<String, ResourceManagerItemUserMetadata>,
    pub icon_descriptors_by_item_id: BTreeMap<String, ResourceManagerItemIconDescriptor>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub presentation_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLocalItemIconPreviewRequest {
    pub entry_id: String,
    pub item_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_presentation_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLocalItemIconPreviewResult {
    pub media_type: String,
    pub bytes_base64: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub presentation_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerLogicDirectoryScope {
    Root,
    All,
    Unclassified,
    Folder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicLoadRequest {
    pub scope: ResourceManagerLogicDirectoryScope,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub folder_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicFolder {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub folder_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub parent_folder_id: Option<u64>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicFolderEntry {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub folder_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub parent_folder_id: Option<u64>,
    pub name: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub child_folder_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub package_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicPackageSummary {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub display_name: String,
    pub has_items: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub folder_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicLoadResult {
    pub scope: ResourceManagerLogicDirectoryScope,
    pub current_folder: Option<ResourceManagerLogicFolder>,
    pub breadcrumbs: Vec<ResourceManagerLogicFolder>,
    pub folders: Vec<ResourceManagerLogicFolderEntry>,
    pub packages: Vec<ResourceManagerLogicPackageSummary>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub total_package_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub unclassified_package_count: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicFolderCatalogLoadRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicFolderCatalogLoadResult {
    pub folders: Vec<ResourceManagerLogicFolder>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerExternalLogicItem {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub external_resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub folder_id: Option<u64>,
    pub display_name: String,
    pub module_id: String,
    pub remote_status: String,
    pub canonical_url: Option<String>,
    /// Opaque authenticated-cover protocol reference already attached to the
    /// external entry. This is presentation data, not external-index state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub cover_ref: Option<String>,
    pub usage_pipeline: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerExternalLogicCollection {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub external_resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub folder_id: Option<u64>,
    pub display_name: String,
    pub module_id: String,
    pub canonical_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub usage_pipeline: Option<String>,
    pub items: Vec<ResourceManagerExternalLogicItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerExternalLogicSnapshot {
    #[serde(default)]
    pub collections: Vec<ResourceManagerExternalLogicCollection>,
    #[serde(default)]
    pub loose_items: Vec<ResourceManagerExternalLogicItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerExternalLogicLoadRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerExternalLogicLoadResult {
    pub snapshot: ResourceManagerExternalLogicSnapshot,
    #[serde(default)]
    pub module_status: Vec<ExternalIndexV2ModuleStatus>,
    #[serde(default)]
    pub partial: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicPackageTreeLoadRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicItemSummary {
    pub entry_id: String,
    pub item_id: String,
    pub display_name: String,
    pub icon: ResourceManagerItemIconDescriptor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicSourceGroup {
    pub display_name: String,
    pub items: Vec<ResourceManagerLogicItemSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicPackageTreeLoadResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub display_name: String,
    pub root_items: Vec<ResourceManagerLogicItemSummary>,
    pub groups: Vec<ResourceManagerLogicSourceGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicFolderCreateRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub parent_folder_id: Option<u64>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicFolderRenameRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub folder_id: u64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicFolderMoveRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub folder_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub parent_folder_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicFolderDeleteRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub folder_id: u64,
    #[serde(default)]
    pub confirm_non_empty: bool,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expected_descendant_folder_count: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expected_package_location_count: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicFolderDeleteResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub folder_id: u64,
    pub requires_confirmation: bool,
    pub deleted: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub descendant_folder_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub package_location_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicPackageMoveRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub folder_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicPackageMoveResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub folder_id: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerLogicRevealMode {
    OpenDirectory,
    SelectTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicRevealRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: Option<String>,
    pub mode: ResourceManagerLogicRevealMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicRevealResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: Option<String>,
    pub mode: ResourceManagerLogicRevealMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicIndexTargetRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerLogicIndexTargetResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: Option<String>,
    pub entry_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexArtifactReadRequest {
    pub workspace_id: String,
    pub entry_id: String,
    pub artifact_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexArtifactReadResult {
    pub artifact: ResourceIndexArtifactDocument,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerForceUpdateSelection {
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerForceUpdateRequest {
    pub selections: Vec<ResourceManagerForceUpdateSelection>,
    pub prompt: String,
    #[serde(default = "default_resource_index_request_execution_mode")]
    pub execution_mode: ResourceIndexStageExecutionMode,
    pub force: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_scheme_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_binding_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerObsoleteFieldCleanupSelection {
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_record_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_credential_revision: u64,
    /// `None` selects the package and all of its items. A non-empty list
    /// selects only those formal resource items and never the package row.
    #[serde(default)]
    pub item_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerObsoleteFieldCleanupRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_catalog_generation: u64,
    /// Always explicit, including a UI-confirmed whole-catalog operation.
    pub selections: Vec<ResourceManagerObsoleteFieldCleanupSelection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerObsoleteFieldCleanupDisposition {
    Applied,
    NoChanges,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerObsoleteFieldCleanupOutcome {
    pub disposition: ResourceManagerObsoleteFieldCleanupDisposition,
    /// True only when credential deletion committed but its final catalog
    /// projection could not be read back. In that case `resource` is the
    /// request-fenced prior projection and must not be merged as current.
    pub resource_projection_refresh_required: bool,
    pub resource: ResourceManagerResourceInfo,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub removed_field_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub removed_definition_count: u64,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerObsoleteFieldCleanupResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub catalog_generation: u64,
    pub outcomes: Vec<ResourceManagerObsoleteFieldCleanupOutcome>,
    /// True when authoritative credentials were processed but the derived
    /// catalog projection could not be persisted in the same command. The
    /// caller must refresh the shared catalog rather than treating applied
    /// outcomes as failed credential writes.
    pub catalog_refresh_required: bool,
    pub catalog_error_code: Option<String>,
}

/// Links explicit stage runs that belong to one user-requested automatic
/// workflow. Each persisted batch still owns exactly one execution stage and
/// one independent retry domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexStageWorkflow {
    pub workflow_id: String,
    pub stage_sequence: u32,
    pub next_execution_mode: Option<ResourceIndexStageExecutionMode>,
}

/// Immutable review-table state for a Stage 1 facts rerun. `item_ids` is the
/// complete source-document set used to restore package context, while
/// `replacement_targets` is the exact logical unit subset selected for work.
/// The worker must reject the task if any frozen target content changed before
/// execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexFactReviewRerun {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub document_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub fact_snapshot_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub fact_generation: u64,
    pub source_document_sha256: String,
    /// True only for an explicit whole-package facts rerun. Item/group reruns
    /// must retain the currently published package-owned facts.
    #[serde(default)]
    pub replace_package_facts: bool,
    /// CAS digest of every package-owned fact visible when the whole-package
    /// rerun was created. Absent for item/group reruns.
    #[serde(default)]
    pub expected_package_facts_sha256: Option<String>,
    /// Complete item set of the source document.
    pub item_ids: Vec<String>,
    /// Complete standalone or containing-group targets. Never partial groups.
    pub replacement_targets: Vec<ResourceIndexFactReplacementTarget>,
}

/// Exact formal items selected for a Stage 1 Direct run. The source digest
/// fences the complete formal projection, including unindexed placeholders and
/// every compatible latest approval, while `target_item_ids` is the only set
/// the executor may materialize.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage1DirectTargetPlan {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_document_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_credential_revision: u64,
    pub source_projection_sha256: String,
    pub target_item_ids: Vec<String>,
}

/// Per-resource frozen Stage 1 replacement plan carried by a package batch.
/// A batch may mix first-time resources (no entry here) with already-published
/// resources that must replace their existing reviewed facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexFactReindexEntry {
    pub entry_id: String,
    pub rerun: ResourceManagerIndexFactReviewRerun,
}

/// Selects the frozen implementation that owns a persisted index batch.
///
/// The default intentionally preserves historical batches: only newly
/// created payloads may opt in to the direct Stage 1 workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexBatchEngineSelector {
    #[default]
    Legacy,
    Stage1DirectV1,
    /// Activity-only selector for the independent durable Stage 3 knowledge
    /// ledger. It is never valid inside `ResourceManagerIndexBatch` storage.
    Stage3KnowledgeV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexBatch {
    pub batch_id: String,
    pub prompt: String,
    /// Durable executor selection. Historical payloads omit this field and
    /// therefore remain on the legacy reader/executor path.
    #[serde(default)]
    pub engine_selector: ResourceIndexBatchEngineSelector,
    /// Frozen A/B/C business templates for the direct Stage 1 engine. This is
    /// deliberately separate from the legacy staged prompt catalog so a later
    /// settings edit cannot reinterpret a submitted direct batch.
    #[serde(default)]
    pub stage1_direct_prompt_catalog: Option<ResourceStage1DirectPromptCatalog>,
    /// Missing on historical rows, which must remain owned by the v2
    /// monolithic executor rather than being silently upgraded.
    #[serde(default)]
    pub execution_mode: ResourceIndexStageExecutionMode,
    /// Present only for explicit stages created by automatic orchestration.
    /// Historical `Automatic` batches omit this and retain their frozen
    /// combined executor behavior.
    #[serde(default)]
    pub stage_workflow: Option<ResourceManagerIndexStageWorkflow>,
    /// Present only when the mandatory fact-review table explicitly asks the
    /// real background worker to refill Stage 1 from its current item rows.
    #[serde(default)]
    pub fact_review_rerun: Option<ResourceManagerIndexFactReviewRerun>,
    /// Present only for an explicit exact-item Stage 1 Direct request. Missing
    /// historical and normal package batches continue to materialize their
    /// complete formal structure.
    #[serde(default)]
    pub stage1_direct_target_plan: Option<ResourceManagerStage1DirectTargetPlan>,
    /// Frozen replacement plans for already-published resources in a normal
    /// package force-update batch. Sorted by `entry_id`; resources absent from
    /// this list are first-time publications and retain Append semantics.
    #[serde(default)]
    pub fact_reindex_entries: Vec<ResourceManagerIndexFactReindexEntry>,
    #[serde(default = "default_resource_index_scheme_revision")]
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub scheme_revision: u64,
    #[serde(default = "default_resource_index_max_output_tokens")]
    pub default_max_output_tokens: u32,
    #[serde(default)]
    pub custom_fields: Vec<ResourceIndexCustomFieldDefinition>,
    /// Immutable prompt truth for this task. Historical batches omit it and
    /// remain on their compatibility executor.
    #[serde(default)]
    pub prompt_catalog: Option<ResourceIndexPromptCatalog>,
    /// Immutable compiled pipeline truth for batches created by the DAG engine.
    /// Legacy batches omit it and remain owned by the legacy direct executor.
    #[serde(default)]
    pub pipeline_snapshot: Option<ResourceIndexPipelineBatchSnapshot>,
    /// Immutable execution decision for this batch. Historical batches deserialize
    /// to `LegacyUnresolved` and are upgraded exactly once before their first claim.
    #[serde(default = "legacy_resource_index_execution_snapshot")]
    pub execution_snapshot: ResourceIndexExecutionSnapshot,
    /// Concrete workbench route frozen for the current executable route group.
    /// Kept only as a migration bridge for batches written before execution snapshots.
    #[serde(default)]
    pub resolved_llm_route: Option<LlmToolboxRoute>,
    pub force: bool,
    /// When true the Stage 1 direct batch stops after the boundary
    /// determination commits the formal structure to the credential.
    #[serde(default)]
    pub stage1_structure_only: bool,
    pub status: ResourceManagerIndexRunStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerIndexLlmInvocationPhase {
    Prepared,
    Submitting,
    Accepted,
    TerminalFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexLlmInvocation {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u32,
    pub phase: ResourceManagerIndexLlmInvocationPhase,
    pub request: LlmToolboxSubmitRequest,
    pub llm_task_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub previous_started_steps: u32,
    /// Ordered immutable task keys already used by earlier logical steps in
    /// this generation. It fences accidental key reuse after a restart.
    #[serde(default)]
    pub previous_step_ids: Vec<String>,
    /// Present only after a terminal invocation failure or cancellation.
    #[serde(default)]
    pub terminal_error_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation_started_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub prepared_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub context: Value,
}

const fn default_resource_index_scheme_revision() -> u64 {
    1
}

const fn default_resource_index_request_execution_mode() -> ResourceIndexStageExecutionMode {
    ResourceIndexStageExecutionMode::Automatic
}

fn default_resource_index_profile_id() -> String {
    RESOURCE_INDEX_PIPELINE_PROFILE_QUICK.to_owned()
}

const fn default_resource_index_max_output_tokens() -> u32 {
    RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS
}

const fn default_resource_stage1_task_timeout_seconds() -> u64 {
    RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS
}

fn validate_resource_index_profile_id(
    field: &'static str,
    profile_id: &str,
) -> Result<(), ContractValidationError> {
    if matches!(
        profile_id,
        RESOURCE_INDEX_PIPELINE_PROFILE_QUICK
            | RESOURCE_INDEX_PIPELINE_PROFILE_STUDY
            | RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH
    ) {
        Ok(())
    } else {
        Err(invalid(
            field,
            "must use quick, study, or research execution depth",
        ))
    }
}

fn legacy_resource_index_execution_snapshot() -> ResourceIndexExecutionSnapshot {
    ResourceIndexExecutionSnapshot::legacy_unresolved()
}

const fn legacy_resource_index_route_state() -> ResourceIndexExecutionRouteState {
    ResourceIndexExecutionRouteState::LegacyUnresolved
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexRun {
    pub run_id: String,
    pub batch_id: String,
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub status: ResourceManagerIndexRunStatus,
    pub error_code: Option<String>,
    /// Durable receipt for the exact LLM request currently owned by this run.
    /// It is retained across leases so recovery can poll or resubmit the same
    /// idempotency key and byte-equivalent payload.
    #[serde(default)]
    pub llm_invocation: Option<ResourceManagerIndexLlmInvocation>,
    /// Frozen exact-item fence for this package run. New writers store the
    /// plan here because one batch may contain packages with different target
    /// subsets. The batch-level field remains read-only compatibility for
    /// already persisted single-resource tasks.
    #[serde(default)]
    pub stage1_direct_target_plan: Option<ResourceManagerStage1DirectTargetPlan>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerForceUpdateResult {
    pub batch: ResourceManagerIndexBatch,
    pub runs: Vec<ResourceManagerIndexRun>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexResult {
    /// Deterministic, contiguous chunks of the entry-id-sorted `runs` list.
    /// Empty means the catalog contained no work eligible for standard indexing.
    pub batches: Vec<ResourceManagerIndexBatch>,
    pub runs: Vec<ResourceManagerIndexRun>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub skipped_current_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub skipped_active_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub skipped_unavailable_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexRunProgress {
    pub run_id: String,
    pub batch_id: String,
    pub entry_id: String,
    pub status: ResourceManagerIndexRunStatus,
    pub current_stage_id: String,
    pub current_stage_label: String,
    pub total_steps: u32,
    pub completed_steps: u32,
    pub progress_basis_points: u32,
    pub attempt_count: u32,
    pub max_attempts: u32,
    pub waiting_reason: Option<String>,
    pub last_feedback_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_retry_at_unix_ms: Option<u64>,
    pub exact_error_path: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

/// Bounded, read-only progress for one resource item discovered inside a
/// package run. It intentionally contains only operator-facing identity and
/// progress fields; prompts, model requests, evidence, and fact payloads stay
/// outside the high-frequency activity projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexItemProgress {
    pub run_id: String,
    pub entry_id: String,
    pub ordinal: u32,
    pub item_id: Option<String>,
    pub display_name: String,
    pub relative_path: Option<String>,
    pub containing_group: Option<String>,
    pub status: ResourceManagerIndexRunStatus,
    pub current_stage_id: String,
    pub current_stage_label: String,
    pub total_steps: u32,
    pub completed_steps: u32,
    pub progress_basis_points: u32,
    pub waiting_reason: Option<String>,
    pub last_feedback_code: Option<String>,
    pub exact_error_path: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexBatchProgress {
    pub batch_id: String,
    pub status: ResourceManagerIndexRunStatus,
    pub control: ResourceManagerIndexControlSnapshot,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub total_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub failed_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub cancelled_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub active_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub waiting_count: u64,
    pub progress_basis_points: u32,
    pub current_run_id: Option<String>,
    pub current_entry_id: Option<String>,
    pub current_stage_id: Option<String>,
    pub current_stage_label: Option<String>,
    pub waiting_reason: Option<String>,
    pub last_feedback_code: Option<String>,
    pub exact_error_path: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexBatchActivitySummary {
    pub batch_id: String,
    pub status: ResourceManagerIndexRunStatus,
    pub execution_mode: ResourceIndexStageExecutionMode,
    /// Mirrors the persisted batch selector so one activity stream can
    /// distinguish legacy recovery from the direct Stage 1 workflow.
    #[serde(default)]
    pub engine_selector: ResourceIndexBatchEngineSelector,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

/// One immutable item-pipeline option projected from the batch snapshot. The
/// display layer deliberately receives identifiers rather than a live registry
/// pointer, so a later registry edit cannot reinterpret an accepted batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexClassificationPipelineChoice {
    pub pipeline_id: String,
    pub pipeline_version: u16,
    pub classification_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexPendingClassificationItem {
    pub item_id: String,
    pub confidence_basis_points: u32,
    pub rationale: String,
    pub suggested_pipeline: Option<ResourceManagerIndexClassificationPipelineChoice>,
}

/// Bounded operator-facing projection. It never contains an LLM request,
/// provider receipt, invocation context, or the complete compiled plans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexPendingClassificationConfirmation {
    pub batch_id: String,
    pub run_id: String,
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_progress_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_control_revision: u64,
    pub pipeline_options: Vec<ResourceManagerIndexClassificationPipelineChoice>,
    pub items: Vec<ResourceManagerIndexPendingClassificationItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexClassificationSelection {
    pub item_id: String,
    pub pipeline: ResourceManagerIndexClassificationPipelineChoice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexClassificationConfirmationRequest {
    pub batch_id: String,
    pub run_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_progress_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_control_revision: u64,
    pub selections: Vec<ResourceManagerIndexClassificationSelection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexClassificationConfirmationResult {
    pub batch_id: String,
    pub run_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub confirmed_item_count: u64,
    pub progress: ResourceManagerIndexRunProgress,
    pub control: ResourceManagerIndexControlSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerIndexRouteSelectionKind {
    Legacy,
    Default,
    Explicit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerIndexCurrentActionKind {
    Llm,
    WebSearch,
    Commit,
    Dispatch,
}

/// A compact, immutable route projection suitable for frequent activity reads.
/// `selection_kind` states how the route was chosen so a resolved default is
/// never presented as an explicitly bound node model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexFrozenRouteActivity {
    pub selection_kind: ResourceManagerIndexRouteSelectionKind,
    pub channel_id: String,
    pub model_id: String,
    pub definition_fingerprint: String,
}

/// The minimal durable cursors needed to explain one pipeline run. The active
/// action and the last retained model receipt are deliberately separate because
/// staged execution can advance to search or commit while retaining that receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexRunCheckpointActivity {
    pub run_id: String,
    pub invocation_phase: ResourceManagerIndexLlmInvocationPhase,
    pub invocation_generation: u32,
    /// One-based physical call represented by the retained model receipt.
    pub model_call_number: u32,
    /// Step carried by the retained model receipt.
    pub step_id: String,
    pub current_action_kind: ResourceManagerIndexCurrentActionKind,
    pub current_action_step_id: String,
    /// True only when the retained receipt belongs to the active LLM action.
    pub invocation_matches_current_action: bool,
    /// Failures already recorded for the active WebSearch action. This is
    /// independent from the retained model receipt and its physical call count.
    #[serde(default)]
    pub web_search_failure_count: Option<u32>,
    /// Frozen failure budget for the active WebSearch action.
    #[serde(default)]
    pub web_search_failure_limit: Option<u32>,
    pub pipeline_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pipeline_version: u64,
    pub pipeline_display_name: Option<String>,
    pub plan_hash: String,
    pub node_id: String,
    pub completed_steps: u32,
    pub frozen_route: ResourceManagerIndexFrozenRouteActivity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexBatchActivity {
    /// Lightweight batch identity and status. Activity polling deliberately
    /// excludes prompts, pipeline plans, model requests, and invocation context.
    pub batch: ResourceManagerIndexBatchActivitySummary,
    pub progress: ResourceManagerIndexBatchProgress,
    pub run_progress: Vec<ResourceManagerIndexRunProgress>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub item_progress_total_count: u64,
    #[serde(default)]
    pub item_progress: Vec<ResourceManagerIndexItemProgress>,
    pub pipeline_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub pipeline_version: Option<u64>,
    pub pipeline_fingerprint: Option<String>,
    #[serde(default)]
    pub pipeline_display_name: Option<String>,
    #[serde(default = "legacy_resource_index_route_state")]
    pub execution_route_state: ResourceIndexExecutionRouteState,
    #[serde(default)]
    pub batch_frozen_route: Option<ResourceManagerIndexFrozenRouteActivity>,
    #[serde(default)]
    pub run_checkpoints: Vec<ResourceManagerIndexRunCheckpointActivity>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_classification_confirmation_total_count: u64,
    #[serde(default)]
    pub pending_classification_confirmations:
        Vec<ResourceManagerIndexPendingClassificationConfirmation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexActivityLoadRequest {
    pub terminal_limit: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub after_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexActivityLoadResult {
    pub activities: Vec<ResourceManagerIndexBatchActivity>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub snapshot_revision: u64,
    pub unchanged: bool,
    pub has_active_work: bool,
    pub recommended_poll_after_ms: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub loaded_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexProgressUpdateRequest {
    pub batch_id: String,
    pub run_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_progress_revision: u64,
    pub current_stage_id: String,
    pub current_stage_label: String,
    pub total_steps: u32,
    pub completed_steps: u32,
    pub waiting_reason: Option<String>,
    pub last_feedback_code: Option<String>,
    pub exact_error_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexProgressUpdateResult {
    pub progress: ResourceManagerIndexRunProgress,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerIndexControlResult {
    pub disposition: ResourceManagerIndexControlDisposition,
    pub control: ResourceManagerIndexControlSnapshot,
    pub progress: ResourceManagerIndexBatchProgress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceManagerIndexCommitGateDisposition {
    Granted,
    Paused,
    Cancelled,
    PendingControl,
    AlreadyCommitting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceManagerIndexCommitGateResult {
    pub disposition: ResourceManagerIndexCommitGateDisposition,
    pub control: ResourceManagerIndexControlSnapshot,
}

impl ResourceManagerScanRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_directory_reference_id(&self.directory_reference_id)
    }
}

impl ResourceManagerRegisterFileRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("file_reference_id", &self.file_reference_id)?;
        if self.expected_size_bytes == 0 || !valid_sha256_hex(&self.expected_sha256) {
            return Err(invalid(
                "resource_manager_register_file",
                "must bind one non-empty file by size and lowercase sha256",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerRefreshRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("scan_scope_id", &self.scan_scope_id)?;
        if self.expected_generation == 0 {
            return Err(invalid(
                "expected_generation",
                "must identify one active scan scope generation",
            ));
        }
        let mut entries = BTreeSet::new();
        for selection in self.selections.as_deref().unwrap_or_default() {
            selection.validate()?;
            if !entries.insert(&selection.entry_id) {
                return Err(invalid("selections", "contains duplicate resource entries"));
            }
        }
        Ok(())
    }
}

impl ResourceManagerRemoveMissingSelection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("remove_missing.entry_id", &self.entry_id)?;
        if self.expected_revision == 0 {
            return Err(invalid(
                "remove_missing.expected_revision",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerRemoveMissingRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("remove_missing.scan_scope_id", &self.scan_scope_id)?;
        if self.expected_generation == 0
            || self.selections.is_empty()
            || self.selections.len() > RESOURCE_MANAGER_MAX_REMOVE_SELECTIONS
            || self
                .selections
                .windows(2)
                .any(|pair| pair[0].entry_id >= pair[1].entry_id)
        {
            return Err(invalid(
                "remove_missing",
                "must identify one current generation and a bounded sorted unique selection",
            ));
        }
        for selection in &self.selections {
            selection.validate()?;
        }
        Ok(())
    }
}

impl ResourceManagerInvalidCredentialResolveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id(
            "invalid_credential_resolve.scan_scope_id",
            &self.scan_scope_id,
        )?;
        validate_opaque_id("invalid_credential_resolve.entry_id", &self.entry_id)?;
        if self.expected_generation == 0 || self.expected_record_revision == 0 {
            return Err(invalid(
                "invalid_credential_resolve",
                "must bind one current catalog generation and record revision",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerCredentialFileStamp {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.size_bytes == 0
            || optional_time_is_invalid(self.modified_at_unix_ms)
            || !valid_sha256_hex(&self.sha256)
        {
            return Err(invalid(
                "invalid_credential_file_stamp",
                "must bind one non-empty file by metadata and sha256",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerInvalidCredentialResolutionIntent {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_id != RESOURCE_MANAGER_INVALID_CREDENTIAL_RESOLUTION_SCHEMA_ID
            || self.schema_version != RESOURCE_MANAGER_INVALID_CREDENTIAL_RESOLUTION_SCHEMA_VERSION
        {
            return Err(invalid(
                "invalid_credential_resolution.schema",
                "must use the supported resolution intent schema",
            ));
        }
        validate_opaque_id("invalid_credential_resolution.token", &self.token)?;
        validate_opaque_id("invalid_credential_resolution.entry_id", &self.entry_id)?;
        self.source_resource.validate()?;
        self.old_file_stamp.validate()?;
        self.source_scope.validate()?;
        if self.expected_generation == 0
            || self.expected_record_revision == 0
            || self.prepared_at_unix_ms == 0
            || self.entry_id != self.source_resource.entry_id
            || self.expected_record_revision != self.source_resource.record_revision
            || self.old_file_stamp.modified_at_unix_ms
                != self.source_resource.credential_modified_at_unix_ms
            || Some(self.old_file_stamp.size_bytes) != self.source_resource.credential_size_bytes
            || self.source_scope.generation != self.expected_generation
            || self.prepared_at_unix_ms < self.source_scope.activated_at_unix_ms
        {
            return Err(invalid(
                "invalid_credential_resolution",
                "does not bind one current catalog resource and its following generation",
            ));
        }
        match (&self.action, &self.target) {
            (
                ResourceManagerInvalidCredentialAction::Delete,
                ResourceManagerInvalidCredentialTargetProjection::Delete {
                    credential_absolute_path,
                },
            ) => {
                validate_absolute_path(
                    "invalid_credential_resolution.target_path",
                    credential_absolute_path,
                )?;
                if credential_absolute_path != &self.source_resource.credential_absolute_path {
                    return Err(invalid(
                        "invalid_credential_resolution.target_path",
                        "must equal the selected credential path",
                    ));
                }
            }
            (
                ResourceManagerInvalidCredentialAction::ReplaceEmpty,
                ResourceManagerInvalidCredentialTargetProjection::ReplaceEmpty {
                    credential_absolute_path,
                    resource_id,
                    package_name,
                    credential_revision,
                    credential_updated_at_unix_ms,
                    archive_sha256,
                },
            ) => {
                validate_absolute_path(
                    "invalid_credential_resolution.target_path",
                    credential_absolute_path,
                )?;
                validate_display_text(
                    "invalid_credential_resolution.package_name",
                    package_name,
                    255,
                )?;
                if credential_absolute_path != &self.source_resource.credential_absolute_path
                    || *resource_id != self.source_resource.resource_id
                    || *credential_revision != 1
                    || *credential_updated_at_unix_ms != self.prepared_at_unix_ms
                    || !valid_sha256_hex(archive_sha256)
                {
                    return Err(invalid(
                        "invalid_credential_resolution.replace_empty",
                        "must bind the exact fresh credential projection",
                    ));
                }
            }
            _ => {
                return Err(invalid(
                    "invalid_credential_resolution.action",
                    "must match the frozen target projection",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceManagerInvalidCredentialResolutionRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("invalid_credential_resolution.owner_id", &self.owner_id)?;
        self.intent.validate()?;
        if !valid_sha256_hex(&self.intent_sha256)
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
            || self.created_at_unix_ms < self.intent.prepared_at_unix_ms
        {
            return Err(invalid(
                "invalid_credential_resolution_record",
                "contains an invalid digest, status timestamp, or owner",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerInvalidCredentialResolutionReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id(
            "invalid_credential_resolution_receipt.owner_id",
            &self.owner_id,
        )?;
        validate_opaque_id("invalid_credential_resolution_receipt.token", &self.token)?;
        validate_opaque_id(
            "invalid_credential_resolution_receipt.entry_id",
            &self.entry_id,
        )?;
        if !valid_sha256_hex(&self.intent_sha256)
            || self.expected_generation == 0
            || self.catalog_generation_before < self.expected_generation
            || self.catalog_generation_after
                != self.catalog_generation_before.checked_add(1).unwrap_or(0)
            || self.resolved_at_unix_ms == 0
            || self
                .removed_pending_review_unit_ids
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(invalid(
                "invalid_credential_resolution_receipt",
                "contains an invalid digest, generation, or completion time",
            ));
        }
        for unit_id in &self.removed_pending_review_unit_ids {
            validate_opaque_id(
                "invalid_credential_resolution_receipt.removed_unit_id",
                unit_id,
            )?;
        }
        Ok(())
    }
}

impl ResourceManagerIndexRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("scan_scope_id", &self.scan_scope_id)?;
        if self.expected_generation == 0
            || self.expected_scheme_revision == 0
            || (!self.stage1_structure_only && self.expected_binding_revision == 0)
            || (self.force && !self.stage1_structure_only)
            || self.execution_mode.is_legacy_compatibility()
        {
            return Err(invalid(
                "index_request",
                "must identify one active scan scope, scheme revision, model binding revision, and staged execution mode",
            ));
        }
        validate_new_staged_prompt("prompt", &self.prompt)?;
        if self.selections.len() > RESOURCE_MANAGER_MAX_FORCE_SELECTIONS
            || (!self.selections.is_empty()
                && !matches!(
                    self.execution_mode,
                    ResourceIndexStageExecutionMode::Automatic
                        | ResourceIndexStageExecutionMode::FactsOnly
                ))
            || self
                .selections
                .windows(2)
                .any(|pair| pair[0].entry_id >= pair[1].entry_id)
        {
            return Err(invalid(
                "index_request.selections",
                "must be a bounded entry-sorted package selection for automatic Stage 1",
            ));
        }
        for selection in &self.selections {
            selection.validate()?;
        }
        Ok(())
    }
}

impl ResourceManagerStage1PackageSelection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("index_request.selection.entry_id", &self.entry_id)?;
        if self.expected_revision == 0
            || self.target_item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || self
                .target_item_ids
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(invalid(
                "index_request.selection",
                "must fence a positive package revision and sorted unique item targets",
            ));
        }
        for item_id in &self.target_item_ids {
            validate_identifier("index_request.selection.target_item_id", item_id)?;
        }
        Ok(())
    }
}

impl ResourceIndexModelBindingIntent {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::UseDefault => Ok(()),
            Self::Explicit {
                channel_id,
                model_id,
            } => {
                validate_identifier("binding.channel_id", channel_id)?;
                validate_identifier("binding.model_id", model_id)
            }
        }
    }
}

impl ResourceIndexExecutionTarget {
    #[must_use]
    pub fn temporary_direct_index() -> Self {
        Self {
            target_id: RESOURCE_INDEX_EXECUTION_TARGET_ID.to_owned(),
            pipeline_id: RESOURCE_INDEX_EXECUTION_PIPELINE_ID.to_owned(),
            route_group_id: RESOURCE_INDEX_EXECUTION_ROUTE_GROUP_ID.to_owned(),
            definition_version: RESOURCE_INDEX_EXECUTION_DEFINITION_VERSION,
            operation: LlmToolboxOperation::Chat,
            required_capabilities: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self != &Self::temporary_direct_index() {
            return Err(invalid(
                "execution_target",
                "must describe the current executable direct-index route group",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexExecutionBinding {
    #[must_use]
    pub fn default_for_target(target_id: &str, now_unix_ms: u64) -> Self {
        Self {
            target_id: target_id.to_owned(),
            intent: ResourceIndexModelBindingIntent::UseDefault,
            revision: 1,
            updated_at_unix_ms: now_unix_ms,
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.target_id != RESOURCE_INDEX_EXECUTION_TARGET_ID {
            return Err(invalid(
                "binding.target_id",
                "must identify the current executable target",
            ));
        }
        self.intent.validate()?;
        if self.revision == 0 || self.updated_at_unix_ms == 0 {
            return Err(invalid(
                "binding.revision",
                "must contain a positive revision and update time",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexExecutionBindingLoadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.target.validate()?;
        self.binding.validate()?;
        if let Some(route_catalog) = &self.route_catalog {
            route_catalog.validate()?;
        }
        if self.binding.target_id != self.target.target_id {
            return Err(invalid(
                "binding.target_id",
                "must match the returned execution target",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexExecutionBindingLoadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        Ok(())
    }
}

impl ResourceIndexExecutionBindingSaveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.target_id != RESOURCE_INDEX_EXECUTION_TARGET_ID || self.expected_revision == 0 {
            return Err(invalid(
                "binding_save",
                "must identify the current target and expected binding revision",
            ));
        }
        self.intent.validate()
    }
}

impl ResourceIndexExecutionBindingSaveResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.binding.validate()
    }
}

impl ResourceIndexExecutionSnapshot {
    #[must_use]
    pub fn workbench_managed() -> Self {
        let target = ResourceIndexExecutionTarget::temporary_direct_index();
        Self {
            target_id: target.target_id,
            definition_version: target.definition_version,
            binding_revision: 0,
            binding_intent: ResourceIndexModelBindingIntent::UseDefault,
            operation: target.operation,
            required_capabilities: target.required_capabilities,
            route_state: ResourceIndexExecutionRouteState::WorkbenchManaged,
            route_catalog_version: None,
            resolved_route: None,
        }
    }

    #[must_use]
    pub fn has_execution_authority(&self) -> bool {
        self.route_state == ResourceIndexExecutionRouteState::WorkbenchManaged
            || self.has_frozen_route()
    }
    #[must_use]
    pub fn legacy_unresolved() -> Self {
        let target = ResourceIndexExecutionTarget::temporary_direct_index();
        Self {
            target_id: target.target_id,
            definition_version: target.definition_version,
            binding_revision: 0,
            binding_intent: ResourceIndexModelBindingIntent::UseDefault,
            operation: target.operation,
            required_capabilities: target.required_capabilities,
            route_state: ResourceIndexExecutionRouteState::LegacyUnresolved,
            route_catalog_version: None,
            resolved_route: None,
        }
    }

    #[must_use]
    pub fn legacy_frozen(resolved_route: LlmToolboxRoute) -> Self {
        let target = ResourceIndexExecutionTarget::temporary_direct_index();
        Self {
            target_id: target.target_id,
            definition_version: target.definition_version,
            binding_revision: 0,
            // Historical direct indexing predated resource-owned bindings. This
            // value is deliberately inert while `route_state` is LegacyFrozen.
            binding_intent: ResourceIndexModelBindingIntent::UseDefault,
            operation: target.operation,
            required_capabilities: target.required_capabilities,
            route_state: ResourceIndexExecutionRouteState::LegacyFrozen,
            route_catalog_version: None,
            resolved_route: Some(resolved_route),
        }
    }

    #[must_use]
    pub fn awaiting_default(
        binding: &ResourceIndexExecutionBinding,
        route_catalog_version: String,
    ) -> Self {
        let target = ResourceIndexExecutionTarget::temporary_direct_index();
        Self {
            target_id: target.target_id,
            definition_version: target.definition_version,
            binding_revision: binding.revision,
            binding_intent: binding.intent.clone(),
            operation: target.operation,
            required_capabilities: target.required_capabilities,
            route_state: ResourceIndexExecutionRouteState::AwaitingDefault,
            route_catalog_version: Some(route_catalog_version),
            resolved_route: None,
        }
    }

    #[must_use]
    pub fn awaiting_catalog(binding: &ResourceIndexExecutionBinding) -> Self {
        let target = ResourceIndexExecutionTarget::temporary_direct_index();
        Self {
            target_id: target.target_id,
            definition_version: target.definition_version,
            binding_revision: binding.revision,
            binding_intent: binding.intent.clone(),
            operation: target.operation,
            required_capabilities: target.required_capabilities,
            route_state: ResourceIndexExecutionRouteState::AwaitingCatalog,
            route_catalog_version: None,
            resolved_route: None,
        }
    }

    #[must_use]
    pub fn awaiting_explicit(
        binding: &ResourceIndexExecutionBinding,
        route_catalog_version: String,
    ) -> Self {
        let target = ResourceIndexExecutionTarget::temporary_direct_index();
        Self {
            target_id: target.target_id,
            definition_version: target.definition_version,
            binding_revision: binding.revision,
            binding_intent: binding.intent.clone(),
            operation: target.operation,
            required_capabilities: target.required_capabilities,
            route_state: ResourceIndexExecutionRouteState::AwaitingExplicit,
            route_catalog_version: Some(route_catalog_version),
            resolved_route: None,
        }
    }

    #[must_use]
    pub fn frozen(
        binding: &ResourceIndexExecutionBinding,
        route_catalog_version: String,
        resolved_route: LlmToolboxRoute,
    ) -> Self {
        let target = ResourceIndexExecutionTarget::temporary_direct_index();
        Self {
            target_id: target.target_id,
            definition_version: target.definition_version,
            binding_revision: binding.revision,
            binding_intent: binding.intent.clone(),
            operation: target.operation,
            required_capabilities: target.required_capabilities,
            route_state: ResourceIndexExecutionRouteState::Frozen,
            route_catalog_version: Some(route_catalog_version),
            resolved_route: Some(resolved_route),
        }
    }

    #[must_use]
    pub const fn is_legacy_unresolved(&self) -> bool {
        matches!(
            self.route_state,
            ResourceIndexExecutionRouteState::LegacyUnresolved
        )
    }

    #[must_use]
    pub const fn is_legacy_frozen(&self) -> bool {
        matches!(
            self.route_state,
            ResourceIndexExecutionRouteState::LegacyFrozen
        )
    }

    #[must_use]
    pub const fn has_frozen_route(&self) -> bool {
        matches!(
            self.route_state,
            ResourceIndexExecutionRouteState::LegacyFrozen
                | ResourceIndexExecutionRouteState::Frozen
        )
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let target = ResourceIndexExecutionTarget::temporary_direct_index();
        if self.target_id != target.target_id
            || self.definition_version != target.definition_version
            || self.operation != target.operation
            || self.required_capabilities != target.required_capabilities
        {
            return Err(invalid(
                "execution_snapshot",
                "must use the current executable target definition",
            ));
        }
        self.binding_intent.validate()?;
        match self.route_state {
            ResourceIndexExecutionRouteState::WorkbenchManaged => {
                if self != &Self::workbench_managed() {
                    return Err(invalid(
                        "execution_snapshot",
                        "managed Tasks cannot carry caller model authority",
                    ));
                }
            }
            ResourceIndexExecutionRouteState::LegacyUnresolved => {
                if self.binding_revision != 0
                    || self.route_catalog_version.is_some()
                    || self.resolved_route.is_some()
                    || self.binding_intent != ResourceIndexModelBindingIntent::UseDefault
                {
                    return Err(invalid(
                        "execution_snapshot",
                        "legacy state must remain unresolved",
                    ));
                }
            }
            ResourceIndexExecutionRouteState::LegacyFrozen => {
                if self.binding_revision != 0
                    || self.route_catalog_version.is_some()
                    || self.binding_intent != ResourceIndexModelBindingIntent::UseDefault
                {
                    return Err(invalid(
                        "execution_snapshot",
                        "legacy frozen state cannot claim modern binding or catalog provenance",
                    ));
                }
                self.resolved_route
                    .as_ref()
                    .ok_or_else(|| {
                        invalid(
                            "execution_snapshot.resolved_route",
                            "must be present for a legacy frozen route",
                        )
                    })?
                    .validate()?;
            }
            ResourceIndexExecutionRouteState::AwaitingCatalog => {
                if self.binding_revision == 0
                    || self.route_catalog_version.is_some()
                    || self.resolved_route.is_some()
                {
                    return Err(invalid(
                        "execution_snapshot",
                        "awaiting-catalog state must retain one binding without catalog data",
                    ));
                }
            }
            ResourceIndexExecutionRouteState::AwaitingDefault => {
                if self.binding_revision == 0
                    || self.binding_intent != ResourceIndexModelBindingIntent::UseDefault
                    || self.resolved_route.is_some()
                {
                    return Err(invalid(
                        "execution_snapshot",
                        "awaiting-default state must retain one default binding without a route",
                    ));
                }
                validate_content_hash(
                    "execution_snapshot.route_catalog_version",
                    self.route_catalog_version.as_deref(),
                )?;
            }
            ResourceIndexExecutionRouteState::AwaitingExplicit => {
                if self.binding_revision == 0
                    || !matches!(
                        self.binding_intent,
                        ResourceIndexModelBindingIntent::Explicit { .. }
                    )
                    || self.resolved_route.is_some()
                {
                    return Err(invalid(
                        "execution_snapshot",
                        "awaiting-explicit state must retain one explicit binding without a route",
                    ));
                }
                validate_content_hash(
                    "execution_snapshot.route_catalog_version",
                    self.route_catalog_version.as_deref(),
                )?;
            }
            ResourceIndexExecutionRouteState::Frozen => {
                if self.binding_revision == 0 {
                    return Err(invalid(
                        "execution_snapshot.binding_revision",
                        "must be positive for a frozen route",
                    ));
                }
                validate_content_hash(
                    "execution_snapshot.route_catalog_version",
                    self.route_catalog_version.as_deref(),
                )?;
                let resolved_route = self.resolved_route.as_ref().ok_or_else(|| {
                    invalid(
                        "execution_snapshot.resolved_route",
                        "must be present for a frozen route",
                    )
                })?;
                resolved_route.validate()?;
                if let ResourceIndexModelBindingIntent::Explicit {
                    channel_id,
                    model_id,
                } = &self.binding_intent
                    && (resolved_route.channel_id != *channel_id
                        || resolved_route.model_id != *model_id)
                {
                    return Err(invalid(
                        "execution_snapshot.resolved_route",
                        "must match the explicit binding frozen for this batch",
                    ));
                }
            }
        }
        Ok(())
    }
}

fn validate_content_hash(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), ContractValidationError> {
    let Some(value) = value else {
        return Err(invalid(field, "must contain a content version"));
    };
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid(
            field,
            "must be 64 lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

impl ResourceIndexCustomFieldDefinition {
    pub fn effective_explanation(&self) -> &str {
        let explanation = self.explanation.trim();
        if explanation.is_empty() {
            "Legacy custom field whose separate explanation was not stored. Interpret the field \
             only from its field identity and display name, and apply the filling requirement \
             separately."
        } else {
            explanation
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("custom_field.field_id", &self.field_id)?;
        validate_display_text("custom_field.display_name", &self.display_name, 128)?;
        if !self.explanation.is_empty() {
            validate_display_text("custom_field.explanation", &self.explanation, 2_048)?;
        }
        validate_display_text("custom_field.instructions", &self.instructions, 2_048)?;
        if self.min_values == 0
            || self.max_values < self.min_values
            || usize::from(self.max_values) > RESOURCE_INDEX_SCHEME_MAX_LIST_VALUES
        {
            return Err(invalid(
                "custom_field.value_bounds",
                "must be positive, ordered, and within the system limit",
            ));
        }
        match self.format {
            ResourceIndexCustomFieldFormat::Paragraph
            | ResourceIndexCustomFieldFormat::SingleTerm => {
                if self.min_values != 1 || self.max_values != 1 || !self.options.is_empty() {
                    return Err(invalid(
                        "custom_field.format",
                        "scalar free-text formats require exactly one value and no options",
                    ));
                }
            }
            ResourceIndexCustomFieldFormat::TermList => {
                if !self.options.is_empty() {
                    return Err(invalid(
                        "custom_field.options",
                        "free term lists cannot define fixed options",
                    ));
                }
            }
            ResourceIndexCustomFieldFormat::SingleChoice => {
                if self.min_values != 1 || self.max_values != 1 {
                    return Err(invalid(
                        "custom_field.value_bounds",
                        "single choice requires exactly one value",
                    ));
                }
                validate_custom_field_options(&self.options)?;
            }
            ResourceIndexCustomFieldFormat::MultiChoice => {
                validate_custom_field_options(&self.options)?;
                if usize::from(self.max_values) > self.options.len() {
                    return Err(invalid(
                        "custom_field.value_bounds",
                        "multi choice cannot request more values than its option count",
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn validate_value(&self, value: &Value) -> Result<(), ContractValidationError> {
        self.validate()?;
        match self.format {
            ResourceIndexCustomFieldFormat::Paragraph => {
                let Some(value) = value.as_str() else {
                    return Err(invalid("custom_fields.paragraph", "must be a string"));
                };
                validate_display_text("custom_fields.paragraph", value, 8_192)
            }
            ResourceIndexCustomFieldFormat::SingleTerm => {
                let Some(value) = value.as_str() else {
                    return Err(invalid("custom_fields.single_term", "must be a string"));
                };
                validate_custom_term("custom_fields.single_term", value, 64)
            }
            ResourceIndexCustomFieldFormat::TermList => {
                validate_custom_string_array(self, value, None)
            }
            ResourceIndexCustomFieldFormat::SingleChoice => {
                let Some(value) = value.as_str() else {
                    return Err(invalid("custom_fields.single_choice", "must be a string"));
                };
                if !self.options.iter().any(|option| option == value) {
                    return Err(invalid(
                        "custom_fields.single_choice",
                        "must be one configured option",
                    ));
                }
                Ok(())
            }
            ResourceIndexCustomFieldFormat::MultiChoice => {
                validate_custom_string_array(self, value, Some(&self.options))
            }
        }
    }
}

impl ResourceIndexSystemFieldDefinition {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("system_field.field_id", &self.field_id)?;
        validate_display_text("system_field.display_name", &self.display_name, 128)
    }
}

impl ResourceIndexScheme {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != RESOURCE_INDEX_SCHEME_SCHEMA_VERSION
            || self.revision == 0
            || self.updated_at_unix_ms == 0
        {
            return Err(invalid(
                "index_scheme",
                "contains an unsupported schema or invalid revision",
            ));
        }
        validate_resource_index_profile_id("index_scheme.profile_id", &self.profile_id)?;
        validate_resource_index_max_output_tokens(self.default_max_output_tokens)?;
        validate_resource_stage1_task_timeout_seconds(self.stage1_task_timeout_seconds)?;
        self.prompt_catalog.validate()?;
        self.stage1_direct_prompt_catalog.validate()?;
        validate_prompt("index_scheme.prompt", &self.prompt)?;
        validate_custom_field_definitions(&self.custom_fields)?;
        validate_resource_index_classification_definitions(&self.classification_definitions)?;
        validate_resource_index_review_acknowledgements(&self.review_acknowledgements)?;
        let mut ids = BTreeSet::new();
        for field in &self.system_fields {
            field.validate()?;
            if !ids.insert(field.field_id.as_str()) {
                return Err(invalid(
                    "index_scheme.system_fields",
                    "contains duplicate field identifiers",
                ));
            }
        }
        if self
            .custom_fields
            .iter()
            .any(|field| ids.contains(field.field_id.as_str()))
        {
            return Err(invalid(
                "index_scheme.custom_fields",
                "cannot shadow a system field",
            ));
        }
        Ok(())
    }

    pub fn validate_custom_values(
        &self,
        values: &BTreeMap<String, Value>,
    ) -> Result<(), ContractValidationError> {
        if values.len() != self.custom_fields.len() {
            return Err(invalid(
                "custom_fields",
                "must contain exactly the configured custom fields",
            ));
        }
        for field in &self.custom_fields {
            let Some(value) = values.get(&field.field_id) else {
                return Err(invalid("custom_fields", "is missing one configured field"));
            };
            field.validate_value(value)?;
        }
        if values.keys().any(|key| {
            !self
                .custom_fields
                .iter()
                .any(|field| &field.field_id == key)
        }) {
            return Err(invalid("custom_fields", "contains an unknown field"));
        }
        Ok(())
    }
}

pub fn validate_resource_index_custom_values(
    fields: &[ResourceIndexCustomFieldDefinition],
    values: &BTreeMap<String, Value>,
) -> Result<(), ContractValidationError> {
    validate_custom_field_definitions(fields)?;
    if values.len() != fields.len() {
        return Err(invalid(
            "custom_fields",
            "must contain exactly the configured custom fields",
        ));
    }
    for field in fields {
        let Some(value) = values.get(&field.field_id) else {
            return Err(invalid("custom_fields", "is missing one configured field"));
        };
        field.validate_value(value)?;
    }
    if values
        .keys()
        .any(|key| !fields.iter().any(|field| &field.field_id == key))
    {
        return Err(invalid("custom_fields", "contains an unknown field"));
    }
    Ok(())
}

impl ResourceIndexSchemeSaveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.expected_revision == 0 {
            return Err(invalid(
                "expected_revision",
                "must identify the index scheme being edited",
            ));
        }
        validate_resource_index_profile_id("profile_id", &self.profile_id)?;
        validate_resource_index_max_output_tokens(self.default_max_output_tokens)?;
        validate_resource_stage1_task_timeout_seconds(self.stage1_task_timeout_seconds)?;
        if self.prompt_edits.len() > RESOURCE_INDEX_PROMPT_CATALOG_MAX_TEMPLATES {
            return Err(invalid("prompt_edits", "contains too many prompt edits"));
        }
        let mut prompt_ids = BTreeSet::new();
        for edit in &self.prompt_edits {
            edit.validate()?;
            if !prompt_ids.insert(edit.prompt_id.as_str()) {
                return Err(invalid("prompt_edits", "contains duplicate prompt ids"));
            }
        }
        if self.stage1_direct_prompt_edits.len()
            > crate::resource_stage1_prompt::RESOURCE_STAGE1_DIRECT_PROMPT_TEMPLATE_COUNT
        {
            return Err(invalid(
                "stage1_direct_prompt_edits",
                "contains too many prompt edits",
            ));
        }
        if self.reset_stage1_direct_prompts && !self.stage1_direct_prompt_edits.is_empty() {
            return Err(invalid(
                "stage1_direct_prompt_edits",
                "must be empty when restoring the default templates",
            ));
        }
        let mut stage1_prompt_ids = BTreeSet::new();
        for edit in &self.stage1_direct_prompt_edits {
            edit.validate()?;
            if !stage1_prompt_ids.insert(edit.prompt_id.as_str()) {
                return Err(invalid(
                    "stage1_direct_prompt_edits",
                    "contains duplicate prompt ids",
                ));
            }
        }
        validate_new_staged_prompt("prompt", &self.prompt)?;
        validate_custom_field_definitions(&self.custom_fields)?;
        validate_resource_index_classification_definitions(&self.classification_definitions)?;
        validate_resource_index_review_acknowledgements(&self.review_acknowledgements)?;
        for field in &self.custom_fields {
            validate_display_text("custom_field.explanation", &field.explanation, 2_048)?;
            validate_display_text("custom_field.instructions", &field.instructions, 2_048)?;
        }
        Ok(())
    }
}

fn validate_resource_index_review_acknowledgements(
    acknowledgements: &[ResourceIndexReviewAcknowledgement],
) -> Result<(), ContractValidationError> {
    if acknowledgements.len() > RESOURCE_INDEX_SCHEME_MAX_REVIEW_ACKNOWLEDGEMENTS {
        return Err(invalid(
            "review_acknowledgements",
            "contains too many persisted review acknowledgements",
        ));
    }
    let mut previous_entry_id: Option<&str> = None;
    for acknowledgement in acknowledgements {
        validate_opaque_id("review_acknowledgement.entry_id", &acknowledgement.entry_id)?;
        if acknowledgement.fact_snapshot_revision == 0 || acknowledgement.reviewed_at_unix_ms == 0 {
            return Err(invalid(
                "review_acknowledgement",
                "must identify one reviewed fact revision and review time",
            ));
        }
        if acknowledgement
            .reviewed_item_ids
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        {
            return Err(invalid(
                "review_acknowledgement.reviewed_item_ids",
                "must use deterministic unique item identifier order",
            ));
        }
        for item_id in &acknowledgement.reviewed_item_ids {
            validate_opaque_id("review_acknowledgement.reviewed_item_id", item_id)?;
        }
        if previous_entry_id.is_some_and(|previous| previous >= acknowledgement.entry_id.as_str()) {
            return Err(invalid(
                "review_acknowledgements",
                "must use deterministic unique entry identifier order",
            ));
        }
        previous_entry_id = Some(acknowledgement.entry_id.as_str());
    }
    Ok(())
}

impl ResourceManagerSourceRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_relative_ref("source.relative_ref", &self.relative_ref, true)?;
        validate_token("source.role", &self.role, 64)
    }
}

impl ResourceManagerTechnicalFacet {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Image {
                width_px,
                height_px,
                bit_depth,
                color_space,
                frame_count,
                ..
            } => {
                if *width_px == 0
                    || *height_px == 0
                    || bit_depth == &Some(0)
                    || frame_count == &Some(0)
                {
                    return Err(invalid("image_facts", "contain zero-valued dimensions"));
                }
                validate_optional_text("color_space", color_space, 128)
            }
            Self::Audio {
                duration_ms,
                container,
                codec,
                sample_rate_hz,
                bit_depth,
                channels,
                bitrate_bps,
                ..
            } => {
                validate_optional_positive("audio.duration_ms", *duration_ms)?;
                validate_optional_positive("audio.bitrate_bps", *bitrate_bps)?;
                if sample_rate_hz == &Some(0) || bit_depth == &Some(0) || channels == &Some(0) {
                    return Err(invalid("audio_facts", "contain zero-valued quality facts"));
                }
                validate_optional_text("audio.container", container, 128)?;
                validate_optional_text("audio.codec", codec, 128)
            }
            Self::Video {
                duration_ms,
                width_px,
                height_px,
                container,
                video_codec,
                audio_codec,
                frame_rate_numerator,
                frame_rate_denominator,
                bitrate_bps,
                ..
            } => {
                validate_optional_positive("video.duration_ms", *duration_ms)?;
                validate_optional_positive("video.bitrate_bps", *bitrate_bps)?;
                if width_px == &Some(0)
                    || height_px == &Some(0)
                    || frame_rate_numerator == &Some(0)
                    || frame_rate_denominator == &Some(0)
                    || frame_rate_numerator.is_some() != frame_rate_denominator.is_some()
                {
                    return Err(invalid(
                        "video_facts",
                        "contain invalid dimensions or frame rate",
                    ));
                }
                validate_optional_text("video.container", container, 128)?;
                validate_optional_text("video.video_codec", video_codec, 128)?;
                validate_optional_text("video.audio_codec", audio_codec, 128)
            }
            Self::Document {
                format, page_count, ..
            } => {
                validate_token("document.format", format, 64)?;
                if page_count == &Some(0) {
                    return Err(invalid(
                        "document.page_count",
                        "must be positive when present",
                    ));
                }
                Ok(())
            }
            Self::Archive {
                format,
                compressed_bytes,
                expanded_bytes,
                entry_count,
                ..
            } => {
                validate_token("archive.format", format, 64)?;
                if compressed_bytes == &Some(0)
                    || expanded_bytes == &Some(0)
                    || entry_count == &Some(0)
                {
                    return Err(invalid("archive_facts", "contain zero-valued facts"));
                }
                Ok(())
            }
            Self::Software {
                platforms,
                architectures,
                version,
                installer_kind,
            } => {
                validate_string_set("software.platforms", platforms, 32, 64)?;
                validate_string_set("software.architectures", architectures, 32, 64)?;
                validate_optional_text("software.version", version, 128)?;
                validate_optional_text("software.installer_kind", installer_kind, 128)
            }
            Self::Generic { namespace, data } => {
                validate_identifier("generic.namespace", namespace)?;
                if !namespace.contains('.') || !data.is_object() || json_size(data)? > 65_536 {
                    return Err(invalid(
                        "generic_facet",
                        "must use one bounded namespaced object",
                    ));
                }
                Ok(())
            }
        }
    }
}

impl ResourceManagerItemLightweightTechnicalFacts {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.probe_version == 0
            || optional_time_is_invalid(self.modified_at_unix_ms)
            || !valid_lowercase_sha256(&self.source_fingerprint_sha256)
            || self.file_extension.as_deref().is_some_and(|extension| {
                extension.is_empty()
                    || extension.len() > 255
                    || extension.contains(['/', '\\', '\0'])
                    || extension != extension.to_ascii_lowercase()
            })
        {
            return Err(invalid(
                "item_lightweight_technical_facts",
                "contain invalid deterministic metadata",
            ));
        }
        let shape_is_valid = match self.kind {
            ResourceBoundaryEntryKind::File => {
                self.file_size_bytes.is_some() && self.direct_child_count.is_none()
            }
            ResourceBoundaryEntryKind::Directory => {
                self.file_extension.is_none()
                    && self.file_size_bytes.is_none()
                    && self.direct_child_count.is_some()
            }
            ResourceBoundaryEntryKind::Virtual => false,
        };
        if !shape_is_valid {
            return Err(invalid(
                "item_lightweight_technical_facts",
                "must use the file or directory field shape",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerItemScriptFacts {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.inspected_at_unix_ms == 0
            || optional_time_is_invalid(self.modified_at_unix_ms)
            || self.detected_formats.len() > 64
            || self.facets.len() > 64
        {
            return Err(invalid(
                "item_script_facts",
                "contain invalid bounded facts",
            ));
        }
        validate_string_set("detected_formats", &self.detected_formats, 64, 128)?;
        for facet in &self.facets {
            facet.validate()?;
        }
        if let Some(technical) = &self.lightweight_technical {
            technical.validate()?;
            let expected_formats = technical.file_extension.iter().cloned().collect::<Vec<_>>();
            let projection_matches = self.modified_at_unix_ms == technical.modified_at_unix_ms
                && self.detected_formats == expected_formats
                && match technical.kind {
                    ResourceBoundaryEntryKind::File => {
                        technical.file_size_bytes == Some(self.total_size_bytes)
                    }
                    ResourceBoundaryEntryKind::Directory => self.total_size_bytes == 0,
                    ResourceBoundaryEntryKind::Virtual => false,
                };
            let completeness_matches = if self.facets.is_empty() {
                self.completeness == ResourceManagerFactCompleteness::Complete
            } else {
                matches!(
                    self.completeness,
                    ResourceManagerFactCompleteness::Complete
                        | ResourceManagerFactCompleteness::Partial
                )
            };
            let legacy_projection_is_consistent = projection_matches && completeness_matches;
            if !legacy_projection_is_consistent {
                return Err(invalid(
                    "item_script_facts.lightweight_technical",
                    "must agree with the bounded legacy summary fields",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceManagerExternalReference {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_token("external_reference.source_kind", &self.source_kind, 64)?;
        validate_display_text("external_reference.label", &self.label, 255)?;
        validate_web_url("external_reference.url", &self.url)?;
        if optional_time_is_invalid(self.observed_at_unix_ms) {
            return Err(invalid(
                "external_reference.observed_at",
                "must be positive when present",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerExternalEvaluation {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_display_text("external_evaluation.source_name", &self.source_name, 255)?;
        let Some(source_url) = self.source_url.as_deref() else {
            return Err(invalid(
                "external_evaluation.source_url",
                "is required so every evaluation has a verifiable source",
            ));
        };
        validate_web_url("external_evaluation.source_url", source_url)?;
        validate_optional_text("external_evaluation.score", &self.score, 128)?;
        validate_optional_text(
            "external_evaluation.short_review",
            &self.short_review,
            4_096,
        )?;
        validate_optional_text("external_evaluation.long_review", &self.long_review, 32_768)?;
        if optional_time_is_invalid(self.observed_at_unix_ms)
            || (self.score.is_none() && self.short_review.is_none() && self.long_review.is_none())
        {
            return Err(invalid(
                "external_evaluation",
                "must contain a positive optional time and at least one evaluation value",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerItemLlmSemantics {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.names.validate()?;
        validate_optional_text("item.name", &self.name, 255)?;
        validate_string_set("item.aliases", &self.aliases, 64, 255)?;
        validate_optional_text("item.description", &self.description, 8_192)?;
        validate_optional_text("item.short_summary", &self.short_summary, 4_096)?;
        validate_optional_text("item.long_summary", &self.long_summary, 32_768)?;
        validate_optional_text("item.category", &self.category, 128)?;
        validate_string_set(
            "item.keywords",
            &self.keywords,
            RESOURCE_MANAGER_MAX_KEYWORDS,
            64,
        )?;
        validate_string_set("item.tags", &self.tags, RESOURCE_MANAGER_MAX_TAGS, 64)?;
        validate_string_set("item.creators", &self.creators, 128, 255)?;
        validate_optional_text("item.series", &self.series, 255)?;
        validate_string_set("item.languages", &self.languages, 64, 64)?;
        validate_external_references("item.external_references", &self.external_references)?;
        validate_external_evaluations("item.external_evaluations", &self.external_evaluations)?;
        validate_pipeline_field_map(&self.pipeline_fields)?;
        if let Some(provenance) = &self.provenance {
            provenance.validate()?;
        }
        Ok(())
    }
}

impl ResourceManagerItemNameSemantics {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_string_set("item.names.origin_regions", &self.origin_regions, 16, 128)?;
        validate_string_set(
            "item.names.official_original_names",
            &self.official_original_names,
            32,
            255,
        )?;
        validate_string_set("item.names.chinese_names", &self.chinese_names, 32, 255)?;
        validate_string_set("item.names.english_names", &self.english_names, 32, 255)?;
        validate_string_set("item.names.aliases", &self.aliases, 64, 255)?;
        validate_string_set(
            "item.names.edition_and_version_labels",
            &self.edition_and_version_labels,
            32,
            255,
        )
    }
}

impl ResourceManagerResourceItem {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("item_id", &self.item_id)?;
        if self.source_labels.is_empty() && self.source_refs.is_empty() {
            return Err(invalid(
                "item.source_labels",
                "must retain at least one source label or one legacy source reference",
            ));
        }
        validate_string_set("item.source_labels", &self.source_labels, 64, 255)?;
        for label in &self.source_labels {
            if looks_like_absolute_path(label) || label.contains(['/', '\\']) {
                return Err(invalid(
                    "item.source_labels",
                    "must contain boundary labels rather than paths",
                ));
            }
        }
        validate_optional_text("item.containing_group", &self.containing_group, 255)?;
        if self
            .containing_group
            .as_deref()
            .is_some_and(|group| looks_like_absolute_path(group) || group.contains(['/', '\\']))
        {
            return Err(invalid(
                "item.containing_group",
                "must be a one-level relationship label rather than a path",
            ));
        }
        validate_prompt("item.indexing_note", &self.indexing_note)?;
        if self.source_refs.len() > 4_096
            || self
                .source_refs
                .windows(2)
                .any(|pair| pair[0].relative_ref >= pair[1].relative_ref)
        {
            return Err(invalid(
                "item.source_refs",
                "must be a bounded sorted unique source list",
            ));
        }
        for source in &self.source_refs {
            source.validate()?;
        }
        self.script_facts.validate()?;
        if let Some(technical) = &self.script_facts.lightweight_technical {
            let boundary_kind_matches = matches!(
                (&self.boundary_kind, technical.kind),
                (
                    Some(ResourceBoundaryKind::SingleFile),
                    ResourceBoundaryEntryKind::File
                ) | (
                    Some(ResourceBoundaryKind::Directory),
                    ResourceBoundaryEntryKind::Directory
                )
            );
            if !boundary_kind_matches {
                return Err(invalid(
                    "item.boundary_kind",
                    "must agree with lightweight technical metadata",
                ));
            }
        }
        self.llm_semantics.validate()
    }
}

impl ResourceManagerItemSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("summary.item_id", &self.item_id)?;
        validate_display_text("summary.name", &self.name, 255)?;
        validate_optional_text("summary.category", &self.category, 128)
    }
}

impl ResourceManagerPackageScriptFacts {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_relative_ref("primary_entry_ref", &self.primary_entry_ref, true)?;
        if self.observed_at_unix_ms == 0
            || optional_time_is_invalid(self.folder_modified_at_unix_ms)
            || optional_time_is_invalid(self.indexed_folder_modified_at_unix_ms)
        {
            return Err(invalid(
                "package_script_facts",
                "contain invalid timestamps",
            ));
        }
        validate_identifier("extractor_id", &self.extractor_id)?;
        validate_token("extractor_version", &self.extractor_version, 64)
    }
}

impl ResourceManagerPackageLlmSemantics {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_string_set(
            "package.keywords",
            &self.keywords,
            RESOURCE_MANAGER_MAX_KEYWORDS,
            64,
        )?;
        validate_optional_text("package.short_summary", &self.short_summary, 4_096)?;
        validate_optional_text("package.long_summary", &self.long_summary, 32_768)?;
        validate_string_set("package.tags", &self.tags, RESOURCE_MANAGER_MAX_TAGS, 64)?;
        validate_string_set("package.aliases", &self.aliases, 64, 255)?;
        validate_string_set("package.creators", &self.creators, 128, 255)?;
        validate_optional_text("package.series", &self.series, 255)?;
        validate_string_set("package.languages", &self.languages, 64, 64)?;
        validate_external_references("package.external_references", &self.external_references)?;
        validate_external_evaluations("package.external_evaluations", &self.external_evaluations)?;
        validate_custom_field_map(&self.custom_fields)?;
        if let Some(provenance) = &self.provenance {
            provenance.validate()?;
        }
        Ok(())
    }
}

impl ResourceManagerSemanticProvenance {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("semantic.run_id", &self.run_id)?;
        validate_identifier("semantic.producer", &self.producer)?;
        validate_optional_text("semantic.model_ref", &self.model_ref, 255)?;
        if self.generated_at_unix_ms == 0 {
            return Err(invalid("semantic.generated_at", "must be positive"));
        }
        Ok(())
    }
}

impl ResourceManagerResourceInfo {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("entry_id", &self.entry_id)?;
        if self.resource_id == 0
            || self.record_revision == 0
            || self.credential_revision == 0
            || self.credential_updated_at_unix_ms == 0
            || optional_time_is_invalid(self.credential_modified_at_unix_ms)
            || self.credential_size_bytes == Some(0)
            || self.index_document_revision == Some(0)
            || optional_time_is_invalid(self.indexed_at_unix_ms)
        {
            return Err(invalid(
                "resource_manager_resource",
                "contains invalid internal identity or timestamp fields",
            ));
        }
        validate_display_text("package_name", &self.package_name, 255)?;
        validate_absolute_path("absolute_folder_path", &self.absolute_folder_path)?;
        validate_absolute_path("credential_absolute_path", &self.credential_absolute_path)?;
        validate_file_name("credential_file_name", &self.credential_file_name)?;
        if path_file_name(&self.credential_absolute_path)
            != Some(self.credential_file_name.as_str())
        {
            return Err(invalid(
                "credential_absolute_path",
                "must end with credential_file_name",
            ));
        }
        self.script_facts.validate()?;
        self.llm_semantics.validate()?;
        self.index_execution.validate()?;
        if self.source_issue.is_some() && self.status != ResourceManagerIndexStatus::Unavailable {
            return Err(invalid(
                "resource_manager_source_issue",
                "may only accompany an unavailable resource",
            ));
        }
        if self.total_size_bytes != self.script_facts.total_size_bytes
            || self.category != self.llm_semantics.category
            || self.keywords != self.llm_semantics.keywords
        {
            return Err(invalid(
                "resource_manager_projection",
                "must project the isolated script and LLM fields exactly",
            ));
        }
        let expected_latest = self
            .script_facts
            .indexed_folder_modified_at_unix_ms
            .zip(self.script_facts.folder_modified_at_unix_ms)
            .map(|(indexed, current)| indexed == current);
        if self.is_latest != expected_latest {
            return Err(invalid(
                "is_latest",
                "must compare indexed and observed folder timestamps",
            ));
        }
        if self.items.len() > RESOURCE_MANAGER_MAX_ITEMS
            || self.item_summary.len() > RESOURCE_MANAGER_MAX_ITEM_SUMMARY
            || self.item_count != self.items.len() as u64
            || self
                .items
                .windows(2)
                .any(|pair| pair[0].item_id >= pair[1].item_id)
            || self
                .item_summary
                .windows(2)
                .any(|pair| pair[0].item_id >= pair[1].item_id)
        {
            return Err(invalid(
                "resource_items",
                "must be bounded, sorted, unique, and count-consistent",
            ));
        }
        for item in &self.items {
            item.validate()?;
        }
        let item_ids = self
            .items
            .iter()
            .map(|item| item.item_id.as_str())
            .collect::<BTreeSet<_>>();
        for (item_id, metadata) in &self.user_metadata_by_item_id {
            validate_opaque_id("resource.user_metadata.item_id", item_id)?;
            if !item_ids.contains(item_id.as_str()) || metadata.is_empty() {
                return Err(invalid(
                    "resource.user_metadata",
                    "must contain only non-empty metadata for formal items",
                ));
            }
            metadata.validate()?;
        }
        for (item_id, descriptor) in &self.icon_descriptors_by_item_id {
            validate_opaque_id("resource.icon_descriptor.item_id", item_id)?;
            if !item_ids.contains(item_id.as_str()) {
                return Err(invalid(
                    "resource.icon_descriptors",
                    "must reference a formal item",
                ));
            }
            descriptor.validate()?;
        }
        for (item_id, preview) in &self.information_preview_by_item_id {
            validate_opaque_id("resource.information_preview.item_id", item_id)?;
            if !item_ids.contains(item_id.as_str()) {
                return Err(invalid(
                    "resource.information_preview",
                    "must reference a formal item",
                ));
            }
            if preview.is_empty() {
                return Err(invalid(
                    "resource.information_preview",
                    "must contain at least one usable formal field preview",
                ));
            }
            preview.validate()?;
        }
        let all_items_information_indexed =
            !self.items.is_empty() && self.items.iter().all(|item| item.information_indexed);
        if self.information_indexed != all_items_information_indexed {
            return Err(invalid(
                "resource_information_indexed",
                "must be true exactly when every formal item has a current information publication",
            ));
        }
        let all_items_knowledge_indexed =
            !self.items.is_empty() && self.items.iter().all(|item| item.knowledge_indexed);
        if self.knowledge_indexed != all_items_knowledge_indexed {
            return Err(invalid(
                "resource_knowledge_indexed",
                "must be true exactly when every formal item has a current database-index publication",
            ));
        }
        if self.stage2_admissions.len() > RESOURCE_MANAGER_MAX_ITEMS
            || self
                .stage2_admissions
                .windows(2)
                .any(|pair| pair[0].item_id >= pair[1].item_id)
            || (!self.stage2_admissions.is_empty()
                && self
                    .stage2_admissions
                    .iter()
                    .map(|admission| admission.item_id.as_str())
                    .ne(self.items.iter().map(|item| item.item_id.as_str())))
        {
            return Err(invalid(
                "resource_stage2_admissions",
                "must be empty for an unhydrated legacy catalog or cover every formal item exactly once",
            ));
        }
        for admission in &self.stage2_admissions {
            admission.validate()?;
        }
        self.index_stage.validate()?;
        if let Some(snapshot) = self.index_stage.fact_snapshot.as_ref() {
            if snapshot.credential_revision > self.credential_revision {
                return Err(invalid(
                    "resource_manager_index_stage",
                    "cannot reference a future credential revision",
                ));
            }
            if snapshot
                .item_ids
                .iter()
                .map(String::as_str)
                .ne(self.items.iter().map(|item| item.item_id.as_str()))
            {
                return Err(invalid(
                    "resource_manager_index_stage",
                    "fact snapshot items must exactly match resource items",
                ));
            }
        }
        validate_resource_index_artifact_associations(
            &self.artifact_refs,
            &self.orphaned_artifacts,
        )?;
        if self.artifact_refs.iter().any(|reference| {
            reference.item_id.as_ref().is_some_and(|item_id| {
                self.items
                    .binary_search_by(|item| item.item_id.cmp(item_id))
                    .is_err()
            })
        }) {
            return Err(invalid(
                "artifact_refs",
                "must reference an item contained by the resource",
            ));
        }
        if self.orphaned_artifacts.iter().any(|orphan| {
            let item_id = orphan
                .reference
                .item_id
                .as_deref()
                .expect("artifact orphan validation requires an item ID");
            self.items
                .binary_search_by(|item| item.item_id.as_str().cmp(item_id))
                .is_ok()
        }) {
            return Err(invalid(
                "orphaned_artifacts",
                "must reference an item absent from the resource",
            ));
        }
        for summary in &self.item_summary {
            summary.validate()?;
            let Some(item) = self
                .items
                .iter()
                .find(|item| item.item_id == summary.item_id)
            else {
                return Err(invalid("item_summary", "must reference a resource item"));
            };
            if item.llm_semantics.name.as_deref() != Some(summary.name.as_str())
                || item.llm_semantics.category != summary.category
            {
                return Err(invalid(
                    "item_summary",
                    "must project item LLM semantics exactly",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceManagerIndexExecution {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_optional_text(
            "index_execution.last_feedback_code",
            &self.last_feedback_code,
            128,
        )?;
        validate_string_set(
            "index_execution.completed_stages",
            &self.completed_stages,
            8,
            32,
        )?;
        if !matches!(
            self.max_attempts,
            RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS | RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS
        ) || self.attempt_count > self.max_attempts
            || optional_time_is_invalid(self.next_retry_at_unix_ms)
            || self.next_retry_at_unix_ms.is_some() && self.last_feedback_code.is_none()
        {
            return Err(invalid(
                "resource_manager_index_execution",
                "contains inconsistent retry feedback",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexSourceSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_display_text("source_snapshot.package_name", &self.package_name, 255)?;
        if self.credential_revision == 0
            || self.captured_at_unix_ms == 0
            || optional_time_is_invalid(self.folder_modified_at_unix_ms)
        {
            return Err(invalid("source_snapshot", "contains invalid source facts"));
        }
        Ok(())
    }
}

impl ResourceIndexDocumentProvenance {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index.run_id", &self.run_id)?;
        validate_identifier("index.pipeline_id", &self.pipeline_id)?;
        if self.pipeline_version == 0 || self.committed_at_unix_ms == 0 {
            return Err(invalid(
                "index.provenance",
                "contains invalid version or time",
            ));
        }
        validate_string_set("script_producers", &self.script_producers, 64, 128)?;
        validate_string_set("semantic_producers", &self.semantic_producers, 64, 128)
    }
}

impl ResourceIndexDocument {
    /// Returns the CAS digest for every package-owned Stage 1 fact.
    ///
    /// Item and containing-group reruns deliberately exclude this ownership
    /// domain. A whole-package rerun freezes this digest so a concurrently
    /// reviewed package fact cannot be overwritten by a later publication.
    pub fn canonical_package_facts_sha256(&self) -> Result<String, ContractValidationError> {
        self.validate()?;
        let snapshot = self.index_stage.fact_snapshot.as_ref().ok_or_else(|| {
            invalid(
                "resource_index_document.package_facts",
                "requires a published fact snapshot",
            )
        })?;
        let digest = ResourceIndexPackageFactsDigest {
            schema_id: "yichen.resource_index.package_facts_digest",
            schema_version: 1,
            source_snapshot: &self.source_snapshot,
            package_script_facts: &self.package_script_facts,
            package_semantics: &self.package_semantics,
            required_facts: snapshot
                .required_facts
                .iter()
                .filter(|fact| fact.item_id.is_none())
                .collect(),
            script_values: snapshot
                .script_values
                .iter()
                .filter(|fact| fact.item_id.is_none())
                .collect(),
            generated_values: snapshot
                .generated_values
                .iter()
                .filter(|fact| fact.item_id.is_none())
                .collect(),
            human_overrides: snapshot
                .human_overrides
                .iter()
                .filter(|fact| fact.item_id.is_none())
                .collect(),
        };
        let bytes = serde_json::to_vec(&digest).map_err(|_| {
            invalid(
                "resource_index_document.package_facts",
                "cannot be encoded for its canonical digest",
            )
        })?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_id != RESOURCE_INDEX_DOCUMENT_SCHEMA_ID
            || self.schema_version != RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION
            || self.document_revision == 0
            || self.items.len() > RESOURCE_MANAGER_MAX_ITEMS
            || self.published_sections.len() > crate::RESOURCE_INDEX_PUBLISHED_SECTION_MAX_COUNT
            || self
                .items
                .windows(2)
                .any(|pair| pair[0].item_id >= pair[1].item_id)
        {
            return Err(invalid(
                "resource_index_document",
                "contains an invalid schema, revision, or item ordering",
            ));
        }
        self.source_snapshot.validate()?;
        self.package_script_facts.validate()?;
        self.package_semantics.validate()?;
        if self.source_snapshot.folder_modified_at_unix_ms
            != self.package_script_facts.folder_modified_at_unix_ms
            || self.source_snapshot.total_size_bytes != self.package_script_facts.total_size_bytes
        {
            return Err(invalid(
                "resource_index_document",
                "source snapshot must match package script facts",
            ));
        }
        for item in &self.items {
            item.validate()?;
        }
        for section in &self.published_sections {
            if !section.is_object() {
                return Err(invalid(
                    "resource_index_document.published_sections",
                    "must contain portable JSON objects",
                ));
            }
            validate_portable_published_section(section)?;
        }
        self.index_stage.validate()?;
        if let Some(snapshot) = self.index_stage.fact_snapshot.as_ref() {
            if snapshot.credential_revision != self.source_snapshot.credential_revision {
                return Err(invalid(
                    "resource_index_document.index_stage",
                    "must reference the document credential revision",
                ));
            }
            if snapshot
                .item_ids
                .iter()
                .map(String::as_str)
                .ne(self.items.iter().map(|item| item.item_id.as_str()))
            {
                return Err(invalid(
                    "resource_index_document.index_stage",
                    "fact snapshot items must exactly match document items",
                ));
            }
        }
        validate_resource_index_artifact_associations(
            &self.artifact_refs,
            &self.orphaned_artifacts,
        )?;
        if self.artifact_refs.iter().any(|reference| {
            reference.item_id.as_ref().is_some_and(|item_id| {
                self.items
                    .binary_search_by(|item| item.item_id.cmp(item_id))
                    .is_err()
            })
        }) {
            return Err(invalid(
                "artifact_refs",
                "must reference an item contained by the index document",
            ));
        }
        if self.orphaned_artifacts.iter().any(|orphan| {
            let item_id = orphan
                .reference
                .item_id
                .as_deref()
                .expect("artifact orphan validation requires an item ID");
            self.items
                .binary_search_by(|item| item.item_id.as_str().cmp(item_id))
                .is_ok()
        }) {
            return Err(invalid(
                "orphaned_artifacts",
                "must reference an item absent from the index document",
            ));
        }
        self.provenance.validate()?;
        let mut portable = serde_json::to_value(self)
            .map_err(|_| invalid("resource_index_document", "must serialize"))?;
        portable
            .as_object_mut()
            .expect("a resource index document serializes as an object")
            .remove("published_sections");
        validate_portable_index_value(&portable)
    }
}

impl ResourceManagerCredentialAcquireResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_absolute_path(
            "credential_acquire.output_directory",
            &self.output_directory,
        )?;
        match (&self.status, &self.credential_file_name) {
            (ResourceManagerDialogStatus::Completed, Some(file_name)) => {
                validate_file_name("credential_acquire.credential_file_name", file_name)
            }
            (ResourceManagerDialogStatus::Cancelled, None) => Ok(()),
            _ => Err(invalid(
                "resource_manager_credential_acquire_result",
                "contains fields inconsistent with dialog status",
            )),
        }
    }
}

impl ResourceManagerImportDiagnostics {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let invalid_counts = || invalid("resource_manager_import_diagnostics", "contains inconsistent or unbounded rejection facts");
        if self.source_rejections.len() > 16 {
            return Err(invalid_counts());
        }
        let mut rejected = self.protected_template_count.checked_add(self.duplicate_credential_count)
            .ok_or_else(invalid_counts)?;
        for (index, rejection) in self.source_rejections.iter().enumerate() {
            if rejection.count == 0 || self.source_rejections[..index].iter().any(|previous| previous.issue == rejection.issue) {
                return Err(invalid_counts());
            }
            rejected = rejected.checked_add(rejection.count).ok_or_else(invalid_counts)?;
        }
        if self.accepted_credential_count.checked_add(rejected) != Some(self.candidate_credential_count) {
            return Err(invalid_counts());
        }
        Ok(())
    }
}

impl ResourceManagerScanReport {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let accepted = u64::try_from(self.resources.len()).map_err(|_| {
            invalid(
                "resource_manager_scan_report",
                "contains too many resources",
            )
        })?;
        if self.credential_candidate_count
            != accepted.saturating_add(self.rejected_credential_count)
            || self
                .changed_resource_count
                .saturating_add(self.unchanged_resource_count)
                != accepted
            || self
                .resources
                .windows(2)
                .any(|pair| pair[0].entry_id >= pair[1].entry_id)
        {
            return Err(invalid(
                "resource_manager_scan_report",
                "contains inconsistent counts or nondeterministic ordering",
            ));
        }
        let mut credential_paths = BTreeSet::new();
        let mut entry_ids = BTreeSet::new();
        for resource in &self.resources {
            resource.validate()?;
            if !credential_paths.insert(resource.credential_absolute_path.as_str())
                || !entry_ids.insert(resource.entry_id.as_str())
            {
                return Err(invalid(
                    "resource_manager_scan_report",
                    "contains duplicate entry IDs or credential locations",
                ));
            }
        }
        if let Some(diagnostics) = &self.import_diagnostics {
            diagnostics.validate()?;
            if diagnostics.accepted_credential_count > accepted
                || diagnostics.candidate_credential_count - diagnostics.accepted_credential_count != self.rejected_credential_count {
                return Err(invalid("resource_manager_scan_report", "contains inconsistent import rejection counts"));
            }
        }
        Ok(())
    }
}

impl ResourceManagerScanScope {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("scan_scope_id", &self.scan_scope_id)?;
        validate_display_text("root_display_name", &self.root_display_name, 255)?;
        if self.activated_at_unix_ms == 0 || self.generation == 0 {
            return Err(invalid(
                "resource_manager_scan_scope",
                "contains invalid activation fields",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.scope.validate()?;
        self.report.validate()?;
        let invalid_shape = match self.kind {
            ResourceManagerSnapshotKind::Discovery => self.report.scanned_directory_count == 0,
            ResourceManagerSnapshotKind::KnownCredentialRefresh
            | ResourceManagerSnapshotKind::CatalogRestore => {
                self.report.scanned_directory_count != 0
                    || self.report.rejected_credential_count != 0
                    || self.report.import_diagnostics.is_some()
            }
        };
        if invalid_shape || self.refreshed_at_unix_ms < self.scope.activated_at_unix_ms {
            return Err(invalid(
                "resource_manager_snapshot",
                "contains fields inconsistent with its refresh kind",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerScanResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match (&self.status, &self.snapshot) {
            (ResourceManagerDialogStatus::Completed, Some(snapshot)) => snapshot.validate(),
            (ResourceManagerDialogStatus::Cancelled, None) => Ok(()),
            _ => Err(invalid(
                "resource_manager_scan_result",
                "contains fields inconsistent with dialog status",
            )),
        }
    }
}

impl ResourceManagerRegisterFileResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("register_file.entry_id", &self.entry_id)?;
        if self.resource_id == 0 || self.boundary_kind != ResourceBoundaryKind::SingleFile {
            return Err(invalid(
                "resource_manager_register_file_result",
                "must identify one persisted single-file catalog resource",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerRefreshResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.snapshot.validate()
    }
}

impl ResourceManagerRemoveMissingResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.scope.validate()?;
        if self.removed_at_unix_ms < self.scope.activated_at_unix_ms
            || self.removed_entry_ids.is_empty()
            || self
                .removed_entry_ids
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
            || self
                .resources
                .windows(2)
                .any(|pair| pair[0].entry_id >= pair[1].entry_id)
        {
            return Err(invalid(
                "remove_missing_result",
                "contains an invalid scope, timestamp, or ordering",
            ));
        }
        for resource in &self.resources {
            resource.validate()?;
            if self
                .removed_entry_ids
                .binary_search(&resource.entry_id)
                .is_ok()
            {
                return Err(invalid(
                    "remove_missing_result",
                    "still contains a removed entry",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceManagerInvalidCredentialResolveResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.scope.validate()?;
        validate_opaque_id("invalid_credential_resolve_result.entry_id", &self.entry_id)?;
        if self.resolved_at_unix_ms < self.scope.activated_at_unix_ms
            || self
                .resources
                .windows(2)
                .any(|pair| pair[0].entry_id >= pair[1].entry_id)
        {
            return Err(invalid(
                "invalid_credential_resolve_result",
                "contains an invalid scope, timestamp, or resource ordering",
            ));
        }
        for resource in &self.resources {
            resource.validate()?;
        }
        let resolved = self
            .resources
            .binary_search_by(|resource| resource.entry_id.cmp(&self.entry_id));
        match self.action {
            ResourceManagerInvalidCredentialAction::Delete if resolved.is_err() => Ok(()),
            ResourceManagerInvalidCredentialAction::ReplaceEmpty => {
                let resource = resolved
                    .ok()
                    .and_then(|index| self.resources.get(index))
                    .ok_or_else(|| {
                        invalid(
                            "invalid_credential_resolve_result",
                            "must retain the replaced catalog entry",
                        )
                    })?;
                if resource.source_issue.is_none()
                    && resource.status == ResourceManagerIndexStatus::Unindexed
                    && resource.index_stage.fact_snapshot.is_none()
                {
                    Ok(())
                } else {
                    Err(invalid(
                        "invalid_credential_resolve_result",
                        "replacement must be one clean empty credential projection",
                    ))
                }
            }
            _ => Err(invalid(
                "invalid_credential_resolve_result",
                "delete must remove only the selected catalog entry",
            )),
        }
    }
}

impl ResourceManagerCatalogLoadRequest {
    pub const fn validate(&self) -> Result<(), ContractValidationError> {
        Ok(())
    }
}

impl ResourceManagerCatalogLoadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.scope.validate()?;
        if self.loaded_at_unix_ms < self.scope.activated_at_unix_ms
            || self.database_published_at_unix_ms == Some(0)
            || self
                .database_published_at_unix_ms
                .is_some_and(|published| published > self.loaded_at_unix_ms)
            || self
                .resources
                .windows(2)
                .any(|pair| pair[0].entry_id >= pair[1].entry_id)
        {
            return Err(invalid(
                "catalog_load_result",
                "contains invalid load state",
            ));
        }
        for resource in &self.resources {
            resource.validate()?;
        }
        Ok(())
    }
}

impl ResourceManagerItemUserMetadata {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_optional_text(
            "local_item_user_metadata.display_name",
            &self.display_name,
            255,
        )?;
        validate_string_set(
            "local_item_user_metadata.tags",
            &self.tags,
            RESOURCE_MANAGER_MAX_TAGS,
            64,
        )?;
        if self.icon_source_path.as_ref().is_some_and(|path| {
            path.is_empty()
                || path.len() > 4096
                || path.contains('\0')
                || path.starts_with("http://")
                || path.starts_with("https://")
        }) {
            return Err(invalid(
                "local_item_user_metadata.icon_source_path",
                "must be a bounded local filesystem path",
            ));
        }
        Ok(())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.display_name.is_none() && self.tags.is_empty() && self.icon_source_path.is_none()
    }
}

impl ResourceManagerItemIconChange {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Keep | Self::Clear => Ok(()),
            Self::PickerItemRef { item_ref } => {
                validate_opaque_id("local_item_icon_change.item_ref", item_ref)
            }
        }
    }
}

impl ResourceManagerItemIconDescriptor {
    pub const fn validate(&self) -> Result<(), ContractValidationError> {
        Ok(())
    }
}

impl ResourceManagerQuotedSourcePreview {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_display_text("information_preview.quoted_source.kind", &self.kind, 512)?;
        validate_display_text("information_preview.quoted_source.title", &self.title, 512)?;
        validate_optional_text(
            "information_preview.quoted_source.author",
            &self.author,
            512,
        )?;
        validate_web_url("information_preview.quoted_source.url", &self.url)?;
        validate_display_text(
            "information_preview.quoted_source.full_text",
            &self.full_text,
            512,
        )
    }
}

impl ResourceManagerItemInformationPreview {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(value) = &self.resource_definition {
            validate_display_text("information_preview.resource_definition", value, 512)?;
        }
        if let Some(value) = &self.encyclopedia_article {
            validate_display_text("information_preview.encyclopedia_article", value, 512)?;
        }
        if let Some(value) = &self.comment {
            value.validate()?;
        }
        if let Some(value) = &self.text_academic_assessment {
            value.validate()?;
        }
        Ok(())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.resource_definition.is_none()
            && self.encyclopedia_article.is_none()
            && self.comment.is_none()
            && self.text_academic_assessment.is_none()
    }
}

impl ResourceManagerLocalDetailGetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("local_detail.entry_id", &self.entry_id)
    }
}

fn validate_local_detail_result(
    resource: &ResourceManagerResourceInfo,
    catalog_generation: u64,
    user_metadata_by_item_id: &BTreeMap<String, ResourceManagerItemUserMetadata>,
    icon_descriptors_by_item_id: &BTreeMap<String, ResourceManagerItemIconDescriptor>,
    presentation_revision: u64,
) -> Result<(), ContractValidationError> {
    resource.validate()?;
    if catalog_generation == 0 {
        return Err(invalid(
            "local_detail.catalog_generation",
            "must be positive",
        ));
    }
    let item_ids = resource
        .items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<BTreeSet<_>>();
    for (item_id, metadata) in user_metadata_by_item_id {
        validate_opaque_id("local_detail.user_metadata.item_id", item_id)?;
        if !item_ids.contains(item_id.as_str()) || metadata.is_empty() {
            return Err(invalid(
                "local_detail.user_metadata",
                "must contain only non-empty metadata for formal items",
            ));
        }
        metadata.validate()?;
    }
    if resource.user_metadata_by_item_id != *user_metadata_by_item_id {
        return Err(invalid(
            "local_detail.user_metadata",
            "must match the resource catalog projection",
        ));
    }
    if icon_descriptors_by_item_id.len() != item_ids.len() {
        return Err(invalid(
            "local_detail.icon_descriptors",
            "must describe every formal item exactly once",
        ));
    }
    for (item_id, descriptor) in icon_descriptors_by_item_id {
        validate_opaque_id("local_detail.icon_descriptor.item_id", item_id)?;
        let custom = user_metadata_by_item_id
            .get(item_id)
            .and_then(|metadata| metadata.icon_source_path.as_ref())
            .is_some();
        if !item_ids.contains(item_id.as_str())
            || descriptor.has_custom_icon != custom
            || descriptor.presentation_revision != presentation_revision
        {
            return Err(invalid(
                "local_detail.icon_descriptors",
                "must match formal items and the current presentation revision",
            ));
        }
        descriptor.validate()?;
    }
    Ok(())
}

impl ResourceManagerLocalDetailResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_local_detail_result(
            &self.resource,
            self.catalog_generation,
            &self.user_metadata_by_item_id,
            &self.icon_descriptors_by_item_id,
            self.presentation_revision,
        )
    }
}

impl ResourceManagerLocalItemUserMetadataUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("local_item_user_metadata.entry_id", &self.entry_id)?;
        validate_opaque_id("local_item_user_metadata.item_id", &self.item_id)?;
        if self.expected_catalog_generation == 0
            || self.expected_record_revision == 0
            || self.expected_credential_revision == 0
        {
            return Err(invalid(
                "local_item_user_metadata.expected_revision",
                "must be positive",
            ));
        }
        self.user_metadata.validate()?;
        if self.user_metadata.icon_source_path.is_some() {
            return Err(invalid(
                "local_item_user_metadata.icon_source_path",
                "must be changed through icon_change",
            ));
        }
        self.icon_change.validate()
    }
}

impl ResourceManagerLocalItemUserMetadataUpdateResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_local_detail_result(
            &self.resource,
            self.catalog_generation,
            &self.user_metadata_by_item_id,
            &self.icon_descriptors_by_item_id,
            self.presentation_revision,
        )
    }
}

impl ResourceManagerLocalItemIconPreviewRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("local_item_icon_preview.entry_id", &self.entry_id)?;
        validate_opaque_id("local_item_icon_preview.item_id", &self.item_id)
    }
}

impl ResourceManagerLocalItemIconPreviewResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        const MAX_ENCODED_ICON_BYTES: usize = 8 * 1024 * 1024 * 4 / 3 + 8;
        if !matches!(
            self.media_type.as_str(),
            "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "image/bmp"
        ) || self.bytes_base64.is_empty()
            || self.bytes_base64.len() > MAX_ENCODED_ICON_BYTES
            || !self
                .bytes_base64
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
        {
            return Err(invalid(
                "local_item_icon_preview",
                "must contain one bounded supported image",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerLogicLoadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match (self.scope, self.folder_id) {
            (ResourceManagerLogicDirectoryScope::Folder, Some(folder_id)) if folder_id > 0 => {
                Ok(())
            }
            (ResourceManagerLogicDirectoryScope::Folder, _) => {
                Err(invalid("folder_id", "must identify the selected folder"))
            }
            (_, None) => Ok(()),
            (_, Some(_)) => Err(invalid(
                "folder_id",
                "is only valid for the folder directory scope",
            )),
        }
    }
}

impl ResourceManagerLogicFolder {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.folder_id == 0 || self.parent_folder_id == Some(0) {
            return Err(invalid("logic_folder", "folder IDs must be positive"));
        }
        if self.parent_folder_id == Some(self.folder_id) {
            return Err(invalid("logic_folder", "cannot parent itself"));
        }
        validate_logic_folder_name(&self.name)
    }
}

impl ResourceManagerLogicFolderEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        ResourceManagerLogicFolder {
            folder_id: self.folder_id,
            parent_folder_id: self.parent_folder_id,
            name: self.name.clone(),
        }
        .validate()
    }
}

impl ResourceManagerLogicPackageSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 || self.folder_id == Some(0) {
            return Err(invalid("logic_package", "IDs must be positive"));
        }
        validate_logic_display_name("logic_package.display_name", &self.display_name)
    }
}

impl ResourceManagerLogicLoadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.unclassified_package_count > self.total_package_count {
            return Err(invalid(
                "logic_load_result",
                "unclassified count exceeds the total package count",
            ));
        }
        match self.scope {
            ResourceManagerLogicDirectoryScope::Folder => {
                let current = self
                    .current_folder
                    .as_ref()
                    .ok_or_else(|| invalid("logic_load_result.current_folder", "is required"))?;
                if self.breadcrumbs.last() != Some(current) {
                    return Err(invalid(
                        "logic_load_result.breadcrumbs",
                        "must end at the current folder",
                    ));
                }
            }
            _ if self.current_folder.is_some() || !self.breadcrumbs.is_empty() => {
                return Err(invalid(
                    "logic_load_result",
                    "built-in scopes cannot carry a current folder",
                ));
            }
            _ => {}
        }
        let mut breadcrumb_ids = BTreeSet::new();
        for (index, folder) in self.breadcrumbs.iter().enumerate() {
            folder.validate()?;
            if !breadcrumb_ids.insert(folder.folder_id) {
                return Err(invalid(
                    "logic_load_result.breadcrumbs",
                    "contains a repeated folder ID",
                ));
            }
            let expected_parent = index
                .checked_sub(1)
                .and_then(|previous| self.breadcrumbs.get(previous))
                .map(|parent| parent.folder_id);
            if folder.parent_folder_id != expected_parent {
                return Err(invalid(
                    "logic_load_result.breadcrumbs",
                    "must form one continuous parent chain",
                ));
            }
        }
        let expected_parent = self.current_folder.as_ref().map(|folder| folder.folder_id);
        let mut folder_ids = BTreeSet::new();
        for folder in &self.folders {
            folder.validate()?;
            if folder.parent_folder_id != expected_parent
                || breadcrumb_ids.contains(&folder.folder_id)
                || !folder_ids.insert(folder.folder_id)
            {
                return Err(invalid(
                    "logic_load_result.folders",
                    "must contain unique direct children",
                ));
            }
        }
        let mut resource_ids = BTreeSet::new();
        for package in &self.packages {
            package.validate()?;
            if !resource_ids.insert(package.resource_id) {
                return Err(invalid(
                    "logic_load_result.packages",
                    "contains duplicate resource IDs",
                ));
            }
            match self.scope {
                ResourceManagerLogicDirectoryScope::Unclassified if package.folder_id.is_some() => {
                    return Err(invalid(
                        "logic_load_result.packages",
                        "unclassified packages cannot have a folder",
                    ));
                }
                ResourceManagerLogicDirectoryScope::Folder
                    if package.folder_id != expected_parent =>
                {
                    return Err(invalid(
                        "logic_load_result.packages",
                        "package is not in the selected folder",
                    ));
                }
                ResourceManagerLogicDirectoryScope::Root => {
                    return Err(invalid(
                        "logic_load_result.packages",
                        "the root scope contains only built-in nodes and folders",
                    ));
                }
                _ => {}
            }
        }
        if (self.scope == ResourceManagerLogicDirectoryScope::All
            && self.packages.len() as u64 != self.total_package_count)
            || (self.scope == ResourceManagerLogicDirectoryScope::Unclassified
                && self.packages.len() as u64 != self.unclassified_package_count)
        {
            return Err(invalid(
                "logic_load_result.packages",
                "does not match the selected built-in scope count",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerLogicFolderCatalogLoadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        Ok(())
    }
}

impl ResourceManagerLogicFolderCatalogLoadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let mut parents = BTreeMap::new();
        for folder in &self.folders {
            folder.validate()?;
            if parents
                .insert(folder.folder_id, folder.parent_folder_id)
                .is_some()
            {
                return Err(invalid(
                    "logic_folder_catalog.folders",
                    "contains a duplicate folder ID",
                ));
            }
        }
        if parents
            .values()
            .flatten()
            .any(|parent| !parents.contains_key(parent))
        {
            return Err(invalid(
                "logic_folder_catalog.folders",
                "contains a missing parent folder",
            ));
        }
        let mut state = BTreeMap::<u64, u8>::new();
        for folder_id in parents.keys().copied() {
            if state.get(&folder_id) == Some(&2) {
                continue;
            }
            let mut path = Vec::new();
            let mut cursor = Some(folder_id);
            while let Some(current) = cursor {
                match state.get(&current).copied() {
                    Some(2) => break,
                    Some(1) => {
                        return Err(invalid(
                            "logic_folder_catalog.folders",
                            "contains a folder cycle",
                        ));
                    }
                    _ => {
                        state.insert(current, 1);
                        path.push(current);
                        cursor = parents.get(&current).copied().flatten();
                    }
                }
            }
            for current in path {
                state.insert(current, 2);
            }
        }
        Ok(())
    }
}

impl ResourceManagerExternalLogicItem {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.external_resource_id == 0 {
            return Err(invalid(
                "external_logic_item.external_resource_id",
                "must be positive",
            ));
        }
        if self.folder_id == Some(0) {
            return Err(invalid(
                "external_logic_item.folder_id",
                "must be positive when present",
            ));
        }
        validate_display_text("external_logic_item.display_name", &self.display_name, 256)?;
        validate_token("external_logic_item.module_id", &self.module_id, 64)?;
        validate_token("external_logic_item.remote_status", &self.remote_status, 64)?;
        if let Some(url) = &self.canonical_url {
            validate_web_url("external_logic_item.canonical_url", url)?;
        }
        if let Some(cover_ref) = &self.cover_ref {
            validate_token("external_logic_item.cover_ref", cover_ref, 128)?;
        }
        validate_optional_text(
            "external_logic_item.usage_pipeline",
            &self.usage_pipeline,
            128,
        )
    }
}

impl ResourceManagerExternalLogicCollection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.external_resource_id == 0 {
            return Err(invalid(
                "external_logic_collection.external_resource_id",
                "must be positive",
            ));
        }
        if self.folder_id == Some(0) {
            return Err(invalid(
                "external_logic_collection.folder_id",
                "must be positive when present",
            ));
        }
        validate_display_text(
            "external_logic_collection.display_name",
            &self.display_name,
            256,
        )?;
        validate_token("external_logic_collection.module_id", &self.module_id, 64)?;
        if let Some(url) = &self.canonical_url {
            validate_web_url("external_logic_collection.canonical_url", url)?;
        }
        validate_optional_text(
            "external_logic_collection.usage_pipeline",
            &self.usage_pipeline,
            128,
        )?;
        let mut item_ids = BTreeSet::new();
        for item in &self.items {
            item.validate()?;
            if item.module_id != self.module_id {
                return Err(invalid(
                    "external_logic_collection.items",
                    "must belong to the collection module",
                ));
            }
            if !item_ids.insert((item.module_id.as_str(), item.external_resource_id)) {
                return Err(invalid(
                    "external_logic_collection.items",
                    "contains duplicate item IDs",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceManagerExternalLogicSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let mut collection_ids = BTreeSet::new();
        for collection in &self.collections {
            collection.validate()?;
            if !collection_ids.insert((
                collection.module_id.as_str(),
                collection.external_resource_id,
            )) {
                return Err(invalid(
                    "external_logic_snapshot.collections",
                    "contains duplicate collection IDs",
                ));
            }
        }
        let mut loose_ids = BTreeSet::new();
        for item in &self.loose_items {
            item.validate()?;
            if !loose_ids.insert((item.module_id.as_str(), item.external_resource_id)) {
                return Err(invalid(
                    "external_logic_snapshot.loose_items",
                    "contains duplicate item IDs",
                ));
            }
        }
        let mut member_ids = BTreeSet::new();
        for collection in &self.collections {
            for item in &collection.items {
                member_ids.insert((item.module_id.as_str(), item.external_resource_id));
            }
        }
        if loose_ids.iter().any(|id| member_ids.contains(id)) {
            return Err(invalid(
                "external_logic_snapshot",
                "an item cannot be both loose and a collection member",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerExternalLogicLoadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        Ok(())
    }
}

impl ResourceManagerExternalLogicLoadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.snapshot.validate()?;
        if self.module_status.len() > 64 {
            return Err(invalid("module_status", "too many entries"));
        }
        let mut observed_partial = false;
        for status in &self.module_status {
            validate_identifier("module_status.module_id", &status.module_id)?;
            if !matches!(
                status.status.as_str(),
                "healthy" | "degraded" | "error" | "hidden"
            ) {
                return Err(invalid("module_status", "unsupported status"));
            }
            observed_partial |= status.status != "healthy";
            if status
                .error_code
                .as_ref()
                .is_some_and(|value| value.len() > 128)
                || status
                    .error_message
                    .as_ref()
                    .is_some_and(|value| value.len() > 2_048)
            {
                return Err(invalid("module_status", "diagnostic is too long"));
            }
        }
        if self.partial != observed_partial {
            return Err(invalid("partial", "must match module health"));
        }
        Ok(())
    }
}

impl ResourceManagerLogicPackageTreeLoadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 {
            Err(invalid("resource_id", "must be positive"))
        } else {
            Ok(())
        }
    }
}

impl ResourceManagerLogicItemSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("logic_item.entry_id", &self.entry_id)?;
        validate_opaque_id("logic_item.item_id", &self.item_id)?;
        validate_logic_display_name("logic_item.display_name", &self.display_name)?;
        self.icon.validate()
    }
}

impl ResourceManagerLogicSourceGroup {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_logic_display_name("logic_group.display_name", &self.display_name)?;
        let mut item_ids = BTreeSet::new();
        for item in &self.items {
            item.validate()?;
            if !item_ids.insert(item.item_id.as_str()) {
                return Err(invalid("logic_group.items", "contains duplicate item IDs"));
            }
        }
        Ok(())
    }
}

impl ResourceManagerLogicPackageTreeLoadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 {
            return Err(invalid("resource_id", "must be positive"));
        }
        validate_logic_display_name("logic_package.display_name", &self.display_name)?;
        let mut item_ids = BTreeSet::new();
        for item in &self.root_items {
            item.validate()?;
            if !item_ids.insert(item.item_id.as_str()) {
                return Err(invalid("logic_package_tree", "contains duplicate item IDs"));
            }
        }
        let mut group_names = BTreeSet::new();
        for group in &self.groups {
            group.validate()?;
            if !group_names.insert(group.display_name.as_str()) {
                return Err(invalid(
                    "logic_package_tree.groups",
                    "contains duplicate groups",
                ));
            }
            for item in &group.items {
                if !item_ids.insert(item.item_id.as_str()) {
                    return Err(invalid("logic_package_tree", "contains duplicate item IDs"));
                }
            }
        }
        Ok(())
    }
}

impl ResourceManagerLogicFolderCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.parent_folder_id == Some(0) {
            return Err(invalid("parent_folder_id", "must be positive"));
        }
        validate_logic_folder_input_name(&self.name)
    }
}

impl ResourceManagerLogicFolderRenameRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.folder_id == 0 {
            return Err(invalid("folder_id", "must be positive"));
        }
        validate_logic_folder_input_name(&self.name)
    }
}

impl ResourceManagerLogicFolderMoveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.folder_id == 0 || self.parent_folder_id == Some(0) {
            return Err(invalid("folder_move", "folder IDs must be positive"));
        }
        if self.parent_folder_id == Some(self.folder_id) {
            return Err(invalid(
                "parent_folder_id",
                "cannot identify the moved folder",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerLogicFolderDeleteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.folder_id == 0 {
            return Err(invalid("folder_id", "must be positive"));
        }
        let has_expected_counts = self.expected_descendant_folder_count.is_some()
            && self.expected_package_location_count.is_some();
        if self.confirm_non_empty != has_expected_counts
            || self.expected_descendant_folder_count.is_some()
                != self.expected_package_location_count.is_some()
        {
            return Err(invalid(
                "folder_delete_confirmation",
                "confirmed deletion must carry both preview counts",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerLogicFolderDeleteResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.folder_id == 0 || self.deleted == self.requires_confirmation {
            return Err(invalid(
                "folder_delete_result",
                "contains an invalid delete outcome",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerLogicPackageMoveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 || self.folder_id == Some(0) {
            Err(invalid("package_move", "IDs must be positive"))
        } else {
            Ok(())
        }
    }
}

impl ResourceManagerLogicPackageMoveResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 || self.folder_id == Some(0) {
            Err(invalid("package_move_result", "IDs must be positive"))
        } else {
            Ok(())
        }
    }
}

fn validate_resource_logic_target(
    resource_id: u64,
    item_id: &Option<String>,
) -> Result<(), ContractValidationError> {
    if resource_id == 0 {
        return Err(invalid("resource_id", "must be positive"));
    }
    if let Some(item_id) = item_id {
        validate_opaque_id("item_id", item_id)?;
    }
    Ok(())
}

impl ResourceManagerLogicRevealRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_resource_logic_target(self.resource_id, &self.item_id)
    }
}

impl ResourceManagerLogicRevealResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_resource_logic_target(self.resource_id, &self.item_id)
    }
}

impl ResourceManagerLogicIndexTargetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_resource_logic_target(self.resource_id, &self.item_id)
    }
}

impl ResourceManagerLogicIndexTargetResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_resource_logic_target(self.resource_id, &self.item_id)?;
        validate_opaque_id("entry_id", &self.entry_id)
    }
}

impl ResourceManagerIndexArtifactReadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        for (field, value, maximum) in [
            ("workspace_id", self.workspace_id.as_str(), 128),
            ("entry_id", self.entry_id.as_str(), 192),
            ("artifact_id", self.artifact_id.as_str(), 128),
        ] {
            validate_token(field, value, maximum)?;
            if value.contains(['/', '\\', ':']) {
                return Err(invalid(field, "cannot contain path separators"));
            }
        }
        Ok(())
    }
}

impl ResourceManagerIndexArtifactReadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.artifact.validate()
    }
}

impl ResourceManagerForceUpdateSelection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("selection.entry_id", &self.entry_id)?;
        if self.expected_revision == 0 {
            return Err(invalid("selection.expected_revision", "must be positive"));
        }
        Ok(())
    }
}

impl ResourceManagerForceUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if !self.force
            || self.selections.is_empty()
            || self.selections.len() > RESOURCE_MANAGER_MAX_FORCE_SELECTIONS
            || self.expected_scheme_revision == 0
            || self.expected_binding_revision == 0
            || self.execution_mode.is_legacy_compatibility()
        {
            return Err(invalid(
                "force_update_request",
                "must be forced, staged, bounded, contain a selection, and fence scheme and binding revisions",
            ));
        }
        validate_new_staged_prompt("prompt", &self.prompt)?;
        let mut ids = BTreeSet::new();
        for selection in &self.selections {
            selection.validate()?;
            if !ids.insert(selection.entry_id.as_str()) {
                return Err(invalid(
                    "force_update_request",
                    "contains duplicate selections",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceManagerObsoleteFieldCleanupSelection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("obsolete_field_cleanup.selection.entry_id", &self.entry_id)?;
        if self.expected_record_revision == 0 || self.expected_credential_revision == 0 {
            return Err(invalid(
                "obsolete_field_cleanup.selection.revision",
                "must bind the current catalog and credential revisions",
            ));
        }
        if let Some(item_ids) = &self.item_ids {
            if item_ids.is_empty()
                || item_ids
                    .windows(2)
                    .any(|pair| pair[0].as_str() >= pair[1].as_str())
            {
                return Err(invalid(
                    "obsolete_field_cleanup.selection.item_ids",
                    "must be a non-empty sorted unique item selection",
                ));
            }
            for item_id in item_ids {
                validate_opaque_id("obsolete_field_cleanup.selection.item_id", item_id)?;
            }
        }
        Ok(())
    }
}

impl ResourceManagerObsoleteFieldCleanupRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.expected_catalog_generation == 0
            || self.selections.is_empty()
            || self.selections.len() > RESOURCE_MANAGER_MAX_FORCE_SELECTIONS
        {
            return Err(invalid(
                "obsolete_field_cleanup_request",
                "must contain one bounded explicit catalog selection",
            ));
        }
        let mut entry_ids = BTreeSet::new();
        for selection in &self.selections {
            selection.validate()?;
            if !entry_ids.insert(selection.entry_id.as_str()) {
                return Err(invalid(
                    "obsolete_field_cleanup_request.selections",
                    "must contain unique entry IDs",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceManagerObsoleteFieldCleanupOutcome {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.resource.validate()?;
        match self.disposition {
            ResourceManagerObsoleteFieldCleanupDisposition::Applied => {
                if (self.removed_field_count == 0 && self.removed_definition_count == 0)
                    || self.removed_definition_count < self.removed_field_count
                    || self.error_code.is_some()
                {
                    return Err(invalid(
                        "obsolete_field_cleanup_outcome",
                        "an applied cleanup must report removed fields without an error",
                    ));
                }
            }
            ResourceManagerObsoleteFieldCleanupDisposition::NoChanges => {
                if self.removed_field_count != 0
                    || self.removed_definition_count != 0
                    || self.error_code.is_some()
                    || self.resource_projection_refresh_required
                {
                    return Err(invalid(
                        "obsolete_field_cleanup_outcome",
                        "an unchanged cleanup cannot report removals or an error",
                    ));
                }
            }
            ResourceManagerObsoleteFieldCleanupDisposition::Failed => {
                let Some(error_code) = self.error_code.as_deref() else {
                    return Err(invalid(
                        "obsolete_field_cleanup_outcome.error_code",
                        "is required for a failed cleanup",
                    ));
                };
                validate_token("obsolete_field_cleanup_outcome.error_code", error_code, 256)?;
                if self.removed_field_count != 0
                    || self.removed_definition_count != 0
                    || self.resource_projection_refresh_required
                {
                    return Err(invalid(
                        "obsolete_field_cleanup_outcome",
                        "a failed cleanup cannot claim removed data",
                    ));
                }
            }
        }
        Ok(())
    }
}

impl ResourceManagerObsoleteFieldCleanupResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.catalog_generation == 0
            || self.outcomes.is_empty()
            || self.outcomes.len() > RESOURCE_MANAGER_MAX_FORCE_SELECTIONS
        {
            return Err(invalid(
                "obsolete_field_cleanup_result",
                "must contain one bounded catalog result",
            ));
        }
        let mut entry_ids = BTreeSet::new();
        for outcome in &self.outcomes {
            outcome.validate()?;
            if !entry_ids.insert(outcome.resource.entry_id.as_str()) {
                return Err(invalid(
                    "obsolete_field_cleanup_result.outcomes",
                    "must contain unique entry IDs",
                ));
            }
        }
        if self
            .outcomes
            .iter()
            .any(|outcome| outcome.resource_projection_refresh_required)
            && !self.catalog_refresh_required
        {
            return Err(invalid(
                "obsolete_field_cleanup_result.catalog_refresh",
                "must refresh the catalog after a committed projection read failure",
            ));
        }
        match (
            self.catalog_refresh_required,
            self.catalog_error_code.as_deref(),
        ) {
            (false, None) => {}
            (true, Some(error_code)) => validate_token(
                "obsolete_field_cleanup_result.catalog_error_code",
                error_code,
                256,
            )?,
            _ => {
                return Err(invalid(
                    "obsolete_field_cleanup_result.catalog_refresh",
                    "must pair a required refresh with one catalog error code",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceManagerIndexBatch {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("batch_id", &self.batch_id)?;
        if self.resource_count == 0
            || self.resource_count > RESOURCE_MANAGER_MAX_FORCE_SELECTIONS as u64
            || self.scheme_revision == 0
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
        {
            return Err(invalid(
                "index_batch",
                "contains invalid bounded batch state",
            ));
        }
        validate_resource_index_max_output_tokens(self.default_max_output_tokens)?;
        validate_prompt("index_batch.prompt", &self.prompt)?;
        validate_custom_field_definitions(&self.custom_fields)?;
        match self.engine_selector {
            ResourceIndexBatchEngineSelector::Legacy => {
                if self.stage1_direct_prompt_catalog.is_some() {
                    return Err(invalid(
                        "index_batch.stage1_direct_prompt_catalog",
                        "is reserved for the direct Stage 1 engine",
                    ));
                }
                if self.stage1_direct_target_plan.is_some() {
                    return Err(invalid(
                        "index_batch.stage1_direct_target_plan",
                        "is reserved for the direct Stage 1 engine",
                    ));
                }
            }
            ResourceIndexBatchEngineSelector::Stage1DirectV1 => {
                let Some(direct_catalog) = &self.stage1_direct_prompt_catalog else {
                    return Err(invalid(
                        "index_batch.stage1_direct_prompt_catalog",
                        "must freeze the direct Stage 1 templates",
                    ));
                };
                direct_catalog.validate()?;
                if !self.prompt.is_empty()
                    || !self.custom_fields.is_empty()
                    || self.prompt_catalog.is_some()
                    || self.execution_mode != ResourceIndexStageExecutionMode::Automatic
                    || self.stage_workflow.is_some()
                    || self.fact_review_rerun.is_some()
                    || !self.fact_reindex_entries.is_empty()
                    || (!self.stage1_structure_only && self.pipeline_snapshot.is_none())
                {
                    return Err(invalid(
                        "index_batch.engine_selector",
                        "direct Stage 1 batches retain only the frozen package pipeline, route snapshot, and direct templates",
                    ));
                }
            }
            ResourceIndexBatchEngineSelector::Stage3KnowledgeV1 => {
                return Err(invalid(
                    "index_batch.engine_selector",
                    "Stage 3 knowledge batches are owned by their independent durable ledger",
                ));
            }
        }
        if let Some(prompt_catalog) = &self.prompt_catalog {
            if !self.prompt.is_empty() {
                return Err(invalid(
                    "index_batch.prompt",
                    "must be empty when a frozen prompt catalog owns staged task semantics",
                ));
            }
            prompt_catalog.validate()?;
        }
        if let Some(workflow) = &self.stage_workflow {
            workflow.validate_for(self.execution_mode)?;
            if self.pipeline_snapshot.is_none() || self.prompt_catalog.is_none() {
                return Err(invalid(
                    "index_batch.stage_workflow",
                    "requires frozen pipeline and prompt snapshots",
                ));
            }
        }
        if let Some(rerun) = &self.fact_review_rerun {
            rerun.validate()?;
            if self.execution_mode != ResourceIndexStageExecutionMode::FactsOnly
                || self.stage_workflow.is_some()
                || !self.force
                || self.resource_count != 1
                || self.pipeline_snapshot.is_none()
                || self.prompt_catalog.is_none()
            {
                return Err(invalid(
                    "index_batch.fact_review_rerun",
                    "requires one forced, frozen, facts-only review task",
                ));
            }
        }
        if let Some(plan) = &self.stage1_direct_target_plan {
            plan.validate()?;
            if self.engine_selector != ResourceIndexBatchEngineSelector::Stage1DirectV1
                || !self.force
                || self.resource_count != 1
                || self.execution_mode != ResourceIndexStageExecutionMode::Automatic
            {
                return Err(invalid(
                    "index_batch.stage1_direct_target_plan",
                    "requires one forced automatic direct Stage 1 resource",
                ));
            }
        }
        if !self.fact_reindex_entries.is_empty() {
            if self.fact_review_rerun.is_some()
                || self.execution_mode != ResourceIndexStageExecutionMode::FactsOnly
                || !self.force
                || self.pipeline_snapshot.is_none()
                || self.prompt_catalog.is_none()
                || self.fact_reindex_entries.len() as u64 > self.resource_count
                || self
                    .fact_reindex_entries
                    .windows(2)
                    .any(|pair| pair[0].entry_id >= pair[1].entry_id)
            {
                return Err(invalid(
                    "index_batch.fact_reindex_entries",
                    "requires unique entry-sorted frozen replacements in a forced facts batch",
                ));
            }
            for entry in &self.fact_reindex_entries {
                entry.validate()?;
            }
        }
        if let Some(snapshot) = &self.pipeline_snapshot {
            snapshot.validate()?;
        }
        self.execution_snapshot.validate()?;
        if self.execution_snapshot.route_state == ResourceIndexExecutionRouteState::WorkbenchManaged
            && (!self.stage1_structure_only
                || self.engine_selector != ResourceIndexBatchEngineSelector::Stage1DirectV1)
        {
            return Err(invalid(
                "index_batch.execution_snapshot",
                "managed Task authority is reserved for structure judgment",
            ));
        }
        if let Some(route) = &self.resolved_llm_route {
            route.validate()?;
        }
        if !self.execution_snapshot.is_legacy_unresolved() && self.resolved_llm_route.is_some() {
            return Err(invalid(
                "index_batch.resolved_llm_route",
                "is reserved for migration of legacy batches",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerStage1DirectTargetPlan {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.source_document_revision == 0
            || self.source_credential_revision == 0
            || !valid_sha256_hex(&self.source_projection_sha256)
            || self.target_item_ids.is_empty()
            || self.target_item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || self
                .target_item_ids
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(invalid(
                "index_batch.stage1_direct_target_plan",
                "must freeze positive source revisions, a projection digest, and sorted unique targets",
            ));
        }
        for item_id in &self.target_item_ids {
            validate_identifier("index_batch.stage1_direct_target_plan.item_id", item_id)?;
        }
        Ok(())
    }
}

impl ResourceManagerIndexFactReviewRerun {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.document_revision == 0
            || self.fact_snapshot_revision == 0
            || self.fact_generation == 0
            || !valid_sha256_hex(&self.source_document_sha256)
            || self.item_ids.is_empty()
            || self.item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || self.item_ids.windows(2).any(|pair| pair[0] >= pair[1])
            || self.replacement_targets.is_empty()
            || self.replacement_targets.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || self.replace_package_facts != self.expected_package_facts_sha256.is_some()
            || self
                .expected_package_facts_sha256
                .as_deref()
                .is_some_and(|digest| !valid_sha256_hex(digest))
        {
            return Err(invalid(
                "index_batch.fact_review_rerun",
                "must freeze source revisions, digest, complete items, and at least one replacement unit",
            ));
        }
        for item_id in &self.item_ids {
            validate_identifier("index_batch.fact_review_rerun.item_id", item_id)?;
        }
        let mut group_keys = BTreeSet::new();
        let mut selected_item_ids = BTreeSet::new();
        for target in &self.replacement_targets {
            target.validate()?;
            if !group_keys.insert(target.internal_group_key.as_str())
                || target.item_ids.iter().any(|item_id| {
                    self.item_ids.binary_search(item_id).is_err()
                        || !selected_item_ids.insert(item_id.as_str())
                })
            {
                return Err(invalid(
                    "index_batch.fact_review_rerun.replacement_targets",
                    "must contain unique complete logical groups within the source item set",
                ));
            }
        }
        if self.replace_package_facts && selected_item_ids.len() != self.item_ids.len() {
            return Err(invalid(
                "index_batch.fact_review_rerun.replace_package_facts",
                "requires replacement of the complete package item set",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexFactReindexEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("index_batch.fact_reindex_entries.entry_id", &self.entry_id)?;
        self.rerun.validate()
    }
}

impl ResourceManagerIndexStageWorkflow {
    fn validate_for(
        &self,
        execution_mode: ResourceIndexStageExecutionMode,
    ) -> Result<(), ContractValidationError> {
        validate_identifier("index_batch.stage_workflow.workflow_id", &self.workflow_id)?;
        let valid_stage = matches!(
            (
                self.stage_sequence,
                execution_mode,
                self.next_execution_mode
            ),
            (
                1,
                ResourceIndexStageExecutionMode::FactsOnly,
                Some(ResourceIndexStageExecutionMode::ClassificationPipeline)
            ) | (
                2,
                ResourceIndexStageExecutionMode::ClassificationPipeline,
                None
            )
        );
        if !valid_stage {
            return Err(invalid(
                "index_batch.stage_workflow",
                "must describe one explicit facts or classification stage",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexRun {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("run_id", &self.run_id)?;
        validate_identifier("run.batch_id", &self.batch_id)?;
        validate_opaque_id("run.entry_id", &self.entry_id)?;
        validate_optional_text("run.error_code", &self.error_code, 128)?;
        if let Some(invocation) = &self.llm_invocation {
            invocation.validate()?;
            let receipt_is_valid_for_status = matches!(
                self.status,
                ResourceManagerIndexRunStatus::Running
                    | ResourceManagerIndexRunStatus::WaitingForChannel
            ) || (self.status
                == ResourceManagerIndexRunStatus::Failed
                && matches!(
                    invocation.phase,
                    ResourceManagerIndexLlmInvocationPhase::Accepted
                        | ResourceManagerIndexLlmInvocationPhase::TerminalFailed
                ));
            if !receipt_is_valid_for_status {
                return Err(invalid(
                    "index_run.llm_invocation",
                    "is only valid while active, waiting to resume, or preserving a paid-call failure receipt",
                ));
            }
        }
        if let Some(plan) = &self.stage1_direct_target_plan {
            plan.validate()?;
        }
        if self.expected_revision == 0
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
            || matches!(self.status, ResourceManagerIndexRunStatus::Failed)
                != self.error_code.is_some()
        {
            return Err(invalid("index_run", "contains inconsistent run state"));
        }
        Ok(())
    }
}

impl ResourceManagerIndexLlmInvocation {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.generation == 0
            || self.generation > RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS
            || self.previous_started_steps > 32
            || self.generation_started_at_unix_ms == 0
            || self.prepared_at_unix_ms < self.generation_started_at_unix_ms
        {
            return Err(invalid(
                "index_run.llm_invocation",
                "contains invalid bounded invocation state",
            ));
        }
        self.request.validate()?;
        if self.previous_step_ids.len() != self.previous_started_steps as usize
            || self
                .previous_step_ids
                .iter()
                .any(|step_id| step_id == &self.request.step_id)
            || self.previous_step_ids.iter().collect::<BTreeSet<_>>().len()
                != self.previous_step_ids.len()
        {
            return Err(invalid(
                "index_run.llm_invocation.previous_step_ids",
                "must be unique, ordered task keys matching the step counter",
            ));
        }
        for step_id in &self.previous_step_ids {
            validate_identifier("index_run.llm_invocation.previous_step_ids", step_id)?;
        }
        match (&self.phase, &self.llm_task_id) {
            (
                ResourceManagerIndexLlmInvocationPhase::Accepted
                | ResourceManagerIndexLlmInvocationPhase::TerminalFailed,
                Some(task_id),
            ) => {
                validate_identifier("index_run.llm_invocation.llm_task_id", task_id)?;
            }
            (
                ResourceManagerIndexLlmInvocationPhase::Prepared
                | ResourceManagerIndexLlmInvocationPhase::Submitting,
                Some(_),
            ) => {
                return Err(invalid(
                    "index_run.llm_invocation",
                    "contains a task receipt inconsistent with its phase",
                ));
            }
            _ => {}
        }
        match (&self.phase, &self.terminal_error_code) {
            (ResourceManagerIndexLlmInvocationPhase::TerminalFailed, Some(code)) => {
                validate_identifier("index_run.llm_invocation.terminal_error_code", code)?;
            }
            (ResourceManagerIndexLlmInvocationPhase::TerminalFailed, None) => {
                return Err(invalid(
                    "index_run.llm_invocation.terminal_error_code",
                    "is required for a terminal invocation failure",
                ));
            }
            (_, Some(_)) => {
                return Err(invalid(
                    "index_run.llm_invocation.terminal_error_code",
                    "is only valid for a terminal invocation failure",
                ));
            }
            _ => {}
        }
        let context_size = serde_json::to_vec(&self.context)
            .map_err(|_| invalid("index_run.llm_invocation.context", "must serialize"))?
            .len();
        let context_limit = match self.context.get("schema_id").and_then(Value::as_str) {
            Some(RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID)
                if self.context.get("schema_version").and_then(Value::as_u64)
                    == Some(u64::from(RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION)) =>
            {
                RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES
            }
            Some(RESOURCE_MANAGER_INDEX_STAGED_EXECUTION_CONTEXT_SCHEMA_ID) => {
                RESOURCE_MANAGER_INDEX_STAGED_EXECUTION_CONTEXT_MAX_BYTES
            }
            _ => RESOURCE_MANAGER_INDEX_INVOCATION_CONTEXT_MAX_BYTES,
        };
        if context_size > context_limit {
            return Err(invalid(
                "index_run.llm_invocation.context",
                "exceeds the durable checkpoint limit",
            ));
        }
        Ok(())
    }
}

pub fn validate_index_batch_run_target_plans(
    batch: &ResourceManagerIndexBatch,
    runs: &[ResourceManagerIndexRun],
) -> Result<(), ContractValidationError> {
    match batch.engine_selector {
        ResourceIndexBatchEngineSelector::Legacy => {
            if runs
                .iter()
                .any(|run| run.stage1_direct_target_plan.is_some())
            {
                return Err(invalid(
                    "index_batch.stage1_direct_target_plan",
                    "legacy batches cannot carry direct Stage 1 run plans",
                ));
            }
        }
        ResourceIndexBatchEngineSelector::Stage1DirectV1 => {
            if let Some(batch_plan) = &batch.stage1_direct_target_plan {
                if runs.len() != 1
                    || runs[0]
                        .stage1_direct_target_plan
                        .as_ref()
                        .is_some_and(|run_plan| run_plan != batch_plan)
                {
                    return Err(invalid(
                        "index_batch.stage1_direct_target_plan",
                        "a historical batch plan may coexist only with the same single-run plan",
                    ));
                }
            }
        }
        ResourceIndexBatchEngineSelector::Stage3KnowledgeV1 => {
            return Err(invalid(
                "index_batch.engine_selector",
                "Stage 3 knowledge batches cannot be persisted as Stage 1 index batches",
            ));
        }
    }
    Ok(())
}

impl ResourceManagerForceUpdateResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.batch.validate()?;
        if !self.batch.force
            || self.runs.len() as u64 != self.batch.resource_count
            || self
                .runs
                .windows(2)
                .any(|pair| pair[0].entry_id >= pair[1].entry_id)
        {
            return Err(invalid(
                "force_update_result",
                "must contain one sorted run per selected resource",
            ));
        }
        for run in &self.runs {
            run.validate()?;
            if run.batch_id != self.batch.batch_id || run.status != self.batch.status {
                return Err(invalid("force_update_result", "contains a foreign run"));
            }
        }
        validate_index_batch_run_target_plans(&self.batch, &self.runs)?;
        Ok(())
    }
}

impl ResourceManagerIndexResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.batches.is_empty() {
            if self.runs.is_empty() {
                return Ok(());
            }
            return Err(invalid(
                "index_result",
                "cannot contain runs without automatic index batches",
            ));
        }
        if self.runs.is_empty()
            || self
                .runs
                .windows(2)
                .any(|pair| pair[0].entry_id >= pair[1].entry_id)
        {
            return Err(invalid(
                "index_result",
                "automatic index runs must be sorted and non-empty",
            ));
        }

        let mut batch_ids = BTreeSet::new();
        let mut run_offset = 0_usize;
        let force = self.batches[0].force;
        for batch in &self.batches {
            batch.validate()?;
            let batch_run_count = usize::try_from(batch.resource_count).map_err(|_| {
                invalid(
                    "index_result",
                    "contains an oversized automatic index batch",
                )
            })?;
            let run_end = run_offset.checked_add(batch_run_count).ok_or_else(|| {
                invalid(
                    "index_result",
                    "contains an oversized automatic index result",
                )
            })?;
            let Some(batch_runs) = self.runs.get(run_offset..run_end) else {
                return Err(invalid(
                    "index_result",
                    "automatic index batches do not cover their declared runs",
                ));
            };
            // Only the current structure Task can rebuild through this result.
            // Legacy forced updates still have their own result contract.
            let unsupported_rebuild = batch.force
                && (!batch.stage1_structure_only
                    || batch.engine_selector != ResourceIndexBatchEngineSelector::Stage1DirectV1
                    || batch.execution_snapshot.route_state
                        != ResourceIndexExecutionRouteState::WorkbenchManaged
                    || batch.pipeline_snapshot.is_some()
                    || batch.stage1_direct_target_plan.is_some()
                    || batch_runs.iter().any(|run| {
                        run.stage1_direct_target_plan.is_some() || run.llm_invocation.is_some()
                    }));
            if unsupported_rebuild
                || batch.force != force
                || !batch_ids.insert(batch.batch_id.as_str())
                || batch_runs.iter().any(|run| {
                    run.validate().is_err()
                        || run.batch_id != batch.batch_id
                        || run.status != batch.status
                })
            {
                return Err(invalid(
                    "index_result",
                    "contains an invalid or overlapping automatic index batch",
                ));
            }
            validate_index_batch_run_target_plans(batch, batch_runs)?;
            run_offset = run_end;
        }
        if run_offset != self.runs.len() {
            return Err(invalid(
                "index_result",
                "automatic index batches do not cover every run",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexControlRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index_control.batch_id", &self.batch_id)?;
        if self.expected_control_revision == 0 {
            return Err(invalid(
                "index_control.expected_control_revision",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexControlSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index_control.batch_id", &self.batch_id)?;
        validate_optional_text(
            "index_control.last_feedback_code",
            &self.last_feedback_code,
            128,
        )?;
        if self.revision == 0 || self.updated_at_unix_ms == 0 {
            return Err(invalid(
                "index_control",
                "contains an invalid revision or update time",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexRunProgress {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index_run_progress.run_id", &self.run_id)?;
        validate_identifier("index_run_progress.batch_id", &self.batch_id)?;
        validate_opaque_id("index_run_progress.entry_id", &self.entry_id)?;
        validate_identifier(
            "index_run_progress.current_stage_id",
            &self.current_stage_id,
        )?;
        validate_display_text(
            "index_run_progress.current_stage_label",
            &self.current_stage_label,
            256,
        )?;
        validate_optional_text(
            "index_run_progress.waiting_reason",
            &self.waiting_reason,
            256,
        )?;
        validate_optional_text(
            "index_run_progress.last_feedback_code",
            &self.last_feedback_code,
            128,
        )?;
        validate_optional_text(
            "index_run_progress.exact_error_path",
            &self.exact_error_path,
            1_024,
        )?;
        let expected_basis_points = self
            .completed_steps
            .saturating_mul(RESOURCE_MANAGER_INDEX_PROGRESS_BASIS_POINTS)
            / self.total_steps.max(1);
        if self.total_steps == 0
            || self.total_steps > RESOURCE_MANAGER_INDEX_MAX_PROGRESS_STEPS
            || self.completed_steps > self.total_steps
            || self.progress_basis_points != expected_basis_points
            || self.attempt_count > self.max_attempts
            || !matches!(
                self.max_attempts,
                RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS | RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS
            )
            || self.revision == 0
            || self.updated_at_unix_ms == 0
            || self
                .next_retry_at_unix_ms
                .is_some_and(|next_retry| next_retry < self.updated_at_unix_ms)
        {
            return Err(invalid(
                "index_run_progress",
                "contains invalid bounded progress state",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexItemProgress {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index_item_progress.run_id", &self.run_id)?;
        validate_opaque_id("index_item_progress.entry_id", &self.entry_id)?;
        validate_optional_text("index_item_progress.item_id", &self.item_id, 256)?;
        validate_display_text("index_item_progress.display_name", &self.display_name, 512)?;
        validate_optional_text(
            "index_item_progress.relative_path",
            &self.relative_path,
            1_024,
        )?;
        validate_optional_text(
            "index_item_progress.containing_group",
            &self.containing_group,
            512,
        )?;
        validate_identifier(
            "index_item_progress.current_stage_id",
            &self.current_stage_id,
        )?;
        validate_display_text(
            "index_item_progress.current_stage_label",
            &self.current_stage_label,
            256,
        )?;
        validate_optional_text(
            "index_item_progress.waiting_reason",
            &self.waiting_reason,
            256,
        )?;
        validate_optional_text(
            "index_item_progress.last_feedback_code",
            &self.last_feedback_code,
            128,
        )?;
        validate_optional_text(
            "index_item_progress.exact_error_path",
            &self.exact_error_path,
            1_024,
        )?;
        let expected_basis_points = self
            .completed_steps
            .saturating_mul(RESOURCE_MANAGER_INDEX_PROGRESS_BASIS_POINTS)
            / self.total_steps.max(1);
        if self.total_steps == 0
            || self.total_steps > RESOURCE_MANAGER_INDEX_MAX_PROGRESS_STEPS
            || self.completed_steps > self.total_steps
            || self.progress_basis_points != expected_basis_points
            || (self.status == ResourceManagerIndexRunStatus::Completed
                && self.completed_steps != self.total_steps)
            || self.updated_at_unix_ms == 0
        {
            return Err(invalid(
                "index_item_progress",
                "contains invalid bounded item progress state",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexBatchProgress {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index_batch_progress.batch_id", &self.batch_id)?;
        self.control.validate()?;
        validate_optional_text(
            "index_batch_progress.waiting_reason",
            &self.waiting_reason,
            256,
        )?;
        validate_optional_text(
            "index_batch_progress.last_feedback_code",
            &self.last_feedback_code,
            128,
        )?;
        validate_optional_text(
            "index_batch_progress.exact_error_path",
            &self.exact_error_path,
            1_024,
        )?;
        if self.control.batch_id != self.batch_id
            || self.total_count == 0
            || self.completed_count
                + self.failed_count
                + self.cancelled_count
                + self.active_count
                + self.waiting_count
                != self.total_count
            || self.progress_basis_points > RESOURCE_MANAGER_INDEX_PROGRESS_BASIS_POINTS
            || self.updated_at_unix_ms == 0
        {
            return Err(invalid(
                "index_batch_progress",
                "contains inconsistent aggregate counts or control state",
            ));
        }
        let current_values = [
            self.current_run_id.is_some(),
            self.current_entry_id.is_some(),
            self.current_stage_id.is_some(),
            self.current_stage_label.is_some(),
        ];
        if current_values.iter().any(|present| *present)
            && current_values.iter().any(|present| !*present)
        {
            return Err(invalid(
                "index_batch_progress.current",
                "must provide the complete current run and stage identity",
            ));
        }
        if let Some(run_id) = &self.current_run_id {
            validate_identifier("index_batch_progress.current_run_id", run_id)?;
        }
        if let Some(entry_id) = &self.current_entry_id {
            validate_opaque_id("index_batch_progress.current_entry_id", entry_id)?;
        }
        if let Some(stage_id) = &self.current_stage_id {
            validate_identifier("index_batch_progress.current_stage_id", stage_id)?;
        }
        if let Some(stage_label) = &self.current_stage_label {
            validate_display_text("index_batch_progress.current_stage_label", stage_label, 256)?;
        }
        Ok(())
    }
}

impl ResourceManagerIndexClassificationPipelineChoice {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "index_classification_pipeline.pipeline_id",
            &self.pipeline_id,
        )?;
        validate_identifier(
            "index_classification_pipeline.classification_id",
            &self.classification_id,
        )?;
        validate_display_text(
            "index_classification_pipeline.display_name",
            &self.display_name,
            128,
        )?;
        if self.pipeline_version == 0 {
            return Err(invalid(
                "index_classification_pipeline.pipeline_version",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexPendingClassificationItem {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("index_pending_classification.item_id", &self.item_id)?;
        validate_display_text(
            "index_pending_classification.rationale",
            &self.rationale,
            1_024,
        )?;
        if self.confidence_basis_points > RESOURCE_MANAGER_INDEX_PROGRESS_BASIS_POINTS {
            return Err(invalid(
                "index_pending_classification.confidence_basis_points",
                "must be a valid basis-point value",
            ));
        }
        if let Some(pipeline) = &self.suggested_pipeline {
            pipeline.validate()?;
        }
        Ok(())
    }
}

impl ResourceManagerIndexPendingClassificationConfirmation {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index_pending_classification.batch_id", &self.batch_id)?;
        validate_identifier("index_pending_classification.run_id", &self.run_id)?;
        validate_opaque_id("index_pending_classification.entry_id", &self.entry_id)?;
        if self.expected_progress_revision == 0
            || self.expected_control_revision == 0
            || self.pipeline_options.is_empty()
            || self.pipeline_options.len() > RESOURCE_INDEX_PIPELINE_MAX_PIPELINES
            || self.items.is_empty()
            || self.items.len() > RESOURCE_MANAGER_INDEX_MAX_PENDING_CONFIRMATIONS
        {
            return Err(invalid(
                "index_pending_classification",
                "contains invalid revisions or bounded item and pipeline counts",
            ));
        }
        let mut option_keys = BTreeSet::new();
        for option in &self.pipeline_options {
            option.validate()?;
            let key = (
                option.pipeline_id.as_str(),
                option.pipeline_version,
                option.classification_id.as_str(),
            );
            if !option_keys.insert(key) {
                return Err(invalid(
                    "index_pending_classification.pipeline_options",
                    "contains duplicate pipeline choices",
                ));
            }
        }
        if self.pipeline_options.windows(2).any(|pair| {
            (
                pair[0].pipeline_id.as_str(),
                pair[0].pipeline_version,
                pair[0].classification_id.as_str(),
            ) >= (
                pair[1].pipeline_id.as_str(),
                pair[1].pipeline_version,
                pair[1].classification_id.as_str(),
            )
        }) {
            return Err(invalid(
                "index_pending_classification.pipeline_options",
                "must use deterministic pipeline order",
            ));
        }
        let mut item_ids = BTreeSet::new();
        for item in &self.items {
            item.validate()?;
            if !item_ids.insert(item.item_id.as_str())
                || item
                    .suggested_pipeline
                    .as_ref()
                    .is_some_and(|pipeline| !self.pipeline_options.contains(pipeline))
            {
                return Err(invalid(
                    "index_pending_classification.items",
                    "contains duplicate items or a foreign suggestion",
                ));
            }
        }
        if self
            .items
            .windows(2)
            .any(|pair| pair[0].item_id >= pair[1].item_id)
        {
            return Err(invalid(
                "index_pending_classification.items",
                "must use deterministic item order",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexClassificationSelection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_opaque_id("index_classification_selection.item_id", &self.item_id)?;
        self.pipeline.validate()
    }
}

impl ResourceManagerIndexClassificationConfirmationRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index_classification_confirmation.batch_id", &self.batch_id)?;
        validate_identifier("index_classification_confirmation.run_id", &self.run_id)?;
        if self.expected_progress_revision == 0
            || self.expected_control_revision == 0
            || self.selections.is_empty()
            || self.selections.len() > RESOURCE_MANAGER_INDEX_MAX_PENDING_CONFIRMATIONS
        {
            return Err(invalid(
                "index_classification_confirmation",
                "must contain bounded selections and both CAS revisions",
            ));
        }
        let mut item_ids = BTreeSet::new();
        for selection in &self.selections {
            selection.validate()?;
            if !item_ids.insert(selection.item_id.as_str()) {
                return Err(invalid(
                    "index_classification_confirmation.selections",
                    "contains duplicate items",
                ));
            }
        }
        if self
            .selections
            .windows(2)
            .any(|pair| pair[0].item_id >= pair[1].item_id)
        {
            return Err(invalid(
                "index_classification_confirmation.selections",
                "must use deterministic item order",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexClassificationConfirmationResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index_classification_confirmation.batch_id", &self.batch_id)?;
        validate_identifier("index_classification_confirmation.run_id", &self.run_id)?;
        self.progress.validate()?;
        self.control.validate()?;
        if self.confirmed_item_count == 0
            || self.confirmed_item_count > RESOURCE_MANAGER_INDEX_MAX_PENDING_CONFIRMATIONS as u64
            || self.progress.batch_id != self.batch_id
            || self.progress.run_id != self.run_id
            || self.control.batch_id != self.batch_id
            || self.progress.status != ResourceManagerIndexRunStatus::WaitingForChannel
            || self.progress.next_retry_at_unix_ms.is_some()
            || self.progress.last_feedback_code.as_deref()
                != Some("resource.index_classification_confirmed")
        {
            return Err(invalid(
                "index_classification_confirmation_result",
                "contains an inconsistent requeued run or control snapshot",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexFrozenRouteActivity {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index_activity_route.channel_id", &self.channel_id)?;
        validate_identifier("index_activity_route.model_id", &self.model_id)?;
        if self.definition_fingerprint.len() != 64
            || !self
                .definition_fingerprint
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(invalid(
                "index_activity_route.definition_fingerprint",
                "must be a SHA-256 hex digest",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexRunCheckpointActivity {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index_run_checkpoint.run_id", &self.run_id)?;
        validate_identifier("index_run_checkpoint.step_id", &self.step_id)?;
        validate_identifier(
            "index_run_checkpoint.current_action_step_id",
            &self.current_action_step_id,
        )?;
        validate_identifier("index_run_checkpoint.pipeline_id", &self.pipeline_id)?;
        validate_identifier("index_run_checkpoint.node_id", &self.node_id)?;
        validate_optional_text(
            "index_run_checkpoint.pipeline_display_name",
            &self.pipeline_display_name,
            128,
        )?;
        let web_search_retry_projection_is_valid = match self.current_action_kind {
            ResourceManagerIndexCurrentActionKind::WebSearch => self
                .web_search_failure_count
                .zip(self.web_search_failure_limit)
                .is_some_and(|(failure_count, failure_limit)| {
                    failure_limit > 0 && failure_count <= failure_limit
                }),
            ResourceManagerIndexCurrentActionKind::Llm
            | ResourceManagerIndexCurrentActionKind::Commit
            | ResourceManagerIndexCurrentActionKind::Dispatch => {
                self.web_search_failure_count.is_none() && self.web_search_failure_limit.is_none()
            }
        };
        if self.invocation_generation == 0
            || !(1..=RESOURCE_MANAGER_INDEX_LEGACY_LOGICAL_LLM_MAX_CALLS)
                .contains(&self.model_call_number)
            || self.pipeline_version == 0
            || self.completed_steps > RESOURCE_MANAGER_INDEX_MAX_PROGRESS_STEPS
            || self.plan_hash.len() != 64
            || !self.plan_hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            || (self.invocation_matches_current_action
                && self.current_action_kind != ResourceManagerIndexCurrentActionKind::Llm)
            || !web_search_retry_projection_is_valid
        {
            return Err(invalid(
                "index_run_checkpoint",
                "contains an invalid invocation, plan, or checkpoint cursor",
            ));
        }
        self.frozen_route.validate()
    }
}

fn index_checkpoint_matches_progress(
    checkpoint: &ResourceManagerIndexRunCheckpointActivity,
    progress: &ResourceManagerIndexRunProgress,
) -> bool {
    if matches!(
        progress.status,
        ResourceManagerIndexRunStatus::Completed
            | ResourceManagerIndexRunStatus::Failed
            | ResourceManagerIndexRunStatus::Cancelled
    ) {
        return true;
    }

    let same_cursor = checkpoint.completed_steps == progress.completed_steps;
    let exact_node = same_cursor && checkpoint.node_id == progress.current_stage_id;
    let prepared_transition = checkpoint.invocation_phase
        == ResourceManagerIndexLlmInvocationPhase::Prepared
        && (same_cursor
            || checkpoint.completed_steps == progress.completed_steps.saturating_add(1));
    let durable_wait =
        progress.status == ResourceManagerIndexRunStatus::WaitingForChannel && same_cursor;
    let recovery_handoff = progress.status == ResourceManagerIndexRunStatus::Running
        && progress.current_stage_id == "resource.index_running"
        && same_cursor;
    let finalization = checkpoint.invocation_phase
        == ResourceManagerIndexLlmInvocationPhase::Accepted
        && checkpoint.completed_steps.checked_add(1) == Some(progress.completed_steps)
        && matches!(
            progress.current_stage_id.as_str(),
            "validate_and_commit" | "resource.index_committing"
        );

    exact_node || prepared_transition || durable_wait || recovery_handoff || finalization
}

impl ResourceManagerIndexBatchActivity {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.batch.validate()?;
        self.progress.validate()?;
        if self.batch.batch_id != self.progress.batch_id
            || self.batch.status != self.progress.status
            || self.batch.resource_count != self.progress.total_count
            || self.batch.resource_count != self.run_progress.len() as u64
            || self
                .run_progress
                .windows(2)
                .any(|pair| pair[0].entry_id >= pair[1].entry_id)
        {
            return Err(invalid(
                "index_batch_activity",
                "contains an inconsistent batch, run, or progress projection",
            ));
        }
        let mut run_ids = BTreeSet::new();
        for progress in &self.run_progress {
            progress.validate()?;
            if progress.batch_id != self.batch.batch_id || !run_ids.insert(&progress.run_id) {
                return Err(invalid(
                    "index_batch_activity",
                    "contains foreign or stale run progress",
                ));
            }
        }
        let progress_by_run = self
            .run_progress
            .iter()
            .map(|progress| (progress.run_id.as_str(), progress))
            .collect::<BTreeMap<_, _>>();
        let expected_visible_item_count = usize::try_from(
            self.item_progress_total_count
                .min(RESOURCE_MANAGER_INDEX_ACTIVITY_ITEM_WINDOW as u64),
        )
        .map_err(|_| {
            invalid(
                "index_batch_activity.item_progress",
                "contains an invalid item progress window size",
            )
        })?;
        if self.item_progress.len() != expected_visible_item_count {
            return Err(invalid(
                "index_batch_activity.item_progress",
                "must expose the exact bounded item progress window",
            ));
        }
        let progress_order = self
            .run_progress
            .iter()
            .enumerate()
            .map(|(index, progress)| (progress.run_id.as_str(), index))
            .collect::<BTreeMap<_, _>>();
        let mut previous_item_order = None;
        for item in &self.item_progress {
            item.validate()?;
            let run = progress_by_run.get(item.run_id.as_str()).ok_or_else(|| {
                invalid(
                    "index_batch_activity.item_progress",
                    "references an unknown run",
                )
            })?;
            let run_order = *progress_order
                .get(item.run_id.as_str())
                .expect("validated item progress run has an order");
            let item_order = (run_order, item.ordinal);
            if item.entry_id != run.entry_id
                || previous_item_order.is_some_and(|previous| previous >= item_order)
            {
                return Err(invalid(
                    "index_batch_activity.item_progress",
                    "contains foreign, duplicate, or non-deterministic item progress",
                ));
            }
            previous_item_order = Some(item_order);
        }
        match self.execution_route_state {
            ResourceIndexExecutionRouteState::LegacyFrozen => {
                if self
                    .batch_frozen_route
                    .as_ref()
                    .map(|route| route.selection_kind)
                    != Some(ResourceManagerIndexRouteSelectionKind::Legacy)
                {
                    return Err(invalid(
                        "index_batch_activity.batch_frozen_route",
                        "must expose legacy route provenance for a legacy frozen batch",
                    ));
                }
            }
            ResourceIndexExecutionRouteState::Frozen => {
                if self.batch_frozen_route.as_ref().is_none_or(|route| {
                    route.selection_kind == ResourceManagerIndexRouteSelectionKind::Legacy
                }) {
                    return Err(invalid(
                        "index_batch_activity.batch_frozen_route",
                        "must expose modern default or explicit route provenance for a frozen batch",
                    ));
                }
            }
            ResourceIndexExecutionRouteState::WorkbenchManaged
            | ResourceIndexExecutionRouteState::LegacyUnresolved
            | ResourceIndexExecutionRouteState::AwaitingCatalog
            | ResourceIndexExecutionRouteState::AwaitingDefault
            | ResourceIndexExecutionRouteState::AwaitingExplicit => {
                if self.batch_frozen_route.is_some() {
                    return Err(invalid(
                        "index_batch_activity.batch_frozen_route",
                        "must be absent until the batch route is frozen",
                    ));
                }
            }
        }
        if let Some(route) = &self.batch_frozen_route {
            route.validate()?;
        }
        let mut checkpoint_runs = BTreeSet::new();
        let mut previous_progress_index = None;
        for checkpoint in &self.run_checkpoints {
            checkpoint.validate()?;
            let (progress_index, progress) = self
                .run_progress
                .iter()
                .enumerate()
                .find(|(_, progress)| progress.run_id == checkpoint.run_id)
                .ok_or_else(|| {
                    invalid(
                        "index_batch_activity.run_checkpoints",
                        "references an unknown run",
                    )
                })?;
            let terminal = matches!(
                progress.status,
                ResourceManagerIndexRunStatus::Completed
                    | ResourceManagerIndexRunStatus::Failed
                    | ResourceManagerIndexRunStatus::Cancelled
            );
            if checkpoint.invocation_generation != progress.attempt_count
                || (!terminal && checkpoint.completed_steps > progress.total_steps)
                || !index_checkpoint_matches_progress(checkpoint, progress)
                || !checkpoint_runs.insert(checkpoint.run_id.as_str())
                || previous_progress_index.is_some_and(|previous| previous >= progress_index)
            {
                return Err(invalid(
                    "index_batch_activity.run_checkpoints",
                    "contains a foreign, stale, or stage-inconsistent checkpoint",
                ));
            }
            previous_progress_index = Some(progress_index);
        }
        let expected_confirmation_total = self
            .run_progress
            .iter()
            .filter(|progress| {
                progress.status == ResourceManagerIndexRunStatus::WaitingForChannel
                    && progress.last_feedback_code.as_deref()
                        == Some("resource.index_waiting_for_confirmation")
            })
            .count() as u64;
        let visible_confirmation_count = self.pending_classification_confirmations.len();
        let expected_visible_confirmation_count = usize::try_from(
            self.pending_classification_confirmation_total_count
                .min(RESOURCE_MANAGER_INDEX_ACTIVITY_CONFIRMATION_WINDOW as u64),
        )
        .map_err(|_| {
            invalid(
                "index_batch_activity.pending_classification_confirmations",
                "contains an invalid confirmation window size",
            )
        })?;
        if self.pending_classification_confirmation_total_count != expected_confirmation_total
            || self.pending_classification_confirmation_total_count > self.run_progress.len() as u64
            || visible_confirmation_count != expected_visible_confirmation_count
        {
            return Err(invalid(
                "index_batch_activity.pending_classification_confirmations",
                "must expose the exact bounded window and total pending count",
            ));
        }
        let mut confirmation_runs = BTreeSet::new();
        for confirmation in &self.pending_classification_confirmations {
            confirmation.validate()?;
            let progress = progress_by_run
                .get(confirmation.run_id.as_str())
                .ok_or_else(|| {
                    invalid(
                        "index_batch_activity.pending_classification_confirmations",
                        "references an unknown run",
                    )
                })?;
            if confirmation.batch_id != self.batch.batch_id
                || confirmation.entry_id != progress.entry_id
                || confirmation.expected_progress_revision != progress.revision
                || confirmation.expected_control_revision != self.progress.control.revision
                || progress.status != ResourceManagerIndexRunStatus::WaitingForChannel
                || progress.last_feedback_code.as_deref()
                    != Some("resource.index_waiting_for_confirmation")
                || !confirmation_runs.insert(confirmation.run_id.as_str())
            {
                return Err(invalid(
                    "index_batch_activity.pending_classification_confirmations",
                    "contains a foreign, stale, or duplicate confirmation",
                ));
            }
        }
        if self
            .pending_classification_confirmations
            .windows(2)
            .any(|pair| pair[0].run_id >= pair[1].run_id)
        {
            return Err(invalid(
                "index_batch_activity.pending_classification_confirmations",
                "must use deterministic run order",
            ));
        }
        if let Some(pipeline_id) = &self.pipeline_id {
            validate_identifier("index_batch_activity.pipeline_id", pipeline_id)?;
        }
        validate_optional_text(
            "index_batch_activity.pipeline_display_name",
            &self.pipeline_display_name,
            128,
        )?;
        if (self.pipeline_display_name.is_some() && self.pipeline_id.is_none())
            || (!self.run_checkpoints.is_empty()
                && (self.pipeline_id.is_none()
                    || self.pipeline_version.is_none()
                    || self.pipeline_fingerprint.is_none()
                    || self.execution_route_state != ResourceIndexExecutionRouteState::Frozen))
        {
            return Err(invalid(
                "index_batch_activity.pipeline",
                "must identify the frozen modern pipeline behind each run checkpoint",
            ));
        }
        if self.pipeline_version == Some(0) {
            return Err(invalid(
                "index_batch_activity.pipeline_version",
                "must be positive when present",
            ));
        }
        if let Some(fingerprint) = &self.pipeline_fingerprint {
            if fingerprint.len() != 64 || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(invalid(
                    "index_batch_activity.pipeline_fingerprint",
                    "must be a SHA-256 hex digest when present",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceManagerIndexBatchActivitySummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index_batch_activity.batch_id", &self.batch_id)?;
        if self.resource_count == 0
            || self.resource_count > RESOURCE_MANAGER_MAX_FORCE_SELECTIONS as u64
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
        {
            return Err(invalid(
                "index_batch_activity.batch",
                "contains invalid bounded batch state",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexActivityLoadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.terminal_limit == 0
            || self.terminal_limit > RESOURCE_MANAGER_INDEX_ACTIVITY_MAX_TERMINAL_BATCHES
            || self.after_revision == Some(0)
        {
            return Err(invalid(
                "index_activity_load.terminal_limit",
                "must be within the bounded recent-history limit",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexActivityLoadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.loaded_at_unix_ms == 0
            || self.snapshot_revision == 0
            || self.recommended_poll_after_ms < 250
            || self.recommended_poll_after_ms > 30_000
            || (self.unchanged && !self.activities.is_empty())
        {
            return Err(invalid(
                "index_activity_load",
                "contains invalid revision, polling, or unchanged state",
            ));
        }
        let mut batch_ids = BTreeSet::new();
        for activity in &self.activities {
            activity.validate()?;
            if !batch_ids.insert(activity.batch.batch_id.as_str()) {
                return Err(invalid(
                    "index_activity_load.activities",
                    "contains duplicate batches",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceManagerIndexProgressUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("index_progress_update.batch_id", &self.batch_id)?;
        validate_identifier("index_progress_update.run_id", &self.run_id)?;
        validate_identifier(
            "index_progress_update.current_stage_id",
            &self.current_stage_id,
        )?;
        validate_display_text(
            "index_progress_update.current_stage_label",
            &self.current_stage_label,
            256,
        )?;
        validate_optional_text(
            "index_progress_update.waiting_reason",
            &self.waiting_reason,
            256,
        )?;
        validate_optional_text(
            "index_progress_update.last_feedback_code",
            &self.last_feedback_code,
            128,
        )?;
        validate_optional_text(
            "index_progress_update.exact_error_path",
            &self.exact_error_path,
            1_024,
        )?;
        if self.expected_progress_revision == 0
            || self.total_steps == 0
            || self.total_steps > RESOURCE_MANAGER_INDEX_MAX_PROGRESS_STEPS
            || self.completed_steps > self.total_steps
        {
            return Err(invalid(
                "index_progress_update",
                "contains invalid revision or bounded step counts",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerIndexProgressUpdateResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.progress.validate()
    }
}

impl ResourceManagerIndexControlResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.control.validate()?;
        self.progress.validate()?;
        if self.control != self.progress.control {
            return Err(invalid(
                "index_control_result",
                "contains mismatched control and progress snapshots",
            ));
        }
        Ok(())
    }
}

fn validate_directory_reference_id(value: &str) -> Result<(), ContractValidationError> {
    validate_identifier("directory_reference_id", value)
}

fn validate_prompt(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() > RESOURCE_MANAGER_MAX_FORCE_PROMPT_BYTES || value.contains('\0') {
        return Err(invalid(field, "must be bounded text without NUL bytes"));
    }
    Ok(())
}

fn validate_new_staged_prompt(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    validate_prompt(field, value)?;
    if !value.is_empty() {
        return Err(invalid(
            field,
            "must be empty because new staged tasks use the frozen prompt catalog and item-owned guidance",
        ));
    }
    Ok(())
}

fn validate_custom_field_definitions(
    fields: &[ResourceIndexCustomFieldDefinition],
) -> Result<(), ContractValidationError> {
    if fields.len() > RESOURCE_INDEX_SCHEME_MAX_CUSTOM_FIELDS {
        return Err(invalid(
            "custom_fields",
            "contains too many custom field definitions",
        ));
    }
    let mut ids = BTreeSet::new();
    for field in fields {
        field.validate()?;
        if !ids.insert(field.field_id.as_str()) {
            return Err(invalid(
                "custom_fields",
                "contains duplicate field identifiers",
            ));
        }
    }
    Ok(())
}

fn validate_custom_field_options(options: &[String]) -> Result<(), ContractValidationError> {
    if options.is_empty() || options.len() > RESOURCE_INDEX_SCHEME_MAX_OPTIONS {
        return Err(invalid(
            "custom_field.options",
            "must contain a bounded non-empty option list",
        ));
    }
    validate_string_set(
        "custom_field.options",
        options,
        RESOURCE_INDEX_SCHEME_MAX_OPTIONS,
        128,
    )
}

fn validate_custom_string_array(
    field: &ResourceIndexCustomFieldDefinition,
    value: &Value,
    allowed: Option<&[String]>,
) -> Result<(), ContractValidationError> {
    let Some(values) = value.as_array() else {
        return Err(invalid("custom_fields.list", "must be a JSON array"));
    };
    if values.len() < usize::from(field.min_values) || values.len() > usize::from(field.max_values)
    {
        return Err(invalid(
            "custom_fields.list",
            "contains a number of values outside the configured bounds",
        ));
    }
    let mut unique = BTreeSet::new();
    for value in values {
        let Some(value) = value.as_str() else {
            return Err(invalid("custom_fields.list", "must contain only strings"));
        };
        if allowed.is_some() {
            validate_display_text("custom_fields.list", value, 128)?;
        } else {
            validate_custom_term("custom_fields.list", value, 128)?;
        }
        if !unique.insert(value) {
            return Err(invalid("custom_fields.list", "contains duplicate values"));
        }
        if allowed.is_some_and(|options| !options.iter().any(|option| option == value)) {
            return Err(invalid(
                "custom_fields.multi_choice",
                "contains a value outside the configured options",
            ));
        }
    }
    Ok(())
}

fn validate_custom_term(
    field: &'static str,
    value: &str,
    max: usize,
) -> Result<(), ContractValidationError> {
    validate_display_text(field, value, max)?;
    if value.chars().any(char::is_whitespace) || value.contains([';', ',', '；', '，', '、']) {
        return Err(invalid(field, "must contain one term without separators"));
    }
    Ok(())
}

fn validate_custom_field_map(
    values: &BTreeMap<String, Value>,
) -> Result<(), ContractValidationError> {
    if values.len() > RESOURCE_INDEX_SCHEME_MAX_CUSTOM_FIELDS {
        return Err(invalid("custom_fields", "contains too many fields"));
    }
    for (field_id, value) in values {
        validate_identifier("custom_fields.field_id", field_id)?;
        let encoded = serde_json::to_vec(value)
            .map_err(|_| invalid("custom_fields", "cannot be encoded as JSON"))?;
        if encoded.len() > 32_768 {
            return Err(invalid("custom_fields", "contains an oversized value"));
        }
    }
    Ok(())
}

fn validate_pipeline_field_map(
    values: &BTreeMap<String, Value>,
) -> Result<(), ContractValidationError> {
    if values.len() > RESOURCE_MANAGER_MAX_PIPELINE_FIELDS {
        return Err(invalid(
            "item.pipeline_fields",
            "contains too many compiled pipeline fields",
        ));
    }
    for (field_id, value) in values {
        validate_identifier("item.pipeline_fields.field_id", field_id)?;
        let encoded = serde_json::to_vec(value)
            .map_err(|_| invalid("item.pipeline_fields", "cannot be encoded as JSON"))?;
        if encoded.len() > 32_768 {
            return Err(invalid(
                "item.pipeline_fields",
                "contains an oversized field value",
            ));
        }
    }
    Ok(())
}

fn validate_opaque_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    validate_identifier(field, value)?;
    if looks_like_absolute_path(value) || value.contains(['/', '\\']) {
        return Err(invalid(field, "must be opaque and must not contain a path"));
    }
    Ok(())
}

fn validate_display_text(
    field: &'static str,
    value: &str,
    max: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > max || value.contains('\0') {
        return Err(invalid(field, "must be bounded visible text"));
    }
    Ok(())
}

fn validate_logic_folder_name(value: &str) -> Result<(), ContractValidationError> {
    let character_count = value.chars().count();
    if value != value.trim()
        || !(1..=128).contains(&character_count)
        || value.chars().any(char::is_control)
    {
        return Err(invalid(
            "logic_folder.name",
            "must be trimmed visible text containing 1 to 128 characters",
        ));
    }
    Ok(())
}

fn validate_logic_folder_input_name(value: &str) -> Result<(), ContractValidationError> {
    let trimmed = value.trim();
    if !(1..=128).contains(&trimmed.chars().count()) || trimmed.chars().any(char::is_control) {
        return Err(invalid(
            "logic_folder.name",
            "must normalize to visible text containing 1 to 128 characters",
        ));
    }
    Ok(())
}

fn validate_logic_display_name(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.chars().count() > 255 || value.chars().any(char::is_control)
    {
        return Err(invalid(field, "must be bounded visible text"));
    }
    Ok(())
}

fn validate_optional_text(
    field: &'static str,
    value: &Option<String>,
    max: usize,
) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        validate_display_text(field, value, max)?;
    }
    Ok(())
}

fn validate_token(
    field: &'static str,
    value: &str,
    max: usize,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > max
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        return Err(invalid(field, "must be bounded ASCII without whitespace"));
    }
    Ok(())
}

fn valid_lowercase_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn validate_string_set(
    field: &'static str,
    values: &[String],
    max_items: usize,
    max_bytes: usize,
) -> Result<(), ContractValidationError> {
    if values.len() > max_items {
        return Err(invalid(field, "contains too many values"));
    }
    let mut unique = BTreeSet::new();
    for value in values {
        validate_display_text(field, value, max_bytes)?;
        if !unique.insert(value.as_str()) {
            return Err(invalid(field, "contains duplicate values"));
        }
    }
    Ok(())
}

fn validate_external_references(
    field: &'static str,
    values: &[ResourceManagerExternalReference],
) -> Result<(), ContractValidationError> {
    if values.len() > RESOURCE_MANAGER_MAX_EXTERNAL_REFERENCES {
        return Err(invalid(field, "contains too many external references"));
    }
    let mut urls = BTreeSet::new();
    for value in values {
        value.validate()?;
        if !urls.insert(value.url.as_str()) {
            return Err(invalid(field, "contains duplicate URLs"));
        }
    }
    Ok(())
}

fn validate_external_evaluations(
    field: &'static str,
    values: &[ResourceManagerExternalEvaluation],
) -> Result<(), ContractValidationError> {
    let mut sources = BTreeSet::new();
    for value in values {
        value.validate()?;
        let key = (
            value.source_name.as_str(),
            value.source_url.as_deref().unwrap_or_default(),
        );
        if !sources.insert(key) {
            return Err(invalid(field, "contains duplicate evaluation sources"));
        }
    }
    Ok(())
}

fn validate_web_url(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() > 4_096
        || value.contains(char::is_whitespace)
        || value.contains('\0')
        || !(value.starts_with("https://") || value.starts_with("http://"))
    {
        return Err(invalid(field, "must be one bounded HTTP(S) URL"));
    }
    Ok(())
}

fn validate_file_name(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    validate_display_text(field, value, 255)?;
    if value == "."
        || value == ".."
        || value.contains(['/', '\\'])
        || looks_like_absolute_path(value)
    {
        return Err(invalid(field, "must be one file name"));
    }
    Ok(())
}

fn validate_absolute_path(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 32_768
        || value.contains('\0')
        || !looks_like_absolute_path(value)
    {
        return Err(invalid(field, "must be one bounded absolute local path"));
    }
    Ok(())
}

fn validate_relative_ref(
    field: &'static str,
    value: &str,
    allow_root: bool,
) -> Result<(), ContractValidationError> {
    if allow_root && value == "." {
        return Ok(());
    }
    if value.is_empty()
        || value.len() > 1_024
        || value.starts_with('/')
        || value.ends_with('/')
        || value.contains('\\')
        || value.contains(':')
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(invalid(field, "must be a normalized relative reference"));
    }
    Ok(())
}

fn path_file_name(value: &str) -> Option<&str> {
    value
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
}

fn looks_like_absolute_path(value: &str) -> bool {
    value.starts_with('/')
        || value.starts_with("\\\\")
        || matches!(
            value.as_bytes(),
            [drive, b':', separator, ..]
                if drive.is_ascii_alphabetic() && matches!(separator, b'/' | b'\\')
        )
}

const fn optional_time_is_invalid(value: Option<u64>) -> bool {
    matches!(value, Some(0))
}

fn validate_optional_positive(
    field: &'static str,
    value: Option<u64>,
) -> Result<(), ContractValidationError> {
    if value == Some(0) {
        return Err(invalid(field, "must be positive when present"));
    }
    Ok(())
}

fn json_size(value: &Value) -> Result<usize, ContractValidationError> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|_| invalid("generic_facet", "must serialize"))
}

fn validate_portable_index_value(value: &Value) -> Result<(), ContractValidationError> {
    const LOCAL_OR_SECRET_KEYS: [&str; 10] = [
        "entry_id",
        "resource_id",
        "absolute_folder_path",
        "credential_absolute_path",
        "channel_secret",
        "api_key",
        "access_token",
        "authorization",
        "password",
        "secret",
    ];
    match value {
        Value::Object(values) => {
            for (key, value) in values {
                if LOCAL_OR_SECRET_KEYS.contains(&key.as_str()) {
                    return Err(invalid(
                        "resource_index_document",
                        "contains a local identity, path, or channel secret field",
                    ));
                }
                validate_portable_index_value(value)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                validate_portable_index_value(value)?;
            }
        }
        Value::String(value) if looks_like_absolute_path(value) => {
            return Err(invalid(
                "resource_index_document",
                "contains an absolute local path",
            ));
        }
        _ => {}
    }
    Ok(())
}

fn validate_portable_published_section(value: &Value) -> Result<(), ContractValidationError> {
    let mut portable = value.clone();
    let schema_id = portable.get("schema_id").and_then(Value::as_str);
    if schema_id == Some(crate::RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID) {
        // A formal section is embedded in an already identity-bound YCR. Its
        // three record-key copies are the only permitted local resource ID;
        // every other raw payload key remains subject to the original ban.
        for path in [
            &["data", "key"][..],
            &["data", "accepted"][..],
            &["index", "key"][..],
        ] {
            if let Some(object) = object_at_path_mut(&mut portable, path) {
                object.remove("resource_id");
            }
        }
    } else if schema_id == Some(crate::RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID) {
        for path in [&["data", "key"][..], &["index", "key"][..]] {
            if let Some(object) = object_at_path_mut(&mut portable, path) {
                object.remove("resource_id");
            }
        }
    }
    validate_portable_index_value(&portable)
}

fn object_at_path_mut<'a>(
    mut value: &'a mut Value,
    path: &[&str],
) -> Option<&'a mut serde_json::Map<String, Value>> {
    for key in path {
        value = value.get_mut(*key)?;
    }
    value.as_object_mut()
}

fn valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

const fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_file_contracts_enforce_digest_and_redacted_single_file_result() {
        let request = ResourceManagerRegisterFileRequest {
            file_reference_id: "file-ref-1".to_owned(),
            expected_size_bytes: 12,
            expected_sha256: "a".repeat(64),
        };
        request.validate().expect("valid register-file request");
        let mut invalid = request.clone();
        invalid.expected_sha256 = "A".repeat(64);
        assert!(invalid.validate().is_err());
        invalid = request;
        invalid.expected_size_bytes = 0;
        assert!(invalid.validate().is_err());

        let result = ResourceManagerRegisterFileResult {
            disposition: ResourceManagerRegisterFileDisposition::Imported,
            entry_id: "entry-1".to_owned(),
            resource_id: 7,
            boundary_kind: ResourceBoundaryKind::SingleFile,
        };
        result.validate().expect("valid redacted result");
        let encoded = serde_json::to_value(&result).expect("serialize result");
        let fields = encoded.as_object().expect("object result");
        assert_eq!(fields.len(), 4);
        assert!(fields.get("disposition").is_some());
        assert!(fields.get("entry_id").is_some());
        assert!(fields.get("resource_id").is_some());
        assert!(fields.get("boundary_kind").is_some());
    }

    fn awaiting_execution_snapshot() -> ResourceIndexExecutionSnapshot {
        ResourceIndexExecutionSnapshot::awaiting_default(
            &ResourceIndexExecutionBinding::default_for_target(
                RESOURCE_INDEX_EXECUTION_TARGET_ID,
                10,
            ),
            "a".repeat(64),
        )
    }

    fn script_facts() -> ResourceManagerPackageScriptFacts {
        ResourceManagerPackageScriptFacts {
            boundary_kind: ResourceBoundaryKind::Directory,
            primary_entry_ref: ".".to_owned(),
            folder_modified_at_unix_ms: Some(10),
            indexed_folder_modified_at_unix_ms: None,
            total_size_bytes: Some(128),
            observed_at_unix_ms: 20,
            extractor_id: "yichen.resource.metadata".to_owned(),
            extractor_version: "1".to_owned(),
            completeness: ResourceManagerFactCompleteness::Complete,
        }
    }

    fn resource(entry_id: &str, resource_id: u64) -> ResourceManagerResourceInfo {
        ResourceManagerResourceInfo {
            entry_id: entry_id.to_owned(),
            resource_id,
            record_revision: 1,
            package_name: "Package".to_owned(),
            absolute_folder_path: "C:\\resources\\Package".to_owned(),
            credential_absolute_path: "C:\\resources\\Package\\custom.YCR".to_owned(),
            credential_file_name: "custom.YCR".to_owned(),
            credential_revision: 1,
            credential_updated_at_unix_ms: 10,
            credential_modified_at_unix_ms: Some(11),
            credential_size_bytes: Some(256),
            status: ResourceManagerIndexStatus::Unindexed,
            source_issue: None,
            index_execution: Default::default(),
            total_size_bytes: Some(128),
            is_latest: None,
            category: None,
            keywords: Vec::new(),
            item_count: 0,
            item_summary: Vec::new(),
            script_facts: script_facts(),
            llm_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: Vec::new(),
            user_metadata_by_item_id: Default::default(),
            icon_descriptors_by_item_id: Default::default(),
            information_preview_by_item_id: Default::default(),
            stage2_admissions: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            index_document_revision: None,
            index_stage: ResourceIndexStageState::default(),
            indexed_at_unix_ms: None,
            update_detected: None,
            knowledge_indexed: false,
            information_indexed: false,
        }
    }

    fn staged_fact_snapshot(credential_revision: u64) -> ResourceIndexStageState {
        ResourceIndexStageState {
            execution_mode: crate::ResourceIndexStageExecutionMode::Automatic,
            fact_snapshot: Some(crate::ResourceIndexFactSnapshot {
                schema_id: crate::RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
                schema_version: crate::RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
                revision: 1,
                generation: 1,
                credential_revision,
                source_fingerprint_sha256: "f".repeat(64),
                item_ids: Vec::new(),
                required_facts: Vec::new(),
                script_values: Vec::new(),
                generated_values: Vec::new(),
                human_overrides: Vec::new(),
                classifications: Vec::new(),
                requires_review: false,
                captured_at_unix_ms: 1,
            }),
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: Default::default(),
        }
    }

    fn resource_item(item_id: &str) -> ResourceManagerResourceItem {
        ResourceManagerResourceItem {
            item_id: item_id.to_owned(),
            source_labels: vec!["entry.bin".to_owned()],
            boundary_kind: Some(ResourceBoundaryKind::SingleFile),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: "entry.bin".to_owned(),
                role: "primary".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 128,
                modified_at_unix_ms: Some(10),
                inspected_at_unix_ms: 20,
                detected_formats: vec!["bin".to_owned()],
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Complete,
                lightweight_technical: None,
            },
            llm_semantics: ResourceManagerItemLlmSemantics::default(),
            knowledge_indexed: false,
            information_indexed: false,
        }
    }

    #[test]
    fn resource_logic_scope_and_folder_contracts_remain_small_and_explicit() {
        assert!(
            ResourceManagerLogicLoadRequest {
                scope: ResourceManagerLogicDirectoryScope::Root,
                folder_id: None,
            }
            .validate()
            .is_ok()
        );
        assert!(
            ResourceManagerLogicLoadRequest {
                scope: ResourceManagerLogicDirectoryScope::Folder,
                folder_id: Some(1),
            }
            .validate()
            .is_ok()
        );
        assert!(
            ResourceManagerLogicLoadRequest {
                scope: ResourceManagerLogicDirectoryScope::All,
                folder_id: Some(1),
            }
            .validate()
            .is_err()
        );
        assert!(
            ResourceManagerLogicFolderCreateRequest {
                parent_folder_id: None,
                name: "收藏".to_owned(),
            }
            .validate()
            .is_ok()
        );
        assert!(
            ResourceManagerLogicFolderCreateRequest {
                parent_folder_id: None,
                name: " 收藏 ".to_owned(),
            }
            .validate()
            .is_ok()
        );
        assert!(
            ResourceManagerLogicFolderCreateRequest {
                parent_folder_id: None,
                name: "   ".to_owned(),
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn resource_logic_folder_catalog_rejects_missing_parents_and_cycles() {
        let folder = |folder_id, parent_folder_id| ResourceManagerLogicFolder {
            folder_id,
            parent_folder_id,
            name: format!("目录 {folder_id}"),
        };
        assert!(
            ResourceManagerLogicFolderCatalogLoadResult {
                folders: vec![folder(1, None), folder(2, Some(1))],
            }
            .validate()
            .is_ok()
        );
        assert!(
            ResourceManagerLogicFolderCatalogLoadResult {
                folders: vec![folder(2, Some(1))],
            }
            .validate()
            .is_err()
        );
        assert!(
            ResourceManagerLogicFolderCatalogLoadResult {
                folders: vec![folder(1, Some(2)), folder(2, Some(1))],
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn resource_logic_load_rejects_repeated_or_reused_breadcrumb_ids() {
        let root = ResourceManagerLogicFolder {
            folder_id: 1,
            parent_folder_id: None,
            name: "根".to_owned(),
        };
        let current = ResourceManagerLogicFolder {
            folder_id: 2,
            parent_folder_id: Some(1),
            name: "当前".to_owned(),
        };
        let result = |breadcrumbs: Vec<ResourceManagerLogicFolder>,
                      folders: Vec<ResourceManagerLogicFolderEntry>| {
            ResourceManagerLogicLoadResult {
                scope: ResourceManagerLogicDirectoryScope::Folder,
                current_folder: breadcrumbs.last().cloned(),
                breadcrumbs,
                folders,
                packages: Vec::new(),
                total_package_count: 0,
                unclassified_package_count: 0,
            }
        };
        assert!(
            result(
                vec![
                    root.clone(),
                    current.clone(),
                    ResourceManagerLogicFolder {
                        folder_id: 1,
                        parent_folder_id: Some(2),
                        name: "重复".to_owned(),
                    },
                ],
                Vec::new(),
            )
            .validate()
            .is_err()
        );
        assert!(
            result(
                vec![root, current],
                vec![ResourceManagerLogicFolderEntry {
                    folder_id: 1,
                    parent_folder_id: Some(2),
                    name: "复用".to_owned(),
                    child_folder_count: 0,
                    package_count: 0,
                }],
            )
            .validate()
            .is_err()
        );
    }

    #[test]
    fn resource_logic_delete_result_distinguishes_preview_from_commit() {
        assert!(
            ResourceManagerLogicFolderDeleteRequest {
                folder_id: 1,
                confirm_non_empty: false,
                expected_descendant_folder_count: None,
                expected_package_location_count: None,
            }
            .validate()
            .is_ok()
        );
        assert!(
            ResourceManagerLogicFolderDeleteRequest {
                folder_id: 1,
                confirm_non_empty: true,
                expected_descendant_folder_count: Some(1),
                expected_package_location_count: Some(2),
            }
            .validate()
            .is_ok()
        );
        assert!(
            ResourceManagerLogicFolderDeleteRequest {
                folder_id: 1,
                confirm_non_empty: true,
                expected_descendant_folder_count: None,
                expected_package_location_count: None,
            }
            .validate()
            .is_err()
        );
        assert!(
            ResourceManagerLogicFolderDeleteResult {
                folder_id: 1,
                requires_confirmation: true,
                deleted: false,
                descendant_folder_count: 1,
                package_location_count: 2,
            }
            .validate()
            .is_ok()
        );
        assert!(
            ResourceManagerLogicFolderDeleteResult {
                folder_id: 1,
                requires_confirmation: false,
                deleted: true,
                descendant_folder_count: 1,
                package_location_count: 2,
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn lightweight_technical_facts_are_strict_and_legacy_json_defaults_to_absent() {
        let mut facts = resource_item("item-lightweight").script_facts;
        let mut legacy = serde_json::to_value(&facts).expect("serialize legacy-compatible facts");
        legacy
            .as_object_mut()
            .expect("script facts object")
            .remove("lightweight_technical");
        let decoded: ResourceManagerItemScriptFacts =
            serde_json::from_value(legacy).expect("legacy facts should deserialize");
        assert!(decoded.lightweight_technical.is_none());
        assert!(decoded.validate().is_ok());

        facts.lightweight_technical = Some(ResourceManagerItemLightweightTechnicalFacts {
            kind: ResourceBoundaryEntryKind::File,
            file_extension: Some("bin".to_owned()),
            file_size_bytes: Some(128),
            modified_at_unix_ms: Some(10),
            direct_child_count: None,
            probe_version: 1,
            source_fingerprint_sha256: "a".repeat(64),
        });
        assert!(facts.validate().is_ok());

        facts
            .lightweight_technical
            .as_mut()
            .expect("technical facts")
            .direct_child_count = Some(1);
        assert!(facts.validate().is_err());
        facts
            .lightweight_technical
            .as_mut()
            .expect("technical facts")
            .direct_child_count = None;
        facts
            .lightweight_technical
            .as_mut()
            .expect("technical facts")
            .source_fingerprint_sha256 = "A".repeat(64);
        assert!(facts.validate().is_err());
    }

    fn unresolved_resource_classification(item_id: &str) -> crate::ResourceIndexClassificationFact {
        crate::ResourceIndexClassificationFact {
            item_id: item_id.to_owned(),
            generated: crate::ResourceIndexClassificationValue {
                status: crate::ResourceIndexFieldValueStatus::Unknown,
                classification_id: None,
                confidence_basis_points: None,
                rationale: Some("No evidenced classification".to_owned()),
                provenance: crate::ResourceIndexFactProvenance {
                    kind: crate::ResourceIndexFactProvenanceKind::ModelGenerated,
                    producer_id: "resource.contract.test".to_owned(),
                    run_id: Some("run-contract-test".to_owned()),
                    model_ref: Some("local/test".to_owned()),
                    source_urls: Vec::new(),
                    recorded_at_unix_ms: 20,
                },
            },
            human_override: None,
        }
    }

    #[test]
    fn legacy_custom_field_keeps_a_separate_conservative_explanation_fallback() {
        let field =
            serde_json::from_value::<ResourceIndexCustomFieldDefinition>(serde_json::json!({
                "field_id": "audience",
                "display_name": "Audience",
                "instructions": "Choose exactly one evidenced audience.",
                "format": "single_choice",
                "min_values": 1,
                "max_values": 1,
                "options": ["student", "researcher"]
            }))
            .expect("legacy custom field");

        assert_eq!(field.explanation, "");
        assert!(field.validate().is_ok());
        assert!(
            field
                .effective_explanation()
                .contains("Legacy custom field")
        );
        assert_ne!(field.effective_explanation(), field.instructions);

        let scheme = ResourceIndexScheme {
            schema_version: RESOURCE_INDEX_SCHEME_SCHEMA_VERSION,
            revision: 1,
            profile_id: RESOURCE_INDEX_PIPELINE_PROFILE_QUICK.to_owned(),
            default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
            stage1_task_timeout_seconds: RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS,
            prompt_catalog: default_resource_index_prompt_catalog(),
            stage1_direct_prompt_catalog: default_resource_stage1_direct_prompt_catalog(),
            prompt: String::new(),
            custom_fields: vec![field.clone()],
            classification_definitions: default_resource_index_classification_definitions(),
            review_acknowledgements: Vec::new(),
            system_fields: Vec::new(),
            updated_at_unix_ms: 1,
        };
        assert!(scheme.validate().is_ok());
        assert!(
            ResourceIndexSchemeSaveRequest {
                expected_revision: 1,
                profile_id: RESOURCE_INDEX_PIPELINE_PROFILE_QUICK.to_owned(),
                default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
                stage1_task_timeout_seconds: RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS,
                prompt_edits: Vec::new(),
                stage1_direct_prompt_edits: Vec::new(),
                reset_stage1_direct_prompts: false,
                prompt: String::new(),
                custom_fields: vec![field],
                classification_definitions: default_resource_index_classification_definitions(),
                review_acknowledgements: Vec::new(),
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn custom_field_validates_explanation_and_filling_requirement_independently() {
        let mut field = ResourceIndexCustomFieldDefinition {
            field_id: "audience".to_owned(),
            display_name: "Audience".to_owned(),
            explanation: "The reader group for whom the resource is suitable.".to_owned(),
            instructions: "Choose exactly one evidenced audience.".to_owned(),
            format: ResourceIndexCustomFieldFormat::SingleChoice,
            min_values: 1,
            max_values: 1,
            options: vec!["student".to_owned(), "researcher".to_owned()],
        };

        assert!(field.validate().is_ok());
        assert_eq!(
            field.effective_explanation(),
            "The reader group for whom the resource is suitable."
        );
        field.explanation = " ".to_owned();
        assert!(field.validate().is_err());
    }

    #[test]
    fn resource_index_output_token_limits_keep_legacy_defaults_and_explicit_boundaries() {
        for valid in [
            crate::RESOURCE_INDEX_MIN_MAX_OUTPUT_TOKENS,
            crate::RESOURCE_INDEX_MAX_MAX_OUTPUT_TOKENS,
        ] {
            assert!(crate::validate_resource_index_max_output_tokens(valid).is_ok());
        }
        for invalid in [
            crate::RESOURCE_INDEX_MIN_MAX_OUTPUT_TOKENS - 1,
            crate::RESOURCE_INDEX_MAX_MAX_OUTPUT_TOKENS + 1,
        ] {
            assert!(crate::validate_resource_index_max_output_tokens(invalid).is_err());
        }

        let legacy_scheme = serde_json::from_value::<ResourceIndexScheme>(serde_json::json!({
            "schema_version": RESOURCE_INDEX_SCHEME_SCHEMA_VERSION,
            "revision": 1,
            "profile_id": RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            "prompt": "",
            "custom_fields": [],
            "system_fields": [],
            "updated_at_unix_ms": 1
        }))
        .expect("legacy scheme");
        assert_eq!(
            legacy_scheme.default_max_output_tokens,
            RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS
        );
        assert_eq!(
            legacy_scheme.stage1_task_timeout_seconds,
            RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS
        );
        assert_eq!(legacy_scheme.classification_definitions.len(), 6);
        assert!(legacy_scheme.review_acknowledgements.is_empty());
        assert!(legacy_scheme.validate().is_ok());

        let legacy_save_request =
            serde_json::from_value::<ResourceIndexSchemeSaveRequest>(serde_json::json!({
                "expected_revision": 1,
                "profile_id": RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
                "prompt": "",
                "custom_fields": []
            }))
            .expect("legacy save request");
        assert_eq!(legacy_save_request.classification_definitions.len(), 6);
        assert_eq!(
            legacy_save_request.stage1_task_timeout_seconds,
            RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS
        );
        assert!(legacy_save_request.review_acknowledgements.is_empty());
        assert!(legacy_save_request.validate().is_ok());
    }

    #[test]
    fn index_scheme_requires_ordered_unique_classifications_and_current_review_entries() {
        let mut scheme = ResourceIndexScheme {
            schema_version: RESOURCE_INDEX_SCHEME_SCHEMA_VERSION,
            revision: 1,
            profile_id: RESOURCE_INDEX_PIPELINE_PROFILE_QUICK.to_owned(),
            default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
            stage1_task_timeout_seconds: RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS,
            prompt_catalog: default_resource_index_prompt_catalog(),
            stage1_direct_prompt_catalog: default_resource_stage1_direct_prompt_catalog(),
            prompt: String::new(),
            custom_fields: Vec::new(),
            classification_definitions: default_resource_index_classification_definitions(),
            review_acknowledgements: vec![ResourceIndexReviewAcknowledgement {
                entry_id: "entry-a".to_owned(),
                fact_snapshot_revision: 2,
                reviewed_item_ids: Vec::new(),
                complete: true,
                reviewed_at_unix_ms: 3,
            }],
            system_fields: Vec::new(),
            updated_at_unix_ms: 4,
        };
        assert!(scheme.validate().is_ok());

        scheme.classification_definitions.swap(0, 1);
        assert!(scheme.validate().is_err());
        scheme.classification_definitions = default_resource_index_classification_definitions();
        scheme
            .review_acknowledgements
            .push(ResourceIndexReviewAcknowledgement {
                entry_id: "entry-a".to_owned(),
                fact_snapshot_revision: 3,
                reviewed_item_ids: Vec::new(),
                complete: true,
                reviewed_at_unix_ms: 4,
            });
        assert!(scheme.validate().is_err());
        scheme.review_acknowledgements.truncate(1);
        scheme.review_acknowledgements[0].fact_snapshot_revision = 0;
        assert!(scheme.validate().is_err());

        scheme.review_acknowledgements[0].fact_snapshot_revision = 2;
        scheme.stage1_task_timeout_seconds = crate::RESOURCE_STAGE1_TASK_TIMEOUT_MIN_SECONDS - 1;
        assert!(scheme.validate().is_err());
        scheme.stage1_task_timeout_seconds = crate::RESOURCE_STAGE1_TASK_TIMEOUT_MAX_SECONDS + 1;
        assert!(scheme.validate().is_err());
        scheme.stage1_task_timeout_seconds = crate::RESOURCE_STAGE1_TASK_TIMEOUT_MIN_SECONDS + 1;
        assert!(scheme.validate().is_err());
    }

    #[test]
    fn numeric_statuses_include_waiting_without_string_storage() {
        assert_eq!(
            serde_json::to_value(ResourceManagerIndexStatus::WaitingForChannel).expect("serialize"),
            serde_json::json!(7)
        );
        assert!(
            serde_json::from_value::<ResourceManagerIndexStatus>(serde_json::json!(8)).is_err()
        );
    }

    #[test]
    fn stage2_admission_is_canonical_sorted_and_machine_readable() {
        assert_eq!(
            serde_json::to_value(ResourceManagerStage2AdmissionStatus::Eligible)
                .expect("serialize admission status"),
            serde_json::json!("eligible")
        );
        assert_eq!(
            serde_json::to_value(ResourceManagerStage2AdmissionStatus::HistoricalTerminal)
                .expect("serialize historical status"),
            serde_json::json!("historical_terminal")
        );

        let mut projected = resource("entry-stage2-admission", 9);
        projected.items = vec![resource_item("item-1")];
        projected.item_count = 1;
        projected.stage2_admissions = vec![ResourceManagerStage2ItemAdmission::new(
            "item-1".to_owned(),
            ResourceManagerStage2AdmissionStatus::Eligible,
        )];
        projected.validate().expect("exact credential projection");

        projected.stage2_admissions[0].reason_code =
            "resource.stage2.admission.facts_not_published".to_owned();
        assert!(projected.validate().is_err());
        projected.stage2_admissions.clear();
        projected
            .validate()
            .expect("an old catalog may deserialize before credential hydration");
    }

    #[test]
    fn package_completion_projections_require_a_nonempty_fully_completed_roster() {
        let mut projected = resource("entry-completion-projection", 9);
        projected.items = vec![resource_item("item-1")];
        projected.item_count = 1;
        projected.information_indexed = true;
        assert!(projected.validate().is_err());

        projected.items[0].information_indexed = true;
        projected.information_indexed = true;
        projected.knowledge_indexed = true;
        assert!(projected.validate().is_err());

        projected.items[0].knowledge_indexed = true;
        projected
            .validate()
            .expect("all formal items complete makes each package marker complete");

        projected.items.clear();
        projected.item_count = 0;
        assert!(projected.validate().is_err());
    }

    #[test]
    fn source_issue_is_backward_compatible_and_separate_from_index_state() {
        let legacy =
            serde_json::to_value(resource("resource-entry-legacy", 8)).expect("serialize resource");
        let mut legacy = legacy.as_object().expect("resource object").clone();
        legacy.remove("source_issue");
        let restored = serde_json::from_value::<ResourceManagerResourceInfo>(
            serde_json::Value::Object(legacy),
        )
        .expect("restore legacy resource");
        assert_eq!(restored.source_issue, None);

        let mut missing = restored;
        missing.status = ResourceManagerIndexStatus::Unavailable;
        missing.source_issue = Some(ResourceManagerSourceIssue::CredentialMissing);
        assert!(missing.validate().is_ok());
        missing.status = ResourceManagerIndexStatus::Indexed;
        assert!(missing.validate().is_err());
    }

    #[test]
    fn refresh_scope_keeps_global_compatibility_and_rejects_duplicate_entries() {
        let mut request: ResourceManagerRefreshRequest = serde_json::from_value(
            serde_json::json!({"scan_scope_id": "resource-catalog", "expected_generation": 3}),
        )
        .expect("legacy global refresh request");
        assert!(request.selections.is_none());
        assert!(request.validate().is_ok());
        request.selections = Some(Vec::new());
        assert!(request.validate().is_ok());
        request.selections = Some(vec![ResourceManagerForceUpdateSelection {
            entry_id: "entry-a".to_owned(),
            expected_revision: 2,
        }]);
        assert!(request.validate().is_ok());
        request.selections.as_mut().expect("selected entries").push(
            ResourceManagerForceUpdateSelection {
                entry_id: "entry-a".to_owned(),
                expected_revision: 2,
            },
        );
        assert!(request.validate().is_err());
    }

    #[test]
    fn remove_missing_request_requires_sorted_cas_selections() {
        let valid = ResourceManagerRemoveMissingRequest {
            scan_scope_id: "resource-catalog".to_owned(),
            expected_generation: 3,
            selections: vec![
                ResourceManagerRemoveMissingSelection {
                    entry_id: "entry-a".to_owned(),
                    expected_revision: 1,
                },
                ResourceManagerRemoveMissingSelection {
                    entry_id: "entry-b".to_owned(),
                    expected_revision: 2,
                },
            ],
        };
        assert!(valid.validate().is_ok());
        let mut invalid = valid;
        invalid.selections.swap(0, 1);
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn resource_projection_keeps_script_and_llm_fields_isolated() {
        let mut value = resource("entry-a", 1);
        assert!(value.validate().is_ok());
        value.keywords.push("semantic".to_owned());
        assert!(value.validate().is_err());
        value.llm_semantics.keywords = value.keywords.clone();
        assert!(value.validate().is_ok());
    }

    #[test]
    fn resource_projection_accepts_older_source_snapshots_but_rejects_future_ones() {
        let mut projected = resource("entry-1", 1);
        projected.credential_revision = 2;
        projected.index_stage = staged_fact_snapshot(1);
        projected
            .validate()
            .expect("initial commit advances the outer credential revision");

        projected.credential_revision = 3;
        projected
            .validate()
            .expect("later human edits may advance only the outer revision");

        projected
            .index_stage
            .fact_snapshot
            .as_mut()
            .expect("fact snapshot")
            .credential_revision = 4;
        assert!(projected.validate().is_err());
    }

    #[test]
    fn resource_projection_fact_snapshot_items_must_match_projected_items_exactly() {
        let mut projected = resource("entry-1", 1);
        projected.items = vec![resource_item("item-1")];
        projected.item_count = 1;
        projected.index_stage = staged_fact_snapshot(1);
        projected
            .index_stage
            .fact_snapshot
            .as_mut()
            .expect("fact snapshot")
            .item_ids = vec!["item-1".to_owned()];
        projected
            .index_stage
            .fact_snapshot
            .as_mut()
            .expect("fact snapshot")
            .classifications = vec![unresolved_resource_classification("item-1")];
        projected.validate().expect("matching projected items");

        projected
            .index_stage
            .fact_snapshot
            .as_mut()
            .expect("fact snapshot")
            .item_ids = vec!["item-2".to_owned()];
        assert!(projected.validate().is_err());
    }

    #[test]
    fn duplicate_numeric_ids_are_allowed_but_locations_are_not() {
        let first = resource("entry-a", 5);
        let mut second = resource("entry-b", 5);
        second.absolute_folder_path = "C:\\resources\\Other".to_owned();
        second.credential_absolute_path = "C:\\resources\\Other\\other.ycr".to_owned();
        second.credential_file_name = "other.ycr".to_owned();
        let report = ResourceManagerScanReport {
            scanned_directory_count: 1,
            credential_candidate_count: 2,
            rejected_credential_count: 0,
            scan_issue_count: 0,
            changed_resource_count: 2,
            unchanged_resource_count: 0,
            import_diagnostics: None,
            resources: vec![first, second],
        };
        assert!(report.validate().is_ok());
    }

    #[test]
    fn import_diagnostics_are_optional_for_old_reports_and_do_not_weaken_counts() {
        let mut report = ResourceManagerScanReport {
            scanned_directory_count: 1,
            credential_candidate_count: 2,
            rejected_credential_count: 2,
            scan_issue_count: 0,
            changed_resource_count: 0,
            unchanged_resource_count: 0,
            import_diagnostics: Some(ResourceManagerImportDiagnostics {
                candidate_credential_count: 2,
                accepted_credential_count: 0,
                source_rejections: vec![ResourceManagerCredentialRejection {
                    issue: ResourceManagerSourceIssue::CredentialEmpty, count: 2,
                }],
                protected_template_count: 0,
                duplicate_credential_count: 0,
            }),
            resources: Vec::new(),
        };
        report.validate().expect("bounded typed rejection facts");
        let mut legacy = serde_json::to_value(&report).expect("serialize report");
        legacy.as_object_mut().expect("object").remove("import_diagnostics");
        let restored: ResourceManagerScanReport = serde_json::from_value(legacy).expect("old report");
        assert_eq!(restored.import_diagnostics, None);
        restored.validate().expect("old counts remain valid");
        report.import_diagnostics.as_mut().expect("diagnostics").candidate_credential_count = 3;
        assert!(report.validate().is_err());
        report.import_diagnostics.as_mut().expect("diagnostics").accepted_credential_count = 1;
        assert!(report.validate().is_err(), "accepted imports cannot exceed the merged catalog");
    }

    #[test]
    fn import_diagnostics_reject_duplicate_zero_overflow_and_unbounded_facts() {
        let valid = ResourceManagerImportDiagnostics {
            candidate_credential_count: 3,
            accepted_credential_count: 1,
            source_rejections: vec![ResourceManagerCredentialRejection {
                issue: ResourceManagerSourceIssue::CredentialChecksumMismatch, count: 1,
            }],
            protected_template_count: 1,
            duplicate_credential_count: 0,
        };
        valid.validate().expect("valid aggregate");
        let mut duplicate = valid.clone();
        duplicate.source_rejections.push(duplicate.source_rejections[0].clone());
        duplicate.candidate_credential_count += 1;
        assert!(duplicate.validate().is_err());
        let mut zero = valid.clone();
        zero.source_rejections[0].count = 0;
        zero.candidate_credential_count -= 1;
        assert!(zero.validate().is_err());
        let mut overflow = valid.clone();
        overflow.accepted_credential_count = u64::MAX;
        assert!(overflow.validate().is_err());
        let mut unbounded = valid;
        unbounded.source_rejections = vec![unbounded.source_rejections[0].clone(); 17];
        assert!(unbounded.validate().is_err());
    }

    #[test]
    fn force_update_is_true_multi_selection_and_must_be_explicitly_forced() {
        let mut request = ResourceManagerForceUpdateRequest {
            selections: vec![
                ResourceManagerForceUpdateSelection {
                    entry_id: "entry-a".to_owned(),
                    expected_revision: 1,
                },
                ResourceManagerForceUpdateSelection {
                    entry_id: "entry-b".to_owned(),
                    expected_revision: 2,
                },
            ],
            prompt: String::new(),
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            force: true,
            expected_scheme_revision: 1,
            expected_binding_revision: 1,
        };
        assert!(request.validate().is_ok());
        request.prompt = "legacy task-level prompt".to_owned();
        assert!(request.validate().is_err());
        request.prompt.clear();
        request.force = false;
        assert!(request.validate().is_err());
    }

    #[test]
    fn structure_task_authority_and_force_are_separate_from_model_binding() {
        let snapshot = ResourceIndexExecutionSnapshot::workbench_managed();
        assert!(snapshot.validate().is_ok());
        assert!(snapshot.has_execution_authority());
        assert!(!snapshot.has_frozen_route());
        let mut forged = snapshot.clone();
        forged.binding_revision = 1;
        assert!(forged.validate().is_err());
        let mut request = ResourceManagerIndexRequest {
            scan_scope_id: "scope-a".to_owned(),
            expected_generation: 1,
            prompt: String::new(),
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            stage1_structure_only: true,
            force: true,
            expected_scheme_revision: 1,
            expected_binding_revision: 0,
            selections: Vec::new(),
        };
        assert!(request.validate().is_ok());
        request.stage1_structure_only = false;
        request.expected_binding_revision = 1;
        assert!(
            request.validate().is_err(),
            "force is not a new facts-index entry"
        );
    }

    #[test]
    fn automatic_index_batch_is_non_forced_and_may_report_no_work() {
        let mut request = ResourceManagerIndexRequest {
            scan_scope_id: "scope-a".to_owned(),
            expected_generation: 1,
            prompt: String::new(),
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            stage1_structure_only: false,
            force: false,
            expected_scheme_revision: 1,
            expected_binding_revision: 1,
            selections: Vec::new(),
        };
        assert!(request.validate().is_ok());
        request.prompt = "legacy task-level prompt".to_owned();
        assert!(request.validate().is_err());

        let empty = ResourceManagerIndexResult {
            batches: Vec::new(),
            runs: Vec::new(),
            skipped_current_count: 2,
            skipped_active_count: 1,
            skipped_unavailable_count: 1,
        };
        assert!(empty.validate().is_ok());

        let batch = ResourceManagerIndexBatch {
            batch_id: "resource-index-automatic".to_owned(),
            prompt: "Apply the selected resource category pipeline".to_owned(),
            engine_selector: ResourceIndexBatchEngineSelector::Legacy,
            stage1_direct_prompt_catalog: None,
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            stage_workflow: None,
            fact_review_rerun: None,
            stage1_direct_target_plan: None,
            fact_reindex_entries: Vec::new(),
            scheme_revision: 1,
            default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
            custom_fields: Vec::new(),
            prompt_catalog: None,
            pipeline_snapshot: None,
            execution_snapshot: awaiting_execution_snapshot(),
            resolved_llm_route: None,
            force: false,
            stage1_structure_only: false,
            status: ResourceManagerIndexRunStatus::WaitingForChannel,
            resource_count: 1,
            created_at_unix_ms: 10,
            updated_at_unix_ms: 10,
        };
        let run = ResourceManagerIndexRun {
            run_id: "resource-index-run-automatic".to_owned(),
            batch_id: batch.batch_id.clone(),
            entry_id: "entry-a".to_owned(),
            expected_revision: 1,
            status: batch.status,
            error_code: None,
            llm_invocation: None,
            stage1_direct_target_plan: None,
            created_at_unix_ms: 10,
            updated_at_unix_ms: 10,
        };
        let result = ResourceManagerIndexResult {
            batches: vec![batch.clone()],
            runs: vec![run],
            skipped_current_count: 0,
            skipped_active_count: 0,
            skipped_unavailable_count: 0,
        };
        assert!(result.validate().is_ok());

        let mut legacy_with_direct_run_plan = result.clone();
        legacy_with_direct_run_plan.runs[0].stage1_direct_target_plan =
            Some(ResourceManagerStage1DirectTargetPlan {
                source_document_revision: 7,
                source_credential_revision: 11,
                source_projection_sha256: "a".repeat(64),
                target_item_ids: vec!["item-a".to_owned()],
            });
        assert!(legacy_with_direct_run_plan.validate().is_err());

        let forced = ResourceManagerForceUpdateResult {
            batch,
            runs: result.runs,
        };
        assert!(forced.validate().is_err());
    }

    #[test]
    fn frozen_prompt_catalog_owns_new_prompt_semantics_without_breaking_history() {
        let mut save = ResourceIndexSchemeSaveRequest {
            expected_revision: 1,
            profile_id: RESOURCE_INDEX_PIPELINE_PROFILE_QUICK.to_owned(),
            default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
            stage1_task_timeout_seconds: RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS,
            prompt_edits: Vec::new(),
            stage1_direct_prompt_edits: Vec::new(),
            reset_stage1_direct_prompts: false,
            prompt: String::new(),
            custom_fields: Vec::new(),
            classification_definitions: default_resource_index_classification_definitions(),
            review_acknowledgements: Vec::new(),
        };
        assert!(save.validate().is_ok());
        save.prompt = "legacy scheme prompt".to_owned();
        assert!(save.validate().is_err());

        let mut historical_scheme = ResourceIndexScheme {
            schema_version: RESOURCE_INDEX_SCHEME_SCHEMA_VERSION,
            revision: 1,
            profile_id: RESOURCE_INDEX_PIPELINE_PROFILE_QUICK.to_owned(),
            default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
            stage1_task_timeout_seconds: RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS,
            prompt_catalog: default_resource_index_prompt_catalog(),
            stage1_direct_prompt_catalog: default_resource_stage1_direct_prompt_catalog(),
            prompt: "persisted legacy scheme prompt".to_owned(),
            custom_fields: Vec::new(),
            classification_definitions: default_resource_index_classification_definitions(),
            review_acknowledgements: Vec::new(),
            system_fields: Vec::new(),
            updated_at_unix_ms: 1,
        };
        assert!(historical_scheme.validate().is_ok());
        historical_scheme.prompt.clear();
        assert!(historical_scheme.validate().is_ok());

        let mut historical_batch = ResourceManagerIndexBatch {
            batch_id: "resource-index-prompt-compatibility".to_owned(),
            prompt: "persisted legacy batch prompt".to_owned(),
            engine_selector: ResourceIndexBatchEngineSelector::Legacy,
            stage1_direct_prompt_catalog: None,
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            stage_workflow: None,
            fact_review_rerun: None,
            stage1_direct_target_plan: None,
            fact_reindex_entries: Vec::new(),
            scheme_revision: 1,
            default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
            custom_fields: Vec::new(),
            prompt_catalog: None,
            pipeline_snapshot: None,
            execution_snapshot: awaiting_execution_snapshot(),
            resolved_llm_route: None,
            force: false,
            stage1_structure_only: false,
            status: ResourceManagerIndexRunStatus::WaitingForChannel,
            resource_count: 1,
            created_at_unix_ms: 10,
            updated_at_unix_ms: 10,
        };
        assert!(historical_batch.validate().is_ok());

        historical_batch.prompt_catalog = Some(default_resource_index_prompt_catalog());
        assert!(historical_batch.validate().is_err());
        historical_batch.prompt.clear();
        assert!(historical_batch.validate().is_ok());
    }

    #[test]
    fn scheme_save_accepts_five_direct_prompt_edits_or_one_default_reset() {
        let catalog = default_resource_stage1_direct_prompt_catalog();
        let edits = catalog
            .templates
            .iter()
            .map(|template| ResourceStage1DirectPromptTemplateEdit {
                prompt_id: template.prompt_id.clone(),
                expected_version: template.version,
                task_template: format!("{}\n\n人工修订。", template.task_template),
            })
            .collect::<Vec<_>>();
        assert_eq!(edits.len(), 5);
        let mut save = ResourceIndexSchemeSaveRequest {
            expected_revision: 1,
            profile_id: RESOURCE_INDEX_PIPELINE_PROFILE_QUICK.to_owned(),
            default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
            stage1_task_timeout_seconds: RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS,
            prompt_edits: Vec::new(),
            stage1_direct_prompt_edits: edits,
            reset_stage1_direct_prompts: false,
            prompt: String::new(),
            custom_fields: Vec::new(),
            classification_definitions: default_resource_index_classification_definitions(),
            review_acknowledgements: Vec::new(),
        };
        assert!(save.validate().is_ok());

        save.reset_stage1_direct_prompts = true;
        assert!(save.validate().is_err());
        save.stage1_direct_prompt_edits.clear();
        assert!(save.validate().is_ok());
    }

    #[test]
    fn legacy_index_batches_default_scheme_and_have_no_frozen_route() {
        let batch = serde_json::from_value::<ResourceManagerIndexBatch>(serde_json::json!({
            "batch_id": "resource-index-legacy",
            "prompt": "",
            "force": false,
            "status": "queued",
            "resource_count": 1,
            "created_at_unix_ms": 10,
            "updated_at_unix_ms": 10
        }))
        .expect("legacy batch");

        assert_eq!(batch.scheme_revision, 1);
        assert_eq!(
            batch.default_max_output_tokens,
            RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS
        );
        assert!(batch.custom_fields.is_empty());
        assert!(batch.resolved_llm_route.is_none());
        assert!(batch.stage1_direct_target_plan.is_none());
        assert_eq!(
            batch.execution_mode,
            ResourceIndexStageExecutionMode::LegacyMonolith
        );
        assert!(batch.validate().is_ok());
    }

    #[test]
    fn direct_target_plan_requires_an_exact_nonempty_sorted_item_set() {
        let mut plan = ResourceManagerStage1DirectTargetPlan {
            source_document_revision: 7,
            source_credential_revision: 11,
            source_projection_sha256: "a".repeat(64),
            target_item_ids: vec!["item-a".to_owned(), "item-b".to_owned()],
        };
        assert!(plan.validate().is_ok());

        plan.target_item_ids.reverse();
        assert!(plan.validate().is_err());
        plan.target_item_ids = vec!["item-a".to_owned()];
        assert!(plan.validate().is_ok());
        plan.target_item_ids.clear();
        assert!(plan.validate().is_err());
    }

    #[test]
    fn batch_and_run_direct_target_plans_preserve_only_exact_historical_overlap() {
        let plan = ResourceManagerStage1DirectTargetPlan {
            source_document_revision: 7,
            source_credential_revision: 11,
            source_projection_sha256: "a".repeat(64),
            target_item_ids: vec!["item-a".to_owned(), "item-b".to_owned()],
        };
        let mut batch = ResourceManagerIndexBatch {
            batch_id: "resource-index-direct-plan".to_owned(),
            prompt: String::new(),
            engine_selector: ResourceIndexBatchEngineSelector::Stage1DirectV1,
            stage1_direct_prompt_catalog: None,
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            stage_workflow: None,
            fact_review_rerun: None,
            stage1_direct_target_plan: Some(plan.clone()),
            fact_reindex_entries: Vec::new(),
            scheme_revision: 1,
            default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
            custom_fields: Vec::new(),
            prompt_catalog: None,
            pipeline_snapshot: None,
            execution_snapshot: awaiting_execution_snapshot(),
            resolved_llm_route: None,
            force: true,
            stage1_structure_only: false,
            status: ResourceManagerIndexRunStatus::WaitingForChannel,
            resource_count: 1,
            created_at_unix_ms: 10,
            updated_at_unix_ms: 10,
        };
        let mut run = ResourceManagerIndexRun {
            run_id: "resource-index-run-direct-plan".to_owned(),
            batch_id: batch.batch_id.clone(),
            entry_id: "entry-a".to_owned(),
            expected_revision: 1,
            status: batch.status,
            error_code: None,
            llm_invocation: None,
            stage1_direct_target_plan: Some(plan.clone()),
            created_at_unix_ms: 10,
            updated_at_unix_ms: 10,
        };

        assert!(validate_index_batch_run_target_plans(&batch, std::slice::from_ref(&run)).is_ok());
        run.stage1_direct_target_plan
            .as_mut()
            .expect("run plan")
            .source_projection_sha256 = "b".repeat(64);
        assert!(validate_index_batch_run_target_plans(&batch, std::slice::from_ref(&run)).is_err());

        run.stage1_direct_target_plan = None;
        assert!(validate_index_batch_run_target_plans(&batch, std::slice::from_ref(&run)).is_ok());
        assert!(
            validate_index_batch_run_target_plans(&batch, &[run.clone(), run.clone()]).is_err()
        );

        batch.stage1_direct_target_plan = None;
        run.stage1_direct_target_plan = Some(plan);
        assert!(validate_index_batch_run_target_plans(&batch, std::slice::from_ref(&run)).is_ok());
        batch.engine_selector = ResourceIndexBatchEngineSelector::Legacy;
        assert!(validate_index_batch_run_target_plans(&batch, std::slice::from_ref(&run)).is_err());
    }

    #[test]
    fn older_interactive_requests_default_to_the_staged_automatic_mode() {
        let request = serde_json::from_value::<ResourceManagerIndexRequest>(serde_json::json!({
            "scan_scope_id": "scope-a",
            "expected_generation": 1,
            "prompt": "",
            "expected_scheme_revision": 1,
            "expected_binding_revision": 1
        }))
        .expect("older index request");

        assert_eq!(
            request.execution_mode,
            ResourceIndexStageExecutionMode::Automatic
        );
        assert!(request.validate().is_ok());
    }

    #[test]
    fn legacy_frozen_snapshot_keeps_only_exact_historical_route_evidence() {
        let route = LlmToolboxRoute {
            channel_id: "legacy-channel".to_owned(),
            model_id: "legacy-model".to_owned(),
            definition_fingerprint: "a".repeat(64),
        };
        let mut snapshot = ResourceIndexExecutionSnapshot::legacy_frozen(route.clone());
        assert!(snapshot.validate().is_ok());
        assert!(snapshot.is_legacy_frozen());
        assert!(snapshot.has_frozen_route());
        assert_eq!(snapshot.binding_revision, 0);
        assert_eq!(snapshot.route_catalog_version, None);
        assert_eq!(snapshot.resolved_route, Some(route));

        snapshot.binding_revision = 1;
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn frozen_execution_snapshot_cannot_drift_from_an_explicit_binding() {
        let binding = ResourceIndexExecutionBinding {
            target_id: RESOURCE_INDEX_EXECUTION_TARGET_ID.to_owned(),
            intent: ResourceIndexModelBindingIntent::Explicit {
                channel_id: "channel-a".to_owned(),
                model_id: "model-a".to_owned(),
            },
            revision: 2,
            updated_at_unix_ms: 10,
        };
        let mut snapshot = ResourceIndexExecutionSnapshot::frozen(
            &binding,
            "b".repeat(64),
            LlmToolboxRoute {
                channel_id: "channel-a".to_owned(),
                model_id: "model-a".to_owned(),
                definition_fingerprint: "c".repeat(64),
            },
        );
        assert!(snapshot.validate().is_ok());

        snapshot
            .resolved_route
            .as_mut()
            .expect("frozen route")
            .model_id = "model-b".to_owned();
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn invocation_receipts_fence_step_history_and_terminal_evidence() {
        let mut invocation = ResourceManagerIndexLlmInvocation {
            generation: 1,
            phase: ResourceManagerIndexLlmInvocationPhase::Prepared,
            request: LlmToolboxSubmitRequest {
                job_id: "resource-index-run-contract".to_owned(),
                step_id: "attempt-1-semantic-index".to_owned(),
                channel_id: Some("channel-a".to_owned()),
                model_id: Some("model-a".to_owned()),
                definition_fingerprint: Some("a".repeat(64)),
                operation: crate::LlmToolboxOperation::Chat,
                required_capabilities: Vec::new(),
                input: serde_json::json!({
                    "messages": [{"role": "user", "content": "index"}]
                }),
                parameters: serde_json::json!({}),
            },
            llm_task_id: None,
            previous_started_steps: 0,
            previous_step_ids: Vec::new(),
            terminal_error_code: None,
            generation_started_at_unix_ms: 10,
            prepared_at_unix_ms: 10,
            context: serde_json::json!({}),
        };
        assert!(invocation.validate().is_ok());
        invocation.generation = RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS;
        assert!(invocation.validate().is_ok());
        invocation.generation = RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS + 1;
        assert!(invocation.validate().is_err());
        invocation.generation = 1;

        invocation.previous_started_steps = 1;
        invocation.previous_step_ids = vec![invocation.request.step_id.clone()];
        assert!(invocation.validate().is_err());

        invocation.previous_started_steps = 0;
        invocation.previous_step_ids.clear();
        invocation.phase = ResourceManagerIndexLlmInvocationPhase::TerminalFailed;
        assert!(invocation.validate().is_err());
        invocation.terminal_error_code = Some("llm.provider.model_rejected".to_owned());
        assert!(invocation.validate().is_ok());

        invocation.phase = ResourceManagerIndexLlmInvocationPhase::Accepted;
        invocation.llm_task_id = Some("paid-provider-task".to_owned());
        invocation.terminal_error_code = None;
        let mut failed_run = ResourceManagerIndexRun {
            run_id: "resource-index-run-contract".to_owned(),
            batch_id: "resource-index-batch-contract".to_owned(),
            entry_id: "resource-entry-contract".to_owned(),
            expected_revision: 1,
            status: ResourceManagerIndexRunStatus::Failed,
            error_code: Some("resource.index_accepted_invocation_not_found".to_owned()),
            llm_invocation: Some(invocation),
            stage1_direct_target_plan: None,
            created_at_unix_ms: 10,
            updated_at_unix_ms: 20,
        };
        assert!(failed_run.validate().is_ok());
        failed_run.status = ResourceManagerIndexRunStatus::Completed;
        failed_run.error_code = None;
        assert!(failed_run.validate().is_err());
    }

    #[test]
    fn invocation_context_budget_expands_for_pipeline_and_staged_execution_checkpoints() {
        fn sized_context(schema: bool, target_bytes: usize) -> Value {
            let mut context = if schema {
                serde_json::json!({
                    "schema_id": RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID,
                    "schema_version": RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION,
                    "padding": "",
                })
            } else {
                serde_json::json!({"padding": ""})
            };
            let empty_bytes = serde_json::to_vec(&context)
                .expect("empty context serialization")
                .len();
            assert!(target_bytes >= empty_bytes);
            context["padding"] = Value::String("x".repeat(target_bytes - empty_bytes));
            assert_eq!(
                serde_json::to_vec(&context)
                    .expect("sized context serialization")
                    .len(),
                target_bytes
            );
            context
        }

        fn invocation(context: Value) -> ResourceManagerIndexLlmInvocation {
            ResourceManagerIndexLlmInvocation {
                generation: 1,
                phase: ResourceManagerIndexLlmInvocationPhase::Prepared,
                request: LlmToolboxSubmitRequest {
                    job_id: "resource-index-run-context-budget".to_owned(),
                    step_id: "attempt-1-dag-01-classifier".to_owned(),
                    channel_id: Some("channel-a".to_owned()),
                    model_id: Some("model-a".to_owned()),
                    definition_fingerprint: Some("a".repeat(64)),
                    operation: crate::LlmToolboxOperation::Chat,
                    required_capabilities: Vec::new(),
                    input: serde_json::json!({
                        "messages": [{"role": "user", "content": "index"}]
                    }),
                    parameters: serde_json::json!({}),
                },
                llm_task_id: None,
                previous_started_steps: 0,
                previous_step_ids: Vec::new(),
                terminal_error_code: None,
                generation_started_at_unix_ms: 10,
                prepared_at_unix_ms: 10,
                context,
            }
        }

        let exact_pipeline = sized_context(true, RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES);
        let mut pipeline_invocation = invocation(exact_pipeline);
        assert!(pipeline_invocation.validate().is_ok());
        let over_limit_padding = pipeline_invocation.context["padding"]
            .as_str()
            .expect("padding string")
            .to_owned();
        pipeline_invocation.context["padding"] = Value::String(format!("{over_limit_padding}x"));
        assert!(pipeline_invocation.validate().is_err());

        let ordinary_over_limit = sized_context(
            false,
            RESOURCE_MANAGER_INDEX_INVOCATION_CONTEXT_MAX_BYTES + 1,
        );
        assert!(invocation(ordinary_over_limit.clone()).validate().is_err());

        let mut staged_context = ordinary_over_limit;
        staged_context["schema_id"] =
            Value::String(RESOURCE_MANAGER_INDEX_STAGED_EXECUTION_CONTEXT_SCHEMA_ID.to_owned());
        assert!(invocation(staged_context).validate().is_ok());

        let mut staged_over_limit = sized_context(
            false,
            RESOURCE_MANAGER_INDEX_STAGED_EXECUTION_CONTEXT_MAX_BYTES + 1,
        );
        staged_over_limit["schema_id"] =
            Value::String(RESOURCE_MANAGER_INDEX_STAGED_EXECUTION_CONTEXT_SCHEMA_ID.to_owned());
        assert!(invocation(staged_over_limit).validate().is_err());
    }

    #[test]
    fn waiting_for_workbench_can_be_scheduled_without_a_model_attempt() {
        let execution = ResourceManagerIndexExecution {
            attempt_count: 0,
            next_retry_at_unix_ms: Some(20),
            last_feedback_code: Some("resource.index_waiting_for_default_model".to_owned()),
            ..Default::default()
        };

        assert!(execution.validate().is_ok());
    }

    #[test]
    fn automatic_index_batches_are_contiguous_non_forced_run_chunks() {
        let batches = [
            ("resource-index-batch-a", "resource-index-run-a", "entry-a"),
            ("resource-index-batch-b", "resource-index-run-b", "entry-b"),
        ]
        .map(|(batch_id, run_id, entry_id)| {
            let batch = ResourceManagerIndexBatch {
                batch_id: batch_id.to_owned(),
                prompt: "Apply the selected resource category pipeline".to_owned(),
                engine_selector: ResourceIndexBatchEngineSelector::Legacy,
                stage1_direct_prompt_catalog: None,
                execution_mode: ResourceIndexStageExecutionMode::Automatic,
                stage_workflow: None,
                fact_review_rerun: None,
                stage1_direct_target_plan: None,
                fact_reindex_entries: Vec::new(),
                scheme_revision: 1,
                default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
                custom_fields: Vec::new(),
                prompt_catalog: None,
                pipeline_snapshot: None,
                execution_snapshot: awaiting_execution_snapshot(),
                resolved_llm_route: None,
                force: false,
                stage1_structure_only: false,
                status: ResourceManagerIndexRunStatus::WaitingForChannel,
                resource_count: 1,
                created_at_unix_ms: 10,
                updated_at_unix_ms: 10,
            };
            let run = ResourceManagerIndexRun {
                run_id: run_id.to_owned(),
                batch_id: batch.batch_id.clone(),
                entry_id: entry_id.to_owned(),
                expected_revision: 1,
                status: batch.status,
                error_code: None,
                llm_invocation: None,
                stage1_direct_target_plan: None,
                created_at_unix_ms: 10,
                updated_at_unix_ms: 10,
            };
            (batch, run)
        });
        let mut result = ResourceManagerIndexResult {
            batches: batches.iter().map(|(batch, _)| batch.clone()).collect(),
            runs: batches.iter().map(|(_, run)| run.clone()).collect(),
            skipped_current_count: 0,
            skipped_active_count: 0,
            skipped_unavailable_count: 0,
        };
        assert!(result.validate().is_ok());

        result.batches.swap(0, 1);
        assert!(result.validate().is_err());
    }

    #[test]
    fn structure_index_result_accepts_only_uniform_workbench_rebuilds() {
        let batch = ResourceManagerIndexBatch {
            batch_id: "managed-structure-rebuild".to_owned(),
            prompt: String::new(),
            engine_selector: ResourceIndexBatchEngineSelector::Stage1DirectV1,
            stage1_direct_prompt_catalog: Some(crate::default_resource_stage1_direct_prompt_catalog()),
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            stage_workflow: None,
            fact_review_rerun: None,
            stage1_direct_target_plan: None,
            fact_reindex_entries: Vec::new(),
            scheme_revision: 1,
            default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
            custom_fields: Vec::new(),
            prompt_catalog: None,
            pipeline_snapshot: None,
            execution_snapshot: ResourceIndexExecutionSnapshot::workbench_managed(),
            resolved_llm_route: None,
            force: true,
            stage1_structure_only: true,
            status: ResourceManagerIndexRunStatus::WaitingForChannel,
            resource_count: 1,
            created_at_unix_ms: 10,
            updated_at_unix_ms: 10,
        };
        let run = ResourceManagerIndexRun {
            run_id: "managed-structure-run".to_owned(),
            batch_id: batch.batch_id.clone(),
            entry_id: "entry-a".to_owned(),
            expected_revision: 1,
            status: batch.status,
            error_code: None,
            llm_invocation: None,
            stage1_direct_target_plan: None,
            created_at_unix_ms: 10,
            updated_at_unix_ms: 10,
        };
        let result = ResourceManagerIndexResult {
            batches: vec![batch.clone()],
            runs: vec![run.clone()],
            skipped_current_count: 0,
            skipped_active_count: 0,
            skipped_unavailable_count: 0,
        };
        result.validate().expect("managed rebuild keeps force=true");

        let mut multi = result.clone();
        let mut second_batch = batch;
        second_batch.batch_id = "managed-structure-rebuild-2".to_owned();
        let mut second_run = run;
        second_run.run_id = "managed-structure-run-2".to_owned();
        second_run.batch_id = second_batch.batch_id.clone();
        second_run.entry_id = "entry-b".to_owned();
        multi.batches.push(second_batch);
        multi.runs.push(second_run);
        multi.validate().expect("homogeneous rebuild chunks");
        multi.batches[1].force = false;
        assert!(multi.validate().is_err(), "one request cannot mix modes");

        let mut old_route = result.clone();
        old_route.batches[0].execution_snapshot = awaiting_execution_snapshot();
        assert!(old_route.batches[0].validate().is_ok());
        assert!(old_route.validate().is_err(), "require managed Task route");
        old_route.batches[0].engine_selector = ResourceIndexBatchEngineSelector::Legacy;
        old_route.batches[0].stage1_direct_prompt_catalog = None;
        old_route.batches[0].stage1_structure_only = false;
        assert!(old_route.batches[0].validate().is_ok());
        assert!(old_route.validate().is_err(), "legacy force remains separate");

        let mut caller_binding = result.clone();
        caller_binding.batches[0].execution_snapshot.binding_revision = 2;
        assert!(caller_binding.validate().is_err());

        let mut fact_plan = result;
        fact_plan.runs[0].stage1_direct_target_plan = Some(ResourceManagerStage1DirectTargetPlan {
            source_document_revision: 1,
            source_credential_revision: 1,
            source_projection_sha256: "a".repeat(64),
            target_item_ids: vec!["item-a".to_owned()],
        });
        assert!(fact_plan.runs[0].validate().is_ok());
        assert!(fact_plan.validate().is_err(), "no fact work in a rebuild");
    }

    #[test]
    fn semantic_profiles_reserve_external_sources_and_evaluations() {
        let mut semantics = ResourceManagerPackageLlmSemantics {
            external_references: vec![ResourceManagerExternalReference {
                source_kind: "official".to_owned(),
                label: "Official page".to_owned(),
                url: "https://example.com/resource".to_owned(),
                observed_at_unix_ms: Some(10),
            }],
            external_evaluations: vec![ResourceManagerExternalEvaluation {
                source_name: "Example Review".to_owned(),
                source_url: Some("https://example.com/review".to_owned()),
                score: Some("8.5/10".to_owned()),
                short_review: Some("A compact review summary".to_owned()),
                long_review: None,
                observed_at_unix_ms: Some(11),
            }],
            ..Default::default()
        };
        assert!(semantics.validate().is_ok());
        semantics.external_references[0].url = "file:///private/index".to_owned();
        assert!(semantics.validate().is_err());

        let legacy =
            serde_json::from_value::<ResourceManagerPackageLlmSemantics>(serde_json::json!({
                "category": null,
                "keywords": [],
                "short_summary": null,
                "long_summary": null,
                "tags": [],
                "provenance": null
            }))
            .expect("older semantic records receive empty additive fields");
        assert!(legacy.external_evaluations.is_empty());
    }

    #[test]
    fn external_evaluations_have_no_artificial_item_count_limit() {
        let semantics = ResourceManagerPackageLlmSemantics {
            external_evaluations: (0..180)
                .map(|index| ResourceManagerExternalEvaluation {
                    source_name: format!("Review {index}"),
                    source_url: Some(format!("https://example.com/reviews/{index}")),
                    score: None,
                    short_review: Some("Sourced review".to_owned()),
                    long_review: None,
                    observed_at_unix_ms: Some(10),
                })
                .collect(),
            ..Default::default()
        };
        assert!(semantics.validate().is_ok());
    }

    #[test]
    fn index_document_has_no_local_location_or_database_identity_fields() {
        let document = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "A: Study".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: Some(10),
                total_size_bytes: Some(128),
                captured_at_unix_ms: 20,
            },
            package_script_facts: script_facts(),
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: ResourceIndexStageState::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "run-1".to_owned(),
                pipeline_id: "resource.pipeline.document".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["metadata".to_owned()],
                semantic_producers: Vec::new(),
                committed_at_unix_ms: 30,
            },
        };
        assert!(document.validate().is_ok());
        assert_eq!(document.schema_version, 2);
        assert!(
            document
                .index_stage
                .execution_mode
                .is_legacy_compatibility()
        );
        let mut v1_requires_codec = document.clone();
        v1_requires_codec.schema_version = RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION;
        assert!(
            v1_requires_codec.validate().is_err(),
            "the public v2 contract must not validate legacy v1 bytes directly"
        );
        let mut leaked = document.clone();
        leaked.package_semantics.long_summary = Some("C:\\private\\notes".to_owned());
        assert!(leaked.validate().is_err());
        let value = serde_json::to_value(document).expect("serialize");
        assert!(value.get("entry_id").is_none());
        assert!(value.get("resource_id").is_none());
        assert!(value.to_string().find("absolute").is_none());
    }

    #[test]
    fn index_document_fact_snapshot_items_must_match_document_items_exactly() {
        let item = resource_item("item-1");
        let mut index_stage = staged_fact_snapshot(1);
        index_stage
            .fact_snapshot
            .as_mut()
            .expect("fact snapshot")
            .item_ids = vec![item.item_id.clone()];
        index_stage
            .fact_snapshot
            .as_mut()
            .expect("fact snapshot")
            .classifications = vec![unresolved_resource_classification("item-1")];
        let document = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Package".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: Some(10),
                total_size_bytes: Some(128),
                captured_at_unix_ms: 20,
            },
            package_script_facts: script_facts(),
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: vec![item],
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage,
            provenance: ResourceIndexDocumentProvenance {
                run_id: "run-facts".to_owned(),
                pipeline_id: "resource.pipeline.document".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["metadata".to_owned()],
                semantic_producers: Vec::new(),
                committed_at_unix_ms: 30,
            },
        };
        document
            .validate()
            .expect("matching document and fact item identities");

        let mut missing = document.clone();
        missing
            .index_stage
            .fact_snapshot
            .as_mut()
            .expect("fact snapshot")
            .item_ids
            .clear();
        assert!(missing.validate().is_err());

        let mut extra = document;
        extra
            .index_stage
            .fact_snapshot
            .as_mut()
            .expect("fact snapshot")
            .item_ids
            .push("item-2".to_owned());
        assert!(extra.validate().is_err());
    }

    #[test]
    fn legacy_index_and_catalog_documents_default_to_no_artifact_refs() {
        let document = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Legacy".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: Some(10),
                total_size_bytes: Some(128),
                captured_at_unix_ms: 20,
            },
            package_script_facts: script_facts(),
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: ResourceIndexStageState::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "run-legacy".to_owned(),
                pipeline_id: "resource.pipeline.document".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["metadata".to_owned()],
                semantic_producers: Vec::new(),
                committed_at_unix_ms: 30,
            },
        };
        let mut document_json = serde_json::to_value(document).expect("serialize document");
        assert!(document_json.get("published_sections").is_none());
        document_json
            .as_object_mut()
            .expect("document object")
            .remove("artifact_refs");
        document_json
            .as_object_mut()
            .expect("document object")
            .remove("orphaned_artifacts");
        document_json
            .as_object_mut()
            .expect("document object")
            .remove("index_stage");
        let legacy_document =
            serde_json::from_value::<ResourceIndexDocument>(document_json).expect("legacy index");
        assert!(legacy_document.artifact_refs.is_empty());
        assert!(legacy_document.orphaned_artifacts.is_empty());
        assert!(legacy_document.published_sections.is_empty());
        assert!(
            legacy_document
                .index_stage
                .execution_mode
                .is_legacy_compatibility()
        );
        legacy_document
            .validate()
            .expect("v2 writer defaults remain valid");

        let mut resource_json =
            serde_json::to_value(resource("legacy-entry", 99)).expect("serialize resource");
        resource_json
            .as_object_mut()
            .expect("resource object")
            .remove("artifact_refs");
        resource_json
            .as_object_mut()
            .expect("resource object")
            .remove("orphaned_artifacts");
        resource_json
            .as_object_mut()
            .expect("resource object")
            .remove("index_stage");
        let legacy_resource = serde_json::from_value::<ResourceManagerResourceInfo>(resource_json)
            .expect("legacy resource");
        assert!(legacy_resource.artifact_refs.is_empty());
        assert!(legacy_resource.orphaned_artifacts.is_empty());
        assert!(
            legacy_resource
                .index_stage
                .execution_mode
                .is_legacy_compatibility()
        );
        legacy_resource
            .validate()
            .expect("legacy catalog projection remains valid");
    }

    #[test]
    fn historical_four_attempt_catalog_projection_remains_readable() {
        let mut historical = resource("legacy-four-attempts", 99);
        historical.index_execution.max_attempts = RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS;
        historical.index_execution.attempt_count = 4;
        historical.index_execution.last_feedback_code =
            Some("resource.index_legacy_terminal".to_owned());
        historical
            .validate()
            .expect("historical four-attempt projection");

        assert_eq!(
            ResourceManagerIndexExecution::default().max_attempts,
            RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS
        );
        historical.index_execution.max_attempts = RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS + 1;
        assert!(historical.validate().is_err());
    }

    #[test]
    fn index_control_is_revision_fenced_and_progress_is_exact() {
        let mut control = ResourceManagerIndexControlRequest {
            batch_id: "resource-index-batch-control".to_owned(),
            expected_control_revision: 1,
            action: ResourceManagerIndexControlAction::Pause,
        };
        assert!(control.validate().is_ok());
        control.expected_control_revision = 0;
        assert!(control.validate().is_err());

        let mut progress = ResourceManagerIndexRunProgress {
            run_id: "resource-index-run-progress".to_owned(),
            batch_id: "resource-index-batch-control".to_owned(),
            entry_id: "entry-a".to_owned(),
            status: ResourceManagerIndexRunStatus::Running,
            current_stage_id: "resource.index.semantic".to_owned(),
            current_stage_label: "Semantic indexing".to_owned(),
            total_steps: 4,
            completed_steps: 1,
            progress_basis_points: 2_500,
            attempt_count: 1,
            max_attempts: 4,
            waiting_reason: None,
            last_feedback_code: Some("resource.index_running".to_owned()),
            next_retry_at_unix_ms: None,
            exact_error_path: None,
            revision: 2,
            updated_at_unix_ms: 10,
        };
        assert!(progress.validate().is_ok());
        progress.max_attempts = RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS + 1;
        assert!(progress.validate().is_err());
        progress.max_attempts = RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS;
        progress.progress_basis_points = 2_499;
        assert!(progress.validate().is_err());
    }

    #[test]
    fn activity_cursor_request_rejects_lossy_or_unbounded_shapes() {
        let mut request = ResourceManagerIndexActivityLoadRequest {
            terminal_limit: RESOURCE_MANAGER_INDEX_ACTIVITY_MAX_TERMINAL_BATCHES,
            after_revision: Some(1),
        };
        assert!(request.validate().is_ok());
        request.after_revision = Some(0);
        assert!(request.validate().is_err());
        request.after_revision = None;
        request.terminal_limit = RESOURCE_MANAGER_INDEX_ACTIVITY_MAX_TERMINAL_BATCHES + 1;
        assert!(request.validate().is_err());
    }

    #[test]
    fn classification_confirmation_is_bounded_sorted_and_double_fenced() {
        let choice = ResourceManagerIndexClassificationPipelineChoice {
            pipeline_id: "resource.index_pipeline.document".to_owned(),
            pipeline_version: 1,
            classification_id: "resource.document".to_owned(),
            display_name: "Document research".to_owned(),
        };
        let summary = ResourceManagerIndexPendingClassificationConfirmation {
            batch_id: "resource-index-batch-confirm".to_owned(),
            run_id: "resource-index-run-confirm".to_owned(),
            entry_id: "entry-a".to_owned(),
            expected_progress_revision: 3,
            expected_control_revision: 2,
            pipeline_options: vec![choice.clone()],
            items: vec![ResourceManagerIndexPendingClassificationItem {
                item_id: "item-a".to_owned(),
                confidence_basis_points: 4_000,
                rationale: "The local evidence is ambiguous.".to_owned(),
                suggested_pipeline: Some(choice.clone()),
            }],
        };
        assert!(summary.validate().is_ok());

        let mut request = ResourceManagerIndexClassificationConfirmationRequest {
            batch_id: summary.batch_id,
            run_id: summary.run_id,
            expected_progress_revision: summary.expected_progress_revision,
            expected_control_revision: summary.expected_control_revision,
            selections: vec![ResourceManagerIndexClassificationSelection {
                item_id: "item-a".to_owned(),
                pipeline: choice,
            }],
        };
        assert!(request.validate().is_ok());
        request.expected_control_revision = 0;
        assert!(request.validate().is_err());
    }

    #[test]
    fn activity_confirmation_window_reports_the_exact_total_without_dropping_work() {
        let batch_id = "resource-index-batch-window".to_owned();
        let control = ResourceManagerIndexControlSnapshot {
            batch_id: batch_id.clone(),
            state: ResourceManagerIndexControlState::Active,
            revision: 1,
            last_feedback_code: Some("resource.index_waiting_for_confirmation".to_owned()),
            updated_at_unix_ms: 10,
        };
        let run_progress = (1..=5)
            .map(|index| ResourceManagerIndexRunProgress {
                run_id: format!("resource-index-run-{index}"),
                batch_id: batch_id.clone(),
                entry_id: format!("entry-{index}"),
                status: ResourceManagerIndexRunStatus::WaitingForChannel,
                current_stage_id: "resource.index_waiting_for_confirmation".to_owned(),
                current_stage_label: "Waiting for classification confirmation".to_owned(),
                total_steps: 1,
                completed_steps: 0,
                progress_basis_points: 0,
                attempt_count: 1,
                max_attempts: RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS,
                waiting_reason: Some("resource.index_waiting_for_confirmation".to_owned()),
                last_feedback_code: Some("resource.index_waiting_for_confirmation".to_owned()),
                next_retry_at_unix_ms: None,
                exact_error_path: None,
                revision: 1,
                updated_at_unix_ms: 10,
            })
            .collect::<Vec<_>>();
        let choice = ResourceManagerIndexClassificationPipelineChoice {
            pipeline_id: "resource.index_pipeline.document".to_owned(),
            pipeline_version: 1,
            classification_id: "resource.document".to_owned(),
            display_name: "Document research".to_owned(),
        };
        let confirmations = run_progress
            .iter()
            .take(RESOURCE_MANAGER_INDEX_ACTIVITY_CONFIRMATION_WINDOW)
            .map(
                |progress| ResourceManagerIndexPendingClassificationConfirmation {
                    batch_id: batch_id.clone(),
                    run_id: progress.run_id.clone(),
                    entry_id: progress.entry_id.clone(),
                    expected_progress_revision: progress.revision,
                    expected_control_revision: control.revision,
                    pipeline_options: vec![choice.clone()],
                    items: vec![ResourceManagerIndexPendingClassificationItem {
                        item_id: format!("item-{}", progress.entry_id),
                        confidence_basis_points: 4_000,
                        rationale: "The mechanical evidence is ambiguous.".to_owned(),
                        suggested_pipeline: None,
                    }],
                },
            )
            .collect::<Vec<_>>();
        let mut activity = ResourceManagerIndexBatchActivity {
            batch: ResourceManagerIndexBatchActivitySummary {
                batch_id: batch_id.clone(),
                status: ResourceManagerIndexRunStatus::WaitingForChannel,
                execution_mode: ResourceIndexStageExecutionMode::Automatic,
                engine_selector: ResourceIndexBatchEngineSelector::Legacy,
                resource_count: 5,
                created_at_unix_ms: 10,
                updated_at_unix_ms: 10,
            },
            progress: ResourceManagerIndexBatchProgress {
                batch_id: batch_id.clone(),
                status: ResourceManagerIndexRunStatus::WaitingForChannel,
                control,
                total_count: 5,
                completed_count: 0,
                failed_count: 0,
                cancelled_count: 0,
                active_count: 0,
                waiting_count: 5,
                progress_basis_points: 0,
                current_run_id: Some(run_progress[0].run_id.clone()),
                current_entry_id: Some(run_progress[0].entry_id.clone()),
                current_stage_id: Some(run_progress[0].current_stage_id.clone()),
                current_stage_label: Some(run_progress[0].current_stage_label.clone()),
                waiting_reason: Some("resource.index_waiting_for_confirmation".to_owned()),
                last_feedback_code: Some("resource.index_waiting_for_confirmation".to_owned()),
                exact_error_path: None,
                updated_at_unix_ms: 10,
            },
            run_progress,
            item_progress_total_count: 0,
            item_progress: Vec::new(),
            pipeline_id: None,
            pipeline_version: None,
            pipeline_fingerprint: None,
            pipeline_display_name: None,
            execution_route_state: ResourceIndexExecutionRouteState::LegacyUnresolved,
            batch_frozen_route: None,
            run_checkpoints: Vec::new(),
            pending_classification_confirmation_total_count: 5,
            pending_classification_confirmations: confirmations,
        };
        assert!(activity.validate().is_ok());

        let mut checkpoint_activity = activity.clone();
        checkpoint_activity.pipeline_id = Some("resource.index_pipeline.root".to_owned());
        checkpoint_activity.pipeline_version = Some(1);
        checkpoint_activity.pipeline_fingerprint = Some("a".repeat(64));
        checkpoint_activity.pipeline_display_name = Some("Resource classifier".to_owned());
        checkpoint_activity.execution_route_state = ResourceIndexExecutionRouteState::Frozen;
        checkpoint_activity.batch_frozen_route = Some(ResourceManagerIndexFrozenRouteActivity {
            selection_kind: ResourceManagerIndexRouteSelectionKind::Default,
            channel_id: "channel-a".to_owned(),
            model_id: "model-a".to_owned(),
            definition_fingerprint: "b".repeat(64),
        });
        checkpoint_activity.run_checkpoints = vec![ResourceManagerIndexRunCheckpointActivity {
            run_id: checkpoint_activity.run_progress[0].run_id.clone(),
            invocation_phase: ResourceManagerIndexLlmInvocationPhase::Accepted,
            invocation_generation: checkpoint_activity.run_progress[0].attempt_count,
            model_call_number: 1,
            step_id: "attempt-1-classification".to_owned(),
            current_action_kind: ResourceManagerIndexCurrentActionKind::Llm,
            current_action_step_id: "attempt-1-classification".to_owned(),
            invocation_matches_current_action: true,
            web_search_failure_count: None,
            web_search_failure_limit: None,
            pipeline_id: "resource.index_pipeline.root".to_owned(),
            pipeline_version: 1,
            pipeline_display_name: Some("Resource classifier".to_owned()),
            plan_hash: "a".repeat(64),
            node_id: "classify_and_resolve_items".to_owned(),
            completed_steps: checkpoint_activity.run_progress[0].completed_steps,
            frozen_route: ResourceManagerIndexFrozenRouteActivity {
                selection_kind: ResourceManagerIndexRouteSelectionKind::Default,
                channel_id: "channel-a".to_owned(),
                model_id: "model-a".to_owned(),
                definition_fingerprint: "b".repeat(64),
            },
        }];
        assert!(checkpoint_activity.validate().is_ok());
        checkpoint_activity.run_checkpoints[0].model_call_number = 0;
        assert!(checkpoint_activity.validate().is_err());
        checkpoint_activity.run_checkpoints[0].model_call_number =
            RESOURCE_MANAGER_INDEX_LEGACY_LOGICAL_LLM_MAX_CALLS;
        assert!(checkpoint_activity.validate().is_ok());
        checkpoint_activity.run_checkpoints[0].model_call_number = 5;
        assert!(checkpoint_activity.validate().is_err());
        checkpoint_activity.run_checkpoints[0].model_call_number = 1;
        checkpoint_activity.run_checkpoints[0].completed_steps = 1;
        assert!(checkpoint_activity.validate().is_err());

        activity.pending_classification_confirmation_total_count = 4;
        assert!(activity.validate().is_err());
        activity.pending_classification_confirmation_total_count = 5;
        activity.pending_classification_confirmations.pop();
        assert!(activity.validate().is_err());
    }

    #[test]
    fn activity_checkpoint_accepts_durable_lifecycle_handoffs_without_accepting_drift() {
        let progress = |status, stage: &str, completed_steps| ResourceManagerIndexRunProgress {
            run_id: "resource-index-run-1".to_owned(),
            batch_id: "resource-index-batch-1".to_owned(),
            entry_id: "entry-1".to_owned(),
            status,
            current_stage_id: stage.to_owned(),
            current_stage_label: "Stage".to_owned(),
            total_steps: 2,
            completed_steps,
            progress_basis_points: completed_steps * 5_000,
            attempt_count: 1,
            max_attempts: RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS,
            waiting_reason: None,
            last_feedback_code: None,
            next_retry_at_unix_ms: None,
            exact_error_path: None,
            revision: 1,
            updated_at_unix_ms: 10,
        };
        let checkpoint =
            |phase, node: &str, completed_steps| ResourceManagerIndexRunCheckpointActivity {
                run_id: "resource-index-run-1".to_owned(),
                invocation_phase: phase,
                invocation_generation: 1,
                model_call_number: 1,
                step_id: "attempt-1-node-a".to_owned(),
                current_action_kind: ResourceManagerIndexCurrentActionKind::Llm,
                current_action_step_id: "attempt-1-node-a".to_owned(),
                invocation_matches_current_action: true,
                web_search_failure_count: None,
                web_search_failure_limit: None,
                pipeline_id: "resource.index_pipeline.root".to_owned(),
                pipeline_version: 1,
                pipeline_display_name: Some("Resource classifier".to_owned()),
                plan_hash: "a".repeat(64),
                node_id: node.to_owned(),
                completed_steps,
                frozen_route: ResourceManagerIndexFrozenRouteActivity {
                    selection_kind: ResourceManagerIndexRouteSelectionKind::Default,
                    channel_id: "channel-a".to_owned(),
                    model_id: "model-a".to_owned(),
                    definition_fingerprint: "b".repeat(64),
                },
            };

        assert!(index_checkpoint_matches_progress(
            &checkpoint(
                ResourceManagerIndexLlmInvocationPhase::Accepted,
                "node-a",
                0
            ),
            &progress(ResourceManagerIndexRunStatus::Running, "node-a", 0),
        ));

        let mut search_checkpoint = checkpoint(
            ResourceManagerIndexLlmInvocationPhase::Accepted,
            "node-a",
            0,
        );
        search_checkpoint.current_action_kind = ResourceManagerIndexCurrentActionKind::WebSearch;
        search_checkpoint.invocation_matches_current_action = false;
        search_checkpoint.web_search_failure_count = Some(1);
        search_checkpoint.web_search_failure_limit = Some(3);
        assert!(search_checkpoint.validate().is_ok());
        search_checkpoint.web_search_failure_count = Some(4);
        assert!(search_checkpoint.validate().is_err());
        search_checkpoint.web_search_failure_count = None;
        assert!(search_checkpoint.validate().is_err());
        search_checkpoint.current_action_kind = ResourceManagerIndexCurrentActionKind::Llm;
        search_checkpoint.invocation_matches_current_action = true;
        search_checkpoint.web_search_failure_count = Some(1);
        assert!(search_checkpoint.validate().is_err());
        assert!(index_checkpoint_matches_progress(
            &checkpoint(
                ResourceManagerIndexLlmInvocationPhase::Accepted,
                "node-a",
                0
            ),
            &progress(
                ResourceManagerIndexRunStatus::WaitingForChannel,
                "resource.index_waiting_for_channel",
                0,
            ),
        ));
        assert!(index_checkpoint_matches_progress(
            &checkpoint(
                ResourceManagerIndexLlmInvocationPhase::Submitting,
                "node-a",
                0
            ),
            &progress(
                ResourceManagerIndexRunStatus::Running,
                "resource.index_running",
                0,
            ),
        ));
        assert!(index_checkpoint_matches_progress(
            &checkpoint(
                ResourceManagerIndexLlmInvocationPhase::Accepted,
                "node-a",
                0
            ),
            &progress(
                ResourceManagerIndexRunStatus::Running,
                "validate_and_commit",
                1,
            ),
        ));
        assert!(index_checkpoint_matches_progress(
            &checkpoint(
                ResourceManagerIndexLlmInvocationPhase::Prepared,
                "node-b",
                1
            ),
            &progress(ResourceManagerIndexRunStatus::Running, "node-a", 0),
        ));
        assert!(!index_checkpoint_matches_progress(
            &checkpoint(
                ResourceManagerIndexLlmInvocationPhase::Accepted,
                "node-a",
                0
            ),
            &progress(ResourceManagerIndexRunStatus::Running, "node-b", 0),
        ));
    }

    #[test]
    fn terminal_activity_keeps_a_checkpoint_receipt_without_reopening_its_cursor() {
        let batch_id = "resource-index-batch-1".to_owned();
        let run_id = "resource-index-run-1".to_owned();
        let control = ResourceManagerIndexControlSnapshot {
            batch_id: batch_id.clone(),
            state: ResourceManagerIndexControlState::Active,
            revision: 2,
            last_feedback_code: Some("resource.index_failed".to_owned()),
            updated_at_unix_ms: 12,
        };
        let run_progress = ResourceManagerIndexRunProgress {
            run_id: run_id.clone(),
            batch_id: batch_id.clone(),
            entry_id: "entry-1".to_owned(),
            status: ResourceManagerIndexRunStatus::Failed,
            current_stage_id: "resource.index_failed".to_owned(),
            current_stage_label: "Failed".to_owned(),
            total_steps: 1,
            completed_steps: 1,
            progress_basis_points: 10_000,
            attempt_count: 1,
            max_attempts: RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS,
            waiting_reason: None,
            last_feedback_code: Some("resource.index_failed".to_owned()),
            next_retry_at_unix_ms: None,
            exact_error_path: None,
            revision: 3,
            updated_at_unix_ms: 12,
        };
        let mut activity = ResourceManagerIndexBatchActivity {
            batch: ResourceManagerIndexBatchActivitySummary {
                batch_id: batch_id.clone(),
                status: ResourceManagerIndexRunStatus::Failed,
                execution_mode: ResourceIndexStageExecutionMode::Automatic,
                engine_selector: ResourceIndexBatchEngineSelector::Legacy,
                resource_count: 1,
                created_at_unix_ms: 10,
                updated_at_unix_ms: 12,
            },
            progress: ResourceManagerIndexBatchProgress {
                batch_id: batch_id.clone(),
                status: ResourceManagerIndexRunStatus::Failed,
                control,
                total_count: 1,
                completed_count: 0,
                failed_count: 1,
                cancelled_count: 0,
                active_count: 0,
                waiting_count: 0,
                progress_basis_points: 10_000,
                current_run_id: None,
                current_entry_id: None,
                current_stage_id: None,
                current_stage_label: None,
                waiting_reason: None,
                last_feedback_code: Some("resource.index_failed".to_owned()),
                exact_error_path: None,
                updated_at_unix_ms: 12,
            },
            run_progress: vec![run_progress],
            item_progress_total_count: 0,
            item_progress: Vec::new(),
            pipeline_id: Some("resource.fact_stage".to_owned()),
            pipeline_version: Some(1),
            pipeline_fingerprint: Some("a".repeat(64)),
            pipeline_display_name: Some("Resource fact stage".to_owned()),
            execution_route_state: ResourceIndexExecutionRouteState::Frozen,
            batch_frozen_route: Some(ResourceManagerIndexFrozenRouteActivity {
                selection_kind: ResourceManagerIndexRouteSelectionKind::Default,
                channel_id: "channel-a".to_owned(),
                model_id: "model-a".to_owned(),
                definition_fingerprint: "b".repeat(64),
            }),
            run_checkpoints: vec![ResourceManagerIndexRunCheckpointActivity {
                run_id,
                invocation_phase: ResourceManagerIndexLlmInvocationPhase::Accepted,
                invocation_generation: 1,
                model_call_number: 1,
                step_id: "attempt-1-staged-values-batch-001".to_owned(),
                current_action_kind: ResourceManagerIndexCurrentActionKind::Llm,
                current_action_step_id: "attempt-1-staged-values-batch-001".to_owned(),
                invocation_matches_current_action: true,
                web_search_failure_count: None,
                web_search_failure_limit: None,
                pipeline_id: "resource.fact_stage".to_owned(),
                pipeline_version: 1,
                pipeline_display_name: Some("Resource fact stage".to_owned()),
                plan_hash: "c".repeat(64),
                node_id: "fill_fact_values".to_owned(),
                completed_steps: 3,
                frozen_route: ResourceManagerIndexFrozenRouteActivity {
                    selection_kind: ResourceManagerIndexRouteSelectionKind::Default,
                    channel_id: "channel-a".to_owned(),
                    model_id: "model-a".to_owned(),
                    definition_fingerprint: "b".repeat(64),
                },
            }],
            pending_classification_confirmation_total_count: 0,
            pending_classification_confirmations: Vec::new(),
        };
        assert!(
            activity.validate().is_ok(),
            "a terminal checkpoint is an audit receipt, not an active progress cursor"
        );

        activity.batch.status = ResourceManagerIndexRunStatus::Running;
        activity.progress.status = ResourceManagerIndexRunStatus::Running;
        activity.progress.failed_count = 0;
        activity.progress.active_count = 1;
        activity.progress.current_run_id = Some(activity.run_progress[0].run_id.clone());
        activity.progress.current_entry_id = Some(activity.run_progress[0].entry_id.clone());
        activity.progress.current_stage_id = Some("fill_fact_values".to_owned());
        activity.progress.current_stage_label = Some("Fill fact values".to_owned());
        activity.run_progress[0].status = ResourceManagerIndexRunStatus::Running;
        activity.run_progress[0].completed_steps = 0;
        activity.run_progress[0].progress_basis_points = 0;
        activity.run_progress[0].current_stage_id = "fill_fact_values".to_owned();
        activity.run_progress[0].current_stage_label = "Fill fact values".to_owned();
        assert!(
            activity.validate().is_err(),
            "the same cursor drift must remain invalid while execution is active"
        );
    }

    #[test]
    fn whole_package_fact_rerun_freezes_package_facts_but_partial_rerun_cannot() {
        let package_digest = "d".repeat(64);
        let targets = vec![
            ResourceIndexFactReplacementTarget {
                internal_group_key: "group-a".to_owned(),
                item_ids: vec!["item-a".to_owned()],
                expected_fact_sha256: "a".repeat(64),
            },
            ResourceIndexFactReplacementTarget {
                internal_group_key: "group-b".to_owned(),
                item_ids: vec!["item-b".to_owned()],
                expected_fact_sha256: "b".repeat(64),
            },
        ];
        let whole = ResourceManagerIndexFactReviewRerun {
            document_revision: 1,
            fact_snapshot_revision: 1,
            fact_generation: 1,
            source_document_sha256: "c".repeat(64),
            replace_package_facts: true,
            expected_package_facts_sha256: Some(package_digest),
            item_ids: vec!["item-a".to_owned(), "item-b".to_owned()],
            replacement_targets: targets.clone(),
        };
        whole.validate().expect("whole-package rerun");

        let mut partial = whole.clone();
        partial.replace_package_facts = false;
        partial.expected_package_facts_sha256 = None;
        partial.replacement_targets = vec![targets[0].clone()];
        partial.validate().expect("partial item rerun");

        partial.replace_package_facts = true;
        partial.expected_package_facts_sha256 = Some("d".repeat(64));
        assert!(
            partial.validate().is_err(),
            "a partial target set cannot own package facts"
        );
    }
}
