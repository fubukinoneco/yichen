use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, State};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, LLM_WORKBENCH_RUN_SCHEMA_VERSION,
    LlmToolboxOperation, LlmToolboxRoute, LlmToolboxRouteCatalogRequest,
    LlmWorkbenchRunExecutionProfile, LlmWorkbenchRunReference, LlmWorkbenchRunState,
    LlmWorkbenchRunSubmitRequest, RESOURCE_STAGE3_KNOWLEDGE_BATCH_START_OPERATION,
    ResourceBoundaryKind, ResourceDatabaseSourceBinding, ResourceStage3ArgumentBoundaries,
    ResourceStage3InstructionalBoundaries, ResourceStage3KnowledgeBatchSelection,
    ResourceStage3KnowledgeBatchStartRequest, ResourceStage3KnowledgeBatchStartResult,
    ResourceStage3KnowledgeBatchTargetIdentity, ResourceStage3LineRange,
    ResourceStage3SliceClassificationDefinition, ResourceStage3SliceSemanticMetadata,
    ResourceStage3SliceToolKind, ResourceStage3SliceToolPlan, ResourceStage3SliceToolPlanKind,
    Retryability, XingshiKnowledgeMaterialIngestRequest, XingshiKnowledgeMaterialIngestResult,
    XingshiKnowledgeMaterialSourceKind,
};
use yichen_document_native::{
    DocumentMaterialRenderPage, DocumentMaterialRoute, DocumentMaterialWorker,
    MATERIAL_WORKER_DEFAULT_MAX_INPUT_BYTES, MATERIAL_WORKER_MAX_PAGES,
};
use yichen_resource::stage3::{
    RESOURCE_DATABASE_INDEX_ADMISSION_BUSY_CODE, RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
    Stage3ClassificationRegistry, Stage3DecodedText, Stage3KnowledgeBatchCompletionError,
    Stage3KnowledgeBatchCompletionPort, Stage3KnowledgeBatchPlanner,
    Stage3KnowledgeBatchSourceError, Stage3KnowledgeBatchSourcePort, Stage3KnowledgeBindingState,
    Stage3KnowledgeCancelEvidence, Stage3KnowledgeControlGate, Stage3KnowledgeExecutionError,
    Stage3KnowledgeExecutionErrorKind,
    Stage3KnowledgeIndexCommand, Stage3KnowledgeIndexError, Stage3KnowledgeIndexErrorKind,
    Stage3KnowledgeIndexService, Stage3KnowledgeIndexWorkbenchPort, Stage3KnowledgeIngestError,
    Stage3KnowledgeIngestPort, Stage3KnowledgeInputRoute, Stage3KnowledgeOcrError,
    Stage3KnowledgeOcrTextPort, Stage3KnowledgePackageSnapshot, Stage3KnowledgePackageTarget,
    Stage3KnowledgePatternRequest, Stage3KnowledgeSemanticRepair, Stage3KnowledgeSemanticRequest,
    Stage3KnowledgeSourceInput, Stage3KnowledgeTaskClaim, Stage3KnowledgeWorkbenchError,
    Stage3OcrCancellationProbe, Stage3OcrCancellationState, Stage3OcrExperimentLimits,
    Stage3OcrExperimentRequest, Stage3OcrExperimentService, WorkbenchStage3OcrHost,
    classify_stage3_knowledge_input, decode_stage3_normalized_utf8_owned, decode_stage3_text,
    prepare_stage3_knowledge_text, stage3_knowledge_snapshot_source_fence,
};
use yichen_resource::{
    PostgresResourceIdentityStore, ResourceDatabaseCommitRequest,
    ResourceDatabaseCompletionInspection, commit_resource_database_index,
    database_index_relative_paths, inspect_resource_database_completion,
    resolve_current_resource_database_source,
};
use yichen_xingshi_bridge::PostgresXingshiKnowledgeStore;

use crate::auth::DesktopIdentityState;
use crate::authenticated_resource_store_if_ready;
use crate::ipc;
use crate::llm_workbench::{DesktopLlmWorkbenchRuntimeBridge, DesktopLlmWorkbenchState};
use crate::postgres::DesktopPostgresState;
use crate::resource_manager::{
    DesktopResourceManagerState, LOCAL_INDEX_LATER_STAGES_ENABLED, STAGE3_EXECUTION_DISABLED,
    Stage3KnowledgeLocalPackage, Stage3KnowledgeLocalSource,
    authentication_required, failed, identity_unavailable, read_stage3_knowledge_local_source,
    resolve_stage3_knowledge_local_package, resource_index_execution_disabled, runtime_unavailable,
    validate_request,
};
use crate::resource_stage3_classification_runtime::DesktopResourceStage3ClassificationState;
use crate::resource_stage3_ocr_checkpoint::{
    OcrAssembledCopy, OcrCheckpointError, OcrCheckpointErrorKind, OcrCheckpointIdentity,
    OcrCheckpointSession, OcrPageExecutionTrace, retire_ocr_checkpoint,
    retire_ocr_checkpoints_for_source,
};

const KNOWLEDGE_ORIGIN_ID: &str = "resource_stage3_knowledge";
/// Only pre-admission, read-only gate work may use this deadline. The durable
/// admission itself has database-scoped contention bounds instead, so a
/// caller never receives a timeout while its write can still commit.
const DATABASE_INDEX_GATE_DEADLINE: Duration = Duration::from_secs(3);
const WORKBENCH_POLL_INTERVAL: Duration = Duration::from_millis(250);
const WORKBENCH_CONTROL_POLL_TIMEOUT: Duration = Duration::from_secs(2);
const WORKBENCH_DEADLINE: Duration = Duration::from_secs(20 * 60);
const WORKBENCH_CONTEXT_BUDGET_BYTES: usize = 240 * 1024;
const WORKBENCH_JSON_OUTPUT_BUDGET_BYTES: usize = 256 * 1024;
const PATTERN_EVIDENCE_BYTES: usize = 192 * 1024;
const PATTERN_REPAIR_CONTEXT_RESERVE_BYTES: usize = 24 * 1024;
const PATTERN_PRIMARY_CONTEXT_BUDGET_BYTES: usize =
    WORKBENCH_CONTEXT_BUDGET_BYTES - PATTERN_REPAIR_CONTEXT_RESERVE_BYTES;
const SEMANTIC_REPAIR_CONTEXT_RESERVE_BYTES: usize = 16 * 1024;
const DATABASE_COMMIT_BOUNDARY_WAIT: Duration = Duration::from_secs(2 * 60);
const DATABASE_COMMIT_BOUNDARY_POLL: Duration = WORKBENCH_CONTROL_POLL_TIMEOUT;

#[derive(Clone)]
enum DeferredKnowledgeSource {
    Local {
        package: Stage3KnowledgeLocalPackage,
        target: Stage3KnowledgeLocalSource,
    },
}

static SOURCE_COMMIT_LOCKS: OnceLock<Mutex<BTreeMap<String, Weak<Mutex<()>>>>> = OnceLock::new();
type KnowledgeOwnerPumpKey = (String, String, String);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct KnowledgeOwnerPumpState {
    /// A schedule which arrives while the owner pump is active must survive
    /// the pump's empty-claim observation.  The pump consumes this bit while
    /// holding the same mutex used by `schedule_*`, so cleanup cannot race a
    /// new admission into the queue.
    pending_wake: bool,
    wake_epoch: u64,
}

static KNOWLEDGE_OWNER_PUMPS: OnceLock<
    Mutex<BTreeMap<KnowledgeOwnerPumpKey, KnowledgeOwnerPumpState>>,
> = OnceLock::new();

fn register_or_wake_knowledge_owner_pump(
    key: &KnowledgeOwnerPumpKey,
) -> Result<bool, &'static str> {
    let pumps = KNOWLEDGE_OWNER_PUMPS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut active = pumps
        .lock()
        .map_err(|_| "resource.stage3.knowledge_runtime_unavailable")?;
    match active.entry(key.clone()) {
        Entry::Vacant(entry) => {
            entry.insert(KnowledgeOwnerPumpState::default());
            Ok(true)
        }
        Entry::Occupied(mut entry) => {
            let state = entry.get_mut();
            state.pending_wake = true;
            state.wake_epoch = state.wake_epoch.wrapping_add(1);
            Ok(false)
        }
    }
}

/// Atomically consumes a pending schedule wake, or retires the owner pump.
///
/// This is deliberately the same critical section as registration.  In
/// particular, a schedule that arrives between an empty claim and pump
/// cleanup either leaves `pending_wake` for the current pump or observes the
/// retired entry and starts a replacement pump; it can never be erased by a
/// later unconditional `remove`.
fn consume_or_remove_knowledge_owner_pump(key: &KnowledgeOwnerPumpKey) -> bool {
    let Some(pumps) = KNOWLEDGE_OWNER_PUMPS.get() else {
        return false;
    };
    let Ok(mut active) = pumps.lock() else {
        return false;
    };
    let action = match active.get_mut(key) {
        Some(state) if state.pending_wake => {
            state.pending_wake = false;
            true
        }
        Some(_) => false,
        None => false,
    };
    if !action {
        active.remove(key);
    }
    action
}

/// Retires a registration whose worker could not be created.
///
/// A failed spawn has no worker which can consume `pending_wake`; keeping the
/// entry would therefore make every later schedule look like an already-live
/// pump and permanently strand the durable queue.  Removal is serialized with
/// registration so a later schedule can become the replacement owner.
fn retire_failed_knowledge_owner_pump(key: &KnowledgeOwnerPumpKey) -> bool {
    let Some(pumps) = KNOWLEDGE_OWNER_PUMPS.get() else {
        return false;
    };
    let Ok(mut active) = pumps.lock() else {
        return false;
    };
    active.remove(key).is_some_and(|state| state.pending_wake)
}

fn source_commit_lock(source_key: &str) -> Arc<Mutex<()>> {
    let registry = SOURCE_COMMIT_LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut locks = registry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(source_key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(source_key.to_owned(), Arc::downgrade(&lock));
    lock
}

#[derive(Clone)]
struct KnowledgeExecutionTarget {
    source_key: String,
    source_revision: String,
    source_kind: XingshiKnowledgeMaterialSourceKind,
    resource_id: Option<u64>,
    item_id: Option<String>,
    credential_revision: Option<u64>,
    file_name: String,
    boundary_kind: ResourceBoundaryKind,
    database_indexed: bool,
    source: DeferredKnowledgeSource,
}

#[derive(Debug)]
enum TargetExecutionError {
    Source(String),
    Index(Stage3KnowledgeIndexError),
    Workbench(Stage3KnowledgeWorkbenchError),
    Ocr(Stage3KnowledgeOcrError),
}

impl TargetExecutionError {
    fn code(&self) -> &str {
        match self {
            Self::Source(code) => code.as_str(),
            Self::Index(error) => error.code(),
            Self::Workbench(error) => error.code.as_str(),
            Self::Ocr(error) => error.code.as_str(),
        }
    }

    fn source(code: impl Into<String>) -> Self {
        Self::Source(code.into())
    }

    fn retryable(&self) -> bool {
        match self {
            Self::Source(code) => {
                code.ends_with("_unavailable")
                    || *code == "resource.stage3.cleaned_copy_write_failed"
            }
            Self::Index(error) => error.retryable(),
            Self::Workbench(error) => error.retryable,
            Self::Ocr(error) => error.retryable,
        }
    }

    fn is_paused(&self) -> bool {
        self.code() == "resource.stage3.knowledge_paused"
    }

    fn is_cancelled(&self) -> bool {
        self.code() == "resource.stage3.knowledge_cancelled"
    }

    fn is_authority_lost(&self) -> bool {
        self.code().ends_with("_authority_lost")
    }
}

struct DurableTargetExecutionSuccess {
    source_sha256: String,
    cleaned_copy_ref: String,
    knowledge_version: u64,
}

struct DatabasePublicationBinding {
    credential_path: PathBuf,
    resource_id: u64,
    source: ResourceDatabaseSourceBinding,
    expected_previous_section_sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommitBoundaryWaitError {
    TimedOut,
    Poisoned,
    Interrupted(Stage3KnowledgeControlGate),
}

fn acquire_commit_boundary_with_control<'a, Control>(
    lock: &'a Mutex<()>,
    deadline: Instant,
    poll_interval: Duration,
    mut control: Control,
) -> Result<MutexGuard<'a, ()>, CommitBoundaryWaitError>
where
    Control: FnMut() -> Stage3KnowledgeControlGate,
{
    loop {
        match control() {
            Stage3KnowledgeControlGate::Continue => {}
            gate => return Err(CommitBoundaryWaitError::Interrupted(gate)),
        }
        match lock.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::Poisoned(_)) => {
                return Err(CommitBoundaryWaitError::Poisoned);
            }
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(poll_interval);
            }
            Err(TryLockError::WouldBlock) => return Err(CommitBoundaryWaitError::TimedOut),
        }
    }
}

impl From<Stage3KnowledgeIndexError> for TargetExecutionError {
    fn from(error: Stage3KnowledgeIndexError) -> Self {
        Self::Index(error)
    }
}

impl From<Stage3KnowledgeWorkbenchError> for TargetExecutionError {
    fn from(error: Stage3KnowledgeWorkbenchError) -> Self {
        Self::Workbench(error)
    }
}

impl From<Stage3KnowledgeOcrError> for TargetExecutionError {
    fn from(error: Stage3KnowledgeOcrError) -> Self {
        Self::Ocr(error)
    }
}

struct DesktopKnowledgeBatchSource {
    owner_id: String,
    local_store: Arc<PostgresResourceIdentityStore>,
    targets: Arc<Mutex<BTreeMap<String, KnowledgeExecutionTarget>>>,
}

impl Stage3KnowledgeBatchSourcePort for DesktopKnowledgeBatchSource {
    fn read_package(
        &mut self,
        selection: &ResourceStage3KnowledgeBatchSelection,
    ) -> Result<Stage3KnowledgePackageSnapshot, Stage3KnowledgeBatchSourceError> {
        match selection {
            ResourceStage3KnowledgeBatchSelection::Local { entry_id, .. } => {
                self.read_local_package(selection, entry_id)
            }
            ResourceStage3KnowledgeBatchSelection::External { .. } => {
                Err(source_error("resource.database_index.unsupported_item"))
            }
        }
    }
}

impl DesktopKnowledgeBatchSource {
    fn read_local_package(
        &self,
        selection: &ResourceStage3KnowledgeBatchSelection,
        entry_id: &str,
    ) -> Result<Stage3KnowledgePackageSnapshot, Stage3KnowledgeBatchSourceError> {
        let package = resolve_stage3_knowledge_local_package(
            self.local_store.as_ref(),
            &self.owner_id,
            entry_id,
        )
        .map_err(source_error)?;
        let mut planned = Vec::with_capacity(package.targets.len());
        let mut deferred = self
            .targets
            .lock()
            .map_err(|_| source_error("resource.stage3.knowledge_runtime_unavailable"))?;
        for target in &package.targets {
            let item_id = target
                .item_id
                .as_deref()
                .ok_or_else(|| source_error("resource.database_index.items_missing"))?;
            let source_revision = target.source_revision.clone();
            let source_key = format!("local:resource:{}:item:{}", package.resource_id, item_id);
            let batch_identity = ResourceStage3KnowledgeBatchTargetIdentity::Local {
                item_id: target.item_id.clone(),
            };
            planned.push(Stage3KnowledgePackageTarget {
                source_key: source_key.clone(),
                source_revision: source_revision.clone(),
                resource_id: Some(package.resource_id),
                identity: batch_identity,
                credential_revision: Some(package.credential_revision),
                file_name: target.file_name.clone(),
            });
            insert_deferred_target(
                &mut deferred,
                KnowledgeExecutionTarget {
                    source_key,
                    source_revision,
                    source_kind: if target.item_id.is_some() {
                        XingshiKnowledgeMaterialSourceKind::LocalItem
                    } else {
                        XingshiKnowledgeMaterialSourceKind::LocalResource
                    },
                    resource_id: Some(package.resource_id),
                    item_id: target.item_id.clone(),
                    credential_revision: Some(package.credential_revision),
                    file_name: target.file_name.clone(),
                    boundary_kind: target.boundary_kind,
                    database_indexed: target.database_indexed,
                    source: DeferredKnowledgeSource::Local {
                        package: package.clone(),
                        target: target.clone(),
                    },
                },
            )?;
        }
        Ok(Stage3KnowledgePackageSnapshot {
            selection: selection.clone(),
            targets: planned,
        })
    }
}

fn insert_deferred_target(
    targets: &mut BTreeMap<String, KnowledgeExecutionTarget>,
    target: KnowledgeExecutionTarget,
) -> Result<(), Stage3KnowledgeBatchSourceError> {
    if targets.insert(target.source_key.clone(), target).is_some() {
        return Err(source_error(
            "resource.stage3.knowledge_package_duplicate_source",
        ));
    }
    Ok(())
}

struct DesktopKnowledgeCompletion {
    targets: Arc<Mutex<BTreeMap<String, KnowledgeExecutionTarget>>>,
}

impl Stage3KnowledgeBatchCompletionPort for DesktopKnowledgeCompletion {
    fn is_completed(
        &mut self,
        source_key: &str,
        source_revision: &str,
    ) -> Result<bool, Stage3KnowledgeBatchCompletionError> {
        let targets = self
            .targets
            .lock()
            .map_err(|_| Stage3KnowledgeBatchCompletionError {
                code: "resource.database_index.completion_read_failed".to_owned(),
                message: "The credential completion projection is unavailable.".to_owned(),
            })?;
        let target =
            targets
                .get(source_key)
                .ok_or_else(|| Stage3KnowledgeBatchCompletionError {
                    code: "resource.database_index.completion_read_failed".to_owned(),
                    message: "The selected credential item is missing.".to_owned(),
                })?;
        if target.source_revision != source_revision {
            return Err(Stage3KnowledgeBatchCompletionError {
                code: "resource.database_index.completion_read_failed".to_owned(),
                message: "The selected credential item revision changed.".to_owned(),
            });
        }
        Ok(target.database_indexed)
    }
}

struct DesktopKnowledgeWorkbench<'a> {
    owner_id: String,
    runtime: DesktopLlmWorkbenchRuntimeBridge,
    execution_store: Arc<PostgresResourceIdentityStore>,
    claim: Stage3KnowledgeTaskClaim,
    cleaned_copy_ref: String,
    cleaned_text_sha256: String,
    cleaned_text: &'a str,
}

impl Stage3KnowledgeIndexWorkbenchPort for DesktopKnowledgeWorkbench<'_> {
    fn recognize_and_plan(
        &mut self,
        request: Stage3KnowledgePatternRequest,
    ) -> Result<ResourceStage3SliceToolPlan, Stage3KnowledgeWorkbenchError> {
        self.validate_binding(&request.cleaned_copy_ref, &request.cleaned_text_sha256)?;
        let source_line_count = u64::try_from(self.cleaned_text.lines().count()).map_err(|_| {
            workbench_error(
                "resource.stage3.workbench_context_invalid",
                "Cleaned-copy line count exceeds the supported range.",
                false,
            )
        })?;
        let (context, evidence_complete) =
            bounded_pattern_context(&request.classifications, self.cleaned_text).map_err(
                |message| {
                    workbench_error(
                        "resource.stage3.workbench_context_too_large",
                        message,
                        false,
                    )
                },
            )?;
        let output = self.run_single_response(
            "pattern",
            format!(
                "{} Choose one compatible strategy from the supplied contract. Return only one complete JSON object matching that strategy's exact shape.",
                request.prompt
            ),
            context.clone(),
            4_096,
        )?;
        match parse_and_validate_pattern_plan(
            &output,
            &request.classifications,
            source_line_count,
            evidence_complete,
        ) {
            Ok(plan) => Ok(plan),
            Err(first_error) => {
                let repair_context = pattern_repair_context(context, &output, &first_error)
                    .map_err(|message| {
                        workbench_error(
                            "resource.stage3.workbench_context_too_large",
                            message,
                            false,
                        )
                    })?;
                let repaired = self.run_single_response(
                    "pattern-repair",
                    "Correct the rejected slicing plan using the validation failure and the same source evidence. You may switch to any compatible strategy listed in strategy_choices. Return only one complete JSON object; do not explain the correction.".to_owned(),
                    repair_context,
                    4_096,
                )?;
                parse_and_validate_pattern_plan(
                    &repaired,
                    &request.classifications,
                    source_line_count,
                    evidence_complete,
                )
                .map_err(|_| {
                    workbench_error(
                        "resource.stage3.pattern_plan_invalid",
                        "Workbench returned an invalid slicing plan after one bounded correction attempt.",
                        false,
                    )
                })
            }
        }
    }

    fn semantic_metadata(
        &mut self,
        request: Stage3KnowledgeSemanticRequest,
    ) -> Result<Vec<ResourceStage3SliceSemanticMetadata>, Stage3KnowledgeWorkbenchError> {
        self.validate_binding(&request.cleaned_copy_ref, &request.cleaned_text_sha256)?;
        let bytes = self.cleaned_text.as_bytes();
        let mut slices = Vec::with_capacity(request.slices.len());
        for slice in &request.slices {
            let start = usize::try_from(slice.source_locator.normalized_start_byte)
                .map_err(|_| invalid_slice_binding())?;
            let end = usize::try_from(slice.source_locator.normalized_end_byte)
                .map_err(|_| invalid_slice_binding())?;
            let body = bytes
                .get(start..end)
                .and_then(|value| std::str::from_utf8(value).ok())
                .ok_or_else(invalid_slice_binding)?;
            if sha256_hex(body.as_bytes()) != slice.body_sha256 {
                return Err(invalid_slice_binding());
            }
            slices.push(json!({
                "node_id": slice.node_id,
                "kind": slice.kind,
                "title": slice.title,
                "start_line": slice.source_locator.start_line,
                "end_line": slice.source_locator.end_line,
                "body": body,
            }));
        }
        if request.attempt_ordinal > 1 {
            return Err(workbench_error(
                "resource.stage3.semantic_repair_attempt_invalid",
                "Semantic metadata permits at most one bounded correction attempt.",
                false,
            ));
        }
        if request.attempt_ordinal == 1 && request.repair.is_none() {
            return Err(workbench_error(
                "resource.stage3.semantic_repair_context_missing",
                "The bounded semantic correction is missing its rejected response and validation failure.",
                false,
            ));
        }
        let contexts = semantic_context_batches(
            &request.classification_id,
            request.batch_ordinal,
            request.attempt_ordinal,
            slices,
        )?;
        let mut records = Vec::new();
        for mut batch in contexts {
            if let Some(repair) = &request.repair {
                attach_semantic_repair_feedback(&mut batch.context, repair)?;
            }
            let instruction = if request.attempt_ordinal == 0 {
                "Return one JSON array with exactly one object per supplied node_id. Each object has: node_id copied exactly; summary as a non-empty string of at most 4096 characters; tags as at most 64 unique non-empty strings of at most 128 characters (use [] when there are no useful tags); attributes as a JSON object of at most 4096 encoded bytes (use {} when there are no attributes). Do not use null, string \"null\", empty strings, or the sentinel \"暂无\" in required summary."
            } else {
                "Use repair_feedback.validation_failure to correct the rejected metadata subset. Return one complete JSON array for every supplied node_id and no extras. Preserve the field contract: non-empty summary; unique tags or []; attributes object or {}; never null or empty-string placeholders. Do not repeat the rejected mistake."
            };
            let output = self.run_single_response(
                &batch.lane,
                format!("{} {instruction}", request.prompt),
                batch.context,
                8_192,
            )?;
            let value: Value = parse_unique_workbench_json(&output, WorkbenchJsonShape::Array)
                .map_err(|_| {
                    semantic_metadata_invalid(
                        &output,
                        "Response must contain exactly one complete JSON array.",
                    )
                })?;
            let mut parsed: Vec<ResourceStage3SliceSemanticMetadata> =
                serde_json::from_value(value).map_err(|error| {
                    semantic_metadata_invalid(
                        &output,
                        &format!("Typed metadata contract rejected the response: {error}"),
                    )
                })?;
            for (index, record) in parsed.iter().enumerate() {
                record.validate().map_err(|error| {
                    semantic_metadata_invalid(
                        &output,
                        &format!("records[{index}] violated the metadata contract: {error}"),
                    )
                })?;
            }
            records.append(&mut parsed);
        }
        Ok(records)
    }
}

impl DesktopKnowledgeWorkbench<'_> {
    fn validate_binding(
        &self,
        cleaned_copy_ref: &str,
        cleaned_text_sha256: &str,
    ) -> Result<(), Stage3KnowledgeWorkbenchError> {
        if cleaned_copy_ref != self.cleaned_copy_ref
            || cleaned_text_sha256 != self.cleaned_text_sha256
        {
            return Err(workbench_error(
                "resource.stage3.cleaned_copy_binding_changed",
                "Cleaned-copy binding changed before Workbench execution.",
                false,
            ));
        }
        Ok(())
    }

    fn run_single_response(
        &self,
        lane: &str,
        goal: String,
        context: Value,
        max_output_tokens: u64,
    ) -> Result<String, Stage3KnowledgeWorkbenchError> {
        if serde_json::to_vec(&context)
            .map_err(|_| {
                workbench_error(
                    "resource.stage3.workbench_context_invalid",
                    "Workbench context could not be encoded.",
                    false,
                )
            })?
            .len()
            > WORKBENCH_CONTEXT_BUDGET_BYTES
        {
            return Err(workbench_error(
                "resource.stage3.workbench_context_too_large",
                "Workbench context exceeds the fresh-run input budget.",
                false,
            ));
        }
        let run_seed = format!(
            "{}:{}:{}:{lane}",
            self.claim.task_id, self.claim.target.target_ordinal, self.claim.generation
        );
        let run_id = format!(
            "stage3-knowledge-{}",
            &sha256_hex(run_seed.as_bytes())[..32]
        );
        let request = LlmWorkbenchRunSubmitRequest {
            schema_version: LLM_WORKBENCH_RUN_SCHEMA_VERSION.to_owned(),
            run_id: run_id.clone(),
            goal,
            execution_profile: Some(LlmWorkbenchRunExecutionProfile::SingleResponse),
            context: Some(context),
            task_files: Vec::new(),
            asset_bindings: Vec::new(),
            channel_id: Some(self.claim.resolved_route.channel_id.clone()),
            model_id: Some(self.claim.resolved_route.model_id.clone()),
            definition_fingerprint: Some(self.claim.resolved_route.definition_fingerprint.clone()),
            required_capabilities: Vec::new(),
            parameters: json!({
                "max_output_tokens": max_output_tokens,
                "features": {"thinking": false},
            }),
            tool_packages: Vec::new(),
        };
        validate_stage3_knowledge_single_response_request(&request, &self.claim.resolved_route)?;
        let request_sha256 = sha256_hex(&serde_json::to_vec(&request).map_err(|_| {
            workbench_error(
                "resource.stage3.workbench_request_invalid",
                "Workbench request could not be encoded.",
                false,
            )
        })?);
        let now = ipc::unix_time_ms().unwrap_or(1).max(1);
        let mut binding = self
            .execution_store
            .ensure_stage3_knowledge_binding(
                &self.owner_id,
                &self.claim,
                lane,
                &run_id,
                &request_sha256,
                now,
            )
            .map_err(map_knowledge_execution_error)?;
        match self.control_gate()? {
            Stage3KnowledgeControlGate::Cancel => {
                return Err(knowledge_cancelled_workbench_error());
            }
            Stage3KnowledgeControlGate::AuthorityLost => {
                return Err(knowledge_authority_lost_workbench_error());
            }
            Stage3KnowledgeControlGate::Pause => {
                return Err(knowledge_paused_workbench_error());
            }
            Stage3KnowledgeControlGate::Continue => {}
        }
        if binding.state == Stage3KnowledgeBindingState::Succeeded {
            return binding.final_output.ok_or_else(|| {
                workbench_error(
                    "resource.stage3.workbench_output_missing",
                    "Durable Workbench binding has no final output.",
                    false,
                )
            });
        }
        if binding.state == Stage3KnowledgeBindingState::CancelRequested {
            return Err(knowledge_cancelled_workbench_error());
        }
        if matches!(
            binding.state,
            Stage3KnowledgeBindingState::Failed | Stage3KnowledgeBindingState::Cancelled
        ) {
            return Err(workbench_error(
                binding
                    .error_code
                    .as_deref()
                    .unwrap_or("resource.stage3.workbench_failed"),
                "Durable Workbench binding is terminal without a usable output.",
                false,
            ));
        }
        let trace = ipc::fresh_trace().map_err(|code| workbench_error(code, code, true))?;
        let mut snapshot = None;
        if binding.state == Stage3KnowledgeBindingState::Prepared {
            match self.control_gate()? {
                Stage3KnowledgeControlGate::Cancel => {
                    self.execution_store
                        .transition_stage3_knowledge_binding(
                            &self.owner_id,
                            &self.claim,
                            lane,
                            &[Stage3KnowledgeBindingState::Prepared],
                            Stage3KnowledgeBindingState::Cancelled,
                            None,
                            Some("resource.stage3.knowledge_cancelled"),
                            ipc::unix_time_ms().unwrap_or(1).max(1),
                        )
                        .map_err(map_knowledge_execution_error)?;
                    return Err(knowledge_cancelled_workbench_error());
                }
                Stage3KnowledgeControlGate::AuthorityLost => {
                    return Err(knowledge_authority_lost_workbench_error());
                }
                Stage3KnowledgeControlGate::Pause => {
                    return Err(knowledge_paused_workbench_error());
                }
                Stage3KnowledgeControlGate::Continue => {}
            }
            let submitted = match self.runtime.submit_run_for_actor_with_origin(
                &self.owner_id,
                &trace,
                &request,
                &stage3_knowledge_run_origin(),
            ) {
                Ok(submitted) => submitted,
                Err(error) => {
                    return match self.control_gate()? {
                        Stage3KnowledgeControlGate::Cancel => {
                            Err(knowledge_cancelled_workbench_error())
                        }
                        Stage3KnowledgeControlGate::AuthorityLost => {
                            Err(knowledge_authority_lost_workbench_error())
                        }
                        Stage3KnowledgeControlGate::Pause => {
                            Err(knowledge_paused_workbench_error())
                        }
                        Stage3KnowledgeControlGate::Continue => Err(map_workbench_envelope(error)),
                    };
                }
            };
            binding = self
                .execution_store
                .transition_stage3_knowledge_binding(
                    &self.owner_id,
                    &self.claim,
                    lane,
                    &[Stage3KnowledgeBindingState::Prepared],
                    Stage3KnowledgeBindingState::Submitted,
                    None,
                    None,
                    ipc::unix_time_ms().unwrap_or(1).max(1),
                )
                .map_err(map_knowledge_execution_error)?;
            if binding.state == Stage3KnowledgeBindingState::CancelRequested {
                return Err(knowledge_cancelled_workbench_error());
            }
            snapshot = Some(submitted);
        }
        let deadline = Instant::now() + WORKBENCH_DEADLINE;
        loop {
            match self.control_gate()? {
                Stage3KnowledgeControlGate::AuthorityLost => {
                    return Err(knowledge_authority_lost_workbench_error());
                }
                Stage3KnowledgeControlGate::Cancel => {
                    // The control transaction has already moved the durable
                    // binding to CancelRequested and enqueued exact-run
                    // cleanup. Never retain this worker behind provider I/O;
                    // the isolated cancel outbox owns remote convergence.
                    return Err(knowledge_cancelled_workbench_error());
                }
                Stage3KnowledgeControlGate::Continue | Stage3KnowledgeControlGate::Pause => {}
            }
            if snapshot.is_none() {
                let poll_deadline = (Instant::now() + WORKBENCH_CONTROL_POLL_TIMEOUT).min(deadline);
                match self.runtime.get_run_for_actor_until(
                    &self.owner_id,
                    &trace,
                    &LlmWorkbenchRunReference {
                        run_id: binding.public_run_id.clone(),
                    },
                    poll_deadline,
                ) {
                    Ok(run) => snapshot = Some(run),
                    Err(error)
                        if error.code == "llm.workbench.request_timed_out"
                            && Instant::now() < deadline =>
                    {
                        continue;
                    }
                    Err(error) => return Err(map_workbench_envelope(error)),
                }
            }
            let current = snapshot.take().ok_or_else(|| {
                workbench_error(
                    "resource.stage3.workbench_snapshot_missing",
                    "Workbench returned no run snapshot.",
                    true,
                )
            })?;
            match current.state {
                LlmWorkbenchRunState::Succeeded => {
                    let output = final_output_text(current.final_output.as_ref())?;
                    let transitioned = self
                        .execution_store
                        .transition_stage3_knowledge_binding(
                            &self.owner_id,
                            &self.claim,
                            lane,
                            &[
                                Stage3KnowledgeBindingState::Submitted,
                                Stage3KnowledgeBindingState::CancelRequested,
                            ],
                            Stage3KnowledgeBindingState::Succeeded,
                            Some(&output),
                            None,
                            ipc::unix_time_ms().unwrap_or(1).max(1),
                        )
                        .map_err(map_knowledge_execution_error)?;
                    if transitioned.state == Stage3KnowledgeBindingState::CancelRequested {
                        return Err(knowledge_cancelled_workbench_error());
                    }
                    match self.control_gate()? {
                        Stage3KnowledgeControlGate::Cancel => {
                            return Err(knowledge_cancelled_workbench_error());
                        }
                        Stage3KnowledgeControlGate::AuthorityLost => {
                            return Err(knowledge_authority_lost_workbench_error());
                        }
                        Stage3KnowledgeControlGate::Continue
                        | Stage3KnowledgeControlGate::Pause => {}
                    }
                    return Ok(output);
                }
                LlmWorkbenchRunState::Failed => {
                    let failure_code = first_database_workbench_error_code(&current)
                        .unwrap_or_else(|| "llm.workbench.run_failed".to_owned());
                    let transitioned = self
                        .execution_store
                        .transition_stage3_knowledge_binding(
                            &self.owner_id,
                            &self.claim,
                            lane,
                            &[
                                Stage3KnowledgeBindingState::Submitted,
                                Stage3KnowledgeBindingState::CancelRequested,
                            ],
                            Stage3KnowledgeBindingState::Failed,
                            None,
                            Some(&failure_code),
                            ipc::unix_time_ms().unwrap_or(1).max(1),
                        )
                        .map_err(map_knowledge_execution_error)?;
                    if transitioned.state == Stage3KnowledgeBindingState::CancelRequested {
                        return Err(knowledge_cancelled_workbench_error());
                    }
                    match self.control_gate()? {
                        Stage3KnowledgeControlGate::Cancel => {
                            return Err(knowledge_cancelled_workbench_error());
                        }
                        Stage3KnowledgeControlGate::AuthorityLost => {
                            return Err(knowledge_authority_lost_workbench_error());
                        }
                        Stage3KnowledgeControlGate::Continue
                        | Stage3KnowledgeControlGate::Pause => {}
                    }
                    return Err(workbench_error(
                        &failure_code,
                        "Workbench run did not succeed.",
                        false,
                    ));
                }
                LlmWorkbenchRunState::Cancelled => {
                    self.execution_store
                        .transition_stage3_knowledge_binding(
                            &self.owner_id,
                            &self.claim,
                            lane,
                            &[
                                Stage3KnowledgeBindingState::Submitted,
                                Stage3KnowledgeBindingState::CancelRequested,
                            ],
                            Stage3KnowledgeBindingState::Cancelled,
                            None,
                            Some("resource.stage3.knowledge_cancelled"),
                            ipc::unix_time_ms().unwrap_or(1).max(1),
                        )
                        .map_err(map_knowledge_execution_error)?;
                    return Err(knowledge_cancelled_workbench_error());
                }
                LlmWorkbenchRunState::Planning
                | LlmWorkbenchRunState::Running
                | LlmWorkbenchRunState::Reviewing
                | LlmWorkbenchRunState::Cancelling => {}
            }
            if Instant::now() >= deadline {
                return Err(workbench_error(
                    "resource.stage3.workbench_timeout",
                    "Workbench run exceeded its deadline.",
                    true,
                ));
            }
            thread::sleep(WORKBENCH_POLL_INTERVAL);
        }
    }

    fn control_gate(&self) -> Result<Stage3KnowledgeControlGate, Stage3KnowledgeWorkbenchError> {
        self.execution_store
            .stage3_knowledge_control_gate(
                &self.owner_id,
                &self.claim,
                ipc::unix_time_ms().unwrap_or(1).max(1),
            )
            .map_err(map_knowledge_execution_error)
    }
}

fn first_database_workbench_error_code(
    snapshot: &yichen_contracts::LlmWorkbenchRunSnapshot,
) -> Option<String> {
    let mut candidates = Vec::<(u64, String)>::new();
    let mut collect = |attempts: &[yichen_contracts::LlmWorkbenchRunAttempt]| {
        for attempt in attempts {
            if let Some(code) = stable_database_workbench_error_code(attempt.error.as_ref()) {
                candidates.push((attempt.updated_at_unix_ms, code.to_owned()));
            }
        }
    };
    collect(&snapshot.planner_attempts);
    for task in &snapshot.tasks {
        collect(&task.attempts);
    }
    collect(&snapshot.reviewer_attempts);
    candidates.sort_by_key(|(updated_at_unix_ms, _)| *updated_at_unix_ms);
    candidates
        .into_iter()
        .next()
        .map(|(_, code)| code)
        .or_else(|| {
            stable_database_workbench_error_code(snapshot.error.as_ref()).map(str::to_owned)
        })
}

fn stable_database_workbench_error_code(error: Option<&Value>) -> Option<&str> {
    error
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .filter(|code| {
            code.len() <= 128
                && code.contains('.')
                && code.split('.').all(|component| {
                    !component.is_empty()
                        && component.bytes().all(|byte| {
                            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                        })
                })
        })
}

struct DesktopKnowledgeOcr {
    owner_id: String,
    runtime: DesktopLlmWorkbenchRuntimeBridge,
    allowed_input_root: PathBuf,
    execution_store: Arc<PostgresResourceIdentityStore>,
    claim: Stage3KnowledgeTaskClaim,
}

struct DesktopKnowledgeOcrPageResult {
    text: String,
    execution: OcrPageExecutionTrace,
}

struct DesktopKnowledgeOcrControlProbe {
    owner_id: String,
    execution_store: Arc<PostgresResourceIdentityStore>,
    claim: Stage3KnowledgeTaskClaim,
}

impl Stage3OcrCancellationProbe for DesktopKnowledgeOcrControlProbe {
    fn cancellation_state(&self) -> Stage3OcrCancellationState {
        match self.execution_store.stage3_knowledge_control_gate(
            &self.owner_id,
            &self.claim,
            ipc::unix_time_ms().unwrap_or(1).max(1),
        ) {
            Ok(gate) => desktop_ocr_cancellation_state(gate),
            Err(_) => Stage3OcrCancellationState::AuthorityLost,
        }
    }
}

fn desktop_ocr_cancellation_state(gate: Stage3KnowledgeControlGate) -> Stage3OcrCancellationState {
    match gate {
        Stage3KnowledgeControlGate::Continue => Stage3OcrCancellationState::Continue,
        Stage3KnowledgeControlGate::Cancel => Stage3OcrCancellationState::Cancel,
        Stage3KnowledgeControlGate::Pause => Stage3OcrCancellationState::Pause,
        Stage3KnowledgeControlGate::AuthorityLost => Stage3OcrCancellationState::AuthorityLost,
    }
}

fn desktop_ocr_control_error(gate: Stage3KnowledgeControlGate) -> Option<Stage3KnowledgeOcrError> {
    let (code, message, retryable) = match gate {
        Stage3KnowledgeControlGate::Continue => return None,
        Stage3KnowledgeControlGate::Cancel => (
            "resource.stage3.knowledge_cancelled",
            "Database indexing was cancelled during OCR.",
            false,
        ),
        Stage3KnowledgeControlGate::Pause => (
            "resource.stage3.knowledge_paused",
            "Database indexing was paused during OCR.",
            true,
        ),
        Stage3KnowledgeControlGate::AuthorityLost => (
            "resource.stage3.knowledge_authority_lost",
            "Database indexing lost its durable claim during OCR.",
            true,
        ),
    };
    Some(Stage3KnowledgeOcrError {
        code: code.to_owned(),
        message: message.to_owned(),
        retryable,
    })
}

impl Stage3KnowledgeOcrTextPort for DesktopKnowledgeOcr {
    fn extract_text(
        &mut self,
        file_name: &str,
        bytes: &[u8],
    ) -> Result<String, Stage3KnowledgeOcrError> {
        self.extract_page_with_hint(file_name, bytes, None)
            .map(|result| result.text)
    }
}

impl DesktopKnowledgeOcr {
    fn ensure_control(&self) -> Result<(), Stage3KnowledgeOcrError> {
        let gate = self
            .execution_store
            .stage3_knowledge_control_gate(
                &self.owner_id,
                &self.claim,
                ipc::unix_time_ms().unwrap_or(1).max(1),
            )
            .unwrap_or(Stage3KnowledgeControlGate::AuthorityLost);
        desktop_ocr_control_error(gate).map_or(Ok(()), Err)
    }

    fn extract_page_with_hint(
        &mut self,
        file_name: &str,
        bytes: &[u8],
        continuation_hint: Option<&str>,
    ) -> Result<DesktopKnowledgeOcrPageResult, Stage3KnowledgeOcrError> {
        self.ensure_control()?;
        fs::create_dir_all(&self.allowed_input_root).map_err(|_| ocr_unavailable())?;
        let extension = Path::new(file_name)
            .extension()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty() && value.len() <= 8)
            .unwrap_or("png")
            .to_ascii_lowercase();
        let experiment_id = format!(
            "knowledge-ocr-{}",
            ipc::random_hex(10).map_err(|_| ocr_unavailable())?
        );
        let input_path = self
            .allowed_input_root
            .join(format!("{experiment_id}.{extension}"));
        write_new_file(&input_path, bytes).map_err(|_| ocr_unavailable())?;
        let _cleanup = TemporaryFile::new(input_path.clone());
        let trace = ipc::fresh_trace().map_err(|_| ocr_unavailable())?;
        let host = WorkbenchStage3OcrHost::new(
            self.runtime.ocr_port_for_actor(self.owner_id.clone()),
            trace,
        )
        .with_cancellation_probe(Arc::new(DesktopKnowledgeOcrControlProbe {
            owner_id: self.owner_id.clone(),
            execution_store: Arc::clone(&self.execution_store),
            claim: self.claim.clone(),
        }));
        let service = Stage3OcrExperimentService::new(host, self.allowed_input_root.clone());
        let result = service
            .execute(
                &Stage3OcrExperimentRequest {
                    experiment_id,
                    engine: None,
                    input_path,
                    continuation_hint: continuation_hint.map(str::to_owned),
                    limits: Stage3OcrExperimentLimits::default(),
                },
                ipc::unix_time_ms().unwrap_or(1).max(1),
            )
            .map_err(|error| Stage3KnowledgeOcrError {
                code: error.code().to_owned(),
                message: error.detail().to_owned(),
                retryable: error.code() != "resource.stage3.knowledge_cancelled"
                    && (matches!(
                        error.kind(),
                        yichen_resource::stage3::Stage3OcrExperimentErrorKind::Unavailable
                            | yichen_resource::stage3::Stage3OcrExperimentErrorKind::TimedOut
                    ) || matches!(
                        error.code(),
                        "resource.stage3.knowledge_paused"
                            | "resource.stage3.knowledge_authority_lost"
                    )),
            })?;
        self.ensure_control()?;
        let execution = OcrPageExecutionTrace {
            engine_id: result.engine_id,
            engine_version: result.engine_version,
            model_revision: result.model_revision,
            model_digest_sha256: result.model_digest_sha256,
            config_sha256: Some(result.config_sha256),
        };
        let text = result
            .pages
            .into_iter()
            .map(|page| page.text)
            .collect::<Vec<_>>()
            .join("\n\n");
        Ok(DesktopKnowledgeOcrPageResult { text, execution })
    }
}

struct SourceCurrentness<'a> {
    owner_id: String,
    execution_store: Arc<PostgresResourceIdentityStore>,
    claim: Stage3KnowledgeTaskClaim,
    source: DeferredKnowledgeSource,
    local_store: &'a PostgresResourceIdentityStore,
    expected_source_sha256: String,
}

impl SourceCurrentness<'_> {
    fn control_gate(&self) -> Stage3KnowledgeControlGate {
        self.execution_store
            .stage3_knowledge_control_gate(
                &self.owner_id,
                &self.claim,
                ipc::unix_time_ms().unwrap_or(1).max(1),
            )
            .unwrap_or(Stage3KnowledgeControlGate::AuthorityLost)
    }

    fn ensure_active(&self) -> Result<(), Stage3KnowledgeIngestError> {
        match self.control_gate() {
            Stage3KnowledgeControlGate::Continue => Ok(()),
            Stage3KnowledgeControlGate::Pause => Err(Stage3KnowledgeIngestError {
                code: "resource.stage3.knowledge_paused".to_owned(),
                message: "Knowledge indexing was paused before commit.".to_owned(),
                retryable: true,
            }),
            Stage3KnowledgeControlGate::Cancel => Err(Stage3KnowledgeIngestError {
                code: "resource.stage3.knowledge_cancelled".to_owned(),
                message: "Knowledge indexing was cancelled before commit.".to_owned(),
                retryable: false,
            }),
            Stage3KnowledgeControlGate::AuthorityLost => Err(Stage3KnowledgeIngestError {
                code: "resource.stage3.knowledge_authority_lost".to_owned(),
                message: "Knowledge worker lost its durable claim before commit.".to_owned(),
                retryable: true,
            }),
        }
    }

    fn verify(&self) -> Result<(), Stage3KnowledgeIngestError> {
        self.ensure_active()?;
        resolve_claim_execution_target(&self.owner_id, &self.claim, &self.execution_store)
            .map_err(|error| Stage3KnowledgeIngestError {
                code: error.code().to_owned(),
                message: "The formal package roster changed before knowledge commit.".to_owned(),
                retryable: error.retryable(),
            })?;
        let bytes = read_current_source(self.local_store, &self.owner_id, &self.source).map_err(
            |code| Stage3KnowledgeIngestError {
                code: code.to_owned(),
                message: "The formal source changed before knowledge commit.".to_owned(),
                retryable: true,
            },
        )?;
        if sha256_hex(&bytes) != self.expected_source_sha256 {
            return Err(Stage3KnowledgeIngestError {
                code: "resource.stage3.source_changed".to_owned(),
                message: "The formal source changed before knowledge commit.".to_owned(),
                retryable: true,
            });
        }
        Ok(())
    }

    fn acquire_boundary<'a>(
        &self,
        lock: &'a Mutex<()>,
    ) -> Result<MutexGuard<'a, ()>, Stage3KnowledgeIngestError> {
        acquire_commit_boundary_with_control(
            lock,
            Instant::now() + DATABASE_COMMIT_BOUNDARY_WAIT,
            DATABASE_COMMIT_BOUNDARY_POLL,
            || self.control_gate(),
        )
        .map_err(|error| {
            let (code, message, retryable) = match error {
                CommitBoundaryWaitError::Interrupted(Stage3KnowledgeControlGate::Pause) => (
                    "resource.stage3.knowledge_paused",
                    "Knowledge indexing was paused while waiting for the commit boundary.",
                    true,
                ),
                CommitBoundaryWaitError::Interrupted(Stage3KnowledgeControlGate::Cancel) => (
                    "resource.stage3.knowledge_cancelled",
                    "Knowledge indexing was cancelled while waiting for the commit boundary.",
                    false,
                ),
                CommitBoundaryWaitError::Interrupted(Stage3KnowledgeControlGate::AuthorityLost) => {
                    (
                        "resource.stage3.knowledge_authority_lost",
                        "Knowledge worker lost its durable claim while waiting for commit.",
                        true,
                    )
                }
                CommitBoundaryWaitError::Interrupted(Stage3KnowledgeControlGate::Continue) => (
                    "resource.stage3.source_commit_unavailable",
                    "The commit boundary returned an invalid control state.",
                    true,
                ),
                CommitBoundaryWaitError::TimedOut => (
                    "resource.stage3.source_commit_unavailable",
                    "Timed out waiting for the bounded database commit boundary.",
                    true,
                ),
                CommitBoundaryWaitError::Poisoned => (
                    "resource.stage3.source_commit_unavailable",
                    "The database commit boundary is unavailable.",
                    true,
                ),
            };
            Stage3KnowledgeIngestError {
                code: code.to_owned(),
                message: message.to_owned(),
                retryable,
            }
        })
    }
}

struct DatabaseCredentialIngest<'a> {
    cache: Option<Arc<PostgresXingshiKnowledgeStore>>,
    publication: DatabasePublicationBinding,
    resource_copy: &'a [u8],
    currentness: SourceCurrentness<'a>,
}

impl Stage3KnowledgeIngestPort for DatabaseCredentialIngest<'_> {
    fn ingest_knowledge_material(
        &mut self,
        request: &XingshiKnowledgeMaterialIngestRequest,
    ) -> Result<XingshiKnowledgeMaterialIngestResult, Stage3KnowledgeIngestError> {
        if request.resource_id != Some(self.publication.resource_id)
            || request.item_id.as_deref() != Some(self.publication.source.item_id.as_str())
            || request.source_sha256 != self.publication.source.source_sha256
        {
            return Err(Stage3KnowledgeIngestError {
                code: "resource.database_index.publication_binding_changed".to_owned(),
                message: "Database publication no longer matches the formal resource item."
                    .to_owned(),
                retryable: false,
            });
        }
        // Fixed lock order: owner/workspace cache boundary, then the narrower
        // source commit boundary. Query refresh takes only the first lock, so
        // neither path can invert or recursively reacquire the order.
        let workspace_lock = crate::resource_database_query_runtime::database_cache_workspace_lock(
            &self.currentness.owner_id,
            &request.workspace_id,
        );
        let _workspace_guard = self.currentness.acquire_boundary(&workspace_lock)?;
        let source_lock = source_commit_lock(&request.source_key);
        let _source_guard = self.currentness.acquire_boundary(&source_lock)?;
        self.currentness.verify()?;
        let committed = commit_resource_database_index(ResourceDatabaseCommitRequest {
            credential_path: &self.publication.credential_path,
            resource_id: self.publication.resource_id,
            expected_source: &self.publication.source,
            classification_id: &request.category,
            ingest_id: &request.ingest_id,
            resource_copy_bytes: self.resource_copy,
            entries: &request.entries,
            indexed_at_unix_ms: request.indexed_at_unix_ms,
            expected_previous_section_sha256: self
                .publication
                .expected_previous_section_sha256
                .as_deref(),
        })
        .map_err(|error| Stage3KnowledgeIngestError {
            code: error.code().to_owned(),
            message: error.to_string(),
            retryable: matches!(
                error.kind(),
                yichen_resource::ResourceDatabaseAuthorityErrorKind::CredentialUnavailable
                    | yichen_resource::ResourceDatabaseAuthorityErrorKind::ArtifactUnavailable
                    | yichen_resource::ResourceDatabaseAuthorityErrorKind::WriteFailed
            ),
        })?;

        // This heartbeat is intentionally advisory after the YCR CAS. Losing
        // authority here cannot turn the already-published formal fact into a
        // business failure; completion either succeeds below or a later claim
        // recognizes the deterministic publication and converges it.
        let _post_commit_gate = self.currentness.control_gate();

        // PostgreSQL/Xingshi is a disposable query accelerator. A cache write
        // may fail without invalidating the package-local database publication.
        if let Some(cache) = &self.cache {
            let cache_request = XingshiKnowledgeMaterialIngestRequest {
                credential_revision: Some(committed.credential_revision),
                cleaned_copy_ref: committed.section.resource_copy.relative_ref.clone(),
                category: committed.section.classification_id.clone(),
                indexed_at_unix_ms: committed.section.indexed_at_unix_ms,
                ..request.clone()
            };
            if let Err(error) = cache.upsert_resource_database_cache(&cache_request) {
                eprintln!("YICHEN-DATABASE-QUERY-CACHE-REBUILD-DEFERRED:{}", error);
            }
        }
        Ok(XingshiKnowledgeMaterialIngestResult {
            workspace_id: request.workspace_id.clone(),
            source_kind: request.source_kind,
            source_key: request.source_key.clone(),
            source_revision: request.source_revision.clone(),
            resource_id: request.resource_id,
            item_id: request.item_id.clone(),
            credential_revision: Some(committed.credential_revision),
            knowledge_version: committed.section.publication_revision,
            entry_count: committed.section.entry_count,
            source_sha256: committed.section.source.source_sha256,
            cleaned_copy_ref: committed.section.resource_copy.relative_ref,
            category: committed.section.classification_id,
            ingest_id: request.ingest_id.clone(),
            indexed_at_unix_ms: committed.section.indexed_at_unix_ms,
        })
    }
}

struct TemporaryFile {
    path: PathBuf,
}

impl TemporaryFile {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn freeze_stage3_knowledge_slice_bindings(
    store: &PostgresResourceIdentityStore,
    classifications: &DesktopResourceStage3ClassificationState,
    owner_id: &str,
    result: &ResourceStage3KnowledgeBatchStartResult,
) -> Result<BTreeMap<(String, String), String>, &'static str> {
    let bindings = store
        .list_stage3_slice_classification_bindings_for_admission(owner_id)
        .map_err(|error| error.code())?;
    let mut bound = BTreeMap::new();
    for binding in bindings {
        bound.insert(
            (binding.entry_id, binding.item_id),
            binding.classification_id,
        );
    }
    let active = classifications.active_slice_classification_ids_for_admission(owner_id)?;
    freeze_stage3_knowledge_slice_bindings_from_map(&bound, &active, result)
}

fn freeze_stage3_knowledge_slice_bindings_from_map(
    bound: &BTreeMap<(String, String), String>,
    active: &BTreeSet<String>,
    result: &ResourceStage3KnowledgeBatchStartResult,
) -> Result<BTreeMap<(String, String), String>, &'static str> {
    let mut frozen = BTreeMap::new();
    for package in &result.packages {
        let ResourceStage3KnowledgeBatchSelection::Local { entry_id, .. } = &package.selection
        else {
            continue;
        };
        for target in &package.targets {
            if target.disposition
                != yichen_contracts::ResourceStage3KnowledgeTargetDisposition::Queued
            {
                continue;
            }
            let ResourceStage3KnowledgeBatchTargetIdentity::Local {
                item_id: Some(item_id),
            } = &target.identity
            else {
                return Err("resource.database_index.items_missing");
            };
            let key = (entry_id.clone(), item_id.clone());
            let classification_id = bound
                .get(&key)
                .filter(|classification_id| active.contains(*classification_id))
                .cloned()
                .ok_or("resource.database_index.slice_classification_missing")?;
            frozen.insert(key, classification_id);
        }
    }
    Ok(frozen)
}

#[tauri::command]
pub async fn resource_manager_stage3_knowledge_batch_start(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    manager: State<'_, DesktopResourceManagerState>,
    llm: State<'_, DesktopLlmWorkbenchState>,
    classifications: State<'_, DesktopResourceStage3ClassificationState>,
    request: CommandEnvelope<ResourceStage3KnowledgeBatchStartRequest>,
) -> Result<CommandResponseEnvelope<ResourceStage3KnowledgeBatchStartResult>, &'static str> {
    let trace = validate_request(&request, RESOURCE_STAGE3_KNOWLEDGE_BATCH_START_OPERATION)?;
    let owner_id = match identity.authenticated_person_id() {
        Ok(Some(owner_id)) => owner_id,
        Ok(None) => return authentication_required(trace, request.command_id),
        Err(_) => return identity_unavailable(trace, request.command_id),
    };
    if !LOCAL_INDEX_LATER_STAGES_ENABLED {
        return resource_index_execution_disabled(trace, request.command_id, STAGE3_EXECUTION_DISABLED);
    }
    let workspace_id = match identity.authenticated_workspace_id() {
        Ok(Some(workspace_id)) => workspace_id,
        Ok(None) => return authentication_required(trace, request.command_id),
        Err(_) => return identity_unavailable(trace, request.command_id),
    };
    // 材料提取 worker 复用工作台侧车程序与 OCR 运行时（pypdfium2/lxml/PIL）。
    let sidecar_runtime_root = llm.runtime_root();
    let material_worker_exe = sidecar_runtime_root.join("llm-workbench-sidecar.exe");
    let material_ocr_runtime_root = sidecar_runtime_root
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| sidecar_runtime_root.clone())
        .join("ocr-runtime");
    let material_input_root = manager.stage3_material_input_root();
    let local_store = match authenticated_resource_store_if_ready(&app, &owner_id) {
        Ok(store) => store,
        Err(code) if code == RESOURCE_DATABASE_INDEX_ADMISSION_BUSY_CODE => {
            return failed(
                trace,
                request.command_id.clone(),
                code,
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
            );
        }
        Err(code) => {
            return failed(
                trace,
                request.command_id.clone(),
                code,
                ErrorCategory::DependencyUnavailable,
                Retryability::AfterCondition,
            );
        }
    };
    let command_id = request.command_id;
    let payload = request.payload;
    let request_sha256 = sha256_hex(
        &serde_json::to_vec(&json!({
            "workspace_id": workspace_id,
            "payload": payload,
        }))
        .map_err(|_| "resource.stage3.knowledge_request_invalid")?,
    );
    let replay_store = Arc::clone(&local_store);
    let replay_owner = owner_id.clone();
    let replay_command = command_id.clone();
    let replay_digest = request_sha256.clone();
    let replay = tokio::time::timeout(
        DATABASE_INDEX_GATE_DEADLINE,
        tauri::async_runtime::spawn_blocking(move || {
            replay_store.load_stage3_knowledge_admission(
                &replay_owner,
                &replay_command,
                &replay_digest,
            )
        }),
    )
    .await;
    match replay {
        Ok(Ok(Ok(Some(admission)))) => {
            dispatch_stage3_knowledge_resumable_pump(
                app.clone(),
                manager.inner().clone(),
                Arc::clone(&local_store),
                llm.runtime_bridge(),
                owner_id,
                workspace_id,
                material_worker_exe,
                material_ocr_runtime_root,
                material_input_root,
            );
            return CommandResponseEnvelope::succeeded(trace, command_id, admission.result)
                .map_err(|_| "desktop.response_envelope_unavailable");
        }
        Ok(Ok(Ok(None))) => {}
        Ok(Ok(Err(error))) => {
            return knowledge_execution_start_failure(trace, command_id, error);
        }
        Ok(Err(_)) => return runtime_unavailable(trace, command_id),
        Err(_) => {
            return failed(
                trace,
                command_id,
                RESOURCE_DATABASE_INDEX_ADMISSION_BUSY_CODE,
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
            );
        }
    }

    // ---- 门禁：在进入任何重流程之前，先完成格式与完成度两项秒级检查。----
    let now_unix_ms = match ipc::unix_time_ms() {
        Ok(value) => value.max(1),
        Err(_) => return runtime_unavailable(trace, command_id.clone()),
    };
    let targets = Arc::new(Mutex::new(BTreeMap::new()));
    let source = DesktopKnowledgeBatchSource {
        owner_id: owner_id.clone(),
        local_store: Arc::clone(&local_store),
        targets: Arc::clone(&targets),
    };
    let completion = DesktopKnowledgeCompletion {
        targets: Arc::clone(&targets),
    };
    let planning = tokio::time::timeout(
        DATABASE_INDEX_GATE_DEADLINE,
        tauri::async_runtime::spawn_blocking(move || {
            Stage3KnowledgeBatchPlanner::new(source, completion).start(payload, now_unix_ms)
        }),
    )
    .await;
    let result = match planning {
        Ok(Ok(Ok(result))) => result,
        Ok(Ok(Err(error))) => return knowledge_start_failure(trace, command_id, error),
        Ok(Err(_)) => return runtime_unavailable(trace, command_id),
        Err(_) => {
            return failed(
                trace,
                command_id,
                RESOURCE_DATABASE_INDEX_ADMISSION_BUSY_CODE,
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
            );
        }
    };

    // Product gate: every selected local resource item must already be bound
    // to a knowledge slice classification, otherwise the slicing step has no
    // classification to apply and the batch cannot be admitted.
    let binding_store = Arc::clone(&local_store);
    let binding_owner = owner_id.clone();
    let binding_classifications = classifications.inner().clone();
    let binding_result = result.clone();
    let frozen_classifications = match tokio::time::timeout(
        DATABASE_INDEX_GATE_DEADLINE,
        tauri::async_runtime::spawn_blocking(move || {
            freeze_stage3_knowledge_slice_bindings(
                &binding_store,
                &binding_classifications,
                &binding_owner,
                &binding_result,
            )
        }),
    )
    .await
    {
        Ok(Ok(Ok(value))) => value,
        Ok(Ok(Err(code))) => {
            let (category, retryability) = match code {
                RESOURCE_DATABASE_INDEX_ADMISSION_BUSY_CODE => {
                    (ErrorCategory::Conflict, Retryability::AfterCondition)
                }
                "resource.database_index.slice_classification_missing"
                | "resource.database_index.items_missing" => {
                    // Validation errors cannot carry `AfterCondition` under
                    // the shared ErrorEnvelope contract.
                    (ErrorCategory::Validation, Retryability::Manual)
                }
                _ => (
                    ErrorCategory::DependencyUnavailable,
                    Retryability::AfterCondition,
                ),
            };
            return failed(trace, command_id, code, category, retryability);
        }
        Ok(Err(_)) => return runtime_unavailable(trace, command_id),
        Err(_) => {
            return failed(
                trace,
                command_id,
                RESOURCE_DATABASE_INDEX_ADMISSION_BUSY_CODE,
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
            );
        }
    };

    let admission_store = Arc::clone(&local_store);
    let admission_owner = owner_id.clone();
    let admission_workspace = workspace_id.clone();
    let admission_command = command_id.clone();
    let admission_digest = request_sha256;
    let admission_result = result.clone();
    let admission_classifications = frozen_classifications;
    let admitted = tauri::async_runtime::spawn_blocking(move || {
        admission_store.admit_stage3_knowledge_batch(
            &admission_owner,
            &admission_workspace,
            &admission_command,
            &admission_digest,
            &admission_result,
            &admission_classifications,
            now_unix_ms,
        )
    })
    .await;
    let admission = match admitted {
        Ok(Ok(admission)) => admission,
        Ok(Err(error)) => return knowledge_execution_start_failure(trace, command_id, error),
        Err(_) => return runtime_unavailable(trace, command_id),
    };
    // The durable batch is the acceptance boundary. Scheduling is best-effort
    // recovery work and must not keep the start response open after commit.
    dispatch_stage3_knowledge_resumable_pump(
        app,
        manager.inner().clone(),
        local_store,
        llm.runtime_bridge(),
        owner_id,
        workspace_id,
        material_worker_exe,
        material_ocr_runtime_root,
        material_input_root,
    );
    CommandResponseEnvelope::succeeded(trace, command_id, admission.result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[allow(clippy::too_many_arguments)]
fn dispatch_stage3_knowledge_resumable_pump(
    app: AppHandle,
    manager: DesktopResourceManagerState,
    execution_store: Arc<PostgresResourceIdentityStore>,
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    owner_id: String,
    workspace_id: String,
    material_worker_exe: PathBuf,
    material_ocr_runtime_root: PathBuf,
    material_input_root: PathBuf,
) {
    let execution_store = Arc::new(execution_store.worker_lane());
    std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
        if let Err(code) = schedule_stage3_knowledge_resumable_pump(
            app,
            manager,
            execution_store,
            workbench,
            owner_id,
            workspace_id,
            material_worker_exe,
            material_ocr_runtime_root,
            material_input_root,
        ) {
            eprintln!("YICHEN-DATABASE-INDEX-PUMP-SCHEDULE-FAILED:{code}");
        }
    }));
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn schedule_stage3_knowledge_resumable_pump(
    app: AppHandle,
    manager: DesktopResourceManagerState,
    execution_store: Arc<PostgresResourceIdentityStore>,
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    owner_id: String,
    workspace_id: String,
    material_worker_exe: PathBuf,
    material_ocr_runtime_root: PathBuf,
    material_input_root: PathBuf,
) -> Result<(), &'static str> {
    if !LOCAL_INDEX_LATER_STAGES_ENABLED {
        return Err(STAGE3_EXECUTION_DISABLED);
    }
    let runtime_session_id = manager.runtime_session_id();
    let key = (
        owner_id.clone(),
        workspace_id.clone(),
        runtime_session_id.clone(),
    );
    if !register_or_wake_knowledge_owner_pump(&key)? {
        return Ok(());
    }
    let postgres = app.state::<DesktopPostgresState>();
    let knowledge_store = postgres.xingshi_knowledge().ok();
    let classifications = app
        .state::<DesktopResourceStage3ClassificationState>()
        .registry(&owner_id);
    let ocr_root = manager.stage3_ocr_allowed_input_root();
    // A second scheduler may have recorded a wake while the first thread was
    // being created.  If creation fails, consume that observation by making a
    // bounded replacement attempt instead of leaving a registry entry with no
    // worker behind.
    for spawn_attempt in 0..=1 {
        let material_worker = DocumentMaterialWorker::new(
            material_worker_exe.clone(),
            material_ocr_runtime_root.clone(),
        );
        let manager_for_worker = manager.clone();
        let execution_store_for_worker = Arc::clone(&execution_store);
        let knowledge_store_for_worker = knowledge_store.clone();
        let classifications_for_worker = classifications.clone();
        let workbench_for_worker = workbench.clone();
        let owner_id_for_worker = owner_id.clone();
        let workspace_id_for_worker = workspace_id.clone();
        let runtime_session_id_for_worker = runtime_session_id.clone();
        let pump_key = key.clone();
        let ocr_root_for_worker = ocr_root.clone();
        let material_input_root_for_worker = material_input_root.clone();
        let spawn = thread::Builder::new()
            .name("yichen-stage3-knowledge-pump".to_owned())
            .spawn(move || {
                run_stage3_knowledge_owner_pump(
                    &manager_for_worker,
                    &execution_store_for_worker,
                    knowledge_store_for_worker.clone(),
                    classifications_for_worker.clone(),
                    workbench_for_worker.clone(),
                    &owner_id_for_worker,
                    &workspace_id_for_worker,
                    &runtime_session_id_for_worker,
                    &pump_key,
                    &ocr_root_for_worker,
                    &material_worker,
                    &material_input_root_for_worker,
                );
                while consume_or_remove_knowledge_owner_pump(&pump_key) {
                    run_stage3_knowledge_owner_pump(
                        &manager_for_worker,
                        &execution_store_for_worker,
                        knowledge_store_for_worker.clone(),
                        classifications_for_worker.clone(),
                        workbench_for_worker.clone(),
                        &owner_id_for_worker,
                        &workspace_id_for_worker,
                        &runtime_session_id_for_worker,
                        &pump_key,
                        &ocr_root_for_worker,
                        &material_worker,
                        &material_input_root_for_worker,
                    );
                }
            });
        if spawn.is_ok() {
            return Ok(());
        }
        let had_pending_wake = retire_failed_knowledge_owner_pump(&key);
        if !had_pending_wake || spawn_attempt == 1 {
            return Err("resource.stage3.knowledge_runtime_unavailable");
        }
        // Re-register the replacement owner.  A concurrent scheduler may have
        // won the race after retirement; in that case it owns the worker now.
        if !register_or_wake_knowledge_owner_pump(&key)? {
            return Ok(());
        }
    }
    Err("resource.stage3.knowledge_runtime_unavailable")
}

pub(crate) fn consume_stage3_knowledge_cancellation_once(
    manager: &DesktopResourceManagerState,
    store: &Arc<PostgresResourceIdentityStore>,
    owner_id: &str,
    workspace_id: &str,
    worker_id: &str,
) -> Result<bool, &'static str> {
    let fence = manager.capture_epoch_fence(owner_id.to_owned())
        .map_err(|_| "resource.index_session_interrupted")?;
    let runtime_session_id = manager.runtime_session_id();
    let lease_token = format!("stage3-knowledge-lease-{}", ipc::random_hex(16)?);
    let now = ipc::unix_time_ms()?.max(1);
    manager.ensure_epoch_fence(&fence).map_err(|_| "resource.index_session_interrupted")?;
    let claim = store.claim_cancelling_stage3_knowledge_task(
        owner_id, workspace_id, worker_id, &runtime_session_id, &lease_token, now,
    ).map_err(|error| error.code())?;
    manager.ensure_epoch_fence(&fence).map_err(|_| "resource.index_session_interrupted")?;
    let Some(claim) = claim else {
        return store.reconcile_terminal_stage3_knowledge_cancellations(owner_id, workspace_id, now)
            .map(|reconciled| reconciled > 0)
            .map_err(|error| error.code());
    };
    if store.stage3_knowledge_control_gate(owner_id, &claim, now).map_err(|error| error.code())?
        != Stage3KnowledgeControlGate::Cancel
    {
        return Err("resource.stage3.knowledge_authority_lost");
    }
    reconcile_and_cancel_stage3_knowledge_claim(owner_id, &claim, store, now)
        .map_err(|error| error.code())?;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn run_stage3_knowledge_owner_pump(
    manager: &DesktopResourceManagerState,
    execution_store: &Arc<PostgresResourceIdentityStore>,
    knowledge_store: Option<Arc<PostgresXingshiKnowledgeStore>>,
    classifications: Stage3ClassificationRegistry,
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    owner_id: &str,
    workspace_id: &str,
    runtime_session_id: &str,
    pump_key: &KnowledgeOwnerPumpKey,
    ocr_root: &Path,
    material_worker: &DocumentMaterialWorker,
    material_input_root: &Path,
) {
    let worker_id = format!("{runtime_session_id}:stage3-knowledge");
    if manager.runtime_session_id() != runtime_session_id
        || !resolve_and_bind_pending_database_routes(
            execution_store,
            &workbench,
            owner_id,
            workspace_id,
        )
    {
        return;
    }
    while manager.runtime_session_id() == runtime_session_id {
        let lease_token = match ipc::random_hex(16) {
            Ok(value) => format!("stage3-knowledge-lease-{value}"),
            Err(_) => break,
        };
        let now = ipc::unix_time_ms().unwrap_or(1).max(1);
        let claim = match execution_store.claim_stage3_knowledge_task(
            owner_id,
            workspace_id,
            &worker_id,
            runtime_session_id,
            &lease_token,
            now,
        ) {
            Ok(Some(claim)) => claim,
            Ok(None) => {
                let retry_now = ipc::unix_time_ms().unwrap_or(1).max(1);
                if execution_store
                    .reconcile_terminal_stage3_knowledge_batches(owner_id, workspace_id, retry_now)
                    .is_err()
                {
                    break;
                }
                if let Ok(Some(next_retry_at_unix_ms)) = execution_store
                    .next_stage3_knowledge_retry_at_unix_ms(owner_id, workspace_id, retry_now)
                {
                    let wait_ms = next_retry_at_unix_ms
                        .saturating_sub(retry_now)
                        .clamp(1, 1_000);
                    thread::sleep(Duration::from_millis(wait_ms));
                    continue;
                }
                if consume_or_remove_knowledge_owner_pump(pump_key) {
                    continue;
                }
                break;
            }
            Err(_) => break,
        };
        let gate = execution_store
            .stage3_knowledge_control_gate(owner_id, &claim, now)
            .unwrap_or(Stage3KnowledgeControlGate::AuthorityLost);
        if gate == Stage3KnowledgeControlGate::AuthorityLost {
            break;
        }
        if gate == Stage3KnowledgeControlGate::Pause {
            let _ = execution_store.release_stage3_knowledge_claim_for_pause(
                owner_id,
                &claim,
                ipc::unix_time_ms().unwrap_or(1).max(1),
            );
            break;
        }
        if gate == Stage3KnowledgeControlGate::Cancel {
            let finished_at = ipc::unix_time_ms().unwrap_or(1).max(1);
            if reconcile_and_cancel_stage3_knowledge_claim(owner_id, &claim, execution_store, finished_at).is_err() {
                break;
            }
            continue;
        }
        let target = resolve_claim_execution_target(owner_id, &claim, execution_store);
        let outcome = target.and_then(|target| {
            execute_target(
                owner_id,
                workspace_id,
                &claim,
                target,
                execution_store,
                knowledge_store.clone(),
                classifications.clone(),
                workbench.clone(),
                ocr_root,
                material_worker,
                material_input_root,
            )
        });
        let finished_at = ipc::unix_time_ms().unwrap_or(1).max(1);
        match outcome {
            Ok(success) => {
                let _ = execution_store.complete_stage3_knowledge_target(
                    owner_id,
                    &claim,
                    &success.source_sha256,
                    &success.cleaned_copy_ref,
                    success.knowledge_version,
                    finished_at,
                );
            }
            Err(error) if error.is_paused() => {
                let _ = execution_store.release_stage3_knowledge_claim_for_pause(
                    owner_id,
                    &claim,
                    finished_at,
                );
                break;
            }
            Err(error) if error.is_cancelled() => {
                if reconcile_and_cancel_stage3_knowledge_claim(owner_id, &claim, execution_store, finished_at).is_err() {
                    break;
                }
            }
            Err(error) if error.is_authority_lost() => break,
            Err(error) if error.retryable() => {
                let code = error.code().to_owned();
                let gate = execution_store
                    .stage3_knowledge_control_gate(owner_id, &claim, finished_at)
                    .unwrap_or(Stage3KnowledgeControlGate::AuthorityLost);
                if gate == Stage3KnowledgeControlGate::Cancel {
                    if reconcile_and_cancel_stage3_knowledge_claim(owner_id, &claim, execution_store, finished_at).is_err() {
                        break;
                    }
                } else if gate != Stage3KnowledgeControlGate::AuthorityLost {
                    let _ = execution_store.release_stage3_knowledge_claim_for_retry(
                        owner_id,
                        &claim,
                        &code,
                        finished_at,
                    );
                } else {
                    break;
                }
            }
            Err(error) => {
                let _ = execution_store.fail_stage3_knowledge_target(
                    owner_id,
                    &claim,
                    error.code(),
                    finished_at,
                );
            }
        }
    }
}

fn resolve_and_bind_pending_database_routes(
    execution_store: &PostgresResourceIdentityStore,
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    owner_id: &str,
    workspace_id: &str,
) -> bool {
    let pending = match execution_store.has_pending_stage3_knowledge_route(owner_id, workspace_id) {
        Ok(value) => value,
        Err(_) => return false,
    };
    if !pending {
        return true;
    }
    let now = ipc::unix_time_ms().unwrap_or(1).max(1);
    let trace = match ipc::fresh_trace() {
        Ok(value) => value,
        Err(_) => return false,
    };
    let route = workbench
        .route_catalog_for_actor(owner_id, &trace, &LlmToolboxRouteCatalogRequest {})
        .map_err(map_workbench_envelope)
        .and_then(|catalog| {
            catalog
                .default_chat_route
                .or_else(|| {
                    catalog.routes.iter().find_map(|entry| {
                        (entry.operation == LlmToolboxOperation::Chat
                            && entry.enabled
                            && entry.invocable)
                            .then(|| LlmToolboxRoute {
                                channel_id: entry.channel_id.clone(),
                                model_id: entry.model_id.clone(),
                                definition_fingerprint: entry.definition_fingerprint.clone(),
                            })
                    })
                })
                .filter(|route| route.validate().is_ok())
                .ok_or_else(|| {
                    workbench_error(
                        "resource.database_index.route_unavailable",
                        "No invocable default Workbench conversation route is available.",
                        true,
                    )
                })
        });
    match route {
        Ok(route) => execution_store
            .bind_pending_stage3_knowledge_routes(owner_id, workspace_id, &route, now)
            .is_ok(),
        Err(error) if error.retryable => false,
        Err(error) => execution_store
            .fail_pending_stage3_knowledge_routes(owner_id, workspace_id, &error.code, now)
            .is_ok(),
    }
}

fn resolve_claim_execution_target(
    owner_id: &str,
    claim: &Stage3KnowledgeTaskClaim,
    local_store: &Arc<PostgresResourceIdentityStore>,
) -> Result<KnowledgeExecutionTarget, TargetExecutionError> {
    resolve_claim_target(owner_id, claim, local_store, true)
}

fn resolve_claim_target(
    owner_id: &str,
    claim: &Stage3KnowledgeTaskClaim,
    local_store: &Arc<PostgresResourceIdentityStore>,
    require_package_roster: bool,
) -> Result<KnowledgeExecutionTarget, TargetExecutionError> {
    let targets = Arc::new(Mutex::new(BTreeMap::new()));
    let mut source = DesktopKnowledgeBatchSource {
        owner_id: owner_id.to_owned(),
        local_store: Arc::clone(local_store),
        targets: Arc::clone(&targets),
    };
    let snapshot = source
        .read_package(&claim.selection)
        .map_err(|error| TargetExecutionError::source(error.code))?;
    if require_package_roster {
        let fence = stage3_knowledge_snapshot_source_fence(&snapshot.selection, &snapshot.targets)
            .map_err(|_| TargetExecutionError::source("resource.stage3.source_changed"))?;
        if fence != claim.source_fence_sha256 {
            return Err(TargetExecutionError::source("resource.stage3.source_changed"));
        }
    }
    let target = targets
        .lock()
        .map_err(|_| TargetExecutionError::source("resource.stage3.knowledge_runtime_unavailable"))?
        .get(&claim.target.source_key)
        .cloned()
        .ok_or_else(|| TargetExecutionError::source("resource.stage3.source_changed"))?;
    if target.source_revision != claim.target.source_revision
        || target.file_name != claim.target.file_name
        || !target_identity_matches(&target, &claim.target.identity)
    {
        return Err(TargetExecutionError::source(
            "resource.stage3.source_changed",
        ));
    }
    Ok(target)
}

fn target_identity_matches(
    target: &KnowledgeExecutionTarget,
    identity: &ResourceStage3KnowledgeBatchTargetIdentity,
) -> bool {
    match identity {
        ResourceStage3KnowledgeBatchTargetIdentity::Local { item_id } => {
            target.item_id.as_ref() == item_id.as_ref()
        }
        ResourceStage3KnowledgeBatchTargetIdentity::External { .. } => false,
    }
}

fn ensure_target_claim_active(
    owner_id: &str,
    claim: &Stage3KnowledgeTaskClaim,
    execution_store: &PostgresResourceIdentityStore,
) -> Result<(), TargetExecutionError> {
    let gate = execution_store
        .stage3_knowledge_control_gate(owner_id, claim, ipc::unix_time_ms().unwrap_or(1).max(1))
        .unwrap_or(Stage3KnowledgeControlGate::AuthorityLost);
    match gate {
        Stage3KnowledgeControlGate::Continue => Ok(()),
        Stage3KnowledgeControlGate::Pause => Err(TargetExecutionError::source(
            "resource.stage3.knowledge_paused",
        )),
        Stage3KnowledgeControlGate::Cancel => Err(TargetExecutionError::source(
            "resource.stage3.knowledge_cancelled",
        )),
        Stage3KnowledgeControlGate::AuthorityLost => Err(TargetExecutionError::source(
            "resource.stage3.knowledge_authority_lost",
        )),
    }
}

fn deterministic_stage3_ingest_identity(
    claim: &Stage3KnowledgeTaskClaim,
) -> (String, String, String) {
    let session_suffix = sha256_hex(
        format!(
            "{}:{}:{}:{}",
            claim.batch_id, claim.task_id, claim.target.target_ordinal, claim.generation
        )
        .as_bytes(),
    )[..24]
        .to_owned();
    let session_id = format!("{}-{session_suffix}", claim.batch_id);
    let ingest_id = format!("stage3-ingest-{session_suffix}");
    (session_suffix, session_id, ingest_id)
}

fn database_section_matches_deterministic_replay(
    section: &yichen_contracts::ResourceDatabaseIndexSection,
    source: &ResourceDatabaseSourceBinding,
    paths: &yichen_resource::ResourceDatabaseRelativePaths,
    classification_id: &str,
    indexed_at_unix_ms: u64,
) -> bool {
    section.source == *source
        && section.classification_id == classification_id
        && section.indexed_at_unix_ms == indexed_at_unix_ms
        && section.resource_copy.relative_ref == paths.resource_copy_relative_ref
        && section.database.relative_ref == paths.database_relative_ref
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DatabaseReplayMode {
    Resume,
    Cancel,
}

fn committed_database_replay(
    target: &KnowledgeExecutionTarget,
    classification_id: &str,
    ingest_id: &str,
    indexed_at_unix_ms: u64,
    mode: DatabaseReplayMode,
) -> Result<Option<DurableTargetExecutionSuccess>, TargetExecutionError> {
    let DeferredKnowledgeSource::Local { package, target } = &target.source;
    let item_id = target
        .item_id
        .as_deref()
        .ok_or_else(|| TargetExecutionError::source("resource.database_index.items_missing"))?;
    let source = resolve_current_resource_database_source(
        &package.credential_path,
        package.resource_id,
        item_id,
        &target.source_relative_ref,
    )
    .map_err(|error| TargetExecutionError::source(error.code()))?;
    let inspection = inspect_resource_database_completion(
        &package.credential_path,
        package.resource_id,
        item_id,
        &target.source_relative_ref,
    )
    .map_err(|error| TargetExecutionError::source(error.code()))?;
    let section = match inspection {
        ResourceDatabaseCompletionInspection::Completed { section } => section,
        ResourceDatabaseCompletionInspection::Invalid { section, .. }
            if mode == DatabaseReplayMode::Cancel =>
        {
            if let Some(section) = section {
                let paths = database_index_relative_paths(item_id, &section.source.source_sha256, ingest_id)
                    .map_err(|error| TargetExecutionError::source(error.code()))?;
                if !database_section_matches_deterministic_replay(
                    &section, &section.source, &paths, classification_id, indexed_at_unix_ms,
                ) {
                    return Ok(None);
                }
            }
            return Err(TargetExecutionError::source("resource.database_index.completion_read_failed"));
        }
        _ => return Ok(None),
    };
    let paths = database_index_relative_paths(item_id, &source.source_sha256, ingest_id)
        .map_err(|error| TargetExecutionError::source(error.code()))?;
    if !database_section_matches_deterministic_replay(
        &section,
        &source,
        &paths,
        classification_id,
        indexed_at_unix_ms,
    ) {
        return Ok(None);
    }
    if mode == DatabaseReplayMode::Resume
        && let Err(error) = retire_ocr_checkpoints_for_source(
            &package.credential_path,
            item_id,
            &target.source_relative_ref,
            &source.source_sha256,
        )
    {
        eprintln!(
            "YICHEN-STAGE3-OCR-CHECKPOINT-REPLAY-RETIRE-DEFERRED:{:?}",
            error.kind()
        );
    }
    Ok(Some(DurableTargetExecutionSuccess {
        source_sha256: section.source.source_sha256,
        cleaned_copy_ref: section.resource_copy.relative_ref,
        knowledge_version: section.publication_revision,
    }))
}

fn reconcile_and_cancel_stage3_knowledge_claim(
    owner_id: &str,
    claim: &Stage3KnowledgeTaskClaim,
    store: &Arc<PostgresResourceIdentityStore>,
    now: u64,
) -> Result<(), Stage3KnowledgeExecutionError> {
    // Do not enter the executor: the original deterministic publication is the
    // only possible successful effect of a cancelled recovery claim.
    let published = if claim.target.attempt_count == 0 {
        Ok(None)
    } else {
        resolve_claim_target(owner_id, claim, store, false).and_then(|target| {
            let (_, _, ingest_id) = deterministic_stage3_ingest_identity(claim);
            committed_database_replay(
                &target,
                &claim.target.classification_id,
                &ingest_id,
                claim.target.indexed_at_unix_ms,
                DatabaseReplayMode::Cancel,
            )
        })
    };
    let evidence = match &published {
        Ok(Some(receipt)) => Stage3KnowledgeCancelEvidence::Published {
            source_sha256: &receipt.source_sha256,
            cleaned_copy_ref: &receipt.cleaned_copy_ref,
            knowledge_version: receipt.knowledge_version,
        },
        Ok(None) => Stage3KnowledgeCancelEvidence::Unpublished,
        Err(error) => {
            return store.release_stage3_knowledge_claim_for_cancel_retry(
                owner_id, claim, error.code(), now,
            );
        }
    };
    store.cancel_stage3_knowledge_claim(owner_id, claim, evidence, now)
}

#[allow(clippy::too_many_arguments)]
fn execute_target(
    owner_id: &str,
    workspace_id: &str,
    claim: &Stage3KnowledgeTaskClaim,
    target: KnowledgeExecutionTarget,
    local_store: &Arc<PostgresResourceIdentityStore>,
    knowledge_store: Option<Arc<PostgresXingshiKnowledgeStore>>,
    classifications: Stage3ClassificationRegistry,
    workbench_runtime: DesktopLlmWorkbenchRuntimeBridge,
    ocr_root: &Path,
    material_worker: &DocumentMaterialWorker,
    material_input_root: &Path,
) -> Result<DurableTargetExecutionSuccess, TargetExecutionError> {
    let classification_id = claim.target.classification_id.clone();
    let (session_suffix, session_id, ingest_id) = deterministic_stage3_ingest_identity(claim);
    ensure_target_claim_active(owner_id, claim, local_store)?;
    if let Some(committed) = committed_database_replay(
        &target,
        &classification_id,
        &ingest_id,
        claim.target.indexed_at_unix_ms,
        DatabaseReplayMode::Resume,
    )? {
        return Ok(committed);
    }
    let reindex = local_store
        .stage3_knowledge_batch_reindex(owner_id, &claim.batch_id)
        .map_err(|error| TargetExecutionError::source(error.code()))?;
    let publication = database_publication_binding(&target, reindex)?;
    let source_bytes = read_current_source(local_store, owner_id, &target.source)
        .map_err(TargetExecutionError::source)?;
    let source_hash = sha256_hex(&source_bytes);
    if source_hash != publication.source.source_sha256 {
        return Err(TargetExecutionError::source(
            "resource.database_index.formal_item_changed",
        ));
    }
    let paths = database_index_relative_paths(
        &publication.source.item_id,
        &publication.source.source_sha256,
        &ingest_id,
    )
    .map_err(|error| TargetExecutionError::source(error.code()))?;
    ensure_target_claim_active(owner_id, claim, local_store)?;
    let route = classify_stage3_knowledge_input(&target.file_name);
    let mut ocr = DesktopKnowledgeOcr {
        owner_id: owner_id.to_owned(),
        runtime: workbench_runtime.clone(),
        allowed_input_root: ocr_root.to_path_buf(),
        execution_store: Arc::clone(local_store),
        claim: claim.clone(),
    };
    // 受控副本：源文件先落入材料输入目录，材料 worker 只读受控路径。
    let material_input = write_material_input(material_input_root, &source_bytes)?;
    let _material_input_cleanup = TemporaryFile::new(material_input.clone());

    let source_size_bytes = u64::try_from(source_bytes.len()).map_err(|_| {
        TargetExecutionError::source(yichen_contracts::RESOURCE_STAGE3_SOURCE_TOO_LARGE_CODE)
    })?;
    let pages = resolve_material_pages(
        material_worker,
        &mut ocr,
        &material_input,
        &target,
        route,
        &source_hash,
        source_size_bytes,
    )?;
    let checkpoint_identity = OcrCheckpointIdentity {
        credential_path: publication.credential_path.clone(),
        item_id: publication.source.item_id.clone(),
        source_relative_ref: publication.source.source_relative_ref.clone(),
        source_sha256: publication.source.source_sha256.clone(),
        source_size_bytes,
        page_count: pages,
    };
    let cleaned_copy_ref = paths.resource_copy_relative_ref.clone();
    ensure_target_claim_active(owner_id, claim, local_store)?;
    let decoded = build_cleaned_copy(
        material_worker,
        &mut ocr,
        &target,
        &material_input,
        &source_bytes,
        &source_hash,
        route,
        pages,
        ocr_root,
        &checkpoint_identity,
        &cleaned_copy_ref,
    )?;
    ensure_target_claim_active(owner_id, claim, local_store)?;
    let database_source_revision = format!("content-{}", publication.source.source_sha256);
    let workbench = DesktopKnowledgeWorkbench {
        owner_id: owner_id.to_owned(),
        runtime: workbench_runtime,
        execution_store: Arc::clone(local_store),
        claim: claim.clone(),
        cleaned_copy_ref: cleaned_copy_ref.clone(),
        cleaned_text_sha256: decoded.normalized_sha256.clone(),
        cleaned_text: decoded.text.as_str(),
    };
    let ingest = DatabaseCredentialIngest {
        cache: knowledge_store,
        publication,
        resource_copy: decoded.text.as_bytes(),
        currentness: SourceCurrentness {
            owner_id: owner_id.to_owned(),
            execution_store: Arc::clone(local_store),
            claim: claim.clone(),
            source: target.source.clone(),
            local_store,
            expected_source_sha256: source_hash.clone(),
        },
    };
    let mut service = Stage3KnowledgeIndexService::new(classifications, workbench, ingest);
    let outcome = service.execute(
        Stage3KnowledgeIndexCommand {
            session_id,
            body_artifact_id: format!("cleaned-copy-{session_suffix}"),
            workspace_id: workspace_id.to_owned(),
            source_kind: target.source_kind,
            source_key: target.source_key,
            source_revision: database_source_revision,
            resource_id: target.resource_id,
            item_id: target.item_id,
            credential_revision: target.credential_revision,
            source_sha256: source_hash,
            cleaned_copy_ref,
            classification_id,
            ingest_id,
            indexed_at_unix_ms: claim.target.indexed_at_unix_ms,
        },
        &decoded,
    )?;
    let ingest = outcome.ingest_result;
    if let Err(error) = retire_ocr_checkpoint(&checkpoint_identity) {
        eprintln!(
            "YICHEN-STAGE3-OCR-CHECKPOINT-RETIRE-DEFERRED:{:?}",
            error.kind()
        );
    }
    if let Err(error) = retire_ocr_checkpoints_for_source(
        &checkpoint_identity.credential_path,
        &checkpoint_identity.item_id,
        &checkpoint_identity.source_relative_ref,
        &checkpoint_identity.source_sha256,
    ) {
        eprintln!(
            "YICHEN-STAGE3-OCR-CHECKPOINT-RETIRE-DEFERRED:{:?}",
            error.kind()
        );
    }
    Ok(DurableTargetExecutionSuccess {
        source_sha256: ingest.source_sha256,
        cleaned_copy_ref: ingest.cleaned_copy_ref,
        knowledge_version: ingest.knowledge_version,
    })
}

fn database_publication_binding(
    target: &KnowledgeExecutionTarget,
    reindex: bool,
) -> Result<DatabasePublicationBinding, TargetExecutionError> {
    let DeferredKnowledgeSource::Local { package, target } = &target.source;
    let item_id = target
        .item_id
        .as_deref()
        .ok_or_else(|| TargetExecutionError::source("resource.database_index.items_missing"))?;
    let source = resolve_current_resource_database_source(
        &package.credential_path,
        package.resource_id,
        item_id,
        &target.source_relative_ref,
    )
    .map_err(|error| TargetExecutionError::source(error.code()))?;
    let inspection = inspect_resource_database_completion(
        &package.credential_path,
        package.resource_id,
        item_id,
        &target.source_relative_ref,
    )
    .map_err(|error| TargetExecutionError::source(error.code()))?;
    let expected_previous_section_sha256 = previous_database_section_fence(inspection, reindex)?;
    Ok(DatabasePublicationBinding {
        credential_path: package.credential_path.clone(),
        resource_id: package.resource_id,
        source,
        expected_previous_section_sha256,
    })
}

fn previous_database_section_fence(
    inspection: ResourceDatabaseCompletionInspection,
    reindex: bool,
) -> Result<Option<String>, TargetExecutionError> {
    let fence = match inspection {
        ResourceDatabaseCompletionInspection::NotCompleted { .. } => None,
        ResourceDatabaseCompletionInspection::Completed { section } if reindex => {
            Some(section.section_sha256)
        }
        ResourceDatabaseCompletionInspection::Completed { .. } => {
            return Err(TargetExecutionError::source(
                "resource.database_index.already_completed",
            ));
        }
        ResourceDatabaseCompletionInspection::Invalid {
            previous_section_sha256: Some(previous),
            ..
        } if reindex => Some(previous),
        ResourceDatabaseCompletionInspection::Invalid {
            previous_section_sha256: Some(_),
            ..
        } => {
            return Err(TargetExecutionError::source(
                "resource.database_index.already_completed",
            ));
        }
        ResourceDatabaseCompletionInspection::Invalid {
            previous_section_sha256: None,
            ..
        } => {
            return Err(TargetExecutionError::source(
                "resource.database_index.section_invalid",
            ));
        }
    };
    Ok(fence)
}

fn write_material_input(root: &Path, bytes: &[u8]) -> Result<PathBuf, TargetExecutionError> {
    if bytes.len() > RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES {
        return Err(TargetExecutionError::source(
            yichen_contracts::RESOURCE_STAGE3_SOURCE_TOO_LARGE_CODE,
        ));
    }
    fs::create_dir_all(root)
        .map_err(|_| TargetExecutionError::source("resource.stage3.material_input_unavailable"))?;
    let file_name = format!(
        "material-{}",
        ipc::random_hex(10).map_err(|_| TargetExecutionError::source(
            "resource.stage3.material_input_unavailable"
        ))?
    );
    let path = root.join(file_name);
    write_new_file(&path, bytes)
        .map_err(|_| TargetExecutionError::source("resource.stage3.material_input_unavailable"))?;
    Ok(path)
}

fn resolve_material_pages(
    material_worker: &DocumentMaterialWorker,
    control: &mut DesktopKnowledgeOcr,
    material_input: &Path,
    target: &KnowledgeExecutionTarget,
    route: Stage3KnowledgeInputRoute,
    expected_source_sha256: &str,
    expected_source_size_bytes: u64,
) -> Result<u32, TargetExecutionError> {
    if route == Stage3KnowledgeInputRoute::ExtractDocument
        && Path::new(&target.file_name)
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("pdf"))
    {
        let probe = material_worker
            .probe_controlled(material_input, &target.file_name, || {
                control.ensure_control().map_err(|error| error.code)
            })
            .map_err(|error| TargetExecutionError::source(error.code().to_owned()))?;
        if probe.route != DocumentMaterialRoute::ExtractDocument
            || probe.size_bytes != expected_source_size_bytes
            || probe.sha256 != expected_source_sha256
            || !matches!(probe.pdf_kind.as_deref(), Some("text" | "image"))
            || probe.pages == 0
            || probe.pages > MATERIAL_WORKER_MAX_PAGES
        {
            return Err(TargetExecutionError::source(
                "resource.stage3.material.probe_integrity_failed",
            ));
        }
        return Ok(probe.pages);
    }
    Ok(1)
}

#[allow(clippy::too_many_arguments)]
fn build_cleaned_copy(
    material_worker: &DocumentMaterialWorker,
    ocr: &mut DesktopKnowledgeOcr,
    target: &KnowledgeExecutionTarget,
    material_input: &Path,
    source_bytes: &[u8],
    source_sha256: &str,
    route: Stage3KnowledgeInputRoute,
    pages: u32,
    ocr_root: &Path,
    checkpoint_identity: &OcrCheckpointIdentity,
    resource_copy_relative_ref: &str,
) -> Result<Stage3DecodedText, TargetExecutionError> {
    match route {
        Stage3KnowledgeInputRoute::DirectText => prepare_stage3_knowledge_text(
            Stage3KnowledgeSourceInput::DirectText {
                file_name: &target.file_name,
                boundary_kind: target.boundary_kind,
                bytes: source_bytes,
            },
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
            ocr,
        )
        .map_err(TargetExecutionError::from),
        Stage3KnowledgeInputRoute::ExtractDocument => {
            let extracted = material_worker
                .extract_controlled(material_input, &target.file_name, || {
                    ocr.ensure_control().map_err(|error| error.code)
                })
                .map_err(|error| TargetExecutionError::source(error.code().to_owned()))?;
            let source_size_bytes = u64::try_from(source_bytes.len()).map_err(|_| {
                TargetExecutionError::source(
                    yichen_contracts::RESOURCE_STAGE3_SOURCE_TOO_LARGE_CODE,
                )
            })?;
            let is_pdf = Path::new(&target.file_name)
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case("pdf"));
            let route_valid = match extracted.route {
                DocumentMaterialRoute::ExtractDocument => {
                    (!is_pdf && extracted.pdf_kind.is_none())
                        || (is_pdf && extracted.pdf_kind.as_deref() == Some("text"))
                }
                DocumentMaterialRoute::OcrImage => {
                    is_pdf && extracted.pdf_kind.as_deref() == Some("image")
                }
                DocumentMaterialRoute::DirectText | DocumentMaterialRoute::Unsupported => false,
            };
            if !route_valid
                || extracted.sha256 != source_sha256
                || extracted.byte_length != source_size_bytes
                || extracted.pages == 0
                || extracted.pages > MATERIAL_WORKER_MAX_PAGES
                || (is_pdf && extracted.pages != pages)
            {
                return Err(TargetExecutionError::source(
                    "resource.stage3.material.extract_integrity_failed",
                ));
            }
            if extracted.route == DocumentMaterialRoute::OcrImage {
                // 图片类 pdf：整篇逐页走 OCR（互斥渠道，不拆文本）。
                build_ocr_page_text(
                    material_worker,
                    ocr,
                    material_input,
                    &target.file_name,
                    pages,
                    source_bytes,
                    ocr_root,
                    checkpoint_identity,
                    resource_copy_relative_ref,
                )
            } else {
                // 文本类 pdf / docx / epub：整篇走文本提取，插图不拆出 OCR。
                decode_stage3_text(
                    "extracted.txt",
                    ResourceBoundaryKind::SingleFile,
                    extracted.text.as_bytes(),
                    RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
                )
                .map_err(|error| TargetExecutionError::source(error.code().to_owned()))
            }
        }
        Stage3KnowledgeInputRoute::OcrImage => build_ocr_page_text(
            material_worker,
            ocr,
            material_input,
            &target.file_name,
            pages,
            source_bytes,
            ocr_root,
            checkpoint_identity,
            resource_copy_relative_ref,
        ),
        Stage3KnowledgeInputRoute::Unsupported => Err(TargetExecutionError::source(
            "resource.stage3.unsupported_file_type",
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_ocr_page_text(
    material_worker: &DocumentMaterialWorker,
    ocr: &mut DesktopKnowledgeOcr,
    material_input: &Path,
    file_name: &str,
    pages: u32,
    source_bytes: &[u8],
    ocr_root: &Path,
    checkpoint_identity: &OcrCheckpointIdentity,
    resource_copy_relative_ref: &str,
) -> Result<Stage3DecodedText, TargetExecutionError> {
    let is_pdf = Path::new(file_name)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("pdf"));
    let original_extension = Path::new(file_name)
        .extension()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty() && value.len() <= 8)
        .unwrap_or("png")
        .to_ascii_lowercase();
    let mut checkpoint =
        OcrCheckpointSession::open(checkpoint_identity).map_err(checkpoint_target_error)?;
    let mut continuation_hint: Option<String> = None;
    for page_index in 0..pages {
        ocr.ensure_control().map_err(TargetExecutionError::from)?;
        if let Some(page_text) = checkpoint
            .completed_page(page_index)
            .map_err(checkpoint_target_error)?
        {
            continuation_hint = trailing_unicode_chars(&page_text, 40);
            continue;
        }
        let (image_bytes, image_name) = if is_pdf {
            let rendered = ocr_root.join(format!(
                "material-page-{}-{page_index}.png",
                ipc::random_hex(8)
                    .map_err(|_| TargetExecutionError::source("resource.stage3.ocr_unavailable"))?
            ));
            let _cleanup = TemporaryFile::new(rendered.clone());
            let receipt = material_worker
                .render_page_controlled(material_input, file_name, page_index, &rendered, || {
                    ocr.ensure_control().map_err(|error| error.code)
                })
                .map_err(|error| TargetExecutionError::source(error.code().to_owned()))?;
            let bytes = read_verified_rendered_page(&rendered, &receipt)?;
            (bytes, format!("page-{page_index}.png"))
        } else {
            (
                source_bytes.to_vec(),
                format!("page-{page_index}.{original_extension}"),
            )
        };
        let page = ocr
            .extract_page_with_hint(&image_name, &image_bytes, continuation_hint.as_deref())
            .map_err(TargetExecutionError::from)?;
        ocr.ensure_control().map_err(TargetExecutionError::from)?;
        let normalized_page = checkpoint
            .commit_page(page_index, &page.text, &page.execution)
            .map_err(checkpoint_target_error)?;
        continuation_hint = trailing_unicode_chars(&normalized_page, 40);
    }
    let max_assembled = u64::try_from(RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES).map_err(|_| {
        TargetExecutionError::source(yichen_contracts::RESOURCE_STAGE3_SOURCE_TOO_LARGE_CODE)
    })?;
    let assembled = checkpoint
        .assemble(max_assembled, max_assembled, resource_copy_relative_ref)
        .map_err(checkpoint_target_error)?;
    let text = read_verified_assembled_copy(&assembled, RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES)?;
    decode_stage3_normalized_utf8_owned(
        "ocr-output.txt",
        ResourceBoundaryKind::SingleFile,
        text,
        RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
    )
    .map_err(|error| TargetExecutionError::source(error.code().to_owned()))
}

fn read_verified_rendered_page(
    path: &Path,
    receipt: &DocumentMaterialRenderPage,
) -> Result<Vec<u8>, TargetExecutionError> {
    let invalid =
        || TargetExecutionError::source("resource.stage3.material.render_integrity_failed");
    if receipt.size_bytes == 0
        || receipt.size_bytes > MATERIAL_WORKER_DEFAULT_MAX_INPUT_BYTES
        || receipt.width == 0
        || receipt.height == 0
    {
        return Err(invalid());
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| invalid())?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() != receipt.size_bytes
    {
        return Err(invalid());
    }
    let bytes = fs::read(path).map_err(|_| invalid())?;
    let (width, height) = png_dimensions(&bytes).ok_or_else(invalid)?;
    if width != receipt.width
        || height != receipt.height
        || bytes.len() as u64 != receipt.size_bytes
        || sha256_hex(&bytes) != receipt.sha256
    {
        return Err(invalid());
    }
    Ok(bytes)
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24
        || &bytes[..8] != PNG_SIGNATURE
        || &bytes[12..16] != b"IHDR"
        || u32::from_be_bytes(bytes[8..12].try_into().ok()?) != 13
    {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

fn read_verified_assembled_copy(
    assembled: &OcrAssembledCopy,
    max_bytes: usize,
) -> Result<String, TargetExecutionError> {
    let invalid = || TargetExecutionError::source("resource.stage3.cleaned_copy_write_failed");
    if max_bytes == 0 || assembled.size_bytes > max_bytes as u64 {
        return Err(invalid());
    }
    let metadata = fs::symlink_metadata(&assembled.path).map_err(|_| invalid())?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() != assembled.size_bytes
    {
        return Err(invalid());
    }
    let mut bytes =
        Vec::with_capacity(usize::try_from(assembled.size_bytes).map_err(|_| invalid())?);
    File::open(&assembled.path)
        .map_err(|_| invalid())?
        .take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() as u64 != assembled.size_bytes || sha256_hex(&bytes) != assembled.sha256 {
        return Err(invalid());
    }
    String::from_utf8(bytes).map_err(|_| invalid())
}

fn checkpoint_target_error(error: OcrCheckpointError) -> TargetExecutionError {
    let code = match error.kind() {
        OcrCheckpointErrorKind::SourceChanged => "resource.stage3.source_changed",
        OcrCheckpointErrorKind::PageCountChanged => "resource.stage3.material_page_count_changed",
        OcrCheckpointErrorKind::AssembledCopyTooLarge => "resource.stage3.ocr_copy_bytes_exceeded",
        OcrCheckpointErrorKind::AssembledCopyTooManyCharacters => {
            "resource.stage3.ocr_copy_characters_exceeded"
        }
        OcrCheckpointErrorKind::InvalidPageText => "resource.stage3.ocr_page_text_invalid",
        OcrCheckpointErrorKind::InvalidRequest | OcrCheckpointErrorKind::JournalInvalid => {
            "resource.stage3.ocr_checkpoint_invalid"
        }
        OcrCheckpointErrorKind::StorageUnavailable => "resource.stage3.cleaned_copy_write_failed",
    };
    TargetExecutionError::source(code)
}

fn trailing_unicode_chars(value: &str, limit: usize) -> Option<String> {
    let reversed = value.chars().rev().take(limit).collect::<Vec<_>>();
    if reversed.is_empty() {
        return None;
    }
    Some(reversed.into_iter().rev().collect())
}

fn read_current_source(
    local_store: &PostgresResourceIdentityStore,
    owner_id: &str,
    source: &DeferredKnowledgeSource,
) -> Result<Vec<u8>, &'static str> {
    match source {
        DeferredKnowledgeSource::Local { package, target } => {
            read_stage3_knowledge_local_source(local_store, owner_id, package, target)
        }
    }
}

fn write_new_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn pattern_evidence(text: &str) -> Value {
    let line_count = text.lines().count();
    let complete_limit = PATTERN_EVIDENCE_BYTES * 3 / 4;
    if text.len() <= complete_limit {
        return json!({
            "complete": true,
            "total_bytes": text.len(),
            "line_count": line_count,
            "windows": [{"start_byte": 0, "text": text}],
            "short_line_samples": [],
        });
    }

    let window_bytes = PATTERN_EVIDENCE_BYTES * 3 / 4 / 5;
    let mut starts = BTreeSet::new();
    starts.insert(0);
    starts.insert((text.len() / 4).saturating_sub(window_bytes / 2));
    starts.insert((text.len() / 2).saturating_sub(window_bytes / 2));
    starts.insert((text.len().saturating_mul(3) / 4).saturating_sub(window_bytes / 2));
    starts.insert(text.len().saturating_sub(window_bytes));
    let windows = starts
        .into_iter()
        .map(|start| {
            let (start_byte, sample) = utf8_window(text, start, window_bytes);
            json!({"start_byte": start_byte, "text": sample})
        })
        .collect::<Vec<_>>();

    let candidate_count = text
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && trimmed.chars().count() <= 160
        })
        .count();
    let sample_count = 180_usize;
    let stride = candidate_count.div_ceil(sample_count).max(1);
    let short_line_samples = text
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let trimmed = line.trim();
            (!trimmed.is_empty() && trimmed.chars().count() <= 160)
                .then_some((index.saturating_add(1), trimmed))
        })
        .step_by(stride)
        .take(sample_count)
        .map(|(line, text)| json!({"line": line, "text": text}))
        .collect::<Vec<_>>();
    json!({
        "complete": false,
        "total_bytes": text.len(),
        "line_count": line_count,
        "note": "Deterministic samples from the current cleaned copy; infer only repeated structural patterns.",
        "windows": windows,
        "short_line_samples": short_line_samples,
    })
}

fn utf8_window(value: &str, requested_start: usize, max_bytes: usize) -> (usize, String) {
    let mut start = requested_start.min(value.len());
    while start > 0 && !value.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = start.saturating_add(max_bytes).min(value.len());
    while end > start && !value.is_char_boundary(end) {
        end -= 1;
    }
    (start, value[start..end].to_owned())
}

fn bounded_pattern_context(
    classifications: &[ResourceStage3SliceClassificationDefinition],
    text: &str,
) -> Result<(Value, bool), &'static str> {
    let contract = slice_tool_parameter_contract(classifications);
    let build = |evidence: Value| {
        json!({
            "classifications": classifications,
            "source_pattern_evidence": evidence,
            "tool_parameter_contract": contract,
        })
    };
    let mut context = build(pattern_evidence(text));
    if encoded_json_len(&context) > PATTERN_PRIMARY_CONTEXT_BUDGET_BYTES {
        context = build(compact_pattern_evidence(text));
    }
    if encoded_json_len(&context) > PATTERN_PRIMARY_CONTEXT_BUDGET_BYTES {
        context = build(minimal_pattern_evidence(text));
    }
    if encoded_json_len(&context) > PATTERN_PRIMARY_CONTEXT_BUDGET_BYTES {
        return Err("Active slicing classifications leave no bounded room for source evidence.");
    }
    let evidence_complete = context["source_pattern_evidence"]["complete"]
        .as_bool()
        .unwrap_or(false);
    Ok((context, evidence_complete))
}

fn compact_pattern_evidence(text: &str) -> Value {
    const WINDOW_BYTES: usize = 8 * 1024;
    let mut starts = BTreeSet::new();
    starts.insert(0);
    starts.insert((text.len() / 2).saturating_sub(WINDOW_BYTES / 2));
    starts.insert(text.len().saturating_sub(WINDOW_BYTES));
    let windows = starts
        .into_iter()
        .map(|start| {
            let (start_byte, sample) = utf8_window(text, start, WINDOW_BYTES);
            json!({"start_byte": start_byte, "text": sample})
        })
        .collect::<Vec<_>>();
    let short_lines = sampled_short_lines(text, 64);
    json!({
        "complete": false,
        "total_bytes": text.len(),
        "line_count": text.lines().count(),
        "note": "Context-budget fallback with deterministic beginning, middle, end, and short-line samples. Explicit line ranges are not allowed.",
        "windows": windows,
        "short_line_samples": short_lines,
    })
}

fn minimal_pattern_evidence(text: &str) -> Value {
    json!({
        "complete": false,
        "total_bytes": text.len(),
        "line_count": text.lines().count(),
        "note": "Minimal deterministic heading samples due to the classification-context budget. Explicit line ranges are not allowed.",
        "windows": [],
        "short_line_samples": sampled_short_lines(text, 16),
    })
}

fn sampled_short_lines(text: &str, sample_count: usize) -> Vec<Value> {
    let candidate_count = text
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && trimmed.chars().count() <= 160
        })
        .count();
    let stride = candidate_count.div_ceil(sample_count).max(1);
    text.lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let trimmed = line.trim();
            (!trimmed.is_empty() && trimmed.chars().count() <= 160)
                .then_some((index.saturating_add(1), trimmed))
        })
        .step_by(stride)
        .take(sample_count)
        .map(|(line, text)| json!({"line": line, "text": text}))
        .collect()
}

fn encoded_json_len(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

fn parse_and_validate_pattern_plan(
    output: &str,
    classifications: &[ResourceStage3SliceClassificationDefinition],
    source_line_count: u64,
    evidence_complete: bool,
) -> Result<ResourceStage3SliceToolPlan, String> {
    let mut value = parse_unique_workbench_json::<Value>(output, WorkbenchJsonShape::Object)
        .map_err(|_| "response must contain exactly one JSON object".to_owned())?;
    lower_stage3_optional_title_sentinel(&mut value);
    let plan = serde_json::from_value::<ResourceStage3SliceToolPlan>(value)
        .map_err(|error| format!("typed plan contract rejected the response: {error}"))?;
    plan.validate()
        .map_err(|error| format!("plan contract validation failed: {error}"))?;
    let definition = classifications
        .iter()
        .find(|definition| definition.classification_id == plan.classification_id)
        .ok_or_else(|| "classification_id is not one of the active classifications".to_owned())?;
    if definition.tool_kind != plan.tool_kind() {
        return Err("selected plan tool does not match its active classification".to_owned());
    }
    match &plan.plan {
        ResourceStage3SliceToolPlanKind::ArgumentOutline(argument) => {
            if let ResourceStage3ArgumentBoundaries::LineRanges { ranges } = &argument.boundaries {
                validate_explicit_line_range_strategy(
                    ranges,
                    source_line_count,
                    evidence_complete,
                )?;
            }
        }
        ResourceStage3SliceToolPlanKind::InstructionalUnits(instructional) => {
            if let ResourceStage3InstructionalBoundaries::LineRanges { ranges } =
                &instructional.boundaries
            {
                validate_explicit_line_range_strategy(
                    ranges,
                    source_line_count,
                    evidence_complete,
                )?;
            }
        }
        ResourceStage3SliceToolPlanKind::NarrativeHierarchy(_) => {}
    }
    Ok(plan)
}

fn lower_stage3_optional_title_sentinel(value: &mut Value) {
    let Some(ranges) = value
        .pointer_mut("/plan/boundaries/ranges")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for range in ranges {
        let Some(title) = range.get_mut("title") else {
            continue;
        };
        if title.as_str() == Some("暂无") {
            *title = Value::Null;
        }
    }
}

fn validate_explicit_line_range_strategy(
    ranges: &[ResourceStage3LineRange],
    source_line_count: u64,
    evidence_complete: bool,
) -> Result<(), String> {
    if !evidence_complete {
        return Err(
            "line_ranges may only be selected when source_pattern_evidence.complete is true; choose a heading or paragraph strategy for sampled sources"
                .to_owned(),
        );
    }
    let mut expected_start = 1_u64;
    for (index, range) in ranges.iter().enumerate() {
        if range.start_line != expected_start {
            return Err(format!(
                "line_ranges[{index}].start_line must be {expected_start}; ranges are inclusive, ordered, contiguous, and may not overlap or leave gaps"
            ));
        }
        if range.end_line > source_line_count {
            return Err(format!(
                "line_ranges[{index}].end_line exceeds source line_count {source_line_count}"
            ));
        }
        expected_start = range.end_line.saturating_add(1);
    }
    if expected_start != source_line_count.saturating_add(1) {
        return Err(format!(
            "line_ranges must cover every source line through line {source_line_count}; next uncovered line is {expected_start}"
        ));
    }
    Ok(())
}

fn pattern_repair_context(
    base: Value,
    output: &str,
    validation_error: &str,
) -> Result<Value, &'static str> {
    const REJECTED_OUTPUT_LIMIT: usize = 12 * 1024;
    let rejected_output = if output.len() <= REJECTED_OUTPUT_LIMIT {
        output.to_owned()
    } else {
        let (_, bounded) = utf8_window(output, 0, REJECTED_OUTPUT_LIMIT);
        bounded
    };
    let mut context = json!({
        "classifications": base["classifications"],
        "source_pattern_evidence": base["source_pattern_evidence"],
        "tool_parameter_contract": base["tool_parameter_contract"],
        "rejected_response": rejected_output,
        "validation_failure": validation_error,
        "correction_policy": "Correct the contract or invariant violation. Do not preserve invalid ranges. Switching to another listed strategy is allowed and preferred when the evidence cannot support explicit ranges."
    });
    if encoded_json_len(&context) > WORKBENCH_CONTEXT_BUDGET_BYTES {
        context["rejected_response"] = Value::String(
            "Omitted to preserve the bounded Workbench context; use validation_failure.".to_owned(),
        );
    }
    if encoded_json_len(&context) > WORKBENCH_CONTEXT_BUDGET_BYTES {
        context["correction_policy"] = Value::String(
            "Correct the stated failure or switch to another listed strategy.".to_owned(),
        );
    }
    if encoded_json_len(&context) > WORKBENCH_CONTEXT_BUDGET_BYTES {
        return Err("Bounded pattern-repair context could not be constructed.");
    }
    Ok(context)
}

fn slice_tool_parameter_contract(
    classifications: &[ResourceStage3SliceClassificationDefinition],
) -> Value {
    let mut strategy_choices = Vec::new();
    let mut represented_tools = BTreeSet::new();
    for definition in classifications {
        if !represented_tools.insert(definition.tool_kind) {
            continue;
        }
        match definition.tool_kind {
            ResourceStage3SliceToolKind::NarrativeHierarchy => {
                strategy_choices.push(json!({
                    "strategy":"narrative_headings_and_markers",
                    "when":"Narrative material with demonstrated hierarchy headings and/or exact scene-marker lines; empty arrays safely fall back to one deterministic segment.",
                    "shape":{"classification_id":"<copy an exact active classification_id whose tool_kind is narrative_hierarchy>","plan":{"tool":"narrative_hierarchy","heading_rules":[{"rule_id":"chapter","node_kind":"chapter","hierarchy_depth":1,"max_title_chars":120,"matcher":{"kind":"wrapped_ordinal","prefix":"第","units":["章"]}}],"scene_markers":[{"marker_id":"scene_break","text":"***"}]}}
                }));
            }
            ResourceStage3SliceToolKind::ArgumentOutline => {
                strategy_choices.push(json!({
                    "strategy":"argument_paragraphs",
                    "when":"Essays, papers, research, and analytical prose with paragraph boundaries; works with complete or sampled evidence and may optionally include demonstrated heading rules.",
                    "shape":{"classification_id":"<copy an exact active classification_id whose tool_kind is argument_outline>","plan":{"tool":"argument_outline","heading_rules":[{"rule_id":"decimal_section","node_kind":"section","hierarchy_depth":1,"max_title_chars":160,"matcher":{"kind":"decimal_outline","depth":2}}],"boundaries":{"kind":"paragraphs"}}}
                }));
                strategy_choices.push(json!({
                    "strategy":"argument_complete_line_ranges",
                    "when":"Only when complete evidence exposes every line and paragraph/headings cannot represent the intended argument units.",
                    "shape":{"classification_id":"<copy an exact active classification_id whose tool_kind is argument_outline>","plan":{"tool":"argument_outline","heading_rules":[],"boundaries":{"kind":"line_ranges","ranges":[{"start_line":1,"end_line":25,"node_kind":"argument_segment","title":"暂无"},{"start_line":26,"end_line":50,"node_kind":"argument_segment","title":"Next unit"}]}}}
                }));
            }
            ResourceStage3SliceToolKind::InstructionalUnits => {
                strategy_choices.push(json!({
                    "strategy":"instructional_headings",
                    "when":"Manuals, rules, procedures, FAQ, or functional descriptions with demonstrated heading patterns; works with complete or sampled evidence.",
                    "shape":{"classification_id":"<copy an exact active classification_id whose tool_kind is instructional_units>","plan":{"tool":"instructional_units","heading_rules":[{"rule_id":"procedure","node_kind":"procedure_unit","hierarchy_depth":1,"max_title_chars":160,"matcher":{"kind":"literal_prefix","prefix":"步骤"}}],"boundaries":{"kind":"headings"}}}
                }));
                strategy_choices.push(json!({
                    "strategy":"instructional_complete_line_ranges",
                    "when":"Only when complete evidence exposes every line and explicit functional, rule, procedure, or FAQ units cannot be expressed by headings.",
                    "shape":{"classification_id":"<copy an exact active classification_id whose tool_kind is instructional_units>","plan":{"tool":"instructional_units","heading_rules":[],"boundaries":{"kind":"line_ranges","ranges":[{"start_line":1,"end_line":12,"node_kind":"functional_unit","title":"Overview"},{"start_line":13,"end_line":30,"node_kind":"procedure_unit","title":"Procedure"}]}}}
                }));
            }
        }
    }
    json!({
        "global_invariants": [
            "Return exactly one plan for one active classification_id and use only that classification's tool.",
            "All tagged variants are JSON objects. matcher is never a string.",
            "Line numbers are one-based and inclusive.",
            "If line_ranges is chosen, ranges must start at line 1, be ordered, non-overlapping, gap-free, stay within line_count, and end at line_count.",
            "Choose line_ranges only when source_pattern_evidence.complete is true. For sampled sources choose headings or paragraphs so the deterministic slicer can cover the unseen text.",
            "Do not invent a heading or marker pattern that is not demonstrated by source_pattern_evidence.",
            "An absent optional line-range title has one encoding: the exact string 暂无. Never output JSON null, string null, or an empty title."
        ],
        "heading_rule": {
            "rule_id": "short_id",
            "node_kind": "tool-compatible node kind",
            "hierarchy_depth": "integer 1..16",
            "max_title_chars": "integer 1..512",
            "matcher": {
                "kind": "literal_prefix|wrapped_ordinal|markdown_level|decimal_outline",
                "variant_fields": "Use exactly one complete matcher object from matcher_variants."
            }
        },
        "matcher_variants": [
            {"kind":"literal_prefix","prefix":"Chapter "},
            {"kind":"wrapped_ordinal","prefix":"第","units":["卷","章","节"]},
            {"kind":"markdown_level","level":2},
            {"kind":"decimal_outline","depth":2}
        ],
        "scene_marker": {"marker_id":"scene_break","text":"***"},
        "line_range": {"start_line":1,"end_line":25,"node_kind":"tool-compatible leaf kind","title":"Exact title, or 暂无 when absent"},
        "strategy_choices": strategy_choices
    })
}

#[derive(Clone, Debug, PartialEq)]
struct SemanticWorkbenchBatch {
    lane: String,
    context: Value,
}

fn semantic_metadata_lane(batch_ordinal: u64, context_ordinal: u64, attempt_ordinal: u8) -> String {
    // Width is a minimum, not a cap: ordinals above 9,999 retain every digit.
    if attempt_ordinal == 0 {
        format!("metadata-{batch_ordinal:04}-{context_ordinal:04}")
    } else {
        format!("metadata-repair-{batch_ordinal:04}-{context_ordinal:04}")
    }
}

fn semantic_context_batches(
    classification_id: &str,
    batch_ordinal: u64,
    attempt_ordinal: u8,
    slices: Vec<Value>,
) -> Result<Vec<SemanticWorkbenchBatch>, Stage3KnowledgeWorkbenchError> {
    let context_budget = if attempt_ordinal == 0 {
        WORKBENCH_CONTEXT_BUDGET_BYTES
    } else {
        WORKBENCH_CONTEXT_BUDGET_BYTES - SEMANTIC_REPAIR_CONTEXT_RESERVE_BYTES
    };
    let mut contexts = Vec::new();
    let mut current = Vec::new();
    for slice in slices {
        let mut candidate = current.clone();
        candidate.push(slice.clone());
        let context = semantic_metadata_context(classification_id, &candidate);
        let size = serde_json::to_vec(&context)
            .map_err(|_| {
                workbench_error(
                    "resource.stage3.workbench_context_invalid",
                    "Semantic context could not be encoded.",
                    false,
                )
            })?
            .len();
        if size <= context_budget {
            current.push(slice);
            continue;
        }
        if current.is_empty() {
            return Err(workbench_error(
                "resource.stage3.workbench_context_too_large",
                "One semantic slice exceeds the fresh-run input budget.",
                false,
            ));
        }
        let context_ordinal = u64::try_from(contexts.len()).map_err(|_| {
            workbench_error(
                "resource.stage3.semantic_batch_ordinal_exhausted",
                "Semantic context batch ordinal exceeds u64.",
                false,
            )
        })?;
        contexts.push(SemanticWorkbenchBatch {
            lane: semantic_metadata_lane(batch_ordinal, context_ordinal, attempt_ordinal),
            context: semantic_metadata_context(classification_id, &current),
        });
        current = vec![slice];
        let single = semantic_metadata_context(classification_id, &current);
        if serde_json::to_vec(&single)
            .map_err(|_| {
                workbench_error(
                    "resource.stage3.workbench_context_invalid",
                    "Semantic context could not be encoded.",
                    false,
                )
            })?
            .len()
            > context_budget
        {
            return Err(workbench_error(
                "resource.stage3.workbench_context_too_large",
                "One semantic slice exceeds the fresh-run input budget.",
                false,
            ));
        }
    }
    if !current.is_empty() {
        let context_ordinal = u64::try_from(contexts.len()).map_err(|_| {
            workbench_error(
                "resource.stage3.semantic_batch_ordinal_exhausted",
                "Semantic context batch ordinal exceeds u64.",
                false,
            )
        })?;
        contexts.push(SemanticWorkbenchBatch {
            lane: semantic_metadata_lane(batch_ordinal, context_ordinal, attempt_ordinal),
            context: semantic_metadata_context(classification_id, &current),
        });
    }
    Ok(contexts)
}

fn semantic_metadata_context(classification_id: &str, slices: &[Value]) -> Value {
    let expected_node_ids = slices
        .iter()
        .filter_map(|slice| slice.get("node_id").and_then(Value::as_str))
        .collect::<Vec<_>>();
    json!({
        "classification_id": classification_id,
        "expected_node_ids": expected_node_ids,
        "slices": slices,
    })
}

fn final_output_text(
    final_output: Option<&Value>,
) -> Result<String, Stage3KnowledgeWorkbenchError> {
    final_output
        .and_then(|value| value.get("data"))
        .and_then(|value| value.get("text"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            workbench_error(
                "resource.stage3.workbench_output_invalid",
                "Workbench returned no typed JSON output.",
                false,
            )
        })
}

#[derive(Clone, Copy)]
pub(crate) enum WorkbenchJsonShape {
    Object,
    Array,
}

pub(crate) fn parse_unique_workbench_json<T: DeserializeOwned>(
    text: &str,
    shape: WorkbenchJsonShape,
) -> Result<T, ()> {
    let trimmed = text.trim();
    if trimmed.is_empty() || text.len() > WORKBENCH_JSON_OUTPUT_BUDGET_BYTES {
        return Err(());
    }
    let value = match serde_json::from_str::<Value>(trimmed) {
        Ok(value) if workbench_json_shape_matches(&value, shape) => value,
        Ok(_) => return Err(()),
        Err(_) => extract_unique_workbench_json(trimmed, shape).ok_or(())?,
    };
    serde_json::from_value(value).map_err(|_| ())
}

fn extract_unique_workbench_json(text: &str, shape: WorkbenchJsonShape) -> Option<Value> {
    let mut candidate = None;
    let mut cursor = 0_usize;
    while cursor < text.len() {
        let next = text[cursor..]
            .char_indices()
            .find(|(_, character)| matches!(character, '{' | '['));
        let Some((relative_start, _)) = next else {
            break;
        };
        let start = cursor + relative_start;
        let Some(relative_end) = balanced_workbench_json_end(&text[start..]) else {
            cursor = start.saturating_add(1);
            continue;
        };
        let end = start + relative_end;
        let parsed = serde_json::from_str::<Value>(&text[start..end]).ok();
        match parsed {
            Some(value) if workbench_json_shape_matches(&value, shape) => {
                if candidate.replace(value).is_some() {
                    return None;
                }
                cursor = end;
            }
            // A valid compound value of the wrong shape owns its nested values;
            // do not accidentally accept an object embedded in an array.
            Some(_) => cursor = end,
            None => cursor = start.saturating_add(1),
        }
    }
    candidate
}

fn workbench_json_shape_matches(value: &Value, shape: WorkbenchJsonShape) -> bool {
    match shape {
        WorkbenchJsonShape::Object => value.is_object(),
        WorkbenchJsonShape::Array => value.is_array(),
    }
}

fn balanced_workbench_json_end(text: &str) -> Option<usize> {
    let mut stack = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    for (offset, character) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' => stack.push('}'),
            '[' => stack.push(']'),
            '}' | ']' => {
                if stack.pop() != Some(character) {
                    return None;
                }
                if stack.is_empty() {
                    return Some(offset + character.len_utf8());
                }
            }
            _ => {}
        }
    }
    None
}

fn map_workbench_envelope(
    error: Box<yichen_contracts::ErrorEnvelope>,
) -> Stage3KnowledgeWorkbenchError {
    Stage3KnowledgeWorkbenchError {
        code: error.code.clone(),
        message: error.code.clone(),
        retryable: matches!(
            error.retryability,
            Retryability::Automatic | Retryability::AfterCondition
        ),
        semantic_repair: None,
    }
}

fn validate_stage3_knowledge_single_response_request(
    request: &LlmWorkbenchRunSubmitRequest,
    resolved_route: &LlmToolboxRoute,
) -> Result<(), Stage3KnowledgeWorkbenchError> {
    let exact_route = request.channel_id.as_deref() == Some(resolved_route.channel_id.as_str())
        && request.model_id.as_deref() == Some(resolved_route.model_id.as_str())
        && request.definition_fingerprint.as_deref()
            == Some(resolved_route.definition_fingerprint.as_str());
    if request.validate().is_err()
        || resolved_route.validate().is_err()
        || request.execution_profile != Some(LlmWorkbenchRunExecutionProfile::SingleResponse)
        || request.context.is_none()
        || !request.required_capabilities.is_empty()
        || !request.tool_packages.is_empty()
        || !exact_route
    {
        return Err(workbench_error(
            "resource.stage3.knowledge_workbench_request_invalid",
            "Database-index workbench request is not an exact-route single response.",
            false,
        ));
    }
    Ok(())
}

fn stage3_knowledge_run_origin() -> Value {
    json!({
        "kind": "resource",
        "source_id": KNOWLEDGE_ORIGIN_ID,
        "display_label": "资源项数据库构建：数据库索引",
    })
}

fn invalid_slice_binding() -> Stage3KnowledgeWorkbenchError {
    workbench_error(
        "resource.stage3.semantic_source_binding_invalid",
        "A semantic source range does not match the cleaned copy.",
        false,
    )
}

fn workbench_error(
    code: impl Into<String>,
    message: impl Into<String>,
    retryable: bool,
) -> Stage3KnowledgeWorkbenchError {
    Stage3KnowledgeWorkbenchError {
        code: code.into(),
        message: message.into(),
        retryable,
        semantic_repair: None,
    }
}

fn semantic_metadata_invalid(
    rejected_response: &str,
    validation_failure: &str,
) -> Stage3KnowledgeWorkbenchError {
    Stage3KnowledgeWorkbenchError {
        code: "resource.stage3.semantic_metadata_invalid".to_owned(),
        message: "Workbench returned metadata that did not satisfy the task contract.".to_owned(),
        retryable: false,
        semantic_repair: Some(Stage3KnowledgeSemanticRepair {
            rejected_response: bounded_semantic_feedback(rejected_response, 8_192),
            validation_failure: bounded_semantic_feedback(validation_failure, 2_048),
        }),
    }
}

fn bounded_semantic_feedback(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let end = value
        .char_indices()
        .take_while(|(offset, character)| offset + character.len_utf8() <= max_bytes)
        .map(|(offset, character)| offset + character.len_utf8())
        .last()
        .unwrap_or(0);
    value[..end].to_owned()
}

fn attach_semantic_repair_feedback(
    context: &mut Value,
    repair: &Stage3KnowledgeSemanticRepair,
) -> Result<(), Stage3KnowledgeWorkbenchError> {
    context["repair_feedback"] = json!({
        "rejected_response": bounded_semantic_feedback(&repair.rejected_response, 8_192),
        "validation_failure": bounded_semantic_feedback(&repair.validation_failure, 2_048),
    });
    if encoded_json_len(context) > WORKBENCH_CONTEXT_BUDGET_BYTES {
        context["repair_feedback"]["rejected_response"] = Value::String(
            "Omitted to preserve the bounded context; use validation_failure.".to_owned(),
        );
    }
    if encoded_json_len(context) > WORKBENCH_CONTEXT_BUDGET_BYTES {
        context["repair_feedback"]["validation_failure"] =
            Value::String(bounded_semantic_feedback(&repair.validation_failure, 512));
    }
    if encoded_json_len(context) > WORKBENCH_CONTEXT_BUDGET_BYTES {
        return Err(workbench_error(
            "resource.stage3.semantic_repair_context_too_large",
            "The bounded correction context exceeds the Workbench input budget.",
            false,
        ));
    }
    Ok(())
}

fn map_knowledge_execution_error(
    error: Stage3KnowledgeExecutionError,
) -> Stage3KnowledgeWorkbenchError {
    workbench_error(error.code(), error.to_string(), true)
}

fn knowledge_cancelled_workbench_error() -> Stage3KnowledgeWorkbenchError {
    workbench_error(
        "resource.stage3.knowledge_cancelled",
        "Knowledge indexing was cancelled.",
        false,
    )
}

fn knowledge_paused_workbench_error() -> Stage3KnowledgeWorkbenchError {
    workbench_error(
        "resource.stage3.knowledge_paused",
        "Knowledge indexing paused before a new Workbench run was submitted.",
        true,
    )
}

fn knowledge_authority_lost_workbench_error() -> Stage3KnowledgeWorkbenchError {
    workbench_error(
        "resource.stage3.knowledge_authority_lost",
        "Knowledge worker lost its durable claim.",
        true,
    )
}

fn source_error(code: impl Into<String>) -> Stage3KnowledgeBatchSourceError {
    let code = code.into();
    Stage3KnowledgeBatchSourceError {
        message: code.clone(),
        code,
    }
}

fn ocr_unavailable() -> Stage3KnowledgeOcrError {
    Stage3KnowledgeOcrError {
        code: "resource.stage3.ocr_adapter_unavailable".to_owned(),
        message: "Stage 3 OCR adapter is unavailable.".to_owned(),
        retryable: true,
    }
}

fn knowledge_start_failure<T>(
    trace: yichen_contracts::TraceContext,
    command_id: String,
    error: Stage3KnowledgeIndexError,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    if error.code() == RESOURCE_DATABASE_INDEX_ADMISSION_BUSY_CODE {
        return failed(
            trace,
            command_id,
            error.code(),
            ErrorCategory::Conflict,
            Retryability::AfterCondition,
        );
    }
    let (category, retryability) = match error.kind() {
        Stage3KnowledgeIndexErrorKind::InvalidInput
        | Stage3KnowledgeIndexErrorKind::Unsupported => {
            (ErrorCategory::Validation, Retryability::Never)
        }
        Stage3KnowledgeIndexErrorKind::Workbench | Stage3KnowledgeIndexErrorKind::Ingest => (
            ErrorCategory::DependencyUnavailable,
            if error.retryable() {
                Retryability::AfterCondition
            } else {
                Retryability::Manual
            },
        ),
        Stage3KnowledgeIndexErrorKind::Integrity => (ErrorCategory::Integrity, Retryability::Never),
    };
    failed(trace, command_id, error.code(), category, retryability)
}

fn knowledge_execution_start_failure<T>(
    trace: yichen_contracts::TraceContext,
    command_id: String,
    error: Stage3KnowledgeExecutionError,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let (category, retryability) = match error.kind() {
        Stage3KnowledgeExecutionErrorKind::InvalidInput => {
            (ErrorCategory::Validation, Retryability::Never)
        }
        Stage3KnowledgeExecutionErrorKind::Conflict => {
            (ErrorCategory::Conflict, Retryability::AfterCondition)
        }
        Stage3KnowledgeExecutionErrorKind::NotFound => {
            (ErrorCategory::NotFound, Retryability::AfterCondition)
        }
        Stage3KnowledgeExecutionErrorKind::StorageUnavailable => (
            ErrorCategory::DependencyUnavailable,
            Retryability::AfterCondition,
        ),
        Stage3KnowledgeExecutionErrorKind::Integrity => {
            (ErrorCategory::Integrity, Retryability::Never)
        }
    };
    failed(trace, command_id, error.code(), category, retryability)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_test_directory(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "yichen-stage3-runtime-{label}-{}-{}",
            std::process::id(),
            ipc::random_hex(6).expect("temporary suffix")
        ));
        fs::create_dir(&path).expect("temporary directory");
        path
    }

    #[test]
    fn rendered_page_receipt_is_bound_to_actual_png_dimensions_size_and_digest() {
        let root = temporary_test_directory("render-receipt");
        let path = root.join("page.png");
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png.extend_from_slice(&2_u32.to_be_bytes());
        png.extend_from_slice(&3_u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        fs::write(&path, &png).expect("png fixture");
        let receipt = DocumentMaterialRenderPage {
            width: 2,
            height: 3,
            size_bytes: png.len() as u64,
            sha256: sha256_hex(&png),
        };
        assert_eq!(
            read_verified_rendered_page(&path, &receipt).expect("verified png"),
            png
        );
        let wrong_dimensions = DocumentMaterialRenderPage {
            width: 4,
            ..receipt.clone()
        };
        assert!(read_verified_rendered_page(&path, &wrong_dimensions).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn assembled_copy_read_is_bounded_and_receipt_verified() {
        let root = temporary_test_directory("assembled-copy");
        let path = root.join("copy.md");
        let bytes = "first\n\n第二页".as_bytes();
        fs::write(&path, bytes).expect("copy fixture");
        let assembled = OcrAssembledCopy {
            path,
            sha256: sha256_hex(bytes),
            size_bytes: bytes.len() as u64,
            char_count: "first\n\n第二页".chars().count() as u64,
        };
        assert_eq!(
            read_verified_assembled_copy(&assembled, 1024).expect("verified copy"),
            "first\n\n第二页"
        );
        assert!(read_verified_assembled_copy(&assembled, bytes.len() - 1).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn database_adapter_preserves_model_protocol_terminal_codes() {
        for code in [
            "llm.agent_progress_exhausted",
            "llm.protocol_corrections_exhausted",
            "llm.terminal_tool_required",
            "llm.tool_no_progress",
        ] {
            let error = json!({
                "code": code,
                "message": "provider text must not cross the adapter",
            });
            assert_eq!(
                stable_database_workbench_error_code(Some(&error)),
                Some(code),
                "{code}"
            );
        }
    }

    #[test]
    fn semantic_lanes_are_unique_across_more_than_one_hundred_natural_batches() {
        let slice = json!({"node_id":"node-a","body":"bounded evidence"});
        let lanes = (0_u64..128)
            .map(|batch_ordinal| {
                let batches = semantic_context_batches(
                    "knowledge.argumentative",
                    batch_ordinal,
                    0,
                    vec![slice.clone()],
                )
                .expect("bounded semantic batch");
                assert_eq!(batches.len(), 1);
                batches[0].lane.clone()
            })
            .collect::<BTreeSet<_>>();

        assert_eq!(lanes.len(), 128);
        assert!(lanes.contains("metadata-0000-0000"));
        assert!(lanes.contains("metadata-0127-0000"));
        assert_eq!(
            semantic_metadata_lane(10_000, 10_001, 0),
            "metadata-10000-10001",
            "minimum-width formatting must never truncate large ordinals"
        );
    }

    #[test]
    fn semantic_lanes_include_adapter_context_batches_without_context_overflow() {
        let body = "x".repeat(WORKBENCH_CONTEXT_BUDGET_BYTES / 2 + 1_024);
        let slices = vec![
            json!({"node_id":"node-a","body":body}),
            json!({"node_id":"node-b","body":body}),
        ];
        let batches = semantic_context_batches("knowledge.narrative", 37, 0, slices)
            .expect("each individual slice fits and the adapter splits the pair");

        assert_eq!(
            batches
                .iter()
                .map(|batch| batch.lane.as_str())
                .collect::<Vec<_>>(),
            vec!["metadata-0037-0000", "metadata-0037-0001"]
        );
        for batch in batches {
            assert!(
                serde_json::to_vec(&batch.context)
                    .expect("context JSON")
                    .len()
                    <= WORKBENCH_CONTEXT_BUDGET_BYTES
            );
            assert_eq!(
                batch.context["slices"]
                    .as_array()
                    .expect("semantic slices")
                    .len(),
                1
            );
        }
    }

    #[test]
    fn semantic_batch_reentry_replays_identical_lanes_and_contexts() {
        let slices = vec![
            json!({"node_id":"node-a","body":"first"}),
            json!({"node_id":"node-b","body":"second"}),
        ];
        let first = semantic_context_batches("knowledge.instructional", 9, 0, slices.clone())
            .expect("first admission");
        let replay = semantic_context_batches("knowledge.instructional", 9, 0, slices)
            .expect("retry admission");

        assert_eq!(first, replay);
        assert_eq!(first[0].lane, "metadata-0009-0000");
        assert_eq!(
            serde_json::to_vec(&first[0].context).expect("first context JSON"),
            serde_json::to_vec(&replay[0].context).expect("replay context JSON"),
            "a retry must preserve the bytes included in the Workbench request hash"
        );
    }

    #[test]
    fn semantic_repair_lane_is_stable_and_distinct_from_the_natural_batch() {
        let slices = vec![json!({"node_id":"node-missing","body":"bounded evidence"})];
        let natural = semantic_context_batches("knowledge.instructional", 4, 0, slices.clone())
            .expect("natural batch");
        let repair = semantic_context_batches("knowledge.instructional", 4, 1, slices.clone())
            .expect("repair batch");
        let replay = semantic_context_batches("knowledge.instructional", 4, 1, slices)
            .expect("repair replay");

        assert_eq!(natural[0].lane, "metadata-0004-0000");
        assert_eq!(repair[0].lane, "metadata-repair-0004-0000");
        assert_eq!(repair, replay);
        assert_eq!(natural[0].context, repair[0].context);
    }

    #[test]
    fn semantic_repair_reserves_room_for_actionable_feedback() {
        let repair_budget = WORKBENCH_CONTEXT_BUDGET_BYTES - SEMANTIC_REPAIR_CONTEXT_RESERVE_BYTES;
        let body = "x".repeat(repair_budget - 2_048);
        let mut batches = semantic_context_batches(
            "knowledge.instructional",
            4,
            1,
            vec![json!({"node_id":"node-missing","body":body})],
        )
        .expect("one large repair slice still fits its reserved budget");
        let batch = batches.first_mut().expect("repair batch");
        assert!(encoded_json_len(&batch.context) <= repair_budget);

        attach_semantic_repair_feedback(
            &mut batch.context,
            &Stage3KnowledgeSemanticRepair {
                rejected_response: "\"".repeat(8_192),
                validation_failure: "summary must be non-empty".repeat(80),
            },
        )
        .expect("feedback is bounded by omission before the Workbench boundary");
        assert!(encoded_json_len(&batch.context) <= WORKBENCH_CONTEXT_BUDGET_BYTES);
        assert!(
            batch.context["repair_feedback"]["validation_failure"]
                .as_str()
                .is_some_and(|value| value.contains("summary"))
        );
    }

    #[test]
    fn deterministic_formal_section_replay_accepts_only_the_same_ingest_identity() {
        let source = ResourceDatabaseSourceBinding {
            item_id: "item-replay".to_owned(),
            item_projection_sha256: "1".repeat(64),
            source_relative_ref: "paper.txt".to_owned(),
            source_sha256: "2".repeat(64),
        };
        let paths = database_index_relative_paths(
            &source.item_id,
            &source.source_sha256,
            "stage3-ingest-deterministic",
        )
        .expect("managed replay paths");
        let artifact = |relative_ref: String| yichen_contracts::ResourceDatabaseArtifactBinding {
            relative_ref,
            sha256: "3".repeat(64),
            size_bytes: 12,
        };
        let section = yichen_contracts::ResourceDatabaseIndexSection {
            schema_id: yichen_contracts::RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID.to_owned(),
            schema_version: yichen_contracts::RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION,
            publication_revision: 1,
            source: source.clone(),
            resource_copy: artifact(paths.resource_copy_relative_ref.clone()),
            database: artifact(paths.database_relative_ref.clone()),
            database_schema_version: yichen_contracts::RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION,
            classification_id: "knowledge.argumentative".to_owned(),
            entry_count: 128,
            indexed_at_unix_ms: 42,
            section_sha256: "4".repeat(64),
        };

        assert!(database_section_matches_deterministic_replay(
            &section,
            &source,
            &paths,
            "knowledge.argumentative",
            42,
        ));
        let other_paths = database_index_relative_paths(
            &source.item_id,
            &source.source_sha256,
            "stage3-ingest-other-generation",
        )
        .expect("other managed paths");
        assert!(!database_section_matches_deterministic_replay(
            &section,
            &source,
            &other_paths,
            "knowledge.argumentative",
            42,
        ));
        assert!(!database_section_matches_deterministic_replay(
            &section,
            &source,
            &paths,
            "knowledge.narrative",
            42,
        ));
    }

    #[test]
    fn commit_boundary_wait_heartbeats_and_stops_on_cancel() {
        let lock = Mutex::new(());
        let _held = lock.lock().expect("hold commit boundary");
        let mut heartbeats = 0_u32;
        let result = acquire_commit_boundary_with_control(
            &lock,
            Instant::now() + Duration::from_secs(1),
            Duration::from_millis(1),
            || {
                heartbeats += 1;
                if heartbeats >= 2 {
                    Stage3KnowledgeControlGate::Cancel
                } else {
                    Stage3KnowledgeControlGate::Continue
                }
            },
        );
        assert!(matches!(
            result,
            Err(CommitBoundaryWaitError::Interrupted(
                Stage3KnowledgeControlGate::Cancel
            ))
        ));
        assert_eq!(heartbeats, 2);
    }

    #[test]
    fn workbench_json_accepts_fences_and_rejects_missing_or_ambiguous_values() {
        let object: Value = parse_unique_workbench_json(
            "```json\n{\"plan\":{\"delimiter\":\"} inside string\"}}\n```",
            WorkbenchJsonShape::Object,
        )
        .expect("one fenced object");
        assert_eq!(object["plan"]["delimiter"], "} inside string");

        let array: Vec<Value> = parse_unique_workbench_json(
            "Result:\n```json\n[{\"node_id\":\"node-a\"}]\n```\nDone.",
            WorkbenchJsonShape::Array,
        )
        .expect("one fenced array");
        assert_eq!(array.len(), 1);

        for text in [
            "The model returned prose without structured output.",
            "{\"first\":1}\n{\"second\":2}",
            "[{\"nested\":true}]",
            "```json\n{\"unclosed\":true\n```",
        ] {
            assert!(
                parse_unique_workbench_json::<Value>(text, WorkbenchJsonShape::Object).is_err(),
                "object output must reject {text:?}"
            );
        }
        assert!(
            parse_unique_workbench_json::<Vec<Value>>(
                "[{\"first\":1}] [{\"second\":2}]",
                WorkbenchJsonShape::Array,
            )
            .is_err()
        );
    }

    #[test]
    fn material_subprocesses_poll_the_durable_stage3_control_gate() {
        let source = include_str!("resource_stage3_knowledge_runtime.rs");
        assert!(source.contains(".probe_controlled("));
        assert!(source.contains(".extract_controlled("));
        assert!(source.contains(".render_page_controlled("));
        assert!(source.contains("ensure_control().map_err(|error| error.code)"));
    }

    #[test]
    fn source_commit_lock_is_scoped_to_one_source() {
        let first = source_commit_lock("local:resource:1:item:a");
        let same = source_commit_lock("local:resource:1:item:a");
        let other = source_commit_lock("local:resource:1:item:b");
        assert!(Arc::ptr_eq(&first, &same));
        assert!(!Arc::ptr_eq(&first, &other));
    }

    #[test]
    fn owner_pump_empty_claim_consumes_pending_wake_before_cleanup() {
        let key = (
            "owner-pump-wake-test".to_owned(),
            "workspace-pump-wake-test".to_owned(),
            "runtime-pump-wake-test".to_owned(),
        );
        let _ = consume_or_remove_knowledge_owner_pump(&key);

        assert!(register_or_wake_knowledge_owner_pump(&key).expect("register pump"));
        assert!(!register_or_wake_knowledge_owner_pump(&key).expect("record wake"));
        {
            let pumps = KNOWLEDGE_OWNER_PUMPS
                .get()
                .expect("pump registry initialized");
            let active = pumps.lock().expect("pump registry lock");
            assert_eq!(
                active.get(&key),
                Some(&KnowledgeOwnerPumpState {
                    pending_wake: true,
                    wake_epoch: 1,
                })
            );
        }

        assert!(consume_or_remove_knowledge_owner_pump(&key));
        {
            let pumps = KNOWLEDGE_OWNER_PUMPS
                .get()
                .expect("pump registry initialized");
            let active = pumps.lock().expect("pump registry lock");
            assert_eq!(
                active.get(&key),
                Some(&KnowledgeOwnerPumpState {
                    pending_wake: false,
                    wake_epoch: 1,
                })
            );
        }

        assert!(!consume_or_remove_knowledge_owner_pump(&key));
        assert!(register_or_wake_knowledge_owner_pump(&key).expect("late schedule starts pump"));
        assert!(!consume_or_remove_knowledge_owner_pump(&key));
    }

    #[test]
    fn failed_owner_spawn_with_concurrent_wake_can_register_a_replacement() {
        let key = (
            "owner-pump-spawn-failure-test".to_owned(),
            "workspace-pump-spawn-failure-test".to_owned(),
            "runtime-pump-spawn-failure-test".to_owned(),
        );
        let _ = consume_or_remove_knowledge_owner_pump(&key);

        // First scheduler owns the registration; the concurrent scheduler only
        // records a wake.  A failed spawn must retire both observations so a
        // replacement scheduler can become the owner instead of being treated
        // as a duplicate forever.
        assert!(register_or_wake_knowledge_owner_pump(&key).expect("register pump"));
        assert!(!register_or_wake_knowledge_owner_pump(&key).expect("record concurrent wake"));
        assert!(retire_failed_knowledge_owner_pump(&key));
        assert!(register_or_wake_knowledge_owner_pump(&key).expect("register replacement"));
        assert!(!retire_failed_knowledge_owner_pump(&key));
        assert!(!consume_or_remove_knowledge_owner_pump(&key));
    }

    #[test]
    fn owner_pump_waits_for_durable_retry_without_reexecuting_every_poll() {
        let source = include_str!("resource_stage3_knowledge_runtime.rs");
        let pump = source
            .split("fn run_stage3_knowledge_owner_pump")
            .nth(1)
            .expect("owner pump")
            .split("fn resolve_and_bind_pending_database_routes")
            .next()
            .expect("owner pump boundary");
        assert!(pump.contains("next_stage3_knowledge_retry_at_unix_ms"));
        assert!(pump.contains("saturating_sub(retry_now)"));
        let repair = pump
            .find("reconcile_terminal_stage3_knowledge_batches")
            .expect("stale terminal batch repair");
        let retry_wake = pump
            .find("next_stage3_knowledge_retry_at_unix_ms")
            .expect("durable retry wake");
        assert!(repair < retry_wake);
        let retry = pump
            .split("Err(error) if error.retryable()")
            .nth(1)
            .expect("retryable target branch");
        assert!(retry.contains("release_stage3_knowledge_claim_for_retry"));
        assert!(!retry.contains("thread::sleep(WORKBENCH_POLL_INTERVAL)"));
    }

    #[test]
    fn owner_pump_attempts_deferred_route_resolution_once_per_schedule() {
        let source = include_str!("resource_stage3_knowledge_runtime.rs");
        let pump = source
            .split("fn run_stage3_knowledge_owner_pump")
            .nth(1)
            .expect("owner pump")
            .split("fn resolve_and_bind_pending_database_routes")
            .next()
            .expect("owner pump boundary");
        assert!(pump.contains("|| !resolve_and_bind_pending_database_routes"));
        assert!(pump.contains("return;"));
        assert!(!pump.contains("thread::sleep(Duration::from_secs(1))"));

        let resolver = source
            .split("fn resolve_and_bind_pending_database_routes")
            .nth(1)
            .expect("route resolver")
            .split("fn resolve_claim_execution_target")
            .next()
            .expect("route resolver boundary");
        assert!(resolver.contains("Err(error) if error.retryable => false"));
        assert!(resolver.contains("fail_pending_stage3_knowledge_routes"));
        assert!(resolver.contains(".is_ok()"));
    }

    #[test]
    fn database_task_freezes_the_selected_item_classification() {
        let result = ResourceStage3KnowledgeBatchStartResult {
            batch_id: "stage3-batch-freeze".to_owned(),
            reindex: false,
            packages: vec![
                yichen_contracts::ResourceStage3KnowledgeBatchPackageResult {
                    selection: ResourceStage3KnowledgeBatchSelection::Local {
                        entry_id: "entry-a".to_owned(),
                        selected_item_ids: Some(vec!["item-a".to_owned()]),
                    },
                    targets: vec![yichen_contracts::ResourceStage3KnowledgeBatchTarget {
                        source_key: "local:resource:1:item:item-a".to_owned(),
                        source_revision: "credential-item-revision-a".to_owned(),
                        identity: ResourceStage3KnowledgeBatchTargetIdentity::Local {
                            item_id: Some("item-a".to_owned()),
                        },
                        file_name: "item-a.txt".to_owned(),
                        disposition:
                            yichen_contracts::ResourceStage3KnowledgeTargetDisposition::Queued,
                        reason_code: None,
                    }],
                    queued_count: 1,
                },
            ],
        };
        let mut bindings = BTreeMap::from([(
            ("entry-a".to_owned(), "item-a".to_owned()),
            "database-slice-a".to_owned(),
        )]);
        let active = BTreeSet::from(["database-slice-a".to_owned()]);
        let frozen = freeze_stage3_knowledge_slice_bindings_from_map(&bindings, &active, &result)
            .expect("selected classification freezes");
        bindings.insert(
            ("entry-a".to_owned(), "item-a".to_owned()),
            "database-slice-b".to_owned(),
        );
        assert_eq!(
            frozen
                .get(&("entry-a".to_owned(), "item-a".to_owned()))
                .map(String::as_str),
            Some("database-slice-a")
        );
    }

    #[test]
    fn database_batch_rejects_a_queued_item_without_an_active_slice_classification() {
        let result = ResourceStage3KnowledgeBatchStartResult {
            batch_id: "stage3-batch-missing-classification".to_owned(),
            reindex: false,
            packages: vec![
                yichen_contracts::ResourceStage3KnowledgeBatchPackageResult {
                    selection: ResourceStage3KnowledgeBatchSelection::Local {
                        entry_id: "entry-a".to_owned(),
                        selected_item_ids: Some(vec!["item-a".to_owned()]),
                    },
                    targets: vec![yichen_contracts::ResourceStage3KnowledgeBatchTarget {
                        source_key: "local:resource:1:item:item-a".to_owned(),
                        source_revision: "credential-item-revision-a".to_owned(),
                        identity: ResourceStage3KnowledgeBatchTargetIdentity::Local {
                            item_id: Some("item-a".to_owned()),
                        },
                        file_name: "item-a.txt".to_owned(),
                        disposition:
                            yichen_contracts::ResourceStage3KnowledgeTargetDisposition::Queued,
                        reason_code: None,
                    }],
                    queued_count: 1,
                },
            ],
        };

        let active = BTreeSet::from(["database-slice-active".to_owned()]);
        for bindings in [
            BTreeMap::new(),
            BTreeMap::from([(
                ("entry-a".to_owned(), "item-a".to_owned()),
                "database-slice-deleted".to_owned(),
            )]),
        ] {
            assert_eq!(
                freeze_stage3_knowledge_slice_bindings_from_map(&bindings, &active, &result),
                Err("resource.database_index.slice_classification_missing")
            );
        }
    }

    #[test]
    fn ocr_continuation_uses_the_last_forty_unicode_characters() {
        let text = format!("prefix-{}", "界".repeat(45));
        assert_eq!(trailing_unicode_chars(&text, 40), Some("界".repeat(40)));
        assert_eq!(trailing_unicode_chars("", 40), None);
    }

    #[test]
    fn desktop_ocr_control_maps_cancel_pause_and_authority_to_stable_outcomes() {
        assert_eq!(
            desktop_ocr_cancellation_state(Stage3KnowledgeControlGate::Cancel),
            Stage3OcrCancellationState::Cancel
        );
        let cancelled = desktop_ocr_control_error(Stage3KnowledgeControlGate::Cancel)
            .expect("cancel must stop OCR");
        assert_eq!(cancelled.code, "resource.stage3.knowledge_cancelled");
        assert!(!cancelled.retryable);

        let paused = desktop_ocr_control_error(Stage3KnowledgeControlGate::Pause)
            .expect("pause must stop at an OCR page boundary");
        assert_eq!(paused.code, "resource.stage3.knowledge_paused");
        assert!(paused.retryable);

        assert_eq!(
            desktop_ocr_cancellation_state(Stage3KnowledgeControlGate::AuthorityLost),
            Stage3OcrCancellationState::AuthorityLost
        );
        let authority_lost = desktop_ocr_control_error(Stage3KnowledgeControlGate::AuthorityLost)
            .expect("lost claim must stop OCR safely");
        assert_eq!(
            authority_lost.code,
            "resource.stage3.knowledge_authority_lost"
        );
        assert!(authority_lost.retryable);
        assert!(desktop_ocr_control_error(Stage3KnowledgeControlGate::Continue).is_none());
    }

    #[test]
    fn target_execution_preserves_typed_ocr_retryability() {
        let preparing = TargetExecutionError::from(Stage3KnowledgeOcrError {
            code: "resource.stage3.ocr.workbench_unavailable".to_owned(),
            message: "Workbench model preparation is still running.".to_owned(),
            retryable: true,
        });
        assert_eq!(
            preparing.code(),
            "resource.stage3.ocr.workbench_unavailable"
        );
        assert!(preparing.retryable());

        let permanent = TargetExecutionError::from(Stage3KnowledgeOcrError {
            code: "resource.stage3.ocr.workbench_failed".to_owned(),
            message: "The packaged OCR dependency is invalid.".to_owned(),
            retryable: false,
        });
        assert_eq!(permanent.code(), "resource.stage3.ocr.workbench_failed");
        assert!(!permanent.retryable());
    }

    #[test]
    fn concurrent_completion_cannot_turn_normal_index_into_reindex() {
        let completed = || ResourceDatabaseCompletionInspection::Completed {
            section: yichen_contracts::ResourceDatabaseIndexSection {
                schema_id: "yichen.resource.database-index.v1".to_owned(),
                schema_version: 1,
                publication_revision: 1,
                source: ResourceDatabaseSourceBinding {
                    item_id: "item-a".to_owned(),
                    item_projection_sha256: "a".repeat(64),
                    source_relative_ref: "item-a.txt".to_owned(),
                    source_sha256: "b".repeat(64),
                },
                resource_copy: yichen_contracts::ResourceDatabaseArtifactBinding {
                    relative_ref: "易辰数据/资源副本/item-a.txt".to_owned(),
                    sha256: "c".repeat(64),
                    size_bytes: 1,
                },
                database: yichen_contracts::ResourceDatabaseArtifactBinding {
                    relative_ref: "易辰数据/数据库/item-a.json".to_owned(),
                    sha256: "d".repeat(64),
                    size_bytes: 1,
                },
                database_schema_version: 1,
                classification_id: "database-slice-a".to_owned(),
                entry_count: 1,
                indexed_at_unix_ms: 1,
                section_sha256: "e".repeat(64),
            },
        };
        let normal_error = previous_database_section_fence(completed(), false)
            .expect_err("normal indexing must reject a concurrently completed item");
        assert_eq!(
            normal_error.code(),
            "resource.database_index.already_completed"
        );
        assert_eq!(
            previous_database_section_fence(completed(), true)
                .expect("explicit reindex carries the previous publication fence"),
            Some("e".repeat(64))
        );
    }

    #[test]
    fn pattern_evidence_exposes_complete_line_range_bounds() {
        let evidence = pattern_evidence("第一行\n第二行\n第三行");
        assert_eq!(evidence["line_count"], 3);
        assert_eq!(evidence["total_bytes"], "第一行\n第二行\n第三行".len());
    }

    #[test]
    fn slicing_contract_offers_general_strategies_with_complete_tagged_shapes() {
        let classifications = yichen_resource::stage3::builtin_stage3_slice_classifications();
        let contract = slice_tool_parameter_contract(&classifications);
        let strategies = contract["strategy_choices"]
            .as_array()
            .expect("strategy choices");
        assert_eq!(strategies.len(), 5);
        assert!(
            strategies[0]["shape"]["classification_id"]
                .as_str()
                .is_some_and(|value| value.contains("copy an exact active classification_id"))
        );
        assert_eq!(
            strategies[1]["shape"]["plan"]["heading_rules"][0]["matcher"]["kind"],
            "decimal_outline"
        );
        assert!(
            contract["global_invariants"]
                .as_array()
                .expect("invariants")
                .iter()
                .any(|rule| rule
                    .as_str()
                    .is_some_and(|rule| rule.contains("non-overlapping")))
        );
    }

    #[test]
    fn maximum_classification_catalog_and_large_evidence_keep_repair_budget() {
        let builtins = yichen_resource::stage3::builtin_stage3_slice_classifications();
        let classifications = (0..yichen_contracts::RESOURCE_STAGE3_SLICE_MAX_CLASSIFICATIONS)
            .map(|index| {
                let mut definition = builtins[index % builtins.len()].clone();
                definition.classification_id = format!("knowledge.generated_{index}");
                definition
            })
            .collect::<Vec<_>>();
        let text = "1 Heading\nA representative paragraph for structural evidence.\n".repeat(6_000);
        let (context, complete) = bounded_pattern_context(&classifications, &text)
            .expect("maximum catalog receives bounded sampled evidence");
        assert!(!complete);
        assert!(encoded_json_len(&context) <= PATTERN_PRIMARY_CONTEXT_BUDGET_BYTES);
        assert_eq!(
            context["tool_parameter_contract"]["strategy_choices"]
                .as_array()
                .expect("deduplicated strategies")
                .len(),
            5
        );
        let repaired = pattern_repair_context(
            context,
            &"rejected".repeat(4_096),
            &"range invariant failure ".repeat(128),
        )
        .expect("reserved primary budget guarantees a repair context");
        assert!(encoded_json_len(&repaired) <= WORKBENCH_CONTEXT_BUDGET_BYTES);
    }

    #[test]
    fn pattern_plan_accepts_paragraph_strategy_for_sampled_argument_text() {
        let classifications = yichen_resource::stage3::builtin_stage3_slice_classifications();
        let output = r#"{
            "classification_id":"knowledge.argumentative",
            "plan":{"tool":"argument_outline","heading_rules":[],"boundaries":{"kind":"paragraphs"}}
        }"#;
        let plan = parse_and_validate_pattern_plan(output, &classifications, 9_000, false)
            .expect("paragraph strategy does not require complete source evidence");
        assert!(matches!(
            plan.plan,
            ResourceStage3SliceToolPlanKind::ArgumentOutline(_)
        ));
    }

    #[test]
    fn pattern_plan_accepts_contiguous_ranges_but_rejects_overlap_gap_and_sampling() {
        let classifications = yichen_resource::stage3::builtin_stage3_slice_classifications();
        let valid = r#"{
            "classification_id":"knowledge.instructional",
            "plan":{"tool":"instructional_units","heading_rules":[],"boundaries":{"kind":"line_ranges","ranges":[
                {"start_line":1,"end_line":2,"node_kind":"functional_unit","title":"暂无"},
                {"start_line":3,"end_line":4,"node_kind":"procedure_unit","title":"Steps"}
            ]}}
        }"#;
        parse_and_validate_pattern_plan(valid, &classifications, 4, true)
            .expect("the model-facing title sentinel lowers before typed validation");
        parse_and_validate_pattern_plan(
            &valid.replace("\"暂无\"", "null"),
            &classifications,
            4,
            true,
        )
        .expect("legacy JSON-null title remains readable");
        let overlap = valid.replace("\"start_line\":3", "\"start_line\":2");
        let error = parse_and_validate_pattern_plan(&overlap, &classifications, 4, true)
            .expect_err("overlap must be rejected before deterministic slicing");
        assert!(error.contains("must be 3"));
        let gap = valid.replace("\"start_line\":3", "\"start_line\":4");
        assert!(
            parse_and_validate_pattern_plan(&gap, &classifications, 4, true).is_err(),
            "gap must be rejected"
        );
        let sampled_error = parse_and_validate_pattern_plan(valid, &classifications, 4, false)
            .expect_err("sampled evidence cannot support exhaustive line ranges");
        assert!(sampled_error.contains("complete is true"));
    }

    #[test]
    fn pattern_plan_rejects_string_matcher_before_slicing() {
        let classifications = yichen_resource::stage3::builtin_stage3_slice_classifications();
        let output = r#"{
            "classification_id":"knowledge.instructional",
            "plan":{"tool":"instructional_units","heading_rules":[{
                "rule_id":"outline","node_kind":"section","hierarchy_depth":1,
                "max_title_chars":120,"matcher":"decimal_outline"
            }],"boundaries":{"kind":"headings"}}
        }"#;
        let error = parse_and_validate_pattern_plan(output, &classifications, 10, true)
            .expect_err("tagged matcher object is mandatory");
        assert!(error.contains("typed plan contract rejected"));
    }

    #[test]
    fn knowledge_single_response_requires_the_frozen_exact_route_and_no_tools() {
        let route = LlmToolboxRoute {
            channel_id: "channel-1".to_owned(),
            model_id: "model-1".to_owned(),
            definition_fingerprint: "a".repeat(64),
        };
        let mut request = LlmWorkbenchRunSubmitRequest {
            schema_version: LLM_WORKBENCH_RUN_SCHEMA_VERSION.to_owned(),
            run_id: "stage3-knowledge-test-run".to_owned(),
            goal: "Return one typed response.".to_owned(),
            execution_profile: Some(LlmWorkbenchRunExecutionProfile::SingleResponse),
            context: Some(Value::String("bounded context".to_owned())),
            task_files: Vec::new(),
            asset_bindings: Vec::new(),
            channel_id: Some(route.channel_id.clone()),
            model_id: Some(route.model_id.clone()),
            definition_fingerprint: Some(route.definition_fingerprint.clone()),
            required_capabilities: Vec::new(),
            parameters: json!({
                "max_output_tokens": 512,
                "features": {"thinking": false},
            }),
            tool_packages: Vec::new(),
        };
        validate_stage3_knowledge_single_response_request(&request, &route)
            .expect("exact route request");

        request.model_id = None;
        assert!(validate_stage3_knowledge_single_response_request(&request, &route).is_err());
        request.model_id = Some(route.model_id.clone());
        request
            .required_capabilities
            .push("resource_stage3_knowledge".to_owned());
        assert!(validate_stage3_knowledge_single_response_request(&request, &route).is_err());
        assert_eq!(
            stage3_knowledge_run_origin()["source_id"],
            KNOWLEDGE_ORIGIN_ID
        );
    }

    #[test]
    fn command_replay_and_planning_precede_new_admission_without_pre_admission_fence_resolution() {
        let source = include_str!("resource_stage3_knowledge_runtime.rs");
        let start = source
            .split("pub async fn resource_manager_stage3_knowledge_batch_start")
            .nth(1)
            .expect("start command source");
        let replay = start
            .find("load_stage3_knowledge_admission")
            .expect("command replay");
        let planning = start
            .find("Stage3KnowledgeBatchPlanner::new")
            .expect("new planning");
        let slice_classification_gate = start
            .find("freeze_stage3_knowledge_slice_bindings")
            .expect("slice classification gate");
        let admission = start
            .find("admit_stage3_knowledge_batch")
            .expect("durable admission");
        assert!(start.find("verify_planned_package_source_fences").is_none());
        assert!(replay < planning);
        assert!(planning < slice_classification_gate);
        assert!(slice_classification_gate < admission);
        assert!(start[..admission].find("route_catalog_for_actor").is_none());
    }

    #[test]
    fn persisted_database_batch_returns_without_waiting_for_the_scheduler() {
        let source = include_str!("resource_stage3_knowledge_runtime.rs");
        let command = source
            .split("pub async fn resource_manager_stage3_knowledge_batch_start")
            .nth(1)
            .expect("start command")
            .split("fn dispatch_stage3_knowledge_resumable_pump")
            .next()
            .expect("start command boundary");
        let dispatcher = source
            .split("fn dispatch_stage3_knowledge_resumable_pump")
            .nth(1)
            .expect("scheduler dispatcher")
            .split("pub(crate) fn schedule_stage3_knowledge_resumable_pump")
            .next()
            .expect("scheduler dispatcher boundary");
        let durable_admission = command
            .split("let admitted =")
            .nth(1)
            .expect("durable admission")
            .split("let admission =")
            .next()
            .expect("durable admission boundary");

        assert!(command.contains("admit_stage3_knowledge_batch"));
        assert!(command.contains("dispatch_stage3_knowledge_resumable_pump"));
        assert!(command.contains("authenticated_resource_store_if_ready"));
        assert!(!command.contains("authenticated_resource_store(&app"));
        assert!(!command.contains("schedule_stage3_knowledge_resumable_pump("));
        assert_eq!(command.matches("tokio::time::timeout(").count(), 3);
        assert!(!durable_admission.contains("tokio::time::timeout("));
        assert!(dispatcher.contains("spawn_blocking"));
        assert!(!dispatcher.contains(".await"));
    }

    #[test]
    fn database_admission_busy_is_retryable_at_each_runtime_gate_boundary() {
        let source = include_str!("resource_stage3_knowledge_runtime.rs");
        let bindings = source
            .split("fn freeze_stage3_knowledge_slice_bindings")
            .nth(1)
            .expect("slice binding gate")
            .split("fn freeze_stage3_knowledge_slice_bindings_from_map")
            .next()
            .expect("slice binding gate boundary");
        let start = source
            .split("pub async fn resource_manager_stage3_knowledge_batch_start")
            .nth(1)
            .expect("database start command")
            .split("fn dispatch_stage3_knowledge_resumable_pump")
            .next()
            .expect("database start command boundary");
        let planning_failure = source
            .split("fn knowledge_start_failure")
            .nth(1)
            .expect("planning failure mapper")
            .split("fn knowledge_execution_start_failure")
            .next()
            .expect("planning failure mapper boundary");

        assert!(bindings.contains("list_stage3_slice_classification_bindings_for_admission"));
        assert!(bindings.contains("active_slice_classification_ids_for_admission"));
        assert!(start.contains("RESOURCE_DATABASE_INDEX_ADMISSION_BUSY_CODE"));
        assert!(start.contains("ErrorCategory::Conflict"));
        assert!(planning_failure.contains("RESOURCE_DATABASE_INDEX_ADMISSION_BUSY_CODE"));
        assert!(planning_failure.contains("Retryability::AfterCondition"));
    }

    #[test]
    fn missing_slice_classification_builds_a_valid_public_error_envelope() {
        let code = "resource.database_index.slice_classification_missing";
        let envelope = yichen_contracts::ErrorEnvelope::new(
            code,
            ErrorCategory::Validation,
            format!("error.{code}"),
            Retryability::Manual,
            yichen_contracts::ErrorSeverity::Warning,
            "a".repeat(32),
        );
        assert!(envelope.is_ok());

        let source = include_str!("resource_stage3_knowledge_runtime.rs");
        let gate = source
            .split("Product gate: every selected local resource item")
            .nth(1)
            .expect("slice classification gate")
            .split("let admission_store")
            .next()
            .expect("slice classification gate boundary");
        assert!(gate.contains("ErrorCategory::Validation, Retryability::Manual"));
    }

    #[test]
    fn stage3_cancel_terminalizes_local_work_without_waiting_for_the_provider() {
        let source = include_str!("resource_stage3_knowledge_runtime.rs");
        let runtime_source = source.split("#[cfg(test)]").next().expect("runtime source");
        assert!(!runtime_source.contains("cancel_run_for_actor("));
        assert!(!runtime_source.contains(".get_run_for_actor("));
        assert!(runtime_source.contains(".get_run_for_actor_until("));
        assert!(runtime_source.contains("Stage3KnowledgeBindingState::CancelRequested"));
        let single_response = runtime_source
            .split("fn run_single_response")
            .nth(1)
            .expect("single-response runner")
            .split("fn control_gate")
            .next()
            .expect("single-response boundary");
        let ensure = single_response
            .find("ensure_stage3_knowledge_binding")
            .expect("durable binding ensure");
        let control = single_response
            .find("match self.control_gate()?")
            .expect("post-ensure control fence");
        let succeeded = single_response
            .find("binding.state == Stage3KnowledgeBindingState::Succeeded")
            .expect("recovered success reuse");
        assert!(ensure < control && control < succeeded);
        let pump = runtime_source
            .split("fn run_stage3_knowledge_owner_pump")
            .nth(1)
            .expect("owner pump")
            .split("fn resolve_and_bind_pending_database_routes")
            .next()
            .expect("owner pump boundary");
        let cancel = pump
            .split("if gate == Stage3KnowledgeControlGate::Cancel")
            .nth(1)
            .expect("cancel gate");
        assert!(cancel.contains("cancel_stage3_knowledge_claim"));
        assert!(!cancel.contains("knowledge_cancel_pending"));
        let reconciliation = runtime_source
            .split("fn reconcile_and_cancel_stage3_knowledge_claim")
            .nth(1)
            .expect("publication reconciliation")
            .split("fn execute_target")
            .next()
            .expect("read-only cancellation boundary");
        assert!(reconciliation.contains("committed_database_replay("));
        assert!(reconciliation.contains("deterministic_stage3_ingest_identity(claim)"));
        assert!(reconciliation.contains("Stage3KnowledgeCancelEvidence::Published"));
        assert!(!reconciliation.contains("execute_target("));
        assert!(!reconciliation.contains("workbench"));
    }
}
