use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use yichen_contracts::{
    ErrorEnvelope, LlmToolboxJobRef, LlmToolboxOperation, LlmToolboxPollResult,
    LlmToolboxPollState, LlmToolboxReleaseSessionRequest, LlmToolboxReleaseSessionResult,
    LlmToolboxRoute, LlmToolboxRouteCatalogRequest, LlmToolboxRouteRequest, LlmToolboxSubmission,
    LlmToolboxSubmitRequest, LlmWebSearchProvider, LlmWebSearchRequest, LlmWebSearchResult,
    RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID, RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
    RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS, RESOURCE_MANAGER_MAX_ITEM_SUMMARY,
    RESOURCE_MANAGER_MAX_KEYWORDS, ResourceIndexBatchEngineSelector,
    ResourceIndexBoundaryReviewEntry, ResourceIndexCustomFieldDefinition,
    ResourceIndexCustomFieldFormat, ResourceIndexDocument, ResourceIndexExecutionBinding,
    ResourceIndexExecutionRouteState, ResourceIndexExecutionSnapshot, ResourceIndexFactSnapshot,
    ResourceIndexFactsReceipt, ResourceIndexFieldValue as ResourceStage1FieldValue,
    ResourceIndexFieldValueStatus as ResourceStage1FieldValueStatus,
    ResourceIndexPipelineBatchSnapshot, ResourceIndexReviewSearchDiagnostic,
    ResourceIndexReviewSearchDiagnostics, ResourceIndexReviewSearchKind,
    ResourceIndexReviewSearchOutcome, ResourceIndexReviewSearchQueryOrigin,
    ResourceIndexReviewSearchRelevanceMode, ResourceIndexReviewSearchResultDisposition,
    ResourceIndexReviewSearchResultSummary, ResourceIndexSourceSnapshot,
    ResourceIndexStageExecutionMode, ResourceIndexStageReceiptStatus,
    ResourceManagerExternalReference, ResourceManagerIndexCommitGateDisposition,
    ResourceManagerIndexControlState, ResourceManagerIndexFactReviewRerun,
    ResourceManagerIndexLlmInvocation, ResourceManagerIndexLlmInvocationPhase,
    ResourceManagerItemLlmSemantics, ResourceManagerItemSummary,
    ResourceManagerPackageLlmSemantics, ResourceManagerPackageScriptFacts,
    ResourceManagerResourceInfo, ResourceManagerResourceItem, ResourceManagerSemanticProvenance,
    ResourceManagerStage1DirectTargetPlan, ResourceStage1ReviewAtomicity, ResourceStage1Session,
    ResourceStage1SessionStage, ResourceStage1SessionStatus, Retryability,
    SIDECAR_MAX_RETRY_AFTER_MS, SafeValue, TraceContext,
    resource_stage1_direct_prompt_catalog_sha256,
};
#[cfg(test)]
use yichen_contracts::{
    LlmWebSearchSafeSearch, RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES,
    RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES, RESOURCE_INDEX_ARTIFACT_MAX_COUNT,
    RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
    RESOURCE_INDEX_EXECUTION_PIPELINE_ID, ResourceIndexArtifactKind, ResourceIndexArtifactOrigin,
    ResourceIndexDocumentProvenance, ResourceIndexModelBindingIntent,
    ResourceIndexPipelineCategory, ResourceIndexPipelineCompiledField,
    ResourceIndexPipelineCompiledPlan, ResourceIndexPipelineCompiledStep,
    ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineFieldCardinality,
    ResourceIndexPipelineFieldContract, ResourceIndexPipelineFieldProducer,
    ResourceIndexPipelineFieldScope, ResourceIndexPipelineFieldValueType,
    ResourceIndexPipelineNodeKind, ResourceIndexPipelineRole, ResourceIndexPipelineUnknownPolicy,
    ResourceIndexStageReceipts, ResourceIndexStageState, ResourceManagerIndexBatch,
    validate_resource_index_custom_values,
};
#[cfg(test)]
use yichen_resource::fact_stage::compile_resource_fact_field_contracts;
use yichen_resource::fact_stage::{
    RESOURCE_FACT_STAGE_DIRECT_CHILD_NAME_SAMPLE, RESOURCE_FACT_STAGE_MAX_CANDIDATE_NAMES,
    RESOURCE_FACT_STAGE_MAX_PACKAGE_REFERENCE_ITEMS, ResourceFactClassificationOption,
    ResourceFactFieldContract, ResourceFactFieldScope, ResourceFactMechanicalInput,
    ResourceFactMechanicalItemInput, ResourceFactPackageReferenceItem,
    ResourceFactPackageReferenceTrust, compile_resource_fact_field_contracts_for_prompt_catalog,
};
use yichen_resource::resource_boundary_index::{
    ResourceBoundaryIndexProjection,
    initialize_resource_boundary_checkpoint_with_ignored_root_entry_names,
    scan_resource_boundary_stage1_snapshot, scan_resource_boundary_with_ignored_root_entry_names,
    verify_resource_boundary_fences,
};
use yichen_resource::stage1_direct::{
    RESOURCE_STAGE1_DIRECT_ENGINE_ID, stage1_direct_custom_field_contracts,
    stage1_direct_frozen_session_policy, stage1_direct_pipeline_field_catalog,
};
use yichen_resource::staged_execution_envelope::{
    RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION, ResourceStagedBoundaryApplyDisposition,
    ResourceStagedBoundaryInvocationState, ResourceStagedExecutionBinding,
    ResourceStagedExecutionCredentialBinding, ResourceStagedExecutionEnvelope,
    ResourceStagedExecutionPhase, ResourceStagedExecutionRootBinding, ResourceStagedFactUnitPlan,
    ResourceStagedFactUnitPlanEntry, advance_resource_staged_execution_to_next_fact_unit,
    advance_resource_staged_execution_to_next_fact_unit_v4, apply_resource_staged_boundary_output,
    build_resource_staged_fact_unit_plan, build_resource_staged_targeted_fact_unit_plan,
    classify_resource_staged_boundary_invocation, complete_resource_staged_boundary_review_ready,
    complete_resource_staged_execution_review_ready,
    complete_resource_staged_execution_review_ready_v4, decode_resource_staged_execution_envelope,
    encode_resource_staged_execution_envelope, initialize_resource_staged_execution_envelope,
    inspect_resource_staged_execution_fact_research_checkpoint_header,
    prepare_next_resource_staged_boundary_request,
    transition_resource_staged_execution_to_fact_units_v4,
    transition_resource_staged_execution_to_facts, update_resource_staged_fact_unit_checkpoint,
    update_resource_staged_fact_unit_v4_checkpoint, update_resource_staged_facts_checkpoint,
    validate_resource_staged_boundary_invocation, validate_resource_staged_execution_binding,
    validate_resource_staged_execution_prompt_catalog,
};
#[cfg(test)]
use yichen_resource::staged_execution_envelope::{
    transition_resource_staged_execution_to_pipeline, update_resource_staged_pipeline_checkpoint,
    validate_resource_staged_pipeline_checkpoint,
};
use yichen_resource::staged_index_runtime::{
    RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES, ResourceStagedClassificationPipelineBinding,
    ResourceStagedClassificationStart, ResourceStagedIndexAction, ResourceStagedIndexCheckpoint,
    ResourceStagedIndexOutcome, ResourceStagedIndexRouteSnapshot, ResourceStagedIndexStart,
    ResourceStagedWebSearchFailureDisposition, project_resource_staged_search_diagnostics,
};
#[cfg(test)]
use yichen_resource::temporary_direct_index::{
    TEMPORARY_DIRECT_INDEX_MAX_ITEMS, TemporaryExternalEvidence,
    build_external_evidence_search_request, build_temporary_direct_index_repair_request,
    build_temporary_direct_index_request_with_scheme, parse_external_evidence_search_output,
    parse_temporary_direct_index_output_with_scheme, simulate_temporary_direct_index_application,
    with_temporary_package_item,
};
use yichen_resource::temporary_direct_index::{
    TemporaryDirectIndexProvider, TemporaryDirectIndexRoute,
};
use yichen_resource::temporary_index_commit::{
    TemporaryIndexCommitErrorKind, TemporaryIndexInspection,
    index_document_matches_mechanical_projection, inspect_temporary_index_document,
    verify_mechanical_source_projection,
};
use yichen_resource::{
    CreateStage1DirectSessionForClaimedRunRequest,
    CreateStage1DirectSessionFromFormalStructureForClaimedRunRequest,
    CreateStage1DirectSessionFromPublishedRosterForClaimedRunRequest,
    EnqueuePendingReviewUnitRequest, PostgresResourceIdentityStore,
    RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES, RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS,
    ResourceFactResearchCommitUnit, ResourceFactResearchCommitUnitKind,
    ResourceFactResearchCompletedUnit, ResourceFactResearchReleaseReason,
    ResourceFactResearchReviewQueueGate, ResourceFactResearchV4Action,
    ResourceFactResearchV4Checkpoint, ResourceFactResearchV4Start, ResourceIdentityError,
    ResourceIdentityErrorKind, ResourceIndexFactReviewRefillCompletion,
    ResourceIndexFactReviewRefillPlan, ResourceIndexFactReviewUnitScope,
    ResourceIndexPendingReviewPayload, ResourceIndexPendingReviewRecord,
    ResourceIndexPendingReviewUnitKind, ResourceIndexReviewRefillCheckpointRecord,
    ResourceManagerIndexClaim, ResourceManagerRecoverableIndexRunOrigin,
    Stage1DirectSessionIndexRunLookup, Stage1PreSessionTimeoutDisposition,
    UpdatePendingFactReviewRefillCheckpointRequest,
    attach_resource_index_pending_fact_search_diagnostics, build_pending_boundary_review_payload,
    build_pending_fact_review_payload_with_intent, build_resource_index_fact_review_units,
    inspect_resource_index_item_semantic_coverage, materialize_resource_boundary_projection,
    read_stage1_direct_formal_projection_state, read_stage1_direct_published_roster,
    resource_index_advance_submission_retry_request,
    resource_index_effective_logical_llm_previous_started_steps,
    resource_index_effective_logical_llm_previous_step_ids, resource_index_logical_llm_step_id,
    resource_index_request_matches_submission_variant, resource_index_submission_semantic_step_id,
    restore_reviewed_resource_boundary_checkpoint,
};

#[cfg(test)]
use yichen_resource::{
    RESOURCE_INDEX_PIPELINE_FIELD_INPUT_MAX_BYTES, ResourceIndexArtifactCandidate,
    ResourceIndexClassificationErrorKind, ResourceIndexEvidencePolicy,
    ResourceIndexFieldIoErrorKind, ResourceIndexFieldValue, ResourceIndexFieldValueStatus,
    ResourceIndexItemClassificationResolution, ResourceIndexItemNodeBatchOutput,
    ResourceIndexPipelineFrozenNodeRoute, ResourceIndexPipelineFrozenRouteEntry,
    ResourceIndexPipelineItemOutputCheckpoint, ResourceIndexPipelineItemSearchEvidence,
    ResourceIndexPipelinePackageOutputCheckpoint, ResourceIndexPipelineRunCheckpoint,
    ResourceIndexPipelineSearchEvidenceCheckpoint, ResourceIndexPipelineStage1FactsBinding,
    ResourceIndexPipelineWork, ResourceIndexPipelineWorkKind, ResourceItemDiscoveryErrorKind,
    ResourceItemDiscoveryProjection, build_pipeline_field_repair_request,
    build_pipeline_field_request_with_max_output_tokens,
    build_pipeline_item_field_request_with_max_output_tokens,
    build_pipeline_semantic_completion_request,
    build_resource_classification_request_from_snapshot_with_max_output_tokens,
    decode_resource_index_pipeline_v2_checkpoint,
    discover_resource_item_candidates_with_fingerprint,
    discover_resource_item_candidates_with_fingerprint_controlled,
    materialize_resource_index_item_pipeline, materialize_resource_index_item_pipeline_before,
    materialize_resource_index_item_pipeline_before_with_stage1,
    materialize_resource_index_item_pipeline_with_stage1,
    parse_pipeline_field_output_with_evidence_policy, parse_pipeline_item_field_output,
    parse_resource_classification_output_from_snapshot, pipeline_step_replaced_by_stage1_facts,
    prepare_resource_item_rediscovery_input, project_local_pipeline_field_value,
};

use crate::ipc::{random_hex, unix_time_ms};
use crate::llm_workbench::{DesktopLlmWorkbenchRuntimeBridge, DesktopLlmWorkbenchState};
use crate::resource_manager::{
    DesktopResourceManagerState, ResourceManagerEpochFence, ResourceManagerOperation,
    resolve_resource_index_execution_snapshot,
};
use crate::resource_stage1_direct_runtime::{
    ResourceStage1DirectRuntimeOutcome, ResourceStage1DirectRuntimeRequest,
};

const DIRECT_INDEX_TIMEOUT: Duration = Duration::from_secs(180);
const REVIEW_REFILL_MAX_WALL_TIME: Duration = Duration::from_secs(30 * 60);
pub(crate) const RESOURCE_INDEX_REVIEW_REFILL_CANCELLED_CODE: &str =
    "resource.index_review_refill_cancelled_resources_released";
const EXTERNAL_EVIDENCE_TIMEOUT: Duration = Duration::from_secs(45);
const DIRECT_INDEX_POLL_INTERVAL: Duration = Duration::from_millis(250);
#[cfg(test)]
const TEMPORARY_DIRECT_INDEX_MAX_SOURCE_BYTES: usize = 131_072;
#[cfg(test)]
const PIPELINE_DEPENDENCY_VALUE_INLINE_MAX_BYTES: usize = 1_024;
#[cfg(test)]
const PIPELINE_ITEM_CONTEXT_MAX_BYTES: usize = 24_576;
const PIPELINE_MAX_EXTERNAL_REFERENCES: usize = 128;
const INDEX_WORKER_LEASE_DURATION_MS: u64 = 15_000;
const INDEX_WORKER_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);
const INDEX_WORKER_HEARTBEAT_FAILURE_LIMIT: u8 = 3;
const INDEX_PROVIDER_OBSERVATION_SLICE: Duration = Duration::from_secs(2);
const INDEX_PROVIDER_QUEUE_GRACE: Duration = Duration::from_secs(30);
const INDEX_RETRY_BASE_DELAY_MS: u64 = 2_000;
const INDEX_RETRY_MAX_DELAY_MS: u64 = 60_000;
const INDEX_UNACCEPTED_RETRY_DELAY_MS: u64 = 5_000;
const INDEX_RETRY_HINT_MIN_DELAY_MS: u64 = 1_000;
const INDEX_SOURCE_SCAN_OPERATOR_CONTROL_INTERVAL: Duration = Duration::from_millis(100);
const RESOURCE_RESEARCH_SESSION_RELEASE_ATTEMPTS: usize = 3;
const RESOURCE_RESEARCH_SESSION_RELEASE_RETRY_DELAY: Duration = Duration::from_millis(150);
const INDEX_AMBIGUOUS_SUBMISSION_NOT_FOUND: &str = "resource.index_ambiguous_submission_not_found";
const RESOURCE_INDEX_DEBUG_ENVIRONMENT: &str = "YICHEN_RESOURCE_INDEX_DEBUG";

pub(crate) fn resource_index_debug(event: &str, detail: impl std::fmt::Debug) {
    if std::env::var_os(RESOURCE_INDEX_DEBUG_ENVIRONMENT).is_some() {
        eprintln!("[resource-index] {event}: {detail:?}");
    }
}

type InvocationLinearizationKey = (String, String);
type InvocationLinearizationGate = Arc<Mutex<()>>;

// Cancellation is persisted before it reaches this module. Holding the same
// per-invocation gate across submit acceptance and provider release closes the
// only in-process window where that durable cancellation could strand a task.
static INVOCATION_LINEARIZATION_GATES: OnceLock<
    Mutex<BTreeMap<InvocationLinearizationKey, Weak<Mutex<()>>>>,
> = OnceLock::new();

pub enum ResourceIndexConsumerOutcome {
    Idle,
    Contended,
    /// No claim was selected; a future pass still has scheduled work.
    AwaitingSchedule,
    Deferred,
    Advanced,
    Completed,
    Failed,
}

fn stage1_direct_lookup_for_claim(
    claim: &ResourceManagerIndexClaim,
) -> Stage1DirectSessionIndexRunLookup<'_> {
    Stage1DirectSessionIndexRunLookup {
        owner_id: &claim.owner_id,
        batch_id: &claim.batch.batch_id,
        parent_run_id: &claim.run.run_id,
        resource_id: claim.resource.resource_id,
        generation: claim.resource.record_revision,
        expected_runtime_session_id: Some(&claim.runtime_session_id),
        expected_worker_id: Some(&claim.worker_id),
        expected_stage1_started_at_unix_ms: claim.stage1_started_at_unix_ms,
    }
}

fn stage1_direct_sha256<T: serde::Serialize>(value: &T) -> Result<String, &'static str> {
    let bytes = serde_json::to_vec(value).map_err(|_| "resource.stage1_direct_freeze_invalid")?;
    let digest = Sha256::digest(bytes);
    Ok(format!("{digest:x}"))
}

fn build_stage1_direct_session_for_claim(
    claim: &ResourceManagerIndexClaim,
    session_id: String,
    source_fence_sha256: String,
    now_unix_ms: u64,
) -> Result<ResourceStage1Session, &'static str> {
    if claim.batch.stage1_structure_only {
        return yichen_resource::stage1_direct::build_resource_structure_session(
            yichen_resource::stage1_direct::ResourceStructureSessionBuildInput {
                owner: &claim.owner_id,
                batch: &claim.batch,
                run: &claim.run,
                resource_id: claim.resource.resource_id,
                generation: claim.resource.record_revision,
                session_id,
                source_fence_sha256,
                now: now_unix_ms,
            },
        );
    }
    if claim.batch.engine_selector != ResourceIndexBatchEngineSelector::Stage1DirectV1
        || claim.batch.execution_mode != ResourceIndexStageExecutionMode::Automatic
        || (!claim.batch.stage1_structure_only
            && claim.batch.execution_snapshot.route_state
                != ResourceIndexExecutionRouteState::Frozen)
    {
        return Err("resource.stage1_direct_claim_invalid");
    }
    let direct_prompt_catalog = claim
        .batch
        .stage1_direct_prompt_catalog
        .as_ref()
        .ok_or("resource.stage1_direct_prompt_catalog_missing")?;
    let pipeline = claim
        .batch
        .pipeline_snapshot
        .as_ref()
        .ok_or("resource.stage1_direct_pipeline_snapshot_missing")?;
    let custom_fields = stage1_direct_custom_field_contracts(&claim.batch.custom_fields)
        .ok_or("resource.stage1_direct_field_catalog_invalid")?;
    let field_catalog = stage1_direct_pipeline_field_catalog(pipeline, &custom_fields)
        .ok_or("resource.stage1_direct_field_catalog_invalid")?;
    let itemization_policy = stage1_direct_frozen_session_policy(pipeline, &custom_fields)
        .ok_or("resource.stage1_direct_field_catalog_invalid")?;
    let root_binding_sha256 = stage1_direct_sha256(&serde_json::json!({
        "schema_id": "resource.stage1_direct.root_binding.v1",
        "owner_id": claim.owner_id,
        "batch_id": claim.batch.batch_id,
        "parent_run_id": claim.run.run_id,
        "resource_id": claim.resource.resource_id,
        "generation": claim.resource.record_revision,
        "pipeline_snapshot": pipeline,
        "resolved_route": claim.batch.execution_snapshot.resolved_route,
        "stage1_direct_target_plan": claim
            .run
            .stage1_direct_target_plan
            .as_ref()
            .or(claim.batch.stage1_direct_target_plan.as_ref()),
    }))?;
    let itemization_policy_sha256 = stage1_direct_sha256(&itemization_policy)?;
    let field_catalog_sha256 = stage1_direct_sha256(&field_catalog)?;
    let classification_catalog_sha256 = stage1_direct_sha256(&pipeline.classification_definitions)?;
    let prompt_catalog_sha256 = resource_stage1_direct_prompt_catalog_sha256(direct_prompt_catalog)
        .map_err(|_| "resource.stage1_direct_prompt_catalog_invalid")?;
    let session = ResourceStage1Session {
        session_id,
        owner_id: claim.owner_id.clone(),
        batch_id: claim.batch.batch_id.clone(),
        resource_id: claim.resource.resource_id,
        generation: claim.resource.record_revision,
        engine_id: RESOURCE_STAGE1_DIRECT_ENGINE_ID.to_owned(),
        stage: ResourceStage1SessionStage::Boundary,
        status: ResourceStage1SessionStatus::Queued,
        paused_from_status: None,
        state_revision: 1,
        root_binding_sha256,
        source_fence_sha256,
        itemization_policy,
        itemization_policy_sha256,
        field_catalog,
        field_catalog_sha256,
        classification_catalog_generation: pipeline.catalog_generation,
        scheme_revision: claim.batch.scheme_revision,
        classification_definitions: pipeline.classification_definitions.clone(),
        classification_catalog_sha256,
        direct_prompt_catalog: direct_prompt_catalog.clone(),
        prompt_catalog_sha256,
        review_atomicity: ResourceStage1ReviewAtomicity::PerItemWithGroupSummaryAfterAllComplete,
        confirmed_draft_revision: None,
        last_error_code: None,
        created_at_unix_ms: now_unix_ms,
        updated_at_unix_ms: now_unix_ms,
    };
    session
        .validate()
        .map_err(|_| "resource.stage1_direct_session_invalid")?;
    Ok(session)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage1DirectPreSessionControlDisposition {
    Proceed,
    CheckpointLegacyParent,
    AwaitParentControl,
}

fn stage1_direct_pre_session_control_disposition(
    session_exists: bool,
    control_state: ResourceManagerIndexControlState,
) -> Stage1DirectPreSessionControlDisposition {
    if session_exists || control_state == ResourceManagerIndexControlState::Active {
        return Stage1DirectPreSessionControlDisposition::Proceed;
    }
    match control_state {
        ResourceManagerIndexControlState::PauseRequested
        | ResourceManagerIndexControlState::CancelRequested => {
            Stage1DirectPreSessionControlDisposition::CheckpointLegacyParent
        }
        ResourceManagerIndexControlState::Paused
        | ResourceManagerIndexControlState::Cancelled
        | ResourceManagerIndexControlState::Committing => {
            Stage1DirectPreSessionControlDisposition::AwaitParentControl
        }
        ResourceManagerIndexControlState::Active => {
            Stage1DirectPreSessionControlDisposition::Proceed
        }
    }
}

enum Stage1DirectSessionEnsureDisposition {
    Ready,
    CheckpointLegacyParent,
    AwaitParentControl,
}

fn stage1_direct_requires_boundary(formal_structure_item_count: usize) -> bool {
    formal_structure_item_count == 0
}

fn stage1_direct_target_item_ids(
    resource: &ResourceManagerResourceInfo,
    plan: Option<&ResourceManagerStage1DirectTargetPlan>,
) -> Result<Vec<String>, &'static str> {
    let formal_item_ids = resource
        .items
        .iter()
        .map(|item| item.item_id.clone())
        .collect::<Vec<_>>();
    let Some(plan) = plan else {
        return Ok(formal_item_ids);
    };
    if formal_item_ids.is_empty()
        || resource.index_document_revision != Some(plan.source_document_revision)
        || resource.credential_revision != plan.source_credential_revision
        || plan
            .target_item_ids
            .iter()
            .any(|item_id| formal_item_ids.binary_search(item_id).is_err())
    {
        return Err("resource.stage1_direct_target_plan_stale");
    }
    Ok(plan.target_item_ids.clone())
}

fn stage1_direct_target_item_ids_for_claim(
    claim: &ResourceManagerIndexClaim,
) -> Result<Vec<String>, &'static str> {
    let plan = match (
        claim.run.stage1_direct_target_plan.as_ref(),
        claim.batch.stage1_direct_target_plan.as_ref(),
    ) {
        (Some(run_plan), Some(batch_plan)) if run_plan != batch_plan => {
            return Err("resource.stage1_direct_target_plan_stale");
        }
        (Some(run_plan), _) => Some(run_plan),
        (None, batch_plan) => batch_plan,
    };
    let target_item_ids = stage1_direct_target_item_ids(&claim.resource, plan)?;
    let Some(plan) = plan else {
        return Ok(target_item_ids);
    };
    let state = read_stage1_direct_formal_projection_state(
        Path::new(&claim.resource.credential_absolute_path),
        claim.resource.resource_id,
        &claim.resource.items,
    )
    .map_err(|error| error.code())?
    .ok_or("resource.stage1_direct_target_plan_stale")?;
    if state.source_document_revision != plan.source_document_revision
        || state.formal_item_ids
            != claim
                .resource
                .items
                .iter()
                .map(|item| item.item_id.clone())
                .collect::<Vec<_>>()
        || state.projection_sha256 != plan.source_projection_sha256
    {
        return Err("resource.stage1_direct_target_plan_stale");
    }
    Ok(target_item_ids)
}

fn stage1_direct_pre_session_error_is_terminal(code: &str) -> bool {
    matches!(
        code,
        "resource.stage1.roster.request_invalid"
            | "resource.stage1.roster.resource_mismatch"
            | "resource.stage1.roster.index_document_invalid"
            | "resource.stage1.roster.published_section_corrupt"
            | "resource.stage1.roster.invalid"
            | "resource.stage1_direct_claim_invalid"
            | "resource.stage1_direct_freeze_invalid"
            | "resource.stage1_direct_prompt_catalog_missing"
            | "resource.stage1_direct_pipeline_snapshot_missing"
            | "resource.stage1_direct_field_catalog_invalid"
            | "resource.stage1_direct_prompt_catalog_invalid"
            | "resource.stage1_direct_session_invalid"
            | "resource.stage1_direct_start_missing"
            | "resource.stage1_direct_target_plan_stale"
            | "resource.stage1_direct_session_load_invalid"
            | "resource.stage1_direct_parent_control_invalid"
            | "resource.stage1_direct_identity_invalid"
            | "resource.stage1_direct_boundary_scan_failed"
            | "resource.stage1_direct_session_create_rejected"
    )
}

fn stage1_direct_storage_error_code(
    error: ResourceIdentityError,
    unavailable_code: &'static str,
    rejected_code: &'static str,
) -> &'static str {
    if error.kind() == ResourceIdentityErrorKind::StorageUnavailable {
        unavailable_code
    } else {
        rejected_code
    }
}

fn stage1_direct_pre_session_control(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
    session_exists: bool,
) -> Result<Stage1DirectSessionEnsureDisposition, &'static str> {
    let control = store
        .read_index_batch_control(&claim.owner_id, &claim.batch.batch_id)
        .map_err(|error| {
            stage1_direct_storage_error_code(
                error,
                "resource.stage1_direct_parent_control_load_failed",
                "resource.stage1_direct_parent_control_invalid",
            )
        })?
        .ok_or("resource.stage1_direct_parent_control_missing")?;
    Ok(
        match stage1_direct_pre_session_control_disposition(session_exists, control.state) {
            Stage1DirectPreSessionControlDisposition::Proceed => {
                Stage1DirectSessionEnsureDisposition::Ready
            }
            Stage1DirectPreSessionControlDisposition::CheckpointLegacyParent => {
                Stage1DirectSessionEnsureDisposition::CheckpointLegacyParent
            }
            Stage1DirectPreSessionControlDisposition::AwaitParentControl => {
                Stage1DirectSessionEnsureDisposition::AwaitParentControl
            }
        },
    )
}

fn ensure_stage1_direct_session_for_claim(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
    now_unix_ms: u64,
) -> Result<Stage1DirectSessionEnsureDisposition, &'static str> {
    let lookup = stage1_direct_lookup_for_claim(claim);
    let session_exists = store
        .load_stage1_direct_session_for_index_run(lookup)
        .map_err(|error| {
            stage1_direct_storage_error_code(
                error,
                "resource.stage1_direct_session_load_failed",
                "resource.stage1_direct_session_load_invalid",
            )
        })?
        .is_some();
    match stage1_direct_pre_session_control(store, claim, session_exists)? {
        Stage1DirectSessionEnsureDisposition::Ready => {}
        disposition => return Ok(disposition),
    }
    if session_exists {
        return Ok(Stage1DirectSessionEnsureDisposition::Ready);
    }
    store
        .ensure_active_identity(claim.resource.resource_id, now_unix_ms)
        .map_err(|error| {
            stage1_direct_storage_error_code(
                error,
                "resource.stage1_direct_identity_unavailable",
                "resource.stage1_direct_identity_invalid",
            )
        })?;
    let target_item_ids = stage1_direct_target_item_ids_for_claim(claim)?;
    let package_root = PathBuf::from(&claim.resource.absolute_folder_path);
    let ignored_root_entry_names = vec![claim.resource.credential_file_name.clone()];
    let boundary = scan_resource_boundary_stage1_snapshot(
        &package_root,
        Path::new("."),
        &ignored_root_entry_names,
    )
    .map_err(|_| "resource.stage1_direct_boundary_scan_failed")?;
    let session_id = format!(
        "stage1-direct-{}",
        random_hex(16).map_err(|_| "resource.stage1_direct_session_id_unavailable")?
    );
    let session = build_stage1_direct_session_for_claim(
        claim,
        session_id,
        boundary.preview.source_fence_sha256.clone(),
        claim
            .stage1_started_at_unix_ms
            .ok_or("resource.stage1_direct_start_missing")?,
    )?;
    let prior_roster = if claim.batch.stage1_structure_only {
        None
    } else {
        read_stage1_direct_published_roster(
            Path::new(&claim.resource.credential_absolute_path),
            claim.resource.resource_id,
        )
        .map_err(|error| error.code())?
    };
    let created = if !claim.batch.stage1_structure_only
        && !stage1_direct_requires_boundary(claim.resource.items.len())
    {
        store.create_stage1_direct_session_from_formal_structure_for_claimed_run(
            CreateStage1DirectSessionFromFormalStructureForClaimedRunRequest {
                session: &session,
                claim,
                root_snapshot: &boundary,
                package_root: &package_root,
                ignored_root_entry_names: &ignored_root_entry_names,
                package_name: &claim.resource.package_name,
                formal_items: &claim.resource.items,
                target_item_ids: &target_item_ids,
                prior_roster: prior_roster.as_ref(),
            },
        )
    } else {
        match prior_roster.as_ref() {
            Some(prior_roster) => store
                .create_stage1_direct_session_from_published_roster_for_claimed_run(
                    CreateStage1DirectSessionFromPublishedRosterForClaimedRunRequest {
                        session: &session,
                        claim,
                        prior_roster,
                    },
                ),
            None => store.create_stage1_direct_session_for_claimed_run(
                CreateStage1DirectSessionForClaimedRunRequest {
                    session: &session,
                    claim,
                },
            ),
        }
    };
    match created {
        Ok(_) => Ok(Stage1DirectSessionEnsureDisposition::Ready),
        Err(_error)
            if store
                .load_stage1_direct_session_for_index_run(lookup)
                .map_err(|error| {
                    stage1_direct_storage_error_code(
                        error,
                        "resource.stage1_direct_session_load_failed",
                        "resource.stage1_direct_session_load_invalid",
                    )
                })?
                .is_some() =>
        {
            Ok(Stage1DirectSessionEnsureDisposition::Ready)
        }
        Err(error) => {
            let error_code = stage1_direct_storage_error_code(
                error,
                "resource.stage1_direct_session_create_failed",
                "resource.stage1_direct_session_create_rejected",
            );
            stage1_direct_pre_session_control(store, claim, false).and_then(|disposition| {
                match disposition {
                    Stage1DirectSessionEnsureDisposition::Ready => Err(error_code),
                    pending => Ok(pending),
                }
            })
        }
    }
}

fn consume_stage1_direct_claim_once(
    store: &Arc<PostgresResourceIdentityStore>,
    llm: &DesktopLlmWorkbenchState,
    identity: &crate::auth::DesktopIdentityState,
    manager: &DesktopResourceManagerState,
    fence: &ResourceManagerEpochFence,
    claim: ResourceManagerIndexClaim,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    if claim.batch.engine_selector != ResourceIndexBatchEngineSelector::Stage1DirectV1 {
        return Err("resource.stage1_direct_selector_invalid");
    }
    if claim.run.llm_invocation.is_some() {
        // Direct Stage 1 owns only its durable child-binding table. A legacy
        // parent invocation is ambiguous and must never be resumed alongside
        // a newly created direct Workbench binding.
        store
            .fail_recovered_index_run(
                &claim,
                "resource.stage1_direct_legacy_invocation_forbidden",
                unix_time_ms()?,
            )
            .map_err(|_| "resource.stage1_direct_parent_failure_commit_failed")?;
        return Ok(ResourceIndexConsumerOutcome::Failed);
    }
    manager
        .ensure_epoch_fence(fence)
        .map_err(|_| "resource.index_session_interrupted")?;
    let task_timeout_seconds = if claim.batch.stage1_structure_only {
        0
    } else {
        claim
            .batch
            .pipeline_snapshot
            .as_ref()
            .ok_or("resource.stage1_direct_pipeline_snapshot_missing")?
            .stage1_task_timeout_seconds
    };
    let now_unix_ms = unix_time_ms()?;
    let ensured = match ensure_stage1_direct_session_for_claim(store.as_ref(), &claim, now_unix_ms)
    {
        Ok(ensured) => ensured,
        Err(error_code) if stage1_direct_pre_session_error_is_terminal(error_code) => {
            store
                .fail_recovered_index_run(&claim, error_code, unix_time_ms()?)
                .map_err(|_| "resource.stage1_direct_parent_failure_commit_failed")?;
            return Ok(ResourceIndexConsumerOutcome::Failed);
        }
        Err(error_code) => return Err(error_code),
    };
    match ensured {
        Stage1DirectSessionEnsureDisposition::Ready => {}
        Stage1DirectSessionEnsureDisposition::CheckpointLegacyParent => {
            // No direct child exists yet, so the established parent checkpoint
            // remains the only durable control transition. Once a child exists,
            // pause/cancel is owned by the direct runtime instead.
            store
                .checkpoint_index_batch_control(&claim, unix_time_ms()?)
                .map_err(|_| "resource.stage1_direct_pre_session_control_checkpoint_failed")?;
            return Ok(ResourceIndexConsumerOutcome::Deferred);
        }
        Stage1DirectSessionEnsureDisposition::AwaitParentControl => {
            return Ok(ResourceIndexConsumerOutcome::Deferred);
        }
    }
    let request = ResourceStage1DirectRuntimeRequest {
        owner_id: claim.owner_id.clone(),
        workspace_id: manager.authenticated_resource_workspace_id(&claim.owner_id)?,
        batch_id: claim.batch.batch_id.clone(),
        parent_run_id: claim.run.run_id.clone(),
        resource_id: claim.resource.resource_id,
        generation: claim.resource.record_revision,
        runtime_session_id: claim.runtime_session_id.clone(),
        parent_worker_id: claim.worker_id.clone(),
        stage1_started_at_unix_ms: claim
            .stage1_started_at_unix_ms
            .ok_or("resource.stage1_direct_start_missing")?,
        task_timeout_seconds,
        package_root: PathBuf::from(&claim.resource.absolute_folder_path),
        ignored_root_entry_names: vec![claim.resource.credential_file_name.clone()],
        stage1_structure_only: claim.batch.stage1_structure_only,
        force_structure_rebuild: claim.batch.stage1_structure_only && claim.batch.force,
    };
    let runtime = manager.stage1_direct_runtime(
        &claim.owner_id, &claim.runtime_session_id, store, llm.runtime_bridge(),
    )?;
    let outcome = runtime.run_once(&request, identity)?;
    if claim.batch.stage1_structure_only {
        // Structure-only batches have no review queue: the boundary proposal
        // is committed directly to the credential and the parent closes once
        // that terminal session state is durable.
        if store
            .complete_stage1_direct_structure_only_parent_run(
                stage1_direct_lookup_for_claim(&claim),
                unix_time_ms()?,
            )
            .map_err(|_| "resource.stage1_direct_structure_commit_failed")?
        {
            return Ok(ResourceIndexConsumerOutcome::Completed);
        }
    } else if store
        .complete_stage1_direct_review_ready_parent_run(
            stage1_direct_lookup_for_claim(&claim),
            unix_time_ms()?,
        )
        .map_err(|_| "resource.stage1_direct_review_ready_commit_failed")?
    {
        return Ok(ResourceIndexConsumerOutcome::Completed);
    }
    match outcome {
        ResourceStage1DirectRuntimeOutcome::TimedOut => {
            store
                .fail_overdue_stage1_parent_after_session(
                    &claim,
                    crate::resource_stage1_direct_runtime::RESOURCE_STAGE1_TASK_TIMEOUT_CODE,
                    unix_time_ms()?,
                )
                .map_err(|_| "resource.stage1_direct_parent_failure_commit_failed")?;
            Ok(ResourceIndexConsumerOutcome::Failed)
        }
        ResourceStage1DirectRuntimeOutcome::Failed
        | ResourceStage1DirectRuntimeOutcome::SourceChanged => {
            let error_code = if outcome == ResourceStage1DirectRuntimeOutcome::SourceChanged {
                "resource.index_source_changed"
            } else if claim.batch.stage1_structure_only {
                // The task list reads the parent failure. Preserve the local
                // submission outcome rather than reporting every case as a
                // generic failure (especially a potentially delivered Task).
                let session = store.load_stage1_direct_runtime_snapshot_for_index_run(
                    stage1_direct_lookup_for_claim(&claim),
                ).map_err(|_| "resource.index_storage_unavailable")?;
                match session.as_ref().and_then(|s| s.session.last_error_code.as_deref()) {
                    Some("llm.workbench.chat_unconfigured") => "llm.workbench.chat_unconfigured",
                    Some("llm.workbench.operation_forbidden") => "llm.workbench.operation_forbidden",
                    Some("resource.structure.agent_name_pool_exhausted") => "resource.structure.agent_name_pool_exhausted",
                    Some("resource.structure.task_unconfirmed") => "resource.structure.task_unconfirmed",
                    Some("resource.structure.source_unavailable") => "resource.structure.source_unavailable",
                    _ => "resource.stage1_direct_failed",
                }
            } else {
                "resource.stage1_direct_failed"
            };
            store
                .fail_recovered_index_run(&claim, error_code, unix_time_ms()?)
                .map_err(|_| "resource.stage1_direct_parent_failure_commit_failed")?;
            Ok(ResourceIndexConsumerOutcome::Failed)
        }
        ResourceStage1DirectRuntimeOutcome::Cancelled => {
            let _ = store.checkpoint_index_batch_control(&claim, unix_time_ms()?);
            Ok(ResourceIndexConsumerOutcome::Advanced)
        }
        ResourceStage1DirectRuntimeOutcome::NoSession
        | ResourceStage1DirectRuntimeOutcome::Deferred
        | ResourceStage1DirectRuntimeOutcome::Waiting
        | ResourceStage1DirectRuntimeOutcome::Paused => Ok(ResourceIndexConsumerOutcome::Deferred),
        ResourceStage1DirectRuntimeOutcome::Advanced => Ok(ResourceIndexConsumerOutcome::Advanced),
    }
}

const fn stage1_outer_watchdog_runs_child(disposition: Stage1PreSessionTimeoutDisposition) -> bool {
    matches!(
        disposition,
        Stage1PreSessionTimeoutDisposition::ExistingSession
    )
}

/// Independent owner watchdog pass for Stage 1. Unlike a normal consumer pass,
/// this may take over a still-heartbeating parent only after the session's
/// frozen outer deadline has elapsed. The worker-id fence revokes stale write
/// authority before the direct runtime records the exact timeout outcome.
#[allow(dead_code)]
fn maintain_stage1_outer_watchdog_once(
    store: &Arc<PostgresResourceIdentityStore>,
    llm: &DesktopLlmWorkbenchState,
    identity: &crate::auth::DesktopIdentityState,
    manager: &DesktopResourceManagerState,
    owner_id: &str,
    worker_id: &str,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    if !crate::resource_manager::LOCAL_INDEX_STAGE1_FACTS_ENABLED {
        return Err(crate::resource_manager::INDEX_LEGACY_EXECUTION_DISABLED);
    }
    const WATCHDOG_BATCH_LIMIT: usize = 16;
    let mut processed = 0_usize;
    for _ in 0..WATCHDOG_BATCH_LIMIT {
        let operation = match manager.begin_operation(owner_id.to_owned()) {
            Ok(operation) => operation,
            Err(_) => return Ok(ResourceIndexConsumerOutcome::Contended),
        };
        let fence = operation.epoch_fence();
        let runtime_session_id = manager.runtime_session_id();
        let now_unix_ms = unix_time_ms()?;
        let recoverable = store
            .recover_overdue_stage1_direct_index_run(
                owner_id,
                &runtime_session_id,
                worker_id,
                now_unix_ms,
                lease_deadline(now_unix_ms)?,
            )
            .map_err(|_| "resource.index_storage_unavailable")?;
        drop(operation);
        let Some(recoverable) = recoverable else {
            return Ok(if processed == 0 {
                ResourceIndexConsumerOutcome::Idle
            } else {
                ResourceIndexConsumerOutcome::Failed
            });
        };
        if recoverable.claim.batch.engine_selector
            != ResourceIndexBatchEngineSelector::Stage1DirectV1
        {
            return Err("resource.stage1_direct_watchdog_claim_invalid");
        }
        manager
            .ensure_epoch_fence(&fence)
            .map_err(|_| "resource.index_session_interrupted")?;
        let pre_session_disposition = store
            .fail_overdue_stage1_parent_before_session(
                &recoverable.claim,
                crate::resource_stage1_direct_runtime::RESOURCE_STAGE1_TASK_TIMEOUT_CODE,
                unix_time_ms()?,
            )
            .map_err(|_| "resource.stage1_direct_parent_failure_commit_failed")?;
        if !stage1_outer_watchdog_runs_child(pre_session_disposition) {
            // The claim transaction wrote the parent start before any
            // filesystem/roster work. The storage transaction also holds the
            // parent row while confirming child absence, so no late session
            // can appear after this terminal write.
            processed += 1;
            continue;
        }
        match consume_stage1_direct_claim_once(
            store, llm, identity, manager, &fence, recoverable.claim,
        )? {
            ResourceIndexConsumerOutcome::Completed | ResourceIndexConsumerOutcome::Failed => {
                processed += 1;
            }
            outcome => return Ok(outcome),
        }
    }
    Ok(ResourceIndexConsumerOutcome::Failed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoverableIndexRunDisposition {
    Execute,
    Reconcile,
}

fn recoverable_index_run_disposition(
    origin: ResourceManagerRecoverableIndexRunOrigin,
    control_state: ResourceManagerIndexControlState,
) -> RecoverableIndexRunDisposition {
    if origin == ResourceManagerRecoverableIndexRunOrigin::IntentionalYield
        && control_state == ResourceManagerIndexControlState::Active
    {
        RecoverableIndexRunDisposition::Execute
    } else {
        RecoverableIndexRunDisposition::Reconcile
    }
}

trait DirectIndexLlmPort: Sync {
    fn resolve_route(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxRouteRequest,
    ) -> Result<LlmToolboxRoute, DirectIndexLlmError>;

    fn submit(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<LlmToolboxSubmission, DirectIndexLlmError>;

    fn poll(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, DirectIndexLlmError>;

    fn cancel(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, DirectIndexLlmError>;

    fn interrupt(&self, _job_ref: &LlmToolboxJobRef) {}

    fn release_research_session(
        &self,
        _trace: &TraceContext,
        _request: &LlmToolboxReleaseSessionRequest,
    ) -> Result<LlmToolboxReleaseSessionResult, DirectIndexLlmError> {
        Err(DirectIndexLlmError {
            code: "llm.research_session.release_unavailable".to_owned(),
            retryability: Retryability::Never,
            retry_after_ms: None,
        })
    }

    fn web_search(
        &self,
        _trace: &TraceContext,
        _request: &LlmWebSearchRequest,
        _cancellation: &AtomicBool,
    ) -> Result<LlmWebSearchResult, DirectIndexLlmError> {
        Err(DirectIndexLlmError {
            code: "llm.web_search.runtime_unavailable".to_owned(),
            retryability: Retryability::Automatic,
            retry_after_ms: None,
        })
    }
}

trait ExternalEvidenceSearchPort: DirectIndexLlmPort {
    fn poll_evidence_search(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, DirectIndexLlmError> {
        self.poll(trace, job_ref)
    }
}

impl<T: DirectIndexLlmPort + ?Sized> ExternalEvidenceSearchPort for T {}

struct ActorPinnedDirectIndexLlm<'a> {
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    actor_id: &'a str,
}

impl DirectIndexLlmPort for ActorPinnedDirectIndexLlm<'_> {
    fn resolve_route(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxRouteRequest,
    ) -> Result<LlmToolboxRoute, DirectIndexLlmError> {
        self.workbench
            .resolve_route_for_actor(self.actor_id, trace, request)
            .map_err(DirectIndexLlmError::from)
    }

    fn submit(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<LlmToolboxSubmission, DirectIndexLlmError> {
        self.workbench
            .submit_for_actor(self.actor_id, trace, request)
            .map_err(DirectIndexLlmError::from)
    }

    fn poll(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, DirectIndexLlmError> {
        self.workbench
            .poll_for_actor(self.actor_id, trace, job_ref)
            .map_err(DirectIndexLlmError::from)
    }

    fn cancel(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, DirectIndexLlmError> {
        self.workbench
            .cancel_for_actor(self.actor_id, trace, job_ref)
            .map_err(DirectIndexLlmError::from)
    }

    fn interrupt(&self, job_ref: &LlmToolboxJobRef) {
        self.workbench.interrupt_job_exchanges(job_ref);
    }

    fn release_research_session(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxReleaseSessionRequest,
    ) -> Result<LlmToolboxReleaseSessionResult, DirectIndexLlmError> {
        self.workbench
            .release_research_session_for_actor(self.actor_id, trace, request)
            .map_err(DirectIndexLlmError::from)
    }

    fn web_search(
        &self,
        trace: &TraceContext,
        request: &LlmWebSearchRequest,
        cancellation: &AtomicBool,
    ) -> Result<LlmWebSearchResult, DirectIndexLlmError> {
        self.workbench
            .web_search_for_actor(self.actor_id, trace, request, cancellation)
            .map_err(DirectIndexLlmError::from)
    }
}

struct DirectIndexExecutionPolicy {
    timeout: Duration,
    poll_interval: Duration,
}

impl Default for DirectIndexExecutionPolicy {
    fn default() -> Self {
        Self {
            timeout: DIRECT_INDEX_TIMEOUT,
            poll_interval: DIRECT_INDEX_POLL_INTERVAL,
        }
    }
}

struct ClaimLeaseGuard {
    abort_fence: Arc<AtomicBool>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    heartbeat_thread: Option<JoinHandle<()>>,
}

impl ClaimLeaseGuard {
    fn start(store: PostgresResourceIdentityStore, claim: ResourceManagerIndexClaim) -> Self {
        let abort_fence = Arc::new(AtomicBool::new(false));
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_abort = Arc::clone(&abort_fence);
        let thread_stop = Arc::clone(&stop);
        let heartbeat_thread = std::thread::spawn(move || {
            let mut consecutive_failures = 0_u8;
            loop {
                let (lock, wake) = &*thread_stop;
                let stopped = match lock.lock() {
                    Ok(stopped) => stopped,
                    Err(_) => {
                        thread_abort.store(true, Ordering::Release);
                        return;
                    }
                };
                let (stopped, _) = match wake.wait_timeout(stopped, INDEX_WORKER_HEARTBEAT_INTERVAL)
                {
                    Ok(result) => result,
                    Err(_) => {
                        thread_abort.store(true, Ordering::Release);
                        return;
                    }
                };
                if *stopped {
                    return;
                }
                drop(stopped);

                let heartbeat = unix_time_ms().and_then(|now| {
                    store
                        .heartbeat_index_run(
                            &claim,
                            now,
                            lease_deadline(now).map_err(|_| "resource.index_heartbeat_failed")?,
                        )
                        .map_err(|_| "resource.index_heartbeat_failed")
                });
                match heartbeat {
                    Ok(()) => consecutive_failures = 0,
                    Err(_) => {
                        consecutive_failures = consecutive_failures.saturating_add(1);
                        if consecutive_failures >= INDEX_WORKER_HEARTBEAT_FAILURE_LIMIT {
                            thread_abort.store(true, Ordering::Release);
                            return;
                        }
                    }
                }
            }
        });
        Self {
            abort_fence,
            stop,
            heartbeat_thread: Some(heartbeat_thread),
        }
    }

    fn check(&self) -> Result<(), DirectIndexExecutionError> {
        if self.abort_fence.load(Ordering::Acquire) {
            Err(llm_execution_error(
                "resource.index_heartbeat_failed".to_owned(),
                DirectIndexErrorDisposition::HoldForRecovery,
            ))
        } else {
            Ok(())
        }
    }
}

impl Drop for ClaimLeaseGuard {
    fn drop(&mut self) {
        let (lock, wake) = &*self.stop;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            wake.notify_all();
        }
        if let Some(thread) = self.heartbeat_thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
#[derive(Debug)]
struct PreparedDirectIndex {
    document: ResourceIndexDocument,
    source_fingerprint: String,
    source_inspected_at_unix_ms: u64,
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
enum DirectIndexExecutionCompletion {
    Stage1ReviewReady,
    ReviewRefillFacts {
        snapshot: ResourceIndexFactSnapshot,
        receipt: ResourceIndexFactsReceipt,
    },
}

fn finish_standard_index_execution(
    completion: DirectIndexExecutionCompletion,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    match completion {
        DirectIndexExecutionCompletion::Stage1ReviewReady => {
            Ok(ResourceIndexConsumerOutcome::Completed)
        }
        DirectIndexExecutionCompletion::ReviewRefillFacts { .. } => {
            Err("resource.index_review_refill_completion_leaked")
        }
    }
}

#[derive(Debug)]
struct DirectIndexExecutionError {
    code: String,
    disposition: DirectIndexErrorDisposition,
    stage: DirectIndexErrorStage,
    retry_after_ms: Option<u64>,
    accepted_terminal_model_task_failure: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectIndexErrorDisposition {
    HoldForRecovery,
    DeferWithoutInvocation,
    ResumeCurrentInvocation,
    RetryNextInvocation,
    AwaitingClassificationConfirmation,
    ControlPaused,
    ControlCancelled,
    Fail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectIndexErrorStage {
    General,
    ExternalEvidence,
    WebSearch,
}

#[derive(Debug)]
struct DirectIndexLlmError {
    code: String,
    retryability: Retryability,
    retry_after_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingReviewAdvance {
    NextUnit,
    ReviewReady,
}

trait DirectIndexInvocationLedger {
    fn current(&self) -> Option<ResourceManagerIndexLlmInvocation>;

    fn prepare(
        &mut self,
        request: &LlmToolboxSubmitRequest,
        previous_started_steps: u32,
        generation_started_at_unix_ms: u64,
        context: &serde_json::Value,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError>;

    fn mark_submitting(&mut self, now_unix_ms: u64) -> Result<(), DirectIndexExecutionError>;

    fn mark_accepted(
        &mut self,
        submission: &LlmToolboxSubmission,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError>;

    fn mark_observed(&mut self, now_unix_ms: u64) -> Result<(), DirectIndexExecutionError>;

    fn mark_terminal_failed(
        &mut self,
        error_code: &str,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError>;

    fn reset_prepared(&mut self, now_unix_ms: u64) -> Result<(), DirectIndexExecutionError>;

    #[cfg(test)]
    fn checkpoint_parsed_classification(
        &mut self,
        checkpoint: &ResourceIndexPipelineRunCheckpoint,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError>;

    fn checkpoint_accepted_context(
        &mut self,
        _expected_context: &serde_json::Value,
        _next_context: &serde_json::Value,
        _now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        Err(checkpoint_error())
    }

    fn rotate_completed_v3_invocation(
        &mut self,
        _expected_context: &serde_json::Value,
        _request: &LlmToolboxSubmitRequest,
        _next_context: &serde_json::Value,
        _now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        Err(checkpoint_error())
    }

    fn enqueue_pending_review_unit_and_advance(
        &mut self,
        _expected_context: &serde_json::Value,
        _next_context: &serde_json::Value,
        _payload: &ResourceIndexPendingReviewPayload,
        _now_unix_ms: u64,
    ) -> Result<PendingReviewAdvance, DirectIndexExecutionError> {
        Err(checkpoint_error())
    }

    fn record_cleanup_diagnostic(
        &mut self,
        _primary_error_code: &str,
        _cleanup_error_code: &str,
        _now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        Ok(())
    }

    #[cfg(test)]
    fn wait_for_classification_confirmation(
        &mut self,
        checkpoint: &ResourceIndexPipelineRunCheckpoint,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError>;

    fn checkpoint_control(
        &mut self,
        now_unix_ms: u64,
    ) -> Result<ResourceManagerIndexControlState, DirectIndexExecutionError>;

    fn commit_control(
        &mut self,
        now_unix_ms: u64,
    ) -> Result<ResourceManagerIndexControlState, DirectIndexExecutionError> {
        self.checkpoint_control(now_unix_ms)
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn report_progress(
        &mut self,
        stage_id: &str,
        stage_label: &str,
        total_steps: u32,
        completed_steps: u32,
        waiting_reason: Option<&str>,
        feedback_code: Option<&str>,
        exact_error_path: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError>;
}

struct PersistedDirectIndexInvocationLedger<'a> {
    store: &'a PostgresResourceIdentityStore,
    claim: ResourceManagerIndexClaim,
}

impl<'a> PersistedDirectIndexInvocationLedger<'a> {
    fn new(store: &'a PostgresResourceIdentityStore, claim: ResourceManagerIndexClaim) -> Self {
        Self { store, claim }
    }

    fn claim(&self) -> &ResourceManagerIndexClaim {
        &self.claim
    }
}

impl DirectIndexInvocationLedger for PersistedDirectIndexInvocationLedger<'_> {
    fn current(&self) -> Option<ResourceManagerIndexLlmInvocation> {
        self.claim.run.llm_invocation.clone()
    }

    fn prepare(
        &mut self,
        request: &LlmToolboxSubmitRequest,
        previous_started_steps: u32,
        generation_started_at_unix_ms: u64,
        context: &serde_json::Value,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        self.claim = self
            .store
            .prepare_index_run_llm_invocation(
                &self.claim,
                request,
                previous_started_steps,
                generation_started_at_unix_ms,
                context,
                now_unix_ms,
            )
            .map_err(checkpoint_storage_error)?;
        Ok(())
    }

    fn mark_submitting(&mut self, now_unix_ms: u64) -> Result<(), DirectIndexExecutionError> {
        self.claim = self
            .store
            .mark_index_run_llm_submitting(&self.claim, now_unix_ms)
            .map_err(checkpoint_storage_error)?;
        Ok(())
    }

    fn mark_accepted(
        &mut self,
        submission: &LlmToolboxSubmission,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        self.claim = self
            .store
            .mark_index_run_llm_accepted(&self.claim, submission, now_unix_ms)
            .map_err(checkpoint_storage_error)?;
        Ok(())
    }

    fn mark_observed(&mut self, now_unix_ms: u64) -> Result<(), DirectIndexExecutionError> {
        self.claim = self
            .store
            .mark_index_run_llm_observed(&self.claim, now_unix_ms)
            .map_err(checkpoint_storage_error)?;
        Ok(())
    }

    fn mark_terminal_failed(
        &mut self,
        error_code: &str,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        self.claim = self
            .store
            .mark_index_run_llm_terminal_failed(&self.claim, error_code, now_unix_ms)
            .map_err(checkpoint_storage_error)?;
        Ok(())
    }

    fn reset_prepared(&mut self, now_unix_ms: u64) -> Result<(), DirectIndexExecutionError> {
        self.claim = self
            .store
            .reset_index_run_llm_prepared(&self.claim, now_unix_ms)
            .map_err(checkpoint_storage_error)?;
        Ok(())
    }

    #[cfg(test)]
    fn checkpoint_parsed_classification(
        &mut self,
        checkpoint: &ResourceIndexPipelineRunCheckpoint,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        self.claim = self
            .store
            .checkpoint_index_run_parsed_classification(&self.claim, checkpoint, now_unix_ms)
            .map_err(checkpoint_storage_error)?;
        Ok(())
    }

    fn checkpoint_accepted_context(
        &mut self,
        expected_context: &serde_json::Value,
        next_context: &serde_json::Value,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        self.claim = self
            .store
            .checkpoint_index_run_accepted_context(
                &self.claim,
                expected_context,
                next_context,
                now_unix_ms,
            )
            .map_err(checkpoint_storage_error)?;
        Ok(())
    }

    fn rotate_completed_v3_invocation(
        &mut self,
        expected_context: &serde_json::Value,
        request: &LlmToolboxSubmitRequest,
        next_context: &serde_json::Value,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        self.claim = self
            .store
            .rotate_completed_v3_index_run_llm_invocation(
                &self.claim,
                expected_context,
                request,
                next_context,
                now_unix_ms,
            )
            .map_err(checkpoint_storage_error)?;
        Ok(())
    }

    fn enqueue_pending_review_unit_and_advance(
        &mut self,
        expected_context: &serde_json::Value,
        next_context: &serde_json::Value,
        payload: &ResourceIndexPendingReviewPayload,
        now_unix_ms: u64,
    ) -> Result<PendingReviewAdvance, DirectIndexExecutionError> {
        let result = self
            .store
            .enqueue_pending_review_unit_and_advance(EnqueuePendingReviewUnitRequest {
                claim: &self.claim,
                expected_context,
                next_context,
                payload,
                now_unix_ms,
            })
            .map_err(checkpoint_storage_error)?;
        match (result.next_claim, result.catalog) {
            (Some(claim), None) => {
                self.claim = claim;
                Ok(PendingReviewAdvance::NextUnit)
            }
            (None, Some(_)) => {
                self.claim.run.llm_invocation = None;
                Ok(PendingReviewAdvance::ReviewReady)
            }
            _ => Err(checkpoint_error()),
        }
    }

    fn record_cleanup_diagnostic(
        &mut self,
        primary_error_code: &str,
        cleanup_error_code: &str,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        self.store
            .record_index_run_cleanup_diagnostic(
                &self.claim.owner_id,
                &self.claim.batch.batch_id,
                &self.claim.run.run_id,
                primary_error_code,
                cleanup_error_code,
                now_unix_ms,
            )
            .map_err(checkpoint_storage_error)
    }

    #[cfg(test)]
    fn wait_for_classification_confirmation(
        &mut self,
        checkpoint: &ResourceIndexPipelineRunCheckpoint,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        self.store
            .wait_for_index_run_classification_confirmation(&self.claim, checkpoint, now_unix_ms)
            .map_err(checkpoint_storage_error)?;
        Ok(())
    }

    fn checkpoint_control(
        &mut self,
        _now_unix_ms: u64,
    ) -> Result<ResourceManagerIndexControlState, DirectIndexExecutionError> {
        let control = self
            .store
            .read_index_batch_control(&self.claim.owner_id, &self.claim.batch.batch_id)
            .map_err(checkpoint_storage_error)?
            .ok_or_else(checkpoint_error)?;
        Ok(control.state)
    }

    fn commit_control(
        &mut self,
        now_unix_ms: u64,
    ) -> Result<ResourceManagerIndexControlState, DirectIndexExecutionError> {
        self.store
            .checkpoint_index_batch_control(&self.claim, now_unix_ms)
            .map(|control| control.state)
            .map_err(checkpoint_storage_error)
    }

    #[cfg(test)]
    fn report_progress(
        &mut self,
        stage_id: &str,
        stage_label: &str,
        total_steps: u32,
        completed_steps: u32,
        waiting_reason: Option<&str>,
        feedback_code: Option<&str>,
        exact_error_path: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        self.store
            .update_index_run_progress_for_claim(
                &self.claim,
                stage_id,
                stage_label,
                total_steps,
                completed_steps,
                waiting_reason,
                feedback_code,
                exact_error_path,
                now_unix_ms,
            )
            .map_err(checkpoint_storage_error)?;
        Ok(())
    }
}

struct PersistedReviewRefillInvocationLedger<'a> {
    store: &'a PostgresResourceIdentityStore,
    checkpoint: ResourceIndexReviewRefillCheckpointRecord,
}

fn decode_review_refill_v4_checkpoint(
    context: &serde_json::Value,
) -> Result<ResourceFactResearchV4Checkpoint, DirectIndexExecutionError> {
    let checkpoint = serde_json::from_value::<ResourceFactResearchV4Checkpoint>(context.clone())
        .map_err(|_| execution_error("resource.index_review_refill_checkpoint_invalid"))?;
    checkpoint
        .validate()
        .map_err(|error| execution_error(error.code()))?;
    Ok(checkpoint)
}

fn review_refill_v4_context(
    checkpoint: &ResourceFactResearchV4Checkpoint,
) -> Result<serde_json::Value, DirectIndexExecutionError> {
    checkpoint
        .validate()
        .map_err(|error| execution_error(error.code()))?;
    serde_json::to_value(checkpoint).map_err(|_| checkpoint_error())
}

impl<'a> PersistedReviewRefillInvocationLedger<'a> {
    fn new(
        store: &'a PostgresResourceIdentityStore,
        checkpoint: ResourceIndexReviewRefillCheckpointRecord,
    ) -> Self {
        Self { store, checkpoint }
    }

    fn persist_invocation(
        &mut self,
        invocation: ResourceManagerIndexLlmInvocation,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        let current = self.checkpoint.clone();
        let checkpoint = invocation.context.clone();
        self.checkpoint = self
            .store
            .update_pending_fact_review_refill_checkpoint(
                UpdatePendingFactReviewRefillCheckpointRequest {
                    current: &current,
                    checkpoint: &checkpoint,
                    invocation: Some(&invocation),
                    now_unix_ms: now_unix_ms.max(current.updated_at_unix_ms),
                },
            )
            .map_err(|_| checkpoint_error())?;
        Ok(())
    }

    fn into_checkpoint(self) -> ResourceIndexReviewRefillCheckpointRecord {
        self.checkpoint
    }
}

impl DirectIndexInvocationLedger for PersistedReviewRefillInvocationLedger<'_> {
    fn current(&self) -> Option<ResourceManagerIndexLlmInvocation> {
        self.checkpoint.invocation.clone()
    }

    fn prepare(
        &mut self,
        request: &LlmToolboxSubmitRequest,
        previous_started_steps: u32,
        generation_started_at_unix_ms: u64,
        context: &serde_json::Value,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        request
            .validate_external()
            .map_err(|_| checkpoint_error())?;
        let generation = if decode_review_refill_v4_checkpoint(context).is_ok() {
            1
        } else {
            request
                .step_id
                .strip_prefix("attempt-")
                .and_then(|value| value.split_once('-'))
                .and_then(|(value, _)| value.parse::<u32>().ok())
                .ok_or_else(checkpoint_error)?
        };
        let previous_step_ids = match self.checkpoint.invocation.as_ref() {
            Some(current)
                if current.generation == generation
                    && current.phase == ResourceManagerIndexLlmInvocationPhase::Prepared
                    && current.request == *request
                    && current.previous_started_steps == previous_started_steps
                    && current.generation_started_at_unix_ms == generation_started_at_unix_ms
                    && current.context == *context =>
            {
                return Ok(());
            }
            Some(current)
                if current.generation == generation
                    && current.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
                    && generation_started_at_unix_ms == current.generation_started_at_unix_ms
                    && current.request.step_id != request.step_id
                    && !current.previous_step_ids.contains(&request.step_id) =>
            {
                if resource_index_logical_llm_step_id(&current.request.step_id)
                    != resource_index_logical_llm_step_id(&request.step_id)
                {
                    if previous_started_steps != 0 {
                        return Err(checkpoint_error());
                    }
                    Vec::new()
                } else {
                    let effective_previous =
                        resource_index_effective_logical_llm_previous_started_steps(
                            &current.request.step_id,
                            current.previous_started_steps,
                        );
                    if previous_started_steps != effective_previous.saturating_add(1)
                        || previous_started_steps >= RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS
                    {
                        return Err(checkpoint_error());
                    }
                    let mut step_ids = resource_index_effective_logical_llm_previous_step_ids(
                        &current.request.step_id,
                        current.previous_started_steps,
                        &current.previous_step_ids,
                    );
                    step_ids.push(current.request.step_id.clone());
                    step_ids
                }
            }
            None if previous_started_steps == 0 => Vec::new(),
            _ => return Err(checkpoint_error()),
        };
        self.persist_invocation(
            ResourceManagerIndexLlmInvocation {
                generation,
                phase: ResourceManagerIndexLlmInvocationPhase::Prepared,
                request: request.clone(),
                llm_task_id: None,
                previous_started_steps,
                previous_step_ids,
                terminal_error_code: None,
                generation_started_at_unix_ms,
                prepared_at_unix_ms: now_unix_ms,
                context: context.clone(),
            },
            now_unix_ms,
        )
    }

    fn mark_submitting(&mut self, now_unix_ms: u64) -> Result<(), DirectIndexExecutionError> {
        let mut invocation = self.current().ok_or_else(checkpoint_error)?;
        match invocation.phase {
            ResourceManagerIndexLlmInvocationPhase::Prepared => {
                invocation.phase = ResourceManagerIndexLlmInvocationPhase::Submitting;
            }
            ResourceManagerIndexLlmInvocationPhase::Submitting => return Ok(()),
            ResourceManagerIndexLlmInvocationPhase::Accepted
            | ResourceManagerIndexLlmInvocationPhase::TerminalFailed => {
                return Err(checkpoint_error());
            }
        }
        self.persist_invocation(invocation, now_unix_ms)
    }

    fn mark_accepted(
        &mut self,
        submission: &LlmToolboxSubmission,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        let mut invocation = self.current().ok_or_else(checkpoint_error)?;
        if submission.job_id != invocation.request.job_id
            || submission.step_id != invocation.request.step_id
            || submission.resolved_route.channel_id
                != invocation.request.channel_id.as_deref().unwrap_or_default()
            || submission.resolved_route.model_id
                != invocation.request.model_id.as_deref().unwrap_or_default()
            || submission.resolved_route.definition_fingerprint
                != invocation
                    .request
                    .definition_fingerprint
                    .as_deref()
                    .unwrap_or_default()
        {
            return Err(checkpoint_error());
        }
        match invocation.phase {
            ResourceManagerIndexLlmInvocationPhase::Submitting => {
                invocation.phase = ResourceManagerIndexLlmInvocationPhase::Accepted;
                invocation.llm_task_id = Some(submission.llm_task_id.clone());
            }
            ResourceManagerIndexLlmInvocationPhase::Accepted
                if invocation.llm_task_id.as_deref() == Some(submission.llm_task_id.as_str()) =>
            {
                return Ok(());
            }
            _ => return Err(checkpoint_error()),
        }
        self.persist_invocation(invocation, now_unix_ms)
    }

    fn mark_observed(&mut self, now_unix_ms: u64) -> Result<(), DirectIndexExecutionError> {
        let mut invocation = self.current().ok_or_else(checkpoint_error)?;
        match invocation.phase {
            ResourceManagerIndexLlmInvocationPhase::Submitting => {
                invocation.phase = ResourceManagerIndexLlmInvocationPhase::Accepted;
                invocation.llm_task_id = None;
            }
            ResourceManagerIndexLlmInvocationPhase::Accepted => return Ok(()),
            ResourceManagerIndexLlmInvocationPhase::Prepared
            | ResourceManagerIndexLlmInvocationPhase::TerminalFailed => {
                return Err(checkpoint_error());
            }
        }
        self.persist_invocation(invocation, now_unix_ms)
    }

    fn mark_terminal_failed(
        &mut self,
        error_code: &str,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        let mut invocation = self.current().ok_or_else(checkpoint_error)?;
        match invocation.phase {
            ResourceManagerIndexLlmInvocationPhase::Submitting
            | ResourceManagerIndexLlmInvocationPhase::Accepted => {
                invocation.phase = ResourceManagerIndexLlmInvocationPhase::TerminalFailed;
                invocation.terminal_error_code = Some(error_code.to_owned());
            }
            ResourceManagerIndexLlmInvocationPhase::TerminalFailed
                if invocation.terminal_error_code.as_deref() == Some(error_code) =>
            {
                return Ok(());
            }
            _ => return Err(checkpoint_error()),
        }
        self.persist_invocation(invocation, now_unix_ms)
    }

    fn reset_prepared(&mut self, now_unix_ms: u64) -> Result<(), DirectIndexExecutionError> {
        let mut invocation = self.current().ok_or_else(checkpoint_error)?;
        match invocation.phase {
            ResourceManagerIndexLlmInvocationPhase::Submitting => {
                invocation.phase = ResourceManagerIndexLlmInvocationPhase::Prepared;
                invocation.llm_task_id = None;
            }
            ResourceManagerIndexLlmInvocationPhase::Prepared => return Ok(()),
            ResourceManagerIndexLlmInvocationPhase::Accepted
            | ResourceManagerIndexLlmInvocationPhase::TerminalFailed => {
                return Err(checkpoint_error());
            }
        }
        self.persist_invocation(invocation, now_unix_ms)
    }

    #[cfg(test)]
    fn checkpoint_parsed_classification(
        &mut self,
        checkpoint: &ResourceIndexPipelineRunCheckpoint,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        let mut invocation = self.current().ok_or_else(checkpoint_error)?;
        if invocation.phase != ResourceManagerIndexLlmInvocationPhase::Accepted {
            return Err(checkpoint_error());
        }
        invocation.context = serde_json::to_value(checkpoint).map_err(|_| checkpoint_error())?;
        self.persist_invocation(invocation, now_unix_ms)
    }

    fn checkpoint_accepted_context(
        &mut self,
        expected_context: &serde_json::Value,
        next_context: &serde_json::Value,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        let mut invocation = self.current().ok_or_else(checkpoint_error)?;
        if invocation.phase != ResourceManagerIndexLlmInvocationPhase::Accepted
            || invocation.context != *expected_context
        {
            return Err(checkpoint_error());
        }
        if let (Ok(current), Ok(next)) = (
            decode_review_refill_v4_checkpoint(expected_context),
            decode_review_refill_v4_checkpoint(next_context),
        ) {
            current
                .validate_persisted_invocation_request(&invocation.request)
                .map_err(|_| checkpoint_error())?;
            next.validate_persisted_invocation_request(&invocation.request)
                .map_err(|_| checkpoint_error())?;
            if next.state_revision != current.state_revision.saturating_add(1)
                || next.start != current.start
            {
                return Err(checkpoint_error());
            }
            invocation.context = next_context.clone();
            return self.persist_invocation(invocation, now_unix_ms);
        }
        ResourceStagedIndexCheckpoint::decode(expected_context).map_err(|_| checkpoint_error())?;
        ResourceStagedIndexCheckpoint::decode(next_context).map_err(|_| checkpoint_error())?;
        invocation.context = next_context.clone();
        self.persist_invocation(invocation, now_unix_ms)
    }

    fn rotate_completed_v3_invocation(
        &mut self,
        expected_context: &serde_json::Value,
        request: &LlmToolboxSubmitRequest,
        next_context: &serde_json::Value,
        now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        let current = self.current().ok_or_else(checkpoint_error)?;
        let already_prepared = current.phase == ResourceManagerIndexLlmInvocationPhase::Prepared
            && current.request == *request
            && current.context == *next_context;
        if !already_prepared
            && (current.phase != ResourceManagerIndexLlmInvocationPhase::Accepted
                || current.context != *expected_context)
        {
            return Err(checkpoint_error());
        }
        if let (Ok(checkpoint), Ok(next_checkpoint)) = (
            decode_review_refill_v4_checkpoint(expected_context),
            decode_review_refill_v4_checkpoint(next_context),
        ) {
            if checkpoint != next_checkpoint {
                return Err(checkpoint_error());
            }
            if !already_prepared {
                checkpoint
                    .validate_persisted_invocation_request(&current.request)
                    .map_err(|_| checkpoint_error())?;
            }
            let Some(ResourceFactResearchV4Action::SubmitLlm {
                request: expected, ..
            }) = checkpoint.next_action().map_err(|_| checkpoint_error())?
            else {
                return Err(checkpoint_error());
            };
            if expected != *request
                || (!already_prepared && current.request.step_id == request.step_id)
            {
                return Err(checkpoint_error());
            }
            if already_prepared {
                return Ok(());
            }
            return self.persist_invocation(
                ResourceManagerIndexLlmInvocation {
                    generation: 1,
                    phase: ResourceManagerIndexLlmInvocationPhase::Prepared,
                    request: request.clone(),
                    llm_task_id: None,
                    previous_started_steps: 0,
                    previous_step_ids: Vec::new(),
                    terminal_error_code: None,
                    generation_started_at_unix_ms: current.generation_started_at_unix_ms,
                    prepared_at_unix_ms: now_unix_ms,
                    context: next_context.clone(),
                },
                now_unix_ms,
            );
        }
        let checkpoint = ResourceStagedIndexCheckpoint::decode(expected_context)
            .map_err(|_| checkpoint_error())?;
        if !already_prepared {
            checkpoint
                .validate_persisted_invocation_request(&current.request)
                .map_err(|_| checkpoint_error())?;
        }
        match checkpoint.next_action().map_err(|_| checkpoint_error())? {
            ResourceStagedIndexAction::SubmitLlm {
                request: expected, ..
            } if expected == *request
                && next_context == expected_context
                && (already_prepared || current.request.step_id != request.step_id) => {}
            ResourceStagedIndexAction::BeginClassificationPipelines { .. }
                if yichen_resource::inspect_resource_index_pipeline_checkpoint_header(
                    next_context,
                )
                .is_ok_and(|header| {
                    header.checkpoint_engine
                        == yichen_resource::ResourceIndexPipelineCheckpointEngine::LegacyMonolithV2
                }) => {}
            _ => return Err(checkpoint_error()),
        }
        if already_prepared {
            return Ok(());
        }
        let (previous_started_steps, previous_step_ids) =
            if resource_index_logical_llm_step_id(&current.request.step_id)
                == resource_index_logical_llm_step_id(&request.step_id)
            {
                let effective_previous =
                    resource_index_effective_logical_llm_previous_started_steps(
                        &current.request.step_id,
                        current.previous_started_steps,
                    );
                let previous_started_steps = effective_previous.saturating_add(1);
                if previous_started_steps >= RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS {
                    return Err(checkpoint_error());
                }
                let mut previous_step_ids = resource_index_effective_logical_llm_previous_step_ids(
                    &current.request.step_id,
                    current.previous_started_steps,
                    &current.previous_step_ids,
                );
                previous_step_ids.push(current.request.step_id.clone());
                (previous_started_steps, previous_step_ids)
            } else {
                (0, Vec::new())
            };
        self.persist_invocation(
            ResourceManagerIndexLlmInvocation {
                generation: current.generation,
                phase: ResourceManagerIndexLlmInvocationPhase::Prepared,
                request: request.clone(),
                llm_task_id: None,
                previous_started_steps,
                previous_step_ids,
                terminal_error_code: None,
                generation_started_at_unix_ms: current.generation_started_at_unix_ms,
                prepared_at_unix_ms: now_unix_ms,
                context: next_context.clone(),
            },
            now_unix_ms,
        )
    }

    #[cfg(test)]
    fn wait_for_classification_confirmation(
        &mut self,
        _checkpoint: &ResourceIndexPipelineRunCheckpoint,
        _now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        Err(checkpoint_error())
    }

    fn checkpoint_control(
        &mut self,
        _now_unix_ms: u64,
    ) -> Result<ResourceManagerIndexControlState, DirectIndexExecutionError> {
        Ok(ResourceManagerIndexControlState::Active)
    }

    #[cfg(test)]
    fn report_progress(
        &mut self,
        _stage_id: &str,
        _stage_label: &str,
        _total_steps: u32,
        _completed_steps: u32,
        _waiting_reason: Option<&str>,
        _feedback_code: Option<&str>,
        _exact_error_path: Option<&str>,
        _now_unix_ms: u64,
    ) -> Result<(), DirectIndexExecutionError> {
        Ok(())
    }
}

impl From<Box<ErrorEnvelope>> for DirectIndexLlmError {
    fn from(error: Box<ErrorEnvelope>) -> Self {
        let retry_after_ms = error
            .safe_params
            .get("retry_after_ms")
            .and_then(|value| match value {
                SafeValue::Integer(value) => u64::try_from(*value).ok(),
                SafeValue::String(_) | SafeValue::Boolean(_) => None,
            })
            .filter(|value| *value > 0)
            .map(|value| value.min(SIDECAR_MAX_RETRY_AFTER_MS));
        Self {
            code: error.code,
            retryability: error.retryability,
            retry_after_ms,
        }
    }
}

pub fn consume_resource_index_once(
    store: &Arc<PostgresResourceIdentityStore>,
    llm: &DesktopLlmWorkbenchState,
    identity: &crate::auth::DesktopIdentityState,
    manager: &DesktopResourceManagerState,
    owner_id: &str,
    worker_id: &str,
    _trace: &TraceContext,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    let operation = match manager.begin_operation(owner_id.to_owned()) {
        Ok(operation) => operation,
        Err(_) => return Ok(ResourceIndexConsumerOutcome::Contended),
    };
    let fence = operation.epoch_fence();
    let runtime_session_id = manager.runtime_session_id();
    let now = unix_time_ms()?;
    let recovered = store
        .recoverable_structure_index_run(
            owner_id,
            &runtime_session_id,
            worker_id,
            now,
            lease_deadline(now)?,
        )
        .map_err(|_| "resource.index_storage_unavailable")?;
    let claim = if let Some(recovered) = recovered {
        recovered.claim
    } else if let Some(batch) = store
        .next_ready_structure_index_batch(owner_id, &runtime_session_id, now)
        .map_err(|_| "resource.index_storage_unavailable")?
    {
        let Some(claim) = store
            .claim_next_structure_index_run_in_batch(
                owner_id,
                &runtime_session_id,
                worker_id,
                &batch.batch_id,
                now,
                lease_deadline(now)?,
            )
            .map_err(|_| "resource.stage1_direct_claim_failed")?
        else {
            return Ok(ResourceIndexConsumerOutcome::Contended);
        };
        claim
    } else {
        return store
            .has_scheduled_structure_index_run(owner_id, &runtime_session_id)
            .map(|scheduled| {
                if scheduled {
                    ResourceIndexConsumerOutcome::AwaitingSchedule
                } else {
                    ResourceIndexConsumerOutcome::Idle
                }
            })
            .map_err(|_| "resource.index_storage_unavailable");
    };
    drop(operation);
    if !claim.batch.stage1_structure_only
        || claim.batch.execution_snapshot.route_state
            != ResourceIndexExecutionRouteState::WorkbenchManaged
    {
        return Err(crate::resource_manager::INDEX_LEGACY_EXECUTION_DISABLED);
    }
    consume_stage1_direct_claim_once(store, llm, identity, manager, &fence, claim)
}

pub(crate) fn consume_retired_index_cancellation_once(
    store: &Arc<PostgresResourceIdentityStore>,
    llm: &DesktopLlmWorkbenchState,
    manager: &DesktopResourceManagerState,
    owner_id: &str,
    worker_id: &str,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    let operation = match manager.begin_operation(owner_id.to_owned()) {
        Ok(operation) => operation,
        Err(_) => return Ok(ResourceIndexConsumerOutcome::Contended),
    };
    let fence = operation.epoch_fence();
    let now = unix_time_ms()?;
    let recovered = store
        .recoverable_legacy_index_cancellation(
            owner_id,
            &manager.runtime_session_id(),
            worker_id,
            now,
            lease_deadline(now)?,
        )
        .map_err(|error| {
            error
                .invariant_code()
                .unwrap_or("resource.index_storage_unavailable")
        })?;
    drop(operation);
    let Some(recovered) = recovered else {
        return Ok(ResourceIndexConsumerOutcome::Idle);
    };
    let claim = recovered.claim;
    if claim.batch.execution_snapshot.route_state
        == ResourceIndexExecutionRouteState::WorkbenchManaged
    {
        return Err("resource.index_legacy_cancellation_invalid");
    }
    manager
        .ensure_epoch_fence(&fence)
        .map_err(|_| "resource.index_session_interrupted")?;
    if claim.batch.engine_selector == ResourceIndexBatchEngineSelector::Stage1DirectV1 {
        let runtime = manager.stage1_direct_runtime(
            owner_id, &claim.runtime_session_id, store, llm.runtime_bridge(),
        )?;
        let request = ResourceStage1DirectRuntimeRequest {
            owner_id: owner_id.to_owned(),
            workspace_id: manager.authenticated_resource_workspace_id(owner_id)?,
            batch_id: claim.batch.batch_id.clone(),
            parent_run_id: claim.run.run_id.clone(),
            resource_id: claim.resource.resource_id,
            generation: claim.resource.record_revision,
            runtime_session_id: claim.runtime_session_id.clone(),
            parent_worker_id: claim.worker_id.clone(),
            stage1_started_at_unix_ms: claim
                .stage1_started_at_unix_ms
                .ok_or("resource.stage1_direct_start_missing")?,
            task_timeout_seconds: 0,
            package_root: PathBuf::from(&claim.resource.absolute_folder_path),
            ignored_root_entry_names: vec![claim.resource.credential_file_name.clone()],
            stage1_structure_only: claim.batch.stage1_structure_only,
            force_structure_rebuild: claim.batch.stage1_structure_only && claim.batch.force,
        };
        match runtime.cancel_retired_direct_session_once(&request)? {
            ResourceStage1DirectRuntimeOutcome::NoSession
            | ResourceStage1DirectRuntimeOutcome::Cancelled => {}
            ResourceStage1DirectRuntimeOutcome::Deferred => {
                return Ok(ResourceIndexConsumerOutcome::Deferred);
            }
            _ => return Err("resource.index_legacy_cancellation_invalid"),
        }
    }
    if let Some(invocation) = claim.run.llm_invocation.as_ref() {
        let trace = crate::ipc::fresh_trace()?;
        let port = ActorPinnedDirectIndexLlm {
            workbench: llm.runtime_bridge(),
            actor_id: owner_id,
        };
        let release = (if invocation_requires_provider_cancellation(invocation) {
            request_invocation_cancellation(&port, &trace, invocation)
                .and_then(confirm_retired_invocation_cancellation)
        } else {
            Ok(())
        })
        .and_then(|()| {
            release_v4_invocation_sessions(
                &port,
                &trace,
                Some(invocation),
                ResourceFactResearchReleaseReason::BatchCancelled,
            )
        });
        if let Err(error) = release {
            // Keep the real invocation and CancelRequested if remote release is unproven.
            store
                .record_index_run_cleanup_diagnostic(
                    owner_id,
                    &claim.batch.batch_id,
                    &claim.run.run_id,
                    "resource.index_cancel_requested",
                    &error.code,
                    unix_time_ms()?,
                )
                .map_err(|_| "resource.index_cleanup_diagnostic_failed")?;
            return Ok(ResourceIndexConsumerOutcome::Deferred);
        }
    }
    manager
        .ensure_epoch_fence(&fence)
        .map_err(|_| "resource.index_session_interrupted")?;
    store
        .checkpoint_index_batch_control(&claim, unix_time_ms()?)
        .map_err(|_| "resource.index_control_checkpoint_failed")?;
    Ok(ResourceIndexConsumerOutcome::Advanced)
}

fn confirm_retired_invocation_cancellation(
    poll: Option<LlmToolboxPollResult>,
) -> Result<(), DirectIndexExecutionError> {
    // A cold legacy recovery cannot infer that a missing submit was never accepted.
    if let Some(poll) = poll
        && cancellation_result_confirms_stop(&poll)?
    {
        return Ok(());
    }
    Err(llm_execution_error(
        crate::resource_manager::INDEX_LEGACY_CANCEL_UNCONFIRMED.to_owned(),
        DirectIndexErrorDisposition::HoldForRecovery,
    ))
}

#[allow(dead_code)]
fn consume_retired_resource_index_once(
    store: &Arc<PostgresResourceIdentityStore>,
    llm: &DesktopLlmWorkbenchState,
    identity: &crate::auth::DesktopIdentityState,
    manager: &DesktopResourceManagerState,
    owner_id: &str,
    worker_id: &str,
    trace: &TraceContext,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    if !crate::resource_manager::LOCAL_INDEX_STAGE1_FACTS_ENABLED {
        return Err(crate::resource_manager::INDEX_LEGACY_EXECUTION_DISABLED);
    }
    let operation = match manager.begin_operation(owner_id.to_owned()) {
        Ok(operation) => operation,
        Err(_) => return Ok(ResourceIndexConsumerOutcome::Contended),
    };
    let fence = operation.epoch_fence();
    let runtime_session_id = manager.runtime_session_id();
    let recovery_now = unix_time_ms()?;
    store
        .reconcile_orphaned_index_resource_status(owner_id, recovery_now)
        .map_err(|_| "resource.index_storage_unavailable")?;
    let recoverable = match store.recoverable_index_run(
        owner_id,
        &runtime_session_id,
        worker_id,
        recovery_now,
        lease_deadline(recovery_now)?,
    ) {
        Ok(recoverable) => recoverable,
        Err(error) => {
            resource_index_debug("recoverable_index_run", error.kind());
            return Err("resource.index_storage_unavailable");
        }
    };
    drop(operation);
    if let Some(recoverable) = recoverable.as_ref()
        && recoverable.claim.batch.engine_selector
            == ResourceIndexBatchEngineSelector::Stage1DirectV1
    {
        // A direct parent claim owns a durable agent-chain session, not a
        // legacy invocation checkpoint. It must never enter the legacy
        // interruption reconciler or temporary inspection path.
        return consume_stage1_direct_claim_once(
            store,
            llm,
            identity,
            manager,
            &fence,
            recoverable.claim.clone(),
        );
    }
    let actor_llm = ActorPinnedDirectIndexLlm {
        workbench: llm.runtime_bridge(),
        actor_id: owner_id,
    };
    let intentionally_yielded_claim = match recoverable {
        Some(recoverable)
            if recoverable.origin == ResourceManagerRecoverableIndexRunOrigin::InterruptedLease =>
        {
            return reconcile_interrupted_run(
                store,
                &actor_llm,
                trace,
                manager,
                &fence,
                &recoverable.claim,
            );
        }
        Some(recoverable) => {
            let control = store
                .read_index_batch_control(
                    &recoverable.claim.owner_id,
                    &recoverable.claim.batch.batch_id,
                )
                .map_err(|_| "resource.index_control_checkpoint_failed")?
                .ok_or("resource.index_control_checkpoint_failed")?;
            if recoverable_index_run_disposition(recoverable.origin, control.state)
                == RecoverableIndexRunDisposition::Reconcile
            {
                return reconcile_interrupted_run(
                    store,
                    &actor_llm,
                    trace,
                    manager,
                    &fence,
                    &recoverable.claim,
                );
            }
            Some(recoverable.claim)
        }
        None => None,
    };
    let ready_now = unix_time_ms()?;
    let (mut ready_batch, resume_existing_invocation) =
        if let Some(claim) = intentionally_yielded_claim.as_ref() {
            (claim.batch.clone(), true)
        } else if let Some(batch) = store
            .next_resumable_index_batch(owner_id, &runtime_session_id, ready_now)
            .map_err(|error| {
                resource_index_debug("next_resumable_index_batch", error.kind());
                "resource.index_storage_unavailable"
            })?
        {
            (batch, true)
        } else {
            let Some(batch) = store
                .next_ready_index_batch(owner_id, &runtime_session_id, ready_now)
                .map_err(|error| {
                    resource_index_debug("next_ready_index_batch", error.kind());
                    "resource.index_storage_unavailable"
                })?
            else {
                return store
                    .has_scheduled_index_run(owner_id, &runtime_session_id)
                    .map(|scheduled| {
                        if scheduled {
                            ResourceIndexConsumerOutcome::AwaitingSchedule
                        } else {
                            ResourceIndexConsumerOutcome::Idle
                        }
                    })
                    .map_err(|_| "resource.index_storage_unavailable");
            };
            (batch, false)
        };
    if !resume_existing_invocation && !ready_batch.execution_snapshot.has_execution_authority() {
        let next_snapshot = if ready_batch.execution_snapshot.is_legacy_unresolved()
            && let Some(route) = ready_batch.resolved_llm_route.clone()
        {
            ResourceIndexExecutionSnapshot::legacy_frozen(route)
        } else {
            let catalog = match llm.route_catalog_for_actor(
                owner_id,
                trace,
                &LlmToolboxRouteCatalogRequest {},
            ) {
                Ok(catalog) => catalog,
                Err(error) => {
                    let _operation = match manager.begin_fenced_operation(&fence) {
                        Ok(operation) => operation,
                        Err(_) => return Ok(ResourceIndexConsumerOutcome::Deferred),
                    };
                    let now = unix_time_ms()?;
                    let next_retry = now
                        .checked_add(INDEX_UNACCEPTED_RETRY_DELAY_MS)
                        .ok_or("resource.index_retry_schedule_invalid")?;
                    store
                        .defer_ready_index_batch_route(
                            owner_id,
                            &runtime_session_id,
                            &ready_batch.batch_id,
                            &ready_batch.execution_snapshot,
                            &error.code,
                            next_retry,
                            now,
                        )
                        .map_err(|_| "resource.index_retry_commit_failed")?;
                    return Ok(ResourceIndexConsumerOutcome::Deferred);
                }
            };
            let binding = if ready_batch.execution_snapshot.is_legacy_unresolved() {
                store
                    .load_execution_binding(
                        owner_id,
                        yichen_contracts::RESOURCE_INDEX_EXECUTION_TARGET_ID,
                        ready_now,
                    )
                    .map_err(|_| "resource.index_storage_unavailable")?
            } else {
                ResourceIndexExecutionBinding {
                    target_id: ready_batch.execution_snapshot.target_id.clone(),
                    intent: ready_batch.execution_snapshot.binding_intent.clone(),
                    revision: ready_batch.execution_snapshot.binding_revision,
                    updated_at_unix_ms: ready_batch.created_at_unix_ms,
                }
            };
            resolve_resource_index_execution_snapshot(&binding, &catalog)
                .map_err(|_| "resource.index_execution_snapshot_invalid")?
        };
        let snapshot_operation = match manager.begin_fenced_operation(&fence) {
            Ok(operation) => operation,
            Err(_) => return Ok(ResourceIndexConsumerOutcome::Deferred),
        };
        ready_batch = match store.record_ready_index_batch_execution_snapshot(
            owner_id,
            &runtime_session_id,
            &ready_batch.batch_id,
            &ready_batch.execution_snapshot,
            &next_snapshot,
            unix_time_ms()?,
        ) {
            Ok(batch) => batch,
            Err(_) => return Ok(ResourceIndexConsumerOutcome::Deferred),
        };
        drop(snapshot_operation);
        if !ready_batch.execution_snapshot.has_frozen_route() {
            let feedback_code = match ready_batch.execution_snapshot.route_state {
                ResourceIndexExecutionRouteState::AwaitingDefault => {
                    "resource.index_waiting_for_default_model"
                }
                ResourceIndexExecutionRouteState::AwaitingExplicit => {
                    "resource.index_waiting_for_bound_model"
                }
                _ => "resource.index_waiting_for_route_catalog",
            };
            let _operation = match manager.begin_fenced_operation(&fence) {
                Ok(operation) => operation,
                Err(_) => return Ok(ResourceIndexConsumerOutcome::Deferred),
            };
            let now = unix_time_ms()?;
            let next_retry = now
                .checked_add(INDEX_UNACCEPTED_RETRY_DELAY_MS)
                .ok_or("resource.index_retry_schedule_invalid")?;
            store
                .defer_ready_index_batch_route(
                    owner_id,
                    &runtime_session_id,
                    &ready_batch.batch_id,
                    &ready_batch.execution_snapshot,
                    feedback_code,
                    next_retry,
                    now,
                )
                .map_err(|_| "resource.index_retry_commit_failed")?;
            return Ok(ResourceIndexConsumerOutcome::Deferred);
        }
    }
    if ready_batch.engine_selector == ResourceIndexBatchEngineSelector::Stage1DirectV1 {
        let claim_operation = match manager.begin_fenced_operation(&fence) {
            Ok(operation) => operation,
            Err(_) => return Ok(ResourceIndexConsumerOutcome::Contended),
        };
        let claim_now = unix_time_ms()?;
        let claim = store
            .claim_next_index_run_in_batch(
                owner_id,
                &runtime_session_id,
                worker_id,
                &ready_batch.batch_id,
                claim_now,
                lease_deadline(claim_now)?,
            )
            .map_err(|error| {
                resource_index_debug("claim_stage1_direct_index_run", error.kind());
                "resource.stage1_direct_claim_failed"
            })?;
        let Some(claim) = claim else {
            return Ok(ResourceIndexConsumerOutcome::Contended);
        };
        drop(claim_operation);
        return consume_stage1_direct_claim_once(store, llm, identity, manager, &fence, claim);
    }
    let frozen_route = ready_batch
        .execution_snapshot
        .resolved_route
        .as_ref()
        .ok_or("resource.index_execution_snapshot_invalid")?;
    let route_intent = TemporaryDirectIndexRoute {
        provider: TemporaryDirectIndexProvider::CompatibleChat,
        channel_id: Some(frozen_route.channel_id.clone()),
        model_id: Some(frozen_route.model_id.clone()),
        definition_fingerprint: Some(frozen_route.definition_fingerprint.clone()),
    };
    let route = if resume_existing_invocation {
        route_intent
    } else {
        match resolve_direct_index_route(
            &actor_llm,
            trace,
            &route_intent,
            ready_batch.execution_snapshot.operation,
            &ready_batch.execution_snapshot.required_capabilities,
        ) {
            Ok(route) => route,
            Err(error) => {
                let _operation = match manager.begin_fenced_operation(&fence) {
                    Ok(operation) => operation,
                    Err(_) => return Ok(ResourceIndexConsumerOutcome::Deferred),
                };
                let now = unix_time_ms()?;
                if error.disposition == DirectIndexErrorDisposition::Fail {
                    store
                        .fail_ready_index_batch_route(
                            owner_id,
                            &runtime_session_id,
                            &ready_batch.batch_id,
                            &ready_batch.execution_snapshot,
                            &error.code,
                            now,
                        )
                        .map_err(|_| "resource.index_failure_commit_failed")?;
                    return Ok(ResourceIndexConsumerOutcome::Failed);
                }
                let next_retry = now
                    .checked_add(INDEX_UNACCEPTED_RETRY_DELAY_MS)
                    .ok_or("resource.index_retry_schedule_invalid")?;
                store
                    .defer_ready_index_batch_route(
                        owner_id,
                        &runtime_session_id,
                        &ready_batch.batch_id,
                        &ready_batch.execution_snapshot,
                        &error.code,
                        next_retry,
                        now,
                    )
                    .map_err(|_| "resource.index_retry_commit_failed")?;
                return Ok(ResourceIndexConsumerOutcome::Deferred);
            }
        }
    };
    let claim = if let Some(claim) = intentionally_yielded_claim {
        claim
    } else {
        let claim_operation = match manager.begin_fenced_operation(&fence) {
            Ok(operation) => operation,
            Err(_) => return Ok(ResourceIndexConsumerOutcome::Contended),
        };
        let claim_now = unix_time_ms()?;
        let claim = if resume_existing_invocation {
            store.claim_resumable_index_run_in_batch(
                owner_id,
                &runtime_session_id,
                worker_id,
                &ready_batch.batch_id,
                claim_now,
                lease_deadline(claim_now)?,
            )
        } else {
            store.claim_next_index_run_in_batch(
                owner_id,
                &runtime_session_id,
                worker_id,
                &ready_batch.batch_id,
                claim_now,
                lease_deadline(claim_now)?,
            )
        }
        .map_err(|error| {
            resource_index_debug("claim_index_run", error.kind());
            "resource.index_claim_failed"
        })?;
        let Some(claim) = claim else {
            return Ok(ResourceIndexConsumerOutcome::Contended);
        };
        drop(claim_operation);
        claim
    };
    let lease_guard = ClaimLeaseGuard::start(store.as_ref().clone(), claim.clone());
    if route.resolved_route().ok().as_ref()
        != claim.batch.execution_snapshot.resolved_route.as_ref()
    {
        return handle_execution_error(
            store,
            manager,
            &fence,
            &claim,
            execution_error("resource.index_llm_route_mismatch"),
        );
    }
    let claim_for_execution = claim.clone();
    let mut invocation_ledger = PersistedDirectIndexInvocationLedger::new(store, claim);
    let mut last_batch_control_check =
        Instant::now().checked_sub(INDEX_SOURCE_SCAN_OPERATOR_CONTROL_INTERVAL);
    let mut execution_control = || {
        lease_guard.check()?;
        if llm.is_shutting_down() {
            return Err(execution_error("resource.index_worker_shutdown"));
        }
        manager
            .ensure_epoch_fence(&fence)
            .map_err(|_| execution_error("resource.index_session_interrupted"))?;
        if last_batch_control_check
            .is_none_or(|last| last.elapsed() >= INDEX_SOURCE_SCAN_OPERATOR_CONTROL_INTERVAL)
        {
            let control = store
                .read_index_batch_control(
                    &claim_for_execution.owner_id,
                    &claim_for_execution.batch.batch_id,
                )
                .map_err(|_| execution_error("resource.index_control_read_failed"))?
                .ok_or_else(|| execution_error("resource.index_control_missing"))?;
            last_batch_control_check = Some(Instant::now());
            match control.state {
                ResourceManagerIndexControlState::PauseRequested
                | ResourceManagerIndexControlState::Paused => {
                    return Err(llm_execution_error(
                        "resource.index_control_paused".to_owned(),
                        DirectIndexErrorDisposition::ControlPaused,
                    ));
                }
                ResourceManagerIndexControlState::CancelRequested
                | ResourceManagerIndexControlState::Cancelled => {
                    return Err(llm_execution_error(
                        "resource.index_control_cancelled".to_owned(),
                        DirectIndexErrorDisposition::ControlCancelled,
                    ));
                }
                ResourceManagerIndexControlState::Active
                | ResourceManagerIndexControlState::Committing => {}
            }
        }
        Ok(())
    };
    let policy = DirectIndexExecutionPolicy::default();
    let execution_now = unix_time_ms()?;
    let execution = match claim_for_execution.batch.execution_mode {
        ResourceIndexStageExecutionMode::LegacyMonolith => {
            Err(execution_error("resource.index_legacy_execution_disabled"))
        }
        ResourceIndexStageExecutionMode::Automatic
        | ResourceIndexStageExecutionMode::FactsOnly
        | ResourceIndexStageExecutionMode::ClassificationPipeline => execute_staged_index(
            &actor_llm,
            trace,
            &claim_for_execution,
            &route,
            &policy,
            execution_now,
            &mut execution_control,
            &mut invocation_ledger,
        ),
    };
    let completion = match execution {
        Ok(completion) => completion,
        Err(mut error) => {
            let discard_v4_unit = matches!(
                error.disposition,
                DirectIndexErrorDisposition::HoldForRecovery
                    | DirectIndexErrorDisposition::RetryNextInvocation
                    | DirectIndexErrorDisposition::ControlCancelled
                    | DirectIndexErrorDisposition::Fail
            ) || matches!(
                error.code.as_str(),
                "resource.index_session_interrupted" | "resource.index_worker_shutdown"
            );
            let discard_v4_unit = discard_v4_unit
                && invocation_ledger.current().is_some_and(|invocation| {
                    invocation_has_fact_research_phase_marker(&invocation)
                });
            let mut release_cleanup_error = None;
            if discard_v4_unit {
                let reason = if error.disposition == DirectIndexErrorDisposition::ControlCancelled {
                    ResourceFactResearchReleaseReason::BatchCancelled
                } else if error.code == "resource.index_session_interrupted" {
                    ResourceFactResearchReleaseReason::PackageSwitch
                } else {
                    ResourceFactResearchReleaseReason::UnitDiscarded
                };
                release_cleanup_error = release_v4_invocation_sessions(
                    &actor_llm,
                    trace,
                    invocation_ledger.current().as_ref(),
                    reason,
                )
                .err();
                resource_index_debug(
                    "resource.fact_research_v4_unit_discarded",
                    (&error.code, reason),
                );
                if error.disposition != DirectIndexErrorDisposition::ControlCancelled {
                    error.disposition = DirectIndexErrorDisposition::Fail;
                }
            }
            let error =
                match persist_terminal_failure(&mut invocation_ledger, &error, unix_time_ms()?) {
                    Ok(()) => error,
                    Err(checkpoint_error) => checkpoint_error,
                };
            if let Some(cleanup_error) = release_cleanup_error {
                invocation_ledger
                    .record_cleanup_diagnostic(&error.code, &cleanup_error.code, unix_time_ms()?)
                    .map_err(|_| "resource.index_cleanup_diagnostic_failed")?;
            }
            return handle_execution_error(
                store,
                manager,
                &fence,
                invocation_ledger.claim(),
                error,
            );
        }
    };
    finish_standard_index_execution(completion)
}

fn enter_index_commit_gate(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
    now_unix_ms: u64,
) -> Result<bool, &'static str> {
    let control = store
        .read_index_batch_control(&claim.owner_id, &claim.batch.batch_id)
        .map_err(|_| "resource.index_commit_gate_unavailable")?
        .ok_or("resource.index_commit_gate_missing")?;
    match control.state {
        ResourceManagerIndexControlState::Paused | ResourceManagerIndexControlState::Cancelled => {
            return Ok(false);
        }
        ResourceManagerIndexControlState::PauseRequested
        | ResourceManagerIndexControlState::CancelRequested => {
            store
                .checkpoint_index_batch_control(claim, now_unix_ms)
                .map_err(|_| "resource.index_control_checkpoint_failed")?;
            return Ok(false);
        }
        ResourceManagerIndexControlState::Active | ResourceManagerIndexControlState::Committing => {
        }
    }
    let gate = store
        .begin_index_run_commit(claim, control.revision, now_unix_ms)
        .map_err(|_| "resource.index_commit_gate_unavailable")?;
    match gate.disposition {
        ResourceManagerIndexCommitGateDisposition::Granted
        | ResourceManagerIndexCommitGateDisposition::AlreadyCommitting => Ok(true),
        ResourceManagerIndexCommitGateDisposition::Paused
        | ResourceManagerIndexCommitGateDisposition::Cancelled => Ok(false),
        ResourceManagerIndexCommitGateDisposition::PendingControl => {
            store
                .checkpoint_index_batch_control(claim, now_unix_ms)
                .map_err(|_| "resource.index_control_checkpoint_failed")?;
            Ok(false)
        }
    }
}

fn reconcile_interrupted_run<T: DirectIndexLlmPort>(
    store: &PostgresResourceIdentityStore,
    llm: &T,
    trace: &TraceContext,
    manager: &DesktopResourceManagerState,
    fence: &ResourceManagerEpochFence,
    claim: &ResourceManagerIndexClaim,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    let control = store
        .read_index_batch_control(&claim.owner_id, &claim.batch.batch_id)
        .map_err(|_| "resource.index_control_checkpoint_failed")?
        .ok_or("resource.index_control_checkpoint_failed")?;
    if matches!(
        control.state,
        ResourceManagerIndexControlState::PauseRequested
            | ResourceManagerIndexControlState::CancelRequested
    ) {
        let invocation_to_cancel = claim
            .run
            .llm_invocation
            .as_ref()
            .filter(|invocation| invocation_requires_provider_cancellation(invocation))
            .cloned();
        store
            .checkpoint_index_batch_control(claim, unix_time_ms()?)
            .map_err(|_| "resource.index_control_checkpoint_failed")?;
        if let Some(invocation) = invocation_to_cancel.as_ref() {
            // Provider cleanup is bounded and best effort. The durable local
            // control point is committed first so an external runtime cannot
            // leave the batch ambiguous across restarts.
            let _ = request_invocation_cancellation(llm, trace, invocation);
        }
        if matches!(
            control.state,
            ResourceManagerIndexControlState::CancelRequested
        ) {
            if let Err(cleanup_error) = release_v4_invocation_sessions(
                llm,
                trace,
                claim.run.llm_invocation.as_ref(),
                ResourceFactResearchReleaseReason::BatchCancelled,
            ) {
                store
                    .record_index_run_cleanup_diagnostic(
                        &claim.owner_id,
                        &claim.batch.batch_id,
                        &claim.run.run_id,
                        "resource.index_control_cancelled",
                        &cleanup_error.code,
                        unix_time_ms()?,
                    )
                    .map_err(|_| "resource.index_cleanup_diagnostic_failed")?;
            }
        }
        return Ok(ResourceIndexConsumerOutcome::Deferred);
    }
    if matches!(
        control.state,
        ResourceManagerIndexControlState::Paused | ResourceManagerIndexControlState::Cancelled
    ) {
        if control.state == ResourceManagerIndexControlState::Cancelled {
            if let Err(cleanup_error) = release_v4_invocation_sessions(
                llm,
                trace,
                claim.run.llm_invocation.as_ref(),
                ResourceFactResearchReleaseReason::BatchCancelled,
            ) {
                store
                    .record_index_run_cleanup_diagnostic(
                        &claim.owner_id,
                        &claim.batch.batch_id,
                        &claim.run.run_id,
                        "resource.index_control_cancelled",
                        &cleanup_error.code,
                        unix_time_ms()?,
                    )
                    .map_err(|_| "resource.index_cleanup_diagnostic_failed")?;
            }
        }
        return Ok(ResourceIndexConsumerOutcome::Deferred);
    }
    if let Some(invocation) = claim.run.llm_invocation.as_ref()
        && let Some(failure_code) = invocation_fact_research_checkpoint_failure_code(invocation)
    {
        if invocation_requires_provider_cancellation(invocation) {
            let _ = request_invocation_cancellation(llm, trace, invocation);
        }
        let cleanup_error =
            release_research_job_bounded(llm, trace, &invocation.request.job_id).err();
        fail_recovered_claim(store, claim, failure_code)?;
        if let Some(cleanup_error) = cleanup_error {
            store
                .record_index_run_cleanup_diagnostic(
                    &claim.owner_id,
                    &claim.batch.batch_id,
                    &claim.run.run_id,
                    failure_code,
                    &cleanup_error.code,
                    unix_time_ms()?,
                )
                .map_err(|_| "resource.index_cleanup_diagnostic_failed")?;
        }
        return Ok(ResourceIndexConsumerOutcome::Failed);
    }
    if let Some(invocation) = claim.run.llm_invocation.as_ref()
        && let Ok(envelope) = decode_resource_staged_execution_envelope(&invocation.context)
    {
        if matches!(
            envelope.phase,
            ResourceStagedExecutionPhase::FactUnitsV4 { .. }
        ) {
            if invocation_requires_provider_cancellation(invocation) {
                let _ = request_invocation_cancellation(llm, trace, invocation);
            }
            let cleanup_error = release_v4_invocation_sessions(
                llm,
                trace,
                Some(invocation),
                ResourceFactResearchReleaseReason::UnitDiscarded,
            )
            .err();
            fail_recovered_claim(store, claim, "resource.fact_research_v4_restart_discarded")?;
            if let Some(cleanup_error) = cleanup_error {
                store
                    .record_index_run_cleanup_diagnostic(
                        &claim.owner_id,
                        &claim.batch.batch_id,
                        &claim.run.run_id,
                        "resource.fact_research_v4_restart_discarded",
                        &cleanup_error.code,
                        unix_time_ms()?,
                    )
                    .map_err(|_| "resource.index_cleanup_diagnostic_failed")?;
            }
            return Ok(ResourceIndexConsumerOutcome::Failed);
        }
        if matches!(
            claim.batch.execution_mode,
            ResourceIndexStageExecutionMode::Automatic | ResourceIndexStageExecutionMode::FactsOnly
        ) && envelope.engine_version != RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION
        {
            if invocation_requires_provider_cancellation(invocation) {
                let _ = request_invocation_cancellation(llm, trace, invocation);
            }
            fail_recovered_claim(
                store,
                claim,
                "resource.staged_execution_previous_checkpoint_discarded",
            )?;
            return Ok(ResourceIndexConsumerOutcome::Failed);
        }
    }
    let inspection = inspect_temporary_index_document(
        Path::new(&claim.resource.credential_absolute_path),
        Path::new(&claim.resource.absolute_folder_path),
    );
    match inspection {
        Ok(inspection) => match recovery_inspection_decision(&inspection, claim) {
            RecoveryInspectionDecision::Complete => {
                let operation = match manager.begin_fenced_operation(fence) {
                    Ok(operation) => operation,
                    Err(_) => return defer_recovered_claim(store, claim),
                };
                if !enter_index_commit_gate(store, claim, unix_time_ms()?)? {
                    return Ok(ResourceIndexConsumerOutcome::Deferred);
                }
                complete_recovered_from_inspection(store, claim, &inspection, &operation, manager)
            }
            RecoveryInspectionDecision::SourceChanged => {
                let _operation = match manager.begin_fenced_operation(fence) {
                    Ok(operation) => operation,
                    Err(_) => return defer_recovered_claim(store, claim),
                };
                fail_recovered_claim(store, claim, "resource.index_source_changed")?;
                Ok(ResourceIndexConsumerOutcome::Failed)
            }
            RecoveryInspectionDecision::DocumentInvalid => {
                let _operation = match manager.begin_fenced_operation(fence) {
                    Ok(operation) => operation,
                    Err(_) => return defer_recovered_claim(store, claim),
                };
                fail_recovered_claim(store, claim, "resource.index_document_invalid")?;
                Ok(ResourceIndexConsumerOutcome::Failed)
            }
            RecoveryInspectionDecision::Retry => {
                if control.state == ResourceManagerIndexControlState::Committing {
                    fail_recovered_claim(store, claim, "resource.index_commit_interrupted")?;
                    return Ok(ResourceIndexConsumerOutcome::Failed);
                }
                resume_or_defer_recovered_claim(
                    store,
                    claim,
                    "resource.index_execution_interrupted",
                )
            }
        },
        Err(error)
            if matches!(
                error.kind(),
                TemporaryIndexCommitErrorKind::CredentialUnavailable
                    | TemporaryIndexCommitErrorKind::WriteFailed
            ) =>
        {
            resume_or_defer_recovered_claim(store, claim, commit_error_code(error.kind()))
        }
        Err(error) => {
            let _operation = match manager.begin_fenced_operation(fence) {
                Ok(operation) => operation,
                Err(_) => return defer_recovered_claim(store, claim),
            };
            fail_recovered_claim(store, claim, commit_error_code(error.kind()))?;
            Ok(ResourceIndexConsumerOutcome::Failed)
        }
    }
}

fn complete_recovered_from_inspection(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
    inspection: &TemporaryIndexInspection,
    operation: &ResourceManagerOperation,
    manager: &DesktopResourceManagerState,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    let projection = match projection_from_index_document(claim, inspection, unix_time_ms()?) {
        Ok(projection) => projection,
        // The credential is already committed, so a deterministic projection
        // disagreement is terminal. Reindexing may overwrite the failed
        // resource from its last complete boundary; retrying cannot change it.
        Err(()) => {
            fail_recovered_claim(store, claim, "resource.index_recovery_projection_invalid")?;
            return Ok(ResourceIndexConsumerOutcome::Failed);
        }
    };
    if manager.ensure_operation(operation).is_err() {
        return defer_recovered_claim(store, claim);
    }
    match store.complete_recovered_index_run(claim, &projection, unix_time_ms()?) {
        Ok(_) => {}
        Err(error)
            if matches!(
                error.kind(),
                ResourceIdentityErrorKind::InvalidRecord
                    | ResourceIdentityErrorKind::StorageIntegrity
            ) =>
        {
            fail_recovered_claim(store, claim, "resource.index_recovery_projection_invalid")?;
            return Ok(ResourceIndexConsumerOutcome::Failed);
        }
        Err(_) => return defer_recovered_claim(store, claim),
    }
    Ok(ResourceIndexConsumerOutcome::Completed)
}

fn handle_execution_error(
    store: &PostgresResourceIdentityStore,
    manager: &DesktopResourceManagerState,
    fence: &ResourceManagerEpochFence,
    claim: &ResourceManagerIndexClaim,
    error: DirectIndexExecutionError,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    // The confirmation transition has already durably checkpointed the
    // classification and released this claim. Never touch the stale lease or
    // reinterpret an operator wait as a retry/failure.
    if error.disposition == DirectIndexErrorDisposition::AwaitingClassificationConfirmation {
        return Ok(ResourceIndexConsumerOutcome::Deferred);
    }
    let _operation = if post_execution_transition_requires_exclusive_operation(error.disposition) {
        match manager.begin_fenced_operation(fence) {
            Ok(operation) => Some(operation),
            Err(_) => {
                return hold_claim_for_recovery(
                    store,
                    claim,
                    "resource.index_recovery_pending",
                    error.retry_after_ms,
                );
            }
        }
    } else {
        // Resuming an accepted invocation only updates the owned run and its
        // progress row. Its database claim CAS is the serialization fence; a
        // concurrent UI catalog/review operation must not strand the worker
        // lease by preventing this durable yield.
        if manager.ensure_epoch_fence(fence).is_err() {
            return hold_claim_for_recovery(
                store,
                claim,
                "resource.index_recovery_pending",
                error.retry_after_ms,
            );
        }
        None
    };
    match error.disposition {
        DirectIndexErrorDisposition::HoldForRecovery => {
            hold_claim_for_recovery(store, claim, &error.code, error.retry_after_ms)
        }
        DirectIndexErrorDisposition::DeferWithoutInvocation => {
            defer_without_invocation(store, claim, &error.code, error.retry_after_ms)
        }
        DirectIndexErrorDisposition::ResumeCurrentInvocation => {
            resume_current_invocation(store, claim, &error.code, error.retry_after_ms)
        }
        DirectIndexErrorDisposition::RetryNextInvocation => {
            retry_or_fail_claim(store, claim, &error.code, error.retry_after_ms)
        }
        DirectIndexErrorDisposition::AwaitingClassificationConfirmation => {
            Ok(ResourceIndexConsumerOutcome::Deferred)
        }
        DirectIndexErrorDisposition::ControlPaused
        | DirectIndexErrorDisposition::ControlCancelled => {
            Ok(ResourceIndexConsumerOutcome::Deferred)
        }
        DirectIndexErrorDisposition::Fail => {
            fail_claim(store, claim, &error.code)?;
            Ok(ResourceIndexConsumerOutcome::Failed)
        }
    }
}

fn post_execution_transition_requires_exclusive_operation(
    disposition: DirectIndexErrorDisposition,
) -> bool {
    !matches!(
        disposition,
        DirectIndexErrorDisposition::ResumeCurrentInvocation
            | DirectIndexErrorDisposition::HoldForRecovery
    )
}

fn defer_without_invocation(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
    code: &str,
    retry_after_ms: Option<u64>,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    let now = unix_time_ms()?;
    let next_retry = now
        .checked_add(retry_schedule_delay_ms(retry_after_ms))
        .ok_or("resource.index_retry_schedule_invalid")?;
    store
        .defer_index_run_without_attempt(claim, code, next_retry, now)
        .map_err(|_| "resource.index_retry_commit_failed")?;
    Ok(ResourceIndexConsumerOutcome::Deferred)
}

fn resume_current_invocation(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
    code: &str,
    retry_after_ms: Option<u64>,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    let now = unix_time_ms()?;
    let next_retry = now
        .checked_add(retry_schedule_delay_ms(retry_after_ms))
        .ok_or("resource.index_retry_schedule_invalid")?;
    store
        .resume_index_run_current_invocation(claim, code, next_retry, now)
        .map_err(|error| {
            resource_index_debug("resume_index_run_current_invocation", (code, error.kind()));
            "resource.index_retry_commit_failed"
        })?;
    Ok(ResourceIndexConsumerOutcome::Deferred)
}

fn hold_claim_for_recovery(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
    code: &str,
    retry_after_ms: Option<u64>,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    match claim.run.llm_invocation.as_ref() {
        Some(invocation)
            if invocation.phase == ResourceManagerIndexLlmInvocationPhase::TerminalFailed =>
        {
            retry_or_fail_claim(store, claim, code, retry_after_ms)
        }
        Some(_) => resume_current_invocation(store, claim, code, retry_after_ms),
        None => defer_without_invocation(store, claim, code, retry_after_ms),
    }
}

fn retry_or_fail_claim(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
    code: &str,
    retry_after_ms: Option<u64>,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    if matches!(
        claim.batch.execution_mode,
        ResourceIndexStageExecutionMode::FactsOnly
            | ResourceIndexStageExecutionMode::ClassificationPipeline
    ) {
        return retry_or_fail_staged_logical_call(store, claim, code, retry_after_ms);
    }
    if claim.resource.index_execution.attempt_count >= claim.resource.index_execution.max_attempts {
        fail_claim(store, claim, code)?;
        return Ok(ResourceIndexConsumerOutcome::Failed);
    }
    let now = unix_time_ms()?;
    let next_retry = now
        .checked_add(
            retry_after_ms
                .map(|value| retry_schedule_delay_ms(Some(value)))
                .unwrap_or_else(|| retry_delay_ms(claim.resource.index_execution.attempt_count)),
        )
        .ok_or("resource.index_retry_schedule_invalid")?;
    store
        .requeue_index_run(claim, code, next_retry, now)
        .map_err(|_| "resource.index_retry_commit_failed")?;
    Ok(ResourceIndexConsumerOutcome::Deferred)
}

fn retry_or_fail_staged_logical_call(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
    code: &str,
    retry_after_ms: Option<u64>,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    let invocation = claim
        .run
        .llm_invocation
        .as_ref()
        .filter(|invocation| {
            invocation.phase == ResourceManagerIndexLlmInvocationPhase::TerminalFailed
                && invocation.terminal_error_code.as_deref() == Some(code)
        })
        .ok_or("resource.index_invocation_checkpoint_invalid")?;
    let completed_calls = resource_index_effective_logical_llm_previous_started_steps(
        &invocation.request.step_id,
        invocation.previous_started_steps,
    )
    .saturating_add(1);
    if completed_calls >= RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS {
        fail_claim(store, claim, code)?;
        return Ok(ResourceIndexConsumerOutcome::Failed);
    }
    let next_call_number = completed_calls.saturating_add(1);
    let mut semantic_request = invocation.request.clone();
    semantic_request.migrate_legacy_external_scheduling_controls();
    semantic_request
        .validate_external()
        .map_err(|_| "resource.index_invocation_checkpoint_invalid")?;
    let retry_request =
        resource_index_advance_submission_retry_request(&semantic_request, next_call_number)
            .map_err(|_| "resource.index_invocation_checkpoint_invalid")?;
    let now = unix_time_ms()?;
    let retry_claim = store
        .prepare_index_run_llm_invocation(
            claim,
            &retry_request,
            completed_calls,
            invocation.generation_started_at_unix_ms,
            &invocation.context,
            now,
        )
        .map_err(|_| "resource.index_retry_commit_failed")?;
    let next_retry = now
        .checked_add(
            retry_after_ms
                .map(|value| retry_schedule_delay_ms(Some(value)))
                .unwrap_or_else(|| retry_delay_ms(completed_calls)),
        )
        .ok_or("resource.index_retry_schedule_invalid")?;
    store
        .resume_index_run_current_invocation(&retry_claim, code, next_retry, now)
        .map_err(|_| "resource.index_retry_commit_failed")?;
    Ok(ResourceIndexConsumerOutcome::Deferred)
}

fn resume_or_defer_recovered_claim(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
    code: &str,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    if let Some(failure_code) =
        recovered_invocation_fail_closed_code(claim.run.llm_invocation.as_ref())
    {
        fail_recovered_claim(store, claim, failure_code)?;
        return Ok(ResourceIndexConsumerOutcome::Failed);
    }
    match claim.run.llm_invocation.as_ref() {
        Some(invocation)
            if invocation.phase == ResourceManagerIndexLlmInvocationPhase::TerminalFailed =>
        {
            retry_or_fail_claim(
                store,
                claim,
                invocation
                    .terminal_error_code
                    .as_deref()
                    .unwrap_or("resource.index_llm_execution_failed"),
                None,
            )
        }
        Some(_) => resume_current_invocation(store, claim, code, None),
        None if claim.batch.execution_snapshot.is_legacy_unresolved()
            || claim.batch.execution_snapshot.is_legacy_frozen() =>
        {
            if claim.resource.index_execution.attempt_count
                >= claim.resource.index_execution.max_attempts
            {
                fail_recovered_claim(store, claim, code)?;
                return Ok(ResourceIndexConsumerOutcome::Failed);
            }
            let now = unix_time_ms()?;
            let next_retry = now
                .checked_add(retry_delay_ms(claim.resource.index_execution.attempt_count))
                .ok_or("resource.index_retry_schedule_invalid")?;
            store
                .requeue_legacy_interrupted_index_run(claim, code, next_retry, now)
                .map_err(|_| "resource.index_retry_commit_failed")?;
            Ok(ResourceIndexConsumerOutcome::Deferred)
        }
        None => defer_without_invocation(store, claim, code, None),
    }
}

fn defer_recovered_claim(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
) -> Result<ResourceIndexConsumerOutcome, &'static str> {
    resume_or_defer_recovered_claim(store, claim, "resource.index_recovery_pending")
}

fn recovered_invocation_fail_closed_code(
    invocation: Option<&ResourceManagerIndexLlmInvocation>,
) -> Option<&'static str> {
    invocation
        .filter(|invocation| {
            invocation.phase == ResourceManagerIndexLlmInvocationPhase::TerminalFailed
                && invocation.terminal_error_code.as_deref()
                    == Some(INDEX_AMBIGUOUS_SUBMISSION_NOT_FOUND)
        })
        .map(|_| INDEX_AMBIGUOUS_SUBMISSION_NOT_FOUND)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryInspectionDecision {
    Complete,
    SourceChanged,
    DocumentInvalid,
    Retry,
}

fn recovery_inspection_decision(
    inspection: &TemporaryIndexInspection,
    claim: &ResourceManagerIndexClaim,
) -> RecoveryInspectionDecision {
    if !document_matches_claim(inspection, claim) {
        return if !inspection_matches_source(inspection, claim) {
            RecoveryInspectionDecision::SourceChanged
        } else {
            RecoveryInspectionDecision::Retry
        };
    }
    let document = inspection
        .document
        .as_ref()
        .expect("document_matches_claim requires one document");
    let Some(expected_source_fingerprint) = recovery_expected_source_fingerprint(claim, document)
    else {
        return RecoveryInspectionDecision::DocumentInvalid;
    };
    if document
        .index_stage
        .fact_snapshot
        .as_ref()
        .is_some_and(|snapshot| {
            snapshot.source_fingerprint_sha256.as_str() != expected_source_fingerprint
        })
    {
        return RecoveryInspectionDecision::DocumentInvalid;
    }
    let inspected_at_unix_ms = claim
        .run
        .llm_invocation
        .as_ref()
        .and_then(|invocation| {
            invocation
                .context
                .get("source_inspected_at_unix_ms")
                .and_then(serde_json::Value::as_u64)
                .filter(|value| *value != 0)
                .or(Some(invocation.generation_started_at_unix_ms))
        })
        .filter(|value| *value != 0)
        .unwrap_or(document.source_snapshot.captured_at_unix_ms);
    let projection = match verify_mechanical_source_projection(
        &claim.resource,
        expected_source_fingerprint,
        inspected_at_unix_ms,
    ) {
        Ok(projection) => projection,
        Err(error) if error.kind() == TemporaryIndexCommitErrorKind::SourceChanged => {
            return RecoveryInspectionDecision::SourceChanged;
        }
        Err(_) => return RecoveryInspectionDecision::DocumentInvalid,
    };
    if !index_document_matches_mechanical_projection(document, &claim.resource, &projection) {
        RecoveryInspectionDecision::DocumentInvalid
    } else {
        RecoveryInspectionDecision::Complete
    }
}

fn recovery_expected_source_fingerprint<'a>(
    claim: &'a ResourceManagerIndexClaim,
    document: &'a ResourceIndexDocument,
) -> Option<&'a str> {
    claim
        .run
        .llm_invocation
        .as_ref()
        .and_then(|invocation| {
            invocation
                .context
                .get("source_fingerprint")
                .and_then(serde_json::Value::as_str)
        })
        .or_else(|| {
            document
                .index_stage
                .fact_snapshot
                .as_ref()
                .map(|snapshot| snapshot.source_fingerprint_sha256.as_str())
        })
        .filter(|fingerprint| {
            fingerprint.len() == 64 && fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

fn inspection_matches_source(
    inspection: &TemporaryIndexInspection,
    claim: &ResourceManagerIndexClaim,
) -> bool {
    inspection.resource_id == claim.source.resource_id
        && inspection.credential_revision == claim.source.credential_revision
        && inspection.credential_modified_at_unix_ms == claim.source.credential_modified_at_unix_ms
        && Some(inspection.credential_size_bytes) == claim.source.credential_size_bytes
        && inspection.folder_modified_at_unix_ms == claim.source.folder_modified_at_unix_ms
}

fn document_matches_claim(
    inspection: &TemporaryIndexInspection,
    claim: &ResourceManagerIndexClaim,
) -> bool {
    inspection.document.as_ref().is_some_and(|document| {
        inspection.resource_id == claim.resource.resource_id
            && claim.source.credential_revision.checked_add(1)
                == Some(inspection.credential_revision)
            && document.provenance.run_id == claim.run.run_id
            && document.source_snapshot.package_name == claim.source.package_name
            && document.source_snapshot.credential_revision == claim.source.credential_revision
            && document.source_snapshot.folder_modified_at_unix_ms
                == claim.source.folder_modified_at_unix_ms
            && document.source_snapshot.total_size_bytes == claim.source.total_size_bytes
            && document.package_script_facts.boundary_kind
                == claim.resource.script_facts.boundary_kind
            && document.package_script_facts.primary_entry_ref
                == claim.resource.script_facts.primary_entry_ref
            && document.package_script_facts.total_size_bytes == claim.source.total_size_bytes
    })
}

fn retry_delay_ms(attempt_count: u32) -> u64 {
    let shift = attempt_count.saturating_sub(1).min(5);
    INDEX_RETRY_BASE_DELAY_MS
        .saturating_mul(1_u64 << shift)
        .min(INDEX_RETRY_MAX_DELAY_MS)
}

fn retry_schedule_delay_ms(retry_after_ms: Option<u64>) -> u64 {
    retry_after_ms
        .unwrap_or(INDEX_UNACCEPTED_RETRY_DELAY_MS)
        .clamp(INDEX_RETRY_HINT_MIN_DELAY_MS, SIDECAR_MAX_RETRY_AFTER_MS)
}

fn lease_deadline(now_unix_ms: u64) -> Result<u64, &'static str> {
    now_unix_ms
        .checked_add(INDEX_WORKER_LEASE_DURATION_MS)
        .ok_or("resource.index_lease_invalid")
}

fn fail_claim(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
    code: &str,
) -> Result<(), &'static str> {
    store
        .fail_index_run(claim, code, unix_time_ms()?)
        .map(|_| ())
        .map_err(|_| "resource.index_failure_commit_failed")
}

fn fail_recovered_claim(
    store: &PostgresResourceIdentityStore,
    claim: &ResourceManagerIndexClaim,
    code: &str,
) -> Result<(), &'static str> {
    store
        .fail_recovered_index_run(claim, code, unix_time_ms()?)
        .map(|_| ())
        .map_err(|_| "resource.index_failure_commit_failed")
}

fn resolve_direct_index_route<T>(
    llm: &T,
    trace: &TraceContext,
    intent: &TemporaryDirectIndexRoute,
    operation: LlmToolboxOperation,
    required_capabilities: &[String],
) -> Result<TemporaryDirectIndexRoute, DirectIndexExecutionError>
where
    T: DirectIndexLlmPort,
{
    let request = LlmToolboxRouteRequest {
        channel_id: intent.channel_id.clone(),
        model_id: intent.model_id.clone(),
        definition_fingerprint: intent.definition_fingerprint.clone(),
        operation,
        required_capabilities: required_capabilities.to_vec(),
    };
    request
        .validate()
        .map_err(|_| execution_error("resource.index_llm_route_request_invalid"))?;
    let resolved = llm
        .resolve_route(trace, &request)
        .map_err(route_resolution_error)?;
    resolved
        .validate()
        .map_err(|_| execution_error("resource.index_llm_route_response_invalid"))?;
    let mut route = intent.clone();
    route
        .bind_resolved_route(&resolved)
        .map_err(|_| execution_error("resource.index_llm_route_mismatch"))?;
    Ok(route)
}

#[cfg(test)]
fn pipeline_step<'a>(
    snapshot: &'a ResourceIndexPipelineBatchSnapshot,
    pipeline_id: &str,
    plan_hash: &str,
    node_id: &str,
) -> Result<
    (
        &'a ResourceIndexPipelineCompiledPlan,
        &'a ResourceIndexPipelineCompiledStep,
    ),
    DirectIndexExecutionError,
> {
    let plan = std::iter::once(&snapshot.root_plan)
        .chain(&snapshot.item_plans)
        .find(|plan| plan.pipeline_id == pipeline_id && plan.plan_hash == plan_hash)
        .ok_or_else(|| execution_error("resource.index_pipeline_plan_missing"))?;
    let step = plan
        .steps
        .iter()
        .find(|step| step.node_id == node_id)
        .ok_or_else(|| execution_error("resource.index_pipeline_step_missing"))?;
    Ok((plan, step))
}

#[cfg(test)]
fn validate_pipeline_runtime_adapters(
    snapshot: &ResourceIndexPipelineBatchSnapshot,
) -> Result<(), DirectIndexExecutionError> {
    for plan in std::iter::once(&snapshot.root_plan).chain(&snapshot.item_plans) {
        for step in &plan.steps {
            let supported = match (plan.role, step.kind) {
                (
                    ResourceIndexPipelineRole::PublishedRoot,
                    ResourceIndexPipelineNodeKind::Script,
                ) => {
                    matches!(
                        step.operation.as_str(),
                        "resource.index.read_folder_snapshot"
                            | "resource.index.build_item_candidates"
                            | "resource.index.materialize_text_artifacts"
                    )
                }
                (ResourceIndexPipelineRole::PublishedRoot, ResourceIndexPipelineNodeKind::Llm) => {
                    matches!(
                        step.operation.as_str(),
                        "resource.index.classify_and_resolve_items"
                            | "resource.index.aggregate_package_semantics"
                    )
                }
                (
                    ResourceIndexPipelineRole::PublishedRoot,
                    ResourceIndexPipelineNodeKind::Policy,
                ) => {
                    matches!(
                        step.operation.as_str(),
                        "resource.index.dispatch_item_pipelines"
                            | "resource.index.validate_and_stage"
                    )
                }
                (
                    ResourceIndexPipelineRole::PublishedRoot,
                    ResourceIndexPipelineNodeKind::Commit,
                ) => step.operation == "resource.index.commit_index_package",
                (
                    ResourceIndexPipelineRole::ResourceItem,
                    ResourceIndexPipelineNodeKind::Script,
                ) => {
                    (step.operation.starts_with("resource.index.probe_")
                        && step.operation.ends_with("_local_facts"))
                        || step.operation == "resource.index.normalize_embedded_music_metadata"
                }
                (ResourceIndexPipelineRole::ResourceItem, ResourceIndexPipelineNodeKind::Llm) => {
                    !step.fields.is_empty()
                }
                (
                    ResourceIndexPipelineRole::ResourceItem,
                    ResourceIndexPipelineNodeKind::Policy,
                ) => {
                    step.operation == "resource.index.enforce_static_software_boundary"
                        || (step.operation.starts_with("resource.index.validate_")
                            && step.operation.ends_with("_item"))
                }
                (
                    ResourceIndexPipelineRole::ResourceItem,
                    ResourceIndexPipelineNodeKind::Commit,
                ) => false,
                (ResourceIndexPipelineRole::Enrichment, _) => false,
            };
            if !supported {
                return Err(execution_error(
                    "resource.index_pipeline_operation_adapter_missing",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
fn local_item_node_outputs(
    plan: &ResourceIndexPipelineCompiledPlan,
    item: &ResourceManagerResourceItem,
) -> Vec<serde_json::Value> {
    plan.steps
        .iter()
        .filter(|step| {
            matches!(
                step.kind,
                ResourceIndexPipelineNodeKind::Script | ResourceIndexPipelineNodeKind::Policy
            ) && !step.fields.is_empty()
        })
        .map(|step| {
            serde_json::json!({
                "node_id": step.node_id,
                "operation": step.operation,
                "fields": step.fields.iter().map(|field| {
                    project_local_pipeline_field_value(step, field, item)
                }).collect::<Vec<_>>(),
            })
        })
        .collect()
}

#[cfg(test)]
fn pipeline_workbench_capabilities(step: &ResourceIndexPipelineCompiledStep) -> Vec<String> {
    let mut capabilities = step
        .capability_hints
        .iter()
        .filter_map(|hint| hint.strip_prefix("workbench.").map(str::to_owned))
        .collect::<Vec<_>>();
    capabilities.sort();
    capabilities.dedup();
    capabilities
}

#[cfg(test)]
fn freeze_pipeline_route<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    default_route: &LlmToolboxRoute,
    plan: &ResourceIndexPipelineCompiledPlan,
    step: &ResourceIndexPipelineCompiledStep,
) -> Result<ResourceIndexPipelineFrozenRouteEntry, DirectIndexExecutionError> {
    if step.kind != ResourceIndexPipelineNodeKind::Llm {
        return Err(execution_error("resource.index_pipeline_route_invalid"));
    }
    let binding = step
        .execution_binding
        .clone()
        .ok_or_else(|| execution_error("resource.index_pipeline_binding_missing"))?;
    let required_capabilities = pipeline_workbench_capabilities(step);
    let resolved = match &binding {
        ResourceIndexModelBindingIntent::UseDefault => default_route.clone(),
        ResourceIndexModelBindingIntent::Explicit {
            channel_id,
            model_id,
        } => {
            let intent = TemporaryDirectIndexRoute {
                provider: TemporaryDirectIndexProvider::CompatibleChat,
                channel_id: Some(channel_id.clone()),
                model_id: Some(model_id.clone()),
                definition_fingerprint: None,
            };
            resolve_direct_index_route(
                llm,
                trace,
                &intent,
                LlmToolboxOperation::Chat,
                &required_capabilities,
            )?
            .resolved_route()
            .map_err(|_| execution_error("resource.index_pipeline_explicit_route_unresolved"))?
        }
    };
    Ok(ResourceIndexPipelineFrozenRouteEntry {
        pipeline_id: plan.pipeline_id.clone(),
        plan_hash: plan.plan_hash.clone(),
        node_id: step.node_id.clone(),
        target: ResourceIndexPipelineFrozenNodeRoute {
            binding,
            route: resolved,
            operation: LlmToolboxOperation::Chat,
            required_capabilities,
        },
    })
}

#[cfg(test)]
fn sort_and_validate_pipeline_routes(
    mut routes: Vec<ResourceIndexPipelineFrozenRouteEntry>,
) -> Result<Vec<ResourceIndexPipelineFrozenRouteEntry>, DirectIndexExecutionError> {
    routes.sort_by(|left, right| {
        left.pipeline_id
            .cmp(&right.pipeline_id)
            .then_with(|| left.plan_hash.cmp(&right.plan_hash))
            .then_with(|| left.node_id.cmp(&right.node_id))
    });
    if routes.is_empty()
        || routes.len() > yichen_resource::RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK
        || routes.windows(2).any(|pair| {
            pair[0].pipeline_id == pair[1].pipeline_id
                && pair[0].plan_hash == pair[1].plan_hash
                && pair[0].node_id == pair[1].node_id
        })
    {
        return Err(execution_error("resource.index_pipeline_routes_invalid"));
    }
    Ok(routes)
}

#[cfg(test)]
fn freeze_pipeline_classification_route<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    default_route: &LlmToolboxRoute,
) -> Result<Vec<ResourceIndexPipelineFrozenRouteEntry>, DirectIndexExecutionError> {
    snapshot
        .validate()
        .map_err(|_| execution_error("resource.index_pipeline_snapshot_invalid"))?;
    validate_pipeline_runtime_adapters(snapshot)?;
    default_route
        .validate()
        .map_err(|_| execution_error("resource.index_pipeline_default_route_invalid"))?;
    let classifier = snapshot
        .root_plan
        .steps
        .iter()
        .find(|step| step.operation == "resource.index.classify_and_resolve_items")
        .ok_or_else(|| execution_error("resource.index_pipeline_classifier_missing"))?;
    sort_and_validate_pipeline_routes(vec![freeze_pipeline_route(
        llm,
        trace,
        default_route,
        &snapshot.root_plan,
        classifier,
    )?])
}

#[cfg(test)]
fn freeze_selected_pipeline_routes<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    default_route: &LlmToolboxRoute,
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
) -> Result<Vec<ResourceIndexPipelineFrozenRouteEntry>, DirectIndexExecutionError> {
    let classification = checkpoint
        .classification
        .as_ref()
        .ok_or_else(|| execution_error("resource.index_pipeline_classification_missing"))?;
    let selected_pipeline_ids = classification
        .items
        .iter()
        .map(|item| {
            item.pipeline_id
                .clone()
                .ok_or_else(|| execution_error("resource.index_classification_invalid"))
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    let mut routes = checkpoint.frozen_routes.clone();
    let mut targets = snapshot
        .item_plans
        .iter()
        .filter(|plan| selected_pipeline_ids.contains(&plan.pipeline_id))
        .flat_map(|plan| {
            plan.steps
                .iter()
                .filter(|step| {
                    step.kind == ResourceIndexPipelineNodeKind::Llm
                        && (checkpoint.stage1_facts.is_none()
                            || !pipeline_step_replaced_by_stage1_facts(step))
                })
                .map(move |step| (plan, step))
        })
        .collect::<Vec<_>>();
    if selected_pipeline_ids.iter().any(|pipeline_id| {
        !snapshot
            .item_plans
            .iter()
            .any(|plan| &plan.pipeline_id == pipeline_id)
    }) {
        return Err(execution_error(
            "resource.index_classification_pipeline_missing",
        ));
    }
    let aggregate = snapshot
        .root_plan
        .steps
        .iter()
        .find(|step| step.operation == "resource.index.aggregate_package_semantics")
        .ok_or_else(|| execution_error("resource.index_pipeline_aggregate_missing"))?;
    targets.push((&snapshot.root_plan, aggregate));
    for (plan, step) in targets {
        if routes.iter().any(|route| {
            route.pipeline_id == plan.pipeline_id
                && route.plan_hash == plan.plan_hash
                && route.node_id == step.node_id
        }) {
            continue;
        }
        routes.push(freeze_pipeline_route(
            llm,
            trace,
            default_route,
            plan,
            step,
        )?);
    }
    sort_and_validate_pipeline_routes(routes)
}

#[cfg(test)]
fn frozen_pipeline_route(
    routes: &[ResourceIndexPipelineFrozenRouteEntry],
    plan: &ResourceIndexPipelineCompiledPlan,
    step: &ResourceIndexPipelineCompiledStep,
) -> Result<ResourceIndexPipelineFrozenNodeRoute, DirectIndexExecutionError> {
    routes
        .iter()
        .find(|route| {
            route.pipeline_id == plan.pipeline_id
                && route.plan_hash == plan.plan_hash
                && route.node_id == step.node_id
        })
        .map(|route| route.target.clone())
        .ok_or_else(|| execution_error("resource.index_pipeline_route_missing"))
}

#[cfg(test)]
fn pipeline_work(
    generation: u32,
    ordinal: u32,
    kind: ResourceIndexPipelineWorkKind,
    plan: &ResourceIndexPipelineCompiledPlan,
    step: &ResourceIndexPipelineCompiledStep,
    item_ids: Vec<String>,
    routes: &[ResourceIndexPipelineFrozenRouteEntry],
) -> Result<ResourceIndexPipelineWork, DirectIndexExecutionError> {
    let short_hash = plan
        .plan_hash
        .get(..8)
        .ok_or_else(|| execution_error("resource.index_pipeline_plan_invalid"))?;
    Ok(ResourceIndexPipelineWork {
        ordinal,
        kind,
        pipeline_id: plan.pipeline_id.clone(),
        plan_hash: plan.plan_hash.clone(),
        node_id: step.node_id.clone(),
        step_id: format!(
            "attempt-{generation}-dag-{ordinal:02}-{short_hash}-{}",
            step.node_id
        ),
        item_ids,
        frozen_route: frozen_pipeline_route(routes, plan, step)?,
    })
}

#[cfg(test)]
fn bind_pipeline_request(
    mut request: yichen_contracts::LlmToolboxSubmitRequest,
    work: &ResourceIndexPipelineWork,
) -> Result<yichen_contracts::LlmToolboxSubmitRequest, DirectIndexExecutionError> {
    request.channel_id = Some(work.frozen_route.route.channel_id.clone());
    request.model_id = Some(work.frozen_route.route.model_id.clone());
    request.definition_fingerprint = Some(work.frozen_route.route.definition_fingerprint.clone());
    request.operation = work.frozen_route.operation;
    request.required_capabilities = work.frozen_route.required_capabilities.clone();
    request
        .validate()
        .map_err(|_| execution_error("resource.index_pipeline_request_invalid"))?;
    Ok(request)
}

#[cfg(test)]
fn classification_requires_confirmation(checkpoint: &ResourceIndexPipelineRunCheckpoint) -> bool {
    checkpoint.classification.as_ref().is_some_and(|decision| {
        decision.items.iter().any(|item| {
            item.resolution == ResourceIndexItemClassificationResolution::Unresolved
                || item.needs_confirmation
                || item.pipeline_id.is_none()
                || item.classification_id.is_none()
        })
    })
}

#[cfg(test)]
fn is_confirmed_classifier_resume(
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
    invocation: &ResourceManagerIndexLlmInvocation,
) -> bool {
    invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
        && checkpoint.current_work_index == 0
        && checkpoint.work.len() == 1
        && checkpoint.work[0].kind == ResourceIndexPipelineWorkKind::Classification
        && checkpoint
            .classification
            .as_ref()
            .is_some_and(|decision| !decision.items.is_empty())
        && !classification_requires_confirmation(checkpoint)
}

#[cfg(test)]
fn advance_confirmed_classification_checkpoint<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    batch_default_route: &LlmToolboxRoute,
    generation: u32,
    checkpoint: &mut ResourceIndexPipelineRunCheckpoint,
) -> Result<(), DirectIndexExecutionError> {
    checkpoint.frozen_routes =
        freeze_selected_pipeline_routes(llm, trace, snapshot, batch_default_route, checkpoint)
            .map_err(|mut error| {
                if error.disposition == DirectIndexErrorDisposition::DeferWithoutInvocation {
                    error.disposition = DirectIndexErrorDisposition::ResumeCurrentInvocation;
                }
                error
            })?;
    extend_pipeline_work_after_classification(checkpoint, snapshot, generation)?;
    checkpoint.current_work_index = 1;
    checkpoint.repair_attempt = 0;
    checkpoint
        .validate(snapshot, batch_default_route)
        .map_err(|_| execution_error("resource.index_pipeline_checkpoint_invalid"))
}

#[cfg(test)]
fn persist_pending_classification_wait<L: DirectIndexInvocationLedger>(
    ledger: &mut L,
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    batch_default_route: &LlmToolboxRoute,
    invocation: &ResourceManagerIndexLlmInvocation,
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
    now_unix_ms: u64,
) -> Result<DirectIndexExecutionError, DirectIndexExecutionError> {
    if !classification_requires_confirmation(checkpoint) {
        return Err(execution_error(
            "resource.index_classification_confirmation_not_required",
        ));
    }
    checkpoint
        .validate_request(snapshot, batch_default_route, &invocation.request)
        .map_err(|_| execution_error("resource.index_pipeline_checkpoint_invalid"))?;
    pipeline_checkpoint_context(checkpoint)?;
    ledger.wait_for_classification_confirmation(checkpoint, now_unix_ms)?;
    Ok(llm_execution_error(
        "resource.index_waiting_for_confirmation".to_owned(),
        DirectIndexErrorDisposition::AwaitingClassificationConfirmation,
    ))
}

#[cfg(test)]
fn extend_pipeline_work_after_classification(
    checkpoint: &mut ResourceIndexPipelineRunCheckpoint,
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    generation: u32,
) -> Result<(), DirectIndexExecutionError> {
    let decision = checkpoint
        .classification
        .as_ref()
        .ok_or_else(|| execution_error("resource.index_pipeline_classification_missing"))?;
    if decision.items.iter().any(|item| {
        item.resolution == ResourceIndexItemClassificationResolution::Unresolved
            || item.needs_confirmation
            || item.pipeline_id.is_none()
            || item.classification_id.is_none()
    }) {
        return Err(execution_error(
            "resource.index_classification_confirmation_required",
        ));
    }
    let mut grouped = BTreeMap::<String, Vec<String>>::new();
    for item in &decision.items {
        let pipeline_id = item
            .pipeline_id
            .as_ref()
            .ok_or_else(|| execution_error("resource.index_classification_invalid"))?;
        grouped
            .entry(pipeline_id.clone())
            .or_default()
            .push(item.item_id.clone());
    }
    for item_ids in grouped.values_mut() {
        item_ids.sort();
        item_ids.dedup();
    }
    let staged_handoff = checkpoint.stage1_facts.is_some();
    if staged_handoff {
        checkpoint.work.clear();
    } else {
        checkpoint.work.truncate(1);
    }
    let mut ordinal = if staged_handoff { 1_u32 } else { 2_u32 };
    for plan in &snapshot.item_plans {
        let Some(item_ids) = grouped.remove(&plan.pipeline_id) else {
            continue;
        };
        for step in &plan.steps {
            if step.kind != ResourceIndexPipelineNodeKind::Llm
                || staged_handoff && pipeline_step_replaced_by_stage1_facts(step)
            {
                continue;
            }
            checkpoint.work.push(pipeline_work(
                generation,
                ordinal,
                ResourceIndexPipelineWorkKind::ItemFields,
                plan,
                step,
                item_ids.clone(),
                &checkpoint.frozen_routes,
            )?);
            ordinal = ordinal.saturating_add(1);
        }
    }
    if !grouped.is_empty() {
        return Err(execution_error(
            "resource.index_classification_pipeline_missing",
        ));
    }
    let aggregate = snapshot
        .root_plan
        .steps
        .iter()
        .find(|step| step.operation == "resource.index.aggregate_package_semantics")
        .ok_or_else(|| execution_error("resource.index_pipeline_aggregate_missing"))?;
    checkpoint.work.push(pipeline_work(
        generation,
        ordinal,
        ResourceIndexPipelineWorkKind::PackageFields,
        &snapshot.root_plan,
        aggregate,
        Vec::new(),
        &checkpoint.frozen_routes,
    )?);
    if checkpoint.work.len() > yichen_resource::RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK {
        return Err(execution_error("resource.index_pipeline_work_limit"));
    }
    Ok(())
}

#[cfg(test)]
fn pipeline_route_intent(work: &ResourceIndexPipelineWork) -> TemporaryDirectIndexRoute {
    TemporaryDirectIndexRoute {
        provider: TemporaryDirectIndexProvider::CompatibleChat,
        channel_id: Some(work.frozen_route.route.channel_id.clone()),
        model_id: Some(work.frozen_route.route.model_id.clone()),
        definition_fingerprint: Some(work.frozen_route.route.definition_fingerprint.clone()),
    }
}

#[cfg(test)]
fn pipeline_operator_rule(
    step: &ResourceIndexPipelineCompiledStep,
    user_rule: &str,
    workbench_search_frozen: bool,
) -> String {
    let network_rule = if step
        .capability_hints
        .iter()
        .any(|capability| capability == "network_search")
    {
        if workbench_search_frozen {
            " Use only the supplied Workbench search evidence. Every evidence_urls entry must be an exact supplied direct URL; do not invoke provider-native search, return search-result pages, or invent a URL."
        } else {
            " Use the selected model channel's own network-search ability when available. Return direct source URLs in evidence_urls; never return search-result pages or invent a URL."
        }
    } else {
        " Use only the supplied local facts and retained evidence; do not introduce new external claims or URLs."
    };
    format!(
        "Operation: {}. Node goal: {}.{} User indexing rule: {}",
        step.operation, step.description, network_rule, user_rule
    )
}

#[cfg(test)]
fn pipeline_item_evidence_policy(
    step: &ResourceIndexPipelineCompiledStep,
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
) -> ResourceIndexEvidencePolicy {
    if step
        .capability_hints
        .iter()
        .any(|capability| capability == "network_search")
        && checkpoint.stage1_facts.is_none()
    {
        ResourceIndexEvidencePolicy::DiscoverAndRetain
    } else {
        ResourceIndexEvidencePolicy::RetainedOnly
    }
}

#[cfg(test)]
fn staged_pipeline_uses_workbench_search(
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
    work: &ResourceIndexPipelineWork,
    step: &ResourceIndexPipelineCompiledStep,
) -> bool {
    checkpoint.stage1_facts.is_some()
        && work.kind == ResourceIndexPipelineWorkKind::ItemFields
        && step
            .capability_hints
            .iter()
            .any(|capability| capability == "network_search")
}

#[cfg(test)]
fn bounded_stage2_search_result(mut result: LlmWebSearchResult) -> LlmWebSearchResult {
    result.results.truncate(8);
    for entry in &mut result.results {
        entry.title = entry.title.chars().take(256).collect();
        entry.snippet = entry.snippet.chars().take(512).collect();
    }
    result.truncated = result.truncated || result.results.len() == 8;
    result
}

#[cfg(test)]
fn staged_pipeline_search_query(
    working: &ResourceManagerResourceInfo,
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
    item_id: &str,
    step: &ResourceIndexPipelineCompiledStep,
) -> Result<String, DirectIndexExecutionError> {
    let stage1 = checkpoint
        .stage1_facts
        .as_ref()
        .ok_or_else(|| execution_error("resource.index_pipeline_stage1_facts_invalid"))?;
    let title = stage1_known_strings(&stage1.fact_snapshot, Some(item_id), "fact.canonical_title")
        .into_iter()
        .next()
        .or_else(|| {
            stage1_known_strings(&stage1.fact_snapshot, None, "fact.canonical_title")
                .into_iter()
                .next()
        })
        .unwrap_or_else(|| working.package_name.clone());
    let query = format!("{title} {} {}", step.title, step.description)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(512)
        .collect::<String>();
    if query.trim().is_empty() {
        return Err(execution_error(
            "resource.index_pipeline_search_query_invalid",
        ));
    }
    Ok(query)
}

fn controlled_web_search<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    request: &LlmWebSearchRequest,
    failure_stage: DirectIndexErrorStage,
    control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
) -> Result<LlmWebSearchResult, DirectIndexExecutionError> {
    let cancellation = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let mut search = Some(scope.spawn(|| llm.web_search(trace, request, &cancellation)));
        loop {
            if search
                .as_ref()
                .is_some_and(std::thread::ScopedJoinHandle::is_finished)
            {
                return search
                    .take()
                    .expect("search handle remains present")
                    .join()
                    .map_err(|_| {
                        with_stage(
                            execution_error("resource.index_pipeline_search_failed"),
                            failure_stage,
                        )
                    })?
                    .map_err(|error| {
                        let disposition = if llm_retryable(error.retryability) {
                            DirectIndexErrorDisposition::RetryNextInvocation
                        } else {
                            DirectIndexErrorDisposition::Fail
                        };
                        with_stage(
                            llm_execution_error_with_retry(
                                error.code,
                                disposition,
                                error.retry_after_ms,
                            ),
                            failure_stage,
                        )
                    });
            }
            if let Err(error) = control() {
                cancellation.store(true, Ordering::Release);
                let _ = search.take().expect("search handle remains present").join();
                return Err(error);
            }
            std::thread::sleep(INDEX_SOURCE_SCAN_OPERATOR_CONTROL_INTERVAL);
        }
    })
}

fn invocation_provider_wall_time_limit(
    invocation: &ResourceManagerIndexLlmInvocation,
    stage: DirectIndexErrorStage,
) -> Duration {
    let request_timeout = invocation
        .request
        .parameters
        .get("timeout_ms")
        .and_then(serde_json::Value::as_u64)
        .map(Duration::from_millis)
        .unwrap_or(DIRECT_INDEX_TIMEOUT);
    let execution_timeout = if stage == DirectIndexErrorStage::ExternalEvidence {
        request_timeout.min(EXTERNAL_EVIDENCE_TIMEOUT)
    } else {
        request_timeout
    };
    execution_timeout.saturating_add(INDEX_PROVIDER_QUEUE_GRACE)
}

fn invocation_provider_wall_time_exhausted(
    invocation: &ResourceManagerIndexLlmInvocation,
    stage: DirectIndexErrorStage,
    observed_at_unix_ms: u64,
) -> bool {
    let limit_ms =
        u64::try_from(invocation_provider_wall_time_limit(invocation, stage).as_millis())
            .unwrap_or(u64::MAX);
    observed_at_unix_ms.saturating_sub(invocation.prepared_at_unix_ms) >= limit_ms
}

#[cfg(test)]
fn apply_staged_pipeline_workbench_search<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    working: &ResourceManagerResourceInfo,
    checkpoint: &mut ResourceIndexPipelineRunCheckpoint,
    work: &ResourceIndexPipelineWork,
    step: &ResourceIndexPipelineCompiledStep,
    control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
) -> Result<(), DirectIndexExecutionError> {
    if !staged_pipeline_uses_workbench_search(checkpoint, work, step)
        || checkpoint
            .search_evidence_by_step
            .contains_key(&work.step_id)
    {
        return Ok(());
    }
    let mut items = Vec::with_capacity(work.item_ids.len());
    for item_id in &work.item_ids {
        control()?;
        let request = LlmWebSearchRequest {
            query: staged_pipeline_search_query(working, checkpoint, item_id, step)?,
            limit: Some(8),
            region: None,
            safesearch: Some(LlmWebSearchSafeSearch::Moderate),
            time_range: None,
        };
        request
            .validate()
            .map_err(|_| execution_error("resource.index_pipeline_search_query_invalid"))?;
        let result = controlled_web_search(
            llm,
            trace,
            &request,
            DirectIndexErrorStage::General,
            control,
        )?;
        let result = bounded_stage2_search_result(result);
        result
            .validate()
            .map_err(|_| execution_error("resource.index_pipeline_search_result_invalid"))?;
        if result.query != request.query {
            return Err(execution_error(
                "resource.index_pipeline_search_result_invalid",
            ));
        }
        let retained = checkpoint
            .retained_evidence_by_item
            .get_mut(item_id)
            .ok_or_else(|| execution_error("resource.index_pipeline_evidence_invalid"))?;
        retained.extend(result.results.iter().map(|entry| entry.url.clone()));
        retained.sort();
        retained.dedup();
        items.push(ResourceIndexPipelineItemSearchEvidence {
            item_id: item_id.clone(),
            result,
        });
    }
    checkpoint.search_evidence_by_step.insert(
        work.step_id.clone(),
        ResourceIndexPipelineSearchEvidenceCheckpoint {
            step_id: work.step_id.clone(),
            pipeline_id: work.pipeline_id.clone(),
            plan_hash: work.plan_hash.clone(),
            node_id: work.node_id.clone(),
            items,
        },
    );
    Ok(())
}

#[cfg(test)]
fn pipeline_item_inputs(
    work: &ResourceIndexPipelineWork,
    plan: &ResourceIndexPipelineCompiledPlan,
    step: &ResourceIndexPipelineCompiledStep,
    working: &ResourceManagerResourceInfo,
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
) -> Result<BTreeMap<String, serde_json::Value>, DirectIndexExecutionError> {
    let dependencies = step
        .dependency_node_ids
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let mut inputs = BTreeMap::new();
    for item_id in &work.item_ids {
        let item = working
            .items
            .iter()
            .find(|item| &item.item_id == item_id)
            .ok_or_else(|| execution_error("resource.index_pipeline_item_missing"))?;
        let classification = checkpoint
            .classification
            .as_ref()
            .and_then(|classification| {
                classification
                    .items
                    .iter()
                    .find(|decision| &decision.item_id == item_id)
            })
            .ok_or_else(|| execution_error("resource.index_pipeline_classification_missing"))?;
        let previous_outputs = checkpoint
            .item_outputs
            .iter()
            .filter(|output| {
                output.pipeline_id == plan.pipeline_id
                    && dependencies.contains(output.output.node_id.as_str())
            })
            .filter_map(|output| {
                output
                    .output
                    .items
                    .iter()
                    .find(|item_output| &item_output.item_id == item_id)
                    .map(|item_output| -> Result<_, DirectIndexExecutionError> {
                        Ok(serde_json::json!({
                            "pipeline_id": output.pipeline_id,
                            "node_id": output.output.node_id,
                            "fields": compact_pipeline_fields(&item_output.fields)?,
                        }))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let retained_evidence = checkpoint
            .retained_evidence_by_item
            .get(item_id)
            .ok_or_else(|| execution_error("resource.index_pipeline_evidence_invalid"))?;
        let workbench_search_evidence = checkpoint
            .search_evidence_by_step
            .get(&work.step_id)
            .and_then(|evidence| {
                evidence
                    .items
                    .iter()
                    .find(|evidence| evidence.item_id == *item_id)
            })
            .map(|evidence| &evidence.result);
        let local_outputs = if let Some(stage1) = &checkpoint.stage1_facts {
            materialize_resource_index_item_pipeline_before_with_stage1(
                plan,
                item,
                &checkpoint.item_outputs,
                retained_evidence,
                &step.node_id,
                &stage1.fact_snapshot,
            )
        } else {
            materialize_resource_index_item_pipeline_before(
                plan,
                item,
                &checkpoint.item_outputs,
                retained_evidence,
                &step.node_id,
            )
        }
        .map_err(execution_error)?
        .nodes
        .into_iter()
        .filter(|output| {
            matches!(
                output.kind,
                ResourceIndexPipelineNodeKind::Script | ResourceIndexPipelineNodeKind::Policy
            )
        })
        .map(|output| {
            serde_json::json!({
                "node_id": output.node_id,
                "operation": output.operation,
                "fields": output.fields,
            })
        })
        .filter(|output| {
            output
                .get("node_id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|node_id| dependencies.contains(node_id))
        })
        .map(|output| compact_pipeline_value(&output))
        .collect::<Result<Vec<_>, _>>()?;
        let input = serde_json::json!({
            "package_context": {
                "package_name": working.package_name,
                "profile_id": checkpoint.profile_id,
                "boundary_kind": working.script_facts.boundary_kind,
                "primary_entry_ref": working.script_facts.primary_entry_ref,
            },
            "classification_context": {
                "classification_id": classification.classification_id,
                "pipeline_id": classification.pipeline_id,
                "confidence_basis_points": classification.confidence_basis_points,
                "rationale": classification.rationale,
            },
            "source_refs": compact_pipeline_value(&serde_json::json!(item.source_refs))?,
            "mechanical_facts": compact_pipeline_value(&serde_json::json!(item.script_facts))?,
            "validated_local_dependency_outputs": local_outputs,
            "validated_previous_node_outputs": previous_outputs,
            "workbench_search_evidence": workbench_search_evidence,
        });
        require_pipeline_json_limit(
            &input,
            PIPELINE_ITEM_CONTEXT_MAX_BYTES,
            "resource.index_pipeline_item_context_limit",
        )?;
        inputs.insert(item_id.clone(), input);
    }
    require_pipeline_json_limit(
        &serde_json::json!(inputs),
        RESOURCE_INDEX_PIPELINE_FIELD_INPUT_MAX_BYTES,
        "resource.index_pipeline_item_batch_context_limit",
    )?;
    Ok(inputs)
}

#[cfg(test)]
fn compact_pipeline_fields(
    fields: &[ResourceIndexFieldValue],
) -> Result<Vec<serde_json::Value>, DirectIndexExecutionError> {
    fields
        .iter()
        .map(|field| {
            let retained_evidence = field
                .evidence_urls
                .iter()
                .take(4)
                .cloned()
                .collect::<Vec<_>>();
            Ok(serde_json::json!({
                "field_id": field.field_id,
                "status": field.status,
                "values": field.values.iter().map(compact_pipeline_value)
                    .collect::<Result<Vec<_>, _>>()?,
                "evidence_urls": retained_evidence,
                "evidence_url_count": field.evidence_urls.len(),
                "omitted_evidence_url_count": field.evidence_urls.len().saturating_sub(4),
            }))
        })
        .collect()
}

#[cfg(test)]
fn compact_pipeline_value(
    value: &serde_json::Value,
) -> Result<serde_json::Value, DirectIndexExecutionError> {
    let encoded = serde_json::to_vec(value)
        .map_err(|_| execution_error("resource.index_pipeline_projection_invalid"))?;
    if encoded.len() <= PIPELINE_DEPENDENCY_VALUE_INLINE_MAX_BYTES {
        return Ok(value.clone());
    }
    let preview_source = value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| String::from_utf8_lossy(&encoded).into_owned());
    let preview = bounded_utf8_prefix(&preview_source, PIPELINE_DEPENDENCY_VALUE_INLINE_MAX_BYTES);
    let mut digest = Sha256::new();
    digest.update(&encoded);
    Ok(serde_json::json!({
        "projection": "bounded_preview",
        "complete": false,
        "serialized_bytes": encoded.len(),
        "sha256": format!("{:x}", digest.finalize()),
        "preview": preview,
    }))
}

#[cfg(test)]
fn bounded_utf8_prefix(value: &str, maximum_bytes: usize) -> String {
    if value.len() <= maximum_bytes {
        return value.to_owned();
    }
    let mut end = maximum_bytes.min(value.len());
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

fn require_pipeline_json_limit(
    value: &serde_json::Value,
    maximum_bytes: usize,
    error_code: &'static str,
) -> Result<(), DirectIndexExecutionError> {
    if serde_json::to_vec(value).map_or(true, |encoded| encoded.len() > maximum_bytes) {
        return Err(execution_error(error_code));
    }
    Ok(())
}

#[cfg(test)]
fn pipeline_checkpoint_context(
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
) -> Result<serde_json::Value, DirectIndexExecutionError> {
    let context = serde_json::to_value(checkpoint)
        .map_err(|_| execution_error("resource.index_pipeline_checkpoint_invalid"))?;
    require_pipeline_json_limit(
        &context,
        RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES,
        "resource.index_pipeline_checkpoint_limit",
    )?;
    Ok(context)
}

#[cfg(test)]
fn decode_pipeline_checkpoint_context(
    context: &serde_json::Value,
) -> Result<ResourceIndexPipelineRunCheckpoint, DirectIndexExecutionError> {
    decode_resource_index_pipeline_v2_checkpoint(context)
        .map_err(|error| execution_error(error.code()))
}

#[cfg(test)]
fn pipeline_item_evidence_for_work(
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
    work: &ResourceIndexPipelineWork,
) -> Result<BTreeMap<String, Vec<String>>, DirectIndexExecutionError> {
    work.item_ids
        .iter()
        .map(|item_id| {
            checkpoint
                .retained_evidence_by_item
                .get(item_id)
                .cloned()
                .map(|urls| (item_id.clone(), urls))
                .ok_or_else(|| execution_error("resource.index_pipeline_evidence_invalid"))
        })
        .collect()
}

#[cfg(test)]
fn pipeline_package_evidence(
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
) -> (Vec<serde_json::Value>, Vec<String>) {
    let mut union = BTreeSet::new();
    let by_item = checkpoint
        .retained_evidence_by_item
        .iter()
        .map(|(item_id, urls)| {
            union.extend(urls.iter().cloned());
            serde_json::json!({"item_id": item_id, "urls": urls})
        })
        .collect::<Vec<_>>();
    (by_item, union.into_iter().collect())
}

#[cfg(test)]
fn pipeline_package_input(
    working: &ResourceManagerResourceInfo,
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
) -> Result<serde_json::Value, DirectIndexExecutionError> {
    let classification = checkpoint
        .classification
        .as_ref()
        .ok_or_else(|| execution_error("resource.index_pipeline_classification_missing"))?;
    let mut item_projections = Vec::with_capacity(classification.items.len());
    for decision in &classification.items {
        let item = working
            .items
            .iter()
            .find(|item| item.item_id == decision.item_id)
            .ok_or_else(|| execution_error("resource.index_pipeline_item_missing"))?;
        let outputs = checkpoint
            .item_outputs
            .iter()
            .filter_map(|output| {
                output
                    .output
                    .items
                    .iter()
                    .find(|item| item.item_id == decision.item_id)
                    .map(|item| -> Result<_, DirectIndexExecutionError> {
                        Ok(serde_json::json!({
                            "pipeline_id": output.pipeline_id,
                            "node_id": output.output.node_id,
                            "fields": compact_pipeline_fields(&item.fields)?,
                        }))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let projection = serde_json::json!({
            "item_id": decision.item_id,
            "classification_id": decision.classification_id,
            "pipeline_id": decision.pipeline_id,
            "confidence_basis_points": decision.confidence_basis_points,
            "classification_rationale": decision.rationale,
            "source_refs": compact_pipeline_value(&serde_json::json!(item.source_refs))?,
            "mechanical_facts": compact_pipeline_value(&serde_json::json!(item.script_facts))?,
            "validated_node_outputs": outputs,
        });
        require_pipeline_json_limit(
            &projection,
            PIPELINE_ITEM_CONTEXT_MAX_BYTES,
            "resource.index_pipeline_package_item_context_limit",
        )?;
        item_projections.push(projection);
    }
    let (retained_evidence_by_item, _) = pipeline_package_evidence(checkpoint);
    let input = serde_json::json!({
        "package_context": {
            "package_name": working.package_name,
            "profile_id": checkpoint.profile_id,
            "boundary_kind": working.script_facts.boundary_kind,
            "primary_entry_ref": working.script_facts.primary_entry_ref,
        },
        "package_mechanical_facts": compact_pipeline_value(&serde_json::json!(working.script_facts))?,
        "validated_items": item_projections,
        "retained_evidence_by_item": retained_evidence_by_item,
    });
    require_pipeline_json_limit(
        &input,
        RESOURCE_INDEX_PIPELINE_FIELD_INPUT_MAX_BYTES,
        "resource.index_pipeline_package_context_limit",
    )?;
    Ok(input)
}

const CUSTOM_PIPELINE_FIELD_PREFIX: &str = "custom_fields.";

#[cfg(test)]
fn pipeline_custom_field_id(field_id: &str) -> String {
    format!("{CUSTOM_PIPELINE_FIELD_PREFIX}{field_id}")
}

#[cfg(test)]
fn package_step_with_custom_fields(
    step: &ResourceIndexPipelineCompiledStep,
    custom_fields: &[ResourceIndexCustomFieldDefinition],
) -> Result<ResourceIndexPipelineCompiledStep, DirectIndexExecutionError> {
    let mut effective = step.clone();
    let mut field_ids = effective
        .fields
        .iter()
        .map(|field| field.field.field_id.clone())
        .collect::<BTreeSet<_>>();
    for definition in custom_fields {
        definition
            .validate()
            .map_err(|_| execution_error("resource.index_custom_field_contract_invalid"))?;
        let field_id = pipeline_custom_field_id(&definition.field_id);
        if !field_ids.insert(field_id.clone()) {
            return Err(execution_error(
                "resource.index_custom_field_contract_duplicate",
            ));
        }
        let (value_type, cardinality) = match definition.format {
            ResourceIndexCustomFieldFormat::Paragraph => (
                ResourceIndexPipelineFieldValueType::LongText,
                ResourceIndexPipelineFieldCardinality::Single,
            ),
            ResourceIndexCustomFieldFormat::SingleTerm
            | ResourceIndexCustomFieldFormat::SingleChoice => (
                ResourceIndexPipelineFieldValueType::Text,
                ResourceIndexPipelineFieldCardinality::Single,
            ),
            ResourceIndexCustomFieldFormat::TermList
            | ResourceIndexCustomFieldFormat::MultiChoice => (
                ResourceIndexPipelineFieldValueType::Text,
                ResourceIndexPipelineFieldCardinality::Multiple,
            ),
        };
        let quality_rules = definition
            .options
            .chunks(8)
            .enumerate()
            .map(|(index, options)| {
                format!(
                    "Allowed options part {}: {}",
                    index.saturating_add(1),
                    serde_json::to_string(options).unwrap_or_else(|_| "[]".to_owned())
                )
            })
            .collect::<Vec<_>>();
        let field = ResourceIndexPipelineFieldContract {
            field_id,
            display_name: definition.display_name.clone(),
            explanation: definition.effective_explanation().to_owned(),
            filling_requirement: definition.instructions.clone(),
            value_type,
            cardinality,
            minimum_values: definition.min_values,
            maximum_values: definition.max_values,
            json_object_contract: None,
            scope: ResourceIndexPipelineFieldScope::ResourcePackage,
            producer: ResourceIndexPipelineFieldProducer::Llm,
            unknown_policy: ResourceIndexPipelineUnknownPolicy::Forbidden,
            evidence_requirement: ResourceIndexPipelineEvidenceRequirement::None,
            index_projection: Default::default(),
            quality_rules,
            activation_profiles: Vec::new(),
        };
        field
            .validate()
            .map_err(|_| execution_error("resource.index_custom_field_contract_invalid"))?;
        effective.fields.push(ResourceIndexPipelineCompiledField {
            prompt_projection: field.prompt_projection(),
            field,
        });
    }
    Ok(effective)
}

#[cfg(test)]
fn custom_values_from_package_output(
    output: &[ResourceIndexFieldValue],
    custom_fields: &[ResourceIndexCustomFieldDefinition],
) -> Result<BTreeMap<String, serde_json::Value>, Vec<String>> {
    let mut values = BTreeMap::new();
    let mut errors = Vec::new();
    for definition in custom_fields {
        let pipeline_id = pipeline_custom_field_id(&definition.field_id);
        let Some(field) = output.iter().find(|field| field.field_id == pipeline_id) else {
            errors.push(format!("fields.{pipeline_id}"));
            continue;
        };
        if field.status != ResourceIndexFieldValueStatus::Known {
            errors.push(format!("fields.{pipeline_id}.status"));
            continue;
        }
        let value = match definition.format {
            ResourceIndexCustomFieldFormat::Paragraph
            | ResourceIndexCustomFieldFormat::SingleTerm
            | ResourceIndexCustomFieldFormat::SingleChoice => field.values.first().cloned(),
            ResourceIndexCustomFieldFormat::TermList
            | ResourceIndexCustomFieldFormat::MultiChoice => {
                Some(serde_json::Value::Array(field.values.clone()))
            }
        };
        let Some(value) = value else {
            errors.push(format!("fields.{pipeline_id}.values"));
            continue;
        };
        if definition.validate_value(&value).is_err() {
            errors.push(format!("fields.{pipeline_id}.values"));
            continue;
        }
        values.insert(definition.field_id.clone(), value);
    }
    if errors.is_empty() && validate_resource_index_custom_values(custom_fields, &values).is_ok() {
        Ok(values)
    } else {
        if errors.is_empty() {
            errors.push("fields.custom_fields".to_owned());
        }
        Err(errors)
    }
}

#[cfg(test)]
fn pipeline_request_for_work(
    claim: &ResourceManagerIndexClaim,
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    working: &ResourceManagerResourceInfo,
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
    work: &ResourceIndexPipelineWork,
) -> Result<yichen_contracts::LlmToolboxSubmitRequest, DirectIndexExecutionError> {
    let (plan, step) = pipeline_step(snapshot, &work.pipeline_id, &work.plan_hash, &work.node_id)?;
    let max_output_tokens = effective_pipeline_max_output_tokens(&claim.batch, step);
    let request = match work.kind {
        ResourceIndexPipelineWorkKind::Classification => {
            build_resource_classification_request_from_snapshot_with_max_output_tokens(
                working,
                snapshot,
                &claim.run.run_id,
                &work.step_id,
                max_output_tokens,
            )
            .map_err(|_| execution_error("resource.index_classification_request_invalid"))?
        }
        ResourceIndexPipelineWorkKind::ItemFields => {
            let evidence = pipeline_item_evidence_for_work(checkpoint, work)?;
            build_pipeline_item_field_request_with_max_output_tokens(
                step,
                &claim.run.run_id,
                &work.step_id,
                &pipeline_item_inputs(work, plan, step, working, checkpoint)?,
                &evidence,
                &pipeline_operator_rule(
                    step,
                    &claim.batch.prompt,
                    checkpoint.stage1_facts.is_some(),
                ),
                max_output_tokens,
            )
            .map_err(|_| execution_error("resource.index_pipeline_field_request_invalid"))?
        }
        ResourceIndexPipelineWorkKind::PackageFields => {
            let effective_step = if checkpoint.stage1_facts.is_some() {
                step.clone()
            } else {
                package_step_with_custom_fields(step, &claim.batch.custom_fields)?
            };
            let (_, evidence_union) = pipeline_package_evidence(checkpoint);
            build_pipeline_field_request_with_max_output_tokens(
                &effective_step,
                &claim.run.run_id,
                &work.step_id,
                &pipeline_package_input(working, checkpoint)?,
                &evidence_union,
                &pipeline_operator_rule(
                    &effective_step,
                    &claim.batch.prompt,
                    checkpoint.stage1_facts.is_some(),
                ),
                max_output_tokens,
            )
            .map_err(|_| execution_error("resource.index_pipeline_field_request_invalid"))?
        }
    };
    bind_pipeline_request(request, work)
}

#[cfg(test)]
fn effective_pipeline_max_output_tokens(
    batch: &ResourceManagerIndexBatch,
    step: &ResourceIndexPipelineCompiledStep,
) -> u32 {
    step.max_output_tokens
        .unwrap_or(batch.default_max_output_tokens)
}

fn checkpoint_operator_control<L: DirectIndexInvocationLedger>(
    ledger: &mut L,
) -> Result<(), DirectIndexExecutionError> {
    let now_unix_ms = unix_time_ms().map_err(|_| checkpoint_error())?;
    match ledger.checkpoint_control(now_unix_ms)? {
        ResourceManagerIndexControlState::Active => Ok(()),
        ResourceManagerIndexControlState::Paused
        | ResourceManagerIndexControlState::PauseRequested => Err(llm_execution_error(
            "resource.index_paused".to_owned(),
            DirectIndexErrorDisposition::ControlPaused,
        )),
        ResourceManagerIndexControlState::Cancelled
        | ResourceManagerIndexControlState::CancelRequested => Err(llm_execution_error(
            "resource.index_cancelled".to_owned(),
            DirectIndexErrorDisposition::ControlCancelled,
        )),
        ResourceManagerIndexControlState::Committing => Err(llm_execution_error(
            "resource.index_committing".to_owned(),
            DirectIndexErrorDisposition::HoldForRecovery,
        )),
    }
}

fn invocation_linearization_gate(
    job_id: &str,
    step_id: &str,
) -> Result<InvocationLinearizationGate, DirectIndexExecutionError> {
    let gates = INVOCATION_LINEARIZATION_GATES.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut gates = gates.lock().map_err(|_| checkpoint_error())?;
    gates.retain(|_, gate| gate.strong_count() > 0);
    let key = (job_id.to_owned(), step_id.to_owned());
    if let Some(gate) = gates.get(&key).and_then(Weak::upgrade) {
        return Ok(gate);
    }
    let gate = Arc::new(Mutex::new(()));
    gates.insert(key, Arc::downgrade(&gate));
    Ok(gate)
}

fn checkpoint_invocation_control<T, L>(
    llm: &T,
    trace: &TraceContext,
    ledger: &mut L,
) -> Result<(), DirectIndexExecutionError>
where
    T: DirectIndexLlmPort,
    L: DirectIndexInvocationLedger,
{
    let result = checkpoint_operator_control(ledger);
    let Some(control_error) = result.as_ref().err() else {
        return result;
    };
    if !matches!(
        control_error.disposition,
        DirectIndexErrorDisposition::ControlPaused | DirectIndexErrorDisposition::ControlCancelled
    ) {
        return result;
    }
    let invocation_to_cancel = ledger
        .current()
        .filter(invocation_requires_provider_cancellation);
    let committed = ledger.commit_control(unix_time_ms().map_err(|_| checkpoint_error())?)?;
    if !matches!(
        (control_error.disposition, committed,),
        (
            DirectIndexErrorDisposition::ControlPaused,
            ResourceManagerIndexControlState::Paused
        ) | (
            DirectIndexErrorDisposition::ControlCancelled,
            ResourceManagerIndexControlState::Cancelled
        )
    ) {
        return Err(checkpoint_error());
    }
    if let Some(invocation) = invocation_to_cancel.as_ref() {
        // Cancellation is cleanup, not the durability gate. A timed-out or
        // unavailable provider must not keep PauseRequested/CancelRequested
        // alive across restarts.
        let _ = request_invocation_cancellation(llm, trace, invocation);
    }
    result
}

fn invocation_requires_provider_cancellation(
    invocation: &ResourceManagerIndexLlmInvocation,
) -> bool {
    match invocation.phase {
        ResourceManagerIndexLlmInvocationPhase::Submitting => true,
        ResourceManagerIndexLlmInvocationPhase::Accepted => {
            staged_invocation_is_current_in_context(invocation).unwrap_or(true)
        }
        ResourceManagerIndexLlmInvocationPhase::Prepared
        | ResourceManagerIndexLlmInvocationPhase::TerminalFailed => false,
    }
}

fn staged_invocation_is_current_in_context(
    invocation: &ResourceManagerIndexLlmInvocation,
) -> Option<bool> {
    if let Ok(envelope) = decode_resource_staged_execution_envelope(&invocation.context) {
        return match &envelope.phase {
            ResourceStagedExecutionPhase::Boundary { current_work, .. } => Some(
                envelope.binding.run_id == invocation.request.job_id
                    && current_work.as_ref().is_some_and(|work| {
                        resource_index_submission_semantic_step_id(&invocation.request.step_id)
                            == work.step_id
                    }),
            ),
            ResourceStagedExecutionPhase::Facts { checkpoint, .. }
            | ResourceStagedExecutionPhase::FactUnits { checkpoint, .. } => {
                staged_facts_invocation_is_current(checkpoint, &invocation.request)
            }
            ResourceStagedExecutionPhase::FactUnitsV4 { .. } => {
                yichen_resource::staged_execution_envelope::next_resource_staged_fact_research_request(
                    &envelope,
                )
                .ok()
                .map(|request| request == invocation.request)
            }
            ResourceStagedExecutionPhase::BoundaryReviewReady { .. }
            | ResourceStagedExecutionPhase::ReviewReady { .. } => Some(false),
            // Pipeline checkpoints predate this distinction. Keep their
            // conservative cancellation behavior until their active action is
            // represented explicitly in the durable envelope.
            ResourceStagedExecutionPhase::Pipeline { .. } => None,
        };
    }
    ResourceStagedIndexCheckpoint::decode(&invocation.context)
        .ok()
        .and_then(|checkpoint| staged_facts_invocation_is_current(&checkpoint, &invocation.request))
}

fn staged_facts_invocation_is_current(
    checkpoint: &ResourceStagedIndexCheckpoint,
    invocation_request: &LlmToolboxSubmitRequest,
) -> Option<bool> {
    match checkpoint.next_action() {
        Ok(ResourceStagedIndexAction::SubmitLlm { request, .. }) => Some(
            request.job_id == invocation_request.job_id
                && resource_index_request_matches_submission_variant(&request, invocation_request),
        ),
        Ok(
            ResourceStagedIndexAction::WebSearch { .. }
            | ResourceStagedIndexAction::CommitFacts { .. }
            | ResourceStagedIndexAction::BeginClassificationPipelines { .. }
            | ResourceStagedIndexAction::Completed { .. },
        ) => Some(false),
        Err(_) if checkpoint.failure.is_some() => Some(false),
        Err(_) => None,
    }
}

fn cancel_invocation_and_confirm<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    invocation: &ResourceManagerIndexLlmInvocation,
) -> Result<(), DirectIndexExecutionError> {
    let poll = match request_invocation_cancellation(llm, trace, invocation)? {
        Some(poll) => poll,
        None => return Ok(()),
    };
    if cancellation_result_confirms_stop(&poll)? {
        Ok(())
    } else {
        Err(llm_execution_error(
            "resource.index_llm_cancel_release_in_progress".to_owned(),
            DirectIndexErrorDisposition::HoldForRecovery,
        ))
    }
}

fn request_invocation_cancellation<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    invocation: &ResourceManagerIndexLlmInvocation,
) -> Result<Option<LlmToolboxPollResult>, DirectIndexExecutionError> {
    let job_ref = LlmToolboxJobRef {
        job_id: invocation.request.job_id.clone(),
        step_id: invocation.request.step_id.clone(),
    };
    // Break a blocking host-side submit/poll exchange before waiting for the
    // submit/cancel linearization gate. Provider cleanup still runs under the
    // gate, so cancellation cannot race a not-yet-accepted submission.
    llm.interrupt(&job_ref);
    let gate =
        invocation_linearization_gate(&invocation.request.job_id, &invocation.request.step_id)?;
    let _linearized = gate.lock().map_err(|_| checkpoint_error())?;
    request_invocation_cancellation_linearized(llm, trace, invocation)
}

pub(crate) fn cancel_index_batch_invocations(
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    actor_id: &str,
    trace: &TraceContext,
    invocations: &[ResourceManagerIndexLlmInvocation],
) -> bool {
    let actor_llm = ActorPinnedDirectIndexLlm {
        workbench,
        actor_id,
    };
    let mut released = true;
    for invocation in invocations
        .iter()
        .filter(|invocation| invocation_requires_provider_cancellation(invocation))
    {
        if cancel_invocation_and_confirm(&actor_llm, trace, invocation).is_err() {
            released = false;
        }
    }
    released
}

fn request_invocation_cancellation_linearized<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    invocation: &ResourceManagerIndexLlmInvocation,
) -> Result<Option<LlmToolboxPollResult>, DirectIndexExecutionError> {
    let job_ref = LlmToolboxJobRef {
        job_id: invocation.request.job_id.clone(),
        step_id: invocation.request.step_id.clone(),
    };
    let poll = match llm.cancel(trace, &job_ref) {
        Ok(poll) => poll,
        Err(error)
            if invocation.phase == ResourceManagerIndexLlmInvocationPhase::Submitting
                && error.code == "llm.workbench.invocation_not_found" =>
        {
            // The tracked submit exchange was interrupted before Workbench
            // accepted it, so there is no provider call left to release.
            return Ok(None);
        }
        Err(_) => {
            return Err(llm_execution_error(
                "resource.index_llm_cancel_failed".to_owned(),
                DirectIndexErrorDisposition::HoldForRecovery,
            ));
        }
    };
    if poll.job_id != job_ref.job_id || poll.step_id != job_ref.step_id {
        return Err(llm_execution_error(
            "resource.index_llm_cancel_result_invalid".to_owned(),
            DirectIndexErrorDisposition::HoldForRecovery,
        ));
    }
    poll.validate().map_err(|_| {
        llm_execution_error(
            "resource.index_llm_cancel_result_invalid".to_owned(),
            DirectIndexErrorDisposition::HoldForRecovery,
        )
    })?;
    Ok(Some(poll))
}

fn cancellation_result_confirms_stop(
    poll: &LlmToolboxPollResult,
) -> Result<bool, DirectIndexExecutionError> {
    match (
        poll.provider_interrupted,
        poll.resources_released,
        poll.cancellation_diagnostic.as_deref(),
    ) {
        (Some(true), Some(true), _) => Ok(true),
        (Some(true), Some(false), Some("llm.ollama_unload_deferred_active_leases")) => {
            // This invocation is stopped. A sibling lease still owns the
            // shared model and will perform the deferred unload.
            Ok(true)
        }
        (Some(false), Some(false), Some("llm.provider_abort_in_progress"))
            if poll.state == LlmToolboxPollState::Pending =>
        {
            Ok(false)
        }
        _ => Err(llm_execution_error(
            "resource.index_llm_cancel_release_unconfirmed".to_owned(),
            DirectIndexErrorDisposition::HoldForRecovery,
        )),
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
fn discover_source_for_execution(
    resource: &ResourceManagerResourceInfo,
    inspected_at_unix_ms: u64,
    mut control: impl FnMut() -> Result<(), DirectIndexExecutionError>,
) -> Result<ResourceItemDiscoveryProjection, DirectIndexExecutionError> {
    let rediscovery_input = prepare_resource_item_rediscovery_input(resource)
        .map_err(|error| resource_item_discovery_execution_error(error.kind()))?;
    let mut interruption = None;
    let projection = discover_resource_item_candidates_with_fingerprint_controlled(
        &rediscovery_input,
        inspected_at_unix_ms,
        || match control() {
            Ok(()) => true,
            Err(error) => {
                interruption = Some(error);
                false
            }
        },
    );
    match projection {
        Ok(projection) => Ok(projection),
        Err(error) if error.kind() == ResourceItemDiscoveryErrorKind::Interrupted => {
            Err(interruption
                .unwrap_or_else(|| execution_error("resource.index_source_scan_interrupted")))
        }
        Err(error) => Err(resource_item_discovery_execution_error(error.kind())),
    }
}

#[cfg(test)]
fn resource_item_discovery_execution_error(
    kind: ResourceItemDiscoveryErrorKind,
) -> DirectIndexExecutionError {
    match kind {
        ResourceItemDiscoveryErrorKind::EntryLimitExceeded => {
            execution_error("resource.index_source_entry_limit_exceeded")
        }
        ResourceItemDiscoveryErrorKind::DepthLimitExceeded => {
            execution_error("resource.index_source_depth_limit_exceeded")
        }
        ResourceItemDiscoveryErrorKind::InvalidRequest
        | ResourceItemDiscoveryErrorKind::SourceUnavailable
        | ResourceItemDiscoveryErrorKind::ProjectionInvalid => {
            execution_error("resource.index_mechanical_projection_invalid")
        }
        ResourceItemDiscoveryErrorKind::Interrupted => {
            execution_error("resource.index_source_scan_interrupted")
        }
    }
}

fn normalize_scan_control_error(
    mut error: DirectIndexExecutionError,
    invocation_exists: bool,
) -> DirectIndexExecutionError {
    if !matches!(
        error.disposition,
        DirectIndexErrorDisposition::ControlPaused | DirectIndexErrorDisposition::ControlCancelled
    ) {
        error.disposition = if invocation_exists {
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        } else {
            DirectIndexErrorDisposition::DeferWithoutInvocation
        };
    }
    error
}

fn staged_checkpoint_context(
    checkpoint: &ResourceStagedIndexCheckpoint,
) -> Result<serde_json::Value, DirectIndexExecutionError> {
    let context = checkpoint
        .encode()
        .map_err(|_| execution_error("resource.staged_index_checkpoint_invalid"))?;
    require_pipeline_json_limit(
        &context,
        RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES,
        "resource.index_pipeline_checkpoint_limit",
    )?;
    Ok(context)
}

fn next_staged_index_action(
    checkpoint: &ResourceStagedIndexCheckpoint,
) -> Result<ResourceStagedIndexAction, DirectIndexExecutionError> {
    match checkpoint.next_action() {
        Ok(action) => Ok(action),
        Err(error) => match checkpoint.failure.as_ref() {
            Some(failure) => {
                let error =
                    llm_execution_error(failure.code.clone(), DirectIndexErrorDisposition::Fail);
                if checkpoint.searches.iter().any(|search| {
                    search.step_id == failure.step_id
                        && search.failure_count == RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES
                        && search.last_error_code.as_deref() == Some(failure.code.as_str())
                        && search.result.is_none()
                }) {
                    Err(with_stage(error, DirectIndexErrorStage::WebSearch))
                } else {
                    Err(error)
                }
            }
            None => Err(execution_error(error.code())),
        },
    }
}

fn staged_candidate_names(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut observed = BTreeSet::new();
    values
        .into_iter()
        .map(|value| value.trim().to_owned())
        .filter(|value| {
            !value.is_empty() && value.chars().count() <= 255 && observed.insert(value.clone())
        })
        .take(RESOURCE_FACT_STAGE_MAX_CANDIDATE_NAMES)
        .collect()
}

fn staged_direct_child_context(
    working: &ResourceManagerResourceInfo,
    item: &ResourceManagerResourceItem,
) -> Result<(Vec<String>, Option<u32>), DirectIndexExecutionError> {
    let Some(expected_total) = item
        .script_facts
        .lightweight_technical
        .as_ref()
        .and_then(|facts| facts.direct_child_count)
    else {
        return Ok((Vec::new(), None));
    };
    if item.source_refs.len() != 1 {
        return Err(execution_error(
            "resource.staged_index_directory_source_binding_invalid",
        ));
    }
    let scan = scan_resource_boundary_with_ignored_root_entry_names(
        Path::new(&working.absolute_folder_path),
        Path::new(&item.source_refs[0].relative_ref),
        std::slice::from_ref(&working.credential_file_name),
    )
    .map_err(|_| execution_error("resource.staged_index_direct_child_scan_failed"))?;
    let actual_total = u32::try_from(scan.entries.len())
        .map_err(|_| execution_error("resource.staged_index_direct_child_count_invalid"))?;
    if actual_total != expected_total {
        return Err(execution_error("resource.index_source_changed"));
    }
    let names = scan
        .entries
        .into_iter()
        .take(RESOURCE_FACT_STAGE_DIRECT_CHILD_NAME_SAMPLE)
        .map(|entry| entry.name)
        .collect();
    Ok((names, Some(actual_total)))
}

fn staged_mechanical_input(
    working: &ResourceManagerResourceInfo,
    package_reference_context: &[ResourceFactPackageReferenceItem],
) -> Result<ResourceFactMechanicalInput, DirectIndexExecutionError> {
    let package_candidate_names = staged_candidate_names([working.package_name.clone()]);
    let mut items = working.items.clone();
    items.sort_by(|left, right| left.item_id.cmp(&right.item_id));
    let items = items
        .into_iter()
        .map(|item| {
            let (direct_child_name_sample, direct_child_total_count) =
                staged_direct_child_context(working, &item)?;
            let mut candidates = Vec::new();
            if let Some(name) = item.llm_semantics.name.clone() {
                candidates.push(name);
            }
            candidates.extend(item.source_labels.iter().cloned());
            for source in &item.source_refs {
                let path = Path::new(&source.relative_ref);
                if let Some(stem) = path.file_stem().and_then(|value| value.to_str()) {
                    candidates.push(stem.to_owned());
                }
                if let Some(name) = path.file_name().and_then(|value| value.to_str()) {
                    candidates.push(name.to_owned());
                }
            }
            Ok(ResourceFactMechanicalItemInput {
                item_id: item.item_id,
                candidate_names: staged_candidate_names(candidates),
                item_instruction: item.indexing_note,
                direct_child_name_sample,
                direct_child_total_count,
                source_refs: item.source_refs,
                script_facts: item.script_facts,
            })
        })
        .collect::<Result<Vec<_>, DirectIndexExecutionError>>()?;
    let input = ResourceFactMechanicalInput {
        package_candidate_names,
        package_script_facts: working.script_facts.clone(),
        package_reference_context: package_reference_context.to_vec(),
        items,
    };
    serde_json::to_value(&input)
        .map_err(|_| execution_error("resource.staged_index_mechanical_input_invalid"))?;
    Ok(input)
}

pub(crate) fn staged_pipeline_bindings(
    snapshot: &ResourceIndexPipelineBatchSnapshot,
) -> (
    Vec<ResourceFactClassificationOption>,
    Vec<ResourceStagedClassificationPipelineBinding>,
) {
    let mut plans = snapshot.item_plans.iter().collect::<Vec<_>>();
    plans.sort_by(|left, right| left.classification_id.cmp(&right.classification_id));
    let options = if snapshot.classification_definitions.is_empty() {
        plans
            .iter()
            .map(|plan| ResourceFactClassificationOption {
                classification_id: plan.classification_id.clone(),
                display_name: if plan.display_name.trim().is_empty() {
                    plan.classification_id.clone()
                } else {
                    plan.display_name.clone()
                },
                explanation: if plan.classification_description.trim().is_empty() {
                    format!("Registered classification pipeline {}", plan.pipeline_id)
                } else {
                    plan.classification_description.clone()
                },
            })
            .collect()
    } else {
        snapshot
            .classification_definitions
            .iter()
            .map(|definition| ResourceFactClassificationOption {
                classification_id: definition.classification_id.clone(),
                display_name: definition.display_name.clone(),
                explanation: definition.explanation.clone(),
            })
            .collect()
    };
    let bindings = plans
        .into_iter()
        .map(|plan| ResourceStagedClassificationPipelineBinding {
            classification_id: plan.classification_id.clone(),
            pipeline_id: plan.pipeline_id.clone(),
            pipeline_version: u64::from(plan.pipeline_version),
            plan_hash: plan.plan_hash.clone(),
        })
        .collect();
    (options, bindings)
}

fn staged_fact_revisions(
    claim: &ResourceManagerIndexClaim,
) -> Result<(u64, u64), DirectIndexExecutionError> {
    let inspection = inspect_temporary_index_document(
        Path::new(&claim.resource.credential_absolute_path),
        Path::new(&claim.resource.absolute_folder_path),
    )
    .map_err(|_| execution_error("resource.staged_index_existing_document_unavailable"))?;
    let snapshot = inspection
        .document
        .as_ref()
        .and_then(|document| document.index_stage.fact_snapshot.as_ref());
    let revision = snapshot.map_or(1, |snapshot| snapshot.revision.saturating_add(1));
    let generation = snapshot.map_or(1, |snapshot| snapshot.generation.saturating_add(1));
    if revision == 0 || generation == 0 {
        return Err(execution_error(
            "resource.staged_index_fact_revision_invalid",
        ));
    }
    Ok((revision, generation))
}

fn load_verified_stage1_facts_for_classification(
    inspection: &TemporaryIndexInspection,
    claim: &ResourceManagerIndexClaim,
    current_source_fingerprint: &str,
    current_mechanical_input: &ResourceFactMechanicalInput,
) -> Result<
    (
        yichen_contracts::ResourceIndexFactSnapshot,
        yichen_contracts::ResourceIndexFactsReceipt,
    ),
    DirectIndexExecutionError,
> {
    if inspection.resource_id != claim.source.resource_id
        || inspection.credential_revision != claim.source.credential_revision
        || inspection.credential_updated_at_unix_ms != claim.resource.credential_updated_at_unix_ms
        || inspection.credential_modified_at_unix_ms != claim.source.credential_modified_at_unix_ms
        || Some(inspection.credential_size_bytes) != claim.source.credential_size_bytes
        || inspection.folder_modified_at_unix_ms != claim.source.folder_modified_at_unix_ms
    {
        return Err(execution_error(
            "resource.staged_index_existing_document_source_changed",
        ));
    }
    let document = inspection
        .document
        .as_ref()
        .ok_or_else(|| execution_error("resource.staged_index_fact_snapshot_missing"))?;
    let fact_snapshot = document
        .index_stage
        .fact_snapshot
        .as_ref()
        .ok_or_else(|| execution_error("resource.staged_index_fact_snapshot_missing"))?;
    let facts_receipt = document
        .index_stage
        .receipts
        .facts
        .as_ref()
        .ok_or_else(|| execution_error("resource.staged_index_fact_receipt_missing"))?;
    let current_item_ids = current_mechanical_input
        .items
        .iter()
        .map(|item| item.item_id.clone())
        .collect::<Vec<_>>();
    let document_mechanical_items = document
        .items
        .iter()
        .map(|item| (item.item_id.as_str(), &item.source_refs, &item.script_facts))
        .collect::<Vec<_>>();
    let current_mechanical_items = current_mechanical_input
        .items
        .iter()
        .map(|item| (item.item_id.as_str(), &item.source_refs, &item.script_facts))
        .collect::<Vec<_>>();
    let digest = fact_snapshot
        .canonical_sha256()
        .map_err(|_| execution_error("resource.staged_index_fact_snapshot_invalid"))?;
    let authoritative_package_name = Path::new(&claim.resource.absolute_folder_path)
        .file_name()
        .and_then(|name| name.to_str());
    if !matches!(
        authoritative_package_name,
        Some(package_name)
            if document.source_snapshot.package_name == package_name
                || document.source_snapshot.package_name == claim.source.package_name
    ) || document.source_snapshot.credential_revision == 0
        || document.source_snapshot.credential_revision != fact_snapshot.credential_revision
        || document.source_snapshot.credential_revision > claim.source.credential_revision
        || document.source_snapshot.total_size_bytes != claim.source.total_size_bytes
        || document.package_script_facts != current_mechanical_input.package_script_facts
        || document_mechanical_items != current_mechanical_items
        || fact_snapshot.source_fingerprint_sha256 != current_source_fingerprint
        || fact_snapshot.item_ids != current_item_ids
        || facts_receipt.status != ResourceIndexStageReceiptStatus::Completed
        || facts_receipt.fact_snapshot_revision != fact_snapshot.revision
        || facts_receipt.fact_snapshot_sha256 != digest
    {
        return Err(execution_error(
            "resource.staged_index_existing_document_lineage_invalid",
        ));
    }
    Ok((fact_snapshot.clone(), facts_receipt.clone()))
}

#[cfg(test)]
enum StagedPipelineHandoff {
    Prepared,
    NoWork,
}

fn staged_envelope_context(
    envelope: &ResourceStagedExecutionEnvelope,
) -> Result<serde_json::Value, DirectIndexExecutionError> {
    encode_resource_staged_execution_envelope(envelope)
        .map_err(|error| execution_error(error.code()))
}

fn staged_facts_context(
    envelope: Option<&ResourceStagedExecutionEnvelope>,
    checkpoint: &ResourceStagedIndexCheckpoint,
) -> Result<serde_json::Value, DirectIndexExecutionError> {
    match envelope {
        Some(envelope) => match &envelope.phase {
            ResourceStagedExecutionPhase::Facts {
                checkpoint: persisted,
                ..
            } if persisted == checkpoint => staged_envelope_context(envelope),
            ResourceStagedExecutionPhase::FactUnits {
                checkpoint: persisted,
                ..
            } if persisted == checkpoint => staged_envelope_context(envelope),
            _ => Err(execution_error(
                "resource.staged_execution_facts_checkpoint_invalid",
            )),
        },
        None => staged_checkpoint_context(checkpoint),
    }
}

fn advance_staged_facts_context(
    envelope: &mut Option<ResourceStagedExecutionEnvelope>,
    checkpoint: &ResourceStagedIndexCheckpoint,
) -> Result<serde_json::Value, DirectIndexExecutionError> {
    match envelope {
        Some(envelope) => {
            match envelope.phase {
                ResourceStagedExecutionPhase::FactUnits { .. } => {
                    update_resource_staged_fact_unit_checkpoint(envelope, checkpoint.clone())
                }
                _ => update_resource_staged_facts_checkpoint(envelope, checkpoint.clone()),
            }
            .map_err(|error| execution_error(error.code()))?;
            staged_envelope_context(envelope)
        }
        None => staged_checkpoint_context(checkpoint),
    }
}

#[allow(clippy::large_enum_variant)]
enum StagedWebSearchFailureCheckpoint {
    Retry(DirectIndexExecutionError),
    Exhausted {
        checkpoint: ResourceStagedIndexCheckpoint,
        envelope: Option<ResourceStagedExecutionEnvelope>,
    },
}

fn staged_model_failure_can_freeze<L: DirectIndexInvocationLedger>(
    ledger: &L,
    error: &DirectIndexExecutionError,
) -> bool {
    error.stage == DirectIndexErrorStage::General
        && matches!(
            error.disposition,
            DirectIndexErrorDisposition::RetryNextInvocation | DirectIndexErrorDisposition::Fail
        )
        && staged_model_execution_failure_code(&error.code)
        && ledger.current().is_some_and(|invocation| {
            invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
        })
}

fn staged_model_execution_failure_code(code: &str) -> bool {
    code.starts_with("llm.provider.")
        || matches!(
            code,
            "resource.index_llm_execution_failed"
                | "resource.index_accepted_invocation_not_found"
                | "resource.index_llm_poll_result_invalid"
                | "resource.index_llm_output_invalid"
        )
}

fn staged_invocation_can_consume_accepted_not_found(context: &serde_json::Value) -> bool {
    decode_resource_staged_execution_envelope(context).is_ok_and(|envelope| {
        matches!(
            envelope.phase,
            ResourceStagedExecutionPhase::Boundary { .. }
                | ResourceStagedExecutionPhase::Facts { .. }
                | ResourceStagedExecutionPhase::FactUnits { .. }
        )
    })
}

fn staged_semantic_retry_backoff(repair_attempt: u8) -> Option<Duration> {
    match repair_attempt {
        1 => Some(Duration::from_secs(2)),
        2 => Some(Duration::from_secs(4)),
        _ => None,
    }
}

fn wait_for_staged_semantic_retry_backoff(
    repair_attempt: u8,
    control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
) -> Result<(), DirectIndexExecutionError> {
    let Some(backoff) = staged_semantic_retry_backoff(repair_attempt) else {
        return Ok(());
    };
    control()?;
    if cfg!(test) {
        return Ok(());
    }
    let deadline = Instant::now() + backoff;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(remaining.min(Duration::from_millis(100)));
        control()?;
    }
    Ok(())
}

fn checkpoint_staged_facts_web_search_failure<L: DirectIndexInvocationLedger>(
    ledger: &mut L,
    checkpoint: &ResourceStagedIndexCheckpoint,
    staged_envelope: &Option<ResourceStagedExecutionEnvelope>,
    expected_state_revision: u64,
    step_id: &str,
    mut error: DirectIndexExecutionError,
) -> Result<StagedWebSearchFailureCheckpoint, DirectIndexExecutionError> {
    if error.stage != DirectIndexErrorStage::WebSearch {
        return Ok(StagedWebSearchFailureCheckpoint::Retry(error));
    }
    let expected_context = ledger
        .current()
        .ok_or_else(|| execution_error("resource.index_invocation_checkpoint_missing"))?
        .context;
    let mut next = checkpoint.clone();
    let disposition = next
        .apply_web_search_failure(
            expected_state_revision,
            step_id,
            &error.code,
            unix_time_ms().map_err(|_| checkpoint_error())?,
        )
        .map_err(|runtime_error| execution_error(runtime_error.code()))?;
    let mut next_envelope = staged_envelope.clone();
    let next_context = advance_staged_facts_context(&mut next_envelope, &next)?;
    ledger.checkpoint_accepted_context(
        &expected_context,
        &next_context,
        unix_time_ms().map_err(|_| checkpoint_error())?,
    )?;
    match disposition {
        ResourceStagedWebSearchFailureDisposition::RetryPending { .. } => {
            error.disposition = DirectIndexErrorDisposition::ResumeCurrentInvocation;
            Ok(StagedWebSearchFailureCheckpoint::Retry(error))
        }
        ResourceStagedWebSearchFailureDisposition::Exhausted { .. } => {
            Ok(StagedWebSearchFailureCheckpoint::Exhausted {
                checkpoint: next,
                envelope: next_envelope,
            })
        }
    }
}

fn envelope_boundary_handoff(
    envelope: Option<&ResourceStagedExecutionEnvelope>,
) -> Option<&yichen_resource::staged_execution_envelope::ResourceStagedBoundaryHandoff> {
    match envelope.map(|envelope| &envelope.phase) {
        Some(ResourceStagedExecutionPhase::Facts { boundary, .. })
        | Some(ResourceStagedExecutionPhase::FactUnits { boundary, .. })
        | Some(ResourceStagedExecutionPhase::FactUnitsV4 { boundary, .. })
        | Some(ResourceStagedExecutionPhase::BoundaryReviewReady { boundary })
        | Some(ResourceStagedExecutionPhase::ReviewReady { boundary, .. })
        | Some(ResourceStagedExecutionPhase::Pipeline { boundary, .. }) => Some(boundary),
        _ => None,
    }
}

#[cfg(test)]
fn attach_boundary_verification(
    mut prepared: PreparedDirectIndex,
    envelope: Option<&ResourceStagedExecutionEnvelope>,
) -> Result<PreparedDirectIndex, DirectIndexExecutionError> {
    let Some(boundary) = envelope_boundary_handoff(envelope) else {
        return Ok(prepared);
    };
    prepared.document.index_stage.boundary_review = boundary.review.clone();
    prepared
        .document
        .validate()
        .map_err(|_| execution_error("resource.index_document_invalid"))?;
    prepared.source_fingerprint = boundary.projection.source_fingerprint_sha256.clone();
    Ok(prepared)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn prepare_staged_pipeline_handoff<T, L>(
    llm: &T,
    trace: &TraceContext,
    claim: &ResourceManagerIndexClaim,
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    working: &ResourceManagerResourceInfo,
    source_fingerprint: &str,
    batch_default_route: &LlmToolboxRoute,
    fact_snapshot: yichen_contracts::ResourceIndexFactSnapshot,
    facts_receipt: yichen_contracts::ResourceIndexFactsReceipt,
    staged_envelope: Option<&ResourceStagedExecutionEnvelope>,
    now_unix_ms: u64,
    control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
    ledger: &mut L,
) -> Result<StagedPipelineHandoff, DirectIndexExecutionError>
where
    T: DirectIndexLlmPort,
    L: DirectIndexInvocationLedger,
{
    let mut items = Vec::with_capacity(fact_snapshot.classifications.len());
    for fact in &fact_snapshot.classifications {
        let effective = fact.effective();
        let classification_id = effective
            .classification_id
            .clone()
            .ok_or_else(|| execution_error("resource.staged_index_classification_not_resolved"))?;
        let Some(plan) = snapshot
            .item_plans
            .iter()
            .find(|plan| plan.classification_id == classification_id)
        else {
            continue;
        };
        items.push(yichen_resource::ResourceIndexItemClassificationDecision {
            item_id: fact.item_id.clone(),
            resolution: ResourceIndexItemClassificationResolution::Resolved,
            pipeline_id: Some(plan.pipeline_id.clone()),
            classification_id: Some(classification_id),
            confidence_basis_points: effective.confidence_basis_points.map_or(0, u32::from),
            needs_confirmation: false,
            rationale: effective
                .rationale
                .clone()
                .unwrap_or_else(|| "Resolved by Stage 1 facts".to_owned()),
        });
    }
    items.sort_by(|left, right| left.item_id.cmp(&right.item_id));
    if items.is_empty() {
        return Ok(StagedPipelineHandoff::NoWork);
    }
    let classification = yichen_resource::ResourceIndexClassificationDecision {
        profile_id: snapshot.profile_id.clone(),
        items,
    };
    let binding = ResourceIndexPipelineStage1FactsBinding {
        execution_mode: claim.batch.execution_mode,
        fact_snapshot,
        facts_receipt,
    };
    let mut checkpoint = ResourceIndexPipelineRunCheckpoint::new_from_stage1_facts(
        snapshot,
        source_fingerprint.to_owned(),
        Vec::new(),
        classification,
        binding,
        Vec::new(),
    );
    checkpoint.frozen_routes =
        freeze_selected_pipeline_routes(llm, trace, snapshot, batch_default_route, &checkpoint)?;
    extend_pipeline_work_after_classification(
        &mut checkpoint,
        snapshot,
        claim.resource.index_execution.attempt_count,
    )?;
    checkpoint
        .validate(snapshot, batch_default_route)
        .map_err(|_| execution_error("resource.index_pipeline_checkpoint_invalid"))?;
    let work = checkpoint
        .current_work()
        .cloned()
        .ok_or_else(|| execution_error("resource.index_pipeline_work_missing"))?;
    let (_, step) = pipeline_step(snapshot, &work.pipeline_id, &work.plan_hash, &work.node_id)?;
    apply_staged_pipeline_workbench_search(
        llm,
        trace,
        working,
        &mut checkpoint,
        &work,
        step,
        control,
    )?;
    checkpoint
        .validate(snapshot, batch_default_route)
        .map_err(|_| execution_error("resource.index_pipeline_checkpoint_invalid"))?;
    let request = pipeline_request_for_work(claim, snapshot, working, &checkpoint, &work)?;
    let next_context = if let Some(envelope) = staged_envelope {
        let mut next_envelope = envelope.clone();
        transition_resource_staged_execution_to_pipeline(&mut next_envelope, checkpoint.clone())
            .map_err(|error| execution_error(error.code()))?;
        staged_envelope_context(&next_envelope)?
    } else {
        pipeline_checkpoint_context(&checkpoint)?
    };
    match ledger.current() {
        Some(invocation)
            if invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted =>
        {
            ledger.rotate_completed_v3_invocation(
                &invocation.context,
                &request,
                &next_context,
                now_unix_ms,
            )
        }
        None => ledger.prepare(&request, 0, now_unix_ms, &next_context, now_unix_ms),
        Some(_) => Err(checkpoint_error()),
    }?;
    Ok(StagedPipelineHandoff::Prepared)
}

#[allow(clippy::too_many_arguments)]
fn execute_staged_facts_checkpoint<T, L>(
    llm: &T,
    trace: &TraceContext,
    claim: Option<&ResourceManagerIndexClaim>,
    pipeline_snapshot: &ResourceIndexPipelineBatchSnapshot,
    _default_route: &TemporaryDirectIndexRoute,
    policy: &DirectIndexExecutionPolicy,
    now_unix_ms: u64,
    generation_started_at_unix_ms: u64,
    mut working: ResourceManagerResourceInfo,
    _source_fingerprint: String,
    batch_default_route: LlmToolboxRoute,
    mut checkpoint: ResourceStagedIndexCheckpoint,
    mut staged_envelope: Option<ResourceStagedExecutionEnvelope>,
    control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
    ledger: &mut L,
) -> Result<DirectIndexExecutionCompletion, DirectIndexExecutionError>
where
    T: DirectIndexLlmPort + ExternalEvidenceSearchPort,
    L: DirectIndexInvocationLedger,
{
    let mut action_loop_limit = checkpoint
        .action_loop_limit()
        .map_err(|error| execution_error(error.code()))?;
    if let Some(ResourceStagedExecutionEnvelope {
        phase: ResourceStagedExecutionPhase::FactUnits { plan, .. },
        ..
    }) = staged_envelope.as_ref()
    {
        action_loop_limit = action_loop_limit
            .saturating_mul(u32::try_from(plan.entries.len()).unwrap_or(u32::MAX).max(1));
    }
    for _ in 0..action_loop_limit {
        checkpoint_invocation_control(llm, trace, ledger)?;
        let action = match next_staged_index_action(&checkpoint) {
            Ok(action) => action,
            Err(error) => {
                persist_terminal_failure(
                    ledger,
                    &error,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                )?;
                return Err(error);
            }
        };
        match action {
            ResourceStagedIndexAction::SubmitLlm {
                request,
                prompt,
                execution_timeout_ms,
                ..
            } => {
                checkpoint
                    .validate_next_model_submission()
                    .map_err(|error| execution_error(error.code()))?;
                if prompt.execution_timeout_ms != execution_timeout_ms
                    || request.parameters.get("timeout_ms").is_some()
                    || request.validate_external().is_err()
                {
                    return Err(execution_error(
                        "resource.staged_index_prompt_transport_invalid",
                    ));
                }
                let context = staged_facts_context(staged_envelope.as_ref(), &checkpoint)?;
                let current = ledger.current();
                if let Some(invocation) = current.as_ref().filter(|invocation| {
                    resource_index_submission_semantic_step_id(&invocation.request.step_id)
                        == resource_index_submission_semantic_step_id(&request.step_id)
                }) {
                    checkpoint
                        .validate_persisted_invocation_request(&invocation.request)
                        .map_err(|error| execution_error(error.code()))?;
                }
                match current.as_ref() {
                    None => ledger.prepare(
                        &request,
                        0,
                        generation_started_at_unix_ms,
                        &context,
                        now_unix_ms,
                    )?,
                    Some(invocation)
                        if invocation.context == context
                            && resource_index_request_matches_submission_variant(
                                &request,
                                &invocation.request,
                            ) => {}
                    Some(invocation)
                        if invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted =>
                    {
                        ledger.rotate_completed_v3_invocation(
                            &context,
                            &request,
                            &context,
                            now_unix_ms,
                        )?;
                    }
                    Some(_) => return Err(checkpoint_error()),
                }
                let output = match execute_checkpointed_invocation(
                    llm,
                    trace,
                    &TemporaryDirectIndexRoute {
                        provider: TemporaryDirectIndexProvider::CompatibleChat,
                        channel_id: request.channel_id.clone(),
                        model_id: request.model_id.clone(),
                        definition_fingerprint: request.definition_fingerprint.clone(),
                    },
                    policy,
                    control,
                    ledger,
                    DirectIndexErrorStage::General,
                    now_unix_ms,
                ) {
                    Ok(output) => output,
                    Err(error) => {
                        if matches!(
                            staged_envelope.as_ref().map(|envelope| &envelope.phase),
                            Some(ResourceStagedExecutionPhase::FactUnits { .. })
                        ) && staged_model_failure_can_freeze(ledger, &error)
                        {
                            let expected_context = ledger
                                .current()
                                .ok_or_else(|| {
                                    execution_error("resource.index_invocation_checkpoint_missing")
                                })?
                                .context;
                            let mut next = checkpoint.clone();
                            next.apply_llm_output(
                                checkpoint.state_revision,
                                resource_index_submission_semantic_step_id(&request.step_id),
                                serde_json::json!({
                                    "data": {
                                        "text": "{}",
                                        "provider_error_code": error.code,
                                    },
                                    "artifacts": [],
                                    "usage": null,
                                }),
                                unix_time_ms().map_err(|_| checkpoint_error())?,
                            )
                            .map_err(|runtime_error| execution_error(runtime_error.code()))?;
                            let mut next_envelope = staged_envelope.clone();
                            let next_context =
                                advance_staged_facts_context(&mut next_envelope, &next)?;
                            ledger.checkpoint_accepted_context(
                                &expected_context,
                                &next_context,
                                unix_time_ms().map_err(|_| checkpoint_error())?,
                            )?;
                            checkpoint = next;
                            staged_envelope = next_envelope;
                            wait_for_staged_semantic_retry_backoff(
                                checkpoint.repair_attempt,
                                control,
                            )?;
                            continue;
                        }
                        persist_terminal_failure(
                            ledger,
                            &error,
                            unix_time_ms().map_err(|_| checkpoint_error())?,
                        )?;
                        return Err(error);
                    }
                };
                let completed_invocation = ledger.current().ok_or_else(|| {
                    execution_error("resource.index_invocation_checkpoint_missing")
                })?;
                let expected_context = completed_invocation.context.clone();
                let mut next = checkpoint.clone();
                if let Err(runtime_error) = next.apply_llm_output(
                    checkpoint.state_revision,
                    resource_index_submission_semantic_step_id(&request.step_id),
                    output,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                ) {
                    let error = execution_error(runtime_error.code());
                    persist_terminal_failure(
                        ledger,
                        &error,
                        unix_time_ms().map_err(|_| checkpoint_error())?,
                    )?;
                    return Err(error);
                }
                let mut next_envelope = staged_envelope.clone();
                let next_context = advance_staged_facts_context(&mut next_envelope, &next)?;
                if resource_index_effective_logical_llm_previous_started_steps(
                    &completed_invocation.request.step_id,
                    completed_invocation.previous_started_steps,
                )
                .saturating_add(1)
                    >= RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS
                    && matches!(
                        next.next_action(),
                        Ok(ResourceStagedIndexAction::SubmitLlm {
                            request: ref next_request,
                            ..
                        }) if resource_index_logical_llm_step_id(&request.step_id)
                            == resource_index_logical_llm_step_id(&next_request.step_id)
                    )
                {
                    ledger.checkpoint_accepted_context(
                        &expected_context,
                        &next_context,
                        unix_time_ms().map_err(|_| checkpoint_error())?,
                    )?;
                    return Err(llm_execution_error(
                        "resource.index_llm_logical_call_exhausted".to_owned(),
                        DirectIndexErrorDisposition::Fail,
                    ));
                }
                ledger.checkpoint_accepted_context(
                    &expected_context,
                    &next_context,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                )?;
                checkpoint = next;
                staged_envelope = next_envelope;
                wait_for_staged_semantic_retry_backoff(checkpoint.repair_attempt, control)?;
            }
            ResourceStagedIndexAction::WebSearch {
                expected_state_revision,
                step_id,
                request,
            } => {
                control().map_err(|error| {
                    normalize_scan_control_error(error, ledger.current().is_some())
                })?;
                let result = match controlled_web_search(
                    llm,
                    trace,
                    &request,
                    DirectIndexErrorStage::WebSearch,
                    control,
                ) {
                    Ok(result) => result,
                    Err(error) => {
                        match checkpoint_staged_facts_web_search_failure(
                            ledger,
                            &checkpoint,
                            &staged_envelope,
                            expected_state_revision,
                            &step_id,
                            error,
                        )? {
                            StagedWebSearchFailureCheckpoint::Retry(error) => {
                                return Err(error);
                            }
                            StagedWebSearchFailureCheckpoint::Exhausted {
                                checkpoint: next,
                                envelope: next_envelope,
                            } => {
                                checkpoint = next;
                                staged_envelope = next_envelope;
                                continue;
                            }
                        }
                    }
                };
                let expected_context = ledger
                    .current()
                    .ok_or_else(|| execution_error("resource.index_invocation_checkpoint_missing"))?
                    .context;
                let mut next = checkpoint.clone();
                next.apply_web_search_result(expected_state_revision, &step_id, result)
                    .map_err(|error| execution_error(error.code()))?;
                let mut next_envelope = staged_envelope.clone();
                let next_context = advance_staged_facts_context(&mut next_envelope, &next)?;
                ledger.checkpoint_accepted_context(
                    &expected_context,
                    &next_context,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                )?;
                checkpoint = next;
                staged_envelope = next_envelope;
            }
            ResourceStagedIndexAction::CommitFacts {
                snapshot, receipt, ..
            } => {
                if claim.is_none() {
                    return Ok(DirectIndexExecutionCompletion::ReviewRefillFacts {
                        snapshot,
                        receipt,
                    });
                }
                let claim = claim.ok_or_else(checkpoint_error)?;
                if matches!(
                    staged_envelope.as_ref().map(|envelope| &envelope.phase),
                    Some(ResourceStagedExecutionPhase::FactUnits { .. })
                ) {
                    if !matches!(
                        claim.batch.execution_mode,
                        ResourceIndexStageExecutionMode::Automatic
                            | ResourceIndexStageExecutionMode::FactsOnly
                    ) {
                        return Err(execution_error(
                            "resource.staged_execution_fact_unit_mode_invalid",
                        ));
                    }
                    let current_envelope = staged_envelope.as_ref().ok_or_else(|| {
                        execution_error("resource.staged_execution_fact_unit_plan_invalid")
                    })?;
                    verify_envelope_boundary_source(claim, current_envelope)?;
                    let (boundary, plan, current_unit_index, entry) = match &current_envelope.phase
                    {
                        ResourceStagedExecutionPhase::FactUnits {
                            boundary,
                            plan,
                            current_unit_index,
                            ..
                        } => {
                            let entry = usize::try_from(*current_unit_index)
                                .ok()
                                .and_then(|index| plan.entries.get(index))
                                .ok_or_else(|| {
                                    execution_error(
                                        "resource.staged_execution_fact_unit_plan_invalid",
                                    )
                                })?;
                            (
                                boundary.clone(),
                                plan.clone(),
                                *current_unit_index,
                                entry.clone(),
                            )
                        }
                        _ => unreachable!("matched fact-unit envelope"),
                    };
                    if snapshot.item_ids != entry.item_ids
                        || receipt.run_id != entry.unit_run_id
                        || working
                            .items
                            .iter()
                            .map(|item| item.item_id.as_str())
                            .ne(entry.item_ids.iter().map(String::as_str))
                    {
                        return Err(execution_error(
                            "resource.staged_execution_fact_unit_snapshot_invalid",
                        ));
                    }
                    let completed_at_unix_ms = receipt.completed_at_unix_ms;
                    let projection = prepare_stage1_review_projection(
                        claim,
                        &working,
                        generation_started_at_unix_ms,
                        snapshot,
                        &entry.unit_run_id,
                    )?;
                    let scopes = vec![fact_unit_review_scope(&entry)];
                    let units = build_resource_index_fact_review_units(
                        &projection.items,
                        &projection.fact_snapshot,
                        &scopes,
                        &entry.unit_run_id,
                        completed_at_unix_ms,
                    )
                    .map_err(|_| {
                        execution_error("resource.staged_execution_fact_review_unit_invalid")
                    })?;
                    let unit = units
                        .first()
                        .filter(|unit| units.len() == 1 && unit.unit_id == entry.unit_id)
                        .ok_or_else(|| {
                            execution_error("resource.staged_execution_fact_review_unit_invalid")
                        })?;
                    let current_unit_index = usize::try_from(current_unit_index).map_err(|_| {
                        execution_error("resource.staged_execution_fact_unit_plan_invalid")
                    })?;
                    let owns_package_facts =
                        fact_unit_owns_package_fields(claim, &plan, current_unit_index);
                    let publication_intent =
                        fact_unit_publication_intent(claim, &entry, owns_package_facts)?;
                    let payload = build_pending_fact_review_payload_with_intent(
                        &projection.source_snapshot,
                        &projection.package_script_facts,
                        &projection.package_semantics,
                        &projection.items,
                        &projection.fact_snapshot,
                        &scopes,
                        unit,
                        owns_package_facts,
                        publication_intent,
                    )
                    .map_err(|_| {
                        execution_error("resource.staged_execution_fact_review_payload_invalid")
                    })?;
                    let search_diagnostics = project_resource_staged_search_diagnostics(
                        &checkpoint,
                        unit,
                        &projection.fact_snapshot,
                    )
                    .map_err(|error| execution_error(error.code()))?;
                    let payload = attach_resource_index_pending_fact_search_diagnostics(
                        payload,
                        search_diagnostics,
                    )
                    .map_err(|_| {
                        execution_error("resource.staged_execution_fact_review_payload_invalid")
                    })?;
                    let expected_context = ledger
                        .current()
                        .ok_or_else(|| {
                            execution_error("resource.index_invocation_checkpoint_missing")
                        })?
                        .context;
                    if expected_context
                        != staged_facts_context(staged_envelope.as_ref(), &checkpoint)?
                    {
                        return Err(checkpoint_error());
                    }

                    let mut next_envelope = current_envelope.clone();
                    let next_index = current_unit_index.checked_add(1);
                    let next_working = if let Some((next_index, next_entry)) = next_index
                        .and_then(|index| plan.entries.get(index).map(|entry| (index, entry)))
                    {
                        let next_package_reference_context = extend_package_reference_context(
                            &checkpoint.mechanical_input.package_reference_context,
                            &projection.fact_snapshot,
                        )?;
                        let full_working = materialize_resource_boundary_projection(
                            &claim.resource,
                            &boundary.projection,
                            generation_started_at_unix_ms,
                        )
                        .map_err(|_| {
                            execution_error("resource.staged_execution_boundary_projection_invalid")
                        })?;
                        let next_working = select_fact_unit_working(&full_working, next_entry)?;
                        let next_checkpoint = build_enveloped_facts_checkpoint(
                            claim,
                            pipeline_snapshot,
                            &batch_default_route,
                            &next_working,
                            &boundary.projection.source_fingerprint_sha256,
                            &next_entry.unit_run_id,
                            claim.resource.index_execution.attempt_count,
                            fact_unit_owns_package_fields(claim, &plan, next_index),
                            &next_package_reference_context,
                        )?;
                        advance_resource_staged_execution_to_next_fact_unit(
                            &mut next_envelope,
                            &entry.unit_id,
                            next_checkpoint,
                        )
                        .map_err(|error| execution_error(error.code()))?;
                        Some(next_working)
                    } else {
                        complete_resource_staged_execution_review_ready(
                            &mut next_envelope,
                            &entry.unit_id,
                        )
                        .map_err(|error| execution_error(error.code()))?;
                        None
                    };
                    let next_context = staged_envelope_context(&next_envelope)?;
                    let disposition = ledger.enqueue_pending_review_unit_and_advance(
                        &expected_context,
                        &next_context,
                        &payload,
                        unix_time_ms().map_err(|_| checkpoint_error())?,
                    )?;
                    match (disposition, next_working) {
                        (PendingReviewAdvance::NextUnit, Some(next_working)) => {
                            checkpoint = match &next_envelope.phase {
                                ResourceStagedExecutionPhase::FactUnits { checkpoint, .. } => {
                                    checkpoint.clone()
                                }
                                _ => return Err(checkpoint_error()),
                            };
                            working = next_working;
                            staged_envelope = Some(next_envelope);
                            continue;
                        }
                        (PendingReviewAdvance::ReviewReady, None) => {
                            return Ok(DirectIndexExecutionCompletion::Stage1ReviewReady);
                        }
                        _ => return Err(checkpoint_error()),
                    }
                }
                return Err(execution_error(
                    "resource.staged_execution_legacy_checkpoint_forbidden",
                ));
            }
            ResourceStagedIndexAction::BeginClassificationPipelines { .. } => {
                return Err(execution_error(
                    "resource.staged_execution_legacy_checkpoint_forbidden",
                ));
            }
            ResourceStagedIndexAction::Completed {
                outcome: ResourceStagedIndexOutcome::FactsCommitted,
                ..
            } => {
                return Err(execution_error(
                    "resource.staged_execution_legacy_checkpoint_forbidden",
                ));
            }
            ResourceStagedIndexAction::Completed {
                outcome: ResourceStagedIndexOutcome::ClassificationPipelinesStarted,
                ..
            } => {
                return Err(execution_error(
                    "resource.staged_index_pipeline_handoff_missing",
                ));
            }
        }
    }
    Err(execution_error("resource.staged_index_work_limit"))
}

fn resource_boundary_review_entries(
    resource_id: u64,
    projection: &ResourceBoundaryIndexProjection,
) -> Result<Vec<ResourceIndexBoundaryReviewEntry>, DirectIndexExecutionError> {
    let mut entries = projection
        .review
        .iter()
        .map(|review| {
            let normalized = review.boundary_relative_path.replace('\\', "/");
            let components = normalized
                .split('/')
                .filter(|component| !component.is_empty() && *component != ".")
                .collect::<Vec<_>>();
            let source_label = components.last().map(|component| (*component).to_owned());
            let containing_group =
                (components.len() >= 2).then(|| components[components.len() - 2].to_owned());
            let mut digest = Sha256::new();
            digest.update(b"yichen.resource_boundary.review.v1\0");
            digest.update(resource_id.to_le_bytes());
            digest.update(review.boundary_relative_path.as_bytes());
            digest.update(b"\0");
            digest.update(review.reason.as_bytes());
            ResourceIndexBoundaryReviewEntry {
                review_id: format!("boundary_review_{:x}", digest.finalize()),
                boundary_relative_path: review.boundary_relative_path.clone(),
                containing_group,
                source_label,
                reason: review.reason.clone(),
            }
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.review_id.cmp(&right.review_id));
    for entry in &entries {
        entry
            .validate()
            .map_err(|_| execution_error("resource.staged_execution_boundary_review_invalid"))?;
    }
    Ok(entries)
}

fn expected_staged_execution_binding(
    claim: &ResourceManagerIndexClaim,
    batch_default_route: &LlmToolboxRoute,
) -> Result<ResourceStagedExecutionBinding, DirectIndexExecutionError> {
    let credential_file_name = Path::new(&claim.resource.credential_absolute_path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| execution_error("resource.staged_execution_credential_invalid"))?
        .to_owned();
    let root = ResourceStagedExecutionRootBinding::from_package_root(Path::new(
        &claim.resource.absolute_folder_path,
    ))
    .map_err(|error| execution_error(error.code()))?;
    let prompt_catalog = claim
        .batch
        .prompt_catalog
        .as_ref()
        .ok_or_else(|| execution_error("resource.staged_execution_prompt_catalog_missing"))?;
    Ok(ResourceStagedExecutionBinding {
        run_id: claim.run.run_id.clone(),
        entry_id: claim.source.entry_id.clone(),
        attempt_generation: claim.resource.index_execution.attempt_count,
        execution_mode: claim.batch.execution_mode,
        credential: ResourceStagedExecutionCredentialBinding {
            credential_file_name,
            credential_revision: claim.source.credential_revision,
        },
        root,
        frozen_route: batch_default_route.clone(),
        prompt_catalog_revision: prompt_catalog.revision,
    })
}

fn staged_envelope_invocation_job_id_matches(
    envelope: &ResourceStagedExecutionEnvelope,
    invocation: &ResourceManagerIndexLlmInvocation,
) -> bool {
    match &envelope.phase {
        ResourceStagedExecutionPhase::FactUnits {
            plan,
            current_unit_index,
            checkpoint,
            ..
        } => {
            let Some(current_index) = usize::try_from(*current_unit_index).ok() else {
                return false;
            };
            let current_matches = plan
                .entries
                .get(current_index)
                .is_some_and(|entry| invocation.request.job_id == entry.unit_run_id);
            let handoff_matches = checkpoint.state_revision == 1
                && invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
                && match current_index.checked_sub(1) {
                    Some(previous_index) => plan
                        .entries
                        .get(previous_index)
                        .is_some_and(|entry| invocation.request.job_id == entry.unit_run_id),
                    None => invocation.request.job_id == envelope.binding.run_id,
                };
            current_matches || handoff_matches
        }
        ResourceStagedExecutionPhase::FactUnitsV4 {
            current_unit_index,
            checkpoint,
            ..
        } => {
            checkpoint
                .research_session_release_plan(ResourceFactResearchReleaseReason::UnitDiscarded)
                .is_ok_and(|plan| {
                    plan.research_session_ids
                        .iter()
                        .any(|job_id| job_id == &invocation.request.job_id)
                })
                || (invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
                    && *current_unit_index == 0
                    && checkpoint.state_revision == 1
                    && invocation.request.job_id == envelope.binding.run_id)
        }
        ResourceStagedExecutionPhase::Boundary { .. }
        | ResourceStagedExecutionPhase::Facts { .. }
        | ResourceStagedExecutionPhase::Pipeline { .. } => {
            invocation.request.job_id == envelope.binding.run_id
        }
        ResourceStagedExecutionPhase::BoundaryReviewReady { .. }
        | ResourceStagedExecutionPhase::ReviewReady { .. } => false,
    }
}

fn build_fact_unit_plan(
    boundary: &yichen_resource::staged_execution_envelope::ResourceStagedBoundaryHandoff,
    working: &ResourceManagerResourceInfo,
    parent_run_id: &str,
    replacement_targets: Option<&[yichen_contracts::ResourceIndexFactReplacementTarget]>,
) -> Result<ResourceStagedFactUnitPlan, DirectIndexExecutionError> {
    let mut items_by_path = BTreeMap::<String, String>::new();
    for item in &working.items {
        let mut boundary_refs = item
            .source_refs
            .iter()
            .filter(|source| source.role == "resource_boundary");
        let source = boundary_refs.next().ok_or_else(|| {
            execution_error("resource.staged_execution_fact_unit_projection_invalid")
        })?;
        if boundary_refs.next().is_some() {
            return Err(execution_error(
                "resource.staged_execution_fact_unit_projection_invalid",
            ));
        }
        if items_by_path
            .insert(source.relative_ref.clone(), item.item_id.clone())
            .is_some()
        {
            return Err(execution_error(
                "resource.staged_execution_fact_unit_projection_invalid",
            ));
        }
    }

    let mut entries = Vec::with_capacity(boundary.projection.items.len());
    for projected in &boundary.projection.items {
        let item_id = items_by_path
            .get(&projected.boundary_relative_path)
            .ok_or_else(|| {
                execution_error("resource.staged_execution_fact_unit_projection_invalid")
            })?
            .clone();
        entries.push(ResourceStagedFactUnitPlanEntry {
            ordinal: 0,
            unit_id: String::new(),
            unit_run_id: String::new(),
            item_ids: vec![item_id],
            boundary_relative_paths: vec![projected.boundary_relative_path.clone()],
            containing_group: projected.containing_group.clone(),
            internal_group_key: String::new(),
        });
    }
    if items_by_path.len() != boundary.projection.items.len() {
        return Err(execution_error(
            "resource.staged_execution_fact_unit_projection_invalid",
        ));
    }
    let Some(replacement_targets) = replacement_targets else {
        return build_resource_staged_fact_unit_plan(boundary, parent_run_id, entries)
            .map_err(|error| execution_error(error.code()));
    };
    let target_item_ids = replacement_targets
        .iter()
        .flat_map(|target| target.item_ids.iter().cloned())
        .collect::<BTreeSet<_>>();
    entries.retain(|entry| {
        entry
            .item_ids
            .iter()
            .any(|item_id| target_item_ids.contains(item_id))
    });
    if entries.is_empty()
        || entries.iter().any(|entry| {
            entry
                .item_ids
                .iter()
                .any(|item_id| !target_item_ids.contains(item_id))
        })
    {
        return Err(execution_error(
            "resource.fact_review_rerun_target_precondition_changed",
        ));
    }
    build_resource_staged_targeted_fact_unit_plan(
        boundary,
        parent_run_id,
        target_item_ids.into_iter().collect(),
        entries,
    )
    .map_err(|error| execution_error(error.code()))
}

fn select_fact_unit_working(
    working: &ResourceManagerResourceInfo,
    entry: &ResourceStagedFactUnitPlanEntry,
) -> Result<ResourceManagerResourceInfo, DirectIndexExecutionError> {
    let selected = entry.item_ids.iter().collect::<BTreeSet<_>>();
    let mut next = working.clone();
    next.items.retain(|item| selected.contains(&item.item_id));
    next.items
        .sort_by(|left, right| left.item_id.cmp(&right.item_id));
    if next.items.len() != entry.item_ids.len()
        || next
            .items
            .iter()
            .map(|item| item.item_id.as_str())
            .ne(entry.item_ids.iter().map(String::as_str))
    {
        return Err(execution_error(
            "resource.staged_execution_fact_unit_projection_invalid",
        ));
    }
    next.item_count = next.items.len() as u64;
    next.item_summary = next
        .items
        .iter()
        .filter_map(|item| {
            item.llm_semantics
                .name
                .as_ref()
                .map(|name| ResourceManagerItemSummary {
                    item_id: item.item_id.clone(),
                    name: name.clone(),
                    category: item.llm_semantics.category.clone(),
                })
        })
        .take(RESOURCE_MANAGER_MAX_ITEM_SUMMARY)
        .collect();
    next.validate()
        .map_err(|_| execution_error("resource.staged_execution_fact_unit_projection_invalid"))?;
    Ok(next)
}

fn fact_unit_review_scope(
    entry: &ResourceStagedFactUnitPlanEntry,
) -> ResourceIndexFactReviewUnitScope {
    ResourceIndexFactReviewUnitScope {
        item_ids: entry.item_ids.clone(),
        boundary_relative_paths: entry.boundary_relative_paths.clone(),
        containing_group: entry.containing_group.clone(),
        internal_group_key: entry.internal_group_key.clone(),
    }
}

fn fact_review_rerun_for_claim(
    claim: &ResourceManagerIndexClaim,
) -> Option<&ResourceManagerIndexFactReviewRerun> {
    claim.batch.fact_review_rerun.as_ref().or_else(|| {
        claim
            .batch
            .fact_reindex_entries
            .binary_search_by(|entry| entry.entry_id.cmp(&claim.run.entry_id))
            .ok()
            .and_then(|index| claim.batch.fact_reindex_entries.get(index))
            .map(|entry| &entry.rerun)
    })
}

fn fact_unit_publication_intent(
    claim: &ResourceManagerIndexClaim,
    entry: &ResourceStagedFactUnitPlanEntry,
    owns_package_facts: bool,
) -> Result<yichen_contracts::ResourceIndexFactPublicationIntent, DirectIndexExecutionError> {
    let Some(rerun) = fact_review_rerun_for_claim(claim) else {
        return Ok(yichen_contracts::ResourceIndexFactPublicationIntent::Append);
    };
    let target = rerun
        .replacement_targets
        .iter()
        .find(|target| target.internal_group_key == entry.internal_group_key)
        .filter(|target| target.item_ids == entry.item_ids)
        .ok_or_else(|| execution_error("resource.fact_review_rerun_target_precondition_changed"))?
        .clone();
    let replace_package_facts = rerun.replace_package_facts && owns_package_facts;
    Ok(
        yichen_contracts::ResourceIndexFactPublicationIntent::ReplaceExisting(
            yichen_contracts::ResourceIndexFactReplacementFence {
                source_document_revision: rerun.document_revision,
                source_document_sha256: rerun.source_document_sha256.clone(),
                source_item_ids: rerun.item_ids.clone(),
                replace_package_facts,
                expected_package_facts_sha256: replace_package_facts
                    .then(|| rerun.expected_package_facts_sha256.clone())
                    .flatten(),
                target,
            },
        ),
    )
}

fn fact_unit_owns_package_fields(
    claim: &ResourceManagerIndexClaim,
    plan: &ResourceStagedFactUnitPlan,
    unit_index: usize,
) -> bool {
    unit_index
        .checked_add(1)
        .is_some_and(|next| next == plan.entries.len())
        && fact_review_rerun_for_claim(claim).is_none_or(|rerun| rerun.replace_package_facts)
}

fn stage1_source_snapshot(
    claim: &ResourceManagerIndexClaim,
    captured_at_unix_ms: u64,
) -> ResourceIndexSourceSnapshot {
    ResourceIndexSourceSnapshot {
        package_name: claim.source.package_name.clone(),
        credential_revision: claim.source.credential_revision,
        folder_modified_at_unix_ms: claim.source.folder_modified_at_unix_ms,
        total_size_bytes: claim.source.total_size_bytes,
        captured_at_unix_ms,
    }
}

const RESOURCE_PACKAGE_REFERENCE_IDENTITY_FIELD_IDS: [&str; 7] = [
    "fact.aliases",
    "fact.chinese_names",
    "fact.edition_identifiers",
    "fact.english_names",
    "fact.official_original_names",
    "fact.origin_regions",
    "fact.translated_names",
];

fn package_reference_identity_fields_from_snapshot(
    snapshot: &ResourceIndexFactSnapshot,
    item_id: &str,
) -> Vec<ResourceStage1FieldValue> {
    RESOURCE_PACKAGE_REFERENCE_IDENTITY_FIELD_IDS
        .iter()
        .filter_map(|field_id| {
            let mut field = effective_stage1_field(snapshot, Some(item_id), field_id)?.clone();
            if field.status != ResourceStage1FieldValueStatus::Known
                || field.values.is_empty()
                || !field
                    .values
                    .iter()
                    .all(|value| value.as_str().is_some_and(|value| !value.trim().is_empty()))
            {
                return None;
            }
            // Sibling URLs are not evidence for the current target. Keeping
            // them would let a candidate result silently upgrade its trust.
            field.evidence_urls.clear();
            Some(field)
        })
        .collect()
}

fn reviewed_package_reference_context(
    working: &ResourceManagerResourceInfo,
    excluded_item_ids: &BTreeSet<String>,
) -> Vec<ResourceFactPackageReferenceItem> {
    let Some(snapshot) = working.index_stage.fact_snapshot.as_ref() else {
        return Vec::new();
    };
    let reviewed_item_ids = working
        .index_stage
        .review_units
        .iter()
        .filter(|unit| unit.status == yichen_contracts::ResourceIndexFactReviewUnitStatus::Reviewed)
        .flat_map(|unit| unit.item_ids.iter().cloned())
        .collect::<BTreeSet<_>>();
    working
        .items
        .iter()
        .filter(|item| {
            reviewed_item_ids.contains(&item.item_id) && !excluded_item_ids.contains(&item.item_id)
        })
        .filter_map(|item| {
            let fields = package_reference_identity_fields_from_snapshot(snapshot, &item.item_id);
            (!fields.is_empty()).then(|| ResourceFactPackageReferenceItem {
                item_id: item.item_id.clone(),
                trust: ResourceFactPackageReferenceTrust::ReviewedPublished,
                fields,
            })
        })
        .take(RESOURCE_FACT_STAGE_MAX_PACKAGE_REFERENCE_ITEMS)
        .collect()
}

fn extend_package_reference_context(
    existing: &[ResourceFactPackageReferenceItem],
    snapshot: &ResourceIndexFactSnapshot,
) -> Result<Vec<ResourceFactPackageReferenceItem>, DirectIndexExecutionError> {
    let mut references = existing
        .iter()
        .cloned()
        .map(|reference| (reference.item_id.clone(), reference))
        .collect::<BTreeMap<_, _>>();
    let current_item_ids = snapshot.item_ids.iter().cloned().collect::<BTreeSet<_>>();
    for item_id in &snapshot.item_ids {
        let fields = package_reference_identity_fields_from_snapshot(snapshot, item_id);
        if fields.is_empty() {
            continue;
        }
        references.insert(
            item_id.clone(),
            ResourceFactPackageReferenceItem {
                item_id: item_id.clone(),
                trust: ResourceFactPackageReferenceTrust::CurrentRunCandidate,
                fields,
            },
        );
    }
    while references.len() > RESOURCE_FACT_STAGE_MAX_PACKAGE_REFERENCE_ITEMS {
        let removable = references
            .keys()
            .find(|item_id| !current_item_ids.contains(*item_id))
            .cloned()
            .or_else(|| references.keys().next().cloned())
            .ok_or_else(|| execution_error("resource.staged_execution_package_context_limit"))?;
        references.remove(&removable);
    }
    Ok(references.into_values().collect())
}

#[allow(clippy::too_many_arguments)]
fn build_enveloped_facts_checkpoint(
    claim: &ResourceManagerIndexClaim,
    pipeline_snapshot: &ResourceIndexPipelineBatchSnapshot,
    batch_default_route: &LlmToolboxRoute,
    working: &ResourceManagerResourceInfo,
    source_fingerprint: &str,
    run_id: &str,
    generation: u32,
    owns_package_fields: bool,
    package_reference_context: &[ResourceFactPackageReferenceItem],
) -> Result<ResourceStagedIndexCheckpoint, DirectIndexExecutionError> {
    let mechanical_input = staged_mechanical_input(working, package_reference_context)?;
    let prompt_catalog = claim
        .batch
        .prompt_catalog
        .as_ref()
        .ok_or_else(|| execution_error("resource.staged_execution_prompt_catalog_missing"))?;
    let field_contracts = restrict_fact_contracts_to_package_owner(
        compile_resource_fact_field_contracts_for_prompt_catalog(
            &claim.batch.custom_fields,
            prompt_catalog,
        )
        .map_err(|_| execution_error("resource.staged_index_field_contract_invalid"))?,
        owns_package_fields,
    );
    let (mut classification_options, mut classification_pipeline_bindings) =
        staged_pipeline_bindings(pipeline_snapshot);
    if mechanical_input.items.is_empty() {
        classification_options.clear();
        classification_pipeline_bindings.clear();
    }
    if claim.batch.execution_mode == ResourceIndexStageExecutionMode::ClassificationPipeline {
        let inspection = inspect_temporary_index_document(
            Path::new(&claim.resource.credential_absolute_path),
            Path::new(&claim.resource.absolute_folder_path),
        )
        .map_err(|_| execution_error("resource.staged_index_existing_document_unavailable"))?;
        let (fact_snapshot, facts_receipt) = load_verified_stage1_facts_for_classification(
            &inspection,
            claim,
            source_fingerprint,
            &mechanical_input,
        )?;
        let start = ResourceStagedClassificationStart {
            run_id: run_id.to_owned(),
            attempt_generation: generation,
            source_fingerprint: source_fingerprint.to_owned(),
            credential_revision: claim.source.credential_revision,
            mechanical_input,
            field_contracts,
            classification_options,
            classification_pipeline_bindings,
            max_output_tokens: claim.batch.default_max_output_tokens,
            fact_snapshot,
            facts_receipt,
        };
        if generation == claim.resource.index_execution.max_attempts
            && claim.resource.index_execution.max_attempts
                == RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS
        {
            ResourceStagedIndexCheckpoint::resume_legacy_completed_facts(start)
        } else {
            ResourceStagedIndexCheckpoint::from_completed_facts(start)
        }
        .map_err(|error| execution_error(error.code()))
    } else {
        let (fact_snapshot_revision, fact_generation) = staged_fact_revisions(claim)?;
        let routes = ResourceStagedIndexRouteSnapshot {
            query_plan: batch_default_route.clone(),
            fact_values: batch_default_route.clone(),
            classification: batch_default_route.clone(),
        };
        let start = ResourceStagedIndexStart {
            run_id: run_id.to_owned(),
            attempt_generation: generation,
            execution_mode: claim.batch.execution_mode,
            source_fingerprint: source_fingerprint.to_owned(),
            credential_revision: claim.source.credential_revision,
            fact_snapshot_revision,
            fact_generation,
            mechanical_input,
            field_contracts,
            classification_options,
            classification_pipeline_bindings,
            prompt_catalog: claim.batch.prompt_catalog.clone().ok_or_else(|| {
                execution_error("resource.staged_execution_prompt_catalog_missing")
            })?,
            operator_prompt: String::new(),
            max_output_tokens: claim.batch.default_max_output_tokens,
            routes,
        };
        if generation == claim.resource.index_execution.max_attempts
            && claim.resource.index_execution.max_attempts
                == RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS
        {
            ResourceStagedIndexCheckpoint::resume_legacy_stage1(start)
        } else {
            ResourceStagedIndexCheckpoint::new_stage1(start)
        }
        .map_err(|error| execution_error(error.code()))
    }
}

fn restrict_fact_contracts_to_package_owner(
    mut field_contracts: Vec<ResourceFactFieldContract>,
    owns_package_fields: bool,
) -> Vec<ResourceFactFieldContract> {
    if owns_package_fields {
        return field_contracts;
    }
    field_contracts.retain_mut(|field| match field.scope {
        ResourceFactFieldScope::Package => false,
        ResourceFactFieldScope::PackageAndItem => {
            field.scope = ResourceFactFieldScope::Item;
            true
        }
        ResourceFactFieldScope::Item => true,
    });
    field_contracts
}

#[allow(clippy::too_many_arguments)]
fn build_enveloped_v4_checkpoint(
    claim: &ResourceManagerIndexClaim,
    pipeline_snapshot: &ResourceIndexPipelineBatchSnapshot,
    batch_default_route: &LlmToolboxRoute,
    working: &ResourceManagerResourceInfo,
    source_fingerprint: &str,
    entry: &ResourceStagedFactUnitPlanEntry,
    package_reference_context: &[ResourceFactPackageReferenceItem],
) -> Result<ResourceFactResearchV4Checkpoint, DirectIndexExecutionError> {
    let mechanical_input = staged_mechanical_input(working, package_reference_context)?;
    let prompt_catalog = claim
        .batch
        .prompt_catalog
        .clone()
        .ok_or_else(|| execution_error("resource.staged_execution_prompt_catalog_missing"))?;
    let mut field_contracts = compile_resource_fact_field_contracts_for_prompt_catalog(
        &claim.batch.custom_fields,
        &prompt_catalog,
    )
    .map_err(|_| execution_error("resource.staged_index_field_contract_invalid"))?;
    field_contracts.retain(|field| {
        matches!(
            field.scope,
            ResourceFactFieldScope::Item | ResourceFactFieldScope::PackageAndItem
        )
    });
    let (classification_options, _) = staged_pipeline_bindings(pipeline_snapshot);
    let (_, fact_generation) = staged_fact_revisions(claim)?;
    let commit_unit_kind = if entry.containing_group.is_some() && entry.item_ids.len() > 1 {
        ResourceFactResearchCommitUnitKind::ContainingGroup
    } else {
        ResourceFactResearchCommitUnitKind::StandaloneItem
    };
    ResourceFactResearchV4Checkpoint::start(ResourceFactResearchV4Start {
        run_id: entry.unit_run_id.clone(),
        source_fingerprint: source_fingerprint.to_owned(),
        credential_revision: claim.source.credential_revision,
        fact_generation,
        mechanical_input,
        field_contracts,
        classification_options,
        prompt_catalog,
        route: batch_default_route.clone(),
        commit_unit: ResourceFactResearchCommitUnit {
            unit_id: entry.unit_id.clone(),
            kind: commit_unit_kind,
        },
        // Task creation already held the global review gate. This immutable
        // batch revision is the frozen zero-pending observation for every unit
        // in this same batch; units enqueued by the batch do not close it.
        review_queue_gate: ResourceFactResearchReviewQueueGate {
            observed_revision: claim.batch.scheme_revision,
            pending_units: 0,
        },
    })
    .map_err(|error| execution_error(error.code()))
}

#[allow(clippy::large_enum_variant)]
enum CompletedBoundaryTransition {
    Continue(ResourceStagedExecutionEnvelope),
    BoundaryReview {
        envelope: ResourceStagedExecutionEnvelope,
        payload: ResourceIndexPendingReviewPayload,
    },
}

#[allow(clippy::too_many_arguments)]
fn transition_completed_boundary(
    claim: &ResourceManagerIndexClaim,
    pipeline_snapshot: &ResourceIndexPipelineBatchSnapshot,
    batch_default_route: &LlmToolboxRoute,
    generation: u32,
    generation_started_at_unix_ms: u64,
    completed_at_unix_ms: u64,
    mut envelope: ResourceStagedExecutionEnvelope,
    projection: ResourceBoundaryIndexProjection,
) -> Result<CompletedBoundaryTransition, DirectIndexExecutionError> {
    if matches!(
        claim.batch.execution_mode,
        ResourceIndexStageExecutionMode::Automatic | ResourceIndexStageExecutionMode::FactsOnly
    ) && projection.requires_review
    {
        let payload = build_pending_boundary_review_payload(
            &stage1_source_snapshot(claim, generation_started_at_unix_ms),
            &claim.run.run_id,
            projection,
            completed_at_unix_ms,
        )
        .map_err(|_| execution_error("resource.staged_execution_boundary_review_invalid"))?;
        let review = match &payload.body {
            yichen_resource::ResourceIndexPendingReviewBody::Boundary(boundary) => {
                boundary.review_entries.clone()
            }
            yichen_resource::ResourceIndexPendingReviewBody::Fact(_) => {
                return Err(execution_error(
                    "resource.staged_execution_boundary_review_invalid",
                ));
            }
        };
        complete_resource_staged_boundary_review_ready(&mut envelope, review)
            .map_err(|error| execution_error(error.code()))?;
        return Ok(CompletedBoundaryTransition::BoundaryReview { envelope, payload });
    }

    let working = materialize_resource_boundary_projection(
        &claim.resource,
        &projection,
        generation_started_at_unix_ms,
    )
    .map_err(|_| execution_error("resource.staged_execution_boundary_projection_invalid"))?;
    if matches!(
        claim.batch.execution_mode,
        ResourceIndexStageExecutionMode::Automatic | ResourceIndexStageExecutionMode::FactsOnly
    ) {
        let boundary = yichen_resource::staged_execution_envelope::ResourceStagedBoundaryHandoff {
            projection: projection.clone(),
            review: Vec::new(),
        };
        let rerun = fact_review_rerun_for_claim(claim);
        let replacement_targets = rerun.map(|rerun| rerun.replacement_targets.as_slice());
        let plan =
            build_fact_unit_plan(&boundary, &working, &claim.run.run_id, replacement_targets)?;
        let first = plan
            .entries
            .first()
            .ok_or_else(|| execution_error("resource.staged_execution_fact_unit_plan_invalid"))?;
        let unit_working = select_fact_unit_working(&working, first)?;
        let planned_item_ids = plan
            .entries
            .iter()
            .flat_map(|entry| entry.item_ids.iter().cloned())
            .collect::<BTreeSet<_>>();
        let package_reference_context =
            reviewed_package_reference_context(&claim.resource, &planned_item_ids);
        let checkpoint = build_enveloped_v4_checkpoint(
            claim,
            pipeline_snapshot,
            batch_default_route,
            &unit_working,
            &projection.source_fingerprint_sha256,
            first,
            &package_reference_context,
        )?;
        transition_resource_staged_execution_to_fact_units_v4(
            &mut envelope,
            Vec::new(),
            plan,
            checkpoint,
        )
        .map_err(|error| execution_error(error.code()))?;
    } else {
        let checkpoint = build_enveloped_facts_checkpoint(
            claim,
            pipeline_snapshot,
            batch_default_route,
            &working,
            &projection.source_fingerprint_sha256,
            &claim.run.run_id,
            generation,
            true,
            &[],
        )?;
        let review = resource_boundary_review_entries(claim.resource.resource_id, &projection)?;
        transition_resource_staged_execution_to_facts(&mut envelope, review, checkpoint)
            .map_err(|error| execution_error(error.code()))?;
    }
    Ok(CompletedBoundaryTransition::Continue(envelope))
}

fn v4_completed_unit_snapshot(
    claim: &ResourceManagerIndexClaim,
    unit: &ResourceFactResearchCompletedUnit,
) -> Result<(ResourceIndexFactSnapshot, ResourceIndexFactsReceipt), DirectIndexExecutionError> {
    let (revision, _) = staged_fact_revisions(claim)?;
    v4_completed_unit_snapshot_with_revision(
        unit,
        revision,
        &unit.commit_unit.unit_id,
        &format!(
            "attempt-{}-facts-receipt",
            claim.resource.index_execution.attempt_count
        ),
    )
}

fn v4_completed_unit_snapshot_with_revision(
    unit: &ResourceFactResearchCompletedUnit,
    revision: u64,
    receipt_run_id: &str,
    receipt_id: &str,
) -> Result<(ResourceIndexFactSnapshot, ResourceIndexFactsReceipt), DirectIndexExecutionError> {
    let captured_at_unix_ms = unit
        .item_audits
        .iter()
        .flat_map(|audit| audit.attempts.iter())
        .map(|attempt| attempt.completed_at_unix_ms)
        .max()
        .ok_or_else(|| execution_error("resource.fact_research_v4_completion_invalid"))?;
    let snapshot = ResourceIndexFactSnapshot {
        schema_id: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
        revision,
        generation: unit.fact_generation,
        credential_revision: unit.credential_revision,
        source_fingerprint_sha256: unit.source_fingerprint.clone(),
        item_ids: unit.facts.item_ids.clone(),
        required_facts: unit.facts.required_facts.clone(),
        script_values: unit.facts.script_values.clone(),
        generated_values: unit.facts.generated_values.clone(),
        human_overrides: Vec::new(),
        classifications: unit.facts.classifications.clone(),
        requires_review: true,
        captured_at_unix_ms,
    };
    snapshot
        .validate()
        .map_err(|_| execution_error("resource.fact_research_v4_snapshot_invalid"))?;
    let receipt = ResourceIndexFactsReceipt {
        receipt_id: receipt_id.to_owned(),
        run_id: receipt_run_id.to_owned(),
        status: ResourceIndexStageReceiptStatus::Completed,
        fact_snapshot_revision: snapshot.revision,
        fact_snapshot_sha256: snapshot
            .canonical_sha256()
            .map_err(|_| execution_error("resource.fact_research_v4_snapshot_invalid"))?,
        completed_at_unix_ms: captured_at_unix_ms,
    };
    receipt
        .validate()
        .map_err(|_| execution_error("resource.fact_research_v4_receipt_invalid"))?;
    Ok((snapshot, receipt))
}

fn v4_search_provider(value: Option<&str>) -> Option<LlmWebSearchProvider> {
    value.and_then(|value| serde_json::from_value(serde_json::Value::String(value.to_owned())).ok())
}

fn v4_review_search_diagnostics(
    unit: &ResourceFactResearchCompletedUnit,
    snapshot: &ResourceIndexFactSnapshot,
    origin_run_id: &str,
) -> Option<ResourceIndexReviewSearchDiagnostics> {
    let required_by_item = snapshot.required_facts.iter().fold(
        BTreeMap::<&str, Vec<String>>::new(),
        |mut grouped, fact| {
            if let Some(item_id) = fact.item_id.as_deref() {
                grouped
                    .entry(item_id)
                    .or_default()
                    .push(fact.field_id.clone());
            }
            grouped
        },
    );
    let mut searches = Vec::new();
    for audit in &unit.item_audits {
        let mut item_sequence = 0_u32;
        let completed_at_unix_ms = audit
            .attempts
            .iter()
            .map(|attempt| attempt.completed_at_unix_ms)
            .max()
            .unwrap_or(snapshot.captured_at_unix_ms);
        let mut sources = audit
            .sources
            .iter()
            .map(|source| (source.source_id.as_str(), source))
            .collect::<BTreeMap<_, _>>();
        let covered_field_ids = required_by_item.get(audit.item_id.as_str())?.clone();
        for receipt in &audit.tool_receipts {
            if receipt.tool != "web_search"
                || receipt.status == "not_used"
                || receipt.query.as_deref().is_none_or(str::is_empty)
            {
                continue;
            }
            let selected_sources = receipt
                .source_ids
                .iter()
                .filter_map(|source_id| sources.remove(source_id.as_str()))
                .take(2)
                .collect::<Vec<_>>();
            let provider = selected_sources
                .iter()
                .find_map(|source| v4_search_provider(source.provider.as_deref()));
            let raw_result_count = receipt
                .result_count
                .unwrap_or_else(|| u32::try_from(selected_sources.len()).unwrap_or(u32::MAX));
            let (outcome, attempt_count, last_error_code) = match receipt.status.as_str() {
                "succeeded" if raw_result_count > 0 && provider.is_some() => {
                    (ResourceIndexReviewSearchOutcome::EvidenceFound, 1, None)
                }
                "no_results" if provider.is_some() => {
                    (ResourceIndexReviewSearchOutcome::NoResults, 1, None)
                }
                "failed" => (
                    ResourceIndexReviewSearchOutcome::SearchFailed,
                    3,
                    receipt.error_code.clone(),
                ),
                _ => continue,
            };
            item_sequence = item_sequence.saturating_add(1);
            let result_summaries = selected_sources
                .into_iter()
                .enumerate()
                .map(|(index, source)| ResourceIndexReviewSearchResultSummary {
                    rank: u32::try_from(index + 1).unwrap_or(u32::MAX),
                    title: source.title.clone(),
                    url: source.url.clone(),
                    snippet: source.snippet.clone().unwrap_or_default(),
                    disposition: ResourceIndexReviewSearchResultDisposition::EvidenceAccepted,
                    reason_code: None,
                })
                .collect::<Vec<_>>();
            let retained = u32::try_from(result_summaries.len()).unwrap_or(u32::MAX);
            let evidence_accepted_result_count =
                if matches!(outcome, ResourceIndexReviewSearchOutcome::EvidenceFound) {
                    raw_result_count
                } else {
                    0
                };
            searches.push(ResourceIndexReviewSearchDiagnostic {
                sequence: u32::try_from(searches.len() + 1).unwrap_or(u32::MAX),
                target_item_id: Some(audit.item_id.clone()),
                kind: if item_sequence == 1 {
                    ResourceIndexReviewSearchKind::Broad
                } else {
                    ResourceIndexReviewSearchKind::Targeted
                },
                query_origin: if item_sequence == 1 {
                    ResourceIndexReviewSearchQueryOrigin::ModelPlanned
                } else {
                    ResourceIndexReviewSearchQueryOrigin::TargetedFollowup
                },
                covered_field_ids: covered_field_ids.clone(),
                query: receipt.query.clone().unwrap_or_default(),
                provider,
                outcome,
                relevance_mode: ResourceIndexReviewSearchRelevanceMode::Evaluated,
                attempt_count,
                last_error_code,
                completed_at_unix_ms,
                provider_truncated: false,
                raw_result_count,
                evidence_accepted_result_count,
                rejected_result_count: 0,
                omitted_result_summary_count: raw_result_count.saturating_sub(retained),
                result_summaries,
            });
        }
    }
    let diagnostics = ResourceIndexReviewSearchDiagnostics {
        origin_run_id: origin_run_id.to_owned(),
        source_fingerprint_sha256: unit.source_fingerprint.clone(),
        total_search_count: u32::try_from(searches.len()).ok()?,
        omitted_search_count: 0,
        searches,
    };
    (!diagnostics.searches.is_empty() && diagnostics.validate().is_ok()).then_some(diagnostics)
}

fn release_v4_research_sessions<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    checkpoint: &ResourceFactResearchV4Checkpoint,
    reason: ResourceFactResearchReleaseReason,
) -> Result<(), DirectIndexExecutionError> {
    let plan = checkpoint
        .research_session_release_plan(reason)
        .map_err(|error| execution_error(error.code()))?;
    let mut first_error = None;
    for job_id in plan.research_session_ids {
        if let Err(error) = release_research_job_bounded(llm, trace, &job_id) {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn release_research_job_bounded<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    job_id: &str,
) -> Result<(), DirectIndexExecutionError> {
    let mut final_error = None;
    for attempt in 0..RESOURCE_RESEARCH_SESSION_RELEASE_ATTEMPTS {
        match llm.release_research_session(
            trace,
            &LlmToolboxReleaseSessionRequest {
                job_id: job_id.to_owned(),
            },
        ) {
            Ok(result) if result.released => return Ok(()),
            Ok(_) => {
                final_error = Some(execution_error("llm.research_session.release_incomplete"));
            }
            Err(error) => {
                final_error = Some(llm_execution_error_with_retry(
                    error.code,
                    DirectIndexErrorDisposition::Fail,
                    error.retry_after_ms,
                ));
            }
        }
        if attempt + 1 < RESOURCE_RESEARCH_SESSION_RELEASE_ATTEMPTS {
            std::thread::sleep(
                RESOURCE_RESEARCH_SESSION_RELEASE_RETRY_DELAY
                    .saturating_mul(u32::try_from(attempt + 1).unwrap_or(u32::MAX)),
            );
        }
    }
    Err(final_error.unwrap_or_else(|| execution_error("llm.research_session.release_incomplete")))
}

fn release_v4_invocation_sessions<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    invocation: Option<&ResourceManagerIndexLlmInvocation>,
    reason: ResourceFactResearchReleaseReason,
) -> Result<(), DirectIndexExecutionError> {
    if let Some(invocation) = invocation
        && invocation_has_fact_research_phase_marker(invocation)
        && decode_resource_staged_execution_envelope(&invocation.context).is_err()
    {
        return release_research_job_bounded(llm, trace, &invocation.request.job_id);
    }
    let Some(checkpoint) = invocation
        .and_then(|invocation| decode_resource_staged_execution_envelope(&invocation.context).ok())
        .and_then(|envelope| match envelope.phase {
            ResourceStagedExecutionPhase::FactUnitsV4 { checkpoint, .. } => Some(checkpoint),
            _ => None,
        })
    else {
        return Ok(());
    };
    release_v4_research_sessions(llm, trace, &checkpoint, reason)
}

fn invocation_has_fact_research_phase_marker(
    invocation: &ResourceManagerIndexLlmInvocation,
) -> bool {
    invocation
        .context
        .get("schema_id")
        .and_then(serde_json::Value::as_str)
        == Some(
            yichen_resource::staged_execution_envelope::RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_ID,
        )
        && invocation
            .context
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            == Some(u64::from(
                yichen_resource::staged_execution_envelope::RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION,
            ))
        && invocation
            .context
            .get("engine_version")
            .and_then(serde_json::Value::as_u64)
            == Some(u64::from(
                yichen_resource::staged_execution_envelope::RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
            ))
        && invocation
            .context
            .pointer("/phase/phase")
            .and_then(serde_json::Value::as_str)
            == Some("fact_units_v4")
}

#[cfg(test)]
fn invocation_has_obsolete_fact_research_checkpoint(
    invocation: &ResourceManagerIndexLlmInvocation,
) -> bool {
    inspect_resource_staged_execution_fact_research_checkpoint_header(&invocation.context)
        .is_err_and(|error| {
            error.code()
                == yichen_resource::fact_research_v4::RESOURCE_FACT_RESEARCH_ENGINE_OBSOLETE_CODE
        })
}

fn invocation_fact_research_checkpoint_failure_code(
    invocation: &ResourceManagerIndexLlmInvocation,
) -> Option<&'static str> {
    if !invocation_has_fact_research_phase_marker(invocation) {
        return None;
    }
    match inspect_resource_staged_execution_fact_research_checkpoint_header(&invocation.context) {
        Err(error) => Some(error.code()),
        Ok(Some(_)) if decode_resource_staged_execution_envelope(&invocation.context).is_err() => {
            Some(yichen_resource::fact_research_v4::RESOURCE_FACT_RESEARCH_CHECKPOINT_INVALID_CODE)
        }
        Ok(Some(_)) => None,
        Ok(None) => {
            Some(yichen_resource::fact_research_v4::RESOURCE_FACT_RESEARCH_CHECKPOINT_INVALID_CODE)
        }
    }
}

fn release_workbench_job_best_effort<T: DirectIndexLlmPort>(
    llm: &T,
    trace: &TraceContext,
    job_id: &str,
) {
    if let Err(error) = llm.release_research_session(
        trace,
        &LlmToolboxReleaseSessionRequest {
            job_id: job_id.to_owned(),
        },
    ) {
        resource_index_debug("release_workbench_job", &error.code);
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_staged_v4_fact_units<T, L>(
    llm: &T,
    trace: &TraceContext,
    claim: &ResourceManagerIndexClaim,
    pipeline_snapshot: &ResourceIndexPipelineBatchSnapshot,
    policy: &DirectIndexExecutionPolicy,
    now_unix_ms: u64,
    generation_started_at_unix_ms: u64,
    batch_default_route: &LlmToolboxRoute,
    mut envelope: ResourceStagedExecutionEnvelope,
    control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
    ledger: &mut L,
) -> Result<DirectIndexExecutionCompletion, DirectIndexExecutionError>
where
    T: DirectIndexLlmPort,
    L: DirectIndexInvocationLedger,
{
    loop {
        checkpoint_invocation_control(llm, trace, ledger)?;
        let (boundary, plan, current_unit_index, checkpoint) = match &envelope.phase {
            ResourceStagedExecutionPhase::FactUnitsV4 {
                boundary,
                plan,
                current_unit_index,
                checkpoint,
                ..
            } => (
                boundary.clone(),
                plan.clone(),
                *current_unit_index,
                checkpoint.clone(),
            ),
            _ => {
                return Err(execution_error(
                    "resource.fact_research_v4_checkpoint_invalid",
                ));
            }
        };
        let current_index = usize::try_from(current_unit_index)
            .map_err(|_| execution_error("resource.staged_execution_fact_unit_plan_invalid"))?;
        let entry =
            plan.entries.get(current_index).cloned().ok_or_else(|| {
                execution_error("resource.staged_execution_fact_unit_plan_invalid")
            })?;
        let context = staged_envelope_context(&envelope)?;
        match checkpoint
            .next_action()
            .map_err(|error| execution_error(error.code()))?
        {
            Some(ResourceFactResearchV4Action::SubmitLlm {
                expected_state_revision,
                request,
                ..
            }) => {
                match ledger.current() {
                    None => ledger.prepare(
                        &request,
                        0,
                        generation_started_at_unix_ms,
                        &context,
                        now_unix_ms,
                    )?,
                    Some(invocation)
                        if invocation.phase == ResourceManagerIndexLlmInvocationPhase::Prepared
                            && invocation.request == request
                            && invocation.context == context => {}
                    Some(invocation)
                        if invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
                            && invocation.request == request
                            && invocation.context == context => {}
                    Some(invocation)
                        if invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
                            && invocation.context == context =>
                    {
                        ledger.rotate_completed_v3_invocation(
                            &context,
                            &request,
                            &context,
                            unix_time_ms().map_err(|_| checkpoint_error())?,
                        )?;
                    }
                    Some(_) => return Err(checkpoint_error()),
                }
                let output = match execute_checkpointed_invocation(
                    llm,
                    trace,
                    &TemporaryDirectIndexRoute {
                        provider: TemporaryDirectIndexProvider::CompatibleChat,
                        channel_id: request.channel_id.clone(),
                        model_id: request.model_id.clone(),
                        definition_fingerprint: request.definition_fingerprint.clone(),
                    },
                    policy,
                    control,
                    ledger,
                    DirectIndexErrorStage::General,
                    now_unix_ms,
                ) {
                    Ok(output) => output,
                    Err(error) if error.accepted_terminal_model_task_failure => {
                        let accepted = ledger.current().ok_or_else(checkpoint_error)?;
                        if accepted.phase != ResourceManagerIndexLlmInvocationPhase::Accepted
                            || accepted.request != request
                            || accepted.context != context
                        {
                            return Err(checkpoint_error());
                        }
                        let expected_context = accepted.context;
                        let mut next_checkpoint = checkpoint;
                        next_checkpoint
                            .apply_workbench_failure_for_job(
                                expected_state_revision,
                                &request.job_id,
                                &request.step_id,
                                &error.code,
                                unix_time_ms().map_err(|_| checkpoint_error())?,
                            )
                            .map_err(|error| execution_error(error.code()))?;
                        let mut next_envelope = envelope.clone();
                        update_resource_staged_fact_unit_v4_checkpoint(
                            &mut next_envelope,
                            next_checkpoint,
                        )
                        .map_err(|error| execution_error(error.code()))?;
                        let next_context = staged_envelope_context(&next_envelope)?;
                        ledger.checkpoint_accepted_context(
                            &expected_context,
                            &next_context,
                            unix_time_ms().map_err(|_| checkpoint_error())?,
                        )?;
                        release_research_job_bounded(llm, trace, &request.job_id)?;
                        envelope = next_envelope;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                let completed = ledger.current().ok_or_else(checkpoint_error)?;
                let expected_context = completed.context;
                let mut next_checkpoint = checkpoint;
                next_checkpoint
                    .apply_workbench_output_for_job(
                        expected_state_revision,
                        &request.job_id,
                        &request.step_id,
                        output,
                        unix_time_ms().map_err(|_| checkpoint_error())?,
                    )
                    .map_err(|error| execution_error(error.code()))?;
                let mut next_envelope = envelope.clone();
                update_resource_staged_fact_unit_v4_checkpoint(&mut next_envelope, next_checkpoint)
                    .map_err(|error| execution_error(error.code()))?;
                let next_context = staged_envelope_context(&next_envelope)?;
                ledger.checkpoint_accepted_context(
                    &expected_context,
                    &next_context,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                )?;
                release_research_job_bounded(llm, trace, &request.job_id)?;
                envelope = next_envelope;
            }
            Some(ResourceFactResearchV4Action::CommitReview {
                expected_state_revision,
                commit_token,
                unit,
            }) => {
                verify_envelope_boundary_source(claim, &envelope)?;
                let working = materialize_resource_boundary_projection(
                    &claim.resource,
                    &boundary.projection,
                    generation_started_at_unix_ms,
                )
                .map_err(|_| {
                    execution_error("resource.staged_execution_boundary_projection_invalid")
                })?;
                let unit_working = select_fact_unit_working(&working, &entry)?;
                let (snapshot, mut receipt) = v4_completed_unit_snapshot(claim, &unit)?;
                receipt.run_id = entry.unit_run_id.clone();
                receipt
                    .validate()
                    .map_err(|_| execution_error("resource.fact_research_v4_receipt_invalid"))?;
                let projection = prepare_stage1_review_projection(
                    claim,
                    &unit_working,
                    generation_started_at_unix_ms,
                    snapshot,
                    &entry.unit_run_id,
                )?;
                let scopes = vec![fact_unit_review_scope(&entry)];
                let units = build_resource_index_fact_review_units(
                    &projection.items,
                    &projection.fact_snapshot,
                    &scopes,
                    &entry.unit_run_id,
                    receipt.completed_at_unix_ms,
                )
                .map_err(|_| {
                    execution_error("resource.staged_execution_fact_review_unit_invalid")
                })?;
                let review_unit = units
                    .first()
                    .filter(|candidate| units.len() == 1 && candidate.unit_id == entry.unit_id)
                    .ok_or_else(|| {
                        execution_error("resource.staged_execution_fact_review_unit_invalid")
                    })?;
                let owns_package_facts = fact_unit_owns_package_fields(claim, &plan, current_index);
                let publication_intent =
                    fact_unit_publication_intent(claim, &entry, owns_package_facts)?;
                let mut payload = build_pending_fact_review_payload_with_intent(
                    &projection.source_snapshot,
                    &projection.package_script_facts,
                    &projection.package_semantics,
                    &projection.items,
                    &projection.fact_snapshot,
                    &scopes,
                    review_unit,
                    owns_package_facts,
                    publication_intent,
                )
                .map_err(|_| {
                    execution_error("resource.staged_execution_fact_review_payload_invalid")
                })?;
                if let Some(diagnostics) = v4_review_search_diagnostics(
                    &unit,
                    &projection.fact_snapshot,
                    &entry.unit_run_id,
                ) {
                    payload =
                        attach_resource_index_pending_fact_search_diagnostics(payload, diagnostics)
                            .map_err(|_| {
                                execution_error(
                                    "resource.staged_execution_fact_review_payload_invalid",
                                )
                            })?;
                }

                let current_invocation = ledger.current().ok_or_else(checkpoint_error)?;
                if current_invocation.phase != ResourceManagerIndexLlmInvocationPhase::Accepted
                    || current_invocation.context != context
                {
                    return Err(checkpoint_error());
                }
                let mut committed_checkpoint = checkpoint;
                committed_checkpoint
                    .apply_review_commit(expected_state_revision, &commit_token)
                    .map_err(|error| execution_error(error.code()))?;
                let mut committed_envelope = envelope.clone();
                update_resource_staged_fact_unit_v4_checkpoint(
                    &mut committed_envelope,
                    committed_checkpoint.clone(),
                )
                .map_err(|error| execution_error(error.code()))?;
                let committed_context = staged_envelope_context(&committed_envelope)?;
                ledger.checkpoint_accepted_context(
                    &context,
                    &committed_context,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                )?;

                let next_index = current_index.checked_add(1);
                let mut next_envelope = committed_envelope.clone();
                let next_working = if let Some(next_entry) =
                    next_index.and_then(|index| plan.entries.get(index))
                {
                    let package_reference_context = extend_package_reference_context(
                        &committed_checkpoint
                            .start
                            .mechanical_input
                            .package_reference_context,
                        &projection.fact_snapshot,
                    )?;
                    let next_working = select_fact_unit_working(&working, next_entry)?;
                    let next_checkpoint = build_enveloped_v4_checkpoint(
                        claim,
                        pipeline_snapshot,
                        batch_default_route,
                        &next_working,
                        &boundary.projection.source_fingerprint_sha256,
                        next_entry,
                        &package_reference_context,
                    )?;
                    advance_resource_staged_execution_to_next_fact_unit_v4(
                        &mut next_envelope,
                        &entry.unit_id,
                        next_checkpoint,
                    )
                    .map_err(|error| execution_error(error.code()))?;
                    Some(next_working)
                } else {
                    complete_resource_staged_execution_review_ready_v4(
                        &mut next_envelope,
                        &entry.unit_id,
                    )
                    .map_err(|error| execution_error(error.code()))?;
                    None
                };
                let next_context = staged_envelope_context(&next_envelope)?;
                let disposition = ledger.enqueue_pending_review_unit_and_advance(
                    &committed_context,
                    &next_context,
                    &payload,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                )?;
                match (disposition, next_working) {
                    (PendingReviewAdvance::NextUnit, Some(_)) => {
                        envelope = next_envelope;
                    }
                    (PendingReviewAdvance::ReviewReady, None) => {
                        return Ok(DirectIndexExecutionCompletion::Stage1ReviewReady);
                    }
                    _ => return Err(checkpoint_error()),
                }
            }
            None => {
                return Err(execution_error(
                    "resource.fact_research_v4_checkpoint_invalid",
                ));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_enveloped_staged_index<T, L>(
    llm: &T,
    trace: &TraceContext,
    claim: &ResourceManagerIndexClaim,
    pipeline_snapshot: &ResourceIndexPipelineBatchSnapshot,
    default_route: &TemporaryDirectIndexRoute,
    policy: &DirectIndexExecutionPolicy,
    now_unix_ms: u64,
    batch_default_route: &LlmToolboxRoute,
    control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
    ledger: &mut L,
) -> Result<DirectIndexExecutionCompletion, DirectIndexExecutionError>
where
    T: DirectIndexLlmPort + ExternalEvidenceSearchPort,
    L: DirectIndexInvocationLedger,
{
    let prompt_catalog = claim
        .batch
        .prompt_catalog
        .as_ref()
        .ok_or_else(|| execution_error("resource.staged_execution_prompt_catalog_missing"))?;
    let generation = claim.resource.index_execution.attempt_count;
    let package_root = Path::new(&claim.resource.absolute_folder_path);
    let expected_binding = expected_staged_execution_binding(claim, batch_default_route)?;
    validate_fact_review_rerun_claim(claim)?;
    let existing = ledger.current();
    let generation_started_at_unix_ms = existing.as_ref().map_or(now_unix_ms, |invocation| {
        invocation.generation_started_at_unix_ms
    });
    let mut envelope = if let Some(invocation) = existing {
        let envelope = decode_resource_staged_execution_envelope(&invocation.context)
            .map_err(|error| execution_error(error.code()))?;
        if matches!(
            claim.batch.execution_mode,
            ResourceIndexStageExecutionMode::Automatic | ResourceIndexStageExecutionMode::FactsOnly
        ) && envelope.engine_version != RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION
        {
            return Err(execution_error(
                "resource.staged_execution_previous_checkpoint_discarded",
            ));
        }
        if invocation.generation != generation
            || invocation.generation_started_at_unix_ms != generation_started_at_unix_ms
            || !staged_envelope_invocation_job_id_matches(&envelope, &invocation)
        {
            return Err(execution_error(
                "resource.index_invocation_checkpoint_invalid",
            ));
        }
        validate_resource_staged_execution_binding(&envelope, &expected_binding)
            .map_err(|error| execution_error(error.code()))?;
        validate_resource_staged_execution_prompt_catalog(&envelope, prompt_catalog)
            .map_err(|error| execution_error(error.code()))?;
        envelope
    } else {
        let ignored_root_entry_names =
            vec![expected_binding.credential.credential_file_name.clone()];
        let boundary = if fact_review_rerun_for_claim(claim).is_some() {
            restore_reviewed_resource_boundary_checkpoint(
                &claim.resource,
                &ignored_root_entry_names,
            )
            .map_err(|_| execution_error("resource.staged_execution_boundary_runtime_failed"))?
        } else {
            initialize_resource_boundary_checkpoint_with_ignored_root_entry_names(
                package_root,
                &ignored_root_entry_names,
            )
            .map_err(|_| execution_error("resource.staged_execution_boundary_runtime_failed"))?
        };
        let mut envelope = initialize_resource_staged_execution_envelope(
            expected_binding.clone(),
            boundary,
            prompt_catalog,
        )
        .map_err(|error| execution_error(error.code()))?;
        let request = prepare_next_resource_staged_boundary_request(
            &mut envelope,
            package_root,
            prompt_catalog,
        )
        .map_err(|error| execution_error(error.code()))?;
        if let Some(request) = request {
            let context = staged_envelope_context(&envelope)?;
            ledger.prepare(
                &request,
                0,
                generation_started_at_unix_ms,
                &context,
                now_unix_ms,
            )?;
        } else {
            let projection = match &envelope.phase {
                ResourceStagedExecutionPhase::Boundary { checkpoint, .. } => {
                    yichen_resource::resource_boundary_index::project_resource_boundary_checkpoint(
                        checkpoint,
                    )
                    .map_err(|_| {
                        execution_error("resource.staged_execution_boundary_projection_invalid")
                    })?
                }
                _ => {
                    return Err(execution_error(
                        "resource.staged_execution_boundary_checkpoint_invalid",
                    ));
                }
            };
            envelope = match transition_completed_boundary(
                claim,
                pipeline_snapshot,
                batch_default_route,
                generation,
                generation_started_at_unix_ms,
                now_unix_ms,
                envelope,
                projection,
            )? {
                CompletedBoundaryTransition::Continue(envelope) => envelope,
                CompletedBoundaryTransition::BoundaryReview { .. } => {
                    return Err(execution_error(
                        "resource.index_invocation_checkpoint_missing",
                    ));
                }
            };
        }
        envelope
    };

    loop {
        validate_resource_staged_execution_binding(&envelope, &expected_binding)
            .map_err(|error| execution_error(error.code()))?;
        validate_resource_staged_execution_prompt_catalog(&envelope, prompt_catalog)
            .map_err(|error| execution_error(error.code()))?;
        match &envelope.phase {
            ResourceStagedExecutionPhase::Pipeline { .. } => {
                return Err(execution_error(
                    "resource.staged_execution_legacy_checkpoint_forbidden",
                ));
            }
            ResourceStagedExecutionPhase::Facts {
                boundary,
                checkpoint,
            } => {
                if matches!(
                    claim.batch.execution_mode,
                    ResourceIndexStageExecutionMode::Automatic
                        | ResourceIndexStageExecutionMode::FactsOnly
                ) {
                    return Err(execution_error(
                        "resource.staged_execution_previous_fact_checkpoint_discarded",
                    ));
                }
                verify_envelope_boundary_source(claim, &envelope)?;
                let working = materialize_resource_boundary_projection(
                    &claim.resource,
                    &boundary.projection,
                    generation_started_at_unix_ms,
                )
                .map_err(|_| {
                    execution_error("resource.staged_execution_boundary_projection_invalid")
                })?;
                return execute_staged_facts_checkpoint(
                    llm,
                    trace,
                    Some(claim),
                    pipeline_snapshot,
                    default_route,
                    policy,
                    now_unix_ms,
                    generation_started_at_unix_ms,
                    working,
                    boundary.projection.source_fingerprint_sha256.clone(),
                    batch_default_route.clone(),
                    checkpoint.clone(),
                    Some(envelope),
                    control,
                    ledger,
                );
            }
            ResourceStagedExecutionPhase::FactUnits {
                boundary,
                plan,
                current_unit_index,
                checkpoint,
            } => {
                verify_envelope_boundary_source(claim, &envelope)?;
                let entry = usize::try_from(*current_unit_index)
                    .ok()
                    .and_then(|index| plan.entries.get(index))
                    .ok_or_else(|| {
                        execution_error("resource.staged_execution_fact_unit_plan_invalid")
                    })?
                    .clone();
                let working = materialize_resource_boundary_projection(
                    &claim.resource,
                    &boundary.projection,
                    generation_started_at_unix_ms,
                )
                .map_err(|_| {
                    execution_error("resource.staged_execution_boundary_projection_invalid")
                })?;
                let unit_working = select_fact_unit_working(&working, &entry)?;
                let _ = (
                    checkpoint,
                    unit_working,
                    boundary,
                    default_route,
                    now_unix_ms,
                );
                return Err(execution_error(
                    "resource.staged_execution_previous_fact_checkpoint_discarded",
                ));
            }
            ResourceStagedExecutionPhase::FactUnitsV4 { .. } => {
                verify_envelope_boundary_source(claim, &envelope)?;
                return execute_staged_v4_fact_units(
                    llm,
                    trace,
                    claim,
                    pipeline_snapshot,
                    policy,
                    now_unix_ms,
                    generation_started_at_unix_ms,
                    batch_default_route,
                    envelope,
                    control,
                    ledger,
                );
            }
            ResourceStagedExecutionPhase::BoundaryReviewReady { .. }
            | ResourceStagedExecutionPhase::ReviewReady { .. } => {
                if ledger.current().is_some() {
                    return Err(execution_error(
                        "resource.index_invocation_checkpoint_invalid",
                    ));
                }
                return Ok(DirectIndexExecutionCompletion::Stage1ReviewReady);
            }
            ResourceStagedExecutionPhase::Boundary { .. } => {}
        }

        let invocation = ledger
            .current()
            .ok_or_else(|| execution_error("resource.index_invocation_checkpoint_missing"))?;
        let invocation_state = classify_resource_staged_boundary_invocation(
            &envelope,
            package_root,
            prompt_catalog,
            &invocation.request,
        )
        .map_err(|error| execution_error(error.code()))?;
        match invocation_state {
            ResourceStagedBoundaryInvocationState::Current => {
                validate_resource_staged_boundary_invocation(
                    &envelope,
                    package_root,
                    prompt_catalog,
                    &invocation.request,
                )
                .map_err(|error| execution_error(error.code()))?;
                let request = invocation.request.clone();
                let output_text = match execute_checkpointed_invocation(
                    llm,
                    trace,
                    &TemporaryDirectIndexRoute {
                        provider: TemporaryDirectIndexProvider::CompatibleChat,
                        channel_id: request.channel_id.clone(),
                        model_id: request.model_id.clone(),
                        definition_fingerprint: request.definition_fingerprint.clone(),
                    },
                    policy,
                    control,
                    ledger,
                    DirectIndexErrorStage::General,
                    now_unix_ms,
                ) {
                    Ok(output) => output
                        .pointer("/data/text")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    Err(error) if staged_model_failure_can_freeze(ledger, &error) => {
                        // Provider failure is an untrusted invalid answer for
                        // this boundary attempt. Advance the same bounded
                        // three-attempt boundary protocol so the final outcome
                        // becomes mandatory red review rather than BatchFailed.
                        "{}".to_owned()
                    }
                    Err(error) => return Err(error),
                };
                let expected_context = invocation.context;
                let mut next = envelope.clone();
                let retry_attempt = match apply_resource_staged_boundary_output(
                    &mut next,
                    package_root,
                    prompt_catalog,
                    &request,
                    &output_text,
                )
                .map_err(|error| execution_error(error.code()))?
                {
                    ResourceStagedBoundaryApplyDisposition::Applied => 0,
                    ResourceStagedBoundaryApplyDisposition::RetryPrepared { .. } => {
                        match &next.phase {
                            ResourceStagedExecutionPhase::Boundary {
                                current_work: Some(work),
                                ..
                            } => work.attempt_index,
                            _ => return Err(checkpoint_error()),
                        }
                    }
                };
                let next_context = staged_envelope_context(&next)?;
                ledger.checkpoint_accepted_context(
                    &expected_context,
                    &next_context,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                )?;
                envelope = next;
                wait_for_staged_semantic_retry_backoff(retry_attempt, control)?;
            }
            ResourceStagedBoundaryInvocationState::ConsumedByRetry
            | ResourceStagedBoundaryInvocationState::Applied => {
                let expected_context = invocation.context.clone();
                let mut next = envelope.clone();
                if let Some(request) = prepare_next_resource_staged_boundary_request(
                    &mut next,
                    package_root,
                    prompt_catalog,
                )
                .map_err(|error| execution_error(error.code()))?
                {
                    let next_context = staged_envelope_context(&next)?;
                    ledger.rotate_completed_v3_invocation(
                        &expected_context,
                        &request,
                        &next_context,
                        unix_time_ms().map_err(|_| checkpoint_error())?,
                    )?;
                    envelope = next;
                    continue;
                }

                let projection = match &next.phase {
                    ResourceStagedExecutionPhase::Boundary { checkpoint, .. } => {
                        yichen_resource::resource_boundary_index::project_resource_boundary_checkpoint(
                            checkpoint,
                        )
                        .map_err(|_| {
                            execution_error("resource.staged_execution_boundary_projection_invalid")
                        })?
                    }
                    _ => {
                        return Err(execution_error(
                            "resource.staged_execution_boundary_checkpoint_invalid",
                        ));
                    }
                };
                let transition = transition_completed_boundary(
                    claim,
                    pipeline_snapshot,
                    batch_default_route,
                    generation,
                    generation_started_at_unix_ms,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                    next,
                    projection,
                )?;
                match transition {
                    CompletedBoundaryTransition::Continue(next) => {
                        let next_context = staged_envelope_context(&next)?;
                        ledger.checkpoint_accepted_context(
                            &expected_context,
                            &next_context,
                            unix_time_ms().map_err(|_| checkpoint_error())?,
                        )?;
                        release_workbench_job_best_effort(llm, trace, &claim.run.run_id);
                        envelope = next;
                    }
                    CompletedBoundaryTransition::BoundaryReview {
                        envelope: next,
                        payload,
                    } => {
                        verify_envelope_boundary_source(claim, &next)?;
                        let next_context = staged_envelope_context(&next)?;
                        let disposition = ledger.enqueue_pending_review_unit_and_advance(
                            &expected_context,
                            &next_context,
                            &payload,
                            unix_time_ms().map_err(|_| checkpoint_error())?,
                        )?;
                        if disposition != PendingReviewAdvance::ReviewReady {
                            return Err(checkpoint_error());
                        }
                        release_workbench_job_best_effort(llm, trace, &claim.run.run_id);
                        return Ok(DirectIndexExecutionCompletion::Stage1ReviewReady);
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_staged_index<T, L>(
    llm: &T,
    trace: &TraceContext,
    claim: &ResourceManagerIndexClaim,
    default_route: &TemporaryDirectIndexRoute,
    policy: &DirectIndexExecutionPolicy,
    now_unix_ms: u64,
    control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
    ledger: &mut L,
) -> Result<DirectIndexExecutionCompletion, DirectIndexExecutionError>
where
    T: DirectIndexLlmPort + ExternalEvidenceSearchPort,
    L: DirectIndexInvocationLedger,
{
    control().map_err(|error| normalize_scan_control_error(error, ledger.current().is_some()))?;
    checkpoint_invocation_control(llm, trace, ledger)?;
    let pipeline_snapshot = claim
        .batch
        .pipeline_snapshot
        .as_ref()
        .ok_or_else(|| execution_error("resource.index_pipeline_snapshot_missing"))?;
    pipeline_snapshot
        .validate()
        .map_err(|_| execution_error("resource.index_pipeline_snapshot_invalid"))?;
    let batch_default_route = default_route
        .resolved_route()
        .map_err(|_| execution_error("resource.index_pipeline_default_route_invalid"))?;
    let generation = claim.resource.index_execution.attempt_count;
    if generation == 0 || generation > claim.resource.index_execution.max_attempts {
        return Err(execution_error("resource.index_attempt_invalid"));
    }
    if let Some(failure_code) = ledger
        .current()
        .as_ref()
        .and_then(invocation_fact_research_checkpoint_failure_code)
    {
        return Err(execution_error(failure_code));
    }
    if let Some(invocation) = ledger.current()
        && yichen_resource::inspect_resource_index_pipeline_checkpoint_header(&invocation.context)
            .is_ok_and(|header| {
                header.checkpoint_engine
                    == yichen_resource::ResourceIndexPipelineCheckpointEngine::LegacyMonolithV2
            })
    {
        return Err(execution_error(
            "resource.staged_execution_legacy_checkpoint_forbidden",
        ));
    }
    let existing = ledger.current();
    let existing_is_envelope = existing.as_ref().is_some_and(|invocation| {
        decode_resource_staged_execution_envelope(&invocation.context).is_ok()
    });
    if matches!(
        claim.batch.execution_mode,
        ResourceIndexStageExecutionMode::Automatic | ResourceIndexStageExecutionMode::FactsOnly
    ) {
        if existing.is_some() && !existing_is_envelope {
            return Err(execution_error(
                "resource.staged_execution_legacy_checkpoint_forbidden",
            ));
        }
        if claim.batch.prompt_catalog.is_none() {
            return Err(execution_error(
                "resource.staged_execution_prompt_catalog_missing",
            ));
        }
        return execute_enveloped_staged_index(
            llm,
            trace,
            claim,
            pipeline_snapshot,
            default_route,
            policy,
            now_unix_ms,
            &batch_default_route,
            control,
            ledger,
        );
    }
    if existing_is_envelope || (existing.is_none() && claim.batch.prompt_catalog.is_some()) {
        return execute_enveloped_staged_index(
            llm,
            trace,
            claim,
            pipeline_snapshot,
            default_route,
            policy,
            now_unix_ms,
            &batch_default_route,
            control,
            ledger,
        );
    }
    Err(execution_error(
        "resource.staged_execution_legacy_checkpoint_forbidden",
    ))
}

pub(crate) struct ResourceIndexReviewRefillExecutionSuccess {
    pub completion: ResourceIndexFactReviewRefillCompletion,
    pub checkpoint: ResourceIndexReviewRefillCheckpointRecord,
}

pub(crate) struct ResourceIndexReviewRefillExecutionFailure {
    pub code: String,
    pub checkpoint: ResourceIndexReviewRefillCheckpointRecord,
}

trait ReviewRefillClock {
    fn elapsed(&self) -> Duration;
    fn sleep(&self, duration: Duration);
}

struct SystemReviewRefillClock {
    started: Instant,
}

impl SystemReviewRefillClock {
    fn start() -> Self {
        Self {
            started: Instant::now(),
        }
    }
}

impl ReviewRefillClock for SystemReviewRefillClock {
    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

fn review_refill_remaining<C: ReviewRefillClock>(
    clock: &C,
    max_wall_time: Duration,
) -> Option<Duration> {
    max_wall_time
        .checked_sub(clock.elapsed())
        .filter(|remaining| !remaining.is_zero())
}

fn sleep_within_review_refill_deadline<C: ReviewRefillClock>(
    clock: &C,
    max_wall_time: Duration,
    requested: Duration,
) -> bool {
    let Some(remaining) = review_refill_remaining(clock, max_wall_time) else {
        return false;
    };
    clock.sleep(requested.min(remaining));
    review_refill_remaining(clock, max_wall_time).is_some()
}

fn cancel_active_review_refill_invocation<T, L>(
    llm: &T,
    trace: &TraceContext,
    ledger: &L,
) -> Result<(), DirectIndexExecutionError>
where
    T: DirectIndexLlmPort,
    L: DirectIndexInvocationLedger,
{
    if let Some(invocation) = ledger.current().filter(|invocation| {
        matches!(
            invocation.phase,
            ResourceManagerIndexLlmInvocationPhase::Submitting
                | ResourceManagerIndexLlmInvocationPhase::Accepted
        )
    }) {
        // The refill has already crossed its local cancellation fence. Model
        // cleanup is bounded and diagnostic-only; it cannot replace the
        // original cancelled/timeout terminal with a recovery hold.
        let _ = request_invocation_cancellation(llm, trace, &invocation);
    }
    Ok(())
}

fn review_refill_wall_time_exhausted<T, L>(
    llm: &T,
    trace: &TraceContext,
    ledger: &L,
) -> Result<DirectIndexExecutionError, DirectIndexExecutionError>
where
    T: DirectIndexLlmPort,
    L: DirectIndexInvocationLedger,
{
    cancel_active_review_refill_invocation(llm, trace, ledger)?;
    Ok(execution_error(
        "resource.index_review_refill_wall_time_exhausted",
    ))
}

#[allow(clippy::too_many_arguments)]
fn execute_review_refill_with_deadline<T, L, C, Execute, PrepareRetry>(
    llm: &T,
    trace: &TraceContext,
    ledger: &mut L,
    clock: &C,
    max_wall_time: Duration,
    mut execute_once: Execute,
    mut prepare_retry: PrepareRetry,
) -> Result<DirectIndexExecutionCompletion, DirectIndexExecutionError>
where
    T: DirectIndexLlmPort,
    L: DirectIndexInvocationLedger,
    C: ReviewRefillClock,
    Execute: FnMut(&mut L) -> Result<DirectIndexExecutionCompletion, DirectIndexExecutionError>,
    PrepareRetry:
        FnMut(&mut L, &DirectIndexExecutionError) -> Result<bool, DirectIndexExecutionError>,
{
    loop {
        if review_refill_remaining(clock, max_wall_time).is_none() {
            return Err(review_refill_wall_time_exhausted(llm, trace, ledger)?);
        }
        match execute_once(ledger) {
            Ok(completion) => return Ok(completion),
            Err(error) if error.code == RESOURCE_INDEX_REVIEW_REFILL_CANCELLED_CODE => {
                cancel_active_review_refill_invocation(llm, trace, ledger)?;
                return Err(error);
            }
            Err(error)
                if error.disposition == DirectIndexErrorDisposition::ResumeCurrentInvocation =>
            {
                let delay = error
                    .retry_after_ms
                    .map(Duration::from_millis)
                    .unwrap_or(DIRECT_INDEX_POLL_INTERVAL);
                if !sleep_within_review_refill_deadline(clock, max_wall_time, delay) {
                    return Err(review_refill_wall_time_exhausted(llm, trace, ledger)?);
                }
            }
            Err(error) if error.disposition == DirectIndexErrorDisposition::RetryNextInvocation => {
                if ledger.current().is_some_and(|invocation| {
                    invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
                }) {
                    ledger.mark_terminal_failed(
                        &error.code,
                        unix_time_ms().map_err(|_| checkpoint_error())?,
                    )?;
                }
                if review_refill_remaining(clock, max_wall_time).is_none() {
                    return Err(review_refill_wall_time_exhausted(llm, trace, ledger)?);
                }
                if !prepare_retry(ledger, &error)? {
                    return Err(error);
                }
                if review_refill_remaining(clock, max_wall_time).is_none() {
                    return Err(review_refill_wall_time_exhausted(llm, trace, ledger)?);
                }
                let delay = error
                    .retry_after_ms
                    .map(Duration::from_millis)
                    .unwrap_or_else(|| Duration::from_millis(INDEX_RETRY_BASE_DELAY_MS));
                if !sleep_within_review_refill_deadline(clock, max_wall_time, delay) {
                    return Err(review_refill_wall_time_exhausted(llm, trace, ledger)?);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn cancel_pending_review_refill_invocations(
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    actor_id: &str,
    trace: &TraceContext,
    checkpoints: &[ResourceIndexReviewRefillCheckpointRecord],
) -> bool {
    let actor_llm = ActorPinnedDirectIndexLlm {
        workbench,
        actor_id,
    };
    let mut resources_released = true;
    for invocation in checkpoints
        .iter()
        .filter_map(|checkpoint| checkpoint.invocation.as_ref())
        .filter(|invocation| {
            matches!(
                invocation.phase,
                ResourceManagerIndexLlmInvocationPhase::Submitting
                    | ResourceManagerIndexLlmInvocationPhase::Accepted
            )
        })
    {
        if cancel_invocation_and_confirm(&actor_llm, trace, invocation).is_err() {
            resources_released = false;
        }
    }
    for checkpoint in checkpoints.iter().filter_map(|record| {
        record
            .checkpoint
            .as_ref()
            .and_then(|value| decode_review_refill_v4_checkpoint(value).ok())
    }) {
        if release_v4_research_sessions(
            &actor_llm,
            trace,
            &checkpoint,
            ResourceFactResearchReleaseReason::BatchCancelled,
        )
        .is_err()
        {
            resources_released = false;
        }
    }
    resources_released
}

fn build_review_refill_v4_checkpoint(
    plan: &ResourceIndexFactReviewRefillPlan,
    pending: &ResourceIndexPendingReviewRecord,
    refill_run_id: &str,
    fact_generation: u64,
    mechanical_input: ResourceFactMechanicalInput,
) -> Result<ResourceFactResearchV4Checkpoint, DirectIndexExecutionError> {
    if plan.targets.iter().any(|target| target.item_id.is_none()) {
        return Err(execution_error(
            "resource.index_review_refill_v4_package_target_unsupported",
        ));
    }
    let field_contracts = plan
        .field_contracts
        .iter()
        .filter(|field| {
            matches!(
                field.scope,
                ResourceFactFieldScope::Item | ResourceFactFieldScope::PackageAndItem
            )
        })
        .cloned()
        .collect::<Vec<_>>();
    let commit_unit_kind = match pending.unit_kind {
        ResourceIndexPendingReviewUnitKind::StandaloneFact => {
            ResourceFactResearchCommitUnitKind::StandaloneItem
        }
        ResourceIndexPendingReviewUnitKind::ContainingGroupFact => {
            ResourceFactResearchCommitUnitKind::ContainingGroup
        }
        ResourceIndexPendingReviewUnitKind::Boundary => {
            return Err(execution_error(
                "resource.index_review_refill_payload_invalid",
            ));
        }
    };
    let credential_revision = pending
        .payload
        .as_fact()
        .map(|fact| fact.source_snapshot.credential_revision)
        .ok_or_else(|| execution_error("resource.index_review_refill_payload_invalid"))?;
    ResourceFactResearchV4Checkpoint::start(ResourceFactResearchV4Start {
        run_id: refill_run_id.to_owned(),
        source_fingerprint: plan.source_fingerprint_sha256.clone(),
        credential_revision,
        fact_generation,
        mechanical_input,
        field_contracts,
        classification_options: plan.classification_options.clone(),
        prompt_catalog: plan.prompt_catalog.clone(),
        route: plan.frozen_route.clone(),
        commit_unit: ResourceFactResearchCommitUnit {
            unit_id: pending.unit_id.clone(),
            kind: commit_unit_kind,
        },
        review_queue_gate: ResourceFactResearchReviewQueueGate {
            observed_revision: pending.revision,
            pending_units: 0,
        },
    })
    .map_err(|error| execution_error(error.code()))
}

#[allow(clippy::too_many_arguments)]
fn execute_review_refill_v4_checkpoint<T, L>(
    llm: &T,
    trace: &TraceContext,
    policy: &DirectIndexExecutionPolicy,
    generation_started_at_unix_ms: u64,
    fact_snapshot_revision: u64,
    refill_run_id: &str,
    base_checkpoint: &ResourceFactResearchV4Checkpoint,
    control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
    ledger: &mut L,
) -> Result<DirectIndexExecutionCompletion, DirectIndexExecutionError>
where
    T: DirectIndexLlmPort,
    L: DirectIndexInvocationLedger,
{
    loop {
        let mut checkpoint = match ledger.current() {
            Some(invocation) => decode_review_refill_v4_checkpoint(&invocation.context)?,
            None => base_checkpoint.clone(),
        };
        let context = review_refill_v4_context(&checkpoint)?;
        match checkpoint
            .next_action()
            .map_err(|error| execution_error(error.code()))?
        {
            Some(ResourceFactResearchV4Action::SubmitLlm {
                expected_state_revision,
                request,
                ..
            }) => {
                match ledger.current() {
                    None => ledger.prepare(
                        &request,
                        0,
                        generation_started_at_unix_ms,
                        &context,
                        unix_time_ms().map_err(|_| checkpoint_error())?,
                    )?,
                    Some(invocation)
                        if invocation.phase == ResourceManagerIndexLlmInvocationPhase::Prepared
                            && invocation.request == request
                            && invocation.context == context => {}
                    Some(invocation)
                        if invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
                            && invocation.request == request
                            && invocation.context == context => {}
                    Some(invocation)
                        if invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
                            && invocation.context == context =>
                    {
                        ledger.rotate_completed_v3_invocation(
                            &context,
                            &request,
                            &context,
                            unix_time_ms().map_err(|_| checkpoint_error())?,
                        )?;
                    }
                    Some(_) => return Err(checkpoint_error()),
                }
                let output = match execute_checkpointed_invocation(
                    llm,
                    trace,
                    &TemporaryDirectIndexRoute {
                        provider: TemporaryDirectIndexProvider::CompatibleChat,
                        channel_id: request.channel_id.clone(),
                        model_id: request.model_id.clone(),
                        definition_fingerprint: request.definition_fingerprint.clone(),
                    },
                    policy,
                    control,
                    ledger,
                    DirectIndexErrorStage::General,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                ) {
                    Ok(output) => output,
                    Err(error) if error.accepted_terminal_model_task_failure => {
                        let accepted = ledger.current().ok_or_else(checkpoint_error)?;
                        if accepted.phase != ResourceManagerIndexLlmInvocationPhase::Accepted
                            || accepted.request != request
                            || accepted.context != context
                        {
                            return Err(checkpoint_error());
                        }
                        checkpoint
                            .apply_workbench_failure_for_job(
                                expected_state_revision,
                                &request.job_id,
                                &request.step_id,
                                &error.code,
                                unix_time_ms().map_err(|_| checkpoint_error())?,
                            )
                            .map_err(|error| execution_error(error.code()))?;
                        let next_context = review_refill_v4_context(&checkpoint)?;
                        ledger.checkpoint_accepted_context(
                            &context,
                            &next_context,
                            unix_time_ms().map_err(|_| checkpoint_error())?,
                        )?;
                        release_research_job_bounded(llm, trace, &request.job_id)?;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                let accepted = ledger.current().ok_or_else(checkpoint_error)?;
                if accepted.phase != ResourceManagerIndexLlmInvocationPhase::Accepted
                    || accepted.context != context
                {
                    return Err(checkpoint_error());
                }
                checkpoint
                    .apply_workbench_output_for_job(
                        expected_state_revision,
                        &request.job_id,
                        &request.step_id,
                        output,
                        unix_time_ms().map_err(|_| checkpoint_error())?,
                    )
                    .map_err(|error| execution_error(error.code()))?;
                let next_context = review_refill_v4_context(&checkpoint)?;
                ledger.checkpoint_accepted_context(
                    &context,
                    &next_context,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                )?;
                release_research_job_bounded(llm, trace, &request.job_id)?;
            }
            Some(ResourceFactResearchV4Action::CommitReview {
                expected_state_revision,
                commit_token,
                unit,
            }) => {
                let accepted = ledger.current().ok_or_else(checkpoint_error)?;
                if accepted.phase != ResourceManagerIndexLlmInvocationPhase::Accepted
                    || accepted.context != context
                {
                    return Err(checkpoint_error());
                }
                let (snapshot, receipt) = v4_completed_unit_snapshot_with_revision(
                    &unit,
                    fact_snapshot_revision,
                    refill_run_id,
                    "attempt-1-facts-receipt",
                )?;
                checkpoint
                    .apply_review_commit(expected_state_revision, &commit_token)
                    .map_err(|error| execution_error(error.code()))?;
                let committed_context = review_refill_v4_context(&checkpoint)?;
                ledger.checkpoint_accepted_context(
                    &context,
                    &committed_context,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                )?;
                return Ok(DirectIndexExecutionCompletion::ReviewRefillFacts { snapshot, receipt });
            }
            None => {
                return Err(execution_error(
                    "resource.index_review_refill_checkpoint_invalid",
                ));
            }
        }
    }
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
pub(crate) fn execute_pending_review_fact_refill(
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    actor_id: &str,
    trace: &TraceContext,
    store: &PostgresResourceIdentityStore,
    checkpoint_record: ResourceIndexReviewRefillCheckpointRecord,
    plan: &ResourceIndexFactReviewRefillPlan,
    pending: &ResourceIndexPendingReviewRecord,
    mut working: ResourceManagerResourceInfo,
    _pipeline_snapshot: &ResourceIndexPipelineBatchSnapshot,
    refill_run_id: &str,
    now_unix_ms: u64,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<ResourceIndexReviewRefillExecutionSuccess, ResourceIndexReviewRefillExecutionFailure> {
    let mut ledger = PersistedReviewRefillInvocationLedger::new(store, checkpoint_record);
    let execute = || -> Result<DirectIndexExecutionCompletion, DirectIndexExecutionError> {
        if is_cancelled() {
            return Err(llm_execution_error(
                RESOURCE_INDEX_REVIEW_REFILL_CANCELLED_CODE.to_owned(),
                DirectIndexErrorDisposition::ControlCancelled,
            ));
        }
        yichen_resource::validate_resource_index_fact_review_refill_plan_against_record(
            plan, pending,
        )
        .map_err(|_| execution_error("resource.index_review_refill_plan_invalid"))?;
        let fact = pending
            .payload
            .as_fact()
            .ok_or_else(|| execution_error("resource.index_review_refill_payload_invalid"))?;
        if fact
            .items
            .iter()
            .map(|item| item.item_id.as_str())
            .ne(pending.item_ids.iter().map(String::as_str))
        {
            return Err(execution_error(
                "resource.index_review_refill_item_binding_invalid",
            ));
        }
        let pending_item_ids = pending.item_ids.iter().cloned().collect::<BTreeSet<_>>();
        let package_reference_context =
            reviewed_package_reference_context(&working, &pending_item_ids);
        working.package_name = fact.source_snapshot.package_name.clone();
        working.credential_revision = fact.source_snapshot.credential_revision;
        working.total_size_bytes = fact.source_snapshot.total_size_bytes;
        working.script_facts = fact.package_script_facts.clone();
        working.llm_semantics = fact.package_semantics.clone();
        working.items = fact.items.clone();
        working.item_count = working.items.len() as u64;
        let instructions = plan
            .targets
            .iter()
            .filter_map(|target| {
                target
                    .item_id
                    .as_deref()
                    .map(|item_id| (item_id, target.item_instruction.as_str()))
            })
            .collect::<BTreeMap<_, _>>();
        for item in &mut working.items {
            if let Some(instruction) = instructions.get(item.item_id.as_str()) {
                item.indexing_note = (*instruction).to_owned();
            }
        }
        let mechanical_input = staged_mechanical_input(&working, &package_reference_context)?;
        let fact_snapshot_revision = fact
            .fact_snapshot
            .revision
            .checked_add(1)
            .ok_or_else(|| execution_error("resource.index_review_refill_revision_overflow"))?;
        let fact_generation = fact
            .fact_snapshot
            .generation
            .checked_add(1)
            .ok_or_else(|| execution_error("resource.index_review_refill_revision_overflow"))?;
        let base_checkpoint = build_review_refill_v4_checkpoint(
            plan,
            pending,
            refill_run_id,
            fact_generation,
            mechanical_input,
        )?;
        let actor_llm = ActorPinnedDirectIndexLlm {
            workbench,
            actor_id,
        };
        let clock = SystemReviewRefillClock::start();
        let result = execute_review_refill_with_deadline(
            &actor_llm,
            trace,
            &mut ledger,
            &clock,
            REVIEW_REFILL_MAX_WALL_TIME,
            |ledger| {
                let mut deadline_control = || {
                    if is_cancelled() {
                        Err(llm_execution_error(
                            RESOURCE_INDEX_REVIEW_REFILL_CANCELLED_CODE.to_owned(),
                            DirectIndexErrorDisposition::ControlCancelled,
                        ))
                    } else if review_refill_remaining(&clock, REVIEW_REFILL_MAX_WALL_TIME).is_some()
                    {
                        Ok(())
                    } else {
                        Err(llm_execution_error(
                            "resource.index_review_refill_wall_time_exhausted".to_owned(),
                            DirectIndexErrorDisposition::ResumeCurrentInvocation,
                        ))
                    }
                };
                execute_review_refill_v4_checkpoint(
                    &actor_llm,
                    trace,
                    &DirectIndexExecutionPolicy::default(),
                    now_unix_ms,
                    fact_snapshot_revision,
                    refill_run_id,
                    &base_checkpoint,
                    &mut deadline_control,
                    ledger,
                )
            },
            |_ledger, _error| Ok(false),
        );
        if let Err(error) = &result {
            let checkpoint = ledger
                .current()
                .and_then(|invocation| decode_review_refill_v4_checkpoint(&invocation.context).ok())
                .unwrap_or_else(|| base_checkpoint.clone());
            let reason = if error.disposition == DirectIndexErrorDisposition::ControlCancelled {
                ResourceFactResearchReleaseReason::BatchCancelled
            } else {
                ResourceFactResearchReleaseReason::UnitDiscarded
            };
            if let Err(release_error) =
                release_v4_research_sessions(&actor_llm, trace, &checkpoint, reason)
            {
                resource_index_debug(
                    "review_refill_release_cleanup_failed",
                    (&error.code, &release_error.code),
                );
                if error.disposition == DirectIndexErrorDisposition::ControlCancelled {
                    return Err(release_error);
                }
            }
        }
        result
    };
    let completion = match execute() {
        Ok(DirectIndexExecutionCompletion::ReviewRefillFacts { snapshot, receipt }) => {
            let field_targets = plan
                .targets
                .iter()
                .filter_map(|target| match &target.target {
                    yichen_resource::ResourceIndexFactReviewRefillTargetKind::Field {
                        field_id,
                        ..
                    } => Some((target.item_id.clone(), field_id.clone())),
                    yichen_resource::ResourceIndexFactReviewRefillTargetKind::Classification => {
                        None
                    }
                })
                .collect::<BTreeSet<_>>();
            let classification_targets = plan
                .targets
                .iter()
                .filter_map(|target| {
                    matches!(
                        target.target,
                        yichen_resource::ResourceIndexFactReviewRefillTargetKind::Classification
                    )
                    .then(|| target.item_id.clone())
                    .flatten()
                })
                .collect::<BTreeSet<_>>();
            let generated_values = snapshot
                .generated_values
                .into_iter()
                .filter(|value| {
                    field_targets.contains(&(value.item_id.clone(), value.value.field_id.clone()))
                })
                .collect::<Vec<_>>();
            let classifications = snapshot
                .classifications
                .into_iter()
                .filter(|value| classification_targets.contains(&value.item_id))
                .collect::<Vec<_>>();
            if generated_values.len() != field_targets.len()
                || classifications.len() != classification_targets.len()
                || receipt.run_id != refill_run_id
            {
                return Err(ResourceIndexReviewRefillExecutionFailure {
                    code: "resource.index_review_refill_completion_invalid".to_owned(),
                    checkpoint: ledger.into_checkpoint(),
                });
            }
            ResourceIndexFactReviewRefillCompletion {
                refill_run_id: refill_run_id.to_owned(),
                completed_at_unix_ms: receipt.completed_at_unix_ms,
                generated_values,
                classifications,
            }
        }
        Ok(_) => {
            return Err(ResourceIndexReviewRefillExecutionFailure {
                code: "resource.index_review_refill_completion_invalid".to_owned(),
                checkpoint: ledger.into_checkpoint(),
            });
        }
        Err(error) => {
            return Err(ResourceIndexReviewRefillExecutionFailure {
                code: error.code,
                checkpoint: ledger.into_checkpoint(),
            });
        }
    };
    Ok(ResourceIndexReviewRefillExecutionSuccess {
        completion,
        checkpoint: ledger.into_checkpoint(),
    })
}

#[cfg(test)]
fn model_output_budget_exhausted(output: &serde_json::Value) -> bool {
    let finish_reason = output
        .pointer("/data/finish_reason")
        .and_then(serde_json::Value::as_str);
    matches!(
        finish_reason,
        Some("length" | "max_tokens" | "max_output_tokens")
    )
}

#[cfg(test)]
fn decode_pipeline_execution_context(
    context: &serde_json::Value,
) -> Result<
    (
        ResourceIndexPipelineRunCheckpoint,
        Option<ResourceStagedExecutionEnvelope>,
    ),
    DirectIndexExecutionError,
> {
    if let Ok(envelope) = decode_resource_staged_execution_envelope(context) {
        let checkpoint = match &envelope.phase {
            ResourceStagedExecutionPhase::Pipeline { checkpoint, .. } => checkpoint.clone(),
            _ => {
                return Err(execution_error(
                    "resource.staged_execution_pipeline_checkpoint_invalid",
                ));
            }
        };
        Ok((checkpoint, Some(envelope)))
    } else {
        Ok((decode_pipeline_checkpoint_context(context)?, None))
    }
}

#[cfg(test)]
fn pipeline_execution_context(
    envelope: Option<&ResourceStagedExecutionEnvelope>,
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
) -> Result<serde_json::Value, DirectIndexExecutionError> {
    let Some(envelope) = envelope else {
        return pipeline_checkpoint_context(checkpoint);
    };
    let mut next = envelope.clone();
    let persisted = match &next.phase {
        ResourceStagedExecutionPhase::Pipeline {
            checkpoint: persisted,
            ..
        } => persisted,
        _ => {
            return Err(execution_error(
                "resource.staged_execution_pipeline_checkpoint_invalid",
            ));
        }
    };
    if persisted != checkpoint {
        update_resource_staged_pipeline_checkpoint(&mut next, checkpoint.clone())
            .map_err(|error| execution_error(error.code()))?;
    }
    staged_envelope_context(&next)
}

fn validate_fact_review_rerun_claim(
    claim: &ResourceManagerIndexClaim,
) -> Result<(), DirectIndexExecutionError> {
    let Some(rerun) = fact_review_rerun_for_claim(claim) else {
        return Ok(());
    };
    let inspection = inspect_temporary_index_document(
        Path::new(&claim.resource.credential_absolute_path),
        Path::new(&claim.resource.absolute_folder_path),
    )
    .map_err(|_| execution_error("resource.fact_review_rerun_document_unavailable"))?;
    let document = inspection
        .document
        .as_ref()
        .ok_or_else(|| execution_error("resource.fact_review_rerun_document_unavailable"))?;
    let snapshot = document
        .index_stage
        .fact_snapshot
        .as_ref()
        .ok_or_else(|| execution_error("resource.fact_review_rerun_snapshot_unavailable"))?;
    let expected_item_ids = rerun
        .item_ids
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let current_document_sha256 =
        yichen_resource::resource_index_document_canonical_sha256(document)
            .map_err(|_| execution_error("resource.fact_review_rerun_document_unavailable"))?;
    let scopes = yichen_resource::build_resource_index_fact_review_scopes(&claim.resource.items)
        .map_err(|_| execution_error("resource.fact_review_rerun_target_precondition_changed"))?;
    let scopes_by_key = scopes
        .iter()
        .map(|scope| (scope.internal_group_key.as_str(), scope))
        .collect::<BTreeMap<_, _>>();
    let targets_match = rerun.replacement_targets.iter().all(|target| {
        scopes_by_key
            .get(target.internal_group_key.as_str())
            .is_some_and(|scope| scope.item_ids == target.item_ids)
            && snapshot
                .canonical_item_content_sha256(&target.item_ids)
                .is_ok_and(|digest| digest == target.expected_fact_sha256)
    });
    let package_facts_match = !rerun.replace_package_facts
        || document
            .canonical_package_facts_sha256()
            .is_ok_and(|digest| {
                rerun.expected_package_facts_sha256.as_deref() == Some(digest.as_str())
            });
    if document.document_revision != rerun.document_revision
        || current_document_sha256 != rerun.source_document_sha256
        || snapshot.revision != rerun.fact_snapshot_revision
        || snapshot.generation != rerun.fact_generation
        || snapshot.item_ids != rerun.item_ids
        || claim
            .resource
            .items
            .iter()
            .map(|item| item.item_id.as_str())
            .ne(expected_item_ids.iter().copied())
        || document.items != claim.resource.items
        || !targets_match
        || !package_facts_match
    {
        return Err(execution_error(
            "resource.fact_review_rerun_precondition_changed",
        ));
    }
    Ok(())
}

fn verify_envelope_boundary_source(
    claim: &ResourceManagerIndexClaim,
    envelope: &ResourceStagedExecutionEnvelope,
) -> Result<(), DirectIndexExecutionError> {
    let boundary = envelope_boundary_handoff(Some(envelope))
        .ok_or_else(|| execution_error("resource.staged_execution_boundary_projection_invalid"))?;
    verify_resource_boundary_fences(
        Path::new(&claim.resource.absolute_folder_path),
        std::slice::from_ref(&envelope.binding.credential.credential_file_name),
        &boundary.projection.observed_fences,
        &boundary.projection.source_fingerprint_sha256,
    )
    .map_err(|_| execution_error("resource.index_source_changed"))
}

#[cfg(test)]
enum PipelineOutputCorrection {
    Invalid(Vec<String>),
    EmptySemantics(Vec<String>),
}

#[cfg(test)]
fn item_semantic_completion_paths(
    step: &ResourceIndexPipelineCompiledStep,
    output: &ResourceIndexItemNodeBatchOutput,
) -> Vec<String> {
    if !step.fields.iter().any(|field| {
        field.field.evidence_requirement != ResourceIndexPipelineEvidenceRequirement::Required
    }) {
        return Vec::new();
    }
    output
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.fields
                .iter()
                .all(|field| field.status != ResourceIndexFieldValueStatus::Known)
        })
        .map(|(index, _)| format!("items[{index}].fields"))
        .collect()
}

#[cfg(test)]
fn package_semantic_completion_paths(
    step: &ResourceIndexPipelineCompiledStep,
    output: &yichen_resource::ResourceIndexNodeFieldOutput,
) -> Vec<String> {
    let semantic_field_ids = step
        .fields
        .iter()
        .filter(|field| {
            field.field.evidence_requirement != ResourceIndexPipelineEvidenceRequirement::Required
        })
        .map(|field| field.field.field_id.as_str())
        .collect::<BTreeSet<_>>();
    if !semantic_field_ids.is_empty()
        && output
            .fields
            .iter()
            .filter(|field| semantic_field_ids.contains(field.field_id.as_str()))
            .all(|field| field.status != ResourceIndexFieldValueStatus::Known)
    {
        vec!["fields".to_owned()]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn execute_pipeline_index<T, L>(
    llm: &T,
    trace: &TraceContext,
    claim: &ResourceManagerIndexClaim,
    default_route: &TemporaryDirectIndexRoute,
    policy: &DirectIndexExecutionPolicy,
    now_unix_ms: u64,
    control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
    ledger: &mut L,
) -> Result<PreparedDirectIndex, DirectIndexExecutionError>
where
    T: DirectIndexLlmPort + ExternalEvidenceSearchPort,
    L: DirectIndexInvocationLedger,
{
    control().map_err(|mut error| {
        error.disposition = if ledger.current().is_some() {
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        } else {
            DirectIndexErrorDisposition::DeferWithoutInvocation
        };
        error
    })?;
    checkpoint_invocation_control(llm, trace, ledger)?;
    let snapshot = claim
        .batch
        .pipeline_snapshot
        .as_ref()
        .ok_or_else(|| execution_error("resource.index_pipeline_snapshot_missing"))?;
    snapshot
        .validate()
        .map_err(|_| execution_error("resource.index_pipeline_snapshot_invalid"))?;
    validate_pipeline_runtime_adapters(snapshot)?;
    let batch_default_route = default_route
        .resolved_route()
        .map_err(|_| execution_error("resource.index_pipeline_default_route_invalid"))?;
    let generation = claim.resource.index_execution.attempt_count;
    if generation == 0 || generation > claim.resource.index_execution.max_attempts {
        return Err(execution_error("resource.index_attempt_invalid"));
    }
    let existing = ledger.current();
    let generation_started_at_unix_ms = existing.as_ref().map_or(now_unix_ms, |invocation| {
        invocation.generation_started_at_unix_ms
    });
    let staged_envelope = existing
        .as_ref()
        .and_then(|invocation| decode_resource_staged_execution_envelope(&invocation.context).ok());
    let (source_fingerprint, working) = if let Some(envelope) = staged_envelope.as_ref() {
        let expected_binding = expected_staged_execution_binding(claim, &batch_default_route)?;
        validate_resource_staged_execution_binding(envelope, &expected_binding)
            .map_err(|error| execution_error(error.code()))?;
        let prompt_catalog =
            claim.batch.prompt_catalog.as_ref().ok_or_else(|| {
                execution_error("resource.staged_execution_prompt_catalog_missing")
            })?;
        validate_resource_staged_execution_prompt_catalog(envelope, prompt_catalog)
            .map_err(|error| execution_error(error.code()))?;
        validate_resource_staged_pipeline_checkpoint(envelope, snapshot, &batch_default_route)
            .map_err(|error| execution_error(error.code()))?;
        verify_envelope_boundary_source(claim, envelope)?;
        let boundary = envelope_boundary_handoff(Some(envelope)).ok_or_else(|| {
            execution_error("resource.staged_execution_boundary_projection_invalid")
        })?;
        let working = materialize_resource_boundary_projection(
            &claim.resource,
            &boundary.projection,
            generation_started_at_unix_ms,
        )
        .map_err(|_| execution_error("resource.staged_execution_boundary_projection_invalid"))?;
        (
            boundary.projection.source_fingerprint_sha256.clone(),
            working,
        )
    } else {
        let mut last_operator_control = Instant::now();
        let source_projection =
            discover_source_for_execution(&claim.resource, generation_started_at_unix_ms, || {
                control().map_err(|error| {
                    normalize_scan_control_error(error, ledger.current().is_some())
                })?;
                if last_operator_control.elapsed() >= INDEX_SOURCE_SCAN_OPERATOR_CONTROL_INTERVAL {
                    checkpoint_invocation_control(llm, trace, ledger)?;
                    last_operator_control = Instant::now();
                }
                Ok(())
            })?;
        (
            source_projection.source_fingerprint,
            source_projection.resource,
        )
    };
    if working.items.is_empty() || working.items.len() > TEMPORARY_DIRECT_INDEX_MAX_ITEMS {
        return Err(execution_error("resource.index_temporary_item_limit"));
    }
    snapshot
        .conservative_llm_work_upper_bound(working.items.len())
        .map_err(|_| execution_error("resource.index_pipeline_work_limit"))?;
    if existing.is_none() {
        let frozen_routes =
            freeze_pipeline_classification_route(llm, trace, snapshot, &batch_default_route)?;
        let classify_step = snapshot
            .root_plan
            .steps
            .iter()
            .find(|step| step.operation == "resource.index.classify_and_resolve_items")
            .ok_or_else(|| execution_error("resource.index_pipeline_classifier_missing"))?;
        let classification_work = pipeline_work(
            generation,
            1,
            ResourceIndexPipelineWorkKind::Classification,
            &snapshot.root_plan,
            classify_step,
            Vec::new(),
            &frozen_routes,
        )?;
        let checkpoint = ResourceIndexPipelineRunCheckpoint::new(
            snapshot,
            source_fingerprint.clone(),
            frozen_routes,
            classification_work.clone(),
        );
        checkpoint
            .validate(snapshot, &batch_default_route)
            .map_err(|_| execution_error("resource.index_pipeline_checkpoint_invalid"))?;
        let request = pipeline_request_for_work(
            claim,
            snapshot,
            &working,
            &checkpoint,
            &classification_work,
        )?;
        ledger.prepare(
            &request,
            0,
            generation_started_at_unix_ms,
            &pipeline_checkpoint_context(&checkpoint)?,
            now_unix_ms,
        )?;
    }

    loop {
        let invocation = ledger
            .current()
            .ok_or_else(|| execution_error("resource.index_invocation_checkpoint_missing"))?;
        if invocation.generation != generation
            || invocation.request.job_id != claim.run.run_id
            || invocation.generation_started_at_unix_ms != generation_started_at_unix_ms
        {
            return Err(execution_error(
                "resource.index_invocation_checkpoint_invalid",
            ));
        }
        let (mut checkpoint, invocation_envelope) =
            decode_pipeline_execution_context(&invocation.context)?;
        checkpoint.migrate_legacy_evidence();
        if let Some(envelope) = invocation_envelope.as_ref() {
            validate_resource_staged_pipeline_checkpoint(envelope, snapshot, &batch_default_route)
                .map_err(|error| execution_error(error.code()))?;
        }
        checkpoint
            .validate_request(snapshot, &batch_default_route, &invocation.request)
            .map_err(|_| execution_error("resource.index_pipeline_checkpoint_invalid"))?;
        if checkpoint.source_fingerprint != source_fingerprint {
            return Err(execution_error("resource.index_source_changed"));
        }

        // A confirmed classifier-only checkpoint means the provider result was
        // already accepted and durably reviewed by the operator. Advance that
        // same invocation lineage to the first selected item node without
        // polling or submitting the classifier again.
        if is_confirmed_classifier_resume(&checkpoint, &invocation) {
            advance_confirmed_classification_checkpoint(
                llm,
                trace,
                snapshot,
                &batch_default_route,
                generation,
                &mut checkpoint,
            )?;
            let next = checkpoint
                .current_work()
                .cloned()
                .ok_or_else(|| execution_error("resource.index_pipeline_checkpoint_invalid"))?;
            let (_, next_step) =
                pipeline_step(snapshot, &next.pipeline_id, &next.plan_hash, &next.node_id)?;
            apply_staged_pipeline_workbench_search(
                llm,
                trace,
                &working,
                &mut checkpoint,
                &next,
                next_step,
                control,
            )?;
            let request = pipeline_request_for_work(claim, snapshot, &working, &checkpoint, &next)?;
            checkpoint
                .validate_request(snapshot, &batch_default_route, &request)
                .map_err(|_| execution_error("resource.index_pipeline_checkpoint_invalid"))?;
            ledger.prepare(
                &request,
                0,
                generation_started_at_unix_ms,
                &pipeline_execution_context(invocation_envelope.as_ref(), &checkpoint)?,
                now_unix_ms,
            )?;
            continue;
        }

        let work = checkpoint
            .current_work()
            .cloned()
            .ok_or_else(|| execution_error("resource.index_pipeline_checkpoint_invalid"))?;
        let (_, step) = pipeline_step(snapshot, &work.pipeline_id, &work.plan_hash, &work.node_id)?;
        let total_steps = u32::try_from(checkpoint.work.len().saturating_add(1))
            .map_err(|_| execution_error("resource.index_pipeline_work_limit"))?;
        ledger.report_progress(
            &work.node_id,
            &step.title,
            total_steps,
            checkpoint.current_work_index,
            Some("resource.index_waiting_for_model"),
            None,
            None,
            unix_time_ms().map_err(|_| checkpoint_error())?,
        )?;
        let route = pipeline_route_intent(&work);
        let output = match execute_checkpointed_invocation(
            llm,
            trace,
            &route,
            policy,
            control,
            ledger,
            DirectIndexErrorStage::General,
            now_unix_ms,
        ) {
            Ok(output) => output,
            Err(error) => {
                persist_terminal_failure(ledger, &error, now_unix_ms)?;
                return Err(error);
            }
        };
        let correction = if model_output_budget_exhausted(&output) {
            Some(PipelineOutputCorrection::Invalid(vec![
                "response".to_owned(),
            ]))
        } else {
            match work.kind {
                ResourceIndexPipelineWorkKind::Classification => {
                    match parse_resource_classification_output_from_snapshot(
                        &output, snapshot, &working,
                    ) {
                        Ok(decision) => {
                            checkpoint.classification = Some(decision);
                            checkpoint.retained_evidence_by_item = checkpoint
                                .classification
                                .as_ref()
                                .expect("classification assigned")
                                .items
                                .iter()
                                .map(|item| (item.item_id.clone(), Vec::new()))
                                .collect();
                            ledger.checkpoint_parsed_classification(
                                &checkpoint,
                                unix_time_ms().map_err(|_| checkpoint_error())?,
                            )?;
                            if classification_requires_confirmation(&checkpoint) {
                                return Err(persist_pending_classification_wait(
                                    ledger,
                                    snapshot,
                                    &batch_default_route,
                                    &invocation,
                                    &checkpoint,
                                    unix_time_ms().map_err(|_| checkpoint_error())?,
                                )?);
                            }
                            checkpoint.frozen_routes = freeze_selected_pipeline_routes(
                                llm,
                                trace,
                                snapshot,
                                &batch_default_route,
                                &checkpoint,
                            )
                            .map_err(|mut error| {
                                if error.disposition
                                    == DirectIndexErrorDisposition::DeferWithoutInvocation
                                {
                                    error.disposition =
                                        DirectIndexErrorDisposition::ResumeCurrentInvocation;
                                }
                                error
                            })?;
                            if let Err(error) = extend_pipeline_work_after_classification(
                                &mut checkpoint,
                                snapshot,
                                generation,
                            ) {
                                ledger.report_progress(
                                    &work.node_id,
                                    &step.title,
                                    total_steps,
                                    checkpoint.current_work_index,
                                    None,
                                    Some(&error.code),
                                    Some("classification.items"),
                                    unix_time_ms().map_err(|_| checkpoint_error())?,
                                )?;
                                return Err(error);
                            }
                            None
                        }
                        Err(error) => {
                            let fallback = if error.kind()
                                == ResourceIndexClassificationErrorKind::EmptyOutput
                            {
                                "response"
                            } else {
                                "classification"
                            };
                            Some(PipelineOutputCorrection::Invalid(vec![
                                error.field_path().unwrap_or(fallback).to_owned(),
                            ]))
                        }
                    }
                }
                ResourceIndexPipelineWorkKind::ItemFields => {
                    let evidence_policy = pipeline_item_evidence_policy(step, &checkpoint);
                    match parse_pipeline_item_field_output(
                        &output,
                        step,
                        &work.item_ids,
                        &pipeline_item_evidence_for_work(&checkpoint, &work)?,
                        evidence_policy,
                    ) {
                        Ok(parsed) => {
                            let empty_semantics = item_semantic_completion_paths(step, &parsed);
                            if checkpoint.repair_attempt < 3 && !empty_semantics.is_empty() {
                                Some(PipelineOutputCorrection::EmptySemantics(empty_semantics))
                            } else {
                                retain_item_output_evidence(
                                    &mut checkpoint.retained_evidence_by_item,
                                    &parsed,
                                );
                                checkpoint.item_outputs.push(
                                    ResourceIndexPipelineItemOutputCheckpoint {
                                        step_id: work.step_id.clone(),
                                        pipeline_id: work.pipeline_id.clone(),
                                        plan_hash: work.plan_hash.clone(),
                                        output: parsed,
                                    },
                                );
                                None
                            }
                        }
                        Err(error) => {
                            let paths = if error.kind()
                                == ResourceIndexFieldIoErrorKind::EmptyOutput
                                || error.field_paths().is_empty()
                            {
                                vec!["response".to_owned()]
                            } else {
                                error.field_paths().to_vec()
                            };
                            Some(PipelineOutputCorrection::Invalid(paths))
                        }
                    }
                }
                ResourceIndexPipelineWorkKind::PackageFields => {
                    let effective_step =
                        package_step_with_custom_fields(step, &claim.batch.custom_fields)?;
                    let (_, evidence_union) = pipeline_package_evidence(&checkpoint);
                    match parse_pipeline_field_output_with_evidence_policy(
                        &output,
                        &effective_step,
                        &evidence_union,
                        ResourceIndexEvidencePolicy::RetainedOnly,
                    ) {
                        Ok(parsed) => {
                            let empty_semantics = package_semantic_completion_paths(step, &parsed);
                            if checkpoint.repair_attempt < 3 && !empty_semantics.is_empty() {
                                Some(PipelineOutputCorrection::EmptySemantics(empty_semantics))
                            } else {
                                match custom_values_from_package_output(
                                    &parsed.fields,
                                    &claim.batch.custom_fields,
                                ) {
                                    Ok(_) => {
                                        checkpoint.package_output =
                                            Some(ResourceIndexPipelinePackageOutputCheckpoint {
                                                step_id: work.step_id.clone(),
                                                pipeline_id: work.pipeline_id.clone(),
                                                plan_hash: work.plan_hash.clone(),
                                                output: parsed,
                                            });
                                        None
                                    }
                                    Err(paths) => Some(PipelineOutputCorrection::Invalid(paths)),
                                }
                            }
                        }
                        Err(error) => {
                            let paths = if error.kind()
                                == ResourceIndexFieldIoErrorKind::EmptyOutput
                                || error.field_paths().is_empty()
                            {
                                vec!["response".to_owned()]
                            } else {
                                error.field_paths().to_vec()
                            };
                            Some(PipelineOutputCorrection::Invalid(paths))
                        }
                    }
                }
            }
        };

        if let Some(correction) = correction {
            let (paths, semantic_completion) = match correction {
                PipelineOutputCorrection::Invalid(paths) => (paths, false),
                PipelineOutputCorrection::EmptySemantics(paths) => (paths, true),
            };
            let effective_previous = resource_index_effective_logical_llm_previous_started_steps(
                &invocation.request.step_id,
                invocation.previous_started_steps,
            );
            let can_repair = effective_previous.saturating_add(1)
                < RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS
                && checkpoint.repair_attempt < 3;
            ledger.report_progress(
                &work.node_id,
                &step.title,
                total_steps,
                checkpoint.current_work_index,
                None,
                Some(if can_repair && semantic_completion {
                    "resource.index_pipeline_semantic_completing"
                } else if can_repair {
                    "resource.index_pipeline_output_repairing"
                } else {
                    "resource.index_pipeline_field_output_invalid"
                }),
                paths.first().map(String::as_str),
                unix_time_ms().map_err(|_| checkpoint_error())?,
            )?;
            if !can_repair {
                let error = llm_execution_error(
                    "resource.index_pipeline_field_output_invalid".to_owned(),
                    DirectIndexErrorDisposition::Fail,
                );
                persist_terminal_failure(
                    ledger,
                    &error,
                    unix_time_ms().map_err(|_| checkpoint_error())?,
                )?;
                return Err(error);
            }
            checkpoint.repair_attempt = checkpoint.repair_attempt.saturating_add(1);
            let repair = if semantic_completion {
                build_pipeline_semantic_completion_request(
                    &invocation.request,
                    &output,
                    &paths,
                    checkpoint.repair_attempt,
                )
            } else {
                build_pipeline_field_repair_request(
                    &invocation.request,
                    &output,
                    &paths,
                    checkpoint.repair_attempt,
                )
            }
            .map_err(|_| execution_error("resource.index_pipeline_repair_request_invalid"))?;
            let repair = bind_pipeline_request(repair, &work)?;
            ledger.prepare(
                &repair,
                effective_previous.saturating_add(1),
                generation_started_at_unix_ms,
                &pipeline_execution_context(invocation_envelope.as_ref(), &checkpoint)?,
                now_unix_ms,
            )?;
            continue;
        }

        checkpoint.repair_attempt = 0;
        checkpoint.current_work_index = checkpoint.current_work_index.saturating_add(1);
        if checkpoint.current_work_index as usize == checkpoint.work.len() {
            let final_total = u32::try_from(checkpoint.work.len().saturating_add(1))
                .map_err(|_| execution_error("resource.index_pipeline_work_limit"))?;
            ledger.report_progress(
                "validate_and_commit",
                "Validate and commit index",
                final_total,
                checkpoint.current_work_index,
                None,
                Some("resource.index_validating_draft"),
                None,
                unix_time_ms().map_err(|_| checkpoint_error())?,
            )?;
            return attach_boundary_verification(
                prepare_pipeline_index_document(
                    claim,
                    snapshot,
                    &working,
                    &checkpoint,
                    generation_started_at_unix_ms,
                )?,
                invocation_envelope.as_ref(),
            );
        }
        let next = checkpoint
            .current_work()
            .cloned()
            .ok_or_else(|| execution_error("resource.index_pipeline_checkpoint_invalid"))?;
        let (_, next_step) =
            pipeline_step(snapshot, &next.pipeline_id, &next.plan_hash, &next.node_id)?;
        apply_staged_pipeline_workbench_search(
            llm,
            trace,
            &working,
            &mut checkpoint,
            &next,
            next_step,
            control,
        )?;
        let request = pipeline_request_for_work(claim, snapshot, &working, &checkpoint, &next)?;
        ledger.prepare(
            &request,
            0,
            generation_started_at_unix_ms,
            &pipeline_execution_context(invocation_envelope.as_ref(), &checkpoint)?,
            now_unix_ms,
        )?;
    }
}

#[cfg(test)]
fn retain_item_output_evidence(
    retained: &mut BTreeMap<String, Vec<String>>,
    output: &ResourceIndexItemNodeBatchOutput,
) {
    for item in &output.items {
        let mut urls = retained
            .get(&item.item_id)
            .into_iter()
            .flatten()
            .cloned()
            .collect::<BTreeSet<_>>();
        for field in &item.fields {
            urls.extend(field.evidence_urls.iter().cloned());
            if field.status == ResourceIndexFieldValueStatus::Known {
                urls.extend(
                    field
                        .values
                        .iter()
                        .filter_map(|value| {
                            value.as_str().filter(|value| {
                                value.starts_with("https://") || value.starts_with("http://")
                            })
                        })
                        .map(str::to_owned),
                );
            }
        }
        retained.insert(item.item_id.clone(), urls.into_iter().collect());
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn execute_direct_index<T, L>(
    llm: &T,
    trace: &TraceContext,
    claim: &ResourceManagerIndexClaim,
    route: &TemporaryDirectIndexRoute,
    policy: &DirectIndexExecutionPolicy,
    now_unix_ms: u64,
    control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
    ledger: &mut L,
) -> Result<PreparedDirectIndex, DirectIndexExecutionError>
where
    T: DirectIndexLlmPort + ExternalEvidenceSearchPort,
    L: DirectIndexInvocationLedger,
{
    control().map_err(|mut error| {
        error.disposition = if ledger.current().is_some() {
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        } else {
            DirectIndexErrorDisposition::DeferWithoutInvocation
        };
        error
    })?;
    checkpoint_invocation_control(llm, trace, ledger)?;
    route
        .resolved_route()
        .map_err(|_| execution_error("resource.index_llm_route_unresolved"))?;
    let route = route.clone();
    let generation = claim.resource.index_execution.attempt_count;
    if generation == 0 || generation > claim.resource.index_execution.max_attempts {
        return Err(execution_error("resource.index_attempt_invalid"));
    }
    let existing = ledger.current();
    let generation_started_at_unix_ms = existing.as_ref().map_or(now_unix_ms, |invocation| {
        invocation.generation_started_at_unix_ms
    });
    if existing.as_ref().is_some_and(|invocation| {
        invocation.generation != generation
            || invocation.request.job_id != claim.run.run_id
            || invocation.request.channel_id != route.channel_id
            || invocation.request.model_id != route.model_id
            || invocation.request.definition_fingerprint != route.definition_fingerprint
            || invocation.request.operation != claim.batch.execution_snapshot.operation
            || invocation.request.required_capabilities
                != claim.batch.execution_snapshot.required_capabilities
    }) {
        return Err(execution_error(
            "resource.index_invocation_checkpoint_invalid",
        ));
    }
    let mut scan_interruption = None;
    let mut last_operator_control = Instant::now();
    let rediscovery_input = prepare_resource_item_rediscovery_input(&claim.resource)
        .map_err(|error| resource_item_discovery_execution_error(error.kind()))?;
    let discovered = discover_resource_item_candidates_with_fingerprint_controlled(
        &rediscovery_input,
        generation_started_at_unix_ms,
        || {
            let result = control()
                .map_err(|error| normalize_scan_control_error(error, ledger.current().is_some()))
                .and_then(|()| {
                    if last_operator_control.elapsed()
                        >= INDEX_SOURCE_SCAN_OPERATOR_CONTROL_INTERVAL
                    {
                        checkpoint_invocation_control(llm, trace, ledger)?;
                        last_operator_control = Instant::now();
                    }
                    Ok(())
                });
            match result {
                Ok(()) => true,
                Err(error) => {
                    scan_interruption = Some(error);
                    false
                }
            }
        },
    );
    let (working, source_fingerprint) = match discovered {
        Ok(projection) => (projection.resource, projection.source_fingerprint),
        Err(error) if error.kind() == ResourceItemDiscoveryErrorKind::Interrupted => {
            return Err(scan_interruption
                .unwrap_or_else(|| execution_error("resource.index_source_scan_interrupted")));
        }
        Err(error)
            if matches!(
                error.kind(),
                ResourceItemDiscoveryErrorKind::EntryLimitExceeded
                    | ResourceItemDiscoveryErrorKind::DepthLimitExceeded
            ) =>
        {
            return Err(resource_item_discovery_execution_error(error.kind()));
        }
        Err(_) => {
            // Preserve the read-only legacy request path for already queued old
            // runs, but give it a deliberately unmatchable commit fence. A
            // source that cannot be mechanically re-inspected may obtain an LLM
            // result, never replace a credential.
            (
                with_temporary_package_item(&claim.resource, generation_started_at_unix_ms)
                    .map_err(|_| execution_error("resource.index_mechanical_projection_invalid"))?,
                "0".repeat(64),
            )
        }
    };
    if working.items.len() > TEMPORARY_DIRECT_INDEX_MAX_ITEMS {
        return Err(execution_error("resource.index_temporary_item_limit"));
    }
    let source_payload = serde_json::to_vec(&serde_json::json!({
        "package_name": working.package_name,
        "script_facts": working.script_facts,
        "items": working.items.iter().map(|item| serde_json::json!({
            "item_id": item.item_id,
            "source_refs": item.source_refs,
            "script_facts": item.script_facts,
        })).collect::<Vec<_>>(),
    }))
    .map_err(|_| execution_error("resource.index_request_invalid"))?;
    if source_payload.len() > TEMPORARY_DIRECT_INDEX_MAX_SOURCE_BYTES {
        return Err(execution_error("resource.index_temporary_source_limit"));
    }
    if existing.is_none() {
        let mut request = build_external_evidence_search_request(
            &working,
            &route,
            &claim.run.run_id,
            &format!("attempt-{generation}-external-evidence-search"),
            &claim.batch.prompt,
        )
        .map_err(|_| execution_error("resource.index_external_evidence_request_invalid"))?;
        request.required_capabilities =
            claim.batch.execution_snapshot.required_capabilities.clone();
        ledger.prepare(
            &request,
            0,
            generation_started_at_unix_ms,
            &serde_json::json!({
                "source_fingerprint": source_fingerprint,
                "source_inspected_at_unix_ms": generation_started_at_unix_ms,
            }),
            now_unix_ms,
        )?;
    }

    loop {
        let invocation = ledger
            .current()
            .ok_or_else(|| execution_error("resource.index_invocation_checkpoint_missing"))?;
        match logical_step(&invocation, generation)? {
            DirectIndexLogicalStep::ExternalEvidence => {
                let evidence = match execute_checkpointed_invocation(
                    llm,
                    trace,
                    &route,
                    policy,
                    control,
                    ledger,
                    DirectIndexErrorStage::ExternalEvidence,
                    now_unix_ms,
                ) {
                    Ok(output) => parse_external_evidence_search_output(
                        &output,
                        generation_started_at_unix_ms,
                    )
                    .unwrap_or_default(),
                    Err(error)
                        if optional_external_evidence_error(&error)
                            && ledger.current().is_some_and(|current| {
                                current.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
                            }) =>
                    {
                        Vec::new()
                    }
                    Err(error) => {
                        persist_terminal_failure(ledger, &error, now_unix_ms)?;
                        return Err(error);
                    }
                };
                let mut request = build_temporary_direct_index_request_with_scheme(
                    &working,
                    &route,
                    &claim.run.run_id,
                    &format!("attempt-{generation}-semantic-index"),
                    &claim.batch.prompt,
                    &claim.batch.custom_fields,
                    &evidence,
                )
                .map_err(|_| execution_error("resource.index_request_invalid"))?;
                request.required_capabilities =
                    claim.batch.execution_snapshot.required_capabilities.clone();
                ledger.prepare(
                    &request,
                    invocation.previous_started_steps.saturating_add(1),
                    generation_started_at_unix_ms,
                    &serde_json::json!({
                        "external_evidence": evidence,
                        "source_fingerprint": source_fingerprint,
                        "source_inspected_at_unix_ms": generation_started_at_unix_ms,
                    }),
                    now_unix_ms,
                )?;
            }
            DirectIndexLogicalStep::Semantic { repair_attempt } => {
                let evidence = invocation_context_evidence(&invocation)?;
                let output = match execute_checkpointed_invocation(
                    llm,
                    trace,
                    &route,
                    policy,
                    control,
                    ledger,
                    DirectIndexErrorStage::General,
                    now_unix_ms,
                ) {
                    Ok(output) => output,
                    Err(error) => {
                        persist_terminal_failure(ledger, &error, now_unix_ms)?;
                        return Err(error);
                    }
                };
                match parse_temporary_direct_index_output_with_scheme(
                    route.provider,
                    &output,
                    &working,
                    &claim.batch.custom_fields,
                    &evidence,
                ) {
                    Ok(semantics) => {
                        return prepare_index_document(
                            claim,
                            &route,
                            &working,
                            semantics,
                            &evidence,
                            generation_started_at_unix_ms,
                            source_fingerprint.clone(),
                        );
                    }
                    Err(error) if repair_attempt < 2 => {
                        let paths = if error.field_paths().is_empty() {
                            vec!["response".to_owned()]
                        } else {
                            error.field_paths().to_vec()
                        };
                        let next_attempt = repair_attempt.saturating_add(1);
                        let repair = build_temporary_direct_index_repair_request(
                            &invocation.request,
                            &output,
                            &paths,
                            next_attempt,
                        )
                        .map_err(|_| execution_error("resource.index_llm_output_invalid"))?;
                        ledger.prepare(
                            &repair,
                            invocation.previous_started_steps.saturating_add(1),
                            generation_started_at_unix_ms,
                            &invocation.context,
                            now_unix_ms,
                        )?;
                    }
                    Err(_) => {
                        let error = llm_execution_error(
                            "resource.index_llm_output_invalid".to_owned(),
                            DirectIndexErrorDisposition::RetryNextInvocation,
                        );
                        persist_terminal_failure(
                            ledger,
                            &error,
                            unix_time_ms().map_err(|_| checkpoint_error())?,
                        )?;
                        return Err(error);
                    }
                }
            }
        }
    }
}

fn persist_terminal_failure<L: DirectIndexInvocationLedger>(
    ledger: &mut L,
    error: &DirectIndexExecutionError,
    now_unix_ms: u64,
) -> Result<(), DirectIndexExecutionError> {
    if error.stage != DirectIndexErrorStage::WebSearch
        && matches!(
            error.disposition,
            DirectIndexErrorDisposition::RetryNextInvocation | DirectIndexErrorDisposition::Fail
        )
        && ledger.current().is_some_and(|invocation| {
            invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
        })
    {
        ledger.mark_terminal_failed(&error.code, now_unix_ms)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
enum DirectIndexLogicalStep {
    ExternalEvidence,
    Semantic { repair_attempt: u8 },
}

#[cfg(test)]
fn logical_step(
    invocation: &ResourceManagerIndexLlmInvocation,
    generation: u32,
) -> Result<DirectIndexLogicalStep, DirectIndexExecutionError> {
    let prefix = format!("attempt-{generation}-");
    let step = invocation
        .request
        .step_id
        .strip_prefix(&prefix)
        .ok_or_else(|| execution_error("resource.index_invocation_checkpoint_invalid"))?;
    if step == "external-evidence-search" {
        return Ok(DirectIndexLogicalStep::ExternalEvidence);
    }
    if step == "semantic-index" {
        return Ok(DirectIndexLogicalStep::Semantic { repair_attempt: 0 });
    }
    if let Some(value) = step.strip_prefix("semantic-index-repair-")
        && let Ok(repair_attempt @ 1..=2) = value.parse::<u8>()
    {
        return Ok(DirectIndexLogicalStep::Semantic { repair_attempt });
    }
    Err(execution_error(
        "resource.index_invocation_checkpoint_invalid",
    ))
}

#[cfg(test)]
fn invocation_context_evidence(
    invocation: &ResourceManagerIndexLlmInvocation,
) -> Result<Vec<TemporaryExternalEvidence>, DirectIndexExecutionError> {
    serde_json::from_value(
        invocation
            .context
            .get("external_evidence")
            .cloned()
            .ok_or_else(|| execution_error("resource.index_invocation_checkpoint_invalid"))?,
    )
    .map_err(|_| execution_error("resource.index_invocation_checkpoint_invalid"))
}

#[allow(clippy::too_many_arguments)]
fn execute_checkpointed_invocation<T, L>(
    llm: &T,
    trace: &TraceContext,
    route: &TemporaryDirectIndexRoute,
    policy: &DirectIndexExecutionPolicy,
    control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
    ledger: &mut L,
    stage: DirectIndexErrorStage,
    now_unix_ms: u64,
) -> Result<serde_json::Value, DirectIndexExecutionError>
where
    T: DirectIndexLlmPort + ExternalEvidenceSearchPort,
    L: DirectIndexInvocationLedger,
{
    let execution_started_at = Instant::now();
    checkpoint_invocation_control(llm, trace, ledger).map_err(|error| with_stage(error, stage))?;
    if let Err(error) = control() {
        return Err(with_stage(
            normalize_scan_control_error(error, ledger.current().is_some()),
            stage,
        ));
    }
    let mut invocation = ledger
        .current()
        .ok_or_else(|| execution_error("resource.index_invocation_checkpoint_missing"))?;
    if invocation.phase == ResourceManagerIndexLlmInvocationPhase::TerminalFailed {
        return Err(execution_error(
            "resource.index_invocation_checkpoint_invalid",
        ));
    }
    if invocation.phase == ResourceManagerIndexLlmInvocationPhase::Prepared {
        let gate =
            invocation_linearization_gate(&invocation.request.job_id, &invocation.request.step_id)
                .map_err(|error| with_stage(error, stage))?;
        let _linearized = gate
            .lock()
            .map_err(|_| with_stage(checkpoint_error(), stage))?;
        ledger.mark_submitting(now_unix_ms)?;
        checkpoint_invocation_control(llm, trace, ledger)
            .map_err(|error| with_stage(error, stage))?;
        invocation = ledger
            .current()
            .ok_or_else(|| execution_error("resource.index_invocation_checkpoint_missing"))?;
        let mut submit_request = invocation.request.clone();
        submit_request.migrate_legacy_external_scheduling_controls();
        submit_request.validate_external().map_err(|_| {
            with_stage(
                execution_error("resource.index_invocation_checkpoint_invalid"),
                stage,
            )
        })?;
        let submission = match llm.submit(trace, &submit_request) {
            Ok(submission) => submission,
            Err(error) => {
                let mapped = submission_error(&error, invocation.previous_started_steps);
                if is_definitive_preaccept_error(&error) {
                    ledger.reset_prepared(now_unix_ms)?;
                }
                return Err(with_stage(mapped, stage));
            }
        };
        let expected_route = route
            .resolved_route()
            .map_err(|_| execution_error("resource.index_llm_route_unresolved"))?;
        if submission.job_id != invocation.request.job_id
            || submission.step_id != invocation.request.step_id
        {
            return Err(with_stage(
                execution_error("resource.index_llm_submission_invalid"),
                stage,
            ));
        }
        if submission.resolved_route != expected_route {
            return Err(with_stage(
                execution_error("resource.index_llm_route_mismatch"),
                stage,
            ));
        }
        ledger.mark_accepted(&submission, now_unix_ms)?;
        invocation = ledger
            .current()
            .ok_or_else(|| execution_error("resource.index_invocation_checkpoint_missing"))?;
    }

    let mut needs_observation =
        invocation.phase == ResourceManagerIndexLlmInvocationPhase::Submitting;
    // This is an observation window, not a provider cancellation deadline.
    // When it elapses we poll once more, retain the accepted invocation, and
    // yield the resource lease so a slow/queued model never causes a duplicate
    // submission or monopolizes the index worker.
    let stage_timeout = if stage == DirectIndexErrorStage::ExternalEvidence {
        policy.timeout.min(EXTERNAL_EVIDENCE_TIMEOUT)
    } else {
        policy.timeout
    };
    let observation_deadline = Instant::now() + stage_timeout.min(INDEX_PROVIDER_OBSERVATION_SLICE);
    let mut last_operator_control_check = Instant::now();
    loop {
        if last_operator_control_check.elapsed() >= Duration::from_secs(1) {
            checkpoint_invocation_control(llm, trace, ledger)
                .map_err(|error| with_stage(error, stage))?;
            last_operator_control_check = Instant::now();
        }
        if let Err(mut error) = control() {
            if error.code == RESOURCE_INDEX_REVIEW_REFILL_CANCELLED_CODE {
                return Err(with_stage(error, stage));
            }
            if matches!(
                error.disposition,
                DirectIndexErrorDisposition::ControlPaused
                    | DirectIndexErrorDisposition::ControlCancelled
            ) {
                checkpoint_invocation_control(llm, trace, ledger)
                    .map_err(|control_error| with_stage(control_error, stage))?;
                continue;
            }
            error.disposition = DirectIndexErrorDisposition::ResumeCurrentInvocation;
            return Err(with_stage(error, stage));
        }
        let poll_result = if stage == DirectIndexErrorStage::ExternalEvidence {
            llm.poll_evidence_search(
                trace,
                &LlmToolboxJobRef {
                    job_id: invocation.request.job_id.clone(),
                    step_id: invocation.request.step_id.clone(),
                },
            )
        } else {
            llm.poll(
                trace,
                &LlmToolboxJobRef {
                    job_id: invocation.request.job_id.clone(),
                    step_id: invocation.request.step_id.clone(),
                },
            )
        };
        let poll = match poll_result {
            Ok(poll) => poll,
            Err(error) if error.code == "llm.workbench.invocation_not_found" => {
                if invocation.phase == ResourceManagerIndexLlmInvocationPhase::Accepted {
                    if !staged_invocation_can_consume_accepted_not_found(&invocation.context) {
                        ledger
                            .mark_terminal_failed(
                                "resource.index_accepted_invocation_not_found",
                                now_unix_ms,
                            )
                            .map_err(|error| with_stage(error, stage))?;
                    }
                    return Err(with_stage(
                        llm_execution_error(
                            "resource.index_accepted_invocation_not_found".to_owned(),
                            DirectIndexErrorDisposition::RetryNextInvocation,
                        ),
                        stage,
                    ));
                }
                if invocation.phase != ResourceManagerIndexLlmInvocationPhase::Submitting {
                    return Err(with_stage(
                        execution_error("resource.index_invocation_checkpoint_invalid"),
                        stage,
                    ));
                }
                // The submit call may have reached the provider even though its
                // receipt never reached this ledger. A missing in-memory
                // Workbench task cannot prove non-execution, so keep the exact
                // request as a terminal receipt and never make it submit-capable.
                ledger
                    .mark_terminal_failed(INDEX_AMBIGUOUS_SUBMISSION_NOT_FOUND, now_unix_ms)
                    .map_err(|error| with_stage(error, stage))?;
                return Err(with_stage(
                    llm_execution_error(
                        INDEX_AMBIGUOUS_SUBMISSION_NOT_FOUND.to_owned(),
                        DirectIndexErrorDisposition::Fail,
                    ),
                    stage,
                ));
            }
            Err(error) => return Err(with_stage(poll_port_error(error), stage)),
        };
        if poll.job_id != invocation.request.job_id || poll.step_id != invocation.request.step_id {
            return Err(with_stage(
                execution_error("resource.index_llm_poll_result_invalid"),
                stage,
            ));
        }
        if needs_observation {
            ledger.mark_observed(now_unix_ms)?;
            needs_observation = false;
        }
        match poll.state {
            LlmToolboxPollState::Pending => {
                let observed_at_unix_ms = now_unix_ms.saturating_add(
                    u64::try_from(execution_started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
                );
                if invocation_provider_wall_time_exhausted(&invocation, stage, observed_at_unix_ms)
                {
                    let code = if stage == DirectIndexErrorStage::ExternalEvidence {
                        "resource.index_external_evidence_invocation_timed_out"
                    } else {
                        "resource.index_model_invocation_timed_out"
                    };
                    ledger
                        .mark_terminal_failed(code, observed_at_unix_ms)
                        .map_err(|error| with_stage(error, stage))?;
                    let _ = request_invocation_cancellation(llm, trace, &invocation);
                    return Err(with_stage(
                        llm_execution_error(
                            code.to_owned(),
                            DirectIndexErrorDisposition::RetryNextInvocation,
                        ),
                        stage,
                    ));
                }
                if Instant::now() >= observation_deadline {
                    return Err(with_stage(
                        execution_error(if stage == DirectIndexErrorStage::ExternalEvidence {
                            "resource.index_external_evidence_still_processing"
                        } else {
                            "resource.index_model_still_processing"
                        }),
                        stage,
                    ));
                }
                std::thread::sleep(policy.poll_interval);
            }
            LlmToolboxPollState::Succeeded => {
                checkpoint_invocation_control(llm, trace, ledger)
                    .map_err(|error| with_stage(error, stage))?;
                return poll.output.ok_or_else(|| {
                    with_stage(execution_error("resource.index_llm_output_invalid"), stage)
                });
            }
            LlmToolboxPollState::Failed => {
                checkpoint_invocation_control(llm, trace, ledger)
                    .map_err(|error| with_stage(error, stage))?;
                return Err(with_stage(
                    poll.error.map_or_else(
                        || execution_error("resource.index_llm_poll_result_invalid"),
                        accepted_terminal_poll_result_error,
                    ),
                    stage,
                ));
            }
            LlmToolboxPollState::Cancelled => {
                return Err(with_stage(
                    llm_execution_error(
                        "resource.index_llm_cancelled".to_owned(),
                        DirectIndexErrorDisposition::RetryNextInvocation,
                    ),
                    stage,
                ));
            }
        }
    }
}

fn effective_stage1_field<'a>(
    snapshot: &'a yichen_contracts::ResourceIndexFactSnapshot,
    item_id: Option<&str>,
    field_id: &str,
) -> Option<&'a yichen_contracts::ResourceIndexFieldValue> {
    snapshot
        .human_overrides
        .iter()
        .find(|fact| fact.item_id.as_deref() == item_id && fact.value.field_id == field_id)
        .map(|fact| &fact.value)
        .or_else(|| {
            snapshot
                .generated_values
                .iter()
                .find(|fact| fact.item_id.as_deref() == item_id && fact.value.field_id == field_id)
                .map(|fact| &fact.value)
        })
}

fn stage1_known_strings(
    snapshot: &yichen_contracts::ResourceIndexFactSnapshot,
    item_id: Option<&str>,
    field_id: &str,
) -> Vec<String> {
    effective_stage1_field(snapshot, item_id, field_id)
        .filter(|field| field.status == yichen_contracts::ResourceIndexFieldValueStatus::Known)
        .map(|field| {
            field
                .values
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn stage1_external_references(
    snapshot: &yichen_contracts::ResourceIndexFactSnapshot,
    item_id: Option<&str>,
) -> Vec<ResourceManagerExternalReference> {
    let mut urls = BTreeSet::new();
    for fact in &snapshot.generated_values {
        if fact.item_id.as_deref() == item_id {
            urls.extend(fact.value.evidence_urls.iter().cloned());
        }
    }
    for fact in &snapshot.human_overrides {
        if fact.item_id.as_deref() == item_id {
            urls.extend(fact.value.evidence_urls.iter().cloned());
        }
    }
    urls.into_iter()
        .take(PIPELINE_MAX_EXTERNAL_REFERENCES)
        .map(|url| ResourceManagerExternalReference {
            source_kind: "stage1_fact_evidence".to_owned(),
            label: "Stage 1 fact evidence".to_owned(),
            url,
            observed_at_unix_ms: Some(snapshot.captured_at_unix_ms),
        })
        .collect()
}

fn project_stage1_item_semantics(
    semantics: &mut ResourceManagerItemLlmSemantics,
    snapshot: &yichen_contracts::ResourceIndexFactSnapshot,
    item_id: &str,
    origin_run_id: &str,
    generated_at_unix_ms: u64,
) -> Result<(), DirectIndexExecutionError> {
    semantics.names.origin_regions =
        stage1_known_strings(snapshot, Some(item_id), "fact.origin_regions");
    semantics.names.official_original_names =
        stage1_known_strings(snapshot, Some(item_id), "fact.official_original_names");
    semantics.names.chinese_names =
        stage1_known_strings(snapshot, Some(item_id), "fact.chinese_names");
    semantics.names.english_names =
        stage1_known_strings(snapshot, Some(item_id), "fact.english_names");
    semantics.names.aliases = stage1_known_strings(snapshot, Some(item_id), "fact.aliases");
    semantics.names.edition_and_version_labels =
        stage1_known_strings(snapshot, Some(item_id), "fact.edition_identifiers");
    // Stage 1's structured name fields are authoritative. The legacy flat
    // fields remain compatibility mirrors only.
    semantics.name = None;
    semantics.aliases = semantics.names.aliases.clone();
    semantics.creators = stage1_known_strings(snapshot, Some(item_id), "fact.creators");
    semantics.series = stage1_known_strings(snapshot, Some(item_id), "fact.series")
        .into_iter()
        .next();
    semantics.languages = stage1_known_strings(snapshot, Some(item_id), "fact.languages");
    semantics.description = stage1_known_strings(snapshot, Some(item_id), "fact.media_description")
        .into_iter()
        .next();
    semantics.keywords = stage1_known_strings(snapshot, Some(item_id), "fact.search_keywords");
    if let Some(classification) = snapshot
        .classifications
        .iter()
        .find(|classification| classification.item_id == item_id)
        .and_then(|classification| classification.effective().classification_id.clone())
    {
        semantics.category = Some(classification);
    }
    semantics.external_references = stage1_external_references(snapshot, Some(item_id));
    semantics.provenance = Some(ResourceManagerSemanticProvenance {
        run_id: origin_run_id.to_owned(),
        producer: "resource.index.fact_stage".to_owned(),
        model_ref: None,
        generated_at_unix_ms,
    });
    normalize_projected_item_semantics(semantics);
    semantics
        .validate()
        .map_err(|_| execution_error("resource.staged_index_item_projection_invalid"))
}

fn project_stage1_package_semantics(
    semantics: &mut ResourceManagerPackageLlmSemantics,
    snapshot: &yichen_contracts::ResourceIndexFactSnapshot,
    origin_run_id: &str,
    generated_at_unix_ms: u64,
) -> Result<(), DirectIndexExecutionError> {
    let canonical = stage1_known_strings(snapshot, None, "fact.canonical_title");
    semantics.aliases = canonical
        .into_iter()
        .chain(stage1_known_strings(snapshot, None, "fact.aliases"))
        .collect();
    semantics.aliases.sort();
    semantics.aliases.dedup();
    semantics.creators = stage1_known_strings(snapshot, None, "fact.creators");
    semantics.series = stage1_known_strings(snapshot, None, "fact.series")
        .into_iter()
        .next();
    semantics.languages = stage1_known_strings(snapshot, None, "fact.languages");
    semantics.keywords = stage1_known_strings(snapshot, None, "fact.search_keywords");
    semantics.short_summary = stage1_known_strings(snapshot, None, "fact.media_description")
        .into_iter()
        .next();
    semantics.external_references = stage1_external_references(snapshot, None);
    semantics.provenance = Some(ResourceManagerSemanticProvenance {
        run_id: origin_run_id.to_owned(),
        producer: "resource.index.fact_stage".to_owned(),
        model_ref: None,
        generated_at_unix_ms,
    });
    semantics
        .validate()
        .map_err(|_| execution_error("resource.staged_index_package_projection_invalid"))
}

fn stage1_custom_values(
    snapshot: &yichen_contracts::ResourceIndexFactSnapshot,
    definitions: &[ResourceIndexCustomFieldDefinition],
) -> Result<BTreeMap<String, serde_json::Value>, DirectIndexExecutionError> {
    let mut values = BTreeMap::new();
    for definition in definitions {
        let Some(field) = effective_stage1_field(snapshot, None, &definition.field_id)
            .filter(|field| field.status == yichen_contracts::ResourceIndexFieldValueStatus::Known)
        else {
            continue;
        };
        let value = match definition.format {
            ResourceIndexCustomFieldFormat::Paragraph
            | ResourceIndexCustomFieldFormat::SingleTerm
            | ResourceIndexCustomFieldFormat::SingleChoice => field.values.first().cloned(),
            ResourceIndexCustomFieldFormat::TermList
            | ResourceIndexCustomFieldFormat::MultiChoice => {
                Some(serde_json::Value::Array(field.values.clone()))
            }
        };
        if let Some(value) = value {
            definition
                .validate_value(&value)
                .map_err(|_| execution_error("resource.index_custom_field_output_invalid"))?;
            values.insert(definition.field_id.clone(), value);
        }
    }
    Ok(values)
}

struct PreparedStage1ReviewProjection {
    source_snapshot: ResourceIndexSourceSnapshot,
    package_script_facts: ResourceManagerPackageScriptFacts,
    package_semantics: ResourceManagerPackageLlmSemantics,
    items: Vec<ResourceManagerResourceItem>,
    fact_snapshot: yichen_contracts::ResourceIndexFactSnapshot,
}

fn prepare_stage1_review_projection(
    claim: &ResourceManagerIndexClaim,
    working: &ResourceManagerResourceInfo,
    source_captured_at_unix_ms: u64,
    snapshot: yichen_contracts::ResourceIndexFactSnapshot,
    origin_run_id: &str,
) -> Result<PreparedStage1ReviewProjection, DirectIndexExecutionError> {
    let generated_at_unix_ms = snapshot.captured_at_unix_ms;
    let mut items = working.items.clone();
    for item in &mut items {
        project_stage1_item_semantics(
            &mut item.llm_semantics,
            &snapshot,
            &item.item_id,
            origin_run_id,
            generated_at_unix_ms,
        )?;
    }
    items.sort_by(|left, right| left.item_id.cmp(&right.item_id));
    let mut package_semantics = ResourceManagerPackageLlmSemantics {
        custom_fields: stage1_custom_values(&snapshot, &claim.batch.custom_fields)?,
        ..ResourceManagerPackageLlmSemantics::default()
    };
    project_stage1_package_semantics(
        &mut package_semantics,
        &snapshot,
        origin_run_id,
        generated_at_unix_ms,
    )?;
    let source_snapshot = stage1_source_snapshot(claim, source_captured_at_unix_ms);
    source_snapshot
        .validate()
        .map_err(|_| execution_error("resource.staged_index_source_snapshot_invalid"))?;
    Ok(PreparedStage1ReviewProjection {
        source_snapshot,
        package_script_facts: working.script_facts.clone(),
        package_semantics,
        items,
        fact_snapshot: snapshot,
    })
}

#[cfg(test)]
fn staged_index_state_for_completed_pipeline(
    claim: &ResourceManagerIndexClaim,
    pipeline_snapshot: &ResourceIndexPipelineBatchSnapshot,
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
    completed_at_unix_ms: u64,
) -> Result<ResourceIndexStageState, DirectIndexExecutionError> {
    let Some(stage1) = &checkpoint.stage1_facts else {
        return Ok(ResourceIndexStageState::default());
    };
    let mut fact_snapshot = stage1.fact_snapshot.clone();
    fact_snapshot.credential_revision = claim.source.credential_revision;
    let digest = fact_snapshot
        .canonical_sha256()
        .map_err(|_| execution_error("resource.staged_index_fact_snapshot_invalid"))?;
    let mut facts_receipt = stage1.facts_receipt.clone();
    facts_receipt.fact_snapshot_revision = fact_snapshot.revision;
    facts_receipt.fact_snapshot_sha256.clone_from(&digest);
    let classification = checkpoint
        .classification
        .as_ref()
        .ok_or_else(|| execution_error("resource.index_pipeline_classification_missing"))?;
    let mut grouped = BTreeMap::<String, Vec<String>>::new();
    for item in &classification.items {
        let pipeline_id = item
            .pipeline_id
            .clone()
            .ok_or_else(|| execution_error("resource.index_classification_invalid"))?;
        grouped
            .entry(pipeline_id)
            .or_default()
            .push(item.item_id.clone());
    }
    let mut receipts = Vec::new();
    for (pipeline_id, mut item_ids) in grouped {
        item_ids.sort();
        item_ids.dedup();
        let plan = pipeline_snapshot
            .item_plans
            .iter()
            .find(|plan| plan.pipeline_id == pipeline_id)
            .ok_or_else(|| execution_error("resource.index_classification_pipeline_missing"))?;
        let mut hasher = Sha256::new();
        hasher.update(claim.run.run_id.as_bytes());
        hasher.update(pipeline_id.as_bytes());
        for item_id in &item_ids {
            hasher.update(item_id.as_bytes());
        }
        let receipt_id = format!(
            "classification-{}",
            &format!("{:x}", hasher.finalize())[..24]
        );
        receipts.push(yichen_contracts::ResourceIndexClassificationReceipt {
            receipt_id,
            run_id: claim.run.run_id.clone(),
            status: ResourceIndexStageReceiptStatus::Completed,
            fact_snapshot_revision: fact_snapshot.revision,
            fact_snapshot_sha256: digest.clone(),
            pipeline_id,
            pipeline_version: u64::from(plan.pipeline_version),
            item_ids,
            completed_at_unix_ms,
        });
    }
    receipts.sort_by(|left, right| left.receipt_id.cmp(&right.receipt_id));
    let state = ResourceIndexStageState {
        execution_mode: claim.batch.execution_mode,
        fact_snapshot: Some(fact_snapshot),
        boundary_review: Vec::new(),
        review_units: Vec::new(),
        receipts: ResourceIndexStageReceipts {
            facts: Some(facts_receipt),
            classifications: receipts,
            knowledge: Vec::new(),
        },
    };
    state
        .validate()
        .map_err(|_| execution_error("resource.staged_index_stage_state_invalid"))?;
    Ok(state)
}

#[cfg(test)]
fn prepare_pipeline_index_document(
    claim: &ResourceManagerIndexClaim,
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    working: &ResourceManagerResourceInfo,
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
    generated_at_unix_ms: u64,
) -> Result<PreparedDirectIndex, DirectIndexExecutionError> {
    let classification = checkpoint
        .classification
        .as_ref()
        .ok_or_else(|| execution_error("resource.index_pipeline_classification_missing"))?;
    let package_output = checkpoint
        .package_output
        .as_ref()
        .ok_or_else(|| execution_error("resource.index_pipeline_package_output_missing"))?;
    if classification.items.iter().any(|item| {
        item.resolution != ResourceIndexItemClassificationResolution::Resolved
            || item.needs_confirmation
            || item.pipeline_id.is_none()
            || item.classification_id.is_none()
    }) {
        return Err(execution_error(
            "resource.index_classification_confirmation_required",
        ));
    }

    let mut artifacts = Vec::new();
    let mut items = working.items.clone();
    for item in &mut items {
        let decision = classification
            .items
            .iter()
            .find(|decision| decision.item_id == item.item_id)
            .ok_or_else(|| execution_error("resource.index_classification_item_missing"))?;
        let classification_id = decision
            .classification_id
            .as_ref()
            .ok_or_else(|| execution_error("resource.index_classification_invalid"))?;
        item.llm_semantics = ResourceManagerItemLlmSemantics {
            category: Some(classification_id.clone()),
            provenance: Some(ResourceManagerSemanticProvenance {
                run_id: claim.run.run_id.clone(),
                producer: "resource.index.pipeline".to_owned(),
                model_ref: None,
                generated_at_unix_ms,
            }),
            ..ResourceManagerItemLlmSemantics::default()
        };
        let selected_pipeline_id = decision
            .pipeline_id
            .as_ref()
            .ok_or_else(|| execution_error("resource.index_classification_invalid"))?;
        let selected_plan = snapshot
            .item_plans
            .iter()
            .find(|plan| &plan.pipeline_id == selected_pipeline_id)
            .ok_or_else(|| execution_error("resource.index_classification_pipeline_missing"))?;
        let retained_evidence = checkpoint
            .retained_evidence_by_item
            .get(&item.item_id)
            .ok_or_else(|| execution_error("resource.index_pipeline_evidence_invalid"))?;
        // This executes the frozen item graph in declared dependency order.
        // Script and policy adapters are recomputed from the frozen source,
        // durable LLM outputs are revalidated, and the terminal policy must
        // close before any field can enter the committed document.
        let materialized = if let Some(stage1) = &checkpoint.stage1_facts {
            materialize_resource_index_item_pipeline_with_stage1(
                selected_plan,
                item,
                &checkpoint.item_outputs,
                retained_evidence,
                &stage1.fact_snapshot,
            )
        } else {
            materialize_resource_index_item_pipeline(
                selected_plan,
                item,
                &checkpoint.item_outputs,
                retained_evidence,
            )
        }
        .map_err(execution_error)?;
        for output in materialized.nodes {
            let output_step = selected_plan
                .steps
                .iter()
                .find(|step| step.node_id == output.node_id)
                .ok_or_else(|| execution_error("resource.index_pipeline_output_step_invalid"))?;
            for field in &output.fields {
                let compiled = output_step
                    .fields
                    .iter()
                    .find(|compiled| compiled.field.field_id == field.field_id)
                    .ok_or_else(|| {
                        execution_error("resource.index_pipeline_output_field_invalid")
                    })?;
                if item
                    .llm_semantics
                    .pipeline_fields
                    .contains_key(&field.field_id)
                {
                    return Err(execution_error(
                        "resource.index_pipeline_duplicate_field_output",
                    ));
                }
                let artifact_projection = materialize_pipeline_field_artifacts(
                    Some(item.item_id.as_str()),
                    compiled,
                    field,
                    pipeline_item_evidence_policy(output_step, checkpoint),
                    &mut artifacts,
                )?;
                item.llm_semantics.pipeline_fields.insert(
                    field.field_id.clone(),
                    pipeline_field_wrapper(
                        selected_plan,
                        output_step,
                        compiled,
                        field,
                        &artifact_projection.artifact_ids,
                    ),
                );
                if output_step.kind == ResourceIndexPipelineNodeKind::Llm {
                    let mut projected_field = field.clone();
                    if let Some(preview) = artifact_projection.preview {
                        projected_field.values = vec![serde_json::Value::String(preview)];
                    }
                    project_common_item_field(
                        &mut item.llm_semantics,
                        &projected_field,
                        generated_at_unix_ms,
                    );
                }
            }
        }
        normalize_projected_item_semantics(&mut item.llm_semantics);
        if let Some(stage1) = &checkpoint.stage1_facts {
            project_stage1_item_semantics(
                &mut item.llm_semantics,
                &stage1.fact_snapshot,
                &item.item_id,
                &claim.run.run_id,
                generated_at_unix_ms,
            )?;
        }
        item.validate()
            .map_err(|_| execution_error("resource.index_pipeline_item_invalid"))?;
    }

    let package_step = snapshot
        .root_plan
        .steps
        .iter()
        .find(|step| step.operation == "resource.index.aggregate_package_semantics")
        .ok_or_else(|| execution_error("resource.index_pipeline_package_step_missing"))?;
    let effective_package_step = if checkpoint.stage1_facts.is_some() {
        package_step.clone()
    } else {
        package_step_with_custom_fields(package_step, &claim.batch.custom_fields)?
    };
    let mut package_artifact_previews = BTreeMap::new();
    for field in &package_output.output.fields {
        let compiled = effective_package_step
            .fields
            .iter()
            .find(|compiled| compiled.field.field_id == field.field_id)
            .ok_or_else(|| execution_error("resource.index_pipeline_output_field_invalid"))?;
        let projection = materialize_pipeline_field_artifacts(
            None,
            compiled,
            field,
            ResourceIndexEvidencePolicy::RetainedOnly,
            &mut artifacts,
        )?;
        if let Some(preview) = projection.preview {
            package_artifact_previews.insert(field.field_id.clone(), preview);
        }
    }

    let mut custom_values = if let Some(stage1) = &checkpoint.stage1_facts {
        stage1_custom_values(&stage1.fact_snapshot, &claim.batch.custom_fields)?
    } else {
        custom_values_from_package_output(&package_output.output.fields, &claim.batch.custom_fields)
            .map_err(|_| execution_error("resource.index_custom_field_output_invalid"))?
    };
    if checkpoint.stage1_facts.is_none() {
        for definition in &claim.batch.custom_fields {
            if definition.format != ResourceIndexCustomFieldFormat::Paragraph {
                continue;
            }
            let pipeline_id = pipeline_custom_field_id(&definition.field_id);
            if let Some(preview) = package_artifact_previews.get(&pipeline_id) {
                custom_values.insert(
                    definition.field_id.clone(),
                    serde_json::Value::String(preview.clone()),
                );
            }
        }
    }
    if checkpoint.stage1_facts.is_none() {
        validate_resource_index_custom_values(&claim.batch.custom_fields, &custom_values)
            .map_err(|_| execution_error("resource.index_custom_field_output_invalid"))?;
    }
    let mut package_semantics = ResourceManagerPackageLlmSemantics {
        category: common_legacy_category(classification),
        keywords: items
            .iter()
            .flat_map(|item| item.llm_semantics.keywords.iter().cloned())
            .collect(),
        provenance: Some(ResourceManagerSemanticProvenance {
            run_id: claim.run.run_id.clone(),
            producer: "resource.index.pipeline.aggregate".to_owned(),
            model_ref: None,
            generated_at_unix_ms,
        }),
        custom_fields: custom_values,
        ..ResourceManagerPackageLlmSemantics::default()
    };
    package_semantics.keywords.sort();
    package_semantics.keywords.dedup();
    package_semantics
        .keywords
        .truncate(RESOURCE_MANAGER_MAX_KEYWORDS);
    for field in &package_output.output.fields {
        if field.field_id.starts_with(CUSTOM_PIPELINE_FIELD_PREFIX) {
            continue;
        }
        if field.status == ResourceIndexFieldValueStatus::Known {
            let first = package_artifact_previews
                .get(&field.field_id)
                .cloned()
                .or_else(|| {
                    field
                        .values
                        .first()
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                });
            if field.field_id == "package.summary" {
                package_semantics.short_summary = first;
            } else if field.field_id == "package.research_notes" {
                package_semantics.long_summary = first;
            }
        }
    }
    let mut package_references = BTreeMap::<String, ResourceManagerExternalReference>::new();
    for item in &items {
        for reference in &item.llm_semantics.external_references {
            package_references
                .entry(reference.url.clone())
                .or_insert_with(|| reference.clone());
        }
    }
    package_semantics.external_references = package_references.into_values().collect();
    if let Some(stage1) = &checkpoint.stage1_facts {
        project_stage1_package_semantics(
            &mut package_semantics,
            &stage1.fact_snapshot,
            &claim.run.run_id,
            generated_at_unix_ms,
        )?;
    }
    package_semantics
        .validate()
        .map_err(|_| execution_error("resource.index_pipeline_package_invalid"))?;

    let semantic_producers = checkpoint
        .work
        .iter()
        .take(checkpoint.current_work_index as usize + 1)
        .map(|work| format!("{}/{}", work.pipeline_id, work.node_id))
        .collect::<Vec<_>>();
    let document = ResourceIndexDocument {
        schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        document_revision: 1,
        source_snapshot: ResourceIndexSourceSnapshot {
            package_name: claim.source.package_name.clone(),
            credential_revision: claim.source.credential_revision,
            folder_modified_at_unix_ms: claim.source.folder_modified_at_unix_ms,
            total_size_bytes: claim.source.total_size_bytes,
            captured_at_unix_ms: generated_at_unix_ms,
        },
        package_script_facts: working.script_facts.clone(),
        package_semantics,
        items,
        artifact_refs: Vec::new(),
        orphaned_artifacts: Vec::new(),
        published_sections: Vec::new(),
        index_stage: staged_index_state_for_completed_pipeline(
            claim,
            snapshot,
            checkpoint,
            generated_at_unix_ms,
        )?,
        provenance: ResourceIndexDocumentProvenance {
            run_id: claim.run.run_id.clone(),
            pipeline_id: snapshot.root_plan.pipeline_id.clone(),
            pipeline_version: u64::from(snapshot.root_plan.pipeline_version),
            script_producers: vec![working.script_facts.extractor_id.clone()],
            semantic_producers,
            committed_at_unix_ms: generated_at_unix_ms,
        },
    };
    document
        .validate()
        .map_err(|_| execution_error("resource.index_document_invalid"))?;
    let document_size = serde_json::to_vec(&document)
        .map_err(|_| execution_error("resource.index_document_invalid"))?
        .len();
    if document_size == 0
        || u64::try_from(document_size)
            .map_or(true, |size| size > RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES)
    {
        return Err(execution_error("resource.index_temporary_document_limit"));
    }
    Ok(PreparedDirectIndex {
        document,
        source_fingerprint: checkpoint.source_fingerprint.clone(),
        source_inspected_at_unix_ms: generated_at_unix_ms,
    })
}

#[derive(Default)]
#[cfg(test)]
struct PipelineFieldArtifactProjection {
    artifact_ids: Vec<String>,
    preview: Option<String>,
}

#[cfg(test)]
fn materialize_pipeline_field_artifacts(
    item_id: Option<&str>,
    compiled: &ResourceIndexPipelineCompiledField,
    field: &ResourceIndexFieldValue,
    evidence_policy: ResourceIndexEvidencePolicy,
    artifacts: &mut Vec<ResourceIndexArtifactCandidate>,
) -> Result<PipelineFieldArtifactProjection, DirectIndexExecutionError> {
    if field.status != ResourceIndexFieldValueStatus::Known {
        return Ok(PipelineFieldArtifactProjection::default());
    }
    let kind = match compiled.field.value_type {
        ResourceIndexPipelineFieldValueType::LongText => {
            Some(ResourceIndexArtifactKind::LongFormText)
        }
        ResourceIndexPipelineFieldValueType::JsonObject
            if compiled
                .field
                .json_object_contract
                .as_ref()
                .is_some_and(|contract| {
                    contract.properties.iter().any(|property| {
                        property.value_type == ResourceIndexPipelineFieldValueType::LongText
                    })
                }) =>
        {
            Some(ResourceIndexArtifactKind::StructuredJson)
        }
        _ => None,
    };
    let Some(kind) = kind else {
        return Ok(PipelineFieldArtifactProjection::default());
    };
    if field.values.is_empty() {
        return Err(execution_error(
            "resource.index_artifact_field_output_invalid",
        ));
    }

    let mut projection = PipelineFieldArtifactProjection::default();
    for (index, value) in field.values.iter().enumerate() {
        let body = match kind {
            ResourceIndexArtifactKind::LongFormText => value
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| execution_error("resource.index_artifact_field_output_invalid"))?,
            ResourceIndexArtifactKind::StructuredJson => serde_json::to_string(value)
                .map_err(|_| execution_error("resource.index_artifact_field_output_invalid"))?,
            ResourceIndexArtifactKind::RelatedArticle => {
                return Err(execution_error(
                    "resource.index_artifact_field_output_invalid",
                ));
            }
        };
        if body.is_empty() || body.len() > RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES {
            return Err(execution_error("resource.index_artifact_body_limit"));
        }
        if artifacts.len() >= RESOURCE_INDEX_ARTIFACT_MAX_COUNT {
            return Err(execution_error("resource.index_artifact_count_limit"));
        }

        let lead = pipeline_artifact_lead(value, &body);
        let title = pipeline_artifact_title(compiled, value, index, field.values.len());
        let artifact_id =
            pipeline_artifact_id(item_id, field.field_id.as_str(), index, body.as_bytes());
        let mut source_urls = field.evidence_urls.clone();
        if evidence_policy == ResourceIndexEvidencePolicy::DiscoverAndRetain {
            collect_pipeline_artifact_urls(value, &mut source_urls);
        }
        source_urls.sort();
        source_urls.dedup();
        source_urls.truncate(16);
        let origin = match compiled.field.producer {
            ResourceIndexPipelineFieldProducer::Script
            | ResourceIndexPipelineFieldProducer::Policy => {
                ResourceIndexArtifactOrigin::LocalSource
            }
            ResourceIndexPipelineFieldProducer::Llm => ResourceIndexArtifactOrigin::ModelGenerated,
        };
        artifacts.push(ResourceIndexArtifactCandidate {
            artifact_id: artifact_id.clone(),
            item_id: item_id.map(str::to_owned),
            field_id: field.field_id.clone(),
            kind,
            origin,
            title,
            lead: lead.clone(),
            summary: lead.clone(),
            source_urls,
            body: Some(body),
        });
        projection.artifact_ids.push(artifact_id);
        if projection.preview.is_none() {
            projection.preview = Some(lead);
        }
    }
    Ok(projection)
}

#[cfg(test)]
fn pipeline_artifact_id(
    item_id: Option<&str>,
    field_id: &str,
    index: usize,
    body: &[u8],
) -> String {
    let mut digest = Sha256::new();
    digest.update(item_id.unwrap_or("package").as_bytes());
    digest.update([0]);
    digest.update(field_id.as_bytes());
    digest.update([0]);
    digest.update(index.to_le_bytes());
    digest.update([0]);
    digest.update(body);
    let digest = format!("{:x}", digest.finalize());
    format!("artifact_{}", &digest[..40])
}

#[cfg(test)]
fn pipeline_artifact_title(
    compiled: &ResourceIndexPipelineCompiledField,
    value: &serde_json::Value,
    index: usize,
    value_count: usize,
) -> String {
    let detail = value.as_object().and_then(|object| {
        [
            "title",
            "source_name",
            "attribution",
            "publication",
            "author",
        ]
        .iter()
        .find_map(|key| {
            object
                .get(*key)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
    });
    let title = if let Some(detail) = detail {
        format!("{} - {detail}", compiled.field.display_name)
    } else if value_count > 1 {
        format!(
            "{} {}",
            compiled.field.display_name,
            index.saturating_add(1)
        )
    } else {
        compiled.field.display_name.clone()
    };
    bounded_utf8_prefix(title.trim(), 255)
}

#[cfg(test)]
fn pipeline_artifact_lead(value: &serde_json::Value, body: &str) -> String {
    let source = value
        .as_str()
        .or_else(|| {
            value.as_object().and_then(|object| {
                [
                    "viewpoint",
                    "claim",
                    "summary",
                    "review",
                    "analysis",
                    "description",
                ]
                .iter()
                .find_map(|key| object.get(*key).and_then(serde_json::Value::as_str))
            })
        })
        .unwrap_or(body)
        .trim();
    let mut sentence_end = source.len();
    for (offset, character) in source.char_indices() {
        if matches!(
            character,
            '\n' | '\r' | '.' | '!' | '?' | '。' | '！' | '？'
        ) {
            sentence_end = offset + character.len_utf8();
            break;
        }
    }
    let sentence = source[..sentence_end].trim();
    let sentence = if sentence.is_empty() {
        "Indexed text artifact"
    } else {
        sentence
    };
    bounded_utf8_prefix(sentence, 1_024)
}

#[cfg(test)]
fn collect_pipeline_artifact_urls(value: &serde_json::Value, urls: &mut Vec<String>) {
    match value {
        serde_json::Value::String(value)
            if value.starts_with("https://") || value.starts_with("http://") =>
        {
            urls.push(value.clone());
        }
        serde_json::Value::Array(values) => {
            for value in values {
                collect_pipeline_artifact_urls(value, urls);
            }
        }
        serde_json::Value::Object(values) => {
            for value in values.values() {
                collect_pipeline_artifact_urls(value, urls);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
fn pipeline_field_wrapper(
    plan: &ResourceIndexPipelineCompiledPlan,
    step: &ResourceIndexPipelineCompiledStep,
    compiled: &ResourceIndexPipelineCompiledField,
    field: &ResourceIndexFieldValue,
    artifact_ids: &[String],
) -> serde_json::Value {
    let values = if artifact_ids.is_empty() {
        field.values.clone()
    } else {
        Vec::new()
    };
    serde_json::json!({
        "pipeline_id": plan.pipeline_id,
        "plan_hash": plan.plan_hash,
        "node_id": step.node_id,
        "display_name": compiled.field.display_name,
        "producer": compiled.field.producer,
        "value_type": compiled.field.value_type,
        "scope": compiled.field.scope,
        "status": field.status,
        "values": values,
        "evidence_urls": field.evidence_urls,
        "artifact_ids": artifact_ids,
    })
}

#[cfg(test)]
fn project_common_item_field(
    semantics: &mut ResourceManagerItemLlmSemantics,
    field: &ResourceIndexFieldValue,
    observed_at_unix_ms: u64,
) {
    if field.status != ResourceIndexFieldValueStatus::Known {
        return;
    }
    let strings = field
        .values
        .iter()
        .filter_map(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let first = strings.first().cloned();
    if field.field_id.ends_with(".display_title")
        || field.field_id.ends_with(".display_name")
        || field.field_id.ends_with(".embedded_track_title")
    {
        semantics.name = semantics.name.clone().or(first.clone());
    }
    if field.field_id.ends_with(".concise_summary")
        || field.field_id.ends_with(".local_summary")
        || field.field_id.ends_with(".release_summary")
    {
        semantics.short_summary = semantics.short_summary.clone().or(first.clone());
    }
    if field.field_id.ends_with(".research_overview")
        || field.field_id.ends_with(".research_context")
        || field.field_id.ends_with(".listening_context")
        || field.field_id.ends_with(".research_assessment")
    {
        semantics.long_summary = semantics.long_summary.clone().or(first.clone());
    }
    if field.field_id.ends_with(".creators")
        || field.field_id.ends_with(".creators_and_performers")
        || field.field_id.ends_with(".embedded_credit")
    {
        semantics.creators.extend(strings.clone());
    }
    if field.field_id.ends_with(".key_concepts") || field.field_id.ends_with(".search_keywords") {
        semantics.keywords.extend(strings.clone());
    }
    for url in &field.evidence_urls {
        semantics
            .external_references
            .push(ResourceManagerExternalReference {
                source_kind: "pipeline_evidence".to_owned(),
                label: field.field_id.clone(),
                url: url.clone(),
                observed_at_unix_ms: Some(observed_at_unix_ms),
            });
    }
    for url in strings
        .into_iter()
        .filter(|value| value.starts_with("https://") || value.starts_with("http://"))
    {
        semantics
            .external_references
            .push(ResourceManagerExternalReference {
                source_kind: "pipeline_field".to_owned(),
                label: field.field_id.clone(),
                url,
                observed_at_unix_ms: Some(observed_at_unix_ms),
            });
    }
}

fn normalize_projected_item_semantics(semantics: &mut ResourceManagerItemLlmSemantics) {
    semantics.aliases.sort();
    semantics.aliases.dedup();
    semantics.keywords.sort();
    semantics.keywords.dedup();
    semantics.keywords.truncate(RESOURCE_MANAGER_MAX_KEYWORDS);
    semantics.tags.sort();
    semantics.tags.dedup();
    semantics.creators.sort();
    semantics.creators.dedup();
    semantics.creators.truncate(128);
    semantics.languages.sort();
    semantics.languages.dedup();
    semantics.external_references.sort_by(|left, right| {
        left.url
            .cmp(&right.url)
            .then_with(|| left.label.cmp(&right.label))
    });
    semantics
        .external_references
        .dedup_by(|left, right| left.url == right.url);
    semantics
        .external_references
        .truncate(PIPELINE_MAX_EXTERNAL_REFERENCES);
}

#[cfg(test)]
fn common_legacy_category(
    classification: &yichen_resource::ResourceIndexClassificationDecision,
) -> Option<ResourceIndexPipelineCategory> {
    let mut categories = classification.items.iter().filter_map(|item| {
        item.classification_id
            .as_deref()
            .and_then(|value| match value {
                "resource.document" => Some(ResourceIndexPipelineCategory::DocumentText),
                "resource.game" => Some(ResourceIndexPipelineCategory::SoftwareGame),
                "resource.image" => Some(ResourceIndexPipelineCategory::ImageCollection),
                "resource.music" => Some(ResourceIndexPipelineCategory::AudioMusic),
                "resource.video" => Some(ResourceIndexPipelineCategory::VideoAv),
                "resource.software" => Some(ResourceIndexPipelineCategory::SoftwareGame),
                _ => None,
            })
    });
    let first = categories.next()?;
    categories
        .all(|category| category == first)
        .then_some(first)
}

#[cfg(test)]
fn prepare_index_document(
    claim: &ResourceManagerIndexClaim,
    route: &TemporaryDirectIndexRoute,
    working: &ResourceManagerResourceInfo,
    semantics: yichen_resource::temporary_direct_index::TemporaryDirectIndexSemantics,
    evidence: &[TemporaryExternalEvidence],
    generation_started_at_unix_ms: u64,
    source_fingerprint: String,
) -> Result<PreparedDirectIndex, DirectIndexExecutionError> {
    let indexed = simulate_temporary_direct_index_application(
        working,
        semantics,
        &claim.run.run_id,
        route,
        generation_started_at_unix_ms,
    )
    .map_err(|_| execution_error("resource.index_projection_invalid"))?;
    let document = ResourceIndexDocument {
        schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        document_revision: 1,
        source_snapshot: ResourceIndexSourceSnapshot {
            package_name: claim.source.package_name.clone(),
            credential_revision: claim.source.credential_revision,
            folder_modified_at_unix_ms: claim.source.folder_modified_at_unix_ms,
            total_size_bytes: claim.source.total_size_bytes,
            captured_at_unix_ms: generation_started_at_unix_ms,
        },
        package_script_facts: working.script_facts.clone(),
        package_semantics: indexed.llm_semantics.clone(),
        items: indexed.items.clone(),
        artifact_refs: Vec::new(),
        orphaned_artifacts: Vec::new(),
        published_sections: Vec::new(),
        index_stage: Default::default(),
        provenance: ResourceIndexDocumentProvenance {
            run_id: claim.run.run_id.clone(),
            pipeline_id: RESOURCE_INDEX_EXECUTION_PIPELINE_ID.to_owned(),
            pipeline_version: claim.batch.execution_snapshot.definition_version,
            script_producers: vec![working.script_facts.extractor_id.clone()],
            semantic_producers: if evidence.is_empty() {
                vec![RESOURCE_INDEX_EXECUTION_PIPELINE_ID.to_owned()]
            } else {
                vec![
                    "external_evidence.web_search".to_owned(),
                    RESOURCE_INDEX_EXECUTION_PIPELINE_ID.to_owned(),
                ]
            },
            committed_at_unix_ms: generation_started_at_unix_ms,
        },
    };
    document
        .validate()
        .map_err(|_| execution_error("resource.index_document_invalid"))?;
    let document_size = serde_json::to_vec(&document)
        .map_err(|_| execution_error("resource.index_document_invalid"))?
        .len();
    if document_size == 0
        || u64::try_from(document_size)
            .map_or(true, |size| size > RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES)
    {
        return Err(execution_error("resource.index_temporary_document_limit"));
    }
    Ok(PreparedDirectIndex {
        document,
        source_fingerprint,
        source_inspected_at_unix_ms: generation_started_at_unix_ms,
    })
}

fn route_resolution_error(error: DirectIndexLlmError) -> DirectIndexExecutionError {
    let disposition = if llm_retryable(error.retryability) {
        DirectIndexErrorDisposition::DeferWithoutInvocation
    } else {
        DirectIndexErrorDisposition::Fail
    };
    llm_execution_error_with_retry(error.code, disposition, error.retry_after_ms)
}

fn submission_error(
    error: &DirectIndexLlmError,
    previous_started_steps: u32,
) -> DirectIndexExecutionError {
    if !llm_retryable(error.retryability) {
        return llm_execution_error_with_retry(
            error.code.clone(),
            DirectIndexErrorDisposition::Fail,
            error.retry_after_ms,
        );
    }
    let disposition = if is_definitive_preaccept_error(error) && previous_started_steps == 0 {
        DirectIndexErrorDisposition::DeferWithoutInvocation
    } else {
        DirectIndexErrorDisposition::ResumeCurrentInvocation
    };
    llm_execution_error_with_retry(error.code.clone(), disposition, error.retry_after_ms)
}

fn is_definitive_preaccept_error(error: &DirectIndexLlmError) -> bool {
    llm_retryable(error.retryability)
        && matches!(
            error.code.as_str(),
            "llm.workbench.default_route_unavailable"
                | "llm.workbench.channel_unavailable"
                | "llm.workbench.channel_credential_missing"
                | "llm.workbench.model_operation_unavailable"
                | "llm.workbench.route_definition_changed"
                | "llm.workbench.queue_full"
                | "llm.workbench.runtime_not_started"
                | "llm.workbench.runtime_stopping"
                | "llm.workbench.runtime_unavailable"
                | "llm.workbench.not_running"
        )
}

fn llm_retryable(retryability: Retryability) -> bool {
    matches!(
        retryability,
        Retryability::Automatic | Retryability::AfterCondition
    )
}

fn poll_port_error(error: DirectIndexLlmError) -> DirectIndexExecutionError {
    let disposition = if !llm_retryable(error.retryability) {
        DirectIndexErrorDisposition::Fail
    } else {
        DirectIndexErrorDisposition::ResumeCurrentInvocation
    };
    llm_execution_error_with_retry(error.code, disposition, error.retry_after_ms)
}

fn poll_result_error(error: ErrorEnvelope) -> DirectIndexExecutionError {
    let disposition = if llm_retryable(error.retryability) {
        DirectIndexErrorDisposition::RetryNextInvocation
    } else {
        DirectIndexErrorDisposition::Fail
    };
    let retry_after_ms = error
        .safe_params
        .get("retry_after_ms")
        .and_then(|value| match value {
            SafeValue::Integer(value) => u64::try_from(*value).ok(),
            SafeValue::String(_) | SafeValue::Boolean(_) => None,
        });
    llm_execution_error_with_retry(error.code, disposition, retry_after_ms)
}

fn accepted_terminal_poll_result_error(error: ErrorEnvelope) -> DirectIndexExecutionError {
    let is_model_task_failure = terminal_model_task_failure_code(&error.code);
    let mut mapped = poll_result_error(error);
    mapped.accepted_terminal_model_task_failure = is_model_task_failure;
    mapped
}

fn terminal_model_task_failure_code(code: &str) -> bool {
    // Workbench/provider availability, credentials, routing and operator
    // control stay exact system failures. Only terminal failures caused by the
    // model's answer or its tool protocol consume a V4 business step.
    matches!(
        code,
        "llm.agent_progress_exhausted"
            | "llm.artifact_limit_exceeded"
            | "llm.final_output_missing"
            | "llm.model_control_message_echoed"
            | "llm.protocol_corrections_exhausted"
            | "llm.provider_native_search_not_performed"
            | "llm.provider_tool_call_forbidden"
            | "llm.required_web_search_not_used"
            | "llm.result_too_large"
            | "llm.task_complete_invalid"
            | "llm.task_file_not_authorized"
            | "llm.terminal_tool_required"
            | "llm.tool_arguments_invalid"
            | "llm.tool_budget_exhausted"
            | "llm.tool_call_id_reused"
            | "llm.tool_no_progress"
            | "llm.tool_request_invalid"
            | "llm.tool_session_too_large"
            | "llm.tool_unknown"
    )
}

#[cfg(test)]
fn optional_external_evidence_error(error: &DirectIndexExecutionError) -> bool {
    error.stage == DirectIndexErrorStage::ExternalEvidence
        && matches!(
            error.disposition,
            DirectIndexErrorDisposition::RetryNextInvocation | DirectIndexErrorDisposition::Fail
        )
        && !matches!(
            error.code.as_str(),
            "resource.index_llm_route_mismatch"
                | "resource.index_llm_submission_invalid"
                | "resource.index_llm_route_unresolved"
                | "resource.index_accepted_invocation_not_found"
                | "resource.index_ambiguous_submission_not_found"
                | "llm.workbench.invocation_conflict"
                | "llm.workbench.request_invalid"
                | "llm.workbench.response_invalid"
                | "llm.workbench.default_route_unavailable"
                | "llm.workbench.channel_unavailable"
                | "llm.workbench.channel_credential_missing"
                | "llm.workbench.model_operation_unavailable"
                | "llm.workbench.route_definition_changed"
                | "llm.workbench.queue_full"
                | "llm.workbench.runtime_not_started"
                | "llm.workbench.runtime_stopping"
                | "llm.workbench.runtime_unavailable"
                | "llm.workbench.not_running"
        )
}

fn with_stage(
    mut error: DirectIndexExecutionError,
    stage: DirectIndexErrorStage,
) -> DirectIndexExecutionError {
    error.stage = stage;
    error
}

fn pipeline_document_has_semantic_gaps(
    claim: &ResourceManagerIndexClaim,
    document: &ResourceIndexDocument,
) -> bool {
    let Some(snapshot) = claim.batch.pipeline_snapshot.as_ref() else {
        return false;
    };
    for item in &document.items {
        let selected_pipeline_id = item
            .llm_semantics
            .pipeline_fields
            .values()
            .filter_map(|value| value.get("pipeline_id").and_then(serde_json::Value::as_str))
            .next();
        let selected_plan = selected_pipeline_id
            .and_then(|pipeline_id| {
                snapshot
                    .item_plans
                    .iter()
                    .find(|plan| plan.pipeline_id == pipeline_id)
            })
            .or_else(|| {
                item.llm_semantics.category.as_deref().and_then(|category| {
                    snapshot
                        .item_plans
                        .iter()
                        .find(|plan| plan.classification_id == category)
                })
            });
        let Some(selected_plan) = selected_plan else {
            return true;
        };
        if inspect_resource_index_item_semantic_coverage(selected_plan, item).has_gaps() {
            return true;
        }
    }
    let Some(package_step) = snapshot
        .root_plan
        .steps
        .iter()
        .find(|step| step.operation == "resource.index.aggregate_package_semantics")
    else {
        return true;
    };
    package_step.fields.iter().any(|compiled| {
        let field_id = compiled.field.field_id.as_str();
        match field_id {
            "package.summary" => document.package_semantics.short_summary.is_none(),
            "package.research_notes" => document.package_semantics.long_summary.is_none(),
            _ => field_id
                .strip_prefix(CUSTOM_PIPELINE_FIELD_PREFIX)
                .is_none_or(|custom_id| {
                    !document
                        .package_semantics
                        .custom_fields
                        .contains_key(custom_id)
                }),
        }
    })
}

fn projection_from_index_document(
    claim: &ResourceManagerIndexClaim,
    inspection: &TemporaryIndexInspection,
    indexed_at_unix_ms: u64,
) -> Result<ResourceManagerResourceInfo, ()> {
    let document = inspection.document.as_ref().ok_or(())?;
    if !document_matches_claim(inspection, claim) {
        return Err(());
    }
    let mut next = claim.resource.clone();
    next.record_revision = claim
        .source
        .claimed_record_revision
        .checked_add(1)
        .ok_or(())?;
    next.credential_revision = inspection.credential_revision;
    next.credential_updated_at_unix_ms = inspection.credential_updated_at_unix_ms;
    next.credential_modified_at_unix_ms = inspection.credential_modified_at_unix_ms;
    next.credential_size_bytes = Some(inspection.credential_size_bytes);
    next.llm_semantics = document.package_semantics.clone();
    next.category = next.llm_semantics.category;
    next.keywords = next.llm_semantics.keywords.clone();
    next.items = document.items.clone();
    next.artifact_refs = document.artifact_refs.clone();
    next.orphaned_artifacts = document.orphaned_artifacts.clone();
    next.index_document_revision = Some(document.document_revision);
    next.index_stage = document.index_stage.clone();
    next.item_count = next.items.len() as u64;
    next.item_summary = next
        .items
        .iter()
        .filter_map(|item| {
            item.llm_semantics
                .name
                .as_ref()
                .map(|name| ResourceManagerItemSummary {
                    item_id: item.item_id.clone(),
                    name: name.clone(),
                    category: item.llm_semantics.category.clone(),
                })
        })
        .take(RESOURCE_MANAGER_MAX_ITEM_SUMMARY)
        .collect();
    let adjusted_total = claim
        .source
        .total_size_bytes
        .zip(claim.source.credential_size_bytes)
        .map(|(total, old_credential)| {
            total
                .saturating_sub(old_credential)
                .saturating_add(inspection.credential_size_bytes)
        })
        .or(claim.source.total_size_bytes);
    next.total_size_bytes = adjusted_total;
    next.script_facts = document.package_script_facts.clone();
    next.script_facts.total_size_bytes = adjusted_total;
    next.script_facts.folder_modified_at_unix_ms = inspection.folder_modified_at_unix_ms;
    next.script_facts.indexed_folder_modified_at_unix_ms = inspection.folder_modified_at_unix_ms;
    next.script_facts.observed_at_unix_ms = indexed_at_unix_ms;
    next.status = yichen_contracts::ResourceManagerIndexStatus::Indexed;
    next.index_execution.next_retry_at_unix_ms = None;
    next.index_execution.last_feedback_code = Some(
        if pipeline_document_has_semantic_gaps(claim, document) {
            "resource.index_completed_with_gaps"
        } else {
            "resource.index_completed"
        }
        .to_owned(),
    );
    next.indexed_at_unix_ms = Some(indexed_at_unix_ms);
    next.update_detected = Some(false);
    next.is_latest = next
        .script_facts
        .indexed_folder_modified_at_unix_ms
        .zip(next.script_facts.folder_modified_at_unix_ms)
        .map(|(indexed, current)| indexed == current);
    next.validate().map_err(|_| ())?;
    Ok(next)
}

const fn commit_error_code(kind: TemporaryIndexCommitErrorKind) -> &'static str {
    match kind {
        TemporaryIndexCommitErrorKind::InvalidRequest => "resource.index_commit_invalid",
        TemporaryIndexCommitErrorKind::SourceChanged => "resource.index_source_changed",
        TemporaryIndexCommitErrorKind::CredentialUnavailable => {
            "resource.index_credential_unavailable"
        }
        TemporaryIndexCommitErrorKind::ExistingIndexInvalid => {
            "resource.index_existing_document_invalid"
        }
        TemporaryIndexCommitErrorKind::DocumentInvalid => "resource.index_document_invalid",
        TemporaryIndexCommitErrorKind::WriteFailed => "resource.index_write_failed",
    }
}

fn execution_error(code: &'static str) -> DirectIndexExecutionError {
    let disposition = match code {
        "resource.index_llm_submit_failed"
        | "resource.index_llm_poll_failed"
        | "resource.index_model_still_processing"
        | "resource.index_llm_timeout"
        | "resource.index_llm_submit_ambiguous"
        | "resource.index_route_snapshot_failed"
        | "resource.index_external_evidence_submit_failed"
        | "resource.index_external_evidence_poll_failed"
        | "resource.index_external_evidence_still_processing"
        | "resource.index_external_evidence_timeout"
        | "resource.index_session_interrupted"
        | "resource.index_worker_shutdown" => DirectIndexErrorDisposition::ResumeCurrentInvocation,
        "resource.index_heartbeat_failed" => DirectIndexErrorDisposition::HoldForRecovery,
        "resource.index_llm_execution_failed"
        | "resource.index_llm_cancelled"
        | "resource.index_external_evidence_execution_failed"
        | "resource.index_external_evidence_cancelled" => {
            DirectIndexErrorDisposition::RetryNextInvocation
        }
        _ => DirectIndexErrorDisposition::Fail,
    };
    DirectIndexExecutionError {
        code: code.to_owned(),
        disposition,
        stage: DirectIndexErrorStage::General,
        retry_after_ms: None,
        accepted_terminal_model_task_failure: false,
    }
}

fn checkpoint_error() -> DirectIndexExecutionError {
    llm_execution_error(
        "resource.index_invocation_checkpoint_failed".to_owned(),
        DirectIndexErrorDisposition::HoldForRecovery,
    )
}

fn checkpoint_storage_error(error: ResourceIdentityError) -> DirectIndexExecutionError {
    resource_index_debug("invocation_checkpoint_storage", error.kind());
    checkpoint_storage_kind_error(error.kind())
}

fn checkpoint_storage_kind_error(kind: ResourceIdentityErrorKind) -> DirectIndexExecutionError {
    if matches!(
        kind,
        ResourceIdentityErrorKind::InvalidRecord | ResourceIdentityErrorKind::StorageIntegrity
    ) {
        execution_error("resource.index_invocation_checkpoint_invalid")
    } else {
        checkpoint_error()
    }
}

fn llm_execution_error(
    code: String,
    disposition: DirectIndexErrorDisposition,
) -> DirectIndexExecutionError {
    llm_execution_error_with_retry(code, disposition, None)
}

fn llm_execution_error_with_retry(
    code: String,
    disposition: DirectIndexErrorDisposition,
    retry_after_ms: Option<u64>,
) -> DirectIndexExecutionError {
    DirectIndexExecutionError {
        code,
        disposition,
        stage: DirectIndexErrorStage::General,
        retry_after_ms: retry_after_ms
            .filter(|value| *value > 0)
            .map(|value| value.min(SIDECAR_MAX_RETRY_AFTER_MS)),
        accepted_terminal_model_task_failure: false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::{Arc, Barrier, Condvar, Mutex};

    use serde_json::{Value, json};
    use yichen_contracts::{
        ErrorCategory, ErrorSeverity, ResourceBoundaryKind, ResourceManagerFactCompleteness,
        ResourceManagerIndexBatch, ResourceManagerIndexRun, ResourceManagerIndexRunStatus,
        ResourceManagerIndexStatus, ResourceManagerItemLlmSemantics,
        ResourceManagerItemScriptFacts, ResourceManagerPackageLlmSemantics,
        ResourceManagerPackageScriptFacts, ResourceManagerResourceItem, ResourceManagerSourceRef,
    };
    use yichen_resource::ResourceManagerIndexClaimSource;

    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "requires managed scratch and the prepared PostgreSQL Windows runtime"]
    fn structure_single_file_worker_prepares_first_task() {
        exercise_structure_single_file_worker(false);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires managed scratch and the prepared PostgreSQL Windows runtime"]
    fn structure_single_file_worker_prepares_after_same_workspace_store_rebind() {
        exercise_structure_single_file_worker(true);
    }

    #[cfg(windows)]
    fn exercise_structure_single_file_worker(rebind_store: bool) {
        use yichen_contracts::{
            ResourceManagerScanScope, ResourceStage1RunBindingStage, ResourceStage1RunBindingState,
            default_resource_stage1_direct_prompt_catalog,
        };
        use yichen_postgres_runtime::{
            BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
            WorkspaceDatabaseKey,
        };
        use yichen_resource::{
            ResourceManagerCredentialAcquirer, ResourceStructureTaskPhase,
            SingleFileCredentialPackageRequest, StageIndexBatchesRequest,
            build_single_file_credential_package, normalize_manager_credential_for_index,
            read_manager_resource_at_credential_path, resource_migration_set,
        };

        let scratch = std::env::var_os("YICHEN_ARTIFACT_OUTPUT").expect("managed run scratch");
        let root = tempfile::Builder::new()
            .prefix("rm-")
            .tempdir_in(scratch)
            .expect("isolated fixture root");
        let pg = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("fixture runtime"));
        let data = root.path().join("cluster");
        let password = BootstrapCredential::from_secret(random_hex(32).unwrap()).unwrap();
        PostgresClusterInitializer::new(&pg, &data)
            .unwrap()
            .initialize(&password)
            .unwrap();
        let mut cluster = PostgresProcessManager::new(&pg, &data, password).unwrap();
        cluster.start().expect("isolated PostgreSQL start");
        let databases = cluster.database_catalog().unwrap();
        let workspace = WorkspaceDatabaseKey::new(random_hex(16).unwrap()).unwrap();
        databases.ensure_workspace_database(&workspace).unwrap();
        let target = DatabaseTarget::workspace(&workspace);
        databases
            .apply_migrations(&target, &resource_migration_set().unwrap())
            .unwrap();
        let open_store = || {
            Arc::new(PostgresResourceIdentityStore::new_with_worker(
                databases.connect(&target).unwrap(),
                databases.connect(&target).unwrap(),
                databases.connect(&target).unwrap(),
            ))
        };
        let startup_store = open_store();
        let layout = yichen_runtime::DataRootLayout::initialize(
            &std::env::current_exe().unwrap(),
            Some(&root.path().join("runtime")),
        )
        .unwrap();
        let identity = crate::auth::DesktopIdentityState::new_for_test(layout.clone(), "rm-fixture");
        let workbench = DesktopLlmWorkbenchState::new(layout);
        let manager = DesktopResourceManagerState::new(
            Arc::new(yichen_files::ControlledFileRegistry::default()),
            root.path().join("managed"),
        );
        let owner = "structure-single-file-owner";
        let workspace_id = "structure-single-file-workspace";
        manager
            .bind_authenticated_resource_workspace(owner, workspace_id)
            .unwrap();
        let runtime_id = manager.runtime_session_id();
        let prewarmed = rebind_store.then(|| {
            // The cancellation worker calls this before the first user batch.
            manager
                .stage1_direct_runtime(owner, &runtime_id, &startup_store, workbench.runtime_bridge())
                .unwrap()
        });
        let store = if rebind_store {
            // Reactivating the same workspace constructs fresh connections and
            // a fresh projection cache. Both store handles still see the same DB.
            open_store()
        } else {
            Arc::clone(&startup_store)
        };
        assert_eq!(manager.runtime_session_id(), runtime_id);

        let note = b"Offline single-file structure fixture.\n";
        let source_hash = Sha256::digest(note);
        let import_identity = Sha256::digest(format!("txt:{source_hash:x}").as_bytes());
        let display_name = format!("text-{import_identity:x}");
        let package_root = root.path().join("imports").join(&display_name);
        fs::create_dir_all(&package_root).unwrap();
        let primary_entry = "source.txt";
        let source = package_root.join(primary_entry);
        fs::write(&source, note).unwrap();
        let modified_at_unix_ms = u64::try_from(
            fs::metadata(&source)
                .unwrap()
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        let now = unix_time_ms().unwrap();
        let reservation = store.reserve(now).unwrap();
        let record = store
            .activate(reservation.resource_id, reservation.revision, now)
            .unwrap();
        let package = build_single_file_credential_package(&SingleFileCredentialPackageRequest {
            resource_id: record.resource_id,
            display_name,
            primary_entry: primary_entry.into(),
            media_type: "text/plain".into(),
            size_bytes: note.len() as u64,
            modified_at_unix_ms: Some(modified_at_unix_ms),
            now_unix_ms: now,
        })
        .unwrap();
        let credential = ResourceManagerCredentialAcquirer::new()
            .persist_single_file_managed(&package_root, &package)
            .unwrap();
        let source = read_manager_resource_at_credential_path(&package_root.join(credential), now)
            .expect("managed import file projection");
        assert_eq!(source.script_facts.boundary_kind, ResourceBoundaryKind::SingleFile);
        assert_eq!(source.script_facts.primary_entry_ref, primary_entry);
        assert!(source.items.is_empty());
        assert_eq!(source.record_revision, 1);

        let worker = format!("resource-index-worker-0-{}", random_hex(16).unwrap());
        let scope = ResourceManagerScanScope {
            scan_scope_id: "resource-catalog".into(),
            root_display_name: "Synthetic resources".into(),
            activated_at_unix_ms: now,
            generation: 1,
        };
        store
            .save_catalog_location_inventory(owner, 0, &scope, std::slice::from_ref(&source), now)
            .unwrap();
        let mut resource = normalize_manager_credential_for_index(&source, now).unwrap();
        resource.record_revision += 1;
        resource.status = ResourceManagerIndexStatus::WaitingForChannel;
        resource.index_execution = yichen_contracts::ResourceManagerIndexExecution {
            last_feedback_code: Some("resource.index_waiting_for_channel".into()),
            ..Default::default()
        };
        let batch = ResourceManagerIndexBatch {
            batch_id: format!("resource-index-{}", random_hex(16).unwrap()),
            prompt: String::new(),
            engine_selector: ResourceIndexBatchEngineSelector::Stage1DirectV1,
            stage1_direct_prompt_catalog: Some(default_resource_stage1_direct_prompt_catalog()),
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            stage_workflow: None,
            fact_review_rerun: None,
            stage1_direct_target_plan: None,
            fact_reindex_entries: Vec::new(),
            scheme_revision: 1,
            default_max_output_tokens: yichen_contracts::RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
            custom_fields: Vec::new(),
            prompt_catalog: None,
            pipeline_snapshot: None,
            execution_snapshot: ResourceIndexExecutionSnapshot::workbench_managed(),
            resolved_llm_route: None,
            force: false,
            stage1_structure_only: true,
            status: ResourceManagerIndexRunStatus::WaitingForChannel,
            resource_count: 1,
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
        };
        let run = ResourceManagerIndexRun {
            run_id: format!("resource-index-run-{}", random_hex(16).unwrap()),
            batch_id: batch.batch_id.clone(),
            entry_id: resource.entry_id.clone(),
            expected_revision: source.record_revision,
            status: ResourceManagerIndexRunStatus::WaitingForChannel,
            error_code: None,
            llm_invocation: None,
            stage1_direct_target_plan: None,
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
        };
        store
            .stage_index_batches(StageIndexBatchesRequest {
                owner_id: owner,
                runtime_session_id: &runtime_id,
                expected_generation: scope.generation,
                next_scope: &ResourceManagerScanScope {
                    generation: scope.generation + 1,
                    ..scope
                },
                resources: &[resource],
                batches: std::slice::from_ref(&batch),
                runs: std::slice::from_ref(&run),
                expected_binding: None,
                now_unix_ms: now,
            })
            .expect("transactional structure admission with a durable head");

        let lane = Arc::new(store.worker_lane());
        let now = unix_time_ms().unwrap();
        let lease = lease_deadline(now).unwrap();
        assert!(lane.recoverable_structure_index_run(owner, &runtime_id, &worker, now, lease)
            .unwrap().is_none());
        let ready = lane.next_ready_structure_index_batch(owner, &runtime_id, now)
            .unwrap().expect("first schedule pass sees staged batch");
        assert_eq!(ready.batch_id, batch.batch_id);
        let claim = lane.claim_next_structure_index_run_in_batch(
            owner, &runtime_id, &worker, &ready.batch_id, now, lease,
        ).unwrap().expect("worker claims first structure run");
        assert_eq!(claim.run.run_id, run.run_id);
        assert_eq!(claim.run.status, ResourceManagerIndexRunStatus::Running);
        assert_eq!(claim.batch.status, ResourceManagerIndexRunStatus::Running);
        assert_eq!(claim.resource.record_revision, 3);
        let lookup = stage1_direct_lookup_for_claim(&claim);
        assert!(matches!(
            ensure_stage1_direct_session_for_claim(&lane, &claim, now).unwrap(),
            Stage1DirectSessionEnsureDisposition::Ready
        ));
        let request = ResourceStage1DirectRuntimeRequest {
            owner_id: owner.into(),
            workspace_id: workspace_id.into(),
            batch_id: claim.batch.batch_id.clone(),
            parent_run_id: run.run_id.clone(),
            resource_id: claim.resource.resource_id,
            generation: claim.resource.record_revision,
            runtime_session_id: runtime_id,
            parent_worker_id: worker.clone(),
            stage1_started_at_unix_ms: claim.stage1_started_at_unix_ms.unwrap(),
            task_timeout_seconds: 0,
            package_root: PathBuf::from(&claim.resource.absolute_folder_path),
            ignored_root_entry_names: vec![claim.resource.credential_file_name.clone()],
            stage1_structure_only: true,
            force_structure_rebuild: false,
        };
        let runtime = manager
            .stage1_direct_runtime(owner, &request.runtime_session_id, &lane, workbench.runtime_bridge())
            .unwrap();
        let snapshot = || lane.load_stage1_direct_runtime_snapshot_for_index_run(lookup)
            .unwrap().expect("worker claim resolves to its durable child");
        let queued = snapshot();
        assert_eq!(queued.session.status, ResourceStage1SessionStatus::Queued);
        assert_eq!(queued.parent_control_state, ResourceManagerIndexControlState::Active);
        assert!(queued.bindings.is_empty());
        if let Some(prewarmed) = prewarmed.as_ref() {
            let old = startup_store
                .load_stage1_direct_runtime_snapshot_for_index_run(lookup)
                .unwrap()
                .expect("both connections see the current durable child");
            assert_eq!(old.session, queued.session);
            assert!(!old.parent_accepts_new_work);
            // The new projection must not create a second dispatch gate.
            let gate = prewarmed.hold_gate_for_test(&request);
            assert_eq!(runtime.run_once(&request, &identity), Ok(ResourceStage1DirectRuntimeOutcome::Deferred));
            assert_eq!(snapshot().session, queued.session);
            drop(gate);
        }
        let first = runtime.run_once(&request, &identity);
        let started = snapshot();
        eprintln!(
            "structure generation={} first={first:?} parent_accepts={} child={:?}:{}",
            started.session.generation, queued.parent_accepts_new_work,
            started.session.status, started.session.state_revision,
        );
        let next_pass = || {
            consume_resource_index_once(
                &Arc::new(store.worker_lane()), &workbench, &identity, &manager, owner,
                &worker, &crate::ipc::fresh_trace().unwrap(),
            )
        };
        assert!(queued.parent_accepts_new_work);
        assert_eq!(first, Ok(ResourceStage1DirectRuntimeOutcome::Advanced));
        assert_eq!(started.session.status, ResourceStage1SessionStatus::Running);
        assert_eq!(started.session.state_revision, queued.session.state_revision + 1);
        assert!(started.bindings.is_empty());

        let second = next_pass();
        let prepared = snapshot();
        let diagnostic = store.load_stage1_direct_parent_runtime_diagnostic(
            owner, workspace_id, &batch.batch_id, &run.run_id,
        ).unwrap().unwrap();
        let phase = diagnostic.structure_task.map(|task| task.phase);
        eprintln!("structure second phase={phase:?} binding_count={}", prepared.bindings.len());
        assert!(matches!(second.unwrap(), ResourceIndexConsumerOutcome::Advanced));
        assert_eq!(prepared.session.session_id, queued.session.session_id);
        assert_eq!(prepared.session.generation, 3);
        assert_eq!(diagnostic.parent_run_status, ResourceManagerIndexRunStatus::Running);
        assert_eq!(diagnostic.parent_attempt_count, 1);
        assert_eq!(phase, Some(ResourceStructureTaskPhase::Prepared));
        let [binding] = prepared.bindings.as_slice() else {
            panic!("expected exactly one durable structure binding");
        };
        assert_eq!(binding.stage, ResourceStage1RunBindingStage::Boundary);
        assert_eq!(binding.state, ResourceStage1RunBindingState::Prepared);
        let task = lane.load_resource_structure_task(owner, &binding.public_run_id)
            .unwrap().expect("binding has exactly one durable task");
        assert_eq!(task.binding_id, binding.binding_id);
        assert_eq!(task.workspace_id, workspace_id);
        assert!(!task.submit_started);
        assert!(task.execution_ref.is_none());

        manager.clear().unwrap();
        assert!(matches!(
            manager.stage1_direct_runtime(owner, &request.runtime_session_id, &lane, workbench.runtime_bridge()),
            Err("resource.index_session_interrupted")
        ));
        drop(runtime);
        drop(prewarmed);
        drop(manager);
        drop(lane);
        drop(store);
        drop(startup_store);
        cluster.stop(yichen_runtime::StopReason::ApplicationShutdown).unwrap();
    }

    #[test]
    fn standard_consumer_accepts_only_stage1_review_ready() {
        assert!(matches!(
            finish_standard_index_execution(DirectIndexExecutionCompletion::Stage1ReviewReady),
            Ok(ResourceIndexConsumerOutcome::Completed)
        ));
        let leaked =
            finish_standard_index_execution(DirectIndexExecutionCompletion::ReviewRefillFacts {
                snapshot: ResourceIndexFactSnapshot::default(),
                receipt: ResourceIndexFactsReceipt::default(),
            });
        let error = match leaked {
            Err(error) => error,
            Ok(_) => panic!("review-refill completion belongs only to the review worker"),
        };
        assert_eq!(error, "resource.index_review_refill_completion_leaked");
    }

    #[test]
    fn recoverable_run_dispatches_only_active_intentional_yields_to_execution() {
        assert_eq!(
            recoverable_index_run_disposition(
                ResourceManagerRecoverableIndexRunOrigin::IntentionalYield,
                ResourceManagerIndexControlState::Active,
            ),
            RecoverableIndexRunDisposition::Execute
        );
        for (origin, state) in [
            (
                ResourceManagerRecoverableIndexRunOrigin::InterruptedLease,
                ResourceManagerIndexControlState::Active,
            ),
            (
                ResourceManagerRecoverableIndexRunOrigin::IntentionalYield,
                ResourceManagerIndexControlState::PauseRequested,
            ),
            (
                ResourceManagerRecoverableIndexRunOrigin::InterruptedLease,
                ResourceManagerIndexControlState::PauseRequested,
            ),
        ] {
            assert_eq!(
                recoverable_index_run_disposition(origin, state),
                RecoverableIndexRunDisposition::Reconcile
            );
        }
    }

    #[test]
    fn direct_pre_session_control_uses_legacy_checkpoint_only_before_a_child_exists() {
        assert_eq!(
            stage1_direct_pre_session_control_disposition(
                false,
                ResourceManagerIndexControlState::Active,
            ),
            Stage1DirectPreSessionControlDisposition::Proceed
        );
        for state in [
            ResourceManagerIndexControlState::PauseRequested,
            ResourceManagerIndexControlState::CancelRequested,
        ] {
            assert_eq!(
                stage1_direct_pre_session_control_disposition(false, state),
                Stage1DirectPreSessionControlDisposition::CheckpointLegacyParent,
                "a requested parent control before session creation must close the parent claim"
            );
            assert_eq!(
                stage1_direct_pre_session_control_disposition(true, state),
                Stage1DirectPreSessionControlDisposition::Proceed,
                "an existing direct child keeps ownership of its own control transition"
            );
        }
        for state in [
            ResourceManagerIndexControlState::Paused,
            ResourceManagerIndexControlState::Cancelled,
            ResourceManagerIndexControlState::Committing,
        ] {
            assert_eq!(
                stage1_direct_pre_session_control_disposition(false, state),
                Stage1DirectPreSessionControlDisposition::AwaitParentControl
            );
        }
    }

    #[test]
    fn nonempty_formal_structure_skips_boundary_admission() {
        assert!(stage1_direct_requires_boundary(0));
        assert!(!stage1_direct_requires_boundary(1));
        assert!(!stage1_direct_requires_boundary(10_000));
    }

    #[test]
    fn direct_target_plan_narrows_fact_targets_inside_one_formal_package() {
        let item = |item_id: &str| ResourceManagerResourceItem {
            item_id: item_id.to_owned(),
            source_labels: vec![format!("{item_id}.pdf")],
            boundary_kind: Some(ResourceBoundaryKind::SingleFile),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: format!("{item_id}.pdf"),
                role: "resource_boundary".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 1,
                modified_at_unix_ms: None,
                inspected_at_unix_ms: 1,
                detected_formats: vec!["pdf".to_owned()],
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Complete,
                lightweight_technical: None,
            },
            llm_semantics: ResourceManagerItemLlmSemantics::default(),
            knowledge_indexed: false,
            information_indexed: false,
        };
        let mut resource = claim().resource;
        resource.credential_revision = 11;
        resource.index_document_revision = Some(7);
        resource.items = vec![item("item-a"), item("item-b")];
        resource.item_count = 2;
        let mut plan = ResourceManagerStage1DirectTargetPlan {
            source_document_revision: 7,
            source_credential_revision: 11,
            source_projection_sha256: "a".repeat(64),
            target_item_ids: vec!["item-b".to_owned()],
        };

        assert_eq!(
            stage1_direct_target_item_ids(&resource, None).expect("normal package targets all"),
            ["item-a", "item-b"]
        );
        assert_eq!(
            stage1_direct_target_item_ids(&resource, Some(&plan))
                .expect("one placeholder may be selected directly"),
            ["item-b"]
        );

        plan.target_item_ids = vec!["item-c".to_owned()];
        assert_eq!(
            stage1_direct_target_item_ids(&resource, Some(&plan)),
            Err("resource.stage1_direct_target_plan_stale")
        );
        plan.target_item_ids = vec!["item-b".to_owned()];
        plan.source_credential_revision += 1;
        assert_eq!(
            stage1_direct_target_item_ids(&resource, Some(&plan)),
            Err("resource.stage1_direct_target_plan_stale")
        );
    }

    #[test]
    fn stage1_watchdog_never_reenters_pre_session_scanning_after_deadline() {
        assert!(
            !stage1_outer_watchdog_runs_child(Stage1PreSessionTimeoutDisposition::ParentFailed),
            "a claimed parent without a child must close directly with the timeout code"
        );
        assert!(
            stage1_outer_watchdog_runs_child(Stage1PreSessionTimeoutDisposition::ExistingSession),
            "only a durable child may enter the direct runtime expiration path"
        );
    }

    #[test]
    fn direct_pre_session_terminal_errors_do_not_retry_forever() {
        for code in [
            "resource.stage1.roster.invalid",
            "resource.stage1.roster.index_document_invalid",
            "resource.stage1.roster.published_section_corrupt",
            "resource.stage1_direct_claim_invalid",
            "resource.stage1_direct_pipeline_snapshot_missing",
            "resource.stage1_direct_session_invalid",
            "resource.stage1_direct_start_missing",
            "resource.stage1_direct_target_plan_stale",
            "resource.stage1_direct_parent_control_invalid",
            "resource.stage1_direct_identity_invalid",
            "resource.stage1_direct_boundary_scan_failed",
            "resource.stage1_direct_session_create_rejected",
        ] {
            assert!(stage1_direct_pre_session_error_is_terminal(code), "{code}");
        }
        for code in [
            "resource.stage1.roster.credential_unavailable",
            "resource.stage1_direct_session_load_failed",
            "resource.stage1_direct_session_create_failed",
        ] {
            assert!(!stage1_direct_pre_session_error_is_terminal(code), "{code}");
        }
    }

    #[derive(Clone, Copy)]
    enum MockMode {
        DynamicSuccess,
        BoundaryReview,
        BoundaryItemThenInvalidFacts,
        BoundaryItemThenPendingOnceFacts,
        BoundaryItemThenPollFailedFacts,
        BoundaryItemThenFinalOutputMissingFacts,
        BoundaryItemThenFinalOutputMissingOnceFacts,
        BoundaryItemThenAcceptedNotFoundFacts,
        BoundaryItemThenInvalidPollFacts,
        BoundaryItemThenMissingOutputFacts,
        BoundaryItemThenCancelledFacts,
        InvalidOutput,
        PollFailure,
        AlwaysPending,
        SemanticPollFailsOnce,
        SemanticPendingOnce,
        SemanticNotFoundOnce,
        PollFailedAutomatic,
        PollFailedNever,
        FirstSubmitQueueFull,
        SemanticQueueFullAfterEvidence,
        EvidenceSubmitNonRetryable,
        SemanticSubmitNonRetryable,
        AmbiguousEvidenceThenSemanticQueueFull,
        AmbiguousEvidenceThenRecovers,
        AmbiguousEvidenceThenLost,
        EvidenceNotFoundAfterAcceptance,
        SubmitUnavailable,
    }

    struct MockLlm {
        mode: MockMode,
        outputs: Mutex<BTreeMap<String, Value>>,
        resolve_calls: Mutex<Vec<LlmToolboxRouteRequest>>,
        submitted: Mutex<Vec<LlmToolboxSubmitRequest>>,
        submit_calls: Mutex<Vec<LlmToolboxSubmitRequest>>,
        cancel_calls: Mutex<Vec<LlmToolboxJobRef>>,
        release_calls: Mutex<Vec<LlmToolboxReleaseSessionRequest>>,
        release_failures_remaining: Mutex<u8>,
        web_search_calls: Mutex<Vec<LlmWebSearchRequest>>,
        semantic_poll_failures_remaining: Mutex<u8>,
    }

    impl MockLlm {
        fn new(mode: MockMode) -> Self {
            Self {
                mode,
                outputs: Mutex::new(BTreeMap::new()),
                resolve_calls: Mutex::new(Vec::new()),
                submitted: Mutex::new(Vec::new()),
                submit_calls: Mutex::new(Vec::new()),
                cancel_calls: Mutex::new(Vec::new()),
                release_calls: Mutex::new(Vec::new()),
                release_failures_remaining: Mutex::new(0),
                web_search_calls: Mutex::new(Vec::new()),
                semantic_poll_failures_remaining: Mutex::new(1),
            }
        }
    }

    #[derive(Default)]
    struct MemoryInvocationLedger {
        current: Option<ResourceManagerIndexLlmInvocation>,
        classification_confirmation_waits: Vec<ResourceIndexPipelineRunCheckpoint>,
        pending_reviews: Vec<ResourceIndexPendingReviewPayload>,
        fail_after_review_enqueue: bool,
        bounded_staged_calls: bool,
        requested_control: Option<ResourceManagerIndexControlState>,
        committed_control: Option<ResourceManagerIndexControlState>,
        fail_mark_accepted_after_cancel_fence: Option<Arc<AtomicBool>>,
    }

    impl DirectIndexInvocationLedger for MemoryInvocationLedger {
        fn current(&self) -> Option<ResourceManagerIndexLlmInvocation> {
            self.current.clone()
        }

        fn prepare(
            &mut self,
            request: &LlmToolboxSubmitRequest,
            previous_started_steps: u32,
            generation_started_at_unix_ms: u64,
            context: &Value,
            now_unix_ms: u64,
        ) -> Result<(), DirectIndexExecutionError> {
            let generation = decode_resource_staged_execution_envelope(context)
                .ok()
                .map(|envelope| envelope.binding.attempt_generation)
                .or_else(|| decode_review_refill_v4_checkpoint(context).ok().map(|_| 1))
                .or_else(|| {
                    request
                        .step_id
                        .strip_prefix("attempt-")
                        .and_then(|value| value.split_once('-'))
                        .and_then(|(value, _)| value.parse::<u32>().ok())
                })
                .ok_or_else(checkpoint_error)?;
            let previous_step_ids = match &self.current {
                Some(current)
                    if current.generation == generation
                        && current.phase == ResourceManagerIndexLlmInvocationPhase::Prepared
                        && current.request == *request
                        && current.previous_started_steps == previous_started_steps
                        && current.generation_started_at_unix_ms
                            == generation_started_at_unix_ms
                        && current.context == *context =>
                {
                    return Ok(());
                }
                Some(current)
                    if current.generation == generation
                        && current.phase == ResourceManagerIndexLlmInvocationPhase::Accepted
                        && generation_started_at_unix_ms
                            == current.generation_started_at_unix_ms
                        && current.request.step_id != request.step_id
                        && !current.previous_step_ids.contains(&request.step_id) =>
                {
                    if !self.bounded_staged_calls {
                        if previous_started_steps
                            != current.previous_started_steps.saturating_add(1)
                        {
                            return Err(checkpoint_error());
                        }
                        let mut step_ids = current.previous_step_ids.clone();
                        step_ids.push(current.request.step_id.clone());
                        step_ids
                    } else if resource_index_logical_llm_step_id(&current.request.step_id)
                        != resource_index_logical_llm_step_id(&request.step_id)
                    {
                        if previous_started_steps != 0 {
                            return Err(checkpoint_error());
                        }
                        Vec::new()
                    } else {
                        let effective_previous =
                            resource_index_effective_logical_llm_previous_started_steps(
                                &current.request.step_id,
                                current.previous_started_steps,
                            );
                        if previous_started_steps != effective_previous.saturating_add(1)
                            || previous_started_steps >= RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS
                        {
                            return Err(checkpoint_error());
                        }
                        let mut step_ids = resource_index_effective_logical_llm_previous_step_ids(
                            &current.request.step_id,
                            current.previous_started_steps,
                            &current.previous_step_ids,
                        );
                        step_ids.push(current.request.step_id.clone());
                        step_ids
                    }
                }
                None if previous_started_steps == 0 => Vec::new(),
                _ => return Err(checkpoint_error()),
            };
            self.current = Some(ResourceManagerIndexLlmInvocation {
                generation,
                phase: ResourceManagerIndexLlmInvocationPhase::Prepared,
                request: request.clone(),
                llm_task_id: None,
                previous_started_steps,
                previous_step_ids,
                terminal_error_code: None,
                generation_started_at_unix_ms,
                prepared_at_unix_ms: now_unix_ms,
                context: context.clone(),
            });
            Ok(())
        }

        fn mark_submitting(&mut self, _now_unix_ms: u64) -> Result<(), DirectIndexExecutionError> {
            let invocation = self.current.as_mut().ok_or_else(checkpoint_error)?;
            match invocation.phase {
                ResourceManagerIndexLlmInvocationPhase::Prepared => {
                    invocation.phase = ResourceManagerIndexLlmInvocationPhase::Submitting;
                    Ok(())
                }
                ResourceManagerIndexLlmInvocationPhase::Submitting => Ok(()),
                ResourceManagerIndexLlmInvocationPhase::Accepted
                | ResourceManagerIndexLlmInvocationPhase::TerminalFailed => Err(checkpoint_error()),
            }
        }

        fn mark_accepted(
            &mut self,
            submission: &LlmToolboxSubmission,
            _now_unix_ms: u64,
        ) -> Result<(), DirectIndexExecutionError> {
            if self
                .fail_mark_accepted_after_cancel_fence
                .as_ref()
                .is_some_and(|fence| fence.load(Ordering::Acquire))
            {
                return Err(checkpoint_error());
            }
            let invocation = self.current.as_mut().ok_or_else(checkpoint_error)?;
            if submission.job_id != invocation.request.job_id
                || submission.step_id != invocation.request.step_id
                || submission.resolved_route.channel_id
                    != invocation.request.channel_id.as_deref().unwrap_or_default()
                || submission.resolved_route.model_id
                    != invocation.request.model_id.as_deref().unwrap_or_default()
                || submission.resolved_route.definition_fingerprint
                    != invocation
                        .request
                        .definition_fingerprint
                        .as_deref()
                        .unwrap_or_default()
            {
                return Err(checkpoint_error());
            }
            match invocation.phase {
                ResourceManagerIndexLlmInvocationPhase::Submitting => {
                    invocation.phase = ResourceManagerIndexLlmInvocationPhase::Accepted;
                    invocation.llm_task_id = Some(submission.llm_task_id.clone());
                    Ok(())
                }
                ResourceManagerIndexLlmInvocationPhase::Accepted
                    if invocation.llm_task_id.as_deref()
                        == Some(submission.llm_task_id.as_str()) =>
                {
                    Ok(())
                }
                _ => Err(checkpoint_error()),
            }
        }

        fn mark_observed(&mut self, _now_unix_ms: u64) -> Result<(), DirectIndexExecutionError> {
            let invocation = self.current.as_mut().ok_or_else(checkpoint_error)?;
            match invocation.phase {
                ResourceManagerIndexLlmInvocationPhase::Submitting => {
                    invocation.phase = ResourceManagerIndexLlmInvocationPhase::Accepted;
                    invocation.llm_task_id = None;
                    Ok(())
                }
                ResourceManagerIndexLlmInvocationPhase::Accepted => Ok(()),
                ResourceManagerIndexLlmInvocationPhase::Prepared
                | ResourceManagerIndexLlmInvocationPhase::TerminalFailed => Err(checkpoint_error()),
            }
        }

        fn mark_terminal_failed(
            &mut self,
            error_code: &str,
            _now_unix_ms: u64,
        ) -> Result<(), DirectIndexExecutionError> {
            let invocation = self.current.as_mut().ok_or_else(checkpoint_error)?;
            match invocation.phase {
                ResourceManagerIndexLlmInvocationPhase::Submitting
                | ResourceManagerIndexLlmInvocationPhase::Accepted => {
                    invocation.phase = ResourceManagerIndexLlmInvocationPhase::TerminalFailed;
                    invocation.terminal_error_code = Some(error_code.to_owned());
                    Ok(())
                }
                ResourceManagerIndexLlmInvocationPhase::TerminalFailed
                    if invocation.terminal_error_code.as_deref() == Some(error_code) =>
                {
                    Ok(())
                }
                _ => Err(checkpoint_error()),
            }
        }

        fn reset_prepared(&mut self, _now_unix_ms: u64) -> Result<(), DirectIndexExecutionError> {
            let invocation = self.current.as_mut().ok_or_else(checkpoint_error)?;
            match invocation.phase {
                ResourceManagerIndexLlmInvocationPhase::Submitting => {
                    invocation.phase = ResourceManagerIndexLlmInvocationPhase::Prepared;
                    invocation.llm_task_id = None;
                    Ok(())
                }
                ResourceManagerIndexLlmInvocationPhase::Prepared => Ok(()),
                ResourceManagerIndexLlmInvocationPhase::Accepted => Err(checkpoint_error()),
                ResourceManagerIndexLlmInvocationPhase::TerminalFailed => Err(checkpoint_error()),
            }
        }

        fn checkpoint_parsed_classification(
            &mut self,
            checkpoint: &ResourceIndexPipelineRunCheckpoint,
            _now_unix_ms: u64,
        ) -> Result<(), DirectIndexExecutionError> {
            let invocation = self.current.as_mut().ok_or_else(checkpoint_error)?;
            if invocation.phase != ResourceManagerIndexLlmInvocationPhase::Accepted {
                return Err(checkpoint_error());
            }
            invocation.context =
                serde_json::to_value(checkpoint).map_err(|_| checkpoint_error())?;
            Ok(())
        }

        fn checkpoint_accepted_context(
            &mut self,
            expected_context: &Value,
            next_context: &Value,
            _now_unix_ms: u64,
        ) -> Result<(), DirectIndexExecutionError> {
            let invocation = self.current.as_mut().ok_or_else(checkpoint_error)?;
            if invocation.phase != ResourceManagerIndexLlmInvocationPhase::Accepted
                || invocation.context != *expected_context
            {
                return Err(checkpoint_error());
            }
            if decode_resource_staged_execution_envelope(expected_context).is_ok() {
                yichen_resource::staged_execution_envelope::
                    validate_resource_staged_execution_value_transition(
                        expected_context,
                        next_context,
                    )
                    .map_err(|_| checkpoint_error())?;
            } else if let (Ok(previous), Ok(next)) = (
                decode_review_refill_v4_checkpoint(expected_context),
                decode_review_refill_v4_checkpoint(next_context),
            ) {
                previous.validate().map_err(|_| checkpoint_error())?;
                next.validate().map_err(|_| checkpoint_error())?;
                if next.state_revision
                    != previous
                        .state_revision
                        .checked_add(1)
                        .ok_or_else(checkpoint_error)?
                    || next.start != previous.start
                {
                    return Err(checkpoint_error());
                }
            } else {
                ResourceStagedIndexCheckpoint::decode(expected_context)
                    .map_err(|_| checkpoint_error())?;
                ResourceStagedIndexCheckpoint::decode(next_context)
                    .map_err(|_| checkpoint_error())?;
            }
            invocation.context = next_context.clone();
            Ok(())
        }

        fn rotate_completed_v3_invocation(
            &mut self,
            expected_context: &Value,
            request: &LlmToolboxSubmitRequest,
            next_context: &Value,
            now_unix_ms: u64,
        ) -> Result<(), DirectIndexExecutionError> {
            let current = self.current.as_ref().ok_or_else(checkpoint_error)?;
            let already_prepared = current.phase
                == ResourceManagerIndexLlmInvocationPhase::Prepared
                && current.request == *request
                && current.context == *next_context;
            if !already_prepared
                && (current.phase != ResourceManagerIndexLlmInvocationPhase::Accepted
                    || current.context != *expected_context)
            {
                return Err(checkpoint_error());
            }
            if decode_resource_staged_execution_envelope(expected_context).is_ok() {
                yichen_resource::staged_execution_envelope::
                    validate_resource_staged_execution_value_transition(
                        expected_context,
                        next_context,
                    )
                    .map_err(|_| checkpoint_error())?;
            } else if let Ok(checkpoint) = decode_review_refill_v4_checkpoint(expected_context) {
                if next_context != expected_context {
                    return Err(checkpoint_error());
                }
                if !already_prepared {
                    checkpoint
                        .validate_persisted_invocation_request(&current.request)
                        .map_err(|_| checkpoint_error())?;
                }
                match checkpoint.next_action().map_err(|_| checkpoint_error())? {
                    Some(ResourceFactResearchV4Action::SubmitLlm {
                        request: expected, ..
                    }) if expected == *request
                        && (already_prepared || current.request.step_id != request.step_id) => {}
                    _ => return Err(checkpoint_error()),
                }
            } else {
                let checkpoint = ResourceStagedIndexCheckpoint::decode(expected_context)
                    .map_err(|_| checkpoint_error())?;
                if !already_prepared {
                    checkpoint
                        .validate_persisted_invocation_request(&current.request)
                        .map_err(|_| checkpoint_error())?;
                }
                match checkpoint
                    .next_action()
                    .map_err(|_| checkpoint_error())?
                {
                    ResourceStagedIndexAction::SubmitLlm {
                        request: expected, ..
                    } if expected == *request
                        && next_context == expected_context
                        && (already_prepared || current.request.step_id != request.step_id) => {}
                    ResourceStagedIndexAction::BeginClassificationPipelines { .. }
                        if yichen_resource::inspect_resource_index_pipeline_checkpoint_header(
                            next_context,
                        )
                        .is_ok_and(|header| {
                            header.checkpoint_engine
                                == yichen_resource::ResourceIndexPipelineCheckpointEngine::LegacyMonolithV2
                        }) => {}
                    _ => return Err(checkpoint_error()),
                }
            }
            if already_prepared {
                return Ok(());
            }
            let generation = current.generation;
            let generation_started_at_unix_ms = current.generation_started_at_unix_ms;
            let (previous_started_steps, previous_step_ids) =
                if resource_index_logical_llm_step_id(&current.request.step_id)
                    == resource_index_logical_llm_step_id(&request.step_id)
                {
                    let effective_previous =
                        resource_index_effective_logical_llm_previous_started_steps(
                            &current.request.step_id,
                            current.previous_started_steps,
                        );
                    let previous_started_steps = effective_previous.saturating_add(1);
                    if previous_started_steps >= RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS {
                        return Err(checkpoint_error());
                    }
                    let mut previous_step_ids =
                        resource_index_effective_logical_llm_previous_step_ids(
                            &current.request.step_id,
                            current.previous_started_steps,
                            &current.previous_step_ids,
                        );
                    previous_step_ids.push(current.request.step_id.clone());
                    (previous_started_steps, previous_step_ids)
                } else {
                    (0, Vec::new())
                };
            self.current = Some(ResourceManagerIndexLlmInvocation {
                generation,
                phase: ResourceManagerIndexLlmInvocationPhase::Prepared,
                request: request.clone(),
                llm_task_id: None,
                previous_started_steps,
                previous_step_ids,
                terminal_error_code: None,
                generation_started_at_unix_ms,
                prepared_at_unix_ms: now_unix_ms,
                context: next_context.clone(),
            });
            Ok(())
        }

        fn enqueue_pending_review_unit_and_advance(
            &mut self,
            expected_context: &Value,
            next_context: &Value,
            payload: &ResourceIndexPendingReviewPayload,
            now_unix_ms: u64,
        ) -> Result<PendingReviewAdvance, DirectIndexExecutionError> {
            let current = self.current.as_ref().ok_or_else(checkpoint_error)?;
            if current.phase != ResourceManagerIndexLlmInvocationPhase::Accepted
                || current.context != *expected_context
            {
                return Err(checkpoint_error());
            }
            payload.validate().map_err(|_| checkpoint_error())?;
            yichen_resource::staged_execution_envelope::
                validate_resource_staged_execution_value_transition(
                    expected_context,
                    next_context,
                )
                .map_err(|_| checkpoint_error())?;
            let next = decode_resource_staged_execution_envelope(next_context)
                .map_err(|_| checkpoint_error())?;
            self.pending_reviews.push(payload.clone());
            match &next.phase {
                ResourceStagedExecutionPhase::FactUnits { checkpoint, .. } => {
                    let request = match checkpoint.next_action().map_err(|_| checkpoint_error())? {
                        ResourceStagedIndexAction::SubmitLlm { request, .. } => request,
                        _ => return Err(checkpoint_error()),
                    };
                    self.current = Some(ResourceManagerIndexLlmInvocation {
                        generation: current.generation,
                        phase: ResourceManagerIndexLlmInvocationPhase::Prepared,
                        request,
                        llm_task_id: None,
                        previous_started_steps: 0,
                        previous_step_ids: Vec::new(),
                        terminal_error_code: None,
                        generation_started_at_unix_ms: current.generation_started_at_unix_ms,
                        prepared_at_unix_ms: now_unix_ms,
                        context: next_context.clone(),
                    });
                    if self.fail_after_review_enqueue {
                        self.fail_after_review_enqueue = false;
                        return Err(llm_execution_error(
                            "resource.index_test_interrupted_after_review_enqueue".to_owned(),
                            DirectIndexErrorDisposition::ResumeCurrentInvocation,
                        ));
                    }
                    Ok(PendingReviewAdvance::NextUnit)
                }
                ResourceStagedExecutionPhase::FactUnitsV4 { .. } => {
                    let request = yichen_resource::staged_execution_envelope::
                        next_resource_staged_fact_research_request(&next)
                        .map_err(|_| checkpoint_error())?;
                    self.current = Some(ResourceManagerIndexLlmInvocation {
                        generation: current.generation,
                        phase: ResourceManagerIndexLlmInvocationPhase::Prepared,
                        request,
                        llm_task_id: None,
                        previous_started_steps: 0,
                        previous_step_ids: Vec::new(),
                        terminal_error_code: None,
                        generation_started_at_unix_ms: current.generation_started_at_unix_ms,
                        prepared_at_unix_ms: now_unix_ms,
                        context: next_context.clone(),
                    });
                    if self.fail_after_review_enqueue {
                        self.fail_after_review_enqueue = false;
                        return Err(llm_execution_error(
                            "resource.index_test_interrupted_after_review_enqueue".to_owned(),
                            DirectIndexErrorDisposition::ResumeCurrentInvocation,
                        ));
                    }
                    Ok(PendingReviewAdvance::NextUnit)
                }
                ResourceStagedExecutionPhase::BoundaryReviewReady { .. }
                | ResourceStagedExecutionPhase::ReviewReady { .. } => {
                    self.current = None;
                    if self.fail_after_review_enqueue {
                        self.fail_after_review_enqueue = false;
                        return Err(llm_execution_error(
                            "resource.index_test_interrupted_after_review_enqueue".to_owned(),
                            DirectIndexErrorDisposition::ResumeCurrentInvocation,
                        ));
                    }
                    Ok(PendingReviewAdvance::ReviewReady)
                }
                _ => Err(checkpoint_error()),
            }
        }

        fn wait_for_classification_confirmation(
            &mut self,
            checkpoint: &ResourceIndexPipelineRunCheckpoint,
            _now_unix_ms: u64,
        ) -> Result<(), DirectIndexExecutionError> {
            let invocation = self.current.as_mut().ok_or_else(checkpoint_error)?;
            if invocation.phase != ResourceManagerIndexLlmInvocationPhase::Accepted {
                return Err(checkpoint_error());
            }
            invocation.context =
                serde_json::to_value(checkpoint).map_err(|_| checkpoint_error())?;
            self.classification_confirmation_waits
                .push(checkpoint.clone());
            Ok(())
        }

        fn checkpoint_control(
            &mut self,
            _now_unix_ms: u64,
        ) -> Result<ResourceManagerIndexControlState, DirectIndexExecutionError> {
            Ok(self
                .requested_control
                .unwrap_or(ResourceManagerIndexControlState::Active))
        }

        fn commit_control(
            &mut self,
            _now_unix_ms: u64,
        ) -> Result<ResourceManagerIndexControlState, DirectIndexExecutionError> {
            let committed = match self.requested_control {
                Some(ResourceManagerIndexControlState::PauseRequested) => {
                    ResourceManagerIndexControlState::Paused
                }
                Some(ResourceManagerIndexControlState::CancelRequested) => {
                    ResourceManagerIndexControlState::Cancelled
                }
                _ => return Err(checkpoint_error()),
            };
            self.requested_control = Some(committed);
            self.committed_control = Some(committed);
            Ok(committed)
        }

        fn report_progress(
            &mut self,
            _stage_id: &str,
            _stage_label: &str,
            _total_steps: u32,
            _completed_steps: u32,
            _waiting_reason: Option<&str>,
            _feedback_code: Option<&str>,
            _exact_error_path: Option<&str>,
            _now_unix_ms: u64,
        ) -> Result<(), DirectIndexExecutionError> {
            Ok(())
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_direct_index<T>(
        llm: &T,
        trace: &TraceContext,
        claim: &ResourceManagerIndexClaim,
        route: &TemporaryDirectIndexRoute,
        policy: &DirectIndexExecutionPolicy,
        now_unix_ms: u64,
        control: &mut dyn FnMut() -> Result<(), DirectIndexExecutionError>,
    ) -> Result<PreparedDirectIndex, DirectIndexExecutionError>
    where
        T: DirectIndexLlmPort + ExternalEvidenceSearchPort,
    {
        let mut ledger = MemoryInvocationLedger::default();
        super::execute_direct_index(
            llm,
            trace,
            claim,
            route,
            policy,
            now_unix_ms,
            control,
            &mut ledger,
        )
    }

    impl DirectIndexLlmPort for MockLlm {
        fn resolve_route(
            &self,
            _trace: &TraceContext,
            request: &LlmToolboxRouteRequest,
        ) -> Result<LlmToolboxRoute, DirectIndexLlmError> {
            request.validate().map_err(|_| mock_llm_error(false))?;
            self.resolve_calls
                .lock()
                .map_err(|_| mock_llm_error(false))?
                .push(request.clone());
            if request.channel_id.as_deref() == Some("unavailable-channel") {
                return Err(DirectIndexLlmError {
                    code: "llm.workbench.channel_unavailable".to_owned(),
                    retryability: Retryability::AfterCondition,
                    retry_after_ms: None,
                });
            }
            if matches!(self.mode, MockMode::SubmitUnavailable) {
                return Err(DirectIndexLlmError {
                    code: "llm.workbench.default_route_unavailable".to_owned(),
                    retryability: Retryability::AfterCondition,
                    retry_after_ms: None,
                });
            }
            Ok(LlmToolboxRoute {
                channel_id: request
                    .channel_id
                    .clone()
                    .unwrap_or_else(|| "workbench-default".to_owned()),
                model_id: request
                    .model_id
                    .clone()
                    .unwrap_or_else(|| "default-chat".to_owned()),
                definition_fingerprint: request
                    .definition_fingerprint
                    .clone()
                    .unwrap_or_else(|| "b".repeat(64)),
            })
        }

        fn submit(
            &self,
            _trace: &TraceContext,
            request: &LlmToolboxSubmitRequest,
        ) -> Result<LlmToolboxSubmission, DirectIndexLlmError> {
            request.validate().map_err(|_| mock_llm_error(false))?;
            self.submit_calls
                .lock()
                .map_err(|_| mock_llm_error(false))?
                .push(request.clone());
            if matches!(self.mode, MockMode::SubmitUnavailable) {
                return Err(DirectIndexLlmError {
                    code: "llm.workbench.default_route_unavailable".to_owned(),
                    retryability: Retryability::AfterCondition,
                    retry_after_ms: None,
                });
            }
            if matches!(self.mode, MockMode::FirstSubmitQueueFull)
                || (matches!(
                    self.mode,
                    MockMode::SemanticQueueFullAfterEvidence
                        | MockMode::AmbiguousEvidenceThenSemanticQueueFull
                ) && request.step_id.ends_with("-semantic-index"))
            {
                return Err(DirectIndexLlmError {
                    code: "llm.workbench.queue_full".to_owned(),
                    retryability: Retryability::Automatic,
                    retry_after_ms: None,
                });
            }
            if matches!(self.mode, MockMode::SemanticSubmitNonRetryable)
                && request.step_id.ends_with("-semantic-index")
            {
                return Err(DirectIndexLlmError {
                    code: "llm.provider.request_invalid".to_owned(),
                    retryability: Retryability::Never,
                    retry_after_ms: None,
                });
            }
            if matches!(self.mode, MockMode::EvidenceSubmitNonRetryable)
                && request.step_id.ends_with("-external-evidence-search")
            {
                return Err(DirectIndexLlmError {
                    code: "llm.provider.request_invalid".to_owned(),
                    retryability: Retryability::Never,
                    retry_after_ms: None,
                });
            }
            if matches!(
                self.mode,
                MockMode::AmbiguousEvidenceThenSemanticQueueFull
                    | MockMode::AmbiguousEvidenceThenLost
            ) && request.step_id.ends_with("-external-evidence-search")
            {
                return Err(DirectIndexLlmError {
                    code: "llm.workbench.protocol_disconnected".to_owned(),
                    retryability: Retryability::Automatic,
                    retry_after_ms: None,
                });
            }
            if matches!(self.mode, MockMode::AmbiguousEvidenceThenRecovers)
                && request.step_id.ends_with("-external-evidence-search")
            {
                self.outputs
                    .lock()
                    .map_err(|_| mock_llm_error(false))?
                    .insert(
                        request.step_id.clone(),
                        json!({
                            "data": {
                                "text": "{\"evidence\":[]}",
                                "provider_metadata": {"web_sources": []}
                            },
                            "artifacts": [],
                            "usage": null
                        }),
                    );
                return Err(DirectIndexLlmError {
                    code: "llm.workbench.protocol_disconnected".to_owned(),
                    retryability: Retryability::Automatic,
                    retry_after_ms: None,
                });
            }
            let resolved_route = LlmToolboxRoute {
                channel_id: request
                    .channel_id
                    .clone()
                    .unwrap_or_else(|| "workbench-default".to_owned()),
                model_id: request
                    .model_id
                    .clone()
                    .unwrap_or_else(|| "default-chat".to_owned()),
                definition_fingerprint: request
                    .definition_fingerprint
                    .clone()
                    .unwrap_or_else(|| "b".repeat(64)),
            };
            if matches!(self.mode, MockMode::BoundaryReview)
                && request.step_id.contains("-boundary-")
            {
                let boundary_payload = request
                    .input
                    .pointer("/messages/1/content")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|content| serde_json::from_str::<serde_json::Value>(content).ok());
                let boundary_output = match boundary_payload
                    .as_ref()
                    .and_then(|payload| payload.pointer("/task_identity/task"))
                    .and_then(serde_json::Value::as_str)
                {
                    Some("decide_current_entry_role") => {
                        "{\"role\":\"review\",\"reason\":\"manual structure review required\"}"
                    }
                    _ => {
                        "{\"decision\":\"review\",\"reason\":\"manual structure review required\"}"
                    }
                };
                self.outputs
                    .lock()
                    .map_err(|_| mock_llm_error(false))?
                    .insert(
                        request.step_id.clone(),
                        json!({
                            "data": {
                                "text": boundary_output
                            },
                            "artifacts": [],
                            "usage": null
                        }),
                    );
                self.submitted
                    .lock()
                    .map_err(|_| mock_llm_error(false))?
                    .push(request.clone());
                return Ok(LlmToolboxSubmission {
                    job_id: request.job_id.clone(),
                    step_id: request.step_id.clone(),
                    llm_task_id: format!("mock-{}", request.step_id),
                    resolved_route,
                });
            }
            if matches!(
                self.mode,
                MockMode::BoundaryItemThenInvalidFacts
                    | MockMode::BoundaryItemThenPendingOnceFacts
                    | MockMode::BoundaryItemThenPollFailedFacts
                    | MockMode::BoundaryItemThenFinalOutputMissingFacts
                    | MockMode::BoundaryItemThenFinalOutputMissingOnceFacts
                    | MockMode::BoundaryItemThenAcceptedNotFoundFacts
                    | MockMode::BoundaryItemThenInvalidPollFacts
                    | MockMode::BoundaryItemThenMissingOutputFacts
                    | MockMode::BoundaryItemThenCancelledFacts
            ) && request.step_id.contains("-boundary-")
            {
                let boundary_payload = request
                    .input
                    .pointer("/messages/1/content")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|content| serde_json::from_str::<serde_json::Value>(content).ok());
                let boundary_output = match boundary_payload
                    .as_ref()
                    .and_then(|payload| payload.pointer("/task_identity/task"))
                    .and_then(serde_json::Value::as_str)
                {
                    Some("decide_current_directory_boundary") => {
                        "{\"decision\":\"split\",\"reason\":\"separate visible resources\"}"
                    }
                    Some("decide_current_entry_role")
                        if boundary_payload.as_ref().is_some_and(|payload| {
                            payload
                                .pointer("/item_mechanical_context/current_entry/kind")
                                .and_then(serde_json::Value::as_str)
                                == Some("directory")
                        }) =>
                    {
                        "{\"role\":\"container\",\"reason\":\"directory contains separate resource items\"}"
                    }
                    _ => "{\"role\":\"item\",\"reason\":\"standalone resource item\"}",
                };
                self.outputs
                    .lock()
                    .map_err(|_| mock_llm_error(false))?
                    .insert(
                        request.step_id.clone(),
                        json!({
                            "data": {
                                "text": boundary_output
                            },
                            "artifacts": [],
                            "usage": null
                        }),
                    );
                self.submitted
                    .lock()
                    .map_err(|_| mock_llm_error(false))?
                    .push(request.clone());
                return Ok(LlmToolboxSubmission {
                    job_id: request.job_id.clone(),
                    step_id: request.step_id.clone(),
                    llm_task_id: format!("mock-{}", request.step_id),
                    resolved_route,
                });
            }
            if request.step_id.ends_with("-external-evidence-search") {
                self.outputs
                    .lock()
                    .map_err(|_| mock_llm_error(false))?
                    .insert(
                        request.step_id.clone(),
                        json!({
                            "data": {
                                "text": "{\"evidence\":[]}",
                                "provider_metadata": {"web_sources": []}
                            },
                            "artifacts": [],
                            "usage": null
                        }),
                    );
                self.submitted
                    .lock()
                    .map_err(|_| mock_llm_error(false))?
                    .push(request.clone());
                return Ok(LlmToolboxSubmission {
                    job_id: request.job_id.clone(),
                    step_id: request.step_id.clone(),
                    llm_task_id: "mock-evidence-task".to_owned(),
                    resolved_route,
                });
            }
            if matches!(
                self.mode,
                MockMode::DynamicSuccess
                    | MockMode::SemanticPollFailsOnce
                    | MockMode::SemanticPendingOnce
                    | MockMode::SemanticNotFoundOnce
                    | MockMode::AmbiguousEvidenceThenRecovers
            ) {
                let prompt = request
                    .input
                    .pointer("/messages/1/content")
                    .and_then(Value::as_str)
                    .ok_or_else(|| mock_llm_error(false))?;
                let metadata = prompt
                    .split_once("Resource metadata JSON:\n")
                    .and_then(|(_, value)| serde_json::from_str::<Value>(value).ok())
                    .ok_or_else(|| mock_llm_error(false))?;
                let items = metadata
                    .get("items")
                    .and_then(Value::as_array)
                    .ok_or_else(|| mock_llm_error(false))?
                    .iter()
                    .map(|item| {
                        let item_id = item
                            .get("item_id")
                            .and_then(Value::as_str)
                            .ok_or_else(|| mock_llm_error(false))?;
                        Ok(json!({
                            "item_id": item_id,
                            "name": format!("Indexed {item_id}"),
                            "aliases": [],
                            "category": "reference",
                            "keywords": ["reference"],
                            "tags": [],
                            "description": null,
                            "short_summary": null,
                            "long_summary": null,
                            "creators": [],
                            "series": null,
                            "languages": [],
                            "external_references": [],
                            "external_evaluations": []
                        }))
                    })
                    .collect::<Result<Vec<_>, DirectIndexLlmError>>()?;
                let response = json!({
                    "schema_id": "yichen.resource_semantics.temporary",
                    "schema_version": 1,
                    "package": {
                        "category": "mixed_collection",
                        "keywords": ["reference"],
                        "short_summary": "Indexed package",
                        "long_summary": null,
                        "tags": ["reference"],
                        "aliases": [],
                        "creators": [],
                        "series": null,
                        "languages": [],
                        "external_references": [],
                        "external_evaluations": [],
                        "custom_fields": {}
                    },
                    "items": items
                });
                self.outputs
                    .lock()
                    .map_err(|_| mock_llm_error(false))?
                    .insert(
                        request.step_id.clone(),
                        normalized_output(&response.to_string()),
                    );
            }
            self.submitted
                .lock()
                .map_err(|_| mock_llm_error(false))?
                .push(request.clone());
            Ok(LlmToolboxSubmission {
                job_id: request.job_id.clone(),
                step_id: request.step_id.clone(),
                llm_task_id: "mock-task".to_owned(),
                resolved_route,
            })
        }

        fn poll(
            &self,
            _trace: &TraceContext,
            job_ref: &LlmToolboxJobRef,
        ) -> Result<LlmToolboxPollResult, DirectIndexLlmError> {
            if matches!(self.mode, MockMode::AlwaysPending) {
                return Ok(LlmToolboxPollResult {
                    job_id: job_ref.job_id.clone(),
                    step_id: job_ref.step_id.clone(),
                    state: LlmToolboxPollState::Pending,
                    output: None,
                    error: None,
                    provider_interrupted: None,
                    resources_released: None,
                    cancellation_diagnostic: None,
                });
            }
            if matches!(self.mode, MockMode::AmbiguousEvidenceThenLost)
                && job_ref.step_id.ends_with("-external-evidence-search")
            {
                return Err(DirectIndexLlmError {
                    code: "llm.workbench.invocation_not_found".to_owned(),
                    retryability: Retryability::Automatic,
                    retry_after_ms: None,
                });
            }
            if matches!(self.mode, MockMode::EvidenceNotFoundAfterAcceptance)
                && job_ref.step_id.ends_with("-external-evidence-search")
            {
                return Err(DirectIndexLlmError {
                    code: "llm.workbench.invocation_not_found".to_owned(),
                    retryability: Retryability::Automatic,
                    retry_after_ms: None,
                });
            }
            if job_ref.step_id.ends_with("-external-evidence-search") {
                return Ok(LlmToolboxPollResult {
                    job_id: job_ref.job_id.clone(),
                    step_id: job_ref.step_id.clone(),
                    state: LlmToolboxPollState::Succeeded,
                    output: self
                        .outputs
                        .lock()
                        .map_err(|_| mock_llm_error(false))?
                        .get(&job_ref.step_id)
                        .cloned(),
                    error: None,
                    provider_interrupted: None,
                    resources_released: None,
                    cancellation_diagnostic: None,
                });
            }
            if matches!(
                self.mode,
                MockMode::PollFailedAutomatic | MockMode::PollFailedNever
            ) {
                let retryability = if matches!(self.mode, MockMode::PollFailedAutomatic) {
                    Retryability::Automatic
                } else {
                    Retryability::Never
                };
                return Ok(LlmToolboxPollResult {
                    job_id: job_ref.job_id.clone(),
                    step_id: job_ref.step_id.clone(),
                    state: LlmToolboxPollState::Failed,
                    output: None,
                    error: Some(llm_error_envelope(
                        "llm.provider.model_rejected",
                        retryability,
                    )),
                    provider_interrupted: None,
                    resources_released: None,
                    cancellation_diagnostic: None,
                });
            }
            if matches!(self.mode, MockMode::SemanticPollFailsOnce) {
                let mut failures = self
                    .semantic_poll_failures_remaining
                    .lock()
                    .map_err(|_| mock_llm_error(false))?;
                if *failures > 0 {
                    *failures -= 1;
                    return Err(mock_llm_error(true));
                }
            }
            if matches!(self.mode, MockMode::SemanticPendingOnce) {
                let mut pending = self
                    .semantic_poll_failures_remaining
                    .lock()
                    .map_err(|_| mock_llm_error(false))?;
                if *pending > 0 {
                    *pending -= 1;
                    return Ok(LlmToolboxPollResult {
                        job_id: job_ref.job_id.clone(),
                        step_id: job_ref.step_id.clone(),
                        state: LlmToolboxPollState::Pending,
                        output: None,
                        error: None,
                        provider_interrupted: None,
                        resources_released: None,
                        cancellation_diagnostic: None,
                    });
                }
            }
            if matches!(self.mode, MockMode::BoundaryItemThenPendingOnceFacts)
                && !job_ref.step_id.contains("-boundary-")
            {
                let mut pending = self
                    .semantic_poll_failures_remaining
                    .lock()
                    .map_err(|_| mock_llm_error(false))?;
                if *pending > 0 {
                    *pending -= 1;
                    return Ok(LlmToolboxPollResult {
                        job_id: job_ref.job_id.clone(),
                        step_id: job_ref.step_id.clone(),
                        state: LlmToolboxPollState::Pending,
                        output: None,
                        error: None,
                        provider_interrupted: None,
                        resources_released: None,
                        cancellation_diagnostic: None,
                    });
                }
            }
            if matches!(self.mode, MockMode::SemanticNotFoundOnce) {
                let mut failures = self
                    .semantic_poll_failures_remaining
                    .lock()
                    .map_err(|_| mock_llm_error(false))?;
                if *failures > 0 {
                    *failures -= 1;
                    return Err(DirectIndexLlmError {
                        code: "llm.workbench.invocation_not_found".to_owned(),
                        retryability: Retryability::Automatic,
                        retry_after_ms: None,
                    });
                }
            }
            let (state, output) = match self.mode {
                MockMode::DynamicSuccess
                | MockMode::BoundaryReview
                | MockMode::SemanticPollFailsOnce
                | MockMode::SemanticPendingOnce
                | MockMode::SemanticNotFoundOnce
                | MockMode::AmbiguousEvidenceThenRecovers
                | MockMode::EvidenceNotFoundAfterAcceptance => (
                    LlmToolboxPollState::Succeeded,
                    self.outputs
                        .lock()
                        .map_err(|_| mock_llm_error(false))?
                        .get(&job_ref.step_id)
                        .cloned(),
                ),
                MockMode::InvalidOutput => (
                    LlmToolboxPollState::Succeeded,
                    Some(normalized_output("{}")),
                ),
                MockMode::BoundaryItemThenInvalidFacts
                | MockMode::BoundaryItemThenPendingOnceFacts => (
                    LlmToolboxPollState::Succeeded,
                    if job_ref.step_id.contains("-boundary-") {
                        self.outputs
                            .lock()
                            .map_err(|_| mock_llm_error(false))?
                            .get(&job_ref.step_id)
                            .cloned()
                    } else {
                        Some(normalized_output("{}"))
                    },
                ),
                MockMode::BoundaryItemThenPollFailedFacts => {
                    if job_ref.step_id.contains("-boundary-") {
                        (
                            LlmToolboxPollState::Succeeded,
                            self.outputs
                                .lock()
                                .map_err(|_| mock_llm_error(false))?
                                .get(&job_ref.step_id)
                                .cloned(),
                        )
                    } else {
                        return Ok(LlmToolboxPollResult {
                            job_id: job_ref.job_id.clone(),
                            step_id: job_ref.step_id.clone(),
                            state: LlmToolboxPollState::Failed,
                            output: None,
                            error: Some(llm_error_envelope(
                                "llm.provider.transport_failed",
                                Retryability::Automatic,
                            )),
                            provider_interrupted: None,
                            resources_released: Some(true),
                            cancellation_diagnostic: None,
                        });
                    }
                }
                MockMode::BoundaryItemThenFinalOutputMissingFacts => {
                    if job_ref.step_id.contains("-boundary-") {
                        (
                            LlmToolboxPollState::Succeeded,
                            self.outputs
                                .lock()
                                .map_err(|_| mock_llm_error(false))?
                                .get(&job_ref.step_id)
                                .cloned(),
                        )
                    } else {
                        return Ok(LlmToolboxPollResult {
                            job_id: job_ref.job_id.clone(),
                            step_id: job_ref.step_id.clone(),
                            state: LlmToolboxPollState::Failed,
                            output: None,
                            error: Some(llm_error_envelope(
                                "llm.final_output_missing",
                                Retryability::Never,
                            )),
                            provider_interrupted: None,
                            resources_released: Some(true),
                            cancellation_diagnostic: None,
                        });
                    }
                }
                MockMode::BoundaryItemThenFinalOutputMissingOnceFacts => {
                    if job_ref.step_id.contains("-boundary-") {
                        (
                            LlmToolboxPollState::Succeeded,
                            self.outputs
                                .lock()
                                .map_err(|_| mock_llm_error(false))?
                                .get(&job_ref.step_id)
                                .cloned(),
                        )
                    } else {
                        let mut failures = self
                            .semantic_poll_failures_remaining
                            .lock()
                            .map_err(|_| mock_llm_error(false))?;
                        if *failures > 0 {
                            *failures -= 1;
                            return Ok(LlmToolboxPollResult {
                                job_id: job_ref.job_id.clone(),
                                step_id: job_ref.step_id.clone(),
                                state: LlmToolboxPollState::Failed,
                                output: None,
                                error: Some(llm_error_envelope(
                                    "llm.final_output_missing",
                                    Retryability::Never,
                                )),
                                provider_interrupted: None,
                                resources_released: Some(true),
                                cancellation_diagnostic: None,
                            });
                        }
                        (
                            LlmToolboxPollState::Succeeded,
                            Some(normalized_output("{}")),
                        )
                    }
                }
                MockMode::BoundaryItemThenAcceptedNotFoundFacts => {
                    if job_ref.step_id.contains("-boundary-") {
                        (
                            LlmToolboxPollState::Succeeded,
                            self.outputs
                                .lock()
                                .map_err(|_| mock_llm_error(false))?
                                .get(&job_ref.step_id)
                                .cloned(),
                        )
                    } else {
                        return Err(DirectIndexLlmError {
                            code: "llm.workbench.invocation_not_found".to_owned(),
                            retryability: Retryability::Automatic,
                            retry_after_ms: None,
                        });
                    }
                }
                MockMode::BoundaryItemThenInvalidPollFacts => {
                    if job_ref.step_id.contains("-boundary-") {
                        (
                            LlmToolboxPollState::Succeeded,
                            self.outputs
                                .lock()
                                .map_err(|_| mock_llm_error(false))?
                                .get(&job_ref.step_id)
                                .cloned(),
                        )
                    } else {
                        return Ok(LlmToolboxPollResult {
                            job_id: format!("{}-wrong", job_ref.job_id),
                            step_id: job_ref.step_id.clone(),
                            state: LlmToolboxPollState::Succeeded,
                            output: Some(normalized_output("{}")),
                            error: None,
                            provider_interrupted: None,
                            resources_released: None,
                            cancellation_diagnostic: None,
                        });
                    }
                }
                MockMode::BoundaryItemThenMissingOutputFacts => {
                    if job_ref.step_id.contains("-boundary-") {
                        (
                            LlmToolboxPollState::Succeeded,
                            self.outputs
                                .lock()
                                .map_err(|_| mock_llm_error(false))?
                                .get(&job_ref.step_id)
                                .cloned(),
                        )
                    } else {
                        (LlmToolboxPollState::Succeeded, None)
                    }
                }
                MockMode::BoundaryItemThenCancelledFacts => {
                    if job_ref.step_id.contains("-boundary-") {
                        (
                            LlmToolboxPollState::Succeeded,
                            self.outputs
                                .lock()
                                .map_err(|_| mock_llm_error(false))?
                                .get(&job_ref.step_id)
                                .cloned(),
                        )
                    } else {
                        (LlmToolboxPollState::Cancelled, None)
                    }
                }
                MockMode::PollFailure => return Err(mock_llm_error(true)),
                MockMode::AlwaysPending => unreachable!("pending poll returned above"),
                MockMode::SubmitUnavailable
                | MockMode::FirstSubmitQueueFull
                | MockMode::SemanticQueueFullAfterEvidence
                | MockMode::EvidenceSubmitNonRetryable
                | MockMode::SemanticSubmitNonRetryable
                | MockMode::AmbiguousEvidenceThenSemanticQueueFull
                | MockMode::AmbiguousEvidenceThenLost => {
                    unreachable!("submit must fail first")
                }
                MockMode::PollFailedAutomatic | MockMode::PollFailedNever => {
                    unreachable!("failed poll returned above")
                }
            };
            Ok(LlmToolboxPollResult {
                job_id: job_ref.job_id.clone(),
                step_id: job_ref.step_id.clone(),
                state,
                output,
                error: None,
                provider_interrupted: None,
                resources_released: None,
                cancellation_diagnostic: None,
            })
        }

        fn cancel(
            &self,
            _trace: &TraceContext,
            job_ref: &LlmToolboxJobRef,
        ) -> Result<LlmToolboxPollResult, DirectIndexLlmError> {
            self.cancel_calls
                .lock()
                .map_err(|_| mock_llm_error(false))?
                .push(job_ref.clone());
            if job_ref.step_id == "cancel-not-found" {
                return Err(DirectIndexLlmError {
                    code: "llm.workbench.invocation_not_found".to_owned(),
                    retryability: Retryability::Automatic,
                    retry_after_ms: None,
                });
            }
            Ok(LlmToolboxPollResult {
                job_id: job_ref.job_id.clone(),
                step_id: job_ref.step_id.clone(),
                state: LlmToolboxPollState::Cancelled,
                output: None,
                error: None,
                provider_interrupted: Some(true),
                resources_released: Some(true),
                cancellation_diagnostic: None,
            })
        }

        fn release_research_session(
            &self,
            _trace: &TraceContext,
            request: &LlmToolboxReleaseSessionRequest,
        ) -> Result<LlmToolboxReleaseSessionResult, DirectIndexLlmError> {
            request.validate().map_err(|_| mock_llm_error(false))?;
            self.release_calls
                .lock()
                .map_err(|_| mock_llm_error(false))?
                .push(request.clone());
            let mut failures = self
                .release_failures_remaining
                .lock()
                .map_err(|_| mock_llm_error(false))?;
            if *failures > 0 {
                *failures -= 1;
                return Err(DirectIndexLlmError {
                    code: "llm.research_session.release_failed".to_owned(),
                    retryability: Retryability::Automatic,
                    retry_after_ms: None,
                });
            }
            Ok(LlmToolboxReleaseSessionResult {
                job_id: request.job_id.clone(),
                released: true,
                released_snapshots: 1,
            })
        }

        fn web_search(
            &self,
            _trace: &TraceContext,
            request: &LlmWebSearchRequest,
            _cancellation: &AtomicBool,
        ) -> Result<LlmWebSearchResult, DirectIndexLlmError> {
            request.validate().map_err(|_| mock_llm_error(false))?;
            self.web_search_calls
                .lock()
                .map_err(|_| mock_llm_error(false))?
                .push(request.clone());
            Ok(LlmWebSearchResult {
                schema_version: "1.0".to_owned(),
                backend: yichen_contracts::LlmWebSearchBackend::LocalNoApi,
                provider: yichen_contracts::LlmWebSearchProvider::So360Html,
                query: request.query.clone(),
                results: vec![yichen_contracts::LlmWebSearchEntry {
                    rank: 1,
                    title: "Official product identity".to_owned(),
                    url: "https://example.com/products/stage2-fixture".to_owned(),
                    snippet: "A source retained by the generic Workbench search service."
                        .to_owned(),
                    published_at: None,
                }],
                retrieved_at_unix_ms: 40,
                truncated: false,
            })
        }
    }

    #[test]
    fn temporary_item_limit_fails_before_any_paid_submission() {
        let mut claim = claim();
        claim.resource.items = (0..40).map(item).collect();
        claim.resource.item_count = claim.resource.items.len() as u64;
        claim.resource.validate().expect("large claim resource");
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let error = execute_direct_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
        )
        .expect_err("temporary item limit");

        assert_eq!(error.code, "resource.index_temporary_item_limit");
        assert!(llm.submitted.lock().expect("submitted").is_empty());
    }

    #[test]
    fn pipeline_depth_limit_fails_before_any_paid_submission() {
        let root = executor_fixture_root("pipeline-depth-limit");
        let _ = fs::remove_dir_all(&root);
        let mut deepest = root.clone();
        for index in 0..17 {
            deepest = deepest.join(format!("level-{index:02}"));
        }
        fs::create_dir_all(&deepest).expect("deep source");
        let mut claim = claim_with_real_source(&root);
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let mut ledger = MemoryInvocationLedger::default();

        let error = execute_pipeline_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("an incomplete depth-limited scan must fail closed");

        assert_eq!(error.code, "resource.index_source_depth_limit_exceeded");
        assert!(llm.submit_calls.lock().expect("submit calls").is_empty());
        assert!(ledger.current().is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn pipeline_scan_control_interrupts_enumeration_before_paid_submission() {
        let root = executor_fixture_root("pipeline-scan-control");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("source root");
        for index in 0..80 {
            fs::write(root.join(format!("file-{index:03}.txt")), b"source").expect("source file");
        }
        let mut claim = claim_with_real_source(&root);
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let mut ledger = MemoryInvocationLedger::default();
        let mut checks = 0_u32;

        let error = execute_pipeline_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || {
                checks = checks.saturating_add(1);
                if checks >= 4 {
                    Err(llm_execution_error(
                        "resource.index_cancelled".to_owned(),
                        DirectIndexErrorDisposition::ControlCancelled,
                    ))
                } else {
                    Ok(())
                }
            },
            &mut ledger,
        )
        .expect_err("scan control interruption");

        assert_eq!(error.code, "resource.index_cancelled");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::ControlCancelled
        );
        assert_eq!(checks, 4);
        assert!(llm.submit_calls.lock().expect("submit calls").is_empty());
        assert!(ledger.current().is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn multi_candidate_work_budget_fails_before_route_freeze_or_paid_submission() {
        let root = executor_fixture_root("pipeline-work-budget");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        fs::create_dir_all(root.join("book")).expect("book directory");
        fs::create_dir_all(root.join("soundtrack")).expect("soundtrack directory");
        fs::write(root.join("book/notes.pdf"), b"pdf").expect("document source");
        fs::write(root.join("soundtrack/theme.flac"), b"flac").expect("music source");
        let discovered = discover_resource_item_candidates_with_fingerprint(&claim.resource, 30)
            .expect("two mechanical candidates");
        assert_eq!(discovered.resource.items.len(), 2);

        let mut snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("pipeline snapshot");
        for plan in snapshot.item_plans.iter_mut().take(2) {
            inflate_frozen_plan_llm_work(plan, 16);
        }
        snapshot
            .validate()
            .expect("each plan is independently legal");
        claim.batch.pipeline_snapshot = Some(snapshot);

        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let mut ledger = MemoryInvocationLedger::default();
        let error = execute_pipeline_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("two distinct 16-node plans plus root work exceed the batch budget");

        assert_eq!(error.code, "resource.index_pipeline_work_limit");
        assert!(llm.resolve_calls.lock().expect("route calls").is_empty());
        assert!(llm.submit_calls.lock().expect("submit calls").is_empty());
        assert!(llm.submitted.lock().expect("submitted").is_empty());
        assert!(ledger.current().is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn empty_catalog_uses_the_single_package_item_through_a_mock_provider() {
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let prepared = execute_direct_index(
            &llm,
            &trace(),
            &claim(),
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
        )
        .expect("prepared direct index");

        assert_eq!(prepared.document.items.len(), 1);
        assert_eq!(prepared.document.items[0].item_id, "package-root");
        assert_eq!(
            prepared.document.items[0].llm_semantics.name.as_deref(),
            Some("Indexed package-root")
        );
        let submissions = llm.submitted.lock().expect("submitted requests");
        assert_eq!(submissions.len(), 2);
        for request in submissions.iter() {
            let input = serde_json::to_string(&request.input).expect("request input");
            assert!(input.contains("Prefer user-facing descriptions"));
        }
    }

    #[test]
    fn direct_invocation_checkpoint_retains_the_mechanical_recovery_fence() {
        let root = executor_fixture_root("direct-checkpoint-source-fence");
        let _ = fs::remove_dir_all(&root);
        let claim = claim_with_real_source(&root);
        fs::write(root.join("content.bin"), b"source").expect("source child");
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let mut ledger = MemoryInvocationLedger::default();
        let prepared = super::execute_direct_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("prepared direct index");
        let invocation = ledger.current().expect("durable final invocation");

        assert_eq!(
            invocation
                .context
                .get("source_fingerprint")
                .and_then(Value::as_str),
            Some(prepared.source_fingerprint.as_str())
        );
        assert_eq!(
            invocation
                .context
                .get("source_inspected_at_unix_ms")
                .and_then(Value::as_u64),
            Some(prepared.source_inspected_at_unix_ms)
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn pending_jobs_yield_only_after_a_final_status_poll_and_remain_reconnectable() {
        let llm = MockLlm::new(MockMode::SemanticPendingOnce);
        let claim = claim();
        let route = route();
        let mut ledger = MemoryInvocationLedger::default();
        let still_processing = super::execute_direct_index(
            &llm,
            &trace(),
            &claim,
            &route,
            &DirectIndexExecutionPolicy {
                timeout: Duration::ZERO,
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("pending model should yield its resource lease");
        assert_eq!(
            still_processing.code,
            "resource.index_model_still_processing"
        );
        assert_eq!(
            still_processing.disposition,
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        );
        let accepted = ledger.current().expect("accepted semantic invocation");
        assert_eq!(
            accepted.phase,
            ResourceManagerIndexLlmInvocationPhase::Accepted
        );
        assert_eq!(llm.submit_calls.lock().expect("submit calls").len(), 2);

        super::execute_direct_index(
            &llm,
            &trace(),
            &claim,
            &route,
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            60,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("the same accepted model task should complete after resuming");
        assert_eq!(llm.submit_calls.lock().expect("submit calls").len(), 2);
        assert_eq!(
            ledger.current().expect("completed invocation").request,
            accepted.request
        );
    }

    #[test]
    fn transient_poll_errors_keep_the_stable_job_reconnectable() {
        let poll_failure = MockLlm::new(MockMode::PollFailure);
        let poll_failure = execute_direct_index(
            &poll_failure,
            &trace(),
            &claim(),
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
        )
        .expect_err("poll failure");
        assert_eq!(poll_failure.code, "llm.workbench.mock_failure");
        assert_eq!(
            poll_failure.disposition,
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        );

        let invalid = MockLlm::new(MockMode::InvalidOutput);
        let invalid_error = execute_direct_index(
            &invalid,
            &trace(),
            &claim(),
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
        )
        .expect_err("invalid output");
        assert_eq!(invalid_error.code, "resource.index_llm_output_invalid");
        assert_eq!(
            invalid_error.disposition,
            DirectIndexErrorDisposition::RetryNextInvocation
        );
        assert_eq!(
            invalid
                .submitted
                .lock()
                .expect("invalid submissions")
                .iter()
                .map(|request| request.step_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "attempt-1-external-evidence-search",
                "attempt-1-semantic-index",
                "attempt-1-semantic-index-repair-1",
                "attempt-1-semantic-index-repair-2",
            ]
        );
    }

    #[test]
    fn control_failure_before_prepare_keeps_attempt_unaccepted() {
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let mut ledger = MemoryInvocationLedger::default();
        let error = super::execute_direct_index(
            &llm,
            &trace(),
            &claim(),
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Err(execution_error("resource.index_session_interrupted")),
            &mut ledger,
        )
        .expect_err("control rejection before preparation");

        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::DeferWithoutInvocation
        );
        assert!(ledger.current().is_none());
        assert!(llm.submit_calls.lock().expect("submit calls").is_empty());
    }

    #[test]
    fn poll_transport_failure_resumes_without_rebuilding_or_resubmitting() {
        let llm = MockLlm::new(MockMode::SemanticPollFailsOnce);
        let claim = claim();
        let route = route();
        let policy = DirectIndexExecutionPolicy {
            timeout: Duration::from_secs(1),
            poll_interval: Duration::ZERO,
        };
        let mut ledger = MemoryInvocationLedger::default();
        let error = super::execute_direct_index(
            &llm,
            &trace(),
            &claim,
            &route,
            &policy,
            30,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("first semantic poll transport failure");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        );
        let checkpoint = ledger.current().expect("accepted semantic checkpoint");
        assert_eq!(
            checkpoint.phase,
            ResourceManagerIndexLlmInvocationPhase::Accepted
        );
        assert!(checkpoint.request.step_id.ends_with("-semantic-index"));
        assert_eq!(llm.submit_calls.lock().expect("submit calls").len(), 2);

        let prepared = super::execute_direct_index(
            &llm,
            &trace(),
            &claim,
            &route,
            &policy,
            9_999,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("resume by polling the exact accepted request");

        assert_eq!(llm.submit_calls.lock().expect("submit calls").len(), 2);
        assert_eq!(
            ledger.current().expect("final checkpoint").request,
            checkpoint.request
        );
        assert_eq!(prepared.document.source_snapshot.captured_at_unix_ms, 30);
    }

    #[test]
    fn accepted_invocation_wall_time_is_bounded_and_consumes_a_retry() {
        let (_, _, checkpoint) = classifier_checkpoint_fixture(false);
        let mut invocation = accepted_classifier_invocation(&checkpoint);
        invocation.request.parameters = json!({"timeout_ms": 1_000});
        let mut ledger = MemoryInvocationLedger {
            current: Some(invocation),
            ..MemoryInvocationLedger::default()
        };
        let llm = MockLlm::new(MockMode::AlwaysPending);

        let error = execute_checkpointed_invocation(
            &llm,
            &trace(),
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            &mut || Ok(()),
            &mut ledger,
            DirectIndexErrorStage::General,
            31_030,
        )
        .expect_err("an accepted invocation cannot remain pending forever");

        assert_eq!(error.code, "resource.index_model_invocation_timed_out");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::RetryNextInvocation
        );
        let retained = ledger.current().expect("terminal timeout receipt");
        assert_eq!(
            retained.phase,
            ResourceManagerIndexLlmInvocationPhase::TerminalFailed
        );
        assert_eq!(
            retained.terminal_error_code.as_deref(),
            Some("resource.index_model_invocation_timed_out")
        );
    }

    #[test]
    fn ambiguous_submit_recovery_polls_the_same_key_before_any_resubmit() {
        let llm = MockLlm::new(MockMode::AmbiguousEvidenceThenRecovers);
        let claim = claim();
        let route = route();
        let policy = DirectIndexExecutionPolicy {
            timeout: Duration::from_secs(1),
            poll_interval: Duration::ZERO,
        };
        let mut ledger = MemoryInvocationLedger::default();
        let error = super::execute_direct_index(
            &llm,
            &trace(),
            &claim,
            &route,
            &policy,
            30,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("ambiguous evidence submission");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        );
        let ambiguous = ledger.current().expect("submitting checkpoint");
        assert_eq!(
            ambiguous.phase,
            ResourceManagerIndexLlmInvocationPhase::Submitting
        );
        assert_eq!(llm.submit_calls.lock().expect("submit calls").len(), 1);

        super::execute_direct_index(
            &llm,
            &trace(),
            &claim,
            &route,
            &policy,
            8_888,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("poll ambiguous evidence and continue");

        let calls = llm.submit_calls.lock().expect("submit calls");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], ambiguous.request);
        assert!(calls[1].step_id.ends_with("-semantic-index"));
    }

    #[test]
    fn lost_ambiguous_submission_fails_closed_without_resubmission() {
        let llm = MockLlm::new(MockMode::AmbiguousEvidenceThenLost);
        let claim = claim();
        let route = route();
        let policy = DirectIndexExecutionPolicy {
            timeout: Duration::from_secs(1),
            poll_interval: Duration::ZERO,
        };
        let mut ledger = MemoryInvocationLedger::default();
        let first_error = super::execute_direct_index(
            &llm,
            &trace(),
            &claim,
            &route,
            &policy,
            30,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("ambiguous evidence submission");
        assert_eq!(first_error.code, "llm.workbench.protocol_disconnected");
        assert_eq!(
            first_error.disposition,
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        );
        let ambiguous = ledger.current().expect("submitting checkpoint");
        assert_eq!(
            ambiguous.phase,
            ResourceManagerIndexLlmInvocationPhase::Submitting
        );
        assert_eq!(llm.submit_calls.lock().expect("submit calls").len(), 1);

        let recovery_error = super::execute_direct_index(
            &llm,
            &trace(),
            &claim,
            &route,
            &policy,
            8_888,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("the missing ambiguous submission must fail closed");
        assert_eq!(recovery_error.code, INDEX_AMBIGUOUS_SUBMISSION_NOT_FOUND);
        assert_eq!(
            recovery_error.disposition,
            DirectIndexErrorDisposition::Fail
        );
        let retained = ledger.current().expect("terminal receipt retained");
        assert_eq!(
            retained.phase,
            ResourceManagerIndexLlmInvocationPhase::TerminalFailed
        );
        assert_eq!(retained.llm_task_id, None);
        assert_eq!(
            retained.terminal_error_code.as_deref(),
            Some(INDEX_AMBIGUOUS_SUBMISSION_NOT_FOUND)
        );
        assert_eq!(retained.request, ambiguous.request);
        assert_eq!(llm.submit_calls.lock().expect("submit calls").len(), 1);
        assert_eq!(
            super::recovered_invocation_fail_closed_code(Some(&retained)),
            Some(INDEX_AMBIGUOUS_SUBMISSION_NOT_FOUND)
        );

        let mut ordinary_terminal = retained;
        ordinary_terminal.terminal_error_code = Some("llm.provider.model_rejected".to_owned());
        assert_eq!(
            super::recovered_invocation_fail_closed_code(Some(&ordinary_terminal)),
            None
        );
    }

    #[test]
    fn lost_accepted_evidence_invocation_is_terminalized_for_a_new_package_attempt() {
        let llm = MockLlm::new(MockMode::EvidenceNotFoundAfterAcceptance);
        let mut ledger = MemoryInvocationLedger::default();
        let error = super::execute_direct_index(
            &llm,
            &trace(),
            &claim(),
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("a lost accepted evidence task must end this invocation");

        assert_eq!(error.code, "resource.index_accepted_invocation_not_found");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::RetryNextInvocation
        );
        assert!(!optional_external_evidence_error(&error));
        let retained = ledger.current().expect("terminal receipt retained");
        assert_eq!(
            retained.phase,
            ResourceManagerIndexLlmInvocationPhase::TerminalFailed
        );
        assert_eq!(
            retained.terminal_error_code.as_deref(),
            Some("resource.index_accepted_invocation_not_found")
        );
        assert!(
            retained
                .request
                .step_id
                .ends_with("-external-evidence-search")
        );
        let calls = llm.submit_calls.lock().expect("submit calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0], retained.request);

        let ambiguous = with_stage(
            llm_execution_error(
                INDEX_AMBIGUOUS_SUBMISSION_NOT_FOUND.to_owned(),
                DirectIndexErrorDisposition::Fail,
            ),
            DirectIndexErrorStage::ExternalEvidence,
        );
        assert!(!optional_external_evidence_error(&ambiguous));
    }

    #[test]
    fn accepted_invocation_not_found_terminalizes_without_same_attempt_resubmission() {
        let llm = MockLlm::new(MockMode::SemanticNotFoundOnce);
        let claim = claim();
        let route = route();
        let policy = DirectIndexExecutionPolicy {
            timeout: Duration::from_secs(1),
            poll_interval: Duration::ZERO,
        };
        let mut ledger = MemoryInvocationLedger::default();
        let error = super::execute_direct_index(
            &llm,
            &trace(),
            &claim,
            &route,
            &policy,
            30,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("workbench lost the accepted semantic task");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::RetryNextInvocation
        );
        assert_eq!(error.code, "resource.index_accepted_invocation_not_found");
        let retained = ledger.current().expect("terminal receipt retained");
        assert_eq!(
            retained.phase,
            ResourceManagerIndexLlmInvocationPhase::TerminalFailed
        );
        assert_eq!(retained.llm_task_id.as_deref(), Some("mock-task"));
        assert_eq!(
            retained.terminal_error_code.as_deref(),
            Some("resource.index_accepted_invocation_not_found")
        );

        let semantic_calls = llm
            .submit_calls
            .lock()
            .expect("submit calls")
            .iter()
            .filter(|candidate| candidate.step_id.ends_with("-semantic-index"))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(semantic_calls, vec![retained.request]);
    }

    #[test]
    fn package_retries_use_new_workbench_invocation_keys() {
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let mut first_claim = claim();
        first_claim.resource.index_execution.attempt_count = 1;
        execute_direct_index(
            &llm,
            &trace(),
            &first_claim,
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
        )
        .expect("first package attempt");

        let mut second_claim = claim();
        second_claim.resource.index_execution.attempt_count = 2;
        execute_direct_index(
            &llm,
            &trace(),
            &second_claim,
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
        )
        .expect("second package attempt");

        assert_eq!(
            llm.submitted
                .lock()
                .expect("submitted requests")
                .iter()
                .map(|request| request.step_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "attempt-1-external-evidence-search",
                "attempt-1-semantic-index",
                "attempt-2-external-evidence-search",
                "attempt-2-semantic-index",
            ]
        );
    }

    #[test]
    fn workbench_default_is_resolved_before_any_paid_submission() {
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let route = resolve_direct_index_route(
            &llm,
            &trace(),
            &TemporaryDirectIndexRoute::workbench_default(),
            LlmToolboxOperation::Chat,
            &[],
        )
        .expect("resolve default route");
        assert!(llm.submitted.lock().expect("submitted requests").is_empty());

        execute_direct_index(
            &llm,
            &trace(),
            &claim(),
            &route,
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
        )
        .expect("default route execution");

        assert_eq!(
            route.resolved_route().expect("resolved route"),
            LlmToolboxRoute {
                channel_id: "workbench-default".to_owned(),
                model_id: "default-chat".to_owned(),
                definition_fingerprint: "b".repeat(64),
            }
        );
        let submissions = llm.submitted.lock().expect("submitted requests");
        assert!(submissions.iter().all(|request| {
            request.channel_id.as_deref() == Some("workbench-default")
                && request.model_id.as_deref() == Some("default-chat")
        }));
    }

    #[test]
    fn workbench_rejection_returns_to_the_module_queue_without_an_attempt() {
        let llm = MockLlm::new(MockMode::SubmitUnavailable);
        let error = resolve_direct_index_route(
            &llm,
            &trace(),
            &TemporaryDirectIndexRoute::workbench_default(),
            LlmToolboxOperation::Chat,
            &[],
        )
        .expect_err("workbench route unavailable");

        assert_eq!(error.code, "llm.workbench.default_route_unavailable");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::DeferWithoutInvocation
        );
    }

    #[test]
    fn queue_full_before_the_first_submission_does_not_consume_an_attempt() {
        let llm = MockLlm::new(MockMode::FirstSubmitQueueFull);
        let error = execute_direct_index(
            &llm,
            &trace(),
            &claim(),
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
        )
        .expect_err("queue full before acceptance");

        assert_eq!(error.code, "llm.workbench.queue_full");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::DeferWithoutInvocation
        );
        assert!(llm.submitted.lock().expect("submitted requests").is_empty());
    }

    #[test]
    fn queue_full_after_an_accepted_evidence_job_consumes_the_attempt() {
        let llm = MockLlm::new(MockMode::SemanticQueueFullAfterEvidence);
        let error = execute_direct_index(
            &llm,
            &trace(),
            &claim(),
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
        )
        .expect_err("queue full after acceptance");

        assert_eq!(error.code, "llm.workbench.queue_full");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        );
        assert_eq!(llm.submitted.lock().expect("submitted requests").len(), 1);
    }

    #[test]
    fn ambiguous_evidence_submission_resumes_the_exact_checkpoint() {
        let llm = MockLlm::new(MockMode::AmbiguousEvidenceThenSemanticQueueFull);
        let error = execute_direct_index(
            &llm,
            &trace(),
            &claim(),
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
        )
        .expect_err("ambiguous evidence submission");

        assert_eq!(error.code, "llm.workbench.protocol_disconnected");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        );
    }

    #[test]
    fn non_retryable_submit_errors_preserve_the_provider_code() {
        let llm = MockLlm::new(MockMode::SemanticSubmitNonRetryable);
        let error = execute_direct_index(
            &llm,
            &trace(),
            &claim(),
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
        )
        .expect_err("non-retryable provider rejection");

        assert_eq!(error.code, "llm.provider.request_invalid");
        assert_eq!(error.disposition, DirectIndexErrorDisposition::Fail);
    }

    #[test]
    fn optional_evidence_never_fakes_acceptance_after_submit_rejection() {
        let llm = MockLlm::new(MockMode::EvidenceSubmitNonRetryable);
        let mut ledger = MemoryInvocationLedger::default();
        let error = super::execute_direct_index(
            &llm,
            &trace(),
            &claim(),
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            30,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("evidence submission was definitively rejected");

        assert_eq!(error.code, "llm.provider.request_invalid");
        assert_eq!(error.disposition, DirectIndexErrorDisposition::Fail);
        assert_eq!(
            ledger.current().expect("submitting receipt").phase,
            ResourceManagerIndexLlmInvocationPhase::Submitting
        );
        assert_eq!(llm.submit_calls.lock().expect("submit calls").len(), 1);
    }

    #[test]
    fn failed_poll_results_preserve_code_and_retryability() {
        for (mode, expected) in [
            (
                MockMode::PollFailedAutomatic,
                DirectIndexErrorDisposition::RetryNextInvocation,
            ),
            (MockMode::PollFailedNever, DirectIndexErrorDisposition::Fail),
        ] {
            let error = execute_direct_index(
                &MockLlm::new(mode),
                &trace(),
                &claim(),
                &route(),
                &DirectIndexExecutionPolicy {
                    timeout: Duration::from_secs(1),
                    poll_interval: Duration::ZERO,
                },
                30,
                &mut || Ok(()),
            )
            .expect_err("failed poll result");
            assert_eq!(error.code, "llm.provider.model_rejected");
            assert_eq!(error.disposition, expected);
        }
    }

    #[derive(Default)]
    struct InterleavingInvocationState {
        allow_submit: bool,
        submit_entered: bool,
        poll_entered: bool,
        active: bool,
        submit_count: usize,
        cancel_count: usize,
        cancellation_receipts: Vec<LlmToolboxPollResult>,
    }

    #[derive(Clone, Default)]
    struct InterleavingInvocationLlm {
        state: Arc<(Mutex<InterleavingInvocationState>, Condvar)>,
        interrupt_releases_submit: bool,
    }

    impl InterleavingInvocationLlm {
        fn with_submit_released(released: bool) -> Self {
            let llm = Self::default();
            llm.state.0.lock().expect("interleaving state").allow_submit = released;
            llm
        }

        fn with_interruptible_submit() -> Self {
            Self {
                interrupt_releases_submit: true,
                ..Self::default()
            }
        }

        fn wait_for_submit_entry(&self) {
            self.wait_until(|state| state.submit_entered, "submit entry");
        }

        fn wait_for_poll_entry(&self) {
            self.wait_until(|state| state.poll_entered, "poll entry");
        }

        fn wait_until(
            &self,
            predicate: impl Fn(&InterleavingInvocationState) -> bool,
            label: &str,
        ) {
            let (lock, wake) = &*self.state;
            let state = lock.lock().expect("interleaving state");
            let (state, timeout) = wake
                .wait_timeout_while(state, Duration::from_secs(2), |state| !predicate(state))
                .expect("interleaving wait");
            assert!(!timeout.timed_out(), "timed out waiting for {label}");
            assert!(predicate(&state), "missing {label}");
        }

        fn release_submit(&self) {
            let (lock, wake) = &*self.state;
            let mut state = lock.lock().expect("interleaving state");
            state.allow_submit = true;
            wake.notify_all();
        }

        fn mark_provider_terminal(&self) {
            let (lock, wake) = &*self.state;
            let mut state = lock.lock().expect("interleaving state");
            state.active = false;
            wake.notify_all();
        }

        fn snapshot(&self) -> (usize, usize, bool, Vec<LlmToolboxPollResult>) {
            let state = self.state.0.lock().expect("interleaving state");
            (
                state.submit_count,
                state.cancel_count,
                state.active,
                state.cancellation_receipts.clone(),
            )
        }
    }

    impl DirectIndexLlmPort for InterleavingInvocationLlm {
        fn resolve_route(
            &self,
            _trace: &TraceContext,
            request: &LlmToolboxRouteRequest,
        ) -> Result<LlmToolboxRoute, DirectIndexLlmError> {
            Ok(LlmToolboxRoute {
                channel_id: request
                    .channel_id
                    .clone()
                    .unwrap_or_else(|| "interleaving-channel".to_owned()),
                model_id: request
                    .model_id
                    .clone()
                    .unwrap_or_else(|| "interleaving-model".to_owned()),
                definition_fingerprint: request
                    .definition_fingerprint
                    .clone()
                    .unwrap_or_else(|| "e".repeat(64)),
            })
        }

        fn submit(
            &self,
            _trace: &TraceContext,
            request: &LlmToolboxSubmitRequest,
        ) -> Result<LlmToolboxSubmission, DirectIndexLlmError> {
            let (lock, wake) = &*self.state;
            let mut state = lock.lock().map_err(|_| mock_llm_error(false))?;
            state.submit_count += 1;
            state.submit_entered = true;
            wake.notify_all();
            while !state.allow_submit {
                state = wake.wait(state).map_err(|_| mock_llm_error(false))?;
            }
            state.active = true;
            Ok(LlmToolboxSubmission {
                job_id: request.job_id.clone(),
                step_id: request.step_id.clone(),
                llm_task_id: format!("interleaving-{}", request.step_id),
                resolved_route: LlmToolboxRoute {
                    channel_id: request
                        .channel_id
                        .clone()
                        .unwrap_or_else(|| "interleaving-channel".to_owned()),
                    model_id: request
                        .model_id
                        .clone()
                        .unwrap_or_else(|| "interleaving-model".to_owned()),
                    definition_fingerprint: request
                        .definition_fingerprint
                        .clone()
                        .unwrap_or_else(|| "e".repeat(64)),
                },
            })
        }

        fn poll(
            &self,
            _trace: &TraceContext,
            job_ref: &LlmToolboxJobRef,
        ) -> Result<LlmToolboxPollResult, DirectIndexLlmError> {
            let (lock, wake) = &*self.state;
            let mut state = lock.lock().map_err(|_| mock_llm_error(false))?;
            state.poll_entered = true;
            wake.notify_all();
            while state.active {
                state = wake.wait(state).map_err(|_| mock_llm_error(false))?;
            }
            Ok(cancelled_release_receipt(job_ref))
        }

        fn cancel(
            &self,
            _trace: &TraceContext,
            job_ref: &LlmToolboxJobRef,
        ) -> Result<LlmToolboxPollResult, DirectIndexLlmError> {
            let (lock, wake) = &*self.state;
            let mut state = lock.lock().map_err(|_| mock_llm_error(false))?;
            state.cancel_count += 1;
            if !state.active {
                return Err(DirectIndexLlmError {
                    code: "llm.workbench.invocation_not_found".to_owned(),
                    retryability: Retryability::Never,
                    retry_after_ms: None,
                });
            }
            state.active = false;
            let receipt = cancelled_release_receipt(job_ref);
            state.cancellation_receipts.push(receipt.clone());
            wake.notify_all();
            Ok(receipt)
        }

        fn interrupt(&self, _job_ref: &LlmToolboxJobRef) {
            if self.interrupt_releases_submit {
                self.release_submit();
            }
        }
    }

    fn cancelled_release_receipt(job_ref: &LlmToolboxJobRef) -> LlmToolboxPollResult {
        LlmToolboxPollResult {
            job_id: job_ref.job_id.clone(),
            step_id: job_ref.step_id.clone(),
            state: LlmToolboxPollState::Cancelled,
            output: None,
            error: None,
            provider_interrupted: Some(true),
            resources_released: Some(true),
            cancellation_diagnostic: Some("llm.ollama_abort_and_unload_completed".to_owned()),
        }
    }

    fn prepared_interleaving_invocation(
        suffix: &str,
    ) -> (ResourceManagerIndexLlmInvocation, TemporaryDirectIndexRoute) {
        let (_, _, checkpoint) = classifier_checkpoint_fixture(false);
        let mut invocation = accepted_classifier_invocation(&checkpoint);
        invocation.phase = ResourceManagerIndexLlmInvocationPhase::Prepared;
        invocation.request.job_id = format!("resource-index-linearization-{suffix}");
        invocation.llm_task_id = None;
        let route = TemporaryDirectIndexRoute {
            provider: TemporaryDirectIndexProvider::OpenAi,
            channel_id: invocation.request.channel_id.clone(),
            model_id: invocation.request.model_id.clone(),
            definition_fingerprint: invocation.request.definition_fingerprint.clone(),
        };
        (invocation, route)
    }

    fn execute_interleaving_invocation(
        llm: InterleavingInvocationLlm,
        invocation: ResourceManagerIndexLlmInvocation,
        route: TemporaryDirectIndexRoute,
        cancel_fence: Option<Arc<AtomicBool>>,
    ) -> (
        Result<Value, DirectIndexExecutionError>,
        MemoryInvocationLedger,
    ) {
        let mut ledger = MemoryInvocationLedger {
            current: Some(invocation),
            fail_mark_accepted_after_cancel_fence: cancel_fence,
            ..MemoryInvocationLedger::default()
        };
        let result = execute_checkpointed_invocation(
            &llm,
            &trace(),
            &route,
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            &mut || Ok(()),
            &mut ledger,
            DirectIndexErrorStage::General,
            30,
        );
        (result, ledger)
    }

    #[test]
    fn cancellation_after_submitting_waits_for_submit_and_releases_the_provider() {
        let llm = InterleavingInvocationLlm::with_submit_released(false);
        let (invocation, route) = prepared_interleaving_invocation("before-submit");
        let mut cancelling = invocation.clone();
        cancelling.phase = ResourceManagerIndexLlmInvocationPhase::Submitting;
        let cancel_fence = Arc::new(AtomicBool::new(false));
        let execution_llm = llm.clone();
        let execution_cancel_fence = Arc::clone(&cancel_fence);
        let execution = std::thread::spawn(move || {
            execute_interleaving_invocation(
                execution_llm,
                invocation,
                route,
                Some(execution_cancel_fence),
            )
        });
        llm.wait_for_submit_entry();

        let cancellation_llm = llm.clone();
        let started = Arc::new(Barrier::new(2));
        let cancellation_started = Arc::clone(&started);
        let cancellation_fence = Arc::clone(&cancel_fence);
        let cancellation = std::thread::spawn(move || {
            cancellation_started.wait();
            cancellation_fence.store(true, Ordering::Release);
            cancel_invocation_and_confirm(&cancellation_llm, &trace(), &cancelling)
        });
        started.wait();
        while !cancel_fence.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(llm.snapshot().1, 0, "cancel must wait behind submit");

        llm.release_submit();
        cancellation
            .join()
            .expect("cancellation thread")
            .expect("confirmed cancellation");
        let (execution_result, ledger) = execution.join().expect("execution thread");
        assert!(execution_result.is_err());
        assert_eq!(
            ledger
                .current()
                .expect("fenced submitting invocation")
                .phase,
            ResourceManagerIndexLlmInvocationPhase::Submitting
        );
        let (submits, cancels, active, receipts) = llm.snapshot();
        assert_eq!((submits, cancels, active), (1, 1, false));
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].resources_released, Some(true));
    }

    #[test]
    fn cancellation_interrupts_a_blocked_host_submit_before_provider_cleanup() {
        let llm = InterleavingInvocationLlm::with_interruptible_submit();
        let (invocation, route) = prepared_interleaving_invocation("interrupt-submit");
        let mut cancelling = invocation.clone();
        cancelling.phase = ResourceManagerIndexLlmInvocationPhase::Submitting;
        let execution_llm = llm.clone();
        let execution = std::thread::spawn(move || {
            execute_interleaving_invocation(execution_llm, invocation, route, None)
        });
        llm.wait_for_submit_entry();

        let started = Instant::now();
        cancel_invocation_and_confirm(&llm, &trace(), &cancelling)
            .expect("blocked submit cancellation");
        assert!(started.elapsed() < Duration::from_secs(1));
        let (execution_result, _) = execution.join().expect("execution thread");
        assert!(execution_result.is_err());
        let (submits, cancels, active, receipts) = llm.snapshot();
        assert_eq!((submits, cancels, active), (1, 1, false));
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].resources_released, Some(true));
    }

    #[test]
    fn cancellation_after_acceptance_releases_the_exact_provider_invocation() {
        let llm = InterleavingInvocationLlm::with_submit_released(true);
        let (invocation, route) = prepared_interleaving_invocation("after-acceptance");
        let mut cancelling = invocation.clone();
        cancelling.phase = ResourceManagerIndexLlmInvocationPhase::Accepted;
        cancelling.llm_task_id = Some("accepted-provider-task".to_owned());
        let execution_llm = llm.clone();
        let execution = std::thread::spawn(move || {
            execute_interleaving_invocation(execution_llm, invocation, route, None)
        });
        llm.wait_for_poll_entry();

        cancel_invocation_and_confirm(&llm, &trace(), &cancelling)
            .expect("accepted invocation cancellation");
        let (execution_result, ledger) = execution.join().expect("execution thread");
        assert!(execution_result.is_err());
        assert_eq!(
            ledger.current().expect("accepted invocation").phase,
            ResourceManagerIndexLlmInvocationPhase::Accepted
        );
        let (submits, cancels, active, receipts) = llm.snapshot();
        assert_eq!((submits, cancels, active), (1, 1, false));
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].provider_interrupted, Some(true));
        assert_eq!(receipts[0].resources_released, Some(true));
    }

    #[test]
    fn invocation_deadline_fence_is_checked_immediately_before_submit() {
        let llm = InterleavingInvocationLlm::with_submit_released(true);
        let (invocation, route) = prepared_interleaving_invocation("deadline-before-submit");
        let mut ledger = MemoryInvocationLedger {
            current: Some(invocation),
            ..MemoryInvocationLedger::default()
        };
        let error = execute_checkpointed_invocation(
            &llm,
            &trace(),
            &route,
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            &mut || {
                Err(llm_execution_error(
                    "resource.index_review_refill_wall_time_exhausted".to_owned(),
                    DirectIndexErrorDisposition::ResumeCurrentInvocation,
                ))
            },
            &mut ledger,
            DirectIndexErrorStage::General,
            30,
        )
        .expect_err("expired invocation must not submit");

        assert_eq!(
            error.code,
            "resource.index_review_refill_wall_time_exhausted"
        );
        assert_eq!(llm.snapshot().0, 0);
        assert_eq!(
            ledger
                .current()
                .expect("prepared invocation retained")
                .phase,
            ResourceManagerIndexLlmInvocationPhase::Prepared
        );
    }

    #[test]
    fn review_refill_cancellation_fence_is_checked_immediately_before_submit() {
        let llm = InterleavingInvocationLlm::with_submit_released(true);
        let (invocation, route) = prepared_interleaving_invocation("refill-cancel-before-submit");
        let mut ledger = MemoryInvocationLedger {
            current: Some(invocation),
            ..MemoryInvocationLedger::default()
        };
        let error = execute_checkpointed_invocation(
            &llm,
            &trace(),
            &route,
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            &mut || {
                Err(llm_execution_error(
                    RESOURCE_INDEX_REVIEW_REFILL_CANCELLED_CODE.to_owned(),
                    DirectIndexErrorDisposition::ControlCancelled,
                ))
            },
            &mut ledger,
            DirectIndexErrorStage::General,
            30,
        )
        .expect_err("cancelled refill must not submit");

        assert_eq!(error.code, RESOURCE_INDEX_REVIEW_REFILL_CANCELLED_CODE);
        assert_eq!(llm.snapshot().0, 0);
        assert_eq!(
            ledger
                .current()
                .expect("prepared invocation retained")
                .phase,
            ResourceManagerIndexLlmInvocationPhase::Prepared
        );
    }

    #[derive(Default)]
    struct FakeReviewRefillClock {
        elapsed: Mutex<Duration>,
    }

    impl ReviewRefillClock for FakeReviewRefillClock {
        fn elapsed(&self) -> Duration {
            *self.elapsed.lock().expect("fake refill clock")
        }

        fn sleep(&self, duration: Duration) {
            let mut elapsed = self.elapsed.lock().expect("fake refill clock");
            *elapsed = elapsed.saturating_add(duration);
        }
    }

    #[test]
    fn refill_deadline_clamps_retry_sleep_and_never_starts_another_submission() {
        let llm = InterleavingInvocationLlm::with_submit_released(true);
        let (invocation, _) = prepared_interleaving_invocation("retry-deadline");
        let mut ledger = MemoryInvocationLedger {
            current: Some(invocation),
            ..MemoryInvocationLedger::default()
        };
        let clock = FakeReviewRefillClock::default();
        let execution_trace = trace();
        let error = execute_review_refill_with_deadline(
            &llm,
            &execution_trace,
            &mut ledger,
            &clock,
            Duration::from_millis(5),
            |ledger| {
                let request = ledger.current().expect("prepared retry request").request;
                ledger.mark_submitting(30)?;
                let submission = llm
                    .submit(&execution_trace, &request)
                    .map_err(|_| checkpoint_error())?;
                ledger.mark_accepted(&submission, 30)?;
                llm.mark_provider_terminal();
                Err(llm_execution_error_with_retry(
                    "resource.index_llm_execution_failed".to_owned(),
                    DirectIndexErrorDisposition::RetryNextInvocation,
                    Some(10),
                ))
            },
            |ledger, _| {
                let invocation = ledger.current.as_mut().ok_or_else(checkpoint_error)?;
                invocation.phase = ResourceManagerIndexLlmInvocationPhase::Prepared;
                invocation.llm_task_id = None;
                invocation.terminal_error_code = None;
                Ok(true)
            },
        )
        .expect_err("deadline must stop the retry loop");

        assert_eq!(
            error.code,
            "resource.index_review_refill_wall_time_exhausted"
        );
        assert_eq!(clock.elapsed(), Duration::from_millis(5));
        assert_eq!(llm.snapshot().0, 1, "no post-deadline submission");
        assert_eq!(
            ledger.current().expect("prepared retry retained").phase,
            ResourceManagerIndexLlmInvocationPhase::Prepared
        );
    }

    #[test]
    fn refill_deadline_cancels_an_active_invocation_with_a_release_receipt() {
        let llm = InterleavingInvocationLlm::with_submit_released(true);
        let (invocation, _) = prepared_interleaving_invocation("active-deadline");
        let mut ledger = MemoryInvocationLedger {
            current: Some(invocation),
            ..MemoryInvocationLedger::default()
        };
        let clock = FakeReviewRefillClock::default();
        let execution_trace = trace();
        let error = execute_review_refill_with_deadline(
            &llm,
            &execution_trace,
            &mut ledger,
            &clock,
            Duration::from_millis(5),
            |ledger| {
                let request = ledger.current().expect("prepared active request").request;
                ledger.mark_submitting(30)?;
                let submission = llm
                    .submit(&execution_trace, &request)
                    .map_err(|_| checkpoint_error())?;
                ledger.mark_accepted(&submission, 30)?;
                Err(llm_execution_error_with_retry(
                    "resource.index_model_still_processing".to_owned(),
                    DirectIndexErrorDisposition::ResumeCurrentInvocation,
                    Some(10),
                ))
            },
            |_, _| Ok(false),
        )
        .expect_err("deadline must cancel the active invocation");

        assert_eq!(
            error.code,
            "resource.index_review_refill_wall_time_exhausted"
        );
        let (submits, cancels, active, receipts) = llm.snapshot();
        assert_eq!((submits, cancels, active), (1, 1, false));
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].provider_interrupted, Some(true));
        assert_eq!(receipts[0].resources_released, Some(true));
    }

    #[test]
    fn refill_group_cancellation_releases_an_active_invocation() {
        let llm = InterleavingInvocationLlm::with_submit_released(true);
        let (invocation, _) = prepared_interleaving_invocation("active-refill-cancel");
        let mut ledger = MemoryInvocationLedger {
            current: Some(invocation),
            ..MemoryInvocationLedger::default()
        };
        let clock = FakeReviewRefillClock::default();
        let execution_trace = trace();
        let error = execute_review_refill_with_deadline(
            &llm,
            &execution_trace,
            &mut ledger,
            &clock,
            Duration::from_secs(1),
            |ledger| {
                let request = ledger.current().expect("prepared active request").request;
                ledger.mark_submitting(30)?;
                let submission = llm
                    .submit(&execution_trace, &request)
                    .map_err(|_| checkpoint_error())?;
                ledger.mark_accepted(&submission, 30)?;
                Err(llm_execution_error(
                    RESOURCE_INDEX_REVIEW_REFILL_CANCELLED_CODE.to_owned(),
                    DirectIndexErrorDisposition::ControlCancelled,
                ))
            },
            |_, _| Ok(false),
        )
        .expect_err("cancelled refill must release its provider invocation");

        assert_eq!(error.code, RESOURCE_INDEX_REVIEW_REFILL_CANCELLED_CODE);
        let (submits, cancels, active, receipts) = llm.snapshot();
        assert_eq!((submits, cancels, active), (1, 1, false));
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].provider_interrupted, Some(true));
        assert_eq!(receipts[0].resources_released, Some(true));
    }

    #[test]
    fn cancellation_confirmation_requires_an_interrupted_provider_receipt() {
        let mut result = LlmToolboxPollResult {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
            state: LlmToolboxPollState::Pending,
            output: None,
            error: None,
            provider_interrupted: Some(false),
            resources_released: Some(false),
            cancellation_diagnostic: Some("llm.provider_abort_in_progress".to_owned()),
        };
        assert!(!cancellation_result_confirms_stop(&result).expect("pending"));

        result.state = LlmToolboxPollState::Cancelled;
        result.provider_interrupted = Some(true);
        result.resources_released = Some(true);
        result.cancellation_diagnostic = Some("llm.ollama_abort_and_unload_completed".to_owned());
        assert!(cancellation_result_confirms_stop(&result).expect("released"));

        result.provider_interrupted = Some(false);
        result.resources_released = Some(false);
        result.cancellation_diagnostic = Some("llm.provider_abort_confirmation_timeout".to_owned());
        let error = cancellation_result_confirms_stop(&result)
            .expect_err("unconfirmed interruption must hold the control transition");
        assert_eq!(error.code, "resource.index_llm_cancel_release_unconfirmed");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::HoldForRecovery
        );
    }

    #[test]
    fn cancellation_confirmation_accepts_only_the_shared_lease_deferral() {
        let mut result = LlmToolboxPollResult {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
            state: LlmToolboxPollState::Cancelled,
            output: None,
            error: None,
            provider_interrupted: Some(true),
            resources_released: Some(false),
            cancellation_diagnostic: Some("llm.ollama_unload_deferred_active_leases".to_owned()),
        };
        assert!(cancellation_result_confirms_stop(&result).expect("deferred shared lease"));

        result.cancellation_diagnostic = Some("llm.ollama_unload_rejected".to_owned());
        assert!(cancellation_result_confirms_stop(&result).is_err());
    }

    fn cancellation_not_found_invocation(
        phase: ResourceManagerIndexLlmInvocationPhase,
    ) -> ResourceManagerIndexLlmInvocation {
        let (_, _, checkpoint) = classifier_checkpoint_fixture(false);
        let mut invocation = accepted_classifier_invocation(&checkpoint);
        invocation.phase = phase;
        invocation.request.step_id = "cancel-not-found".to_owned();
        invocation.llm_task_id = (phase == ResourceManagerIndexLlmInvocationPhase::Accepted)
            .then(|| "accepted-provider-task".to_owned());
        invocation
    }

    #[test]
    fn submitting_not_found_commits_requested_resource_control() {
        let mut ledger = MemoryInvocationLedger {
            current: Some(cancellation_not_found_invocation(
                ResourceManagerIndexLlmInvocationPhase::Submitting,
            )),
            requested_control: Some(ResourceManagerIndexControlState::CancelRequested),
            ..MemoryInvocationLedger::default()
        };

        let error = checkpoint_invocation_control(
            &MockLlm::new(MockMode::DynamicSuccess),
            &trace(),
            &mut ledger,
        )
        .expect_err("the committed operator cancellation remains the loop terminal");

        assert_eq!(error.code, "resource.index_cancelled");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::ControlCancelled
        );
        assert_eq!(
            ledger.committed_control,
            Some(ResourceManagerIndexControlState::Cancelled)
        );
    }

    #[test]
    fn accepted_not_found_still_commits_requested_resource_control() {
        let mut ledger = MemoryInvocationLedger {
            current: Some(cancellation_not_found_invocation(
                ResourceManagerIndexLlmInvocationPhase::Accepted,
            )),
            requested_control: Some(ResourceManagerIndexControlState::CancelRequested),
            ..MemoryInvocationLedger::default()
        };

        let error = checkpoint_invocation_control(
            &MockLlm::new(MockMode::DynamicSuccess),
            &trace(),
            &mut ledger,
        )
        .expect_err("the committed operator cancellation remains the loop terminal");

        assert_eq!(error.code, "resource.index_cancelled");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::ControlCancelled
        );
        assert_eq!(
            ledger.committed_control,
            Some(ResourceManagerIndexControlState::Cancelled)
        );
    }

    #[test]
    fn transient_provider_failures_use_bounded_package_level_retries() {
        for (code, expected) in [
            (
                "resource.index_llm_submit_failed",
                DirectIndexErrorDisposition::ResumeCurrentInvocation,
            ),
            (
                "resource.index_llm_poll_failed",
                DirectIndexErrorDisposition::ResumeCurrentInvocation,
            ),
            (
                "resource.index_llm_timeout",
                DirectIndexErrorDisposition::ResumeCurrentInvocation,
            ),
            (
                "resource.index_model_still_processing",
                DirectIndexErrorDisposition::ResumeCurrentInvocation,
            ),
            (
                "resource.index_llm_execution_failed",
                DirectIndexErrorDisposition::RetryNextInvocation,
            ),
            (
                "resource.index_llm_cancelled",
                DirectIndexErrorDisposition::RetryNextInvocation,
            ),
            (
                "resource.index_llm_submit_ambiguous",
                DirectIndexErrorDisposition::ResumeCurrentInvocation,
            ),
            (
                "resource.index_route_snapshot_failed",
                DirectIndexErrorDisposition::ResumeCurrentInvocation,
            ),
            (
                "resource.index_external_evidence_still_processing",
                DirectIndexErrorDisposition::ResumeCurrentInvocation,
            ),
        ] {
            assert_eq!(execution_error(code).disposition, expected, "{code}");
        }
        assert_eq!(
            execution_error("resource.index_llm_output_invalid").disposition,
            DirectIndexErrorDisposition::Fail
        );
        assert_eq!(retry_delay_ms(1), 2_000);
        assert_eq!(retry_delay_ms(2), 4_000);
        assert!(retry_delay_ms(u32::MAX) <= INDEX_RETRY_MAX_DELAY_MS);
    }

    #[test]
    fn workbench_retry_hint_reaches_the_resource_queue_schedule() {
        let mut envelope =
            llm_error_envelope("llm.web_search.rate_limited", Retryability::Automatic);
        envelope
            .safe_params
            .insert("retry_after_ms".to_owned(), SafeValue::Integer(900_000));
        let llm_error = DirectIndexLlmError::from(Box::new(envelope));
        assert_eq!(llm_error.retry_after_ms, Some(900_000));

        let execution = poll_port_error(llm_error);
        assert_eq!(execution.retry_after_ms, Some(900_000));
        assert_eq!(
            execution.disposition,
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        );
        assert_eq!(retry_schedule_delay_ms(execution.retry_after_ms), 900_000);
        assert_ne!(
            retry_schedule_delay_ms(execution.retry_after_ms),
            INDEX_UNACCEPTED_RETRY_DELAY_MS
        );
        assert_eq!(
            retry_schedule_delay_ms(Some(1)),
            INDEX_RETRY_HINT_MIN_DELAY_MS
        );
        assert_eq!(
            retry_schedule_delay_ms(Some(u64::MAX)),
            SIDECAR_MAX_RETRY_AFTER_MS
        );
    }

    #[test]
    fn length_limited_model_output_is_never_misclassified_as_format_repair() {
        assert!(model_output_budget_exhausted(&json!({
            "data": {
                "text": "",
                "finish_reason": "length",
                "reasoning": "internal reasoning consumed the output allowance"
            },
            "usage": {"output_tokens": 8192}
        })));
        assert!(!model_output_budget_exhausted(&json!({
            "data": {"text": "", "finish_reason": "stop"}
        })));
        assert!(model_output_budget_exhausted(&json!({
            "data": {"text": "{\"schema_id\":\"partial\"}", "finish_reason": "length"}
        })));
        assert!(model_output_budget_exhausted(&json!({
            "data": {"text": "partial", "finish_reason": "max_tokens"}
        })));
        assert!(model_output_budget_exhausted(&json!({
            "data": {"text": "partial", "finish_reason": "max_output_tokens"}
        })));
        assert_eq!(
            execution_error("resource.index_model_output_budget_exhausted").disposition,
            DirectIndexErrorDisposition::Fail
        );
    }

    #[test]
    fn interrupted_inspection_retries_only_while_the_claim_source_is_unchanged() {
        let claim = claim();
        let mut inspection = TemporaryIndexInspection {
            resource_id: claim.source.resource_id,
            credential_revision: claim.source.credential_revision,
            credential_updated_at_unix_ms: claim.resource.credential_updated_at_unix_ms,
            credential_modified_at_unix_ms: claim.source.credential_modified_at_unix_ms,
            credential_size_bytes: claim.source.credential_size_bytes.expect("source size"),
            folder_modified_at_unix_ms: claim.source.folder_modified_at_unix_ms,
            document: None,
        };

        assert_eq!(
            recovery_inspection_decision(&inspection, &claim),
            RecoveryInspectionDecision::Retry
        );

        inspection.folder_modified_at_unix_ms = Some(21);
        assert_eq!(
            recovery_inspection_decision(&inspection, &claim),
            RecoveryInspectionDecision::SourceChanged
        );
    }

    #[test]
    fn crash_recovery_rejects_child_changes_even_when_directory_mtime_is_unchanged() {
        let root = executor_fixture_root("recovery-child-fingerprint");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        let child = root.join("content.bin");
        fs::write(&child, b"initial").expect("initial child");
        let projection = discover_resource_item_candidates_with_fingerprint(&claim.resource, 30)
            .expect("initial mechanical projection");
        let document = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: claim.source.package_name.clone(),
                credential_revision: claim.source.credential_revision,
                folder_modified_at_unix_ms: claim.source.folder_modified_at_unix_ms,
                total_size_bytes: claim.source.total_size_bytes,
                captured_at_unix_ms: 30,
            },
            package_script_facts: projection.resource.script_facts.clone(),
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: projection.resource.items.clone(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: Default::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: claim.run.run_id.clone(),
                pipeline_id: RESOURCE_INDEX_EXECUTION_PIPELINE_ID.to_owned(),
                pipeline_version: 1,
                script_producers: vec![projection.resource.script_facts.extractor_id.clone()],
                semantic_producers: vec![RESOURCE_INDEX_EXECUTION_PIPELINE_ID.to_owned()],
                committed_at_unix_ms: 30,
            },
        };
        document.validate().expect("committed document");
        let request = build_external_evidence_search_request(
            &projection.resource,
            &route(),
            &claim.run.run_id,
            "attempt-1-external-evidence-search",
            &claim.batch.prompt,
        )
        .expect("fixture request");
        claim.run.llm_invocation = Some(ResourceManagerIndexLlmInvocation {
            generation: 1,
            phase: ResourceManagerIndexLlmInvocationPhase::Accepted,
            request,
            llm_task_id: Some("recovery-fixture-task".to_owned()),
            previous_started_steps: 0,
            previous_step_ids: Vec::new(),
            terminal_error_code: None,
            generation_started_at_unix_ms: 30,
            prepared_at_unix_ms: 30,
            context: json!({
                "source_fingerprint": projection.source_fingerprint,
                "source_inspected_at_unix_ms": 30,
            }),
        });
        let inspection = TemporaryIndexInspection {
            resource_id: claim.source.resource_id,
            credential_revision: claim.source.credential_revision + 1,
            credential_updated_at_unix_ms: 31,
            credential_modified_at_unix_ms: Some(31),
            credential_size_bytes: 256,
            folder_modified_at_unix_ms: claim.source.folder_modified_at_unix_ms,
            document: Some(document),
        };
        assert_eq!(
            recovery_inspection_decision(&inspection, &claim),
            RecoveryInspectionDecision::Complete
        );

        let directory_mtime = fs::metadata(&root)
            .and_then(|metadata| metadata.modified())
            .expect("directory mtime before child rewrite");
        fs::write(&child, b"changed-with-different-size").expect("rewrite child in place");
        assert_eq!(
            fs::metadata(&root)
                .and_then(|metadata| metadata.modified())
                .expect("directory mtime after child rewrite"),
            directory_mtime,
            "rewriting a child must not rely on a directory mtime change"
        );
        assert_eq!(
            recovery_inspection_decision(&inspection, &claim),
            RecoveryInspectionDecision::SourceChanged
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn completed_projection_copies_the_persisted_index_stage() {
        let claim = claim();
        let index_stage = yichen_contracts::ResourceIndexStageState {
            execution_mode: yichen_contracts::ResourceIndexStageExecutionMode::Automatic,
            fact_snapshot: Some(yichen_contracts::ResourceIndexFactSnapshot {
                schema_id: yichen_contracts::RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
                schema_version: yichen_contracts::RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
                revision: 1,
                generation: 1,
                credential_revision: claim.source.credential_revision,
                source_fingerprint_sha256: "a".repeat(64),
                item_ids: Vec::new(),
                required_facts: Vec::new(),
                script_values: Vec::new(),
                generated_values: Vec::new(),
                human_overrides: Vec::new(),
                classifications: Vec::new(),
                requires_review: false,
                captured_at_unix_ms: 20,
            }),
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: Default::default(),
        };
        let document = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: claim.source.package_name.clone(),
                credential_revision: claim.source.credential_revision,
                folder_modified_at_unix_ms: claim.source.folder_modified_at_unix_ms,
                total_size_bytes: claim.source.total_size_bytes,
                captured_at_unix_ms: 20,
            },
            package_script_facts: claim.resource.script_facts.clone(),
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: index_stage.clone(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: claim.run.run_id.clone(),
                pipeline_id: RESOURCE_INDEX_EXECUTION_PIPELINE_ID.to_owned(),
                pipeline_version: 1,
                script_producers: vec!["test.extractor".to_owned()],
                semantic_producers: Vec::new(),
                committed_at_unix_ms: 20,
            },
        };
        document.validate().expect("valid staged document");
        let inspection = TemporaryIndexInspection {
            resource_id: claim.source.resource_id,
            credential_revision: claim.source.credential_revision + 1,
            credential_updated_at_unix_ms: 21,
            credential_modified_at_unix_ms: Some(22),
            credential_size_bytes: 130,
            folder_modified_at_unix_ms: claim.source.folder_modified_at_unix_ms,
            document: Some(document),
        };

        let projected =
            projection_from_index_document(&claim, &inspection, 30).expect("project document");
        assert_eq!(projected.index_stage, index_stage);
    }

    #[test]
    fn stage2_accepts_a_physically_committed_stage1_revision_and_rebinds_final_receipts() {
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let (pipeline_snapshot, _, working, pipeline_checkpoint) =
            staged_workbench_search_fixture(&llm);
        let stage1 = pipeline_checkpoint
            .stage1_facts
            .as_ref()
            .expect("Stage 1 binding")
            .clone();
        let mut claim = claim();
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::ClassificationPipeline;
        claim.batch.pipeline_snapshot = Some(pipeline_snapshot.clone());
        claim.source.credential_revision = 2;
        claim.resource.credential_revision = 2;
        let mechanical_input = staged_mechanical_input(&working, &[]).expect("current mechanics");
        let document = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: claim.source.package_name.clone(),
                credential_revision: stage1.fact_snapshot.credential_revision,
                folder_modified_at_unix_ms: claim.source.folder_modified_at_unix_ms,
                total_size_bytes: claim.source.total_size_bytes,
                captured_at_unix_ms: 20,
            },
            package_script_facts: mechanical_input.package_script_facts.clone(),
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: working.items.clone(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: ResourceIndexStageState {
                execution_mode: ResourceIndexStageExecutionMode::Automatic,
                fact_snapshot: Some(stage1.fact_snapshot.clone()),
                boundary_review: Vec::new(),
                review_units: Vec::new(),
                receipts: ResourceIndexStageReceipts {
                    facts: Some(stage1.facts_receipt.clone()),
                    classifications: Vec::new(),
                    knowledge: Vec::new(),
                },
            },
            provenance: ResourceIndexDocumentProvenance {
                run_id: stage1.facts_receipt.run_id.clone(),
                pipeline_id: "resource.fact_stage".to_owned(),
                pipeline_version: 1,
                script_producers: vec![mechanical_input.package_script_facts.extractor_id.clone()],
                semantic_producers: vec!["resource.index.fact_stage".to_owned()],
                committed_at_unix_ms: 20,
            },
        };
        document.validate().expect("valid Stage 1 document");
        let inspection = TemporaryIndexInspection {
            resource_id: claim.source.resource_id,
            credential_revision: claim.source.credential_revision,
            credential_updated_at_unix_ms: claim.resource.credential_updated_at_unix_ms,
            credential_modified_at_unix_ms: claim.source.credential_modified_at_unix_ms,
            credential_size_bytes: claim.source.credential_size_bytes.expect("credential size"),
            folder_modified_at_unix_ms: claim.source.folder_modified_at_unix_ms,
            document: Some(document),
        };
        let (loaded_snapshot, loaded_receipt) = load_verified_stage1_facts_for_classification(
            &inspection,
            &claim,
            &stage1.fact_snapshot.source_fingerprint_sha256,
            &mechanical_input,
        )
        .expect("physical Stage 1 commit remains routable at revision + 1");
        assert_eq!(loaded_snapshot.credential_revision, 1);

        let (classification_options, classification_pipeline_bindings) =
            staged_pipeline_bindings(&pipeline_snapshot);
        let resumed = ResourceStagedIndexCheckpoint::from_completed_facts(
            ResourceStagedClassificationStart {
                run_id: claim.run.run_id.clone(),
                attempt_generation: 1,
                source_fingerprint: loaded_snapshot.source_fingerprint_sha256.clone(),
                credential_revision: claim.source.credential_revision,
                mechanical_input: mechanical_input.clone(),
                field_contracts: compile_resource_fact_field_contracts(&claim.batch.custom_fields)
                    .expect("field contracts"),
                classification_options,
                classification_pipeline_bindings,
                max_output_tokens: claim.batch.default_max_output_tokens,
                fact_snapshot: loaded_snapshot,
                facts_receipt: loaded_receipt,
            },
        )
        .expect("start Stage 2 with current credential and older facts");
        let restarted = ResourceStagedIndexCheckpoint::decode(
            &resumed.encode().expect("durable Stage 2 checkpoint"),
        )
        .expect("restart Stage 2 checkpoint");
        assert_eq!(restarted.credential_revision, 2);
        assert_eq!(
            restarted
                .fact_snapshot
                .as_ref()
                .expect("retained facts")
                .credential_revision,
            1
        );

        let final_state = staged_index_state_for_completed_pipeline(
            &claim,
            &pipeline_snapshot,
            &pipeline_checkpoint,
            40,
        )
        .expect("publish Stage 2 state");
        let rebound = final_state.fact_snapshot.as_ref().expect("rebound facts");
        assert_eq!(
            rebound.credential_revision,
            claim.source.credential_revision
        );
        let rebound_digest = rebound.canonical_sha256().expect("rebound digest");
        assert_eq!(
            final_state
                .receipts
                .facts
                .as_ref()
                .expect("facts receipt")
                .fact_snapshot_sha256,
            rebound_digest
        );
        assert!(
            final_state
                .receipts
                .classifications
                .iter()
                .all(|receipt| receipt.fact_snapshot_sha256 == rebound_digest)
        );
    }

    #[test]
    fn stage2_rejects_a_forged_old_ycr_before_runtime_start() {
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let (_, _, working, pipeline_checkpoint) = staged_workbench_search_fixture(&llm);
        let stage1 = pipeline_checkpoint
            .stage1_facts
            .as_ref()
            .expect("Stage 1 binding");
        let mut claim = claim();
        claim.source.credential_revision = 2;
        claim.resource.credential_revision = 2;
        let mechanical_input = staged_mechanical_input(&working, &[]).expect("current mechanics");
        let mut forged_items = working.items.clone();
        forged_items[0].source_refs[0].relative_ref = "forged.bin".to_owned();
        let forged = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: claim.source.package_name.clone(),
                credential_revision: stage1.fact_snapshot.credential_revision,
                folder_modified_at_unix_ms: claim.source.folder_modified_at_unix_ms,
                total_size_bytes: claim.source.total_size_bytes,
                captured_at_unix_ms: 20,
            },
            package_script_facts: mechanical_input.package_script_facts.clone(),
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: forged_items,
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: ResourceIndexStageState {
                execution_mode: ResourceIndexStageExecutionMode::Automatic,
                fact_snapshot: Some(stage1.fact_snapshot.clone()),
                boundary_review: Vec::new(),
                review_units: Vec::new(),
                receipts: ResourceIndexStageReceipts {
                    facts: Some(stage1.facts_receipt.clone()),
                    classifications: Vec::new(),
                    knowledge: Vec::new(),
                },
            },
            provenance: ResourceIndexDocumentProvenance {
                run_id: stage1.facts_receipt.run_id.clone(),
                pipeline_id: "resource.fact_stage".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["test.extractor".to_owned()],
                semantic_producers: Vec::new(),
                committed_at_unix_ms: 20,
            },
        };
        let inspection = TemporaryIndexInspection {
            resource_id: claim.source.resource_id,
            credential_revision: claim.source.credential_revision,
            credential_updated_at_unix_ms: claim.resource.credential_updated_at_unix_ms,
            credential_modified_at_unix_ms: claim.source.credential_modified_at_unix_ms,
            credential_size_bytes: claim.source.credential_size_bytes.expect("credential size"),
            folder_modified_at_unix_ms: claim.source.folder_modified_at_unix_ms,
            document: Some(forged),
        };
        assert!(
            load_verified_stage1_facts_for_classification(
                &inspection,
                &claim,
                &stage1.fact_snapshot.source_fingerprint_sha256,
                &mechanical_input,
            )
            .is_err(),
            "an old document whose mechanical items drifted must fail closed"
        );
    }

    fn normalized_output(text: &str) -> Value {
        json!({"data": {"text": text}, "artifacts": [], "usage": null})
    }

    fn mock_llm_error(retryable: bool) -> DirectIndexLlmError {
        DirectIndexLlmError {
            code: "llm.workbench.mock_failure".to_owned(),
            retryability: if retryable {
                Retryability::Automatic
            } else {
                Retryability::Never
            },
            retry_after_ms: None,
        }
    }

    fn llm_error_envelope(code: &str, retryability: Retryability) -> ErrorEnvelope {
        ErrorEnvelope::new(
            code,
            if retryability == Retryability::Automatic {
                ErrorCategory::DependencyUnavailable
            } else {
                ErrorCategory::Validation
            },
            format!("error.{code}"),
            retryability,
            ErrorSeverity::Error,
            "a".repeat(32),
        )
        .expect("valid mock LLM error")
    }

    fn trace() -> TraceContext {
        TraceContext::root("a".repeat(32), "b".repeat(16)).expect("trace")
    }

    fn route() -> TemporaryDirectIndexRoute {
        TemporaryDirectIndexRoute {
            provider: TemporaryDirectIndexProvider::OpenAi,
            channel_id: Some("openai".to_owned()),
            model_id: Some("gpt-test".to_owned()),
            definition_fingerprint: Some("a".repeat(64)),
        }
    }

    fn executor_fixture_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "yichen-resource-index-executor-{label}-{}",
            std::process::id()
        ))
    }

    fn wait_for_directory_modified_stamp(path: &Path) {
        let started = Instant::now();
        let mut previous = fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .expect("directory modified stamp");
        let mut stable_checks = 0_u8;
        loop {
            std::thread::sleep(Duration::from_millis(20));
            let current = fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .expect("directory modified stamp");
            if current == previous {
                stable_checks = stable_checks.saturating_add(1);
                if stable_checks == 5 {
                    return;
                }
            } else {
                previous = current;
                stable_checks = 0;
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "directory modified stamp did not settle"
            );
        }
    }

    fn claim_with_real_source(root: &Path) -> ResourceManagerIndexClaim {
        fs::create_dir_all(root).expect("source root");
        let credential_file_name = yichen_resource::ResourceManagerCredentialAcquirer::new()
            .acquire_managed(root)
            .expect("valid managed credential");
        let credential = root.join(&credential_file_name);
        let mut claim = claim();
        let package_name = root
            .file_name()
            .and_then(|name| name.to_str())
            .expect("source root name")
            .to_owned();
        claim.resource.package_name = package_name.clone();
        claim.resource.absolute_folder_path = root.to_string_lossy().into_owned();
        claim.resource.credential_absolute_path = credential.to_string_lossy().into_owned();
        claim.resource.credential_file_name = credential_file_name;
        claim.source.package_name = package_name;
        claim
            .resource
            .validate()
            .expect("claim with real source is valid");
        claim
    }

    fn inflate_frozen_plan_llm_work(
        plan: &mut ResourceIndexPipelineCompiledPlan,
        target_llm_work: usize,
    ) {
        let template = plan
            .steps
            .iter()
            .find(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
            .cloned()
            .expect("item plan LLM template");
        let current_llm_work = plan
            .steps
            .iter()
            .filter(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
            .count();
        assert!(current_llm_work <= target_llm_work);
        for index in current_llm_work..target_llm_work {
            let mut step = template.clone();
            step.node_id = format!("budget_runtime_{index:02}");
            step.dependency_node_ids.clear();
            step.incoming_edges.clear();
            plan.steps.push(step);
        }
        for (ordinal, step) in plan.steps.iter_mut().enumerate() {
            step.ordinal = ordinal as u16;
        }
    }

    fn claim() -> ResourceManagerIndexClaim {
        let resource = ResourceManagerResourceInfo {
            entry_id: "entry-direct-index".to_owned(),
            resource_id: 7,
            record_revision: 3,
            package_name: "Direct index fixture".to_owned(),
            absolute_folder_path: "C:\\Library\\Fixture".to_owned(),
            credential_absolute_path: "C:\\Library\\Fixture\\fixture.ycr".to_owned(),
            credential_file_name: "fixture.ycr".to_owned(),
            credential_revision: 1,
            credential_updated_at_unix_ms: 10,
            credential_modified_at_unix_ms: Some(11),
            credential_size_bytes: Some(128),
            status: ResourceManagerIndexStatus::Indexing,
            source_issue: None,
            index_execution: yichen_contracts::ResourceManagerIndexExecution {
                attempt_count: 1,
                ..Default::default()
            },
            total_size_bytes: Some(1_024),
            is_latest: None,
            category: None,
            keywords: Vec::new(),
            item_count: 0,
            item_summary: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            index_document_revision: None,
            index_stage: Default::default(),
            script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: Some(20),
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(1_024),
                observed_at_unix_ms: 20,
                extractor_id: "test.extractor".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            llm_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: Vec::new(),
            user_metadata_by_item_id: Default::default(),
            icon_descriptors_by_item_id: Default::default(),
            information_preview_by_item_id: Default::default(),
            stage2_admissions: Vec::new(),
            indexed_at_unix_ms: None,
            update_detected: None,
            knowledge_indexed: false,
            information_indexed: false,
        };
        ResourceManagerIndexClaim {
            owner_id: "owner-direct-index".to_owned(),
            runtime_session_id: "resource-runtime-test".to_owned(),
            batch: ResourceManagerIndexBatch {
                batch_id: "resource-index-batch-test".to_owned(),
                prompt: "Prefer user-facing descriptions".to_owned(),
                engine_selector: yichen_contracts::ResourceIndexBatchEngineSelector::Legacy,
                stage1_direct_prompt_catalog: None,
                execution_mode: yichen_contracts::ResourceIndexStageExecutionMode::LegacyMonolith,
                stage_workflow: None,
                fact_review_rerun: None,
                stage1_direct_target_plan: None,
                fact_reindex_entries: Vec::new(),
                scheme_revision: 1,
                default_max_output_tokens:
                    yichen_contracts::RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
                custom_fields: Vec::new(),
                prompt_catalog: None,
                pipeline_snapshot: None,
                execution_snapshot: ResourceIndexExecutionSnapshot::frozen(
                    &ResourceIndexExecutionBinding {
                        target_id: yichen_contracts::RESOURCE_INDEX_EXECUTION_TARGET_ID.to_owned(),
                        intent: yichen_contracts::ResourceIndexModelBindingIntent::Explicit {
                            channel_id: "openai".to_owned(),
                            model_id: "gpt-test".to_owned(),
                        },
                        revision: 1,
                        updated_at_unix_ms: 20,
                    },
                    "b".repeat(64),
                    LlmToolboxRoute {
                        channel_id: "openai".to_owned(),
                        model_id: "gpt-test".to_owned(),
                        definition_fingerprint: "a".repeat(64),
                    },
                ),
                resolved_llm_route: None,
                force: false,
                stage1_structure_only: false,
                status: ResourceManagerIndexRunStatus::Running,
                resource_count: 1,
                created_at_unix_ms: 20,
                updated_at_unix_ms: 21,
            },
            run: ResourceManagerIndexRun {
                run_id: "resource-index-run-test".to_owned(),
                batch_id: "resource-index-batch-test".to_owned(),
                entry_id: resource.entry_id.clone(),
                expected_revision: 1,
                status: ResourceManagerIndexRunStatus::Running,
                error_code: None,
                llm_invocation: None,
                stage1_direct_target_plan: None,
                created_at_unix_ms: 20,
                updated_at_unix_ms: 21,
            },
            source: ResourceManagerIndexClaimSource {
                entry_id: resource.entry_id.clone(),
                resource_id: resource.resource_id,
                staged_record_revision: 2,
                claimed_record_revision: resource.record_revision,
                package_name: resource.package_name.clone(),
                credential_revision: resource.credential_revision,
                credential_modified_at_unix_ms: resource.credential_modified_at_unix_ms,
                credential_size_bytes: resource.credential_size_bytes,
                folder_modified_at_unix_ms: resource.script_facts.folder_modified_at_unix_ms,
                total_size_bytes: resource.total_size_bytes,
                semantic_source_sha256: None,
            },
            worker_id: "resource-index-worker-test".to_owned(),
            lease_expires_at_unix_ms: 30_000,
            stage1_started_at_unix_ms: None,
            resource,
        }
    }

    #[test]
    fn stage1_direct_session_accepts_the_frozen_automatic_batch_contract() {
        let mut claim = claim();
        claim.batch.prompt.clear();
        claim.batch.engine_selector = ResourceIndexBatchEngineSelector::Stage1DirectV1;
        claim.stage1_started_at_unix_ms = Some(20);
        claim.batch.stage1_direct_prompt_catalog =
            Some(yichen_contracts::default_resource_stage1_direct_prompt_catalog());
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::Automatic;
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("direct pipeline snapshot"),
        );

        let session = build_stage1_direct_session_for_claim(
            &claim,
            "stage1-direct-contract-test".to_owned(),
            "c".repeat(64),
            30,
        )
        .expect("automatic direct batch creates a session");
        assert_eq!(session.status, ResourceStage1SessionStatus::Queued);

        claim.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        assert_eq!(
            build_stage1_direct_session_for_claim(
                &claim,
                "stage1-direct-legacy-mode".to_owned(),
                "d".repeat(64),
                31,
            ),
            Err("resource.stage1_direct_claim_invalid")
        );
    }

    #[test]
    fn new_staged_run_indexes_the_boundary_before_facts_and_persists_review() {
        let root = executor_fixture_root("boundary-first-review");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        fs::write(root.join("visible-resource.zip"), b"resource").expect("visible resource");
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        claim.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let llm = MockLlm::new(MockMode::BoundaryReview);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };
        let completion = execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("boundary-first staged result");

        let submitted = llm.submitted.lock().expect("submitted calls");
        assert_eq!(submitted.len(), 1);
        assert!(submitted[0].step_id.contains("-boundary-"));
        assert_eq!(
            submitted[0].parameters.pointer("/features/thinking"),
            Some(&json!(false)),
            "resource boundary requests disable thinking at the request level"
        );
        assert!(submitted[0].parameters.get("provider_options").is_none());
        let boundary_payload = submitted[0]
            .input
            .pointer("/messages/1/content")
            .and_then(serde_json::Value::as_str)
            .and_then(|content| serde_json::from_str::<serde_json::Value>(content).ok())
            .expect("compiled boundary payload");
        assert_eq!(
            boundary_payload.pointer("/task_identity/task"),
            Some(&json!("decide_current_entry_role"))
        );
        assert!(matches!(
            completion,
            DirectIndexExecutionCompletion::Stage1ReviewReady
        ));
        assert!(ledger.current().is_none());
        assert_eq!(ledger.pending_reviews.len(), 1);
        let yichen_resource::ResourceIndexPendingReviewBody::Boundary(boundary) =
            &ledger.pending_reviews[0].body
        else {
            panic!("boundary review expected");
        };
        assert_eq!(boundary.review_entries.len(), 1);
        assert_eq!(
            boundary.review_entries[0].boundary_relative_path,
            "visible-resource.zip"
        );
        assert!(
            boundary
                .review_entries
                .iter()
                .all(|entry| entry.boundary_relative_path != ".")
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn staged_candidate_names_preserve_source_priority_while_deduplicating() {
        assert_eq!(
            staged_candidate_names([
                "CPU-Z".to_owned(),
                " cpuz ".to_owned(),
                "CPU-Z".to_owned(),
                "Resource package".to_owned(),
            ]),
            vec![
                "CPU-Z".to_owned(),
                "cpuz".to_owned(),
                "Resource package".to_owned(),
            ]
        );
    }

    #[test]
    fn staged_mechanical_input_keeps_package_context_out_of_item_identity() {
        let mut working = claim().resource;
        let mut resource_item = item(1);
        resource_item.llm_semantics.name = Some("CPU-Z".to_owned());
        resource_item.source_labels = vec!["cpu-z_2.16.zip".to_owned()];
        resource_item.source_refs = vec![ResourceManagerSourceRef {
            relative_ref: "cpu-z_2.16.zip".to_owned(),
            role: "primary".to_owned(),
        }];
        working.items = vec![resource_item];

        let input = staged_mechanical_input(&working, &[]).expect("mechanical input");

        assert_eq!(
            input.items[0].candidate_names,
            vec![
                "CPU-Z".to_owned(),
                "cpu-z_2.16.zip".to_owned(),
                "cpu-z_2.16".to_owned(),
            ]
        );
        assert_eq!(input.package_candidate_names, vec![working.package_name]);
    }

    #[test]
    fn staged_mechanical_input_sends_only_ten_shallow_child_names_and_the_true_total() {
        let root = executor_fixture_root("direct-child-prompt-context");
        let _ = fs::remove_dir_all(&root);
        let claim = claim_with_real_source(&root);
        let collection = root.join("Collection");
        fs::create_dir_all(&collection).expect("collection directory");
        for index in 0..12 {
            fs::write(collection.join(format!("entry-{index:02}.txt")), b"x")
                .expect("shallow child");
        }
        let modified_at_unix_ms = fs::metadata(&collection)
            .expect("collection metadata")
            .modified()
            .ok()
            .and_then(|value| value.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|value| u64::try_from(value.as_millis()).ok())
            .expect("collection modification time");
        let mut resource_item = item(1);
        resource_item.source_labels = vec!["Collection".to_owned()];
        resource_item.boundary_kind = Some(ResourceBoundaryKind::Directory);
        resource_item.source_refs = vec![ResourceManagerSourceRef {
            relative_ref: "Collection".to_owned(),
            role: "resource_boundary".to_owned(),
        }];
        resource_item.script_facts = ResourceManagerItemScriptFacts {
            total_size_bytes: 0,
            modified_at_unix_ms: Some(modified_at_unix_ms),
            inspected_at_unix_ms: 50,
            detected_formats: Vec::new(),
            facets: Vec::new(),
            completeness: ResourceManagerFactCompleteness::Complete,
            lightweight_technical: Some(
                yichen_contracts::ResourceManagerItemLightweightTechnicalFacts {
                    kind: yichen_contracts::ResourceBoundaryEntryKind::Directory,
                    file_extension: None,
                    file_size_bytes: None,
                    modified_at_unix_ms: Some(modified_at_unix_ms),
                    direct_child_count: Some(12),
                    probe_version: 1,
                    source_fingerprint_sha256: "a".repeat(64),
                },
            ),
        };
        let mut working = claim.resource;
        working.items = vec![resource_item];
        working.item_count = 1;

        let mechanical = staged_mechanical_input(&working, &[]).expect("shallow prompt context");
        assert_eq!(mechanical.items[0].direct_child_total_count, Some(12));
        assert_eq!(
            mechanical.items[0].direct_child_name_sample,
            (0..10)
                .map(|index| format!("entry-{index:02}.txt"))
                .collect::<Vec<_>>()
        );
        assert!(
            serde_json::to_value(&working)
                .expect("resource projection")
                .pointer("/items/0/direct_child_name_sample")
                .is_none(),
            "prompt-only child names must not enter the resource credential projection"
        );
        working.items[0]
            .script_facts
            .lightweight_technical
            .as_mut()
            .expect("directory technical facts")
            .direct_child_count = Some(11);
        assert_eq!(
            staged_mechanical_input(&working, &[])
                .expect_err("a changed directory must not receive stale prompt context")
                .code,
            "resource.index_source_changed"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn exhausted_boundary_provider_failures_freeze_red_review_instead_of_batch_failure() {
        let root = executor_fixture_root("boundary-provider-failure-review");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        fs::write(root.join("visible-resource.zip"), b"resource").expect("visible resource");
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        claim.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let llm = MockLlm::new(MockMode::PollFailedAutomatic);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };
        let completion = execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("provider failure must degrade to mandatory boundary review");

        assert!(matches!(
            completion,
            DirectIndexExecutionCompletion::Stage1ReviewReady
        ));
        assert_eq!(
            llm.submitted.lock().expect("submitted calls").len(),
            yichen_resource::staged_execution_envelope::RESOURCE_STAGED_BOUNDARY_ATTEMPTS
        );
        let yichen_resource::ResourceIndexPendingReviewBody::Boundary(boundary) =
            &ledger.pending_reviews[0].body
        else {
            panic!("provider failure must create a boundary review unit");
        };
        assert!(!boundary.review_entries.is_empty());
        assert!(ledger.current().is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn fact_units_commit_independently_resume_second_and_finish_review_ready() {
        let root = executor_fixture_root("fact-unit-review-ready");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        fs::write(root.join("first-resource.zip"), b"first").expect("first resource");
        fs::write(root.join("second-resource.zip"), b"second").expect("second resource");
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        claim.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let credential_before =
            fs::read(&claim.resource.credential_absolute_path).expect("credential before");
        let llm = MockLlm::new(MockMode::BoundaryItemThenInvalidFacts);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            fail_after_review_enqueue: true,
            ..MemoryInvocationLedger::default()
        };

        let interrupted = execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("simulated process loss follows the first atomic enqueue");
        assert_eq!(
            interrupted.code,
            "resource.index_test_interrupted_after_review_enqueue"
        );
        assert_eq!(ledger.pending_reviews.len(), 1);
        let first_fact = ledger.pending_reviews[0]
            .as_fact()
            .expect("first fact unit");
        assert!(
            first_fact
                .fact_snapshot
                .script_values
                .iter()
                .all(|fact| fact.item_id.is_some()),
            "the first unit must not own package-scoped facts"
        );
        let next_invocation = ledger.current().expect("second unit prepared atomically");
        assert_eq!(
            next_invocation.phase,
            ResourceManagerIndexLlmInvocationPhase::Prepared
        );
        let next_envelope = decode_resource_staged_execution_envelope(&next_invocation.context)
            .expect("next unit envelope");
        assert!(matches!(
            next_envelope.phase,
            ResourceStagedExecutionPhase::FactUnitsV4 {
                current_unit_index: 1,
                ..
            }
        ));

        let completion = execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            60,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("resume from the second unit");
        assert!(matches!(
            completion,
            DirectIndexExecutionCompletion::Stage1ReviewReady
        ));
        assert!(ledger.current().is_none());
        assert_eq!(ledger.pending_reviews.len(), 2);
        let final_fact = ledger.pending_reviews[1]
            .as_fact()
            .expect("final fact unit");
        assert!(
            final_fact
                .fact_snapshot
                .generated_values
                .iter()
                .all(|fact| fact.item_id.is_some()),
            "V4 model output commits only item-scoped facts"
        );
        assert!(
            final_fact
                .fact_snapshot
                .script_values
                .iter()
                .any(|fact| fact.item_id.is_none()),
            "the deterministic final unit owns the package-level script facts"
        );
        let mut unit_ids = BTreeSet::new();
        for payload in &ledger.pending_reviews {
            let yichen_resource::ResourceIndexPendingReviewBody::Fact(fact) = &payload.body else {
                panic!("fact unit expected");
            };
            assert_eq!(fact.review_unit.item_ids.len(), 1);
            assert!(fact.fact_snapshot.requires_review);
            assert!(unit_ids.insert(fact.review_unit.unit_id.clone()));
        }
        let submitted = llm.submitted.lock().expect("submitted calls");
        assert!(submitted.iter().all(|request| {
            request.parameters.pointer("/features/thinking") == Some(&json!(false))
                && request.parameters.get("provider_options").is_none()
        }));
        let mut fact_jobs = BTreeMap::<String, usize>::new();
        for request in submitted
            .iter()
            .filter(|request| !request.step_id.contains("-boundary-"))
        {
            *fact_jobs.entry(request.job_id.clone()).or_default() += 1;
            assert!(
                request.parameters.get("continuation").is_none(),
                "each business step must be a fresh Workbench job"
            );
            assert_eq!(request.parameters.get("temperature"), Some(&json!(0.7)));
            assert_eq!(
                request.parameters.pointer("/features/thinking"),
                Some(&json!(false)),
                "resource fact jobs disable thinking without changing Workbench defaults"
            );
            assert_eq!(
                request
                    .input
                    .pointer("/messages")
                    .and_then(Value::as_array)
                    .map(Vec::len),
                Some(2),
                "every isolated job carries the current system contract and checkpoint projection"
            );
            let payload = request
                .input
                .pointer("/messages/1/content")
                .and_then(Value::as_str)
                .and_then(|content| serde_json::from_str::<Value>(content).ok())
                .expect("isolated business-step payload");
            assert!(
                payload
                    .pointer("/untrusted_source_data/previous_output")
                    .is_none(),
                "prior model text is never copied into a new Workbench job"
            );
        }
        assert_eq!(
            fact_jobs.len(),
            12,
            "two items each use at most two fresh jobs across three field groups"
        );
        assert!(fact_jobs.values().all(|count| *count == 1));
        assert!(
            llm.web_search_calls
                .lock()
                .expect("resource-side search calls")
                .is_empty(),
            "Stage 1 V4 delegates search capability to the Workbench"
        );
        assert_eq!(
            llm.release_calls
                .lock()
                .expect("research session release calls")
                .iter()
                .filter(|request| request.job_id.starts_with("resource-fact-v4-"))
                .count(),
            12,
            "every isolated business-step job is released after its output checkpoint"
        );
        assert_eq!(
            fs::read(&claim.resource.credential_absolute_path).expect("credential after"),
            credential_before,
            "Stage 1 review-ready execution must never write the legacy credential document"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn package_reference_context_is_identity_only_and_trust_labeled() {
        let known =
            |field_id: &str, value: serde_json::Value| yichen_contracts::ResourceIndexFieldValue {
                field_id: field_id.to_owned(),
                status: yichen_contracts::ResourceIndexFieldValueStatus::Known,
                values: vec![value],
                evidence_urls: vec!["https://example.test/must-not-propagate".to_owned()],
            };
        let mut snapshot = ResourceIndexFactSnapshot {
            item_ids: vec!["item-001".to_owned()],
            ..ResourceIndexFactSnapshot::default()
        };
        snapshot
            .generated_values
            .push(yichen_contracts::ResourceIndexGeneratedFactValue {
                item_id: Some("item-001".to_owned()),
                value: known("fact.aliases", json!("Known alias")),
                ..yichen_contracts::ResourceIndexGeneratedFactValue::default()
            });
        snapshot
            .generated_values
            .push(yichen_contracts::ResourceIndexGeneratedFactValue {
                item_id: Some("item-001".to_owned()),
                value: known("fact.creators", json!("Must not leak")),
                ..yichen_contracts::ResourceIndexGeneratedFactValue::default()
            });
        snapshot
            .generated_values
            .push(yichen_contracts::ResourceIndexGeneratedFactValue {
                item_id: Some("item-001".to_owned()),
                value: yichen_contracts::ResourceIndexFieldValue {
                    field_id: "fact.origin_regions".to_owned(),
                    status: yichen_contracts::ResourceIndexFieldValueStatus::Unknown,
                    ..yichen_contracts::ResourceIndexFieldValue::default()
                },
                ..yichen_contracts::ResourceIndexGeneratedFactValue::default()
            });
        snapshot
            .human_overrides
            .push(yichen_contracts::ResourceIndexHumanFactOverride {
                item_id: Some("item-001".to_owned()),
                value: known("fact.chinese_names", json!("中文名")),
                ..yichen_contracts::ResourceIndexHumanFactOverride::default()
            });
        snapshot
            .script_values
            .push(yichen_contracts::ResourceIndexScriptFactValue {
                item_id: Some("item-001".to_owned()),
                value: known("fact.official_original_names", json!("Must not leak")),
                ..yichen_contracts::ResourceIndexScriptFactValue::default()
            });

        let candidate =
            extend_package_reference_context(&[], &snapshot).expect("candidate context");
        assert_eq!(candidate.len(), 1);
        assert_eq!(
            candidate[0].trust,
            ResourceFactPackageReferenceTrust::CurrentRunCandidate
        );
        assert_eq!(
            candidate[0]
                .fields
                .iter()
                .map(|field| field.field_id.as_str())
                .collect::<Vec<_>>(),
            vec!["fact.aliases", "fact.chinese_names"]
        );
        assert!(
            candidate[0]
                .fields
                .iter()
                .all(|field| field.evidence_urls.is_empty())
        );

        let mut resource = claim().resource;
        let mut reviewed = item(1);
        reviewed.llm_semantics.names.official_original_names =
            vec!["Stale automatic title".to_owned()];
        let mut excluded = item(2);
        excluded.llm_semantics.names.official_original_names = vec!["Excluded title".to_owned()];
        resource.items = vec![reviewed, excluded];
        let mut published_snapshot = ResourceIndexFactSnapshot {
            item_ids: vec!["item-001".to_owned(), "item-002".to_owned()],
            ..ResourceIndexFactSnapshot::default()
        };
        published_snapshot.generated_values.push(
            yichen_contracts::ResourceIndexGeneratedFactValue {
                item_id: Some("item-001".to_owned()),
                value: known(
                    "fact.official_original_names",
                    json!("Wrong automatic title"),
                ),
                ..yichen_contracts::ResourceIndexGeneratedFactValue::default()
            },
        );
        published_snapshot
            .human_overrides
            .push(yichen_contracts::ResourceIndexHumanFactOverride {
                item_id: Some("item-001".to_owned()),
                value: known(
                    "fact.official_original_names",
                    json!("Correct reviewed title"),
                ),
                ..yichen_contracts::ResourceIndexHumanFactOverride::default()
            });
        resource.index_stage.fact_snapshot = Some(published_snapshot);
        resource.index_stage.review_units = vec![yichen_contracts::ResourceIndexFactReviewUnit {
            item_ids: vec!["item-001".to_owned()],
            status: yichen_contracts::ResourceIndexFactReviewUnitStatus::Reviewed,
            ..yichen_contracts::ResourceIndexFactReviewUnit::default()
        }];
        let reviewed_context =
            reviewed_package_reference_context(&resource, &BTreeSet::from(["item-002".to_owned()]));
        assert_eq!(reviewed_context.len(), 1);
        assert_eq!(
            reviewed_context[0].trust,
            ResourceFactPackageReferenceTrust::ReviewedPublished
        );
        assert_eq!(reviewed_context[0].item_id, "item-001");
        assert_eq!(
            reviewed_context[0].fields[0].values,
            vec![json!("Correct reviewed title")]
        );
    }

    #[test]
    fn containing_group_keeps_formal_items_as_independent_fact_units() {
        let root = executor_fixture_root("fact-unit-containing-group");
        let _ = fs::remove_dir_all(&root);
        let group = root.join("artbooks");
        fs::create_dir_all(&group).expect("group directory");
        fs::write(group.join("volume-one.zip"), b"one").expect("first grouped resource");
        fs::write(group.join("volume-two.zip"), b"two").expect("second grouped resource");
        fs::write(root.join("standalone-game.zip"), b"game").expect("standalone resource");
        wait_for_directory_modified_stamp(&group);
        let mut claim = claim_with_real_source(&root);
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        claim.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let llm = MockLlm::new(MockMode::BoundaryItemThenInvalidFacts);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };

        let completion = execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("grouped and standalone units complete independently");
        assert!(matches!(
            completion,
            DirectIndexExecutionCompletion::Stage1ReviewReady
        ));
        assert!(ledger.current().is_none());
        assert_eq!(ledger.pending_reviews.len(), 3);

        let mut unit_sizes = Vec::new();
        let mut grouped_unit_count = 0;
        for payload in &ledger.pending_reviews {
            let yichen_resource::ResourceIndexPendingReviewBody::Fact(fact) = &payload.body else {
                panic!("fact review expected");
            };
            unit_sizes.push(fact.review_unit.item_ids.len());
            if fact.review_unit.containing_group.as_deref() == Some("artbooks") {
                grouped_unit_count += 1;
                assert_eq!(fact.review_unit.item_ids.len(), 1);
                assert_eq!(fact.items.len(), 1);
            }
        }
        unit_sizes.sort_unstable();
        assert_eq!(unit_sizes, vec![1, 1, 1]);
        assert_eq!(grouped_unit_count, 2);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn provider_transport_failure_preserves_the_original_workbench_error() {
        let root = executor_fixture_root("fact-unit-transport-failure");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        fs::write(root.join("resource.zip"), b"resource").expect("resource");
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        claim.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let llm = MockLlm::new(MockMode::BoundaryItemThenPollFailedFacts);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };
        let error = execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("a terminal Workbench transport failure must remain visible");
        assert_eq!(error.code, "llm.provider.transport_failed");
        assert_ne!(error.code, "resource.fact_research_v4_unit_discarded");
        assert!(ledger.pending_reviews.is_empty());
        assert!(
            llm.web_search_calls
                .lock()
                .expect("resource-side search calls")
                .is_empty()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn only_terminal_model_task_failures_consume_v4_business_steps() {
        for code in [
            "llm.agent_progress_exhausted",
            "llm.artifact_limit_exceeded",
            "llm.final_output_missing",
            "llm.model_control_message_echoed",
            "llm.protocol_corrections_exhausted",
            "llm.provider_native_search_not_performed",
            "llm.provider_tool_call_forbidden",
            "llm.required_web_search_not_used",
            "llm.result_too_large",
            "llm.task_complete_invalid",
            "llm.task_file_not_authorized",
            "llm.terminal_tool_required",
            "llm.tool_arguments_invalid",
            "llm.tool_budget_exhausted",
            "llm.tool_call_id_reused",
            "llm.tool_no_progress",
            "llm.tool_request_invalid",
            "llm.tool_session_too_large",
            "llm.tool_unknown",
        ] {
            assert!(terminal_model_task_failure_code(code), "{code}");
        }
        for code in [
            "llm.generation_timeout",
            "llm.provider_generation_timeout",
            "llm.provider_response_invalid.no_output",
            "llm.provider_native_search_response_invalid",
            "llm.tool_not_available",
            "llm.tool_result_invalid",
            "llm.tool_result_too_large",
            "llm.tool_session_invalid",
            "llm.tool_timeout",
            "llm.workbench.channel_credential_missing",
            "llm.workbench.channel_unavailable",
            "llm.workbench.model_operation_unavailable",
            "llm.web_search_capability_unavailable",
            "llm.provider_unreachable",
            "llm.provider_request_failed",
            "llm.request_cancelled",
            "resource.index_invocation_checkpoint_invalid",
            "resource.index_accepted_invocation_not_found",
        ] {
            assert!(!terminal_model_task_failure_code(code), "{code}");
        }
    }

    #[test]
    fn obsolete_fact_research_checkpoint_freezes_exactly_and_reindex_overwrites_it() {
        let root = executor_fixture_root("obsolete-fact-research-checkpoint");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        fs::write(root.join("resource.zip"), b"resource").expect("resource");
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        claim.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let failing_llm = MockLlm::new(MockMode::BoundaryItemThenPollFailedFacts);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };
        execute_staged_index(
            &failing_llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("leave one uncommitted fact checkpoint");

        let obsolete_job_id = {
            let invocation = ledger.current.as_mut().expect("persisted invocation");
            invocation.context["phase"]["checkpoint"]["engine_version"] = json!(4);
            assert!(invocation_has_obsolete_fact_research_checkpoint(invocation));
            invocation.request.job_id.clone()
        };
        let healthy_llm = MockLlm::new(MockMode::BoundaryItemThenInvalidFacts);
        let error = execute_staged_index(
            &healthy_llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            60,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("obsolete engine is never resumed");
        assert_eq!(
            error.code,
            yichen_resource::fact_research_v4::RESOURCE_FACT_RESEARCH_ENGINE_OBSOLETE_CODE
        );
        assert!(
            healthy_llm
                .submitted
                .lock()
                .expect("healthy submissions")
                .is_empty(),
            "an obsolete checkpoint cannot submit or reinterpret any work"
        );
        let obsolete_invocation = ledger.current.clone().expect("obsolete invocation");
        let mut invalid_current = obsolete_invocation.clone();
        invalid_current.context["phase"]["checkpoint"]["engine_version"] =
            json!(yichen_resource::fact_research_v4::RESOURCE_FACT_RESEARCH_V4_ENGINE_VERSION);
        invalid_current.context["phase"]["checkpoint"]
            .as_object_mut()
            .expect("checkpoint")
            .remove("start");
        ledger.current = Some(invalid_current);
        let invalid_error = execute_staged_index(
            &healthy_llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            65,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("a corrupt current checkpoint is not legacy work");
        assert_eq!(
            invalid_error.code,
            yichen_resource::fact_research_v4::RESOURCE_FACT_RESEARCH_CHECKPOINT_INVALID_CODE
        );
        ledger.current = Some(obsolete_invocation);
        release_v4_invocation_sessions(
            &healthy_llm,
            &trace(),
            ledger.current.as_ref(),
            ResourceFactResearchReleaseReason::UnitDiscarded,
        )
        .expect("release the obsolete checkpoint's currently known Workbench job");
        assert_eq!(
            healthy_llm
                .release_calls
                .lock()
                .expect("release calls")
                .as_slice(),
            &[LlmToolboxReleaseSessionRequest {
                job_id: obsolete_job_id,
            }]
        );

        ledger.current = None;
        let completion = execute_staged_index(
            &healthy_llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            70,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("explicit reindex overwrites obsolete uncommitted state");
        assert!(matches!(
            completion,
            DirectIndexExecutionCompletion::Stage1ReviewReady
        ));
        assert_eq!(ledger.pending_reviews.len(), 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn automatic_stage1_v4_delegates_search_to_the_workbench() {
        let root = executor_fixture_root("automatic-v4-workbench-search");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        fs::write(root.join("resource.zip"), b"resource").expect("resource");
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::Automatic;
        claim.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let llm = MockLlm::new(MockMode::BoundaryItemThenInvalidFacts);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };

        let completion = execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("automatic Stage 1 V4 completion");

        assert!(matches!(
            completion,
            DirectIndexExecutionCompletion::Stage1ReviewReady
        ));
        assert_eq!(ledger.pending_reviews.len(), 1);
        assert!(
            llm.web_search_calls
                .lock()
                .expect("resource-side search calls")
                .is_empty()
        );
        let submitted = llm.submitted.lock().expect("submitted calls");
        assert!(submitted.iter().all(|request| {
            request.parameters.pointer("/features/thinking") == Some(&json!(false))
                && request.parameters.get("provider_options").is_none()
        }));
        let fact_requests = submitted
            .iter()
            .filter(|request| request.step_id.starts_with("fact-research-v4-step-"))
            .collect::<Vec<_>>();
        assert_eq!(fact_requests.len(), 6);
        assert!(fact_requests.iter().all(|request| {
            request.required_capabilities == vec!["web_search".to_owned()]
                && request.parameters.get("continuation").is_none()
                && request.parameters.get("temperature") == Some(&json!(0.7))
                && request.parameters.pointer("/features/thinking") == Some(&json!(false))
                && request.parameters.get("provider_options").is_none()
                && request
                    .input
                    .pointer("/messages")
                    .and_then(Value::as_array)
                    .is_some_and(|messages| messages.len() == 2)
        }));
        assert_eq!(
            fact_requests
                .iter()
                .map(|request| request.job_id.as_str())
                .collect::<BTreeSet<_>>()
                .len(),
            6,
            "each business step is an isolated Workbench job"
        );
        let release_calls = llm
            .release_calls
            .lock()
            .expect("research session release calls");
        assert_eq!(
            release_calls
                .iter()
                .filter(|request| request.job_id.starts_with("resource-fact-v4-"))
                .count(),
            6
        );
        assert_eq!(
            release_calls.len(),
            7,
            "Automatic mode releases the completed boundary job and every isolated fact job"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn accepted_v4_fact_invocation_resumes_without_resubmission() {
        let root = executor_fixture_root("automatic-v4-accepted-resume");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        fs::write(root.join("resource.zip"), b"resource").expect("resource");
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::Automatic;
        claim.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let llm = MockLlm::new(MockMode::BoundaryItemThenPendingOnceFacts);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };
        let policy = DirectIndexExecutionPolicy {
            timeout: Duration::ZERO,
            poll_interval: Duration::ZERO,
        };

        let first = execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &policy,
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("the first fact observation yields while the model is pending");
        assert_eq!(first.code, "resource.index_model_still_processing");
        let accepted = ledger.current().expect("accepted fact invocation");
        assert_eq!(
            accepted.phase,
            ResourceManagerIndexLlmInvocationPhase::Accepted
        );
        assert!(
            accepted
                .request
                .step_id
                .starts_with("fact-research-v4-step-")
        );
        let accepted_job_id = accepted.request.job_id;

        let completion = execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &policy,
            51,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("the accepted fact invocation resumes by polling the same job");
        assert!(matches!(
            completion,
            DirectIndexExecutionCompletion::Stage1ReviewReady
        ));
        assert_eq!(
            llm.submit_calls
                .lock()
                .expect("submit calls")
                .iter()
                .filter(|request| request.job_id == accepted_job_id)
                .count(),
            1,
            "resuming an accepted fact invocation must not rotate or resubmit it"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn accepted_system_failures_remain_exact_and_do_not_consume_fact_business_steps() {
        for (mode, fixture_name, expected_code) in [
            (
                MockMode::BoundaryItemThenAcceptedNotFoundFacts,
                "fact-unit-accepted-not-found",
                "resource.index_accepted_invocation_not_found",
            ),
            (
                MockMode::BoundaryItemThenInvalidPollFacts,
                "fact-unit-invalid-poll",
                "resource.index_llm_poll_result_invalid",
            ),
            (
                MockMode::BoundaryItemThenMissingOutputFacts,
                "fact-unit-missing-output",
                "resource.index_llm_output_invalid",
            ),
        ] {
            let root = executor_fixture_root(fixture_name);
            let _ = fs::remove_dir_all(&root);
            let mut claim = claim_with_real_source(&root);
            fs::write(root.join("resource.zip"), b"resource").expect("resource");
            claim.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
            claim.batch.prompt_catalog =
                Some(yichen_contracts::default_resource_index_prompt_catalog());
            claim.batch.pipeline_snapshot = Some(
                yichen_resource::resource_index_pipeline_batch_snapshot(
                    yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
                )
                .expect("pipeline snapshot"),
            );
            let llm = MockLlm::new(mode);
            let mut ledger = MemoryInvocationLedger {
                bounded_staged_calls: true,
                ..MemoryInvocationLedger::default()
            };

            let error = execute_staged_index(
                &llm,
                &trace(),
                &claim,
                &route(),
                &DirectIndexExecutionPolicy {
                    timeout: Duration::from_secs(1),
                    poll_interval: Duration::ZERO,
                },
                50,
                &mut || Ok(()),
                &mut ledger,
            )
            .expect_err("system failures must remain exact");

            assert_eq!(error.code, expected_code);
            assert!(ledger.pending_reviews.is_empty());
            let fact_step_ids = llm
                .submitted
                .lock()
                .expect("submitted calls")
                .iter()
                .filter(|request| !request.step_id.contains("-boundary-"))
                .map(|request| request.step_id.clone())
                .collect::<Vec<_>>();
            assert_eq!(fact_step_ids.len(), 1);
            let _ = fs::remove_dir_all(root);
        }
    }

    #[test]
    fn accepted_final_output_missing_uses_three_fresh_jobs_then_freezes_red_review() {
        let root = executor_fixture_root("fact-unit-final-output-missing");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        fs::write(root.join("resource.zip"), b"resource").expect("resource");
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        claim.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let llm = MockLlm::new(MockMode::BoundaryItemThenFinalOutputMissingFacts);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };

        let completion = execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("three terminal model-task failures become one red review unit");

        assert!(matches!(
            completion,
            DirectIndexExecutionCompletion::Stage1ReviewReady
        ));
        assert!(ledger.current().is_none());
        let fact = ledger.pending_reviews[0].as_fact().expect("fact review");
        assert!(fact.fact_snapshot.requires_review);
        assert!(!fact.fact_snapshot.generated_values.is_empty());
        assert!(fact.fact_snapshot.generated_values.iter().all(|value| {
            value.value.status == yichen_contracts::ResourceIndexFieldValueStatus::Unknown
        }));
        let submitted = llm.submitted.lock().expect("submitted calls");
        let fact_requests = submitted
            .iter()
            .filter(|request| request.step_id.starts_with("fact-research-v4-step-"))
            .collect::<Vec<_>>();
        assert_eq!(fact_requests.len(), 3);
        assert_eq!(
            fact_requests
                .iter()
                .map(|request| request.job_id.as_str())
                .collect::<BTreeSet<_>>()
                .len(),
            3
        );
        assert_eq!(
            llm.release_calls
                .lock()
                .expect("release calls")
                .iter()
                .filter(|request| request.job_id.starts_with("resource-fact-v4-"))
                .count(),
            3
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn final_output_missing_then_workbench_success_continues_with_a_fresh_job() {
        let root = executor_fixture_root("fact-unit-final-output-missing-once");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        fs::write(root.join("resource.zip"), b"resource").expect("resource");
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        claim.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let llm = MockLlm::new(MockMode::BoundaryItemThenFinalOutputMissingOnceFacts);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };

        execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("the second Workbench result must enter the ordinary output path");

        let submitted = llm.submitted.lock().expect("submitted calls");
        let fact_requests = submitted
            .iter()
            .filter(|request| request.step_id.starts_with("fact-research-v4-step-"))
            .collect::<Vec<_>>();
        assert_eq!(fact_requests.len(), 6);
        assert_eq!(
            fact_requests
                .iter()
                .map(|request| request.job_id.as_str())
                .collect::<BTreeSet<_>>()
                .len(),
            6
        );
        assert_eq!(
            fact_requests
                .iter()
                .map(|request| request.step_id.as_str())
                .collect::<Vec<_>>(),
            [
                "fact-research-v4-step-1",
                "fact-research-v4-step-2",
                "fact-research-v4-step-3",
                "fact-research-v4-step-4",
                "fact-research-v4-step-5",
                "fact-research-v4-step-6",
            ]
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn accepted_user_cancellation_is_not_converted_into_a_frozen_fact() {
        let root = executor_fixture_root("fact-unit-user-cancelled");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        fs::write(root.join("resource.zip"), b"resource").expect("resource");
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        claim.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let llm = MockLlm::new(MockMode::BoundaryItemThenCancelledFacts);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };

        let error = execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy {
                timeout: Duration::from_secs(1),
                poll_interval: Duration::ZERO,
            },
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("provider cancellation remains cancellation");

        assert_eq!(error.code, "resource.index_llm_cancelled");
        assert!(ledger.pending_reviews.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn staged_semantic_retry_backoff_is_deterministic_and_bounded() {
        assert_eq!(
            staged_semantic_retry_backoff(1),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            staged_semantic_retry_backoff(2),
            Some(Duration::from_secs(4))
        );
        assert_eq!(staged_semantic_retry_backoff(0), None);
        assert_eq!(staged_semantic_retry_backoff(3), None);
    }

    fn staged_rotation_fixture() -> (
        ResourceStagedIndexCheckpoint,
        LlmToolboxSubmitRequest,
        LlmToolboxSubmitRequest,
    ) {
        let mut fixture = claim();
        fixture.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        let snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("pipeline snapshot");
        fixture.batch.pipeline_snapshot = Some(snapshot.clone());
        fixture.resource.items = vec![item(1)];
        fixture.resource.item_count = 1;
        let mechanical_input =
            staged_mechanical_input(&fixture.resource, &[]).expect("mechanical fixture");
        let prompt_catalog = yichen_contracts::previous_resource_index_prompt_catalog();
        let field_contracts = compile_resource_fact_field_contracts_for_prompt_catalog(
            &fixture.batch.custom_fields,
            &prompt_catalog,
        )
        .expect("field contracts");
        let (classification_options, classification_pipeline_bindings) =
            staged_pipeline_bindings(&snapshot);
        let route = fixture
            .batch
            .execution_snapshot
            .resolved_route
            .clone()
            .expect("frozen route");
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(ResourceStagedIndexStart {
            run_id: fixture.run.run_id.clone(),
            attempt_generation: 1,
            execution_mode: ResourceIndexStageExecutionMode::FactsOnly,
            source_fingerprint: "f".repeat(64),
            credential_revision: fixture.source.credential_revision,
            fact_snapshot_revision: 1,
            fact_generation: 1,
            mechanical_input,
            field_contracts,
            classification_options,
            classification_pipeline_bindings,
            prompt_catalog,
            operator_prompt: String::new(),
            max_output_tokens: fixture.batch.default_max_output_tokens,
            routes: ResourceStagedIndexRouteSnapshot {
                query_plan: route.clone(),
                fact_values: route.clone(),
                classification: route,
            },
        })
        .expect("staged checkpoint");
        let ResourceStagedIndexAction::SubmitLlm {
            expected_state_revision,
            step_id,
            request: first_request,
            ..
        } = checkpoint.next_action().expect("first action")
        else {
            panic!("first staged action must submit");
        };
        checkpoint
            .apply_llm_output(
                expected_state_revision,
                &step_id,
                normalized_output("{}"),
                30,
            )
            .expect("invalid output is durably archived for repair");
        let ResourceStagedIndexAction::SubmitLlm {
            request: repair_request,
            ..
        } = checkpoint.next_action().expect("repair action")
        else {
            panic!("invalid output must schedule a repair");
        };
        (checkpoint, first_request, repair_request)
    }

    fn staged_search_checkpoint_fixture() -> (ResourceStagedIndexCheckpoint, LlmToolboxSubmitRequest)
    {
        let (mut checkpoint, _, _) = staged_rotation_fixture();
        let mut completed_at_unix_ms = 31;
        loop {
            match checkpoint.next_action().expect("staged search preparation") {
                ResourceStagedIndexAction::SubmitLlm {
                    expected_state_revision,
                    step_id,
                    ..
                } if step_id.contains("-staged-identity-gate-") => {
                    checkpoint
                        .apply_llm_output(
                            expected_state_revision,
                            &step_id,
                            normalized_output(
                                &json!({
                                    "decision": "searchable",
                                    "reason": "The fixture identifies one searchable entity.",
                                })
                                .to_string(),
                            ),
                            completed_at_unix_ms,
                        )
                        .expect("identity gate accepted");
                }
                ResourceStagedIndexAction::SubmitLlm {
                    expected_state_revision,
                    step_id,
                    ..
                } if step_id.contains("-staged-qplan-") => {
                    let batch = checkpoint
                        .query_plan_batches
                        .iter()
                        .find(|batch| batch.llm.pending_request.is_some())
                        .expect("pending query-plan batch");
                    let targets = batch
                        .prepared
                        .spec
                        .targets
                        .iter()
                        .enumerate()
                        .map(|(index, target)| {
                            json!({
                                "scope": target.scope,
                                "item_id": target.item_id,
                                "queries": [format!("fixture official identity {index}")],
                            })
                        })
                        .collect::<Vec<_>>();
                    checkpoint
                        .apply_llm_output(
                            expected_state_revision,
                            &step_id,
                            normalized_output(
                                &json!({
                                    "schema_id": yichen_resource::fact_stage::
                                        RESOURCE_FACT_QUERY_PLAN_SCHEMA_ID,
                                    "schema_version": yichen_resource::fact_stage::
                                        RESOURCE_FACT_STAGE_SCHEMA_VERSION,
                                    "targets": targets,
                                })
                                .to_string(),
                            ),
                            completed_at_unix_ms,
                        )
                        .expect("query plan accepted");
                }
                ResourceStagedIndexAction::WebSearch { .. } => {
                    let accepted_request = checkpoint
                        .identity_gate_batches
                        .iter()
                        .map(|batch| &batch.llm)
                        .chain(checkpoint.query_plan_batches.iter().map(|batch| &batch.llm))
                        .rev()
                        .find(|llm| llm.attempts.iter().any(|attempt| attempt.accepted))
                        .expect("accepted staged LLM batch")
                        .original_request
                        .clone();
                    return (checkpoint, accepted_request);
                }
                other => panic!("expected staged search preparation, got {other:?}"),
            }
            completed_at_unix_ms += 1;
        }
    }

    fn staged_fact_unit_search_envelope_fixture()
    -> (ResourceStagedExecutionEnvelope, LlmToolboxSubmitRequest) {
        let root = executor_fixture_root("fact-unit-historical-search-control");
        let _ = fs::remove_dir_all(&root);
        let mut claim = claim_with_real_source(&root);
        fs::write(root.join("first-resource.zip"), b"first").expect("first resource");
        fs::write(root.join("second-resource.zip"), b"second").expect("second resource");
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        claim.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        claim.batch.pipeline_snapshot = Some(
            yichen_resource::resource_index_pipeline_batch_snapshot(
                yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot"),
        );
        let llm = MockLlm::new(MockMode::BoundaryItemThenInvalidFacts);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            fail_after_review_enqueue: true,
            ..MemoryInvocationLedger::default()
        };

        let interrupted = execute_staged_index(
            &llm,
            &trace(),
            &claim,
            &route(),
            &DirectIndexExecutionPolicy::default(),
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect_err("fixture stops after the first fact unit commits");
        assert_eq!(
            interrupted.code,
            "resource.index_test_interrupted_after_review_enqueue"
        );
        let invocation = ledger.current().expect("second fact unit prepared");
        assert_eq!(
            invocation.phase,
            ResourceManagerIndexLlmInvocationPhase::Prepared
        );
        let envelope = decode_resource_staged_execution_envelope(&invocation.context)
            .expect("fact-unit execution envelope");
        assert!(matches!(
            &envelope.phase,
            ResourceStagedExecutionPhase::FactUnitsV4 {
                current_unit_index: 1,
                ..
            }
        ));
        let accepted_request = llm
            .submitted
            .lock()
            .expect("fact-unit submissions")
            .iter()
            .find(|request| request.step_id.starts_with("fact-research-v4-step-"))
            .expect("accepted historical fact-unit request")
            .clone();
        assert_ne!(accepted_request.job_id, invocation.request.job_id);
        let _ = fs::remove_dir_all(root);
        (envelope, accepted_request)
    }

    #[test]
    fn historical_accepted_receipt_does_not_block_or_cancel_web_search_control() {
        let (checkpoint, accepted_request) = staged_search_checkpoint_fixture();
        let invocation = ResourceManagerIndexLlmInvocation {
            generation: 1,
            phase: ResourceManagerIndexLlmInvocationPhase::Accepted,
            request: accepted_request,
            llm_task_id: Some("completed-query-plan".to_owned()),
            previous_started_steps: 0,
            previous_step_ids: Vec::new(),
            terminal_error_code: None,
            generation_started_at_unix_ms: 20,
            prepared_at_unix_ms: 21,
            context: staged_checkpoint_context(&checkpoint).expect("checkpoint context"),
        };
        assert_eq!(
            staged_invocation_is_current_in_context(&invocation),
            Some(false)
        );
        assert!(!invocation_requires_provider_cancellation(&invocation));

        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let mut ledger = MemoryInvocationLedger {
            current: Some(invocation),
            requested_control: Some(ResourceManagerIndexControlState::CancelRequested),
            ..MemoryInvocationLedger::default()
        };
        let error = checkpoint_invocation_control(&llm, &trace(), &mut ledger)
            .expect_err("the completed control transition remains the loop terminal");

        assert_eq!(error.code, "resource.index_cancelled");
        assert_eq!(
            ledger.committed_control,
            Some(ResourceManagerIndexControlState::Cancelled)
        );
        assert!(
            llm.cancel_calls.lock().expect("cancel calls").is_empty(),
            "a terminal historical receipt must not be sent through provider cancellation"
        );
    }

    #[test]
    fn fact_unit_web_search_historical_receipt_commits_pause_and_cancel_without_model_cancel() {
        let (envelope, accepted_request) = staged_fact_unit_search_envelope_fixture();
        assert!(matches!(
            &envelope.phase,
            ResourceStagedExecutionPhase::FactUnitsV4 {
                current_unit_index: 1,
                ..
            }
        ));
        let invocation = ResourceManagerIndexLlmInvocation {
            generation: 1,
            phase: ResourceManagerIndexLlmInvocationPhase::Accepted,
            request: accepted_request,
            llm_task_id: Some("completed-fact-unit-query-plan".to_owned()),
            previous_started_steps: 0,
            previous_step_ids: Vec::new(),
            terminal_error_code: None,
            generation_started_at_unix_ms: 20,
            prepared_at_unix_ms: 21,
            context: staged_envelope_context(&envelope).expect("fact-unit envelope context"),
        };
        assert_eq!(
            staged_invocation_is_current_in_context(&invocation),
            Some(false)
        );
        assert!(!invocation_requires_provider_cancellation(&invocation));

        for (requested, committed, error_code) in [
            (
                ResourceManagerIndexControlState::PauseRequested,
                ResourceManagerIndexControlState::Paused,
                "resource.index_paused",
            ),
            (
                ResourceManagerIndexControlState::CancelRequested,
                ResourceManagerIndexControlState::Cancelled,
                "resource.index_cancelled",
            ),
        ] {
            let llm = MockLlm::new(MockMode::DynamicSuccess);
            let mut ledger = MemoryInvocationLedger {
                current: Some(invocation.clone()),
                requested_control: Some(requested),
                ..MemoryInvocationLedger::default()
            };
            let error = checkpoint_invocation_control(&llm, &trace(), &mut ledger)
                .expect_err("operator control remains the loop terminal");

            assert_eq!(error.code, error_code);
            assert_eq!(ledger.committed_control, Some(committed));
            assert!(
                llm.cancel_calls.lock().expect("cancel calls").is_empty(),
                "historical Accepted receipt must not cancel a completed fact-unit model call"
            );
        }
    }

    #[test]
    fn unknown_accepted_context_keeps_conservative_provider_cancellation() {
        let (_, _, request) = staged_rotation_fixture();
        let invocation = ResourceManagerIndexLlmInvocation {
            generation: 1,
            phase: ResourceManagerIndexLlmInvocationPhase::Accepted,
            request: request.clone(),
            llm_task_id: Some("unknown-context-provider-task".to_owned()),
            previous_started_steps: 0,
            previous_step_ids: Vec::new(),
            terminal_error_code: None,
            generation_started_at_unix_ms: 20,
            prepared_at_unix_ms: 21,
            context: json!({"legacy_checkpoint": "unknown"}),
        };
        assert_eq!(staged_invocation_is_current_in_context(&invocation), None);
        assert!(invocation_requires_provider_cancellation(&invocation));

        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let mut ledger = MemoryInvocationLedger {
            current: Some(invocation),
            requested_control: Some(ResourceManagerIndexControlState::CancelRequested),
            ..MemoryInvocationLedger::default()
        };
        let error = checkpoint_invocation_control(&llm, &trace(), &mut ledger)
            .expect_err("operator cancellation remains the loop terminal");

        assert_eq!(error.code, "resource.index_cancelled");
        assert_eq!(
            ledger.committed_control,
            Some(ResourceManagerIndexControlState::Cancelled)
        );
        let cancel_calls = llm.cancel_calls.lock().expect("cancel calls");
        assert_eq!(cancel_calls.len(), 1);
        assert_eq!(cancel_calls[0].job_id, request.job_id);
        assert_eq!(cancel_calls[0].step_id, request.step_id);
    }

    #[test]
    fn active_facts_retry_receipt_is_still_cancelled_by_operator_control() {
        let (checkpoint, _, semantic_request) = staged_rotation_fixture();
        let retry_request = resource_index_advance_submission_retry_request(&semantic_request, 2)
            .expect("valid physical retry");
        let invocation = ResourceManagerIndexLlmInvocation {
            generation: 1,
            phase: ResourceManagerIndexLlmInvocationPhase::Accepted,
            request: retry_request.clone(),
            llm_task_id: Some("active-facts-retry".to_owned()),
            previous_started_steps: 1,
            previous_step_ids: vec![semantic_request.step_id],
            terminal_error_code: None,
            generation_started_at_unix_ms: 20,
            prepared_at_unix_ms: 21,
            context: staged_checkpoint_context(&checkpoint).expect("checkpoint context"),
        };
        assert_eq!(
            staged_invocation_is_current_in_context(&invocation),
            Some(true)
        );

        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let mut ledger = MemoryInvocationLedger {
            current: Some(invocation),
            requested_control: Some(ResourceManagerIndexControlState::CancelRequested),
            ..MemoryInvocationLedger::default()
        };
        let error = checkpoint_invocation_control(&llm, &trace(), &mut ledger)
            .expect_err("the completed control transition remains the loop terminal");

        assert_eq!(error.code, "resource.index_cancelled");
        assert_eq!(
            ledger.committed_control,
            Some(ResourceManagerIndexControlState::Cancelled)
        );
        let cancelled = llm.cancel_calls.lock().expect("cancel calls");
        assert_eq!(cancelled.len(), 1);
        assert_eq!(cancelled[0].step_id, retry_request.step_id);
    }

    #[test]
    fn active_boundary_retry_receipt_is_still_cancelled_by_operator_control() {
        let root = executor_fixture_root("active-boundary-retry-control");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("source root");
        fs::write(root.join("payload.zip"), b"fixture").expect("source payload");
        let mut fixture = claim_with_real_source(&root);
        fixture.batch.execution_mode = ResourceIndexStageExecutionMode::FactsOnly;
        fixture.batch.prompt_catalog =
            Some(yichen_contracts::default_resource_index_prompt_catalog());
        let batch_default_route = route().resolved_route().expect("resolved route");
        let binding =
            expected_staged_execution_binding(&fixture, &batch_default_route).expect("binding");
        let ignored_root_entry_names = vec![fixture.resource.credential_file_name.clone()];
        let boundary = initialize_resource_boundary_checkpoint_with_ignored_root_entry_names(
            &root,
            &ignored_root_entry_names,
        )
        .expect("boundary checkpoint");
        let prompt_catalog = fixture
            .batch
            .prompt_catalog
            .as_ref()
            .expect("prompt catalog");
        let mut envelope =
            initialize_resource_staged_execution_envelope(binding, boundary, prompt_catalog)
                .expect("execution envelope");
        let semantic_request =
            prepare_next_resource_staged_boundary_request(&mut envelope, &root, prompt_catalog)
                .expect("boundary request")
                .expect("pending boundary work");
        let retry_request = resource_index_advance_submission_retry_request(&semantic_request, 2)
            .expect("valid physical retry");
        let invocation = ResourceManagerIndexLlmInvocation {
            generation: 1,
            phase: ResourceManagerIndexLlmInvocationPhase::Accepted,
            request: retry_request.clone(),
            llm_task_id: Some("active-boundary-retry".to_owned()),
            previous_started_steps: 1,
            previous_step_ids: vec![semantic_request.step_id],
            terminal_error_code: None,
            generation_started_at_unix_ms: 20,
            prepared_at_unix_ms: 21,
            context: staged_envelope_context(&envelope).expect("envelope context"),
        };
        assert_eq!(
            staged_invocation_is_current_in_context(&invocation),
            Some(true)
        );

        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let mut ledger = MemoryInvocationLedger {
            current: Some(invocation),
            requested_control: Some(ResourceManagerIndexControlState::CancelRequested),
            ..MemoryInvocationLedger::default()
        };
        let error = checkpoint_invocation_control(&llm, &trace(), &mut ledger)
            .expect_err("the completed control transition remains the loop terminal");

        assert_eq!(error.code, "resource.index_cancelled");
        assert_eq!(
            ledger.committed_control,
            Some(ResourceManagerIndexControlState::Cancelled)
        );
        let cancelled = llm.cancel_calls.lock().expect("cancel calls");
        assert_eq!(cancelled.len(), 1);
        assert_eq!(cancelled[0].step_id, retry_request.step_id);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn resume_current_invocation_uses_epoch_fence_without_exclusive_manager_operation() {
        assert!(!post_execution_transition_requires_exclusive_operation(
            DirectIndexErrorDisposition::ResumeCurrentInvocation,
        ));
        assert!(!post_execution_transition_requires_exclusive_operation(
            DirectIndexErrorDisposition::HoldForRecovery,
        ));

        for disposition in [
            DirectIndexErrorDisposition::DeferWithoutInvocation,
            DirectIndexErrorDisposition::RetryNextInvocation,
            DirectIndexErrorDisposition::AwaitingClassificationConfirmation,
            DirectIndexErrorDisposition::ControlPaused,
            DirectIndexErrorDisposition::ControlCancelled,
            DirectIndexErrorDisposition::Fail,
        ] {
            assert!(
                post_execution_transition_requires_exclusive_operation(disposition),
                "{disposition:?} must retain the exclusive manager operation fence"
            );
        }
    }

    #[test]
    fn deterministic_checkpoint_corruption_fails_closed_without_recovery_loop() {
        for kind in [
            ResourceIdentityErrorKind::InvalidRecord,
            ResourceIdentityErrorKind::StorageIntegrity,
        ] {
            let error = checkpoint_storage_kind_error(kind);
            assert_eq!(error.code, "resource.index_invocation_checkpoint_invalid");
            assert_eq!(error.disposition, DirectIndexErrorDisposition::Fail);
        }

        for kind in [
            ResourceIdentityErrorKind::RevisionConflict,
            ResourceIdentityErrorKind::StorageUnavailable,
        ] {
            let error = checkpoint_storage_kind_error(kind);
            assert_eq!(error.code, "resource.index_invocation_checkpoint_failed");
            assert_eq!(
                error.disposition,
                DirectIndexErrorDisposition::HoldForRecovery
            );
        }
    }

    #[test]
    fn facts_web_search_failure_checkpoints_context_without_terminalizing_llm_receipt() {
        let (mut checkpoint, accepted_request) = staged_search_checkpoint_fixture();
        let context = staged_checkpoint_context(&checkpoint).expect("checkpoint context");
        let mut ledger = MemoryInvocationLedger {
            current: Some(ResourceManagerIndexLlmInvocation {
                generation: 1,
                phase: ResourceManagerIndexLlmInvocationPhase::Accepted,
                request: accepted_request,
                llm_task_id: Some("accepted-query-plan".to_owned()),
                previous_started_steps: 0,
                previous_step_ids: Vec::new(),
                terminal_error_code: None,
                generation_started_at_unix_ms: 20,
                prepared_at_unix_ms: 21,
                context,
            }),
            ..MemoryInvocationLedger::default()
        };

        for expected_count in 1..=RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES {
            let ResourceStagedIndexAction::WebSearch {
                expected_state_revision,
                step_id,
                ..
            } = checkpoint.next_action().expect("pending search")
            else {
                panic!("search must remain pending until exhausted");
            };
            let outcome = checkpoint_staged_facts_web_search_failure(
                &mut ledger,
                &checkpoint,
                &None,
                expected_state_revision,
                &step_id,
                with_stage(
                    llm_execution_error(
                        if expected_count == 1 {
                            "llm.web_search.runtime_unavailable"
                        } else {
                            "llm.web_search.rate_limited"
                        }
                        .to_owned(),
                        DirectIndexErrorDisposition::RetryNextInvocation,
                    ),
                    DirectIndexErrorStage::WebSearch,
                ),
            )
            .expect("search failure checkpointed");
            match outcome {
                StagedWebSearchFailureCheckpoint::Retry(error) => {
                    assert!(expected_count < RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES);
                    assert_eq!(
                        error.disposition,
                        DirectIndexErrorDisposition::ResumeCurrentInvocation
                    );
                    persist_terminal_failure(&mut ledger, &error, 40 + u64::from(expected_count))
                        .expect("WebSearch must not terminalize the accepted LLM receipt");
                }
                StagedWebSearchFailureCheckpoint::Exhausted { checkpoint: _, .. } => {
                    assert_eq!(
                        expected_count,
                        RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES
                    );
                }
            }
            let invocation = ledger.current().expect("accepted invocation retained");
            assert_eq!(
                invocation.phase,
                ResourceManagerIndexLlmInvocationPhase::Accepted
            );
            assert_eq!(invocation.terminal_error_code, None);
            checkpoint = ResourceStagedIndexCheckpoint::decode(&invocation.context)
                .expect("durable failed-search context");
            assert_eq!(checkpoint.searches[0].failure_count, expected_count);
        }

        next_staged_index_action(&checkpoint)
            .expect("exhausted search continues with a controlled no-result");
        assert!(checkpoint.failure.is_none());
        assert!(checkpoint.searches[0].exhausted_at_unix_ms.is_some());
    }

    #[test]
    fn exhausted_stage1_identity_repairs_freeze_only_the_current_item() {
        let (mut checkpoint, _first_request, _repair_request) = staged_rotation_fixture();
        for completed_at in [31, 32] {
            let ResourceStagedIndexAction::SubmitLlm {
                expected_state_revision,
                step_id,
                ..
            } = checkpoint.next_action().expect("repair action")
            else {
                panic!("repair output must remain model-driven");
            };
            checkpoint
                .apply_llm_output(
                    expected_state_revision,
                    &step_id,
                    normalized_output("{}"),
                    completed_at,
                )
                .expect("invalid repair is archived");
        }
        let identity = checkpoint
            .identity_gate_batches
            .first()
            .expect("current item identity gate");
        assert!(identity.frozen_for_review.is_some());
        assert!(identity.result.as_ref().is_some_and(|result| {
            result.decision == yichen_resource::fact_stage::ResourceFactIdentityGateDecision::Review
        }));
        assert!(matches!(
            next_staged_index_action(&checkpoint).expect("review-only completion"),
            ResourceStagedIndexAction::CommitFacts { .. }
        ));
    }

    #[test]
    fn completed_v3_invocation_rebases_legacy_history_and_survives_restart() {
        let (checkpoint, first_request, repair_request) = staged_rotation_fixture();
        let first_step_id = first_request.step_id.clone();
        let context = staged_checkpoint_context(&checkpoint).expect("checkpoint context");
        let mut ledger = MemoryInvocationLedger {
            current: Some(ResourceManagerIndexLlmInvocation {
                generation: 1,
                phase: ResourceManagerIndexLlmInvocationPhase::Accepted,
                request: first_request,
                llm_task_id: Some("accepted-first".to_owned()),
                previous_started_steps: 31,
                previous_step_ids: (0..31).map(|index| format!("legacy-{index}")).collect(),
                terminal_error_code: None,
                generation_started_at_unix_ms: 20,
                prepared_at_unix_ms: 21,
                context: context.clone(),
            }),
            classification_confirmation_waits: Vec::new(),
            pending_reviews: Vec::new(),
            fail_after_review_enqueue: false,
            bounded_staged_calls: true,
            requested_control: None,
            committed_control: None,
            fail_mark_accepted_after_cancel_fence: None,
        };
        ledger
            .rotate_completed_v3_invocation(&context, &repair_request, &context, 30)
            .expect("rotate completed v3 request");
        let prepared = ledger.current().expect("prepared replacement");
        assert_eq!(
            prepared.phase,
            ResourceManagerIndexLlmInvocationPhase::Prepared
        );
        assert_eq!(prepared.request, repair_request);
        assert_eq!(prepared.previous_started_steps, 1);
        assert_eq!(prepared.previous_step_ids, vec![first_step_id]);

        let mut restarted = MemoryInvocationLedger {
            current: Some(prepared.clone()),
            classification_confirmation_waits: Vec::new(),
            pending_reviews: Vec::new(),
            fail_after_review_enqueue: false,
            bounded_staged_calls: true,
            requested_control: None,
            committed_control: None,
            fail_mark_accepted_after_cancel_fence: None,
        };
        restarted
            .rotate_completed_v3_invocation(&context, &repair_request, &context, 31)
            .expect("same replacement is idempotent after restart");
        assert_eq!(restarted.current().expect("stable replacement"), prepared);
        restarted
            .mark_submitting(32)
            .expect("recovered prepared request remains submit-capable");
    }

    #[test]
    fn completed_v3_invocation_rotation_rejects_context_drift_without_mutation() {
        let (checkpoint, first_request, repair_request) = staged_rotation_fixture();
        let context = staged_checkpoint_context(&checkpoint).expect("checkpoint context");
        let mut ledger = MemoryInvocationLedger {
            current: Some(ResourceManagerIndexLlmInvocation {
                generation: 1,
                phase: ResourceManagerIndexLlmInvocationPhase::Accepted,
                request: first_request,
                llm_task_id: Some("accepted-first".to_owned()),
                previous_started_steps: 7,
                previous_step_ids: vec!["legacy-1".to_owned()],
                terminal_error_code: None,
                generation_started_at_unix_ms: 20,
                prepared_at_unix_ms: 21,
                context: context.clone(),
            }),
            classification_confirmation_waits: Vec::new(),
            pending_reviews: Vec::new(),
            fail_after_review_enqueue: false,
            bounded_staged_calls: true,
            requested_control: None,
            committed_control: None,
            fail_mark_accepted_after_cancel_fence: None,
        };
        let before = ledger.current();
        let mut wrong_context = context.clone();
        wrong_context["state_revision"] = json!(9_999);
        assert!(
            ledger
                .rotate_completed_v3_invocation(&wrong_context, &repair_request, &context, 30,)
                .is_err()
        );
        assert_eq!(ledger.current(), before);
    }

    #[test]
    fn staged_options_include_catalog_classifications_without_pipeline_bindings() {
        let mut snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("pipeline snapshot");
        snapshot.classification_definitions.push(
            yichen_contracts::ResourceIndexClassificationDefinition {
                classification_id: "resource.unstructured".to_owned(),
                display_name: "Unstructured resource".to_owned(),
                explanation: "Stage 1 classification without a downstream pipeline.".to_owned(),
            },
        );
        snapshot
            .classification_definitions
            .sort_by(|left, right| left.classification_id.cmp(&right.classification_id));
        snapshot.validate().expect("catalog-only classification");

        let (options, bindings) = staged_pipeline_bindings(&snapshot);
        assert!(options.iter().any(|option| {
            option.classification_id == "resource.unstructured"
                && option.explanation == "Stage 1 classification without a downstream pipeline."
        }));
        assert!(
            !bindings
                .iter()
                .any(|binding| binding.classification_id == "resource.unstructured")
        );

        snapshot.classification_definitions.clear();
        let (historical_options, historical_bindings) = staged_pipeline_bindings(&snapshot);
        assert_eq!(historical_options.len(), snapshot.item_plans.len());
        assert_eq!(historical_bindings.len(), snapshot.item_plans.len());
    }

    #[test]
    fn standalone_stage2_starts_with_an_independent_zero_based_invocation_count() {
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let (snapshot, default_route, working, checkpoint) = staged_workbench_search_fixture(&llm);
        let stage1 = checkpoint
            .stage1_facts
            .as_ref()
            .expect("Stage 1 binding")
            .clone();
        let mut claim = claim();
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::ClassificationPipeline;
        claim.batch.pipeline_snapshot = Some(snapshot.clone());
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };
        let source_fingerprint = stage1.fact_snapshot.source_fingerprint_sha256.clone();
        prepare_staged_pipeline_handoff(
            &llm,
            &trace(),
            &claim,
            &snapshot,
            &working,
            &source_fingerprint,
            &default_route,
            stage1.fact_snapshot,
            stage1.facts_receipt,
            None,
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("fresh Stage 2 handoff");
        let invocation = ledger.current().expect("first Stage 2 invocation");
        assert_eq!(
            invocation.phase,
            ResourceManagerIndexLlmInvocationPhase::Prepared
        );
        assert_eq!(invocation.previous_started_steps, 0);
        assert!(invocation.previous_step_ids.is_empty());
    }

    #[test]
    fn staged_pipeline_handoff_skips_catalog_only_classifications_without_work() {
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let (mut snapshot, default_route, working, checkpoint) =
            staged_workbench_search_fixture(&llm);
        snapshot.classification_definitions.push(
            yichen_contracts::ResourceIndexClassificationDefinition {
                classification_id: "resource.unstructured".to_owned(),
                display_name: "Unstructured resource".to_owned(),
                explanation: "Stage 1 classification without a downstream pipeline.".to_owned(),
            },
        );
        snapshot
            .classification_definitions
            .sort_by(|left, right| left.classification_id.cmp(&right.classification_id));
        snapshot.validate().expect("catalog-only classification");

        let mut stage1 = checkpoint.stage1_facts.expect("Stage 1 binding");
        let generated = &mut stage1.fact_snapshot.classifications[0].generated;
        generated.classification_id = Some("resource.unstructured".to_owned());
        generated.rationale =
            Some("The resource is indexed correctly without a downstream pipeline.".to_owned());
        stage1.facts_receipt.fact_snapshot_sha256 = stage1
            .fact_snapshot
            .canonical_sha256()
            .expect("updated fact snapshot digest");

        let mut claim = claim();
        claim.batch.execution_mode = ResourceIndexStageExecutionMode::ClassificationPipeline;
        claim.batch.pipeline_snapshot = Some(snapshot.clone());
        let source_fingerprint = stage1.fact_snapshot.source_fingerprint_sha256.clone();
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };
        let result = prepare_staged_pipeline_handoff(
            &llm,
            &trace(),
            &claim,
            &snapshot,
            &working,
            &source_fingerprint,
            &default_route,
            stage1.fact_snapshot,
            stage1.facts_receipt,
            None,
            50,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("catalog-only classification is a successful no-work handoff");

        assert!(matches!(result, StagedPipelineHandoff::NoWork));
        assert!(ledger.current().is_none());
        assert!(llm.submitted.lock().expect("submitted calls").is_empty());
    }

    #[test]
    fn builtin_snapshot_has_concrete_runtime_adapters_for_every_step() {
        let snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("built-in quick snapshot");
        validate_pipeline_runtime_adapters(&snapshot).expect("every compiled operation is adapted");

        let software = snapshot
            .item_plans
            .iter()
            .find(|plan| plan.pipeline_id.contains("software"))
            .expect("software plan");
        let outputs = local_item_node_outputs(software, &item(1));
        assert!(outputs.iter().any(|output| {
            output.get("operation").and_then(Value::as_str)
                == Some("resource.index.enforce_static_software_boundary")
                && output.pointer("/fields/0/status").and_then(Value::as_str) == Some("known")
                && output.pointer("/fields/0/values/0").and_then(Value::as_str)
                    == Some("static_read_only")
        }));
        let local_step = software
            .steps
            .iter()
            .find(|step| {
                matches!(
                    step.kind,
                    ResourceIndexPipelineNodeKind::Script | ResourceIndexPipelineNodeKind::Policy
                ) && !step.fields.is_empty()
            })
            .expect("local field step");
        let compiled = local_step.fields.first().expect("compiled field");
        let field = project_local_pipeline_field_value(local_step, compiled, &item(1));
        let wrapper = pipeline_field_wrapper(software, local_step, compiled, &field, &[]);
        assert_eq!(
            wrapper.get("display_name").and_then(Value::as_str),
            Some(compiled.field.display_name.as_str())
        );
        assert!(wrapper.get("producer").is_some());
        assert!(wrapper.get("explanation").is_none());
        assert!(wrapper.get("filling_requirement").is_none());
    }

    #[test]
    fn long_text_and_reception_fields_materialize_as_bounded_ycr_artifacts() {
        let snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH,
        )
        .expect("built-in research snapshot");
        let document = snapshot
            .item_plans
            .iter()
            .find(|plan| plan.pipeline_id.contains("document"))
            .expect("document plan");
        let (overview_step, overview) = document
            .steps
            .iter()
            .find_map(|step| {
                step.fields
                    .iter()
                    .find(|field| field.field.field_id == "document.research_overview")
                    .map(|field| (step, field))
            })
            .expect("research overview field");
        let overview_value = ResourceIndexFieldValue {
            field_id: overview.field.field_id.clone(),
            status: ResourceIndexFieldValueStatus::Known,
            values: vec![json!(
                "The first finding is source-linked. A longer model synthesis follows."
            )],
            evidence_urls: vec!["https://example.com/overview".to_owned()],
        };
        let mut artifacts = Vec::new();
        let overview_projection = materialize_pipeline_field_artifacts(
            Some("resource-item-1"),
            overview,
            &overview_value,
            ResourceIndexEvidencePolicy::RetainedOnly,
            &mut artifacts,
        )
        .expect("materialize overview");
        assert_eq!(
            overview_projection.preview.as_deref(),
            Some("The first finding is source-linked.")
        );
        let wrapper = pipeline_field_wrapper(
            document,
            overview_step,
            overview,
            &overview_value,
            &overview_projection.artifact_ids,
        );
        assert!(
            wrapper
                .pointer("/values")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
        );
        assert_eq!(
            wrapper.pointer("/artifact_ids/0").and_then(Value::as_str),
            Some(artifacts[0].artifact_id.as_str())
        );
        assert_eq!(artifacts[0].kind, ResourceIndexArtifactKind::LongFormText);
        assert_eq!(
            artifacts[0].body.as_deref(),
            Some("The first finding is source-linked. A longer model synthesis follows.")
        );

        let reception = document
            .steps
            .iter()
            .flat_map(|step| &step.fields)
            .find(|field| field.field.field_id == "document.reception")
            .expect("reception field");
        let reception_value = ResourceIndexFieldValue {
            field_id: reception.field.field_id.clone(),
            status: ResourceIndexFieldValueStatus::Known,
            values: vec![json!({
                "viewpoint": "The review praises the evidence trail. It disputes one conclusion.",
                "attribution": "Example Review",
                "model_invented_url": "https://invented.invalid/not-retained"
            })],
            evidence_urls: vec!["https://example.com/review".to_owned()],
        };
        materialize_pipeline_field_artifacts(
            Some("resource-item-1"),
            reception,
            &reception_value,
            ResourceIndexEvidencePolicy::RetainedOnly,
            &mut artifacts,
        )
        .expect("materialize reception");
        assert_eq!(artifacts.len(), 2);
        assert_eq!(artifacts[1].kind, ResourceIndexArtifactKind::StructuredJson);
        assert_eq!(artifacts[1].lead, "The review praises the evidence trail.");
        assert_eq!(
            artifacts[1].source_urls,
            vec!["https://example.com/review".to_owned()]
        );
        assert!(
            !artifacts[1]
                .source_urls
                .iter()
                .any(|url| url.contains("invented.invalid")),
            "RetainedOnly artifacts must not recursively promote model URLs"
        );
        assert!(serde_json::from_str::<Value>(artifacts[1].body.as_deref().expect("body")).is_ok());
    }

    #[test]
    fn pipeline_node_output_budget_overrides_the_frozen_batch_default() {
        let snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("built-in quick snapshot");
        let mut classifier = snapshot
            .root_plan
            .steps
            .iter()
            .find(|step| step.operation == "resource.index.classify_and_resolve_items")
            .expect("classifier step")
            .clone();
        let mut claim = claim();
        claim.batch.default_max_output_tokens = 4_096;

        assert_eq!(
            effective_pipeline_max_output_tokens(&claim.batch, &classifier),
            4_096
        );
        classifier.max_output_tokens = Some(32_768);
        assert_eq!(
            effective_pipeline_max_output_tokens(&claim.batch, &classifier),
            32_768
        );
    }

    #[test]
    fn item_prompt_context_carries_package_identity_and_classifier_rationale() {
        let (snapshot, _, checkpoint) = classifier_checkpoint_fixture(false);
        let plan = snapshot
            .item_plans
            .iter()
            .find(|plan| {
                checkpoint
                    .classification
                    .as_ref()
                    .and_then(|classification| classification.items[0].pipeline_id.as_deref())
                    == Some(plan.pipeline_id.as_str())
            })
            .expect("selected plan");
        let step = plan
            .steps
            .iter()
            .find(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
            .expect("first LLM step");
        let work = ResourceIndexPipelineWork {
            ordinal: 2,
            kind: ResourceIndexPipelineWorkKind::ItemFields,
            pipeline_id: plan.pipeline_id.clone(),
            plan_hash: plan.plan_hash.clone(),
            node_id: step.node_id.clone(),
            step_id: "attempt-1-item-fields".to_owned(),
            item_ids: vec!["item-001".to_owned()],
            frozen_route: checkpoint.work[0].frozen_route.clone(),
        };
        let mut working = claim().resource;
        working.package_name = "Whisper of the House Build.22920129".to_owned();
        working.items = vec![item(1)];
        let inputs =
            pipeline_item_inputs(&work, plan, step, &working, &checkpoint).expect("item inputs");
        let input = inputs.get("item-001").expect("item context");
        assert_eq!(
            input
                .pointer("/package_context/package_name")
                .and_then(Value::as_str),
            Some("Whisper of the House Build.22920129")
        );
        assert_eq!(
            input
                .pointer("/classification_context/rationale")
                .and_then(Value::as_str),
            Some("The operator must resolve an ambiguous mechanical signature.")
        );
        assert_eq!(
            input
                .pointer("/classification_context/pipeline_id")
                .and_then(Value::as_str),
            Some(plan.pipeline_id.as_str())
        );
    }

    fn staged_workbench_search_fixture(
        llm: &MockLlm,
    ) -> (
        ResourceIndexPipelineBatchSnapshot,
        LlmToolboxRoute,
        ResourceManagerResourceInfo,
        ResourceIndexPipelineRunCheckpoint,
    ) {
        let snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH,
        )
        .expect("built-in research snapshot");
        let plan = snapshot
            .item_plans
            .iter()
            .find(|plan| plan.classification_id == "resource.software")
            .expect("software plan");
        let step = plan
            .steps
            .iter()
            .find(|step| step.node_id == "search_software_reputation")
            .expect("software network-search step");
        assert!(
            step.capability_hints
                .iter()
                .any(|capability| capability == "network_search")
        );
        let default_route = LlmToolboxRoute {
            channel_id: "default-channel".to_owned(),
            model_id: "default-model".to_owned(),
            definition_fingerprint: "d".repeat(64),
        };
        let item_id = "item-001".to_owned();
        let source_fingerprint = "c".repeat(64);
        let provenance = yichen_contracts::ResourceIndexFactProvenance {
            kind: yichen_contracts::ResourceIndexFactProvenanceKind::ModelGenerated,
            producer_id: "resource.fact_stage".to_owned(),
            run_id: Some("resource-fact-run-1".to_owned()),
            model_ref: Some("default-channel/default-model".to_owned()),
            source_urls: Vec::new(),
            recorded_at_unix_ms: 20,
        };
        let required_fact = yichen_contracts::ResourceIndexFactKey {
            item_id: Some(item_id.clone()),
            field_id: "fact.canonical_title".to_owned(),
        };
        let fact_snapshot = yichen_contracts::ResourceIndexFactSnapshot {
            schema_id: yichen_contracts::RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
            schema_version: yichen_contracts::RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
            revision: 1,
            generation: 1,
            credential_revision: 1,
            source_fingerprint_sha256: source_fingerprint.clone(),
            item_ids: vec![item_id.clone()],
            required_facts: vec![required_fact],
            script_values: Vec::new(),
            generated_values: vec![yichen_contracts::ResourceIndexGeneratedFactValue {
                item_id: Some(item_id.clone()),
                value: yichen_contracts::ResourceIndexFieldValue {
                    field_id: "fact.canonical_title".to_owned(),
                    status: yichen_contracts::ResourceIndexFieldValueStatus::Known,
                    values: vec![json!("CPU-Z")],
                    evidence_urls: Vec::new(),
                },
                provenance: provenance.clone(),
            }],
            human_overrides: Vec::new(),
            classifications: vec![yichen_contracts::ResourceIndexClassificationFact {
                item_id: item_id.clone(),
                generated: yichen_contracts::ResourceIndexClassificationValue {
                    status: yichen_contracts::ResourceIndexFieldValueStatus::Known,
                    classification_id: Some(plan.classification_id.clone()),
                    confidence_basis_points: Some(9_500),
                    rationale: Some("Stage 1 facts identify a software package.".to_owned()),
                    provenance,
                },
                human_override: None,
            }],
            requires_review: true,
            captured_at_unix_ms: 20,
        };
        fact_snapshot.validate().expect("valid Stage 1 facts");
        let facts_receipt = yichen_contracts::ResourceIndexFactsReceipt {
            receipt_id: "resource-facts-receipt-1".to_owned(),
            run_id: "resource-fact-run-1".to_owned(),
            status: ResourceIndexStageReceiptStatus::Completed,
            fact_snapshot_revision: fact_snapshot.revision,
            fact_snapshot_sha256: fact_snapshot
                .canonical_sha256()
                .expect("fact snapshot digest"),
            completed_at_unix_ms: 20,
        };
        let classification = yichen_resource::ResourceIndexClassificationDecision {
            profile_id: snapshot.profile_id.clone(),
            items: vec![yichen_resource::ResourceIndexItemClassificationDecision {
                item_id: item_id.clone(),
                resolution: ResourceIndexItemClassificationResolution::Resolved,
                pipeline_id: Some(plan.pipeline_id.clone()),
                classification_id: Some(plan.classification_id.clone()),
                confidence_basis_points: 9_500,
                needs_confirmation: false,
                rationale: "Stage 1 facts identify a software package.".to_owned(),
            }],
        };
        let stage1_facts = ResourceIndexPipelineStage1FactsBinding {
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            fact_snapshot,
            facts_receipt,
        };
        let mut checkpoint = ResourceIndexPipelineRunCheckpoint::new_from_stage1_facts(
            &snapshot,
            source_fingerprint,
            Vec::new(),
            classification,
            stage1_facts,
            Vec::new(),
        );
        checkpoint.frozen_routes =
            freeze_selected_pipeline_routes(llm, &trace(), &snapshot, &default_route, &checkpoint)
                .expect("selected pipeline routes");
        extend_pipeline_work_after_classification(&mut checkpoint, &snapshot, 1)
            .expect("staged pipeline work");
        let current_work_index = checkpoint
            .work
            .iter()
            .position(|work| work.node_id == step.node_id)
            .expect("network-search work");
        for work in checkpoint.work.iter().take(current_work_index) {
            assert_eq!(work.kind, ResourceIndexPipelineWorkKind::ItemFields);
            let (_, completed_step) =
                pipeline_step(&snapshot, &work.pipeline_id, &work.plan_hash, &work.node_id)
                    .expect("completed fixture step");
            checkpoint
                .item_outputs
                .push(ResourceIndexPipelineItemOutputCheckpoint {
                    step_id: work.step_id.clone(),
                    pipeline_id: work.pipeline_id.clone(),
                    plan_hash: work.plan_hash.clone(),
                    output: ResourceIndexItemNodeBatchOutput {
                        node_id: work.node_id.clone(),
                        items: vec![yichen_resource::ResourceIndexItemNodeFieldOutput {
                            item_id: "item-001".to_owned(),
                            fields: completed_step
                                .fields
                                .iter()
                                .map(|field| ResourceIndexFieldValue {
                                    field_id: field.field.field_id.clone(),
                                    status: ResourceIndexFieldValueStatus::Unknown,
                                    values: Vec::new(),
                                    evidence_urls: Vec::new(),
                                })
                                .collect(),
                        }],
                    },
                });
        }
        checkpoint.current_work_index =
            u32::try_from(current_work_index).expect("bounded work index");
        checkpoint
            .validate(&snapshot, &default_route)
            .expect("valid staged search checkpoint");

        let mut working = claim().resource;
        working.package_name = "CPU-Z portable package".to_owned();
        working.items = vec![item(1)];
        working.item_count = 1;
        (snapshot, default_route, working, checkpoint)
    }

    #[test]
    fn staged_network_capability_freezes_workbench_evidence_and_legacy_policy_stays_distinct() {
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let (snapshot, default_route, working, mut checkpoint) =
            staged_workbench_search_fixture(&llm);
        let work = checkpoint.current_work().expect("search work").clone();
        let (plan, step) =
            pipeline_step(&snapshot, &work.pipeline_id, &work.plan_hash, &work.node_id)
                .expect("frozen search step");

        let mut network_step_with_plain_name = step.clone();
        network_step_with_plain_name.node_id = "plain_semantic_node".to_owned();
        assert!(staged_pipeline_uses_workbench_search(
            &checkpoint,
            &work,
            &network_step_with_plain_name,
        ));
        let mut search_named_step_without_capability = step.clone();
        search_named_step_without_capability.node_id = "search_in_name_only".to_owned();
        search_named_step_without_capability
            .capability_hints
            .retain(|capability| capability != "network_search");
        assert!(!staged_pipeline_uses_workbench_search(
            &checkpoint,
            &work,
            &search_named_step_without_capability,
        ));

        let mut control_calls = 0_u32;
        apply_staged_pipeline_workbench_search(
            &llm,
            &trace(),
            &working,
            &mut checkpoint,
            &work,
            step,
            &mut || {
                control_calls = control_calls.saturating_add(1);
                Ok(())
            },
        )
        .expect("freeze Workbench search evidence");
        assert!(
            control_calls >= 1,
            "the item fence always checks at least once"
        );
        // Polling in controlled_web_search adds one call per 100ms interval until
        // the search thread finishes, so the exact total is intentionally not
        // asserted; idempotency is covered by the second call below.
        apply_staged_pipeline_workbench_search(
            &llm,
            &trace(),
            &working,
            &mut checkpoint,
            &work,
            step,
            &mut || panic!("frozen evidence must make search idempotent"),
        )
        .expect("reuse frozen Workbench evidence");
        let search_calls = llm.web_search_calls.lock().expect("search calls");
        assert_eq!(search_calls.len(), 1);
        assert!(search_calls[0].query.contains("CPU-Z"));
        drop(search_calls);

        let retained_url = "https://example.com/products/stage2-fixture";
        let evidence = checkpoint
            .search_evidence_by_step
            .get(&work.step_id)
            .expect("checkpoint search evidence");
        assert_eq!(evidence.step_id, work.step_id);
        assert_eq!(evidence.node_id, work.node_id);
        assert_eq!(evidence.items[0].item_id, "item-001");
        assert_eq!(evidence.items[0].result.results[0].url, retained_url);
        assert_eq!(
            checkpoint
                .retained_evidence_by_item
                .get("item-001")
                .expect("retained item evidence"),
            &[retained_url.to_owned()]
        );
        checkpoint
            .validate(&snapshot, &default_route)
            .expect("checkpoint evidence is durable and valid");

        let inputs =
            pipeline_item_inputs(&work, plan, step, &working, &checkpoint).expect("item inputs");
        assert_eq!(
            inputs["item-001"]
                .pointer("/workbench_search_evidence/results/0/url")
                .and_then(Value::as_str),
            Some(retained_url)
        );
        let operator_rule = pipeline_operator_rule(step, "Use verified facts.", true);
        assert!(operator_rule.contains("Use only the supplied Workbench search evidence"));
        assert!(operator_rule.contains("do not invoke provider-native search"));

        let unretained_url = "https://unretained.example.com/product";
        let output = normalized_output(
            &json!({
                "schema_id": "yichen.resource_index.node_fields",
                "schema_version": 1,
                "node_id": step.node_id,
                "items": [{
                    "item_id": "item-001",
                    "fields": [
                        {
                            "field_id": "software.reputation_and_risks",
                            "status": "known",
                            "values": [{
                                "claim": "A review describes the release.",
                                "source_type": "review"
                            }],
                            "evidence_urls": [unretained_url]
                        }
                    ]
                }]
            })
            .to_string(),
        );
        let empty_evidence = BTreeMap::from([("item-001".to_owned(), Vec::new())]);
        assert_eq!(
            pipeline_item_evidence_policy(step, &checkpoint),
            ResourceIndexEvidencePolicy::RetainedOnly
        );
        let staged_error = parse_pipeline_item_field_output(
            &output,
            step,
            &work.item_ids,
            &empty_evidence,
            pipeline_item_evidence_policy(step, &checkpoint),
        )
        .expect_err("staged node must reject evidence not frozen by Workbench");
        assert_eq!(
            staged_error.kind(),
            ResourceIndexFieldIoErrorKind::EvidenceMismatch
        );

        let mut legacy_checkpoint = checkpoint;
        legacy_checkpoint.stage1_facts = None;
        assert_eq!(
            pipeline_item_evidence_policy(step, &legacy_checkpoint),
            ResourceIndexEvidencePolicy::DiscoverAndRetain
        );
        parse_pipeline_item_field_output(
            &output,
            step,
            &work.item_ids,
            &empty_evidence,
            pipeline_item_evidence_policy(step, &legacy_checkpoint),
        )
        .expect("legacy network node may discover and retain direct evidence");
    }

    #[test]
    fn structurally_valid_all_unknown_output_gets_one_completion_retry() {
        let snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("built-in quick snapshot");
        let step = snapshot
            .item_plans
            .iter()
            .flat_map(|plan| &plan.steps)
            .find(|step| step.node_id == "summarize_software_basics")
            .expect("software summary step");
        let mut output = ResourceIndexItemNodeBatchOutput {
            node_id: step.node_id.clone(),
            items: vec![yichen_resource::ResourceIndexItemNodeFieldOutput {
                item_id: "item-001".to_owned(),
                fields: step
                    .fields
                    .iter()
                    .map(|field| ResourceIndexFieldValue {
                        field_id: field.field.field_id.clone(),
                        status: ResourceIndexFieldValueStatus::Unknown,
                        values: Vec::new(),
                        evidence_urls: Vec::new(),
                    })
                    .collect(),
            }],
        };
        assert_eq!(
            item_semantic_completion_paths(step, &output),
            vec!["items[0].fields".to_owned()]
        );
        output.items[0].fields[0].status = ResourceIndexFieldValueStatus::Known;
        output.items[0].fields[0].values = vec![json!("CPU-Z 2.16")];
        assert!(item_semantic_completion_paths(step, &output).is_empty());
    }

    #[test]
    fn completion_feedback_uses_active_profile_coverage_not_structural_validity() {
        let snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("built-in quick snapshot");
        let plan = snapshot
            .item_plans
            .iter()
            .find(|plan| plan.classification_id == "resource.software")
            .expect("software plan");
        let mut indexed_item = item(1);
        indexed_item.llm_semantics.category = Some(plan.classification_id.clone());
        for field in plan
            .steps
            .iter()
            .filter(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
            .flat_map(|step| &step.fields)
        {
            indexed_item.llm_semantics.pipeline_fields.insert(
                field.field.field_id.clone(),
                json!({
                    "pipeline_id": plan.pipeline_id,
                    "plan_hash": plan.plan_hash,
                    "status": "known",
                }),
            );
        }
        let mut indexed_claim = claim();
        indexed_claim.batch.pipeline_snapshot = Some(snapshot.clone());
        let mut document = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: indexed_claim.source.package_name.clone(),
                credential_revision: indexed_claim.source.credential_revision,
                folder_modified_at_unix_ms: indexed_claim.source.folder_modified_at_unix_ms,
                total_size_bytes: indexed_claim.source.total_size_bytes,
                captured_at_unix_ms: 30,
            },
            package_script_facts: indexed_claim.resource.script_facts.clone(),
            package_semantics: ResourceManagerPackageLlmSemantics {
                short_summary: Some("One indexed software package.".to_owned()),
                ..Default::default()
            },
            items: vec![indexed_item],
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: Default::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: indexed_claim.run.run_id.clone(),
                pipeline_id: snapshot.root_plan.pipeline_id.clone(),
                pipeline_version: u64::from(snapshot.root_plan.pipeline_version),
                script_producers: vec!["test.extractor".to_owned()],
                semantic_producers: vec!["resource.index.pipeline".to_owned()],
                committed_at_unix_ms: 30,
            },
        };
        assert!(!pipeline_document_has_semantic_gaps(
            &indexed_claim,
            &document
        ));
        document.items[0]
            .llm_semantics
            .pipeline_fields
            .values_mut()
            .next()
            .expect("semantic field")["status"] = json!("unknown");
        assert!(pipeline_document_has_semantic_gaps(
            &indexed_claim,
            &document
        ));
    }

    #[test]
    fn staged_route_freeze_ignores_an_unselected_unavailable_binding() {
        let snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("built-in quick snapshot");
        let default_route = LlmToolboxRoute {
            channel_id: "default-channel".to_owned(),
            model_id: "default-model".to_owned(),
            definition_fingerprint: "d".repeat(64),
        };
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let initial_routes =
            freeze_pipeline_classification_route(&llm, &trace(), &snapshot, &default_route)
                .expect("classifier route");
        assert_eq!(initial_routes.len(), 1);
        let classifier = snapshot
            .root_plan
            .steps
            .iter()
            .find(|step| step.operation == "resource.index.classify_and_resolve_items")
            .expect("classifier");
        let classification_work = pipeline_work(
            1,
            1,
            ResourceIndexPipelineWorkKind::Classification,
            &snapshot.root_plan,
            classifier,
            Vec::new(),
            &initial_routes,
        )
        .expect("classification work");
        let selected = snapshot.item_plans.first().expect("selected plan");
        let unselected = snapshot
            .item_plans
            .iter()
            .find(|plan| plan.pipeline_id != selected.pipeline_id)
            .expect("unselected plan");
        let mut checkpoint = ResourceIndexPipelineRunCheckpoint::new(
            &snapshot,
            "c".repeat(64),
            initial_routes,
            classification_work,
        );
        checkpoint.classification = Some(yichen_resource::ResourceIndexClassificationDecision {
            profile_id: snapshot.profile_id.clone(),
            items: vec![yichen_resource::ResourceIndexItemClassificationDecision {
                item_id: "item-001".to_owned(),
                resolution: ResourceIndexItemClassificationResolution::Resolved,
                pipeline_id: Some(selected.pipeline_id.clone()),
                classification_id: Some(selected.classification_id.clone()),
                confidence_basis_points: 9_000,
                needs_confirmation: false,
                rationale: "fixture".to_owned(),
            }],
        });
        checkpoint
            .retained_evidence_by_item
            .insert("item-001".to_owned(), Vec::new());

        let mut unavailable_unselected_snapshot = snapshot.clone();
        let unavailable = unavailable_unselected_snapshot
            .item_plans
            .iter_mut()
            .find(|plan| plan.pipeline_id == unselected.pipeline_id)
            .expect("unselected mutable plan")
            .steps
            .iter_mut()
            .find(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
            .expect("unselected LLM step");
        unavailable.execution_binding = Some(ResourceIndexModelBindingIntent::Explicit {
            channel_id: "unavailable-channel".to_owned(),
            model_id: "unavailable-model".to_owned(),
        });
        let routes = freeze_selected_pipeline_routes(
            &llm,
            &trace(),
            &unavailable_unselected_snapshot,
            &default_route,
            &checkpoint,
        )
        .expect("only selected bindings are resolved");
        assert!(
            routes
                .iter()
                .all(|route| route.pipeline_id != unselected.pipeline_id)
        );
        assert!(
            routes
                .iter()
                .any(|route| route.pipeline_id == selected.pipeline_id)
        );
    }

    fn classifier_checkpoint_fixture(
        pending: bool,
    ) -> (
        ResourceIndexPipelineBatchSnapshot,
        LlmToolboxRoute,
        ResourceIndexPipelineRunCheckpoint,
    ) {
        let snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("built-in quick snapshot");
        let default_route = LlmToolboxRoute {
            channel_id: "default-channel".to_owned(),
            model_id: "default-model".to_owned(),
            definition_fingerprint: "d".repeat(64),
        };
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let frozen_routes =
            freeze_pipeline_classification_route(&llm, &trace(), &snapshot, &default_route)
                .expect("classifier route");
        let classifier = snapshot
            .root_plan
            .steps
            .iter()
            .find(|step| step.operation == "resource.index.classify_and_resolve_items")
            .expect("classifier");
        let classification_work = pipeline_work(
            1,
            1,
            ResourceIndexPipelineWorkKind::Classification,
            &snapshot.root_plan,
            classifier,
            Vec::new(),
            &frozen_routes,
        )
        .expect("classification work");
        let mut checkpoint = ResourceIndexPipelineRunCheckpoint::new(
            &snapshot,
            "c".repeat(64),
            frozen_routes,
            classification_work,
        );
        let selected = snapshot.item_plans.first().expect("selected item plan");
        checkpoint.classification = Some(yichen_resource::ResourceIndexClassificationDecision {
            profile_id: snapshot.profile_id.clone(),
            items: vec![yichen_resource::ResourceIndexItemClassificationDecision {
                item_id: "item-001".to_owned(),
                resolution: if pending {
                    ResourceIndexItemClassificationResolution::Unresolved
                } else {
                    ResourceIndexItemClassificationResolution::Resolved
                },
                pipeline_id: (!pending).then(|| selected.pipeline_id.clone()),
                classification_id: (!pending).then(|| selected.classification_id.clone()),
                confidence_basis_points: 3_000,
                needs_confirmation: pending,
                rationale: "The operator must resolve an ambiguous mechanical signature."
                    .to_owned(),
            }],
        });
        checkpoint
            .retained_evidence_by_item
            .insert("item-001".to_owned(), Vec::new());
        checkpoint
            .validate(&snapshot, &default_route)
            .expect("classifier-only checkpoint");
        (snapshot, default_route, checkpoint)
    }

    fn request_for_checkpoint_work(
        run_id: &str,
        work: &ResourceIndexPipelineWork,
    ) -> LlmToolboxSubmitRequest {
        let request = LlmToolboxSubmitRequest {
            job_id: run_id.to_owned(),
            step_id: work.step_id.clone(),
            channel_id: Some(work.frozen_route.route.channel_id.clone()),
            model_id: Some(work.frozen_route.route.model_id.clone()),
            definition_fingerprint: Some(work.frozen_route.route.definition_fingerprint.clone()),
            operation: work.frozen_route.operation,
            required_capabilities: work.frozen_route.required_capabilities.clone(),
            input: json!({"messages": [{"role": "user", "content": "fixture"}]}),
            parameters: json!({}),
        };
        request.validate().expect("valid fixture request");
        request
    }

    fn accepted_classifier_invocation(
        checkpoint: &ResourceIndexPipelineRunCheckpoint,
    ) -> ResourceManagerIndexLlmInvocation {
        let classifier_work = checkpoint.current_work().expect("classifier work");
        let mut request = request_for_checkpoint_work("resource-index-run-test", classifier_work);
        let mut previous_step_ids = Vec::new();
        if checkpoint.repair_attempt > 0 {
            previous_step_ids.push(classifier_work.step_id.clone());
            for repair_attempt in 1..checkpoint.repair_attempt {
                previous_step_ids.push(format!(
                    "{}-repair-{repair_attempt}",
                    classifier_work.step_id
                ));
            }
            request.step_id = format!(
                "{}-repair-{}",
                classifier_work.step_id, checkpoint.repair_attempt
            );
            request
                .validate()
                .expect("valid repaired classifier request");
        }
        ResourceManagerIndexLlmInvocation {
            generation: 1,
            phase: ResourceManagerIndexLlmInvocationPhase::Accepted,
            request,
            llm_task_id: Some("paid-classification-receipt".to_owned()),
            previous_started_steps: u32::from(checkpoint.repair_attempt),
            previous_step_ids,
            terminal_error_code: None,
            generation_started_at_unix_ms: 30,
            prepared_at_unix_ms: 30,
            context: serde_json::to_value(checkpoint).expect("checkpoint JSON"),
        }
    }

    #[test]
    fn executor_checkpoint_dispatch_preserves_v3_and_unknown_error_codes() {
        let (_, _, checkpoint) = classifier_checkpoint_fixture(false);
        let mut context = serde_json::to_value(checkpoint).expect("checkpoint JSON");
        context.as_object_mut().expect("checkpoint object").insert(
            "engine_version".to_owned(),
            json!(yichen_resource::RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION),
        );
        assert_eq!(
            decode_pipeline_checkpoint_context(&context)
                .expect_err("v3 is not handled by the v2 executor")
                .code,
            yichen_resource::RESOURCE_INDEX_PIPELINE_ENGINE_UNSUPPORTED_CODE
        );

        context
            .as_object_mut()
            .expect("checkpoint object")
            .insert("engine_version".to_owned(), json!(91));
        assert_eq!(
            decode_pipeline_checkpoint_context(&context)
                .expect_err("unknown engine is rejected independently")
                .code,
            yichen_resource::RESOURCE_INDEX_PIPELINE_ENGINE_UNKNOWN_CODE
        );
    }

    #[test]
    fn pending_classification_is_a_durable_wait_not_a_failure() {
        let (snapshot, default_route, checkpoint) = classifier_checkpoint_fixture(true);
        let invocation = accepted_classifier_invocation(&checkpoint);
        checkpoint
            .validate_request(&snapshot, &default_route, &invocation.request)
            .expect("pending decision remains bound to the accepted classifier request");
        let receipt = invocation.llm_task_id.clone();
        let mut ledger = MemoryInvocationLedger {
            current: Some(invocation),
            ..MemoryInvocationLedger::default()
        };

        let current = ledger.current().expect("accepted invocation");
        let error = persist_pending_classification_wait(
            &mut ledger,
            &snapshot,
            &default_route,
            &current,
            &checkpoint,
            31,
        )
        .expect("durable confirmation wait disposition");

        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::AwaitingClassificationConfirmation
        );
        assert_eq!(ledger.classification_confirmation_waits, vec![checkpoint]);
        let retained = ledger.current().expect("accepted receipt is retained");
        assert_eq!(
            retained.phase,
            ResourceManagerIndexLlmInvocationPhase::Accepted
        );
        assert_eq!(retained.llm_task_id, receipt);
        assert!(retained.terminal_error_code.is_none());
    }

    #[test]
    fn confirmed_classification_resumes_same_lineage_without_repeating_classifier() {
        let (snapshot, default_route, mut checkpoint) = classifier_checkpoint_fixture(false);
        checkpoint.repair_attempt = 1;
        let accepted = accepted_classifier_invocation(&checkpoint);
        checkpoint
            .validate_request(&snapshot, &default_route, &accepted.request)
            .expect("accepted repaired classifier request");
        let classifier_step_id = accepted.request.step_id.clone();
        let classifier_receipt = accepted.llm_task_id.clone();
        assert!(is_confirmed_classifier_resume(&checkpoint, &accepted));
        let llm = MockLlm::new(MockMode::DynamicSuccess);

        advance_confirmed_classification_checkpoint(
            &llm,
            &trace(),
            &snapshot,
            &default_route,
            1,
            &mut checkpoint,
        )
        .expect("confirmed checkpoint advances");

        assert_eq!(llm.submit_calls.lock().expect("submit calls").len(), 0);
        assert_eq!(checkpoint.current_work_index, 1);
        assert_eq!(checkpoint.repair_attempt, 0);
        let next = checkpoint.current_work().expect("selected next work");
        assert_ne!(next.kind, ResourceIndexPipelineWorkKind::Classification);
        assert_ne!(next.step_id, classifier_step_id);

        let mut ledger = MemoryInvocationLedger {
            current: Some(accepted),
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };
        let next_request = request_for_checkpoint_work("resource-index-run-test", next);
        ledger
            .prepare(
                &next_request,
                0,
                30,
                &pipeline_checkpoint_context(&checkpoint).expect("bounded checkpoint"),
                32,
            )
            .expect("same invocation lineage advances");
        let resumed = ledger.current().expect("next prepared invocation");
        assert_eq!(resumed.generation, 1);
        assert_eq!(resumed.generation_started_at_unix_ms, 30);
        assert_eq!(resumed.request.job_id, "resource-index-run-test");
        assert_eq!(resumed.previous_started_steps, 0);
        assert!(resumed.previous_step_ids.is_empty());
        assert_eq!(
            classifier_receipt.as_deref(),
            Some("paid-classification-receipt")
        );
        assert_eq!(llm.submit_calls.lock().expect("submit calls").len(), 0);
    }

    #[test]
    fn parsed_classification_survives_route_unavailability_without_repoll_or_resubmit() {
        let (snapshot, default_route, parsed_checkpoint) = classifier_checkpoint_fixture(false);
        let mut pre_parse_checkpoint = parsed_checkpoint.clone();
        pre_parse_checkpoint.classification = None;
        pre_parse_checkpoint.retained_evidence_by_item.clear();
        let accepted = accepted_classifier_invocation(&pre_parse_checkpoint);
        let receipt = accepted.llm_task_id.clone();
        let mut ledger = MemoryInvocationLedger {
            current: Some(accepted),
            ..MemoryInvocationLedger::default()
        };

        ledger
            .checkpoint_parsed_classification(&parsed_checkpoint, 31)
            .expect("strictly parsed classification is durable before route lookup");
        let persisted = ledger.current().expect("accepted classifier receipt");
        assert_eq!(
            persisted.phase,
            ResourceManagerIndexLlmInvocationPhase::Accepted
        );
        assert_eq!(persisted.llm_task_id, receipt);
        assert_eq!(
            decode_resource_index_pipeline_v2_checkpoint(&persisted.context)
                .expect("persisted checkpoint"),
            parsed_checkpoint
        );

        let selected_pipeline_id = parsed_checkpoint
            .classification
            .as_ref()
            .and_then(|decision| decision.items.first())
            .and_then(|item| item.pipeline_id.as_deref())
            .expect("selected pipeline");
        let mut unavailable_snapshot = snapshot.clone();
        unavailable_snapshot
            .item_plans
            .iter_mut()
            .find(|plan| plan.pipeline_id == selected_pipeline_id)
            .and_then(|plan| {
                plan.steps
                    .iter_mut()
                    .find(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
            })
            .expect("selected LLM route")
            .execution_binding = Some(ResourceIndexModelBindingIntent::Explicit {
            channel_id: "unavailable-channel".to_owned(),
            model_id: "unavailable-model".to_owned(),
        });
        let llm = MockLlm::new(MockMode::DynamicSuccess);
        let mut first_resume = parsed_checkpoint.clone();
        let first_error = advance_confirmed_classification_checkpoint(
            &llm,
            &trace(),
            &unavailable_snapshot,
            &default_route,
            1,
            &mut first_resume,
        )
        .expect_err("selected route is temporarily unavailable");
        assert_eq!(
            first_error.disposition,
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        );

        let mut recovered = decode_resource_index_pipeline_v2_checkpoint(
            &ledger
                .current()
                .expect("durable accepted invocation")
                .context,
        )
        .expect("recover parsed checkpoint");
        let second_error = advance_confirmed_classification_checkpoint(
            &llm,
            &trace(),
            &unavailable_snapshot,
            &default_route,
            1,
            &mut recovered,
        )
        .expect_err("recovery retries only route resolution");
        assert_eq!(
            second_error.disposition,
            DirectIndexErrorDisposition::ResumeCurrentInvocation
        );
        assert!(llm.submit_calls.lock().expect("submit calls").is_empty());
        assert_eq!(
            ledger
                .current()
                .expect("receipt remains accepted")
                .llm_task_id,
            receipt
        );
    }

    #[test]
    fn dependency_projection_marks_large_values_as_incomplete_with_a_digest() {
        let source = json!({"body": "x".repeat(8_192)});
        let projected = compact_pipeline_value(&source).expect("bounded projection");
        assert_eq!(
            projected.get("projection").and_then(Value::as_str),
            Some("bounded_preview")
        );
        assert_eq!(
            projected.get("complete").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            projected
                .get("sha256")
                .and_then(Value::as_str)
                .map(str::len),
            Some(64)
        );
        assert!(
            serde_json::to_vec(&projected)
                .expect("projection JSON")
                .len()
                < serde_json::to_vec(&source).expect("source JSON").len()
        );
    }

    #[test]
    fn custom_scheme_fields_use_atomic_contracts_and_strict_typed_writeback() {
        let snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("built-in quick snapshot");
        let aggregate = snapshot
            .root_plan
            .steps
            .iter()
            .find(|step| step.operation == "resource.index.aggregate_package_semantics")
            .expect("aggregate step");
        let definitions = vec![
            ResourceIndexCustomFieldDefinition {
                field_id: "audience".to_owned(),
                display_name: "Audience".to_owned(),
                explanation: "The intended reader group for this resource.".to_owned(),
                instructions: "Choose the intended reader group.".to_owned(),
                format: ResourceIndexCustomFieldFormat::SingleChoice,
                min_values: 1,
                max_values: 1,
                options: vec!["student".to_owned(), "researcher".to_owned()],
            },
            ResourceIndexCustomFieldDefinition {
                field_id: "topics".to_owned(),
                display_name: "Topics".to_owned(),
                explanation: "The main subjects covered by this resource.".to_owned(),
                instructions: "Choose all matching topics.".to_owned(),
                format: ResourceIndexCustomFieldFormat::MultiChoice,
                min_values: 1,
                max_values: 2,
                options: vec!["systems".to_owned(), "history".to_owned()],
            },
        ];
        let effective = package_step_with_custom_fields(aggregate, &definitions)
            .expect("custom contracts compile");
        let audience = effective
            .fields
            .iter()
            .find(|field| field.field.field_id == "custom_fields.audience")
            .expect("audience contract");
        assert_eq!(
            audience.field.explanation,
            "The intended reader group for this resource."
        );
        assert_eq!(
            audience.field.filling_requirement,
            "Choose the intended reader group."
        );
        assert!(
            audience
                .prompt_projection
                .contains("field_id: custom_fields.audience")
        );
        assert!(
            audience
                .prompt_projection
                .contains("display_name: Audience")
        );
        assert!(
            audience
                .prompt_projection
                .contains("explanation: The intended reader group for this resource.")
        );
        assert!(
            audience
                .prompt_projection
                .contains("filling_requirement: Choose the intended reader group.")
        );

        let fields = effective
            .fields
            .iter()
            .map(|compiled| {
                let values = match compiled.field.field_id.as_str() {
                    "custom_fields.audience" => vec![json!("student")],
                    "custom_fields.topics" => vec![json!("systems"), json!("history")],
                    _ => vec![json!("package summary")],
                };
                json!({
                    "field_id": compiled.field.field_id,
                    "status": "known",
                    "values": values,
                    "evidence_urls": []
                })
            })
            .collect::<Vec<_>>();
        let output = normalized_output(
            &serde_json::to_string(&json!({
                "schema_id": "yichen.resource_index.node_fields",
                "schema_version": 1,
                "node_id": effective.node_id,
                "fields": fields,
            }))
            .expect("response json"),
        );
        let parsed = parse_pipeline_field_output_with_evidence_policy(
            &output,
            &effective,
            &[],
            ResourceIndexEvidencePolicy::RetainedOnly,
        )
        .expect("strict field parser");
        let values = custom_values_from_package_output(&parsed.fields, &definitions)
            .expect("typed custom writeback");
        assert_eq!(values.get("audience"), Some(&json!("student")));
        assert_eq!(values.get("topics"), Some(&json!(["systems", "history"])));

        let mut invalid = parsed.fields;
        invalid
            .iter_mut()
            .find(|field| field.field_id == "custom_fields.audience")
            .expect("audience output")
            .values = vec![json!("invented")];
        assert_eq!(
            custom_values_from_package_output(&invalid, &definitions)
                .expect_err("choice must be configured"),
            vec!["fields.custom_fields.audience.values".to_owned()]
        );
    }

    struct CancellableSearchLlm {
        cancellation_seen: AtomicBool,
    }

    impl DirectIndexLlmPort for CancellableSearchLlm {
        fn resolve_route(
            &self,
            _trace: &TraceContext,
            _request: &LlmToolboxRouteRequest,
        ) -> Result<LlmToolboxRoute, DirectIndexLlmError> {
            Err(mock_llm_error(false))
        }

        fn submit(
            &self,
            _trace: &TraceContext,
            _request: &LlmToolboxSubmitRequest,
        ) -> Result<LlmToolboxSubmission, DirectIndexLlmError> {
            Err(mock_llm_error(false))
        }

        fn poll(
            &self,
            _trace: &TraceContext,
            _job_ref: &LlmToolboxJobRef,
        ) -> Result<LlmToolboxPollResult, DirectIndexLlmError> {
            Err(mock_llm_error(false))
        }

        fn cancel(
            &self,
            _trace: &TraceContext,
            _job_ref: &LlmToolboxJobRef,
        ) -> Result<LlmToolboxPollResult, DirectIndexLlmError> {
            Err(mock_llm_error(false))
        }

        fn web_search(
            &self,
            _trace: &TraceContext,
            _request: &LlmWebSearchRequest,
            cancellation: &AtomicBool,
        ) -> Result<LlmWebSearchResult, DirectIndexLlmError> {
            while !cancellation.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(10));
            }
            self.cancellation_seen.store(true, Ordering::Release);
            Err(mock_llm_error(true))
        }
    }

    #[test]
    fn controlled_web_search_propagates_operator_cancellation_within_one_second() {
        let llm = CancellableSearchLlm {
            cancellation_seen: AtomicBool::new(false),
        };
        let request = LlmWebSearchRequest {
            query: "resource index cancellation test".to_owned(),
            limit: Some(4),
            region: None,
            safesearch: Some(LlmWebSearchSafeSearch::Moderate),
            time_range: None,
        };
        let started = Instant::now();
        let error = controlled_web_search(
            &llm,
            &trace(),
            &request,
            DirectIndexErrorStage::General,
            &mut || {
                Err(llm_execution_error(
                    "resource.index_control_cancelled".to_owned(),
                    DirectIndexErrorDisposition::ControlCancelled,
                ))
            },
        )
        .expect_err("operator cancellation must interrupt search");
        assert_eq!(
            error.disposition,
            DirectIndexErrorDisposition::ControlCancelled
        );
        assert!(llm.cancellation_seen.load(Ordering::Acquire));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn controlled_web_search_does_not_relabel_control_fail_as_search_failure() {
        let llm = CancellableSearchLlm {
            cancellation_seen: AtomicBool::new(false),
        };
        let request = LlmWebSearchRequest {
            query: "resource index control failure test".to_owned(),
            limit: Some(4),
            region: None,
            safesearch: Some(LlmWebSearchSafeSearch::Moderate),
            time_range: None,
        };
        let error = controlled_web_search(
            &llm,
            &trace(),
            &request,
            DirectIndexErrorStage::WebSearch,
            &mut || Err(execution_error("resource.index_control_read_failed")),
        )
        .expect_err("control read failure interrupts search");
        assert_eq!(error.code, "resource.index_control_read_failed");
        assert_eq!(error.disposition, DirectIndexErrorDisposition::Fail);
        assert_eq!(error.stage, DirectIndexErrorStage::General);

        let (checkpoint, _) = staged_search_checkpoint_fixture();
        let ResourceStagedIndexAction::WebSearch {
            expected_state_revision,
            step_id,
            ..
        } = checkpoint.next_action().expect("pending search")
        else {
            panic!("fixture must be waiting for search");
        };
        let mut ledger = MemoryInvocationLedger::default();
        let returned = checkpoint_staged_facts_web_search_failure(
            &mut ledger,
            &checkpoint,
            &None,
            expected_state_revision,
            &step_id,
            error,
        )
        .expect("control failure bypasses search checkpointing");
        let StagedWebSearchFailureCheckpoint::Retry(returned) = returned else {
            panic!("control failure must bypass staged search exhaustion");
        };
        assert_eq!(returned.stage, DirectIndexErrorStage::General);
        assert_eq!(checkpoint.searches[0].failure_count, 0);
        assert!(ledger.current().is_none());
    }

    #[test]
    fn ai_review_refill_uses_only_isolated_v4_workbench_jobs() {
        let mut working = claim().resource;
        working.items = vec![item(1)];
        working.item_count = 1;
        let mechanical_input =
            staged_mechanical_input(&working, &[]).expect("refill mechanical input");
        let prompt_catalog = yichen_contracts::default_resource_index_prompt_catalog();
        let field_contracts =
            compile_resource_fact_field_contracts_for_prompt_catalog(&[], &prompt_catalog)
                .expect("refill field contracts")
                .into_iter()
                .filter(|field| {
                    matches!(
                        field.scope,
                        ResourceFactFieldScope::Item | ResourceFactFieldScope::PackageAndItem
                    )
                })
                .collect();
        let pipeline_snapshot = yichen_resource::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("pipeline snapshot");
        let (classification_options, _) = staged_pipeline_bindings(&pipeline_snapshot);
        let checkpoint = ResourceFactResearchV4Checkpoint::start(ResourceFactResearchV4Start {
            run_id: "resource-review-refill-v4-run".to_owned(),
            source_fingerprint: "a".repeat(64),
            credential_revision: 1,
            fact_generation: 2,
            mechanical_input,
            field_contracts,
            classification_options,
            prompt_catalog,
            route: route().resolved_route().expect("resolved route"),
            commit_unit: ResourceFactResearchCommitUnit {
                unit_id: "resource-review-refill-v4-unit".to_owned(),
                kind: ResourceFactResearchCommitUnitKind::StandaloneItem,
            },
            review_queue_gate: ResourceFactResearchReviewQueueGate {
                observed_revision: 1,
                pending_units: 0,
            },
        })
        .expect("review refill V4 checkpoint");
        let llm = MockLlm::new(MockMode::BoundaryItemThenInvalidFacts);
        let mut ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };

        let completion = execute_review_refill_v4_checkpoint(
            &llm,
            &trace(),
            &DirectIndexExecutionPolicy::default(),
            50,
            2,
            "resource-review-refill-v4-run",
            &checkpoint,
            &mut || Ok(()),
            &mut ledger,
        )
        .expect("AI review refill V4 completion");

        let DirectIndexExecutionCompletion::ReviewRefillFacts { snapshot, receipt } = completion
        else {
            panic!("AI review refill must return fact completion");
        };
        assert_eq!(snapshot.item_ids, vec!["item-001"]);
        assert_eq!(receipt.run_id, "resource-review-refill-v4-run");
        assert!(
            llm.web_search_calls
                .lock()
                .expect("resource-side search calls")
                .is_empty(),
            "AI re-review must not invoke the legacy resource-side search port"
        );
        let submitted = llm.submitted.lock().expect("submitted calls");
        assert_eq!(submitted.len(), 6);
        assert!(submitted.iter().all(|request| {
            request.step_id.starts_with("fact-research-v4-step-")
                && request.required_capabilities == vec!["web_search".to_owned()]
                && request.parameters.get("continuation").is_none()
                && request.parameters.pointer("/features/thinking") == Some(&json!(false))
                && request.parameters.get("provider_options").is_none()
                && request
                    .input
                    .pointer("/messages")
                    .and_then(Value::as_array)
                    .is_some_and(|messages| messages.len() == 2)
        }));
        assert_eq!(
            submitted
                .iter()
                .map(|request| request.job_id.as_str())
                .collect::<BTreeSet<_>>()
                .len(),
            6
        );
        assert_eq!(
            llm.release_calls
                .lock()
                .expect("research session release calls")
                .len(),
            6
        );
        let persisted = ledger.current().expect("committed refill checkpoint");
        let persisted_checkpoint =
            decode_review_refill_v4_checkpoint(&persisted.context).expect("V4 refill context");
        assert_eq!(
            persisted_checkpoint.restart_disposition(),
            yichen_resource::ResourceFactResearchRestartDisposition::ReviewUnitAlreadyCommitted
        );

        let terminal_failure_llm = MockLlm::new(MockMode::BoundaryItemThenFinalOutputMissingFacts);
        let mut terminal_failure_ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };
        let terminal_failure_completion = execute_review_refill_v4_checkpoint(
            &terminal_failure_llm,
            &trace(),
            &DirectIndexExecutionPolicy::default(),
            50,
            2,
            "resource-review-refill-v4-run",
            &checkpoint,
            &mut || Ok(()),
            &mut terminal_failure_ledger,
        )
        .expect("AI re-review consumes three terminal model-task failures");
        let DirectIndexExecutionCompletion::ReviewRefillFacts {
            snapshot: terminal_failure_snapshot,
            ..
        } = terminal_failure_completion
        else {
            panic!("terminal failures must freeze a refill fact review");
        };
        assert!(terminal_failure_snapshot.requires_review);
        let terminal_failure_submitted = terminal_failure_llm
            .submitted
            .lock()
            .expect("terminal failure submissions");
        assert_eq!(terminal_failure_submitted.len(), 3);
        assert!(terminal_failure_submitted.iter().all(|request| {
            request.parameters.pointer("/features/thinking") == Some(&json!(false))
                && request.parameters.get("provider_options").is_none()
        }));
        assert_eq!(
            terminal_failure_submitted
                .iter()
                .map(|request| request.job_id.as_str())
                .collect::<BTreeSet<_>>()
                .len(),
            3
        );
        assert_eq!(
            terminal_failure_llm
                .release_calls
                .lock()
                .expect("terminal failure releases")
                .len(),
            3
        );

        let release_failure_llm = MockLlm::new(MockMode::BoundaryItemThenInvalidFacts);
        *release_failure_llm
            .release_failures_remaining
            .lock()
            .expect("release failure counter") =
            u8::try_from(RESOURCE_RESEARCH_SESSION_RELEASE_ATTEMPTS).expect("bounded attempts");
        let mut release_failure_ledger = MemoryInvocationLedger {
            bounded_staged_calls: true,
            ..MemoryInvocationLedger::default()
        };
        let release_error = execute_review_refill_v4_checkpoint(
            &release_failure_llm,
            &trace(),
            &DirectIndexExecutionPolicy::default(),
            50,
            2,
            "resource-review-refill-v4-run",
            &checkpoint,
            &mut || Ok(()),
            &mut release_failure_ledger,
        )
        .expect_err("release exhaustion must remain visible");
        assert_eq!(release_error.code, "llm.research_session.release_failed");
        assert_eq!(
            release_failure_llm
                .release_calls
                .lock()
                .expect("release retry calls")
                .len(),
            RESOURCE_RESEARCH_SESSION_RELEASE_ATTEMPTS
        );
        let failed = release_failure_ledger
            .current()
            .expect("failed release invocation checkpoint");
        assert_eq!(failed.terminal_error_code, None);
        let failed_checkpoint =
            decode_review_refill_v4_checkpoint(&failed.context).expect("persisted failed release");
        assert_eq!(failed_checkpoint.state_revision, 2);
        assert_eq!(
            failed_checkpoint.restart_disposition(),
            yichen_resource::ResourceFactResearchRestartDisposition::DiscardWholeUncommittedUnit
        );
    }

    fn item(index: usize) -> ResourceManagerResourceItem {
        ResourceManagerResourceItem {
            item_id: format!("item-{index:03}"),
            source_labels: vec![format!("{index:03}.bin")],
            boundary_kind: Some(ResourceBoundaryKind::SingleFile),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: format!("items/{index:03}.bin"),
                role: "primary".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 1,
                modified_at_unix_ms: Some(20),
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
}
