//! Durable Stage 1 state machine for the staged resource-index runtime.
//!
//! The executor is deliberately reduced to driving [`ResourceStagedIndexAction`]
//! and applying the matching result. Every paid request, search query, raw
//! response, and verified projection is retained before the cursor advances, so
//! a process restart never needs to repeat completed external work.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yichen_contracts::{
    LlmToolboxOperation, LlmToolboxRoute, LlmToolboxSubmitRequest, LlmWebSearchRequest,
    LlmWebSearchResult, LlmWebSearchSafeSearch, RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID,
    RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES, RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID,
    RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION, RESOURCE_INDEX_REVIEW_MAX_SEARCH_DIAGNOSTICS,
    RESOURCE_INDEX_REVIEW_MAX_SEARCH_DIAGNOSTICS_BYTES,
    RESOURCE_INDEX_REVIEW_MAX_SEARCH_RESULT_SUMMARIES_PER_SEARCH,
    RESOURCE_INDEX_STAGE_SCHEMA_VERSION, RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS,
    RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS, RESOURCE_MANAGER_MAX_FORCE_PROMPT_BYTES,
    ResourceIndexClassificationFact, ResourceIndexClassificationValue, ResourceIndexFactKey,
    ResourceIndexFactProvenance, ResourceIndexFactProvenanceKind, ResourceIndexFactReviewUnit,
    ResourceIndexFactSnapshot, ResourceIndexFactsReceipt, ResourceIndexFieldValue,
    ResourceIndexFieldValueStatus, ResourceIndexGeneratedFactValue, ResourceIndexPromptCatalog,
    ResourceIndexPromptThinkingMode, ResourceIndexReviewSearchDiagnostic,
    ResourceIndexReviewSearchDiagnostics, ResourceIndexReviewSearchKind,
    ResourceIndexReviewSearchOutcome, ResourceIndexReviewSearchQueryOrigin,
    ResourceIndexReviewSearchRelevanceMode, ResourceIndexReviewSearchResultDisposition,
    ResourceIndexReviewSearchResultSummary, ResourceIndexScriptFactValue,
    ResourceIndexStageExecutionMode, ResourceIndexStageReceiptStatus,
    default_resource_index_prompt_catalog, validate_resource_index_max_output_tokens,
};

use crate::fact_stage::{
    ResourceFactClassificationOption, ResourceFactEvidenceBundle, ResourceFactFieldContract,
    ResourceFactFieldScope, ResourceFactGenerationContext, ResourceFactIdentityGateDecision,
    ResourceFactIdentityGateResult, ResourceFactMechanicalInput,
    ResourceFactPreparedClassificationBatch, ResourceFactPreparedQueryPlanBatch,
    ResourceFactPreparedValuesBatch, ResourceFactQueryPlan, ResourceFactSearchCoverageOutcome,
    ResourceFactSearchCoverageReceipt, ResourceFactSearchPurpose, ResourceFactStageIoError,
    ResourceFactStageIoErrorKind, ResourceFactTarget, ResourceFactTargetQueries,
    ResourceFactValuesAssembly, ResourceFactVerifiedFacts, ResourceFactVerifiedTarget,
    merge_resource_fact_classification_batches, merge_resource_fact_query_plan_batches_with_fields,
    merge_resource_fact_values_batches, normalize_resource_fact_search_results,
    parse_resource_fact_classification_batch_output, parse_resource_fact_identity_gate_output,
    parse_resource_fact_query_plan_batch, parse_resource_fact_values_batch_output,
    prepare_resource_fact_classification_batches, prepare_resource_fact_identity_gate_request,
    prepare_resource_fact_query_plan_batches, prepare_resource_fact_values_batches_for_keys,
    resource_fact_search_purpose_for_field, validate_resource_fact_query_plan_target_anchors,
};
use crate::pipeline_runtime::{
    RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION,
    resource_index_request_matches_legacy_submission_variant,
    resource_index_request_matches_submission_variant, resource_index_submission_semantic_step_id,
};
use crate::prompt_catalog_runtime::{
    ResourceIndexCompiledPrompt, ResourceIndexPromptDynamicPayload,
    apply_resource_index_prompt_to_existing_request, apply_resource_index_prompt_to_request,
    prompt_payload_from_existing_request,
};

const STAGED_FACT_PIPELINE_ID: &str = "resource.fact_stage";
const STAGED_DISPATCH_PIPELINE_ID: &str = "resource.classification_dispatch";
const STAGED_IDENTITY_GATE_NODE_ID: &str = "gate_item_identity";
const STAGED_QUERY_NODE_ID: &str = "plan_fact_queries";
const STAGED_SEARCH_NODE_ID: &str = "search_fact_query";
const STAGED_VALUES_NODE_ID: &str = "fill_fact_values";
const STAGED_CLASSIFICATION_NODE_ID: &str = "classify_verified_facts";
const STAGED_COMMIT_NODE_ID: &str = "commit_fact_snapshot";
const STAGED_DISPATCH_NODE_ID: &str = "begin_classification_pipelines";
/// Each logical Stage 1 model call may be attempted three times in total:
/// one original submission plus two schema/semantic correction submissions.
const STAGED_MAX_REPAIR_ATTEMPTS: u8 = 2;
const STAGED_SEARCH_RESULT_LIMIT: u32 = 5;
pub const RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES: u8 = 3;
const STAGED_MAX_RUN_ID_BYTES: usize = 80;
/// One frozen Stage 1 run may reserve at most this many paid model submissions,
/// including its original call and two bounded repair calls for every batch.
pub const RESOURCE_STAGED_INDEX_MAX_MODEL_SUBMISSIONS: u32 = 32_768;
/// This includes paid submissions, Workbench searches, physical commit,
/// classification handoff, and one terminal observation.
pub const RESOURCE_STAGED_INDEX_MAX_ACTIONS: u32 = 36_864;
/// Structural search capacity checked before Stage 1 can make its first paid
/// call and again against every recovered checkpoint.
pub const RESOURCE_STAGED_INDEX_MAX_WEB_SEARCHES: u32 = 2_048;
/// Actual paid submissions archived by one v3 checkpoint. Structural capacity
/// is intentionally larger because evidence-dependent batching is pessimistic.
pub const RESOURCE_STAGED_INDEX_ACTUAL_MODEL_SUBMISSION_LIMIT: u32 = 256;
/// Absolute executor loop fence, independent from pessimistic structural
/// capacity estimates.
pub const RESOURCE_STAGED_INDEX_ACTION_LOOP_LIMIT: u32 = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceStagedIndexBudget {
    /// Exact query-plan batch count frozen before the first paid call.
    pub query_plan_batches: u32,
    /// Safe upper bound: every applicable item field may run once broadly and
    /// once after targeted coverage; package fields run once.
    pub fact_value_batches: u32,
    /// Safe upper bound: every item/field/classification tuple may be isolated.
    pub classification_batches: u32,
    /// Exact upper bound: one broad package query when needed, then one broad
    /// item query plus every structurally distinct unresolved focus per item.
    pub max_web_searches: u32,
    /// Originals plus at most two repair submissions for every model batch.
    pub max_model_submissions: u32,
    /// Complete driver-loop ceiling for this frozen checkpoint.
    pub max_actions: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedIndexRouteSnapshot {
    pub query_plan: LlmToolboxRoute,
    pub fact_values: LlmToolboxRoute,
    pub classification: LlmToolboxRoute,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedClassificationPipelineBinding {
    pub classification_id: String,
    pub pipeline_id: String,
    pub pipeline_version: u64,
    pub plan_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedIndexStart {
    pub run_id: String,
    pub attempt_generation: u32,
    pub execution_mode: ResourceIndexStageExecutionMode,
    pub source_fingerprint: String,
    pub credential_revision: u64,
    pub fact_snapshot_revision: u64,
    pub fact_generation: u64,
    pub mechanical_input: ResourceFactMechanicalInput,
    pub field_contracts: Vec<ResourceFactFieldContract>,
    pub classification_options: Vec<ResourceFactClassificationOption>,
    pub classification_pipeline_bindings: Vec<ResourceStagedClassificationPipelineBinding>,
    #[serde(default = "default_resource_index_prompt_catalog")]
    pub prompt_catalog: ResourceIndexPromptCatalog,
    #[serde(default)]
    pub operator_prompt: String,
    pub max_output_tokens: u32,
    pub routes: ResourceStagedIndexRouteSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedClassificationStart {
    pub run_id: String,
    pub attempt_generation: u32,
    pub source_fingerprint: String,
    pub credential_revision: u64,
    pub mechanical_input: ResourceFactMechanicalInput,
    pub field_contracts: Vec<ResourceFactFieldContract>,
    pub classification_options: Vec<ResourceFactClassificationOption>,
    pub classification_pipeline_bindings: Vec<ResourceStagedClassificationPipelineBinding>,
    pub max_output_tokens: u32,
    pub fact_snapshot: ResourceIndexFactSnapshot,
    pub facts_receipt: ResourceIndexFactsReceipt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceStagedIndexWorkKind {
    IdentityGateLlm,
    QueryPlanLlm,
    WebSearch,
    FactValuesLlm,
    ClassificationLlm,
    CommitFacts,
    BeginClassificationPipelines,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceStagedModelBindingKind {
    Explicit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedModelBinding {
    pub kind: ResourceStagedModelBindingKind,
    pub channel_id: String,
    pub model_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedFrozenRoute {
    pub binding: ResourceStagedModelBinding,
    pub route: LlmToolboxRoute,
    pub operation: LlmToolboxOperation,
    pub required_capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedIndexWork {
    pub ordinal: u32,
    pub kind: ResourceStagedIndexWorkKind,
    pub pipeline_id: String,
    pub plan_hash: String,
    pub node_id: String,
    pub step_id: String,
    pub item_ids: Vec<String>,
    pub frozen_route: Option<ResourceStagedFrozenRoute>,
    pub query: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedQueryPlanCheckpoint {
    pub targets: Vec<ResourceFactTargetQueries>,
}

impl From<ResourceFactQueryPlan> for ResourceStagedQueryPlanCheckpoint {
    fn from(value: ResourceFactQueryPlan) -> Self {
        Self {
            targets: value.targets,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceStagedFactValidationKind {
    InvalidRequest,
    InvalidOutputEnvelope,
    EmptyOutput,
    InvalidJson,
    InvalidSchema,
    TargetMismatch,
    QueryMismatch,
    FieldMismatch,
    ValueMismatch,
    EvidenceMismatch,
    ClassificationMismatch,
}

impl From<ResourceFactStageIoErrorKind> for ResourceStagedFactValidationKind {
    fn from(value: ResourceFactStageIoErrorKind) -> Self {
        match value {
            ResourceFactStageIoErrorKind::InvalidRequest => Self::InvalidRequest,
            ResourceFactStageIoErrorKind::InvalidOutputEnvelope => Self::InvalidOutputEnvelope,
            ResourceFactStageIoErrorKind::EmptyOutput => Self::EmptyOutput,
            ResourceFactStageIoErrorKind::InvalidJson => Self::InvalidJson,
            ResourceFactStageIoErrorKind::InvalidSchema => Self::InvalidSchema,
            ResourceFactStageIoErrorKind::TargetMismatch => Self::TargetMismatch,
            ResourceFactStageIoErrorKind::QueryMismatch => Self::QueryMismatch,
            ResourceFactStageIoErrorKind::FieldMismatch => Self::FieldMismatch,
            ResourceFactStageIoErrorKind::ValueMismatch => Self::ValueMismatch,
            ResourceFactStageIoErrorKind::EvidenceMismatch => Self::EvidenceMismatch,
            ResourceFactStageIoErrorKind::ClassificationMismatch => Self::ClassificationMismatch,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedValidationDiagnostic {
    pub kind: ResourceStagedFactValidationKind,
    pub field_paths: Vec<String>,
}

impl From<&ResourceFactStageIoError> for ResourceStagedValidationDiagnostic {
    fn from(value: &ResourceFactStageIoError) -> Self {
        Self {
            kind: value.kind().into(),
            field_paths: value.field_paths().to_vec(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedLlmAttempt {
    pub step_id: String,
    pub output: Value,
    pub completed_at_unix_ms: u64,
    pub accepted: bool,
    pub diagnostic: Option<ResourceStagedValidationDiagnostic>,
    #[serde(default)]
    pub prompt: ResourceStagedPromptMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedPromptMetadata {
    pub attempt_index: u8,
    pub prompt_id: String,
    pub prompt_version: u64,
    pub template_sha256: String,
    pub request_sha256: String,
    pub execution_timeout_ms: u64,
    pub thinking_mode: ResourceIndexPromptThinkingMode,
}

impl Default for ResourceStagedPromptMetadata {
    fn default() -> Self {
        Self {
            attempt_index: 0,
            prompt_id: String::new(),
            prompt_version: 0,
            template_sha256: String::new(),
            request_sha256: String::new(),
            execution_timeout_ms: 0,
            thinking_mode: ResourceIndexPromptThinkingMode::ProviderDefault,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedLlmCheckpoint {
    pub original_request: LlmToolboxSubmitRequest,
    #[serde(default)]
    pub original_prompt: ResourceStagedPromptMetadata,
    pub pending_request: Option<LlmToolboxSubmitRequest>,
    #[serde(default)]
    pub pending_prompt: Option<ResourceStagedPromptMetadata>,
    pub attempts: Vec<ResourceStagedLlmAttempt>,
}

impl ResourceStagedLlmCheckpoint {
    fn new(request: LlmToolboxSubmitRequest, prompt: ResourceStagedPromptMetadata) -> Self {
        Self {
            original_request: request.clone(),
            original_prompt: prompt.clone(),
            pending_request: Some(request),
            pending_prompt: Some(prompt),
            attempts: Vec::new(),
        }
    }

    fn accepted_attempt(&self) -> Option<&ResourceStagedLlmAttempt> {
        self.attempts.iter().find(|attempt| attempt.accepted)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedIdentityGateBatchCheckpoint {
    pub item_id: String,
    pub llm: ResourceStagedLlmCheckpoint,
    pub result: Option<ResourceFactIdentityGateResult>,
    #[serde(default)]
    pub frozen_for_review: Option<ResourceStagedFrozenForReview>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedFrozenForReview {
    pub step_id: String,
    pub code: String,
    pub diagnostic: Option<ResourceStagedValidationDiagnostic>,
    pub frozen_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedQueryPlanBatchCheckpoint {
    pub prepared: ResourceFactPreparedQueryPlanBatch,
    pub llm: ResourceStagedLlmCheckpoint,
    pub plan: Option<ResourceFactQueryPlan>,
    #[serde(default)]
    pub frozen_for_review: Option<ResourceStagedFrozenForReview>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedFactValuesBatchCheckpoint {
    pub prepared: ResourceFactPreparedValuesBatch,
    pub llm: ResourceStagedLlmCheckpoint,
    pub values: Option<ResourceFactValuesAssembly>,
    #[serde(default)]
    pub frozen_for_review: Option<ResourceStagedFrozenForReview>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedClassificationBatchCheckpoint {
    pub prepared: ResourceFactPreparedClassificationBatch,
    pub llm: ResourceStagedLlmCheckpoint,
    pub classifications: Option<Vec<ResourceIndexClassificationFact>>,
    #[serde(default)]
    pub frozen_for_review: Option<ResourceStagedFrozenForReview>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedSearchCheckpoint {
    pub step_id: String,
    pub target: ResourceFactTargetQueries,
    pub query_index: u32,
    #[serde(default)]
    pub purpose: ResourceFactSearchPurpose,
    #[serde(default = "legacy_search_query_origin")]
    pub query_origin: ResourceIndexReviewSearchQueryOrigin,
    #[serde(default)]
    pub covered_field_ids: Vec<String>,
    pub request: LlmWebSearchRequest,
    pub result: Option<LlmWebSearchResult>,
    #[serde(default)]
    pub failure_count: u8,
    #[serde(default)]
    pub last_error_code: Option<String>,
    /// Set only after the bounded search retry budget is exhausted. This marks
    /// provider failure and must never be interpreted as proof of absence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exhausted_at_unix_ms: Option<u64>,
}

fn legacy_search_query_origin() -> ResourceIndexReviewSearchQueryOrigin {
    ResourceIndexReviewSearchQueryOrigin::LegacyUnknown
}

fn staged_search_is_pending(search: &ResourceStagedSearchCheckpoint) -> bool {
    search.result.is_none() && search.exhausted_at_unix_ms.is_none()
}

fn staged_search_is_settled(search: &ResourceStagedSearchCheckpoint) -> bool {
    search.result.is_some() || search.exhausted_at_unix_ms.is_some()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedFactValuesCheckpoint {
    pub item_ids: Vec<String>,
    pub required_facts: Vec<ResourceIndexFactKey>,
    pub script_values: Vec<ResourceIndexScriptFactValue>,
    pub generated_values: Vec<ResourceIndexGeneratedFactValue>,
    pub verified_facts: ResourceFactVerifiedFacts,
}

impl From<ResourceFactValuesAssembly> for ResourceStagedFactValuesCheckpoint {
    fn from(value: ResourceFactValuesAssembly) -> Self {
        Self {
            item_ids: value.item_ids,
            required_facts: value.required_facts,
            script_values: value.script_values,
            generated_values: value.generated_values,
            verified_facts: value.verified_facts,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedFactsCommitAck {
    pub step_id: String,
    pub commit_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedPipelineLaunch {
    pub classification_id: String,
    pub pipeline_id: String,
    pub pipeline_version: u64,
    pub plan_hash: String,
    pub item_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedClassificationBeginAck {
    pub step_id: String,
    pub launch_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedTerminalFailure {
    pub step_id: String,
    pub code: String,
    pub diagnostic: Option<ResourceStagedValidationDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedIndexCheckpoint {
    pub schema_id: String,
    pub schema_version: u16,
    pub engine_version: u16,
    pub state_revision: u64,
    pub run_id: String,
    pub attempt_generation: u32,
    pub execution_mode: ResourceIndexStageExecutionMode,
    pub source_fingerprint: String,
    pub credential_revision: u64,
    pub fact_snapshot_revision: u64,
    pub fact_generation: u64,
    pub mechanical_input: ResourceFactMechanicalInput,
    pub field_contracts: Vec<ResourceFactFieldContract>,
    pub classification_options: Vec<ResourceFactClassificationOption>,
    pub classification_pipeline_bindings: Vec<ResourceStagedClassificationPipelineBinding>,
    #[serde(default = "default_resource_index_prompt_catalog")]
    pub prompt_catalog: ResourceIndexPromptCatalog,
    #[serde(default)]
    pub operator_prompt: String,
    pub max_output_tokens: u32,
    pub routes: Option<ResourceStagedIndexRouteSnapshot>,
    pub plan_hash: String,
    pub work: Vec<ResourceStagedIndexWork>,
    pub current_work_index: u32,
    pub repair_attempt: u8,
    #[serde(default)]
    pub identity_gate_batches: Vec<ResourceStagedIdentityGateBatchCheckpoint>,
    pub query_plan_batches: Vec<ResourceStagedQueryPlanBatchCheckpoint>,
    pub query_plan: Option<ResourceStagedQueryPlanCheckpoint>,
    pub searches: Vec<ResourceStagedSearchCheckpoint>,
    #[serde(default)]
    pub search_coverage_receipts: Vec<ResourceFactSearchCoverageReceipt>,
    pub fact_value_batches: Vec<ResourceStagedFactValuesBatchCheckpoint>,
    pub fact_values: Option<ResourceStagedFactValuesCheckpoint>,
    pub classification_batches: Vec<ResourceStagedClassificationBatchCheckpoint>,
    pub classifications: Vec<ResourceIndexClassificationFact>,
    pub classification_completed: bool,
    pub fact_snapshot: Option<ResourceIndexFactSnapshot>,
    pub facts_receipt: Option<ResourceIndexFactsReceipt>,
    pub facts_commit_ack: Option<ResourceStagedFactsCommitAck>,
    pub classification_begin_ack: Option<ResourceStagedClassificationBeginAck>,
    pub failure: Option<ResourceStagedTerminalFailure>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResourceStagedIndexAction {
    SubmitLlm {
        expected_state_revision: u64,
        step_id: String,
        request: LlmToolboxSubmitRequest,
        prompt: ResourceStagedPromptMetadata,
        execution_timeout_ms: u64,
    },
    WebSearch {
        expected_state_revision: u64,
        step_id: String,
        request: LlmWebSearchRequest,
    },
    CommitFacts {
        expected_state_revision: u64,
        step_id: String,
        commit_token: String,
        source_fingerprint: String,
        credential_revision: u64,
        snapshot: ResourceIndexFactSnapshot,
        receipt: ResourceIndexFactsReceipt,
    },
    BeginClassificationPipelines {
        expected_state_revision: u64,
        step_id: String,
        launch_token: String,
        snapshot: ResourceIndexFactSnapshot,
        facts_receipt: ResourceIndexFactsReceipt,
        launches: Vec<ResourceStagedPipelineLaunch>,
    },
    Completed {
        state_revision: u64,
        outcome: ResourceStagedIndexOutcome,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceStagedIndexOutcome {
    FactsCommitted,
    ClassificationPipelinesStarted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceStagedApplyDisposition {
    Applied,
    Idempotent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceStagedWebSearchFailureDisposition {
    RetryPending { failure_count: u8 },
    Exhausted { failure_count: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceStagedIndexRuntimeErrorKind {
    InvalidCheckpoint,
    InvalidStart,
    CasConflict,
    ResultDrift,
    UnexpectedAction,
    TerminalFailure,
    ClassificationBlocked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceStagedIndexRuntimeError {
    kind: ResourceStagedIndexRuntimeErrorKind,
    code: &'static str,
}

impl ResourceStagedIndexRuntimeError {
    #[must_use]
    pub const fn kind(&self) -> ResourceStagedIndexRuntimeErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }
}

impl fmt::Display for ResourceStagedIndexRuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code)
    }
}

impl std::error::Error for ResourceStagedIndexRuntimeError {}

fn runtime_error(
    kind: ResourceStagedIndexRuntimeErrorKind,
    code: &'static str,
) -> ResourceStagedIndexRuntimeError {
    ResourceStagedIndexRuntimeError { kind, code }
}

impl ResourceStagedIndexCheckpoint {
    pub fn new_stage1(
        start: ResourceStagedIndexStart,
    ) -> Result<Self, ResourceStagedIndexRuntimeError> {
        Self::new_stage1_with_attempt_limit(start, RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS)
    }

    /// Continues a task whose fourth generation was authorized and persisted
    /// by the former retry policy. New work must use [`Self::new_stage1`].
    pub fn resume_legacy_stage1(
        start: ResourceStagedIndexStart,
    ) -> Result<Self, ResourceStagedIndexRuntimeError> {
        if start.attempt_generation != RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_invalid_start",
            ));
        }
        Self::new_stage1_with_attempt_limit(start, RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS)
    }

    fn new_stage1_with_attempt_limit(
        start: ResourceStagedIndexStart,
        attempt_limit: u32,
    ) -> Result<Self, ResourceStagedIndexRuntimeError> {
        if !matches!(
            start.execution_mode,
            ResourceIndexStageExecutionMode::Automatic | ResourceIndexStageExecutionMode::FactsOnly
        ) {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_invalid_execution_mode",
            ));
        }
        validate_identity_with_attempt_limit(
            &start.run_id,
            start.attempt_generation,
            &start.source_fingerprint,
            start.credential_revision,
            start.max_output_tokens,
            attempt_limit,
        )?;
        if start.fact_snapshot_revision == 0 || start.fact_generation == 0 {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_invalid_fact_revision",
            ));
        }
        validate_routes(&start.routes)?;
        validate_pipeline_bindings(
            &start.classification_options,
            &start.classification_pipeline_bindings,
        )?;
        validate_operator_prompt(&start.operator_prompt)?;
        if !start.operator_prompt.is_empty() || start.prompt_catalog.validate().is_err() {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_invalid_prompt_catalog",
            ));
        }
        let identity_gate_batches = prepare_identity_gate_batches(&start)?;
        let query_plan_capacity = prepare_query_plan_batches_from_parts(
            &start.run_id,
            start.attempt_generation,
            &start.mechanical_input,
            &start.field_contracts,
            &start.prompt_catalog,
            &start.routes.query_plan,
            start.max_output_tokens,
        )
        .map_err(|_| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_invalid_query_plan",
            )
        })?;
        let budget = calculate_stage1_budget(
            start.execution_mode,
            &start.mechanical_input,
            &start.field_contracts,
            &start.classification_options,
            identity_gate_batches
                .len()
                .checked_add(query_plan_capacity.len())
                .ok_or_else(invalid_start_budget)?,
            query_plan_capacity
                .iter()
                .map(|batch| batch.prepared.spec.targets.len()),
        )
        .ok_or_else(invalid_start_budget)?;
        validate_stage1_budget_limits(&budget, start.mechanical_input.items.is_empty())
            .map_err(|_| invalid_start_budget())?;
        let plan_hash = calculate_plan_hash(
            &start.execution_mode,
            start.attempt_generation,
            &start.source_fingerprint,
            start.credential_revision,
            &start.mechanical_input,
            &start.field_contracts,
            &start.classification_options,
            &start.classification_pipeline_bindings,
            &start.operator_prompt,
            &start.prompt_catalog,
            start.max_output_tokens,
            Some(&start.routes),
        )?;
        let mut checkpoint = Self {
            schema_id: RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION,
            engine_version: RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION,
            state_revision: 1,
            run_id: start.run_id,
            attempt_generation: start.attempt_generation,
            execution_mode: start.execution_mode,
            source_fingerprint: start.source_fingerprint,
            credential_revision: start.credential_revision,
            fact_snapshot_revision: start.fact_snapshot_revision,
            fact_generation: start.fact_generation,
            mechanical_input: start.mechanical_input,
            field_contracts: start.field_contracts,
            classification_options: start.classification_options,
            classification_pipeline_bindings: start.classification_pipeline_bindings,
            prompt_catalog: start.prompt_catalog,
            operator_prompt: start.operator_prompt,
            max_output_tokens: start.max_output_tokens,
            routes: Some(start.routes),
            plan_hash,
            work: Vec::new(),
            current_work_index: 0,
            repair_attempt: 0,
            identity_gate_batches,
            query_plan_batches: Vec::new(),
            query_plan: None,
            searches: Vec::new(),
            search_coverage_receipts: Vec::new(),
            fact_value_batches: Vec::new(),
            fact_values: None,
            classification_batches: Vec::new(),
            classifications: Vec::new(),
            classification_completed: false,
            fact_snapshot: None,
            facts_receipt: None,
            facts_commit_ack: None,
            classification_begin_ack: None,
            failure: None,
        };
        if checkpoint.identity_gate_batches.is_empty() {
            checkpoint.initialize_query_plan_after_identity_gates()?;
        }
        checkpoint.refresh_work();
        checkpoint.validate()?;
        Ok(checkpoint)
    }

    pub fn from_completed_facts(
        start: ResourceStagedClassificationStart,
    ) -> Result<Self, ResourceStagedIndexRuntimeError> {
        Self::from_completed_facts_with_attempt_limit(start, RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS)
    }

    /// Classification-only counterpart of [`Self::resume_legacy_stage1`].
    pub fn resume_legacy_completed_facts(
        start: ResourceStagedClassificationStart,
    ) -> Result<Self, ResourceStagedIndexRuntimeError> {
        if start.attempt_generation != RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_invalid_start",
            ));
        }
        Self::from_completed_facts_with_attempt_limit(
            start,
            RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS,
        )
    }

    fn from_completed_facts_with_attempt_limit(
        start: ResourceStagedClassificationStart,
        attempt_limit: u32,
    ) -> Result<Self, ResourceStagedIndexRuntimeError> {
        validate_identity_with_attempt_limit(
            &start.run_id,
            start.attempt_generation,
            &start.source_fingerprint,
            start.credential_revision,
            start.max_output_tokens,
            attempt_limit,
        )?;
        validate_pipeline_bindings(
            &start.classification_options,
            &start.classification_pipeline_bindings,
        )?;
        start.fact_snapshot.validate().map_err(|_| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_invalid_external_fact_snapshot",
            )
        })?;
        start.facts_receipt.validate().map_err(|_| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_invalid_external_fact_receipt",
            )
        })?;
        let snapshot_sha256 = start.fact_snapshot.canonical_sha256().map_err(|_| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_invalid_external_fact_snapshot",
            )
        })?;
        let item_ids = mechanical_item_ids(&start.mechanical_input);
        if start.fact_snapshot.source_fingerprint_sha256 != start.source_fingerprint
            || start.fact_snapshot.credential_revision > start.credential_revision
            || start.fact_snapshot.item_ids != item_ids
            || start.facts_receipt.status != ResourceIndexStageReceiptStatus::Completed
            || start.facts_receipt.fact_snapshot_revision != start.fact_snapshot.revision
            || start.facts_receipt.fact_snapshot_sha256 != snapshot_sha256
            || !start.fact_snapshot.can_enter_classification_stage()
        {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_external_facts_not_routable",
            ));
        }
        validate_mechanical_and_field_shape(
            &start.run_id,
            start.attempt_generation,
            &start.mechanical_input,
            &start.field_contracts,
            &start.classification_options,
            start.max_output_tokens,
        )?;
        let prompt_catalog = default_resource_index_prompt_catalog();
        let plan_hash = calculate_plan_hash(
            &ResourceIndexStageExecutionMode::ClassificationPipeline,
            start.attempt_generation,
            &start.source_fingerprint,
            start.credential_revision,
            &start.mechanical_input,
            &start.field_contracts,
            &start.classification_options,
            &start.classification_pipeline_bindings,
            "",
            &prompt_catalog,
            start.max_output_tokens,
            None,
        )?;
        let mut checkpoint = Self {
            schema_id: RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION,
            engine_version: RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION,
            state_revision: 1,
            run_id: start.run_id,
            attempt_generation: start.attempt_generation,
            execution_mode: ResourceIndexStageExecutionMode::ClassificationPipeline,
            source_fingerprint: start.source_fingerprint,
            credential_revision: start.credential_revision,
            fact_snapshot_revision: start.fact_snapshot.revision,
            fact_generation: start.fact_snapshot.generation,
            mechanical_input: start.mechanical_input,
            field_contracts: start.field_contracts,
            classification_options: start.classification_options,
            classification_pipeline_bindings: start.classification_pipeline_bindings,
            prompt_catalog,
            operator_prompt: String::new(),
            max_output_tokens: start.max_output_tokens,
            routes: None,
            plan_hash,
            work: Vec::new(),
            current_work_index: 0,
            repair_attempt: 0,
            identity_gate_batches: Vec::new(),
            query_plan_batches: Vec::new(),
            query_plan: None,
            searches: Vec::new(),
            search_coverage_receipts: Vec::new(),
            fact_value_batches: Vec::new(),
            fact_values: None,
            classification_batches: Vec::new(),
            classifications: start.fact_snapshot.classifications.clone(),
            classification_completed: true,
            fact_snapshot: Some(start.fact_snapshot),
            facts_receipt: Some(start.facts_receipt),
            facts_commit_ack: None,
            classification_begin_ack: None,
            failure: None,
        };
        checkpoint.refresh_work();
        checkpoint.validate()?;
        Ok(checkpoint)
    }

    pub fn decode(value: &Value) -> Result<Self, ResourceStagedIndexRuntimeError> {
        let mut checkpoint = serde_json::from_value::<Self>(value.clone()).map_err(|_| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint,
                "resource.staged_index_checkpoint_invalid",
            )
        })?;
        checkpoint.migrate_legacy_external_scheduling_controls();
        checkpoint.validate()?;
        Ok(checkpoint)
    }

    pub(crate) fn migrate_legacy_external_scheduling_controls(&mut self) {
        for batch in &mut self.identity_gate_batches {
            migrate_llm_checkpoint_scheduling_controls(&mut batch.llm);
        }
        for batch in &mut self.query_plan_batches {
            batch
                .prepared
                .request
                .migrate_legacy_external_scheduling_controls();
            migrate_llm_checkpoint_scheduling_controls(&mut batch.llm);
        }
        for batch in &mut self.fact_value_batches {
            batch
                .prepared
                .request
                .migrate_legacy_external_scheduling_controls();
            migrate_llm_checkpoint_scheduling_controls(&mut batch.llm);
        }
        for batch in &mut self.classification_batches {
            batch
                .prepared
                .request
                .migrate_legacy_external_scheduling_controls();
            migrate_llm_checkpoint_scheduling_controls(&mut batch.llm);
        }
    }

    pub fn encode(&self) -> Result<Value, ResourceStagedIndexRuntimeError> {
        self.validate()?;
        serde_json::to_value(self).map_err(|_| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint,
                "resource.staged_index_checkpoint_invalid",
            )
        })
    }

    /// Reconstructs the immutable execution ceiling from inputs already frozen
    /// into this checkpoint. Stage 1 reserves safe future batch maxima because
    /// evidence-dependent batch packing is intentionally deferred.
    pub fn frozen_budget(
        &self,
    ) -> Result<ResourceStagedIndexBudget, ResourceStagedIndexRuntimeError> {
        self.calculate_frozen_budget()
            .ok_or_else(invalid_checkpoint)
            .and_then(|budget| {
                if self.execution_mode == ResourceIndexStageExecutionMode::ClassificationPipeline {
                    return Ok(budget);
                }
                validate_stage1_budget_limits(&budget, self.mechanical_input.items.is_empty())
                    .map(|()| budget)
                    .map_err(|_| invalid_checkpoint())
            })
    }

    /// Absolute loop bound for an executor driving [`Self::next_action`].
    pub fn action_loop_limit(&self) -> Result<u32, ResourceStagedIndexRuntimeError> {
        self.validate()?;
        Ok(RESOURCE_STAGED_INDEX_ACTION_LOOP_LIMIT)
    }

    /// Validates the exact next paid-submission ordinal. Call this immediately
    /// before executing a [`ResourceStagedIndexAction::SubmitLlm`].
    pub fn validate_next_model_submission(&self) -> Result<u32, ResourceStagedIndexRuntimeError> {
        self.validate()?;
        if !matches!(
            self.next_action()?,
            ResourceStagedIndexAction::SubmitLlm { .. }
        ) {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                "resource.staged_index_model_submission_not_pending",
            ));
        }
        let ordinal = self
            .archived_model_submission_count()
            .ok_or_else(invalid_checkpoint)?
            .checked_add(1)
            .ok_or_else(invalid_checkpoint)?;
        validate_actual_model_submission_ordinal(ordinal)?;
        Ok(ordinal)
    }

    /// Binds a durable invocation receipt to one request owned by this
    /// checkpoint. Pending requests are byte-exact. Once an accepted response
    /// has advanced the state machine, only the immutable route and logical
    /// step identity remain in the checkpoint attempt history.
    pub fn validate_persisted_invocation_request(
        &self,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        self.validate_persisted_invocation_request_with_retry_compatibility(request, false)
    }

    /// Read/recovery-only compatibility for physical retries persisted by the
    /// former static-budget policy.
    pub fn validate_legacy_persisted_invocation_request(
        &self,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        self.validate_persisted_invocation_request_with_retry_compatibility(request, true)
    }

    fn validate_persisted_invocation_request_with_retry_compatibility(
        &self,
        request: &LlmToolboxSubmitRequest,
        allow_legacy_static_retry: bool,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        self.validate()?;
        request.validate().map_err(|_| invalid_checkpoint())?;
        let mut normalized_request = request.clone();
        normalized_request.migrate_legacy_external_scheduling_controls();
        normalized_request
            .validate_external()
            .map_err(|_| invalid_checkpoint())?;
        let states = self
            .identity_gate_batches
            .iter()
            .map(|batch| &batch.llm)
            .chain(self.query_plan_batches.iter().map(|batch| &batch.llm))
            .chain(self.fact_value_batches.iter().map(|batch| &batch.llm))
            .chain(self.classification_batches.iter().map(|batch| &batch.llm))
            .collect::<Vec<_>>();
        let mut owned = false;
        for state in states {
            if llm_checkpoint_owns_exact_request(
                state,
                &self.prompt_catalog,
                &normalized_request,
                allow_legacy_static_retry,
            )? {
                owned = true;
                break;
            }
        }
        if !owned {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint,
                "resource.staged_index_invocation_request_drift",
            ));
        }
        Ok(())
    }

    pub fn next_action(
        &self,
    ) -> Result<ResourceStagedIndexAction, ResourceStagedIndexRuntimeError> {
        self.validate()?;
        if self.failure.is_some() {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::TerminalFailure,
                "resource.staged_index_terminal_failure",
            ));
        }
        if self.execution_mode == ResourceIndexStageExecutionMode::ClassificationPipeline {
            return self.next_classification_pipeline_action();
        }
        if let Some(state) = self
            .identity_gate_batches
            .iter()
            .map(|batch| &batch.llm)
            .find(|state| state.pending_request.is_some())
        {
            return submit_action(self.state_revision, state);
        }
        if let Some(state) = self
            .query_plan_batches
            .iter()
            .map(|batch| &batch.llm)
            .find(|state| state.pending_request.is_some())
        {
            return submit_action(self.state_revision, state);
        }
        if self.query_plan.is_none() {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::TerminalFailure,
                "resource.staged_index_query_plan_missing",
            ));
        }
        if let Some(search) = self
            .searches
            .iter()
            .find(|search| staged_search_is_pending(search))
        {
            return Ok(ResourceStagedIndexAction::WebSearch {
                expected_state_revision: self.state_revision,
                step_id: search.step_id.clone(),
                request: search.request.clone(),
            });
        }
        if let Some(state) = self
            .fact_value_batches
            .iter()
            .map(|batch| &batch.llm)
            .find(|state| state.pending_request.is_some())
        {
            return submit_action(self.state_revision, state);
        }
        if self.fact_values.is_none() {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::TerminalFailure,
                "resource.staged_index_fact_values_missing",
            ));
        }
        if let Some(state) = self
            .classification_batches
            .iter()
            .map(|batch| &batch.llm)
            .find(|state| state.pending_request.is_some())
        {
            return submit_action(self.state_revision, state);
        }
        if self.fact_snapshot.is_none() || self.facts_receipt.is_none() {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::TerminalFailure,
                "resource.staged_index_fact_snapshot_missing",
            ));
        }
        if self.facts_commit_ack.is_none() {
            let snapshot = self.fact_snapshot.clone().expect("checked");
            let receipt = self.facts_receipt.clone().expect("checked");
            let step_id = step_id(self.attempt_generation, "commit-facts");
            let commit_token = fact_commit_token(&snapshot, &receipt)?;
            return Ok(ResourceStagedIndexAction::CommitFacts {
                expected_state_revision: self.state_revision,
                step_id,
                commit_token,
                source_fingerprint: self.source_fingerprint.clone(),
                credential_revision: self.credential_revision,
                snapshot,
                receipt,
            });
        }
        if self.execution_mode == ResourceIndexStageExecutionMode::FactsOnly {
            return Ok(ResourceStagedIndexAction::Completed {
                state_revision: self.state_revision,
                outcome: ResourceStagedIndexOutcome::FactsCommitted,
            });
        }
        if self.execution_mode == ResourceIndexStageExecutionMode::Automatic
            && self
                .fact_snapshot
                .as_ref()
                .is_some_and(|snapshot| !snapshot.can_enter_classification_stage())
        {
            return Ok(ResourceStagedIndexAction::Completed {
                state_revision: self.state_revision,
                outcome: ResourceStagedIndexOutcome::FactsCommitted,
            });
        }
        if self.execution_mode == ResourceIndexStageExecutionMode::Automatic
            && self.pipeline_launches()?.is_empty()
        {
            return Ok(ResourceStagedIndexAction::Completed {
                state_revision: self.state_revision,
                outcome: ResourceStagedIndexOutcome::FactsCommitted,
            });
        }
        self.next_classification_pipeline_action()
    }

    pub fn apply_llm_output(
        &mut self,
        expected_state_revision: u64,
        step_id: &str,
        output: Value,
        completed_at_unix_ms: u64,
    ) -> Result<ResourceStagedApplyDisposition, ResourceStagedIndexRuntimeError> {
        if let Some(disposition) = self.existing_llm_result(step_id, &output)? {
            return Ok(disposition);
        }
        self.require_revision(expected_state_revision)?;
        if completed_at_unix_ms == 0 {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                "resource.staged_index_invalid_completion_time",
            ));
        }
        let mut candidate = self.clone();
        candidate.apply_llm_output_inner(step_id, output, completed_at_unix_ms)?;
        candidate.state_revision = candidate.state_revision.checked_add(1).ok_or_else(|| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint,
                "resource.staged_index_revision_overflow",
            )
        })?;
        candidate.refresh_work();
        candidate.validate()?;
        *self = candidate;
        Ok(ResourceStagedApplyDisposition::Applied)
    }

    pub fn apply_web_search_result(
        &mut self,
        expected_state_revision: u64,
        step_id: &str,
        result: LlmWebSearchResult,
    ) -> Result<ResourceStagedApplyDisposition, ResourceStagedIndexRuntimeError> {
        if let Some(search) = self
            .searches
            .iter()
            .find(|search| search.step_id == step_id && search.result.is_some())
        {
            return if search.result.as_ref() == Some(&result) {
                Ok(ResourceStagedApplyDisposition::Idempotent)
            } else {
                Err(runtime_error(
                    ResourceStagedIndexRuntimeErrorKind::ResultDrift,
                    "resource.staged_index_search_result_drift",
                ))
            };
        }
        self.require_revision(expected_state_revision)?;
        let mut candidate = self.clone();
        let expected_index = candidate
            .searches
            .iter()
            .position(staged_search_is_pending)
            .ok_or_else(|| {
                runtime_error(
                    ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                    "resource.staged_index_unexpected_search_result",
                )
            })?;
        let search = &candidate.searches[expected_index];
        if search.step_id != step_id || result.query != search.request.query {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                "resource.staged_index_search_identity_mismatch",
            ));
        }
        result.validate().map_err(|_| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                "resource.staged_index_invalid_search_result",
            )
        })?;
        let coverage_receipt = search_coverage_receipt(&candidate, expected_index, &result)?;
        candidate.searches[expected_index].result = Some(result);
        candidate.search_coverage_receipts.push(coverage_receipt);
        if candidate.searches.iter().all(staged_search_is_settled) {
            if candidate.fact_value_batches.is_empty() {
                candidate.prepare_fact_values_request()?;
            } else {
                candidate.prepare_targeted_refinement_batches()?;
            }
        }
        candidate.state_revision = candidate.state_revision.checked_add(1).ok_or_else(|| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint,
                "resource.staged_index_revision_overflow",
            )
        })?;
        candidate.refresh_work();
        candidate.validate()?;
        *self = candidate;
        Ok(ResourceStagedApplyDisposition::Applied)
    }

    pub fn apply_web_search_failure(
        &mut self,
        expected_state_revision: u64,
        step_id: &str,
        error_code: &str,
        failed_at_unix_ms: u64,
    ) -> Result<ResourceStagedWebSearchFailureDisposition, ResourceStagedIndexRuntimeError> {
        self.require_revision(expected_state_revision)?;
        if !valid_identifier(error_code) || failed_at_unix_ms == 0 {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                "resource.staged_index_invalid_search_error",
            ));
        }
        let ResourceStagedIndexAction::WebSearch {
            step_id: expected_step,
            ..
        } = self.next_action()?
        else {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                "resource.staged_index_unexpected_search_failure",
            ));
        };
        if step_id != expected_step {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                "resource.staged_index_search_identity_mismatch",
            ));
        }

        let mut candidate = self.clone();
        let (failure_count, exhausted_receipt) = {
            let search = candidate
                .searches
                .iter_mut()
                .find(|search| search.step_id == step_id && staged_search_is_pending(search))
                .ok_or_else(invalid_checkpoint)?;
            search.failure_count = search.failure_count.checked_add(1).ok_or_else(|| {
                runtime_error(
                    ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint,
                    "resource.staged_index_search_failure_overflow",
                )
            })?;
            search.last_error_code = Some(error_code.to_owned());
            let receipt = if search.failure_count >= RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES {
                search.exhausted_at_unix_ms = Some(failed_at_unix_ms);
                Some(ResourceFactSearchCoverageReceipt {
                    receipt_id: format!("{}-coverage", search.step_id),
                    target: ResourceFactTarget {
                        scope: search.target.scope.clone(),
                        item_id: search.target.item_id.clone(),
                    },
                    purpose: search.purpose,
                    covered_field_ids: search.covered_field_ids.clone(),
                    query: search.request.query.clone(),
                    outcome: ResourceFactSearchCoverageOutcome::SearchFailed,
                    result_count: 0,
                    completed_at_unix_ms: failed_at_unix_ms,
                })
            } else {
                None
            };
            (search.failure_count, receipt)
        };
        let disposition = if failure_count >= RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES {
            let receipt = exhausted_receipt.ok_or_else(invalid_checkpoint)?;
            receipt.validate().map_err(|_| invalid_checkpoint())?;
            candidate.search_coverage_receipts.push(receipt);
            if candidate.searches.iter().all(staged_search_is_settled) {
                if candidate.fact_value_batches.is_empty() {
                    candidate.prepare_fact_values_request()?;
                } else {
                    candidate.prepare_targeted_refinement_batches()?;
                }
            }
            ResourceStagedWebSearchFailureDisposition::Exhausted { failure_count }
        } else {
            ResourceStagedWebSearchFailureDisposition::RetryPending { failure_count }
        };
        candidate.state_revision = candidate.state_revision.checked_add(1).ok_or_else(|| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint,
                "resource.staged_index_revision_overflow",
            )
        })?;
        candidate.refresh_work();
        candidate.validate()?;
        *self = candidate;
        Ok(disposition)
    }

    pub fn apply_facts_committed(
        &mut self,
        expected_state_revision: u64,
        step_id: &str,
        commit_token: &str,
    ) -> Result<ResourceStagedApplyDisposition, ResourceStagedIndexRuntimeError> {
        if let Some(ack) = &self.facts_commit_ack {
            return if ack.step_id == step_id && ack.commit_token == commit_token {
                Ok(ResourceStagedApplyDisposition::Idempotent)
            } else {
                Err(runtime_error(
                    ResourceStagedIndexRuntimeErrorKind::ResultDrift,
                    "resource.staged_index_fact_commit_drift",
                ))
            };
        }
        self.require_revision(expected_state_revision)?;
        let ResourceStagedIndexAction::CommitFacts {
            step_id: expected_step,
            commit_token: expected_token,
            ..
        } = self.next_action()?
        else {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                "resource.staged_index_unexpected_fact_commit",
            ));
        };
        if step_id != expected_step || commit_token != expected_token {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                "resource.staged_index_fact_commit_identity_mismatch",
            ));
        }
        let mut candidate = self.clone();
        candidate.facts_commit_ack = Some(ResourceStagedFactsCommitAck {
            step_id: step_id.to_owned(),
            commit_token: commit_token.to_owned(),
        });
        candidate.state_revision = candidate.state_revision.checked_add(1).ok_or_else(|| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint,
                "resource.staged_index_revision_overflow",
            )
        })?;
        candidate.refresh_work();
        candidate.validate()?;
        *self = candidate;
        Ok(ResourceStagedApplyDisposition::Applied)
    }

    pub fn apply_classification_pipelines_started(
        &mut self,
        expected_state_revision: u64,
        step_id: &str,
        launch_token: &str,
    ) -> Result<ResourceStagedApplyDisposition, ResourceStagedIndexRuntimeError> {
        if let Some(ack) = &self.classification_begin_ack {
            return if ack.step_id == step_id && ack.launch_token == launch_token {
                Ok(ResourceStagedApplyDisposition::Idempotent)
            } else {
                Err(runtime_error(
                    ResourceStagedIndexRuntimeErrorKind::ResultDrift,
                    "resource.staged_index_classification_launch_drift",
                ))
            };
        }
        self.require_revision(expected_state_revision)?;
        let ResourceStagedIndexAction::BeginClassificationPipelines {
            step_id: expected_step,
            launch_token: expected_token,
            ..
        } = self.next_action()?
        else {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                "resource.staged_index_unexpected_classification_launch",
            ));
        };
        if step_id != expected_step || launch_token != expected_token {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                "resource.staged_index_classification_launch_identity_mismatch",
            ));
        }
        let mut candidate = self.clone();
        candidate.classification_begin_ack = Some(ResourceStagedClassificationBeginAck {
            step_id: step_id.to_owned(),
            launch_token: launch_token.to_owned(),
        });
        candidate.state_revision = candidate.state_revision.checked_add(1).ok_or_else(|| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint,
                "resource.staged_index_revision_overflow",
            )
        })?;
        candidate.refresh_work();
        candidate.validate()?;
        *self = candidate;
        Ok(ResourceStagedApplyDisposition::Applied)
    }

    pub fn validate(&self) -> Result<(), ResourceStagedIndexRuntimeError> {
        if self.schema_id != RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID
            || self.schema_version != RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION
            || self.engine_version != RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION
            || self.state_revision == 0
            || self.fact_snapshot_revision == 0
            || self.fact_generation == 0
            || self.repair_attempt > STAGED_MAX_REPAIR_ATTEMPTS
        {
            return Err(invalid_checkpoint());
        }
        validate_checkpoint_identity(
            &self.run_id,
            self.attempt_generation,
            &self.source_fingerprint,
            self.credential_revision,
            self.max_output_tokens,
        )
        .map_err(|_| invalid_checkpoint())?;
        validate_pipeline_bindings(
            &self.classification_options,
            &self.classification_pipeline_bindings,
        )
        .map_err(|_| invalid_checkpoint())?;
        validate_operator_prompt(&self.operator_prompt).map_err(|_| invalid_checkpoint())?;
        if self.prompt_catalog.validate().is_err()
            || (matches!(
                self.execution_mode,
                ResourceIndexStageExecutionMode::Automatic
                    | ResourceIndexStageExecutionMode::FactsOnly
            ) && !self.operator_prompt.is_empty())
        {
            return Err(invalid_checkpoint());
        }
        let budget = self.frozen_budget()?;
        if u32::try_from(self.fact_value_batches.len())
            .map_or(true, |count| count > budget.fact_value_batches)
            || u32::try_from(self.classification_batches.len())
                .map_or(true, |count| count > budget.classification_batches)
            || u32::try_from(self.searches.len())
                .map_or(true, |count| count > budget.max_web_searches)
            || u32::try_from(self.searches.len())
                .map_or(true, |count| count > RESOURCE_STAGED_INDEX_MAX_WEB_SEARCHES)
        {
            return Err(invalid_checkpoint());
        }
        validate_archived_model_submission_count(
            self.archived_model_submission_count()
                .ok_or_else(invalid_checkpoint)?,
        )?;
        let expected_plan_hash = calculate_plan_hash(
            &self.execution_mode,
            self.attempt_generation,
            &self.source_fingerprint,
            self.credential_revision,
            &self.mechanical_input,
            &self.field_contracts,
            &self.classification_options,
            &self.classification_pipeline_bindings,
            &self.operator_prompt,
            &self.prompt_catalog,
            self.max_output_tokens,
            self.routes.as_ref(),
        )
        .map_err(|_| invalid_checkpoint())?;
        if self.plan_hash != expected_plan_hash {
            return Err(invalid_checkpoint());
        }
        match self.execution_mode {
            ResourceIndexStageExecutionMode::Automatic
            | ResourceIndexStageExecutionMode::FactsOnly => self.validate_stage1_state()?,
            ResourceIndexStageExecutionMode::ClassificationPipeline => {
                self.validate_external_classification_state()?
            }
            ResourceIndexStageExecutionMode::LegacyMonolith => {
                return Err(invalid_checkpoint());
            }
        }
        self.validate_failure_state()?;
        let expected_work = self.expected_work();
        if self.work != expected_work
            || usize::try_from(self.current_work_index)
                .map_or(true, |index| index > self.work.len())
            || self.current_work_index != self.expected_work_index()
            || self.repair_attempt != self.expected_repair_attempt()
        {
            return Err(invalid_checkpoint());
        }
        let bytes = serde_json::to_vec(self).map_err(|_| invalid_checkpoint())?;
        if bytes.len() > RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint,
                "resource.staged_index_checkpoint_too_large",
            ));
        }
        Ok(())
    }

    fn validate_stage1_state(&self) -> Result<(), ResourceStagedIndexRuntimeError> {
        let routes = self.routes.as_ref().ok_or_else(invalid_checkpoint)?;
        validate_routes(routes).map_err(|_| invalid_checkpoint())?;
        if !self.identity_gate_batches.is_empty() || self.query_plan_batches.is_empty() {
            return self.validate_catalog_stage1_state(routes);
        }
        let mut expected_batches = prepare_resource_fact_query_plan_batches(
            &self.run_id,
            &step_id(self.attempt_generation, "qplan"),
            &self.mechanical_input,
            &self.field_contracts,
            Some(&routes.query_plan),
            self.max_output_tokens,
        )
        .map_err(|_| invalid_checkpoint())?;
        for batch in &mut expected_batches {
            append_operator_prompt(&mut batch.request, &self.operator_prompt)
                .map_err(|_| invalid_checkpoint())?;
        }
        if self.query_plan_batches.len() != expected_batches.len() {
            return Err(invalid_checkpoint());
        }
        let mut parsed_plans = Vec::new();
        let mut observed_incomplete = false;
        for (actual, expected) in self.query_plan_batches.iter().zip(&expected_batches) {
            if actual.prepared != *expected {
                return Err(invalid_checkpoint());
            }
            validate_llm_checkpoint(&actual.llm, &expected.request, &self.prompt_catalog)?;
            match (&actual.plan, actual.llm.accepted_attempt()) {
                (Some(plan), Some(accepted)) if !observed_incomplete => {
                    if actual.frozen_for_review.is_some() {
                        return Err(invalid_checkpoint());
                    }
                    let reparsed = parse_resource_fact_query_plan_batch(
                        &accepted.output,
                        &self.mechanical_input,
                        &self.field_contracts,
                        expected,
                    )
                    .map_err(|_| invalid_checkpoint())?;
                    if plan != &reparsed {
                        return Err(invalid_checkpoint());
                    }
                    parsed_plans.push(plan.clone());
                }
                (Some(plan), None) if !observed_incomplete => {
                    validate_frozen_for_review(
                        &actual.llm,
                        actual.frozen_for_review.as_ref(),
                        "resource.staged_index_query_plan_frozen_for_review",
                    )?;
                    let fallback =
                        deterministic_query_plan_fallback(&expected.spec, &self.mechanical_input)?;
                    if plan != &fallback {
                        return Err(invalid_checkpoint());
                    }
                    parsed_plans.push(plan.clone());
                }
                (None, None) if actual.frozen_for_review.is_none() => {
                    observed_incomplete = true;
                }
                _ => return Err(invalid_checkpoint()),
            }
        }
        if !observed_incomplete {
            let merged = merge_resource_fact_query_plan_batches_with_fields(
                &parsed_plans,
                &self.mechanical_input,
                &self.field_contracts,
            )
            .map_err(|_| invalid_checkpoint())?;
            if self.query_plan.as_ref() != Some(&ResourceStagedQueryPlanCheckpoint::from(merged)) {
                return Err(invalid_checkpoint());
            }
            self.validate_searches(self.query_plan.as_ref().expect("checked"))?;
        } else if self.query_plan.is_some()
            || !self.searches.is_empty()
            || !self.fact_value_batches.is_empty()
            || self.fact_values.is_some()
            || !self.classification_batches.is_empty()
            || !self.classifications.is_empty()
            || self.classification_completed
            || self.fact_snapshot.is_some()
            || self.facts_receipt.is_some()
            || self.facts_commit_ack.is_some()
            || self.classification_begin_ack.is_some()
        {
            return Err(invalid_checkpoint());
        }
        if !self.fact_value_batches.is_empty() {
            self.validate_fact_value_state(routes)?;
        } else if self.fact_values.is_some()
            || !self.classification_batches.is_empty()
            || !self.classifications.is_empty()
            || self.classification_completed
            || self.fact_snapshot.is_some()
            || self.facts_receipt.is_some()
            || self.facts_commit_ack.is_some()
            || self.classification_begin_ack.is_some()
        {
            return Err(invalid_checkpoint());
        }
        if self.execution_mode == ResourceIndexStageExecutionMode::FactsOnly
            && self.classification_begin_ack.is_some()
        {
            return Err(invalid_checkpoint());
        }
        Ok(())
    }

    fn validate_catalog_stage1_state(
        &self,
        routes: &ResourceStagedIndexRouteSnapshot,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        let expected = prepare_identity_gate_batches_from_parts(
            &self.run_id,
            self.attempt_generation,
            &self.mechanical_input,
            &self.prompt_catalog,
            &routes.query_plan,
            self.max_output_tokens,
        )?;
        if self.identity_gate_batches.len() != expected.len() {
            return Err(invalid_checkpoint());
        }
        let mut gates_incomplete = false;
        for (actual, expected) in self.identity_gate_batches.iter().zip(&expected) {
            if actual.item_id != expected.item_id {
                return Err(invalid_checkpoint());
            }
            validate_llm_checkpoint(
                &actual.llm,
                &expected.llm.original_request,
                &self.prompt_catalog,
            )?;
            match (&actual.result, actual.llm.accepted_attempt()) {
                (Some(result), Some(accepted)) if !gates_incomplete => {
                    if actual.frozen_for_review.is_some() {
                        return Err(invalid_checkpoint());
                    }
                    let reparsed =
                        parse_resource_fact_identity_gate_output(&accepted.output, &actual.item_id)
                            .map_err(|_| invalid_checkpoint())?;
                    if result != &reparsed {
                        return Err(invalid_checkpoint());
                    }
                }
                (Some(result), None) if !gates_incomplete => {
                    validate_frozen_for_review(
                        &actual.llm,
                        actual.frozen_for_review.as_ref(),
                        "resource.staged_index_identity_gate_frozen_for_review",
                    )?;
                    if result.item_id != actual.item_id
                        || result.decision != ResourceFactIdentityGateDecision::Review
                    {
                        return Err(invalid_checkpoint());
                    }
                }
                (None, None) if actual.frozen_for_review.is_none() => {
                    gates_incomplete = true;
                }
                _ => return Err(invalid_checkpoint()),
            }
        }
        if gates_incomplete {
            if !self.query_plan_batches.is_empty()
                || self.query_plan.is_some()
                || !self.searches.is_empty()
                || !self.search_coverage_receipts.is_empty()
                || !self.fact_value_batches.is_empty()
                || self.has_fact_downstream_state()
            {
                return Err(invalid_checkpoint());
            }
            return Ok(());
        }

        let searchable_input =
            searchable_mechanical_input(&self.mechanical_input, &self.identity_gate_batches)?;
        let expected_query_batches = prepare_query_plan_batches_from_parts(
            &self.run_id,
            self.attempt_generation,
            &searchable_input,
            &self.field_contracts,
            &self.prompt_catalog,
            &routes.query_plan,
            self.max_output_tokens,
        )?;
        if self.query_plan_batches.len() != expected_query_batches.len() {
            return Err(invalid_checkpoint());
        }
        let mut parsed_plans = Vec::new();
        let mut query_plan_incomplete = false;
        for (actual, expected) in self.query_plan_batches.iter().zip(&expected_query_batches) {
            if actual.prepared != expected.prepared {
                return Err(invalid_checkpoint());
            }
            validate_llm_checkpoint(
                &actual.llm,
                &expected.llm.original_request,
                &self.prompt_catalog,
            )?;
            match (&actual.plan, actual.llm.accepted_attempt()) {
                (Some(plan), Some(accepted)) if !query_plan_incomplete => {
                    if actual.frozen_for_review.is_some() {
                        return Err(invalid_checkpoint());
                    }
                    let reparsed = parse_resource_fact_query_plan_batch(
                        &accepted.output,
                        &searchable_input,
                        &self.field_contracts,
                        &expected.prepared,
                    )
                    .and_then(|plan| {
                        validate_resource_fact_query_plan_target_anchors(&plan, &searchable_input)?;
                        Ok(plan)
                    })
                    .map_err(|_| invalid_checkpoint())?;
                    if plan != &reparsed {
                        return Err(invalid_checkpoint());
                    }
                    parsed_plans.push(plan.clone());
                }
                (Some(plan), None) if !query_plan_incomplete => {
                    validate_frozen_for_review(
                        &actual.llm,
                        actual.frozen_for_review.as_ref(),
                        "resource.staged_index_query_plan_frozen_for_review",
                    )?;
                    let fallback = deterministic_query_plan_fallback(
                        &expected.prepared.spec,
                        &searchable_input,
                    )?;
                    if plan != &fallback {
                        return Err(invalid_checkpoint());
                    }
                    parsed_plans.push(plan.clone());
                }
                (None, None) if actual.frozen_for_review.is_none() => {
                    query_plan_incomplete = true;
                }
                _ => return Err(invalid_checkpoint()),
            }
        }
        if query_plan_incomplete {
            if self.query_plan.is_some()
                || !self.searches.is_empty()
                || !self.search_coverage_receipts.is_empty()
                || !self.fact_value_batches.is_empty()
                || self.has_fact_downstream_state()
            {
                return Err(invalid_checkpoint());
            }
            return Ok(());
        }
        let merged_plan = if parsed_plans.is_empty() {
            ResourceFactQueryPlan {
                targets: Vec::new(),
            }
        } else {
            merge_resource_fact_query_plan_batches_with_fields(
                &parsed_plans,
                &searchable_input,
                &self.field_contracts,
            )
            .map_err(|_| invalid_checkpoint())?
        };
        if self.query_plan.as_ref() != Some(&ResourceStagedQueryPlanCheckpoint::from(merged_plan)) {
            return Err(invalid_checkpoint());
        }
        self.validate_searches(self.query_plan.as_ref().expect("checked"))?;
        let model_fact_keys = model_fact_keys_after_identity_gates(
            &self.mechanical_input,
            &self.field_contracts,
            &self.identity_gate_batches,
        )?;
        if !self.fact_value_batches.is_empty()
            || (model_fact_keys.is_empty() && self.has_fact_downstream_state())
        {
            self.validate_fact_value_state(routes)?;
        } else if self.has_fact_downstream_state() {
            return Err(invalid_checkpoint());
        }
        if self.execution_mode == ResourceIndexStageExecutionMode::FactsOnly
            && self.classification_begin_ack.is_some()
        {
            return Err(invalid_checkpoint());
        }
        Ok(())
    }

    fn validate_searches(
        &self,
        parsed: &ResourceStagedQueryPlanCheckpoint,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        let expected = build_search_checkpoints(
            self.attempt_generation,
            parsed,
            &self.field_contracts,
            &self.query_plan_batches,
        );
        if self.searches.len() < expected.len() {
            return Err(invalid_checkpoint());
        }
        let mut expected_all = expected;
        let base_batches = self
            .fact_value_batches
            .iter()
            .filter(|batch| {
                !batch
                    .prepared
                    .request
                    .step_id
                    .contains("-fact-values-refinement-")
            })
            .collect::<Vec<_>>();
        if !base_batches.is_empty() && base_batches.iter().all(|batch| batch.values.is_some()) {
            for (item_id, purpose, covered_field_ids) in
                targeted_search_groups(&self.mechanical_input, &self.fact_value_batches)?
            {
                let query = targeted_search_query(
                    &targeted_search_label(
                        &self.mechanical_input,
                        &self.fact_value_batches,
                        &item_id,
                    )
                    .ok_or_else(invalid_checkpoint)?,
                    targeted_search_authority_label(
                        &self.fact_value_batches,
                        &item_id,
                        purpose,
                        &covered_field_ids,
                    )
                    .as_deref(),
                    targeted_search_resource_type_label(&self.fact_value_batches, &item_id)
                        .as_deref(),
                    purpose,
                    &covered_field_ids,
                );
                let query_index = expected_all
                    .iter()
                    .filter(|search| search.target.item_id.as_deref() == Some(item_id.as_str()))
                    .count();
                expected_all.push(ResourceStagedSearchCheckpoint {
                    step_id: step_id(
                        self.attempt_generation,
                        &format!("search-{}", expected_all.len() + 1),
                    ),
                    target: ResourceFactTargetQueries {
                        scope: crate::fact_stage::ResourceFactTargetScope::Item,
                        item_id: Some(item_id),
                        queries: vec![query.clone()],
                    },
                    query_index: u32::try_from(query_index).map_err(|_| invalid_checkpoint())?,
                    purpose,
                    query_origin: ResourceIndexReviewSearchQueryOrigin::TargetedFollowup,
                    covered_field_ids,
                    request: LlmWebSearchRequest {
                        query,
                        limit: Some(STAGED_SEARCH_RESULT_LIMIT),
                        region: Some("cn-zh".to_owned()),
                        safesearch: Some(LlmWebSearchSafeSearch::Moderate),
                        time_range: None,
                    },
                    result: None,
                    failure_count: 0,
                    last_error_code: None,
                    exhausted_at_unix_ms: None,
                });
            }
        }
        if self.searches.len() != expected_all.len() {
            return Err(invalid_checkpoint());
        }
        let mut observed_missing = false;
        let mut expected_receipts = Vec::new();
        for (search_index, (actual, expected)) in self.searches.iter().zip(expected_all).enumerate()
        {
            if actual.step_id != expected.step_id
                || actual.target != expected.target
                || actual.query_index != expected.query_index
                || actual.purpose != expected.purpose
                || actual.query_origin != expected.query_origin
                    && actual.query_origin != ResourceIndexReviewSearchQueryOrigin::LegacyUnknown
                || actual.covered_field_ids != expected.covered_field_ids
                || actual.request != expected.request
            {
                return Err(invalid_checkpoint());
            }
            if actual.failure_count > RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES
                || match (actual.failure_count, actual.last_error_code.as_deref()) {
                    (0, None) => false,
                    (1.., Some(code)) => !valid_identifier(code),
                    _ => true,
                }
                || match (
                    actual.failure_count,
                    actual.exhausted_at_unix_ms,
                    actual.result.is_some(),
                ) {
                    (RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES, Some(time), false) => time == 0,
                    (RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES, _, _) => true,
                    (_, None, _) => false,
                    (_, Some(_), _) => true,
                }
            {
                return Err(invalid_checkpoint());
            }
            match &actual.result {
                Some(result) if !observed_missing => {
                    result.validate().map_err(|_| invalid_checkpoint())?;
                    if result.query != actual.request.query {
                        return Err(invalid_checkpoint());
                    }
                    expected_receipts.push(search_coverage_receipt(self, search_index, result)?);
                }
                Some(_) => return Err(invalid_checkpoint()),
                None if actual.exhausted_at_unix_ms.is_some() && !observed_missing => {
                    expected_receipts.push(ResourceFactSearchCoverageReceipt {
                        receipt_id: format!("{}-coverage", actual.step_id),
                        target: ResourceFactTarget {
                            scope: actual.target.scope.clone(),
                            item_id: actual.target.item_id.clone(),
                        },
                        purpose: actual.purpose,
                        covered_field_ids: actual.covered_field_ids.clone(),
                        query: actual.request.query.clone(),
                        outcome: ResourceFactSearchCoverageOutcome::SearchFailed,
                        result_count: 0,
                        completed_at_unix_ms: actual
                            .exhausted_at_unix_ms
                            .expect("matched exhausted search"),
                    });
                }
                None if actual.exhausted_at_unix_ms.is_some() => {
                    return Err(invalid_checkpoint());
                }
                None => {
                    if observed_missing && actual.failure_count != 0 {
                        return Err(invalid_checkpoint());
                    }
                    observed_missing = true;
                }
            }
        }
        if self.search_coverage_receipts != expected_receipts {
            return Err(invalid_checkpoint());
        }
        Ok(())
    }

    fn validate_fact_value_state(
        &self,
        routes: &ResourceStagedIndexRouteSnapshot,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        let broad_evidence = self.broad_evidence_bundle()?;
        let broad_coverage_receipts = self
            .search_coverage_receipts
            .iter()
            .filter(|receipt| receipt.purpose == ResourceFactSearchPurpose::BroadIdentity)
            .cloned()
            .collect::<Vec<_>>();
        let base_keys = model_fact_keys_after_identity_gates(
            &self.mechanical_input,
            &self.field_contracts,
            &self.identity_gate_batches,
        )?;
        let initial_batches = prepare_resource_fact_values_batches_for_keys(
            &self.run_id,
            &step_id(self.attempt_generation, "fact-values"),
            &self.mechanical_input,
            &broad_evidence,
            &self.field_contracts,
            &ResourceFactVerifiedFacts::default(),
            &broad_coverage_receipts,
            &base_keys,
            Some(&routes.fact_values),
            self.max_output_tokens,
        )
        .map_err(|_| invalid_checkpoint())?;
        let base_batch_count = initial_batches.len();
        if self.fact_value_batches.len() < base_batch_count {
            return Err(invalid_checkpoint());
        }
        let mut prerequisites = ResourceFactVerifiedFacts::default();
        let mut base_incomplete = false;
        for index in 0..base_batch_count {
            let actual = &self.fact_value_batches[index];
            let mut expected_batches = prepare_resource_fact_values_batches_for_keys(
                &self.run_id,
                &step_id(self.attempt_generation, "fact-values"),
                &self.mechanical_input,
                &broad_evidence,
                &self.field_contracts,
                &prerequisites,
                &broad_coverage_receipts,
                &base_keys,
                Some(&routes.fact_values),
                self.max_output_tokens,
            )
            .map_err(|_| invalid_checkpoint())?;
            for batch in &mut expected_batches {
                compile_fact_values_prepared(batch, &self.prompt_catalog)?;
            }
            let expected = expected_batches.get(index).ok_or_else(invalid_checkpoint)?;
            if actual.prepared != *expected {
                return Err(invalid_checkpoint());
            }
            let completed =
                self.revalidate_fact_value_batch(actual, expected, &broad_evidence, routes)?;
            if base_incomplete && completed {
                return Err(invalid_checkpoint());
            }
            if completed {
                prerequisites =
                    accumulated_verified_prerequisites(&self.fact_value_batches[..=index])?;
            } else {
                base_incomplete = true;
            }
        }
        if base_incomplete {
            if self.fact_value_batches.len() != base_batch_count || self.has_fact_downstream_state()
            {
                return Err(invalid_checkpoint());
            }
            return Ok(());
        }

        if self.searches.iter().any(staged_search_is_pending) {
            if self.fact_value_batches.len() != base_batch_count || self.has_fact_downstream_state()
            {
                return Err(invalid_checkpoint());
            }
            return Ok(());
        }

        let evidence = self.evidence_bundle()?;
        let requested_keys = targeted_refinement_keys(
            &self.fact_value_batches[..base_batch_count],
            &self.search_coverage_receipts,
        );
        let refinement_count = self
            .fact_value_batches
            .len()
            .saturating_sub(base_batch_count);
        if refinement_count != requested_keys.len() {
            return Err(invalid_checkpoint());
        }
        let mut refinement_incomplete = false;
        for refinement_index in 0..refinement_count {
            let mut expected_batches = prepare_resource_fact_values_batches_for_keys(
                &self.run_id,
                &step_id(self.attempt_generation, "fact-values-refinement"),
                &self.mechanical_input,
                &evidence,
                &self.field_contracts,
                &prerequisites,
                &self.search_coverage_receipts,
                &requested_keys,
                Some(&routes.fact_values),
                self.max_output_tokens,
            )
            .map_err(|_| invalid_checkpoint())?;
            for batch in &mut expected_batches {
                compile_fact_values_prepared(batch, &self.prompt_catalog)?;
            }
            let expected = expected_batches
                .get(refinement_index)
                .ok_or_else(invalid_checkpoint)?;
            let actual = &self.fact_value_batches[base_batch_count + refinement_index];
            if actual.prepared != *expected {
                return Err(invalid_checkpoint());
            }
            let completed =
                self.revalidate_fact_value_batch(actual, expected, &evidence, routes)?;
            if refinement_incomplete && completed {
                return Err(invalid_checkpoint());
            }
            if completed {
                prerequisites = accumulated_verified_prerequisites(
                    &self.fact_value_batches[..=base_batch_count + refinement_index],
                )?;
            } else {
                refinement_incomplete = true;
            }
        }
        if refinement_incomplete {
            if self.has_fact_downstream_state() {
                return Err(invalid_checkpoint());
            }
            return Ok(());
        }

        let completed_at = self.fact_values_recorded_at()?;
        let mut assemblies = effective_fact_value_assemblies(&self.fact_value_batches)?;
        if let Some(reviewed) = identity_review_fact_values_assembly(
            &self.run_id,
            routes,
            &self.mechanical_input,
            &self.field_contracts,
            &self.identity_gate_batches,
            completed_at,
        )? {
            assemblies.push(reviewed);
        }
        let merged = merge_resource_fact_values_batches(
            &assemblies,
            &self.mechanical_input,
            &self.field_contracts,
            completed_at,
        )
        .map_err(|_| invalid_checkpoint())?;
        let values = ResourceStagedFactValuesCheckpoint::from(merged);
        if self.fact_values.as_ref() != Some(&values) {
            return Err(invalid_checkpoint());
        }
        self.validate_classification_state(routes, &evidence, &values)?;
        Ok(())
    }

    fn revalidate_fact_value_batch(
        &self,
        actual: &ResourceStagedFactValuesBatchCheckpoint,
        expected: &ResourceFactPreparedValuesBatch,
        evidence: &ResourceFactEvidenceBundle,
        routes: &ResourceStagedIndexRouteSnapshot,
    ) -> Result<bool, ResourceStagedIndexRuntimeError> {
        validate_llm_checkpoint(&actual.llm, &expected.request, &self.prompt_catalog)?;
        match (&actual.values, actual.llm.accepted_attempt()) {
            (Some(values), Some(accepted)) => {
                if actual.frozen_for_review.is_some() {
                    return Err(invalid_checkpoint());
                }
                let context = generation_context(
                    &self.run_id,
                    &routes.fact_values,
                    accepted.completed_at_unix_ms,
                );
                let reparsed = parse_resource_fact_values_batch_output(
                    &accepted.output,
                    &self.mechanical_input,
                    evidence,
                    &self.field_contracts,
                    expected,
                    &context,
                )
                .map_err(|_| invalid_checkpoint())?;
                if values != &reparsed {
                    return Err(invalid_checkpoint());
                }
                Ok(true)
            }
            (Some(values), None) => {
                let frozen = actual.frozen_for_review.as_ref();
                validate_frozen_for_review(
                    &actual.llm,
                    frozen,
                    "resource.staged_index_fact_values_frozen_for_review",
                )?;
                let rebuilt = frozen_fact_values_assembly(
                    &self.run_id,
                    routes,
                    &self.mechanical_input,
                    expected,
                    frozen.expect("validated").frozen_at_unix_ms,
                )?;
                if values != &rebuilt {
                    return Err(invalid_checkpoint());
                }
                Ok(true)
            }
            (None, None) if actual.frozen_for_review.is_none() => Ok(false),
            _ => Err(invalid_checkpoint()),
        }
    }

    fn has_fact_downstream_state(&self) -> bool {
        self.fact_values.is_some()
            || !self.classification_batches.is_empty()
            || !self.classifications.is_empty()
            || self.classification_completed
            || self.fact_snapshot.is_some()
            || self.facts_receipt.is_some()
            || self.facts_commit_ack.is_some()
            || self.classification_begin_ack.is_some()
    }

    fn validate_classification_state(
        &self,
        routes: &ResourceStagedIndexRouteSnapshot,
        evidence: &ResourceFactEvidenceBundle,
        values: &ResourceStagedFactValuesCheckpoint,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        let classification_input =
            searchable_mechanical_input(&self.mechanical_input, &self.identity_gate_batches)?;
        let classification_facts =
            searchable_verified_facts(&values.verified_facts, &classification_input);
        let mut expected_batches = if classification_input.items.is_empty() {
            Vec::new()
        } else {
            prepare_resource_fact_classification_batches(
                &self.run_id,
                &step_id(self.attempt_generation, "classification"),
                &classification_facts,
                &classification_input,
                evidence,
                &self.classification_options,
                &self.field_contracts,
                Some(&routes.classification),
                self.max_output_tokens,
            )
            .map_err(|_| invalid_checkpoint())?
        };
        for batch in &mut expected_batches {
            compile_classification_prepared(batch, &self.prompt_catalog)?;
        }
        if self.classification_batches.len() != expected_batches.len() {
            return Err(invalid_checkpoint());
        }
        let mut results = Vec::new();
        let mut completed_at = self.fact_values_recorded_at()?;
        let mut observed_incomplete = false;
        for (actual, expected) in self.classification_batches.iter().zip(&expected_batches) {
            if actual.prepared != *expected {
                return Err(invalid_checkpoint());
            }
            validate_llm_checkpoint(&actual.llm, &expected.request, &self.prompt_catalog)?;
            match (&actual.classifications, actual.llm.accepted_attempt()) {
                (Some(classifications), Some(accepted)) if !observed_incomplete => {
                    if actual.frozen_for_review.is_some() {
                        return Err(invalid_checkpoint());
                    }
                    let context = generation_context(
                        &self.run_id,
                        &routes.classification,
                        accepted.completed_at_unix_ms,
                    );
                    let reparsed = parse_resource_fact_classification_batch_output(
                        &accepted.output,
                        &classification_facts,
                        &classification_input,
                        evidence,
                        &self.classification_options,
                        &self.field_contracts,
                        expected,
                        &context,
                    )
                    .map_err(|_| invalid_checkpoint())?;
                    if classifications != &reparsed {
                        return Err(invalid_checkpoint());
                    }
                    completed_at = completed_at.max(accepted.completed_at_unix_ms);
                    results.push(classifications.clone());
                }
                (Some(classifications), None) if !observed_incomplete => {
                    let frozen = actual.frozen_for_review.as_ref();
                    validate_frozen_for_review(
                        &actual.llm,
                        frozen,
                        "resource.staged_index_classification_frozen_for_review",
                    )?;
                    let frozen_at_unix_ms = frozen.expect("validated").frozen_at_unix_ms;
                    let rebuilt = frozen_classification_values(
                        &self.run_id,
                        routes,
                        expected,
                        frozen_at_unix_ms,
                    )?;
                    if classifications != &rebuilt {
                        return Err(invalid_checkpoint());
                    }
                    completed_at = completed_at.max(frozen_at_unix_ms);
                    results.push(classifications.clone());
                }
                (None, None) if actual.frozen_for_review.is_none() => {
                    observed_incomplete = true;
                }
                _ => return Err(invalid_checkpoint()),
            }
        }
        if !observed_incomplete {
            let reviewed = identity_review_classifications(
                &self.run_id,
                routes,
                &self.mechanical_input,
                &self.identity_gate_batches,
                completed_at,
            )?;
            if !reviewed.is_empty() {
                results.push(reviewed);
            }
            let context = generation_context(&self.run_id, &routes.classification, completed_at);
            let merged = merge_resource_fact_classification_batches(
                &results,
                &self.mechanical_input,
                &context,
            )
            .map_err(|_| invalid_checkpoint())?;
            if !self.classification_completed || self.classifications != merged {
                return Err(invalid_checkpoint());
            }
            self.validate_assembled_snapshot(values, completed_at)?;
        } else if self.classification_completed
            || !self.classifications.is_empty()
            || self.fact_snapshot.is_some()
            || self.facts_receipt.is_some()
            || self.facts_commit_ack.is_some()
            || self.classification_begin_ack.is_some()
        {
            return Err(invalid_checkpoint());
        }
        Ok(())
    }

    fn validate_assembled_snapshot(
        &self,
        values: &ResourceStagedFactValuesCheckpoint,
        completed_at_unix_ms: u64,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        let expected = assemble_snapshot(
            self.fact_snapshot_revision,
            self.fact_generation,
            self.credential_revision,
            &self.source_fingerprint,
            values,
            &self.classifications,
            completed_at_unix_ms,
        )?;
        let snapshot = self.fact_snapshot.as_ref().ok_or_else(invalid_checkpoint)?;
        if snapshot != &expected {
            return Err(invalid_checkpoint());
        }
        let receipt = self.facts_receipt.as_ref().ok_or_else(invalid_checkpoint)?;
        let expected_status = if snapshot.is_terminal() {
            ResourceIndexStageReceiptStatus::Completed
        } else {
            ResourceIndexStageReceiptStatus::Blocked
        };
        let expected_receipt = assemble_facts_receipt(
            &self.run_id,
            self.attempt_generation,
            snapshot,
            expected_status,
        )?;
        if receipt != &expected_receipt {
            return Err(invalid_checkpoint());
        }
        if let Some(ack) = &self.facts_commit_ack {
            let expected_token = fact_commit_token(snapshot, receipt)?;
            if ack.step_id != step_id(self.attempt_generation, "commit-facts")
                || ack.commit_token != expected_token
            {
                return Err(invalid_checkpoint());
            }
        }
        if self.classification_begin_ack.is_some()
            && (self.execution_mode != ResourceIndexStageExecutionMode::Automatic
                || self.facts_commit_ack.is_none()
                || !snapshot.can_enter_classification_stage())
        {
            return Err(invalid_checkpoint());
        }
        if snapshot.can_enter_classification_stage() {
            self.pipeline_launches()?;
        }
        self.validate_begin_ack()
    }

    fn validate_external_classification_state(
        &self,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        if self.routes.is_some()
            || !self.query_plan_batches.is_empty()
            || self.query_plan.is_some()
            || !self.searches.is_empty()
            || !self.fact_value_batches.is_empty()
            || self.fact_values.is_some()
            || !self.classification_batches.is_empty()
            || self.facts_commit_ack.is_some()
            || self.failure.is_some()
        {
            return Err(invalid_checkpoint());
        }
        validate_mechanical_and_field_shape(
            &self.run_id,
            self.attempt_generation,
            &self.mechanical_input,
            &self.field_contracts,
            &self.classification_options,
            self.max_output_tokens,
        )
        .map_err(|_| invalid_checkpoint())?;
        let snapshot = self.fact_snapshot.as_ref().ok_or_else(invalid_checkpoint)?;
        snapshot.validate().map_err(|_| invalid_checkpoint())?;
        let receipt = self.facts_receipt.as_ref().ok_or_else(invalid_checkpoint)?;
        receipt.validate().map_err(|_| invalid_checkpoint())?;
        let digest = snapshot
            .canonical_sha256()
            .map_err(|_| invalid_checkpoint())?;
        if snapshot.source_fingerprint_sha256 != self.source_fingerprint
            || snapshot.credential_revision > self.credential_revision
            || snapshot.revision != self.fact_snapshot_revision
            || snapshot.generation != self.fact_generation
            || snapshot.item_ids != mechanical_item_ids(&self.mechanical_input)
            || snapshot.classifications != self.classifications
            || !self.classification_completed
            || !snapshot.can_enter_classification_stage()
            || receipt.status != ResourceIndexStageReceiptStatus::Completed
            || receipt.fact_snapshot_revision != snapshot.revision
            || receipt.fact_snapshot_sha256 != digest
        {
            return Err(invalid_checkpoint());
        }
        self.pipeline_launches()?;
        self.validate_begin_ack()
    }

    fn validate_begin_ack(&self) -> Result<(), ResourceStagedIndexRuntimeError> {
        if let Some(ack) = &self.classification_begin_ack {
            let launches = self.pipeline_launches()?;
            let expected_token = classification_launch_token(
                self.fact_snapshot.as_ref().ok_or_else(invalid_checkpoint)?,
                self.facts_receipt.as_ref().ok_or_else(invalid_checkpoint)?,
                &launches,
            )?;
            if ack.step_id != step_id(self.attempt_generation, "begin-classification")
                || ack.launch_token != expected_token
            {
                return Err(invalid_checkpoint());
            }
        }
        Ok(())
    }

    fn next_classification_pipeline_action(
        &self,
    ) -> Result<ResourceStagedIndexAction, ResourceStagedIndexRuntimeError> {
        if self.classification_begin_ack.is_some() {
            return Ok(ResourceStagedIndexAction::Completed {
                state_revision: self.state_revision,
                outcome: ResourceStagedIndexOutcome::ClassificationPipelinesStarted,
            });
        }
        let snapshot = self.fact_snapshot.clone().ok_or_else(invalid_checkpoint)?;
        let facts_receipt = self.facts_receipt.clone().ok_or_else(invalid_checkpoint)?;
        if !snapshot.can_enter_classification_stage() {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::ClassificationBlocked,
                "resource.staged_index_classification_not_resolved",
            ));
        }
        if self.pipeline_launches()?.is_empty() {
            return Ok(ResourceStagedIndexAction::Completed {
                state_revision: self.state_revision,
                outcome: ResourceStagedIndexOutcome::FactsCommitted,
            });
        }
        if self.execution_mode == ResourceIndexStageExecutionMode::Automatic
            && self.facts_commit_ack.is_none()
        {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
                "resource.staged_index_facts_not_committed",
            ));
        }
        let launches = self.pipeline_launches()?;
        let launch_token = classification_launch_token(&snapshot, &facts_receipt, &launches)?;
        Ok(ResourceStagedIndexAction::BeginClassificationPipelines {
            expected_state_revision: self.state_revision,
            step_id: step_id(self.attempt_generation, "begin-classification"),
            launch_token,
            snapshot,
            facts_receipt,
            launches,
        })
    }

    fn apply_llm_output_inner(
        &mut self,
        step_id: &str,
        output: Value,
        completed_at_unix_ms: u64,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        if self.identity_gate_batches.iter().any(|batch| {
            batch
                .llm
                .pending_request
                .as_ref()
                .is_some_and(|request| request.step_id == step_id)
        }) {
            return self.apply_identity_gate_output(step_id, output, completed_at_unix_ms);
        }
        if self.query_plan_batches.iter().any(|batch| {
            batch
                .llm
                .pending_request
                .as_ref()
                .is_some_and(|request| request.step_id == step_id)
        }) {
            return self.apply_query_plan_output(step_id, output, completed_at_unix_ms);
        }
        if self.fact_value_batches.iter().any(|batch| {
            batch
                .llm
                .pending_request
                .as_ref()
                .is_some_and(|request| request.step_id == step_id)
        }) {
            return self.apply_fact_values_output(step_id, output, completed_at_unix_ms);
        }
        if self.classification_batches.iter().any(|batch| {
            batch
                .llm
                .pending_request
                .as_ref()
                .is_some_and(|request| request.step_id == step_id)
        }) {
            return self.apply_classification_output(step_id, output, completed_at_unix_ms);
        }
        Err(runtime_error(
            ResourceStagedIndexRuntimeErrorKind::UnexpectedAction,
            "resource.staged_index_unexpected_llm_result",
        ))
    }

    fn apply_identity_gate_output(
        &mut self,
        step_id: &str,
        output: Value,
        completed_at_unix_ms: u64,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        let batch_index = self
            .identity_gate_batches
            .iter()
            .position(|batch| {
                batch
                    .llm
                    .pending_request
                    .as_ref()
                    .is_some_and(|request| request.step_id == step_id)
            })
            .ok_or_else(invalid_checkpoint)?;
        let item_id = self.identity_gate_batches[batch_index].item_id.clone();
        match parse_resource_fact_identity_gate_output(&output, &item_id) {
            Ok(result) => {
                let state = &mut self.identity_gate_batches[batch_index].llm;
                let prompt = state
                    .pending_prompt
                    .clone()
                    .ok_or_else(invalid_checkpoint)?;
                state.attempts.push(accepted_attempt(
                    step_id,
                    output,
                    completed_at_unix_ms,
                    prompt,
                ));
                state.pending_request = None;
                state.pending_prompt = None;
                self.identity_gate_batches[batch_index].result = Some(result);
                if self
                    .identity_gate_batches
                    .iter()
                    .all(|batch| batch.result.is_some())
                {
                    self.initialize_query_plan_after_identity_gates()?;
                }
                self.repair_attempt = 0;
                Ok(())
            }
            Err(error) => self.reject_repairable_output(
                ResourceStagedLlmPhase::IdentityGate,
                step_id,
                output,
                completed_at_unix_ms,
                error,
            ),
        }
    }

    fn apply_query_plan_output(
        &mut self,
        step_id: &str,
        output: Value,
        completed_at_unix_ms: u64,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        let batch_index = self
            .query_plan_batches
            .iter()
            .position(|batch| {
                batch
                    .llm
                    .pending_request
                    .as_ref()
                    .is_some_and(|request| request.step_id == step_id)
            })
            .ok_or_else(invalid_checkpoint)?;
        let prepared = self.query_plan_batches[batch_index].prepared.clone();
        let parsed = parse_resource_fact_query_plan_batch(
            &output,
            &self.mechanical_input,
            &self.field_contracts,
            &prepared,
        )
        .and_then(|plan| {
            validate_resource_fact_query_plan_target_anchors(&plan, &self.mechanical_input)?;
            Ok(plan)
        });
        match parsed {
            Ok(plan) => {
                let state = &mut self.query_plan_batches[batch_index].llm;
                let prompt = state
                    .pending_prompt
                    .clone()
                    .ok_or_else(invalid_checkpoint)?;
                state.attempts.push(accepted_attempt(
                    step_id,
                    output,
                    completed_at_unix_ms,
                    prompt,
                ));
                state.pending_request = None;
                state.pending_prompt = None;
                self.query_plan_batches[batch_index].plan = Some(plan);
                if self
                    .query_plan_batches
                    .iter()
                    .all(|batch| batch.plan.is_some())
                {
                    let searchable_input = searchable_mechanical_input(
                        &self.mechanical_input,
                        &self.identity_gate_batches,
                    )?;
                    let plans = self
                        .query_plan_batches
                        .iter()
                        .map(|batch| batch.plan.clone().expect("checked"))
                        .collect::<Vec<_>>();
                    let plan = merge_resource_fact_query_plan_batches_with_fields(
                        &plans,
                        &searchable_input,
                        &self.field_contracts,
                    )
                    .map_err(|_| invalid_checkpoint())?;
                    let plan = ResourceStagedQueryPlanCheckpoint::from(plan);
                    self.searches = build_search_checkpoints(
                        self.attempt_generation,
                        &plan,
                        &self.field_contracts,
                        &self.query_plan_batches,
                    );
                    self.query_plan = Some(plan);
                }
                self.repair_attempt = 0;
            }
            Err(error) => self.reject_repairable_output(
                ResourceStagedLlmPhase::QueryPlan,
                step_id,
                output,
                completed_at_unix_ms,
                error,
            )?,
        }
        Ok(())
    }

    fn apply_fact_values_output(
        &mut self,
        completed_step_id: &str,
        output: Value,
        completed_at_unix_ms: u64,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        let evidence = self.evidence_bundle()?;
        let routes = self.routes.as_ref().ok_or_else(invalid_checkpoint)?;
        let context = generation_context(&self.run_id, &routes.fact_values, completed_at_unix_ms);
        let batch_index = self
            .fact_value_batches
            .iter()
            .position(|batch| {
                batch
                    .llm
                    .pending_request
                    .as_ref()
                    .is_some_and(|request| request.step_id == completed_step_id)
            })
            .ok_or_else(invalid_checkpoint)?;
        let prepared = self.fact_value_batches[batch_index].prepared.clone();
        let parsed = parse_resource_fact_values_batch_output(
            &output,
            &self.mechanical_input,
            &evidence,
            &self.field_contracts,
            &prepared,
            &context,
        );
        match parsed {
            Ok(values) => {
                let state = &mut self.fact_value_batches[batch_index].llm;
                let prompt = state
                    .pending_prompt
                    .clone()
                    .ok_or_else(invalid_checkpoint)?;
                state.attempts.push(accepted_attempt(
                    completed_step_id,
                    output,
                    completed_at_unix_ms,
                    prompt,
                ));
                state.pending_request = None;
                state.pending_prompt = None;
                self.fact_value_batches[batch_index].values = Some(values);
                self.rebuild_unstarted_fact_value_batches()?;
                if self
                    .fact_value_batches
                    .iter()
                    .all(|batch| batch.values.is_some())
                {
                    self.finish_fact_value_batches()?;
                }
                self.repair_attempt = 0;
                Ok(())
            }
            Err(error) => self.reject_repairable_output(
                ResourceStagedLlmPhase::FactValues,
                completed_step_id,
                output,
                completed_at_unix_ms,
                error,
            ),
        }
    }

    fn apply_classification_output(
        &mut self,
        step_id: &str,
        output: Value,
        completed_at_unix_ms: u64,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        let evidence = self.evidence_bundle()?;
        let routes = self.routes.as_ref().ok_or_else(invalid_checkpoint)?;
        let values = self.fact_values.as_ref().ok_or_else(invalid_checkpoint)?;
        let classification_input =
            searchable_mechanical_input(&self.mechanical_input, &self.identity_gate_batches)?;
        let classification_facts =
            searchable_verified_facts(&values.verified_facts, &classification_input);
        let context =
            generation_context(&self.run_id, &routes.classification, completed_at_unix_ms);
        let batch_index = self
            .classification_batches
            .iter()
            .position(|batch| {
                batch
                    .llm
                    .pending_request
                    .as_ref()
                    .is_some_and(|request| request.step_id == step_id)
            })
            .ok_or_else(invalid_checkpoint)?;
        let prepared = self.classification_batches[batch_index].prepared.clone();
        let parsed = parse_resource_fact_classification_batch_output(
            &output,
            &classification_facts,
            &classification_input,
            &evidence,
            &self.classification_options,
            &self.field_contracts,
            &prepared,
            &context,
        );
        match parsed {
            Ok(classifications) => {
                let state = &mut self.classification_batches[batch_index].llm;
                let prompt = state
                    .pending_prompt
                    .clone()
                    .ok_or_else(invalid_checkpoint)?;
                state.attempts.push(accepted_attempt(
                    step_id,
                    output,
                    completed_at_unix_ms,
                    prompt,
                ));
                state.pending_request = None;
                state.pending_prompt = None;
                self.classification_batches[batch_index].classifications = Some(classifications);
                if self
                    .classification_batches
                    .iter()
                    .all(|batch| batch.classifications.is_some())
                {
                    self.finish_classification_batches()?;
                }
                self.failure = None;
                self.repair_attempt = 0;
                Ok(())
            }
            Err(error) => self.reject_repairable_output(
                ResourceStagedLlmPhase::Classification,
                step_id,
                output,
                completed_at_unix_ms,
                error,
            ),
        }
    }

    fn reject_repairable_output(
        &mut self,
        phase: ResourceStagedLlmPhase,
        step_id: &str,
        output: Value,
        completed_at_unix_ms: u64,
        error: ResourceFactStageIoError,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        let prompt_catalog = self.prompt_catalog.clone();
        let diagnostic = ResourceStagedValidationDiagnostic::from(&error);
        let should_freeze = {
            let state = match phase {
                ResourceStagedLlmPhase::IdentityGate => self
                    .identity_gate_batches
                    .iter_mut()
                    .find(|batch| {
                        batch
                            .llm
                            .pending_request
                            .as_ref()
                            .is_some_and(|request| request.step_id == step_id)
                    })
                    .map(|batch| &mut batch.llm)
                    .ok_or_else(invalid_checkpoint)?,
                ResourceStagedLlmPhase::QueryPlan => self
                    .query_plan_batches
                    .iter_mut()
                    .find(|batch| {
                        batch
                            .llm
                            .pending_request
                            .as_ref()
                            .is_some_and(|request| request.step_id == step_id)
                    })
                    .map(|batch| &mut batch.llm)
                    .ok_or_else(invalid_checkpoint)?,
                ResourceStagedLlmPhase::FactValues => self
                    .fact_value_batches
                    .iter_mut()
                    .find(|batch| {
                        batch
                            .llm
                            .pending_request
                            .as_ref()
                            .is_some_and(|request| request.step_id == step_id)
                    })
                    .map(|batch| &mut batch.llm)
                    .ok_or_else(invalid_checkpoint)?,
                ResourceStagedLlmPhase::Classification => self
                    .classification_batches
                    .iter_mut()
                    .find(|batch| {
                        batch
                            .llm
                            .pending_request
                            .as_ref()
                            .is_some_and(|request| request.step_id == step_id)
                    })
                    .map(|batch| &mut batch.llm)
                    .ok_or_else(invalid_checkpoint)?,
            };
            let prompt = state
                .pending_prompt
                .clone()
                .ok_or_else(invalid_checkpoint)?;
            state.attempts.push(rejected_attempt(
                step_id,
                output.clone(),
                completed_at_unix_ms,
                &error,
                prompt,
            ));
            let next_attempt = state.attempts.len() as u8;
            if next_attempt <= STAGED_MAX_REPAIR_ATTEMPTS && !error.field_paths().is_empty() {
                let (repair, compiled) = build_catalog_retry_request(
                    &state.original_request,
                    &prompt_catalog,
                    &state.original_prompt.prompt_id,
                    &output,
                    &diagnostic,
                    next_attempt,
                )?;
                state.pending_request = Some(repair);
                state.pending_prompt = Some(prompt_metadata(next_attempt, &compiled));
                self.repair_attempt = next_attempt;
                false
            } else {
                state.pending_request = None;
                state.pending_prompt = None;
                true
            }
        };
        if should_freeze {
            self.freeze_rejected_batch_for_review(phase, step_id, completed_at_unix_ms, &error)?;
        }
        Ok(())
    }

    fn freeze_rejected_batch_for_review(
        &mut self,
        phase: ResourceStagedLlmPhase,
        step_id: &str,
        frozen_at_unix_ms: u64,
        error: &ResourceFactStageIoError,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        let code = match phase {
            ResourceStagedLlmPhase::IdentityGate => {
                "resource.staged_index_identity_gate_frozen_for_review"
            }
            ResourceStagedLlmPhase::QueryPlan => {
                "resource.staged_index_query_plan_frozen_for_review"
            }
            ResourceStagedLlmPhase::FactValues => {
                "resource.staged_index_fact_values_frozen_for_review"
            }
            ResourceStagedLlmPhase::Classification => {
                "resource.staged_index_classification_frozen_for_review"
            }
        };
        let frozen = ResourceStagedFrozenForReview {
            step_id: step_id.to_owned(),
            code: code.to_owned(),
            diagnostic: Some(error.into()),
            frozen_at_unix_ms,
        };
        match phase {
            ResourceStagedLlmPhase::IdentityGate => {
                let batch_index = self
                    .identity_gate_batches
                    .iter()
                    .position(|batch| {
                        batch
                            .llm
                            .attempts
                            .last()
                            .is_some_and(|attempt| attempt.step_id == step_id)
                    })
                    .ok_or_else(invalid_checkpoint)?;
                let item_id = self.identity_gate_batches[batch_index].item_id.clone();
                self.identity_gate_batches[batch_index].result =
                    Some(ResourceFactIdentityGateResult {
                        item_id,
                        decision: ResourceFactIdentityGateDecision::Review,
                        reason: "Identity gate output could not be validated after three attempts."
                            .to_owned(),
                    });
                self.identity_gate_batches[batch_index].frozen_for_review = Some(frozen);
                if self
                    .identity_gate_batches
                    .iter()
                    .all(|batch| batch.result.is_some())
                {
                    self.initialize_query_plan_after_identity_gates()?;
                }
            }
            ResourceStagedLlmPhase::QueryPlan => {
                let batch_index = self
                    .query_plan_batches
                    .iter()
                    .position(|batch| {
                        batch
                            .llm
                            .attempts
                            .last()
                            .is_some_and(|attempt| attempt.step_id == step_id)
                    })
                    .ok_or_else(invalid_checkpoint)?;
                let fallback = deterministic_query_plan_fallback(
                    &self.query_plan_batches[batch_index].prepared.spec,
                    &self.mechanical_input,
                )?;
                self.query_plan_batches[batch_index].plan = Some(fallback);
                self.query_plan_batches[batch_index].frozen_for_review = Some(frozen);
                if self
                    .query_plan_batches
                    .iter()
                    .all(|batch| batch.plan.is_some())
                {
                    let searchable_input = searchable_mechanical_input(
                        &self.mechanical_input,
                        &self.identity_gate_batches,
                    )?;
                    let plans = self
                        .query_plan_batches
                        .iter()
                        .map(|batch| batch.plan.clone().expect("checked"))
                        .collect::<Vec<_>>();
                    let plan = merge_resource_fact_query_plan_batches_with_fields(
                        &plans,
                        &searchable_input,
                        &self.field_contracts,
                    )
                    .map_err(|_| invalid_checkpoint())?;
                    let plan = ResourceStagedQueryPlanCheckpoint::from(plan);
                    self.searches = build_search_checkpoints(
                        self.attempt_generation,
                        &plan,
                        &self.field_contracts,
                        &self.query_plan_batches,
                    );
                    self.query_plan = Some(plan);
                }
            }
            ResourceStagedLlmPhase::FactValues => {
                let batch_index = self
                    .fact_value_batches
                    .iter()
                    .position(|batch| {
                        batch
                            .llm
                            .attempts
                            .last()
                            .is_some_and(|attempt| attempt.step_id == step_id)
                    })
                    .ok_or_else(invalid_checkpoint)?;
                let values = frozen_fact_values_assembly(
                    &self.run_id,
                    self.routes.as_ref().ok_or_else(invalid_checkpoint)?,
                    &self.mechanical_input,
                    &self.fact_value_batches[batch_index].prepared,
                    frozen_at_unix_ms,
                )?;
                self.fact_value_batches[batch_index].values = Some(values);
                self.fact_value_batches[batch_index].frozen_for_review = Some(frozen);
                self.rebuild_unstarted_fact_value_batches()?;
                if self
                    .fact_value_batches
                    .iter()
                    .all(|batch| batch.values.is_some())
                {
                    self.finish_fact_value_batches()?;
                }
            }
            ResourceStagedLlmPhase::Classification => {
                let batch_index = self
                    .classification_batches
                    .iter()
                    .position(|batch| {
                        batch
                            .llm
                            .attempts
                            .last()
                            .is_some_and(|attempt| attempt.step_id == step_id)
                    })
                    .ok_or_else(invalid_checkpoint)?;
                let classifications = frozen_classification_values(
                    &self.run_id,
                    self.routes.as_ref().ok_or_else(invalid_checkpoint)?,
                    &self.classification_batches[batch_index].prepared,
                    frozen_at_unix_ms,
                )?;
                self.classification_batches[batch_index].classifications = Some(classifications);
                self.classification_batches[batch_index].frozen_for_review = Some(frozen);
                if self
                    .classification_batches
                    .iter()
                    .all(|batch| batch.classifications.is_some())
                {
                    self.finish_classification_batches()?;
                }
            }
        }
        self.failure = None;
        self.repair_attempt = 0;
        Ok(())
    }

    fn finish_fact_value_batches(&mut self) -> Result<(), ResourceStagedIndexRuntimeError> {
        if self.schedule_targeted_searches_for_unresolved()? {
            return Ok(());
        }
        if self.searches.iter().any(staged_search_is_pending) {
            return Ok(());
        }
        let recorded_at = self.fact_values_recorded_at()?;
        let mut assemblies = effective_fact_value_assemblies(&self.fact_value_batches)?;
        if let Some(reviewed) = identity_review_fact_values_assembly(
            &self.run_id,
            self.routes.as_ref().ok_or_else(invalid_checkpoint)?,
            &self.mechanical_input,
            &self.field_contracts,
            &self.identity_gate_batches,
            recorded_at,
        )? {
            assemblies.push(reviewed);
        }
        let values = merge_resource_fact_values_batches(
            &assemblies,
            &self.mechanical_input,
            &self.field_contracts,
            recorded_at,
        )
        .map_err(|_| invalid_checkpoint())?;
        let evidence = self.evidence_bundle()?;
        let routes = self.routes.as_ref().ok_or_else(invalid_checkpoint)?;
        let classification_input =
            searchable_mechanical_input(&self.mechanical_input, &self.identity_gate_batches)?;
        let classification_facts =
            searchable_verified_facts(&values.verified_facts, &classification_input);
        let prepared_batches = if classification_input.items.is_empty() {
            Vec::new()
        } else {
            prepare_resource_fact_classification_batches(
                &self.run_id,
                &step_id(self.attempt_generation, "classification"),
                &classification_facts,
                &classification_input,
                &evidence,
                &self.classification_options,
                &self.field_contracts,
                Some(&routes.classification),
                self.max_output_tokens,
            )
            .map_err(|_| invalid_checkpoint())?
        };
        self.fact_values = Some(ResourceStagedFactValuesCheckpoint::from(values));
        self.classification_batches = prepared_batches
            .into_iter()
            .map(|mut prepared| {
                let prompt = compile_classification_prepared(&mut prepared, &self.prompt_catalog)?;
                Ok(ResourceStagedClassificationBatchCheckpoint {
                    llm: ResourceStagedLlmCheckpoint::new(prepared.request.clone(), prompt),
                    prepared,
                    classifications: None,
                    frozen_for_review: None,
                })
            })
            .collect::<Result<Vec<_>, ResourceStagedIndexRuntimeError>>()?;
        if self.classification_batches.is_empty() {
            self.finish_classification_batches()?;
        }
        Ok(())
    }

    fn finish_classification_batches(&mut self) -> Result<(), ResourceStagedIndexRuntimeError> {
        let mut results = self
            .classification_batches
            .iter()
            .map(|batch| batch.classifications.clone().ok_or_else(invalid_checkpoint))
            .collect::<Result<Vec<_>, _>>()?;
        let completed_at = self
            .classification_batches
            .iter()
            .filter_map(classification_batch_completed_at)
            .max()
            .unwrap_or(self.fact_values_recorded_at()?);
        let routes = self.routes.as_ref().ok_or_else(invalid_checkpoint)?;
        let reviewed = identity_review_classifications(
            &self.run_id,
            routes,
            &self.mechanical_input,
            &self.identity_gate_batches,
            completed_at,
        )?;
        if !reviewed.is_empty() {
            results.push(reviewed);
        }
        let values = self.fact_values.as_ref().ok_or_else(invalid_checkpoint)?;
        let merge_context = generation_context(&self.run_id, &routes.classification, completed_at);
        let classifications = merge_resource_fact_classification_batches(
            &results,
            &self.mechanical_input,
            &merge_context,
        )
        .map_err(|_| invalid_checkpoint())?;
        let snapshot = assemble_snapshot(
            self.fact_snapshot_revision,
            self.fact_generation,
            self.credential_revision,
            &self.source_fingerprint,
            values,
            &classifications,
            completed_at,
        )?;
        let receipt_status = if snapshot.is_terminal() {
            ResourceIndexStageReceiptStatus::Completed
        } else {
            ResourceIndexStageReceiptStatus::Blocked
        };
        let receipt = assemble_facts_receipt(
            &self.run_id,
            self.attempt_generation,
            &snapshot,
            receipt_status,
        )?;
        self.classifications = classifications;
        self.classification_completed = true;
        self.fact_snapshot = Some(snapshot);
        self.facts_receipt = Some(receipt);
        Ok(())
    }

    fn initialize_query_plan_after_identity_gates(
        &mut self,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        if self
            .identity_gate_batches
            .iter()
            .any(|batch| batch.result.is_none())
        {
            return Err(invalid_checkpoint());
        }
        let searchable_input =
            searchable_mechanical_input(&self.mechanical_input, &self.identity_gate_batches)?;
        let routes = self.routes.as_ref().ok_or_else(invalid_checkpoint)?;
        self.query_plan_batches = prepare_query_plan_batches_from_parts(
            &self.run_id,
            self.attempt_generation,
            &searchable_input,
            &self.field_contracts,
            &self.prompt_catalog,
            &routes.query_plan,
            self.max_output_tokens,
        )?;
        if self.query_plan_batches.is_empty() {
            self.query_plan = Some(ResourceStagedQueryPlanCheckpoint {
                targets: Vec::new(),
            });
            self.prepare_fact_values_request()?;
        }
        Ok(())
    }

    fn prepare_fact_values_request(&mut self) -> Result<(), ResourceStagedIndexRuntimeError> {
        if !self.fact_value_batches.is_empty() {
            return Ok(());
        }
        let requested_keys = model_fact_keys_after_identity_gates(
            &self.mechanical_input,
            &self.field_contracts,
            &self.identity_gate_batches,
        )?;
        if requested_keys.is_empty() {
            return self.finish_fact_value_batches();
        }
        let evidence = self.evidence_bundle()?;
        let routes = self.routes.as_ref().ok_or_else(invalid_checkpoint)?;
        let prepared_batches = prepare_resource_fact_values_batches_for_keys(
            &self.run_id,
            &step_id(self.attempt_generation, "fact-values"),
            &self.mechanical_input,
            &evidence,
            &self.field_contracts,
            &ResourceFactVerifiedFacts::default(),
            &self.search_coverage_receipts,
            &requested_keys,
            Some(&routes.fact_values),
            self.max_output_tokens,
        )
        .map_err(|_| invalid_checkpoint())?;
        self.fact_value_batches = prepared_batches
            .into_iter()
            .map(|mut prepared| {
                let prompt = compile_fact_values_prepared(&mut prepared, &self.prompt_catalog)?;
                Ok(ResourceStagedFactValuesBatchCheckpoint {
                    llm: ResourceStagedLlmCheckpoint::new(prepared.request.clone(), prompt),
                    prepared,
                    values: None,
                    frozen_for_review: None,
                })
            })
            .collect::<Result<Vec<_>, ResourceStagedIndexRuntimeError>>()?;
        Ok(())
    }

    fn schedule_targeted_searches_for_unresolved(
        &mut self,
    ) -> Result<bool, ResourceStagedIndexRuntimeError> {
        if self.searches.iter().any(staged_search_is_pending) {
            return Ok(false);
        }
        let mut added = false;
        for (item_id, purpose, field_ids) in
            targeted_search_groups(&self.mechanical_input, &self.fact_value_batches)?
        {
            if self.searches.iter().any(|search| {
                search.target.item_id.as_deref() == Some(&item_id)
                    && search.purpose == purpose
                    && search.covered_field_ids == field_ids
            }) {
                continue;
            }
            let item_search_count = self
                .searches
                .iter()
                .filter(|search| search.target.item_id.as_deref() == Some(&item_id))
                .count();
            if item_search_count >= crate::fact_stage::RESOURCE_FACT_STAGE_MAX_SEARCHES_PER_ITEM {
                return Err(invalid_checkpoint());
            }
            let label =
                targeted_search_label(&self.mechanical_input, &self.fact_value_batches, &item_id)
                    .ok_or_else(invalid_checkpoint)?;
            let authority = targeted_search_authority_label(
                &self.fact_value_batches,
                &item_id,
                purpose,
                &field_ids,
            );
            let resource_type =
                targeted_search_resource_type_label(&self.fact_value_batches, &item_id);
            let query = targeted_search_query(
                &label,
                authority.as_deref(),
                resource_type.as_deref(),
                purpose,
                &field_ids,
            );
            let step_id = step_id(
                self.attempt_generation,
                &format!("search-{}", self.searches.len() + 1),
            );
            self.searches.push(ResourceStagedSearchCheckpoint {
                step_id,
                target: ResourceFactTargetQueries {
                    scope: crate::fact_stage::ResourceFactTargetScope::Item,
                    item_id: Some(item_id),
                    queries: vec![query.clone()],
                },
                query_index: u32::try_from(item_search_count).map_err(|_| invalid_checkpoint())?,
                purpose,
                query_origin: ResourceIndexReviewSearchQueryOrigin::TargetedFollowup,
                covered_field_ids: field_ids,
                request: LlmWebSearchRequest {
                    query,
                    limit: Some(STAGED_SEARCH_RESULT_LIMIT),
                    region: Some("cn-zh".to_owned()),
                    safesearch: Some(LlmWebSearchSafeSearch::Moderate),
                    time_range: None,
                },
                result: None,
                failure_count: 0,
                last_error_code: None,
                exhausted_at_unix_ms: None,
            });
            added = true;
        }
        Ok(added)
    }

    fn prepare_targeted_refinement_batches(
        &mut self,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        if self.fact_value_batches.iter().any(|batch| {
            batch
                .prepared
                .request
                .step_id
                .contains("-fact-values-refinement-")
        }) {
            return Ok(());
        }
        let requested_keys =
            targeted_refinement_keys(&self.fact_value_batches, &self.search_coverage_receipts);
        if requested_keys.is_empty() {
            return self.finish_fact_value_batches();
        }
        let evidence = self.evidence_bundle()?;
        let routes = self.routes.as_ref().ok_or_else(invalid_checkpoint)?;
        let prerequisites = accumulated_verified_prerequisites(&self.fact_value_batches)?;
        let prepared = prepare_resource_fact_values_batches_for_keys(
            &self.run_id,
            &step_id(self.attempt_generation, "fact-values-refinement"),
            &self.mechanical_input,
            &evidence,
            &self.field_contracts,
            &prerequisites,
            &self.search_coverage_receipts,
            &requested_keys,
            Some(&routes.fact_values),
            self.max_output_tokens,
        )
        .map_err(|_| invalid_checkpoint())?;
        let appended = prepared
            .into_iter()
            .map(|mut prepared| {
                let prompt = compile_fact_values_prepared(&mut prepared, &self.prompt_catalog)?;
                Ok(ResourceStagedFactValuesBatchCheckpoint {
                    llm: ResourceStagedLlmCheckpoint::new(prepared.request.clone(), prompt),
                    prepared,
                    values: None,
                    frozen_for_review: None,
                })
            })
            .collect::<Result<Vec<_>, ResourceStagedIndexRuntimeError>>()?;
        self.fact_value_batches.extend(appended);
        Ok(())
    }

    fn rebuild_unstarted_fact_value_batches(
        &mut self,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        let evidence = self.evidence_bundle()?;
        let routes = self.routes.as_ref().ok_or_else(invalid_checkpoint)?;
        let prerequisites = accumulated_verified_prerequisites(&self.fact_value_batches)?;
        let refinement_keys = self
            .fact_value_batches
            .iter()
            .filter(|batch| {
                batch
                    .prepared
                    .request
                    .step_id
                    .contains("-fact-values-refinement-")
            })
            .map(|batch| ResourceIndexFactKey {
                item_id: batch.prepared.spec.targets[0].item_id.clone(),
                field_id: batch.prepared.spec.field_ids[0].clone(),
            })
            .collect::<BTreeSet<_>>();
        let mut expected = if refinement_keys.is_empty() {
            let base_keys = model_fact_keys_after_identity_gates(
                &self.mechanical_input,
                &self.field_contracts,
                &self.identity_gate_batches,
            )?;
            prepare_resource_fact_values_batches_for_keys(
                &self.run_id,
                &step_id(self.attempt_generation, "fact-values"),
                &self.mechanical_input,
                &evidence,
                &self.field_contracts,
                &prerequisites,
                &self.search_coverage_receipts,
                &base_keys,
                Some(&routes.fact_values),
                self.max_output_tokens,
            )
            .map_err(|_| invalid_checkpoint())?
        } else {
            prepare_resource_fact_values_batches_for_keys(
                &self.run_id,
                &step_id(self.attempt_generation, "fact-values-refinement"),
                &self.mechanical_input,
                &evidence,
                &self.field_contracts,
                &prerequisites,
                &self.search_coverage_receipts,
                &refinement_keys,
                Some(&routes.fact_values),
                self.max_output_tokens,
            )
            .map_err(|_| invalid_checkpoint())?
        };
        for batch in &mut expected {
            compile_fact_values_prepared(batch, &self.prompt_catalog)?;
        }
        let actual_batches = if refinement_keys.is_empty() {
            self.fact_value_batches.as_mut_slice()
        } else {
            let refinement_start = self
                .fact_value_batches
                .iter()
                .position(|batch| {
                    batch
                        .prepared
                        .request
                        .step_id
                        .contains("-fact-values-refinement-")
                })
                .ok_or_else(invalid_checkpoint)?;
            &mut self.fact_value_batches[refinement_start..]
        };
        if expected.len() != actual_batches.len() {
            return Err(invalid_checkpoint());
        }
        for (actual, prepared) in actual_batches.iter_mut().zip(expected) {
            if actual.values.is_some() || !actual.llm.attempts.is_empty() {
                continue;
            }
            actual.prepared = prepared.clone();
            let prompt = compile_fact_values_prepared(&mut actual.prepared, &self.prompt_catalog)?;
            actual.llm = ResourceStagedLlmCheckpoint::new(actual.prepared.request.clone(), prompt);
        }
        Ok(())
    }

    fn evidence_bundle(
        &self,
    ) -> Result<ResourceFactEvidenceBundle, ResourceStagedIndexRuntimeError> {
        let broad_plan = self.query_plan.as_ref().ok_or_else(invalid_checkpoint)?;
        if broad_plan.targets.is_empty() {
            if !self.searches.is_empty() {
                return Err(invalid_checkpoint());
            }
            return Ok(empty_evidence_bundle());
        }
        let mut targets = Vec::new();
        let mut results = Vec::new();
        for broad_target in &broad_plan.targets {
            let target_searches = self
                .searches
                .iter()
                .filter(|search| {
                    search.target.scope == broad_target.scope
                        && search.target.item_id == broad_target.item_id
                })
                .collect::<Vec<_>>();
            if target_searches.is_empty() {
                return Err(invalid_checkpoint());
            }
            if target_searches
                .iter()
                .any(|search| !staged_search_is_settled(search))
            {
                return Err(invalid_checkpoint());
            }
            let completed = target_searches
                .into_iter()
                .filter_map(|search| search.result.as_ref().map(|result| (search, result)))
                .map(|(search, result)| {
                    let search_index = self
                        .searches
                        .iter()
                        .position(|candidate| candidate.step_id == search.step_id)
                        .ok_or_else(invalid_checkpoint)?;
                    Ok((
                        search.request.query.clone(),
                        filtered_search_result_at(self, search_index, result)?,
                    ))
                })
                .collect::<Result<Vec<_>, ResourceStagedIndexRuntimeError>>()?;
            targets.push(ResourceFactTargetQueries {
                scope: broad_target.scope.clone(),
                item_id: broad_target.item_id.clone(),
                queries: completed.iter().map(|(query, _)| query.clone()).collect(),
            });
            results.extend(completed.into_iter().map(|(_, result)| result));
        }
        let plan = ResourceFactQueryPlan { targets };
        normalize_resource_fact_search_results(&plan, &results).map_err(|_| invalid_checkpoint())
    }

    fn broad_evidence_bundle(
        &self,
    ) -> Result<ResourceFactEvidenceBundle, ResourceStagedIndexRuntimeError> {
        let broad_plan = self.query_plan.as_ref().ok_or_else(invalid_checkpoint)?;
        if broad_plan.targets.is_empty() {
            if !self.searches.is_empty() {
                return Err(invalid_checkpoint());
            }
            return Ok(empty_evidence_bundle());
        }
        let mut targets = Vec::new();
        let mut results = Vec::new();
        for broad_target in &broad_plan.targets {
            let searches = self
                .searches
                .iter()
                .filter(|search| {
                    search.purpose == ResourceFactSearchPurpose::BroadIdentity
                        && search.target.scope == broad_target.scope
                        && search.target.item_id == broad_target.item_id
                })
                .collect::<Vec<_>>();
            if searches.is_empty()
                || searches
                    .iter()
                    .any(|search| !staged_search_is_settled(search))
            {
                return Err(invalid_checkpoint());
            }
            let completed = searches
                .into_iter()
                .filter_map(|search| search.result.as_ref().map(|result| (search, result)))
                .map(|(search, result)| {
                    let search_index = self
                        .searches
                        .iter()
                        .position(|candidate| candidate.step_id == search.step_id)
                        .ok_or_else(invalid_checkpoint)?;
                    Ok((
                        search.request.query.clone(),
                        filtered_search_result_at(self, search_index, result)?,
                    ))
                })
                .collect::<Result<Vec<_>, ResourceStagedIndexRuntimeError>>()?;
            targets.push(ResourceFactTargetQueries {
                scope: broad_target.scope.clone(),
                item_id: broad_target.item_id.clone(),
                queries: completed.iter().map(|(query, _)| query.clone()).collect(),
            });
            results.extend(completed.into_iter().map(|(_, result)| result));
        }
        let plan = ResourceFactQueryPlan { targets };
        normalize_resource_fact_search_results(&plan, &results).map_err(|_| invalid_checkpoint())
    }

    fn fact_values_recorded_at(&self) -> Result<u64, ResourceStagedIndexRuntimeError> {
        self.fact_value_batches
            .iter()
            .filter_map(fact_value_batch_completed_at)
            .chain(self.identity_gate_batches.iter().filter_map(|batch| {
                batch
                    .llm
                    .attempts
                    .last()
                    .map(|attempt| attempt.completed_at_unix_ms)
            }))
            .max()
            .or_else(|| {
                let observed_at = self
                    .mechanical_input
                    .package_script_facts
                    .observed_at_unix_ms;
                (observed_at != 0).then_some(observed_at)
            })
            .filter(|recorded_at| *recorded_at != 0)
            .ok_or_else(invalid_checkpoint)
    }

    fn pipeline_launches(
        &self,
    ) -> Result<Vec<ResourceStagedPipelineLaunch>, ResourceStagedIndexRuntimeError> {
        let snapshot = self.fact_snapshot.as_ref().ok_or_else(invalid_checkpoint)?;
        let bindings = self
            .classification_pipeline_bindings
            .iter()
            .map(|binding| (binding.classification_id.as_str(), binding))
            .collect::<BTreeMap<_, _>>();
        let mut item_ids_by_classification = BTreeMap::<&str, Vec<String>>::new();
        for classification in &snapshot.classifications {
            let classification_id = classification
                .effective()
                .classification_id
                .as_deref()
                .ok_or_else(|| {
                    runtime_error(
                        ResourceStagedIndexRuntimeErrorKind::ClassificationBlocked,
                        "resource.staged_index_classification_not_resolved",
                    )
                })?;
            if bindings.contains_key(classification_id) {
                item_ids_by_classification
                    .entry(classification_id)
                    .or_default()
                    .push(classification.item_id.clone());
            }
        }
        let mut launches = Vec::new();
        for (classification_id, item_ids) in item_ids_by_classification {
            let binding = bindings
                .get(classification_id)
                .expect("classification checked");
            launches.push(ResourceStagedPipelineLaunch {
                classification_id: classification_id.to_owned(),
                pipeline_id: binding.pipeline_id.clone(),
                pipeline_version: binding.pipeline_version,
                plan_hash: binding.plan_hash.clone(),
                item_ids,
            });
        }
        Ok(launches)
    }

    fn existing_llm_result(
        &self,
        step_id: &str,
        output: &Value,
    ) -> Result<Option<ResourceStagedApplyDisposition>, ResourceStagedIndexRuntimeError> {
        for state in self
            .identity_gate_batches
            .iter()
            .map(|batch| &batch.llm)
            .chain(self.query_plan_batches.iter().map(|batch| &batch.llm))
            .chain(self.fact_value_batches.iter().map(|batch| &batch.llm))
            .chain(self.classification_batches.iter().map(|batch| &batch.llm))
        {
            if let Some(attempt) = state
                .attempts
                .iter()
                .find(|attempt| attempt.step_id == step_id)
            {
                return if &attempt.output == output {
                    Ok(Some(ResourceStagedApplyDisposition::Idempotent))
                } else {
                    Err(runtime_error(
                        ResourceStagedIndexRuntimeErrorKind::ResultDrift,
                        "resource.staged_index_llm_result_drift",
                    ))
                };
            }
        }
        Ok(None)
    }

    fn validate_failure_state(&self) -> Result<(), ResourceStagedIndexRuntimeError> {
        let Some(failure) = &self.failure else {
            return Ok(());
        };
        if self.classification_begin_ack.is_some() {
            return Err(invalid_checkpoint());
        }
        if let Some(search) = self
            .searches
            .iter()
            .find(|search| search.step_id == failure.step_id)
        {
            return if search.result.is_none()
                && search.failure_count == RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES
                && search.last_error_code.as_deref() == Some(failure.code.as_str())
                && failure.diagnostic.is_none()
            {
                Ok(())
            } else {
                Err(invalid_checkpoint())
            };
        }
        let expected_code = if failure.code == "resource.staged_index_query_plan_invalid" {
            self.query_plan_batches
                .iter()
                .map(|batch| &batch.llm)
                .find(|state| {
                    state
                        .attempts
                        .last()
                        .is_some_and(|attempt| attempt.step_id == failure.step_id)
                })
        } else if failure.code == "resource.staged_index_fact_values_invalid" {
            self.fact_value_batches
                .iter()
                .map(|batch| &batch.llm)
                .find(|state| {
                    state
                        .attempts
                        .last()
                        .is_some_and(|attempt| attempt.step_id == failure.step_id)
                })
        } else if failure.code == "resource.staged_index_classification_invalid" {
            self.classification_batches
                .iter()
                .map(|batch| &batch.llm)
                .find(|state| {
                    state
                        .attempts
                        .last()
                        .is_some_and(|attempt| attempt.step_id == failure.step_id)
                })
        } else {
            None
        };
        let state = expected_code.ok_or_else(invalid_checkpoint)?;
        let rejected = state.attempts.last().ok_or_else(invalid_checkpoint)?;
        if rejected.accepted
            || failure.step_id != rejected.step_id
            || failure.diagnostic.as_ref() != rejected.diagnostic.as_ref()
            || state.pending_request.is_some()
        {
            return Err(invalid_checkpoint());
        }
        Ok(())
    }

    fn require_revision(
        &self,
        expected_state_revision: u64,
    ) -> Result<(), ResourceStagedIndexRuntimeError> {
        if self.state_revision != expected_state_revision {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::CasConflict,
                "resource.staged_index_revision_conflict",
            ));
        }
        Ok(())
    }

    fn refresh_work(&mut self) {
        self.work = self.expected_work();
        self.current_work_index = self.expected_work_index();
        self.repair_attempt = self.expected_repair_attempt();
    }

    fn expected_work(&self) -> Vec<ResourceStagedIndexWork> {
        if self.execution_mode == ResourceIndexStageExecutionMode::ClassificationPipeline {
            if self
                .pipeline_launches()
                .is_ok_and(|launches| launches.is_empty())
            {
                return Vec::new();
            }
            return vec![self.work_entry(
                1,
                ResourceStagedIndexWorkKind::BeginClassificationPipelines,
                STAGED_DISPATCH_PIPELINE_ID,
                STAGED_DISPATCH_NODE_ID,
                &step_id(self.attempt_generation, "begin-classification"),
                mechanical_item_ids(&self.mechanical_input),
                None,
                None,
            )];
        }
        let routes = self.routes.as_ref().expect("Stage 1 routes validated");
        let item_ids = mechanical_item_ids(&self.mechanical_input);
        let mut work = self
            .identity_gate_batches
            .iter()
            .map(|batch| {
                self.work_entry(
                    0,
                    ResourceStagedIndexWorkKind::IdentityGateLlm,
                    STAGED_FACT_PIPELINE_ID,
                    STAGED_IDENTITY_GATE_NODE_ID,
                    &batch.llm.original_request.step_id,
                    vec![batch.item_id.clone()],
                    Some(&routes.query_plan),
                    None,
                )
            })
            .collect::<Vec<_>>();
        work.extend(self.query_plan_batches.iter().map(|batch| {
            self.work_entry(
                0,
                ResourceStagedIndexWorkKind::QueryPlanLlm,
                STAGED_FACT_PIPELINE_ID,
                STAGED_QUERY_NODE_ID,
                &batch.prepared.request.step_id,
                batch
                    .prepared
                    .spec
                    .targets
                    .iter()
                    .filter_map(|target| target.item_id.clone())
                    .collect(),
                Some(&routes.query_plan),
                None,
            )
        }));
        for (index, entry) in work.iter_mut().enumerate() {
            entry.ordinal = index as u32 + 1;
        }
        if self.query_plan.is_none() {
            return work;
        }
        for search in &self.searches {
            work.push(self.work_entry(
                work.len() as u32 + 1,
                ResourceStagedIndexWorkKind::WebSearch,
                STAGED_FACT_PIPELINE_ID,
                STAGED_SEARCH_NODE_ID,
                &search.step_id,
                search.target.item_id.clone().into_iter().collect(),
                None,
                Some(search.request.query.clone()),
            ));
        }
        for batch in &self.fact_value_batches {
            work.push(
                self.work_entry(
                    work.len() as u32 + 1,
                    ResourceStagedIndexWorkKind::FactValuesLlm,
                    STAGED_FACT_PIPELINE_ID,
                    STAGED_VALUES_NODE_ID,
                    &batch.prepared.request.step_id,
                    batch
                        .prepared
                        .spec
                        .targets
                        .iter()
                        .filter_map(|target| target.item_id.clone())
                        .collect(),
                    Some(&routes.fact_values),
                    None,
                ),
            );
        }
        for batch in &self.classification_batches {
            work.push(self.work_entry(
                work.len() as u32 + 1,
                ResourceStagedIndexWorkKind::ClassificationLlm,
                STAGED_FACT_PIPELINE_ID,
                STAGED_CLASSIFICATION_NODE_ID,
                &batch.prepared.request.step_id,
                batch.prepared.spec.item_ids.clone(),
                Some(&routes.classification),
                None,
            ));
        }
        if self.classification_batches.is_empty() && self.fact_snapshot.is_none() {
            return work;
        }
        work.push(self.work_entry(
            work.len() as u32 + 1,
            ResourceStagedIndexWorkKind::CommitFacts,
            STAGED_FACT_PIPELINE_ID,
            STAGED_COMMIT_NODE_ID,
            &step_id(self.attempt_generation, "commit-facts"),
            item_ids.clone(),
            None,
            None,
        ));
        if self.execution_mode == ResourceIndexStageExecutionMode::Automatic
            && self.fact_snapshot.as_ref().is_none_or(|_| {
                self.pipeline_launches()
                    .is_ok_and(|launches| !launches.is_empty())
            })
        {
            work.push(self.work_entry(
                work.len() as u32 + 1,
                ResourceStagedIndexWorkKind::BeginClassificationPipelines,
                STAGED_DISPATCH_PIPELINE_ID,
                STAGED_DISPATCH_NODE_ID,
                &step_id(self.attempt_generation, "begin-classification"),
                item_ids,
                None,
                None,
            ));
        }
        work
    }

    #[allow(clippy::too_many_arguments)]
    fn work_entry(
        &self,
        ordinal: u32,
        kind: ResourceStagedIndexWorkKind,
        pipeline_id: &str,
        node_id: &str,
        step_id: &str,
        item_ids: Vec<String>,
        route: Option<&LlmToolboxRoute>,
        query: Option<String>,
    ) -> ResourceStagedIndexWork {
        ResourceStagedIndexWork {
            ordinal,
            kind,
            pipeline_id: pipeline_id.to_owned(),
            plan_hash: self.plan_hash.clone(),
            node_id: node_id.to_owned(),
            step_id: step_id.to_owned(),
            item_ids,
            frozen_route: route.map(frozen_route),
            query,
        }
    }

    fn expected_work_index(&self) -> u32 {
        if self.execution_mode == ResourceIndexStageExecutionMode::ClassificationPipeline {
            return u32::from(self.classification_begin_ack.is_some());
        }
        let completed_identity_gates = self
            .identity_gate_batches
            .iter()
            .take_while(|batch| batch.result.is_some())
            .count() as u32;
        let completed_query_batches = self
            .query_plan_batches
            .iter()
            .take_while(|batch| batch.plan.is_some())
            .count() as u32;
        if self.query_plan.is_none() {
            return completed_identity_gates + completed_query_batches;
        }
        let query_count =
            self.identity_gate_batches.len() as u32 + self.query_plan_batches.len() as u32;
        let completed_searches = self
            .searches
            .iter()
            .take_while(|search| staged_search_is_settled(search))
            .count() as u32;
        if completed_searches < self.searches.len() as u32 {
            return query_count + completed_searches;
        }
        let search_count = self.searches.len() as u32;
        let completed_fact_batches = self
            .fact_value_batches
            .iter()
            .take_while(|batch| batch.values.is_some())
            .count() as u32;
        if self.fact_values.is_none() {
            return query_count + search_count + completed_fact_batches;
        }
        let fact_count = self.fact_value_batches.len() as u32;
        let completed_classification_batches = self
            .classification_batches
            .iter()
            .take_while(|batch| batch.classifications.is_some())
            .count() as u32;
        if self.fact_snapshot.is_none() {
            return query_count + search_count + fact_count + completed_classification_batches;
        }
        let classification_count = self.classification_batches.len() as u32;
        if self.facts_commit_ack.is_none() {
            return query_count + search_count + fact_count + classification_count;
        }
        if self.execution_mode == ResourceIndexStageExecutionMode::FactsOnly
            || self.classification_begin_ack.is_some()
        {
            return self.work.len() as u32;
        }
        query_count + search_count + fact_count + classification_count + 1
    }

    fn expected_repair_attempt(&self) -> u8 {
        self.identity_gate_batches
            .iter()
            .map(|batch| &batch.llm)
            .chain(self.query_plan_batches.iter().map(|batch| &batch.llm))
            .chain(self.fact_value_batches.iter().map(|batch| &batch.llm))
            .chain(self.classification_batches.iter().map(|batch| &batch.llm))
            .find_map(|state| {
                state
                    .pending_request
                    .as_ref()
                    .and_then(|request| repair_suffix(&request.step_id))
            })
            .unwrap_or(0)
    }

    fn archived_model_submission_count(&self) -> Option<u32> {
        self.identity_gate_batches
            .iter()
            .map(|batch| &batch.llm)
            .chain(self.query_plan_batches.iter().map(|batch| &batch.llm))
            .chain(self.fact_value_batches.iter().map(|batch| &batch.llm))
            .chain(self.classification_batches.iter().map(|batch| &batch.llm))
            .try_fold(0_u32, |total, state| {
                total.checked_add(u32::try_from(state.attempts.len()).ok()?)
            })
    }

    fn calculate_frozen_budget(&self) -> Option<ResourceStagedIndexBudget> {
        if self.execution_mode == ResourceIndexStageExecutionMode::ClassificationPipeline {
            return Some(ResourceStagedIndexBudget {
                query_plan_batches: 0,
                fact_value_batches: 0,
                classification_batches: 0,
                max_web_searches: 0,
                max_model_submissions: 0,
                max_actions: 2,
            });
        }
        calculate_stage1_budget(
            self.execution_mode,
            &self.mechanical_input,
            &self.field_contracts,
            &self.classification_options,
            self.identity_gate_batches
                .len()
                .checked_add(self.query_plan_batches.len())?,
            self.query_plan_batches
                .iter()
                .map(|batch| batch.prepared.spec.targets.len()),
        )
    }
}

#[derive(Debug, Clone, Copy)]
enum ResourceStagedLlmPhase {
    IdentityGate,
    QueryPlan,
    FactValues,
    Classification,
}

fn prompt_metadata(
    attempt_index: u8,
    compiled: &ResourceIndexCompiledPrompt,
) -> ResourceStagedPromptMetadata {
    ResourceStagedPromptMetadata {
        attempt_index,
        prompt_id: compiled.prompt_id.clone(),
        prompt_version: compiled.prompt_version,
        template_sha256: compiled.template_sha256.clone(),
        request_sha256: compiled.request_sha256.clone(),
        execution_timeout_ms: compiled.timeout_ms,
        thinking_mode: compiled.thinking_mode,
    }
}

fn fact_prompt_id(field_id: &str) -> Option<&str> {
    match field_id {
        "fact.origin_regions"
        | "fact.official_original_names"
        | "fact.translated_names"
        | "fact.chinese_names"
        | "fact.english_names"
        | "fact.aliases"
        | "fact.release_date"
        | "fact.creators"
        | "fact.series"
        | "fact.resource_type"
        | "fact.languages" => Some(field_id),
        "fact.edition_identifiers" => Some("fact.edition_labels"),
        field_id if field_id.starts_with("custom.") => Some("fact.custom"),
        _ => None,
    }
}

fn compile_existing_request(
    request: &mut LlmToolboxSubmitRequest,
    catalog: &ResourceIndexPromptCatalog,
    prompt_id: &str,
    attempt_index: u8,
) -> Result<ResourceStagedPromptMetadata, ResourceStagedIndexRuntimeError> {
    let compiled = apply_resource_index_prompt_to_existing_request(
        request,
        catalog,
        prompt_id,
        usize::from(attempt_index),
    )
    .map_err(|_| invalid_checkpoint())?;
    request
        .validate_external()
        .map_err(|_| invalid_checkpoint())?;
    Ok(prompt_metadata(attempt_index, &compiled))
}

fn compile_fact_values_prepared(
    prepared: &mut ResourceFactPreparedValuesBatch,
    catalog: &ResourceIndexPromptCatalog,
) -> Result<ResourceStagedPromptMetadata, ResourceStagedIndexRuntimeError> {
    let [field_id] = prepared.spec.field_ids.as_slice() else {
        return Err(invalid_checkpoint());
    };
    let prompt_id = fact_prompt_id(field_id).ok_or_else(invalid_checkpoint)?;
    compile_existing_request(&mut prepared.request, catalog, prompt_id, 0)
}

fn compile_query_plan_prepared(
    prepared: &mut ResourceFactPreparedQueryPlanBatch,
    catalog: &ResourceIndexPromptCatalog,
) -> Result<ResourceStagedPromptMetadata, ResourceStagedIndexRuntimeError> {
    compile_existing_request(&mut prepared.request, catalog, "query.plan", 0)
}

fn compile_classification_prepared(
    prepared: &mut ResourceFactPreparedClassificationBatch,
    catalog: &ResourceIndexPromptCatalog,
) -> Result<ResourceStagedPromptMetadata, ResourceStagedIndexRuntimeError> {
    compile_existing_request(&mut prepared.request, catalog, "classification.item", 0)
}

fn prepare_identity_gate_batches(
    start: &ResourceStagedIndexStart,
) -> Result<Vec<ResourceStagedIdentityGateBatchCheckpoint>, ResourceStagedIndexRuntimeError> {
    prepare_identity_gate_batches_from_parts(
        &start.run_id,
        start.attempt_generation,
        &start.mechanical_input,
        &start.prompt_catalog,
        &start.routes.query_plan,
        start.max_output_tokens,
    )
    .map_err(|_| {
        runtime_error(
            ResourceStagedIndexRuntimeErrorKind::InvalidStart,
            "resource.staged_index_invalid_identity_gate",
        )
    })
}

fn prepare_identity_gate_batches_from_parts(
    run_id: &str,
    attempt_generation: u32,
    mechanical_input: &ResourceFactMechanicalInput,
    catalog: &ResourceIndexPromptCatalog,
    route: &LlmToolboxRoute,
    max_output_tokens: u32,
) -> Result<Vec<ResourceStagedIdentityGateBatchCheckpoint>, ResourceStagedIndexRuntimeError> {
    mechanical_input
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let step_id = step_id(
                attempt_generation,
                &format!("identity-gate-item-{:03}", index + 1),
            );
            let mut request = prepare_resource_fact_identity_gate_request(
                run_id,
                &step_id,
                mechanical_input,
                &item.item_id,
                Some(route),
                max_output_tokens,
            )
            .map_err(|_| invalid_checkpoint())?;
            let prompt = compile_existing_request(&mut request, catalog, "identity.gate", 0)?;
            Ok(ResourceStagedIdentityGateBatchCheckpoint {
                item_id: item.item_id.clone(),
                llm: ResourceStagedLlmCheckpoint::new(request, prompt),
                result: None,
                frozen_for_review: None,
            })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn prepare_query_plan_batches_from_parts(
    run_id: &str,
    attempt_generation: u32,
    mechanical_input: &ResourceFactMechanicalInput,
    fields: &[ResourceFactFieldContract],
    catalog: &ResourceIndexPromptCatalog,
    route: &LlmToolboxRoute,
    max_output_tokens: u32,
) -> Result<Vec<ResourceStagedQueryPlanBatchCheckpoint>, ResourceStagedIndexRuntimeError> {
    let has_package_target = fields.iter().any(|field| {
        matches!(
            field.scope,
            ResourceFactFieldScope::Package | ResourceFactFieldScope::PackageAndItem
        )
    });
    let has_item_target = !mechanical_input.items.is_empty()
        && fields.iter().any(|field| {
            matches!(
                field.scope,
                ResourceFactFieldScope::Item | ResourceFactFieldScope::PackageAndItem
            )
        });
    if !has_package_target && !has_item_target {
        return Ok(Vec::new());
    }
    prepare_resource_fact_query_plan_batches(
        run_id,
        &step_id(attempt_generation, "qplan"),
        mechanical_input,
        fields,
        Some(route),
        max_output_tokens,
    )
    .map_err(|_| invalid_checkpoint())?
    .into_iter()
    .map(|mut prepared| {
        let prompt = compile_query_plan_prepared(&mut prepared, catalog)?;
        Ok(ResourceStagedQueryPlanBatchCheckpoint {
            llm: ResourceStagedLlmCheckpoint::new(prepared.request.clone(), prompt),
            prepared,
            plan: None,
            frozen_for_review: None,
        })
    })
    .collect()
}

fn build_catalog_repair_request(
    original: &LlmToolboxSubmitRequest,
    catalog: &ResourceIndexPromptCatalog,
    previous_output: &Value,
    diagnostic: &ResourceStagedValidationDiagnostic,
    attempt_index: u8,
) -> Result<(LlmToolboxSubmitRequest, ResourceIndexCompiledPrompt), ResourceStagedIndexRuntimeError>
{
    if attempt_index == 0 || attempt_index > STAGED_MAX_REPAIR_ATTEMPTS {
        return Err(invalid_checkpoint());
    }
    let original_payload =
        prompt_payload_from_existing_request(original).map_err(|_| invalid_checkpoint())?;
    let previous_text = previous_output
        .pointer("/data/text")
        .and_then(Value::as_str)
        .map(|text| text.chars().take(4_096).collect::<String>());
    let payload = ResourceIndexPromptDynamicPayload {
        task_identity: json!({
            "task": "repair_structured_output",
            "original_task": original_payload.task_identity.clone(),
            "attempt_index": attempt_index,
        }),
        field_definition: original_payload.field_definition.clone(),
        field_prerequisites: original_payload.field_prerequisites.clone(),
        item_instruction: original_payload.item_instruction.clone(),
        package_mechanical_context: None,
        item_mechanical_context: None,
        package_reference_context: None,
        item_evidence_hits: None,
        classification_options: None,
        untrusted_source_data: json!({
            "validation_kind": format!("{:?}", diagnostic.kind).to_ascii_lowercase(),
            "error_paths": &diagnostic.field_paths,
            "previous_output": previous_text,
            "original_task_payload": original_payload.clone(),
        }),
        response_contract: original_payload.response_contract.clone(),
    };
    let semantic_step_id = resource_index_submission_semantic_step_id(&original.step_id).to_owned();
    let base_step_id = semantic_step_id
        .rsplit_once("-repair-")
        .filter(|(_, suffix)| suffix.parse::<u8>().is_ok())
        .map_or(semantic_step_id.as_str(), |(base, _)| base);
    let mut request = LlmToolboxSubmitRequest {
        job_id: original.job_id.clone(),
        step_id: format!("{base_step_id}-repair-{attempt_index}"),
        channel_id: original.channel_id.clone(),
        model_id: original.model_id.clone(),
        definition_fingerprint: original.definition_fingerprint.clone(),
        operation: original.operation,
        required_capabilities: original.required_capabilities.clone(),
        input: json!({}),
        parameters: json!({}),
    };
    let compiled = apply_resource_index_prompt_to_request(
        &mut request,
        catalog,
        "repair.structured_output",
        payload,
        usize::from(attempt_index),
    )
    .map_err(|_| invalid_checkpoint())?;
    request
        .validate_external()
        .map_err(|_| invalid_checkpoint())?;
    Ok((request, compiled))
}

fn build_catalog_retry_request(
    original: &LlmToolboxSubmitRequest,
    catalog: &ResourceIndexPromptCatalog,
    original_prompt_id: &str,
    previous_output: &Value,
    diagnostic: &ResourceStagedValidationDiagnostic,
    attempt_index: u8,
) -> Result<(LlmToolboxSubmitRequest, ResourceIndexCompiledPrompt), ResourceStagedIndexRuntimeError>
{
    if matches!(
        diagnostic.kind,
        ResourceStagedFactValidationKind::ValueMismatch
            | ResourceStagedFactValidationKind::EvidenceMismatch
            | ResourceStagedFactValidationKind::ClassificationMismatch
    ) {
        build_catalog_semantic_retry_request(
            original,
            catalog,
            original_prompt_id,
            previous_output,
            diagnostic,
            attempt_index,
        )
    } else {
        build_catalog_repair_request(
            original,
            catalog,
            previous_output,
            diagnostic,
            attempt_index,
        )
    }
}

fn build_catalog_semantic_retry_request(
    original: &LlmToolboxSubmitRequest,
    catalog: &ResourceIndexPromptCatalog,
    original_prompt_id: &str,
    previous_output: &Value,
    diagnostic: &ResourceStagedValidationDiagnostic,
    attempt_index: u8,
) -> Result<(LlmToolboxSubmitRequest, ResourceIndexCompiledPrompt), ResourceStagedIndexRuntimeError>
{
    if attempt_index == 0 || attempt_index > STAGED_MAX_REPAIR_ATTEMPTS {
        return Err(invalid_checkpoint());
    }
    let mut payload =
        prompt_payload_from_existing_request(original).map_err(|_| invalid_checkpoint())?;
    let previous_text = previous_output
        .pointer("/data/text")
        .and_then(Value::as_str)
        .map(|text| text.chars().take(4_096).collect::<String>());
    payload
        .untrusted_source_data
        .as_object_mut()
        .ok_or_else(invalid_checkpoint)?
        .insert(
            "retry_feedback".to_owned(),
            json!({
                "instruction": "Re-evaluate the original single task using the supplied evidence and constraints. Correct the semantic error without widening the task.",
                "validation_kind": match diagnostic.kind {
                    ResourceStagedFactValidationKind::ValueMismatch => "value_mismatch",
                    ResourceStagedFactValidationKind::EvidenceMismatch => "evidence_mismatch",
                    ResourceStagedFactValidationKind::ClassificationMismatch => {
                        "classification_mismatch"
                    }
                    _ => return Err(invalid_checkpoint()),
                },
                "error_paths": &diagnostic.field_paths,
                "previous_output": previous_text,
            }),
        );

    let semantic_step_id = resource_index_submission_semantic_step_id(&original.step_id).to_owned();
    let base_step_id = semantic_step_id
        .rsplit_once("-repair-")
        .filter(|(_, suffix)| suffix.parse::<u8>().is_ok())
        .map_or(semantic_step_id.as_str(), |(base, _)| base);
    let mut request = LlmToolboxSubmitRequest {
        job_id: original.job_id.clone(),
        step_id: format!("{base_step_id}-repair-{attempt_index}"),
        channel_id: original.channel_id.clone(),
        model_id: original.model_id.clone(),
        definition_fingerprint: original.definition_fingerprint.clone(),
        operation: original.operation,
        required_capabilities: original.required_capabilities.clone(),
        input: json!({}),
        parameters: json!({}),
    };
    let compiled = apply_resource_index_prompt_to_request(
        &mut request,
        catalog,
        original_prompt_id,
        payload,
        usize::from(attempt_index),
    )
    .map_err(|_| invalid_checkpoint())?;
    request
        .validate_external()
        .map_err(|_| invalid_checkpoint())?;
    Ok((request, compiled))
}

fn invalid_checkpoint() -> ResourceStagedIndexRuntimeError {
    runtime_error(
        ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint,
        "resource.staged_index_checkpoint_invalid",
    )
}

fn invalid_start_budget() -> ResourceStagedIndexRuntimeError {
    runtime_error(
        ResourceStagedIndexRuntimeErrorKind::InvalidStart,
        "resource.staged_index_work_budget_exceeded",
    )
}

fn calculate_stage1_budget(
    mode: ResourceIndexStageExecutionMode,
    mechanical_input: &ResourceFactMechanicalInput,
    field_contracts: &[ResourceFactFieldContract],
    classification_options: &[ResourceFactClassificationOption],
    query_plan_batch_count: usize,
    _query_batch_target_counts: impl IntoIterator<Item = usize>,
) -> Option<ResourceStagedIndexBudget> {
    let query_plan_batches = u32::try_from(query_plan_batch_count).ok()?;
    let item_count = u32::try_from(mechanical_input.items.len()).ok()?;
    let field_count = u32::try_from(field_contracts.len()).ok()?;
    let classification_count = u32::try_from(classification_options.len()).ok()?;
    let package_field_count = u32::try_from(
        field_contracts
            .iter()
            .filter(|field| {
                matches!(
                    field.scope,
                    ResourceFactFieldScope::Package | ResourceFactFieldScope::PackageAndItem
                )
            })
            .count(),
    )
    .ok()?;
    let item_field_count = u32::try_from(
        field_contracts
            .iter()
            .filter(|field| {
                matches!(
                    field.scope,
                    ResourceFactFieldScope::Item | ResourceFactFieldScope::PackageAndItem
                )
            })
            .count(),
    )
    .ok()?;
    let item_fact_value_batches = item_count.checked_mul(item_field_count)?;
    let fact_value_batches =
        package_field_count.checked_add(item_fact_value_batches.checked_mul(2)?)?;
    let classification_batches = item_count
        .checked_mul(field_count)?
        .checked_mul(classification_count)?;
    let max_web_searches = item_count
        .checked_mul(
            u32::try_from(crate::fact_stage::RESOURCE_FACT_STAGE_MAX_SEARCHES_PER_ITEM).ok()?,
        )?
        .checked_add(u32::from(package_field_count > 0))?;
    let total_model_batches = query_plan_batches
        .checked_add(fact_value_batches)?
        .checked_add(classification_batches)?;
    let max_model_submissions =
        total_model_batches.checked_mul(u32::from(STAGED_MAX_REPAIR_ATTEMPTS).checked_add(1)?)?;
    let control_actions = match mode {
        ResourceIndexStageExecutionMode::Automatic => 3_u32,
        ResourceIndexStageExecutionMode::FactsOnly => 2_u32,
        ResourceIndexStageExecutionMode::ClassificationPipeline => return None,
        ResourceIndexStageExecutionMode::LegacyMonolith => return None,
    };
    let max_actions = max_model_submissions
        .checked_add(max_web_searches)?
        .checked_add(control_actions)?;
    Some(ResourceStagedIndexBudget {
        query_plan_batches,
        fact_value_batches,
        classification_batches,
        max_web_searches,
        max_model_submissions,
        max_actions,
    })
}

fn validate_stage1_budget_limits(
    budget: &ResourceStagedIndexBudget,
    allow_empty_work: bool,
) -> Result<(), ResourceStagedIndexRuntimeError> {
    if (!allow_empty_work && (budget.query_plan_batches == 0 || budget.fact_value_batches == 0))
        || budget.max_web_searches > RESOURCE_STAGED_INDEX_MAX_WEB_SEARCHES
        || budget.max_model_submissions > RESOURCE_STAGED_INDEX_MAX_MODEL_SUBMISSIONS
        || budget.max_actions > RESOURCE_STAGED_INDEX_MAX_ACTIONS
    {
        return Err(invalid_checkpoint());
    }
    Ok(())
}

fn validate_archived_model_submission_count(
    count: u32,
) -> Result<(), ResourceStagedIndexRuntimeError> {
    if count > RESOURCE_STAGED_INDEX_ACTUAL_MODEL_SUBMISSION_LIMIT {
        return Err(invalid_checkpoint());
    }
    Ok(())
}

fn validate_actual_model_submission_ordinal(
    ordinal: u32,
) -> Result<(), ResourceStagedIndexRuntimeError> {
    if ordinal == 0 || ordinal > RESOURCE_STAGED_INDEX_ACTUAL_MODEL_SUBMISSION_LIMIT {
        return Err(runtime_error(
            ResourceStagedIndexRuntimeErrorKind::TerminalFailure,
            "resource.staged_index_model_submission_limit",
        ));
    }
    Ok(())
}

fn validate_checkpoint_identity(
    run_id: &str,
    attempt_generation: u32,
    source_fingerprint: &str,
    credential_revision: u64,
    max_output_tokens: u32,
) -> Result<(), ResourceStagedIndexRuntimeError> {
    validate_identity_with_attempt_limit(
        run_id,
        attempt_generation,
        source_fingerprint,
        credential_revision,
        max_output_tokens,
        RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS,
    )
}

fn validate_identity_with_attempt_limit(
    run_id: &str,
    attempt_generation: u32,
    source_fingerprint: &str,
    credential_revision: u64,
    max_output_tokens: u32,
    attempt_limit: u32,
) -> Result<(), ResourceStagedIndexRuntimeError> {
    if !valid_identifier(run_id)
        || run_id.len() > STAGED_MAX_RUN_ID_BYTES
        || attempt_generation == 0
        || attempt_generation > attempt_limit
        || !is_sha256(source_fingerprint)
        || credential_revision == 0
        || validate_resource_index_max_output_tokens(max_output_tokens).is_err()
    {
        return Err(runtime_error(
            ResourceStagedIndexRuntimeErrorKind::InvalidStart,
            "resource.staged_index_invalid_start",
        ));
    }
    Ok(())
}

fn validate_routes(
    routes: &ResourceStagedIndexRouteSnapshot,
) -> Result<(), ResourceStagedIndexRuntimeError> {
    for route in [
        &routes.query_plan,
        &routes.fact_values,
        &routes.classification,
    ] {
        route.validate().map_err(|_| {
            runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_invalid_route",
            )
        })?;
        if format!(
            "{}/{}@{}",
            route.channel_id, route.model_id, route.definition_fingerprint
        )
        .len()
            > 255
        {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_invalid_route",
            ));
        }
    }
    Ok(())
}

fn validate_pipeline_bindings(
    options: &[ResourceFactClassificationOption],
    bindings: &[ResourceStagedClassificationPipelineBinding],
) -> Result<(), ResourceStagedIndexRuntimeError> {
    if options.len() > crate::fact_stage::RESOURCE_FACT_STAGE_MAX_CLASSIFICATIONS
        || options
            .windows(2)
            .any(|pair| pair[0].classification_id >= pair[1].classification_id)
        || options.iter().any(|option| {
            !valid_identifier(&option.classification_id)
                || !valid_bounded_text(&option.display_name, 128)
                || !valid_bounded_text(&option.explanation, 2_048)
        })
        || bindings.len() > options.len()
        || bindings
            .windows(2)
            .any(|pair| pair[0].classification_id >= pair[1].classification_id)
    {
        return Err(runtime_error(
            ResourceStagedIndexRuntimeErrorKind::InvalidStart,
            "resource.staged_index_pipeline_binding_mismatch",
        ));
    }
    let option_ids = options
        .iter()
        .map(|option| option.classification_id.as_str())
        .collect::<BTreeSet<_>>();
    let mut pipeline_keys = BTreeSet::new();
    for binding in bindings {
        if !valid_identifier(&binding.classification_id)
            || !option_ids.contains(binding.classification_id.as_str())
            || !valid_identifier(&binding.pipeline_id)
            || binding.pipeline_version == 0
            || !is_sha256(&binding.plan_hash)
            || !pipeline_keys.insert(binding.classification_id.as_str())
        {
            return Err(runtime_error(
                ResourceStagedIndexRuntimeErrorKind::InvalidStart,
                "resource.staged_index_invalid_pipeline_binding",
            ));
        }
    }
    Ok(())
}

fn validate_mechanical_and_field_shape(
    run_id: &str,
    attempt_generation: u32,
    mechanical_input: &ResourceFactMechanicalInput,
    fields: &[ResourceFactFieldContract],
    classifications: &[ResourceFactClassificationOption],
    max_output_tokens: u32,
) -> Result<(), ResourceStagedIndexRuntimeError> {
    let placeholder_route = LlmToolboxRoute {
        channel_id: "validation".to_owned(),
        model_id: "validation".to_owned(),
        definition_fingerprint: "0".repeat(64),
    };
    prepare_resource_fact_query_plan_batches(
        run_id,
        &step_id(attempt_generation, "validate"),
        mechanical_input,
        fields,
        Some(&placeholder_route),
        max_output_tokens,
    )
    .map_err(|_| {
        runtime_error(
            ResourceStagedIndexRuntimeErrorKind::InvalidStart,
            "resource.staged_index_invalid_fact_input",
        )
    })?;
    if mechanical_input.items.is_empty() != classifications.is_empty() {
        return Err(runtime_error(
            ResourceStagedIndexRuntimeErrorKind::InvalidStart,
            "resource.staged_index_invalid_classification_options",
        ));
    }
    Ok(())
}

fn validate_operator_prompt(operator_prompt: &str) -> Result<(), ResourceStagedIndexRuntimeError> {
    if operator_prompt.len() > RESOURCE_MANAGER_MAX_FORCE_PROMPT_BYTES
        || operator_prompt.contains('\0')
    {
        return Err(runtime_error(
            ResourceStagedIndexRuntimeErrorKind::InvalidStart,
            "resource.staged_index_invalid_operator_prompt",
        ));
    }
    Ok(())
}

fn append_operator_prompt(
    request: &mut LlmToolboxSubmitRequest,
    operator_prompt: &str,
) -> Result<(), ()> {
    if operator_prompt.is_empty() {
        return Ok(());
    }
    let messages = request
        .input
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .ok_or(())?;
    let content = messages
        .get_mut(1)
        .and_then(|message| message.get_mut("content"))
        .ok_or(())?;
    let original = content.as_str().ok_or(())?;
    let mut payload = serde_json::from_str::<Value>(original).map_err(|_| ())?;
    payload.as_object_mut().ok_or(())?.insert(
        "operator_prompt".to_owned(),
        Value::String(operator_prompt.to_owned()),
    );
    *content = Value::String(serde_json::to_string(&payload).map_err(|_| ())?);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn calculate_plan_hash(
    mode: &ResourceIndexStageExecutionMode,
    attempt_generation: u32,
    source_fingerprint: &str,
    credential_revision: u64,
    mechanical_input: &ResourceFactMechanicalInput,
    field_contracts: &[ResourceFactFieldContract],
    classification_options: &[ResourceFactClassificationOption],
    bindings: &[ResourceStagedClassificationPipelineBinding],
    operator_prompt: &str,
    prompt_catalog: &ResourceIndexPromptCatalog,
    max_output_tokens: u32,
    routes: Option<&ResourceStagedIndexRouteSnapshot>,
) -> Result<String, ResourceStagedIndexRuntimeError> {
    let bytes = serde_json::to_vec(&(
        mode,
        attempt_generation,
        source_fingerprint,
        credential_revision,
        mechanical_input,
        field_contracts,
        classification_options,
        bindings,
        operator_prompt,
        prompt_catalog,
        max_output_tokens,
        routes,
    ))
    .map_err(|_| invalid_checkpoint())?;
    Ok(crate::sha256_hex(&bytes))
}

fn build_search_checkpoints(
    attempt_generation: u32,
    plan: &ResourceStagedQueryPlanCheckpoint,
    fields: &[ResourceFactFieldContract],
    query_plan_batches: &[ResourceStagedQueryPlanBatchCheckpoint],
) -> Vec<ResourceStagedSearchCheckpoint> {
    let mut searches = Vec::new();
    for target in &plan.targets {
        for (query_index, query) in target.queries.iter().enumerate() {
            let target_key = ResourceFactTarget {
                scope: target.scope.clone(),
                item_id: target.item_id.clone(),
            };
            let mut covered_field_ids = fields
                .iter()
                .filter(|field| field_applies_to_target(field, &target_key))
                .map(|field| field.field_id.clone())
                .collect::<Vec<_>>();
            covered_field_ids.sort();
            searches.push(ResourceStagedSearchCheckpoint {
                step_id: step_id(
                    attempt_generation,
                    &format!("search-{}", searches.len() + 1),
                ),
                target: ResourceFactTargetQueries {
                    scope: target.scope.clone(),
                    item_id: target.item_id.clone(),
                    queries: vec![query.clone()],
                },
                query_index: query_index as u32,
                purpose: ResourceFactSearchPurpose::BroadIdentity,
                query_origin: broad_search_query_origin(target, query, query_plan_batches),
                covered_field_ids,
                request: LlmWebSearchRequest {
                    query: query.clone(),
                    limit: Some(STAGED_SEARCH_RESULT_LIMIT),
                    region: None,
                    safesearch: Some(LlmWebSearchSafeSearch::Moderate),
                    time_range: None,
                },
                result: None,
                failure_count: 0,
                last_error_code: None,
                exhausted_at_unix_ms: None,
            });
        }
    }
    searches
}

fn broad_search_query_origin(
    target: &ResourceFactTargetQueries,
    query: &str,
    query_plan_batches: &[ResourceStagedQueryPlanBatchCheckpoint],
) -> ResourceIndexReviewSearchQueryOrigin {
    query_plan_batches
        .iter()
        .find(|batch| {
            batch.plan.as_ref().is_some_and(|plan| {
                plan.targets.iter().any(|planned| {
                    planned.scope == target.scope
                        && planned.item_id == target.item_id
                        && planned.queries.iter().any(|planned| planned == query)
                })
            })
        })
        .map_or(
            ResourceIndexReviewSearchQueryOrigin::LegacyUnknown,
            |batch| {
                if batch.llm.accepted_attempt().is_some() {
                    ResourceIndexReviewSearchQueryOrigin::ModelPlanned
                } else if batch.frozen_for_review.is_some() {
                    ResourceIndexReviewSearchQueryOrigin::DeterministicFallback
                } else {
                    ResourceIndexReviewSearchQueryOrigin::LegacyUnknown
                }
            },
        )
}

fn targeted_search_label(
    mechanical_input: &ResourceFactMechanicalInput,
    batches: &[ResourceStagedFactValuesBatchCheckpoint],
    item_id: &str,
) -> Option<String> {
    const PREFERRED_NAME_FIELDS: [&str; 4] = [
        "fact.official_original_names",
        "fact.translated_names",
        "fact.english_names",
        "fact.chinese_names",
    ];
    for field_id in PREFERRED_NAME_FIELDS {
        if let Some(label) = batches.iter().find_map(|batch| {
            let generated = batch.values.as_ref()?.generated_values.first()?;
            (generated.item_id.as_deref() == Some(item_id)
                && generated.value.field_id == field_id
                && generated.value.status == ResourceIndexFieldValueStatus::Known)
                .then(|| generated.value.values.first()?.as_str().map(str::to_owned))
                .flatten()
        }) {
            return Some(label);
        }
    }
    mechanical_input
        .items
        .iter()
        .find(|item| item.item_id == item_id)
        .map(|item| {
            item.candidate_names
                .first()
                .cloned()
                .unwrap_or_else(|| item.item_id.clone())
        })
}

fn targeted_search_authority_label(
    batches: &[ResourceStagedFactValuesBatchCheckpoint],
    item_id: &str,
    purpose: ResourceFactSearchPurpose,
    covered_field_ids: &[String],
) -> Option<String> {
    if purpose != ResourceFactSearchPurpose::IdentityAuthority
        || covered_field_ids == ["fact.creators"]
    {
        return None;
    }
    batches.iter().find_map(|batch| {
        let generated = batch.values.as_ref()?.generated_values.first()?;
        (generated.item_id.as_deref() == Some(item_id)
            && generated.value.field_id == "fact.creators"
            && generated.value.status == ResourceIndexFieldValueStatus::Known)
            .then(|| {
                generated
                    .value
                    .values
                    .iter()
                    .find_map(Value::as_str)
                    .filter(|value| strong_search_anchor(value))
                    .map(str::to_owned)
            })
            .flatten()
    })
}

fn targeted_search_resource_type_label(
    batches: &[ResourceStagedFactValuesBatchCheckpoint],
    item_id: &str,
) -> Option<String> {
    batches.iter().find_map(|batch| {
        let generated = batch.values.as_ref()?.generated_values.first()?;
        (generated.item_id.as_deref() == Some(item_id)
            && generated.value.field_id == "fact.resource_type"
            && generated.value.status == ResourceIndexFieldValueStatus::Known)
            .then(|| {
                generated
                    .value
                    .values
                    .iter()
                    .find_map(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .map(str::to_owned)
            })
            .flatten()
    })
}

fn creator_origin_search_suffix(resource_type_label: Option<&str>) -> &'static str {
    let normalized = resource_type_label
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if [
        "software",
        "application",
        "app",
        "program",
        "game",
        "软件",
        "应用",
        "程序",
        "游戏",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
    {
        "开发公司 哪国 开发者 作者"
    } else if [
        "book",
        "document",
        "publication",
        "ebook",
        "书",
        "文档",
        "出版",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
    {
        "作者 出版社 来源国家"
    } else if [
        "film",
        "movie",
        "television",
        "video",
        "影视",
        "电影",
        "电视",
        "视频",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
    {
        "制作公司 导演 来源国家"
    } else if [
        "music", "audio", "album", "song", "音乐", "音频", "专辑", "歌曲",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
    {
        "创作者 制作 发行 来源国家"
    } else {
        "创作者 制作方 出版发行 来源国家"
    }
}

fn targeted_search_query(
    label: &str,
    authority_label: Option<&str>,
    resource_type_label: Option<&str>,
    purpose: ResourceFactSearchPurpose,
    covered_field_ids: &[String],
) -> String {
    let suffix = match purpose {
        ResourceFactSearchPurpose::BroadIdentity => "官方 身份",
        ResourceFactSearchPurpose::IdentityAuthority if covered_field_ids == ["fact.creators"] => {
            "开发者 作者 开发商 出版社 发行商"
        }
        ResourceFactSearchPurpose::IdentityAuthority
            if covered_field_ids
                .iter()
                .any(|field_id| field_id == "fact.creators")
                && covered_field_ids
                    .iter()
                    .any(|field_id| field_id == "fact.origin_regions") =>
        {
            creator_origin_search_suffix(resource_type_label)
        }
        ResourceFactSearchPurpose::IdentityAuthority => {
            let mut terms = Vec::new();
            if covered_field_ids
                .iter()
                .any(|field_id| field_id == "fact.official_original_names")
            {
                terms.push("官方名称");
            }
            if covered_field_ids
                .iter()
                .any(|field_id| field_id == "fact.origin_regions")
            {
                terms.extend(["来源", "国家", "地区"]);
            }
            if covered_field_ids
                .iter()
                .any(|field_id| field_id == "fact.resource_type")
            {
                terms.push("资源类型");
            }
            if covered_field_ids
                .iter()
                .any(|field_id| field_id == "fact.series")
            {
                terms.push("所属系列");
            }
            if terms.is_empty() {
                terms.push("官方信息");
            }
            return quoted_search_query(
                label,
                &authority_label
                    .filter(|value| strong_search_anchor(value))
                    .map(|authority| format!("{authority} {}", terms.join(" ")))
                    .unwrap_or_else(|| terms.join(" ")),
            );
        }
        ResourceFactSearchPurpose::LocalizedNames
            if covered_field_ids == ["fact.translated_names"] =>
        {
            "official translated localized romanized title"
        }
        ResourceFactSearchPurpose::LocalizedNames
            if covered_field_ids == ["fact.chinese_names"] =>
        {
            "official Chinese title"
        }
        ResourceFactSearchPurpose::LocalizedNames
            if covered_field_ids == ["fact.english_names"] =>
        {
            "official English title"
        }
        ResourceFactSearchPurpose::LocalizedNames if covered_field_ids == ["fact.aliases"] => {
            "official alias abbreviation nickname"
        }
        ResourceFactSearchPurpose::LocalizedNames => "official localized title",
        ResourceFactSearchPurpose::EditionRelease => "official edition version release date",
        ResourceFactSearchPurpose::ContentLanguage => "official language",
        ResourceFactSearchPurpose::ClassificationDisambiguation => "official resource type",
    };
    quoted_search_query(label, suffix)
}

fn targeted_search_groups(
    mechanical_input: &ResourceFactMechanicalInput,
    batches: &[ResourceStagedFactValuesBatchCheckpoint],
) -> Result<Vec<(String, ResourceFactSearchPurpose, Vec<String>)>, ResourceStagedIndexRuntimeError>
{
    let mut unresolved = BTreeMap::<(String, ResourceFactSearchPurpose), BTreeSet<String>>::new();
    for batch in batches {
        if batch.frozen_for_review.is_some()
            || batch
                .prepared
                .request
                .step_id
                .contains("-fact-values-refinement-")
        {
            continue;
        }
        let Some(generated) = batch
            .values
            .as_ref()
            .and_then(|values| values.generated_values.first())
        else {
            continue;
        };
        if !fact_status_needs_targeted_search(generated.value.status) {
            continue;
        }
        let Some(item_id) = &generated.item_id else {
            continue;
        };
        unresolved
            .entry((
                item_id.clone(),
                resource_fact_search_purpose_for_field(&generated.value.field_id),
            ))
            .or_default()
            .insert(generated.value.field_id.clone());
    }
    let mut groups = Vec::new();
    for item in &mechanical_input.items {
        let item_id = &item.item_id;
        let mut item_groups = Vec::new();
        if let Some(field_ids) = unresolved.get(&(
            item_id.clone(),
            ResourceFactSearchPurpose::IdentityAuthority,
        )) {
            let creators_and_origin =
                field_ids.contains("fact.creators") && field_ids.contains("fact.origin_regions");
            if creators_and_origin {
                item_groups.push((
                    ResourceFactSearchPurpose::IdentityAuthority,
                    vec!["fact.creators".to_owned(), "fact.origin_regions".to_owned()],
                ));
            } else if field_ids.contains("fact.creators") {
                item_groups.push((
                    ResourceFactSearchPurpose::IdentityAuthority,
                    vec!["fact.creators".to_owned()],
                ));
            }
            let remaining = field_ids
                .iter()
                .filter(|field_id| {
                    field_id.as_str() != "fact.creators"
                        && (!creators_and_origin || field_id.as_str() != "fact.origin_regions")
                })
                .cloned()
                .collect::<Vec<_>>();
            if !remaining.is_empty() {
                item_groups.push((ResourceFactSearchPurpose::IdentityAuthority, remaining));
            }
        }
        for field_id in [
            "fact.translated_names",
            "fact.chinese_names",
            "fact.english_names",
        ] {
            if unresolved
                .get(&(item_id.clone(), ResourceFactSearchPurpose::LocalizedNames))
                .is_some_and(|field_ids| field_ids.contains(field_id))
            {
                item_groups.push((
                    ResourceFactSearchPurpose::LocalizedNames,
                    vec![field_id.to_owned()],
                ));
            }
        }
        if let Some(field_ids) =
            unresolved.get(&(item_id.clone(), ResourceFactSearchPurpose::EditionRelease))
        {
            item_groups.push((
                ResourceFactSearchPurpose::EditionRelease,
                field_ids.iter().cloned().collect(),
            ));
        }
        if unresolved
            .get(&(item_id.clone(), ResourceFactSearchPurpose::LocalizedNames))
            .is_some_and(|field_ids| field_ids.contains("fact.aliases"))
        {
            item_groups.push((
                ResourceFactSearchPurpose::LocalizedNames,
                vec!["fact.aliases".to_owned()],
            ));
        }
        for purpose in [
            ResourceFactSearchPurpose::ClassificationDisambiguation,
            ResourceFactSearchPurpose::ContentLanguage,
        ] {
            if let Some(field_ids) = unresolved.get(&(item_id.clone(), purpose)) {
                item_groups.push((purpose, field_ids.iter().cloned().collect()));
            }
        }
        if item_groups.len() > crate::fact_stage::RESOURCE_FACT_STAGE_MAX_TARGETED_SEARCHES_PER_ITEM
        {
            return Err(invalid_checkpoint());
        }
        for (purpose, field_ids) in item_groups {
            groups.push((item_id.clone(), purpose, field_ids));
        }
    }
    Ok(groups)
}

fn targeted_refinement_keys(
    batches: &[ResourceStagedFactValuesBatchCheckpoint],
    receipts: &[ResourceFactSearchCoverageReceipt],
) -> BTreeSet<ResourceIndexFactKey> {
    batches
        .iter()
        .filter(|batch| {
            batch.frozen_for_review.is_none()
                && !batch
                    .prepared
                    .request
                    .step_id
                    .contains("-fact-values-refinement-")
        })
        .filter_map(|batch| {
            let generated = batch.values.as_ref()?.generated_values.first()?;
            let target = ResourceFactTarget {
                scope: crate::fact_stage::ResourceFactTargetScope::Item,
                item_id: generated.item_id.clone(),
            };
            (fact_status_needs_targeted_search(generated.value.status)
                && generated.item_id.is_some()
                && receipts
                    .iter()
                    .any(|receipt| receipt.covers(&target, &generated.value.field_id)))
            .then(|| ResourceIndexFactKey {
                item_id: generated.item_id.clone(),
                field_id: generated.value.field_id.clone(),
            })
        })
        .collect()
}

fn fact_status_needs_targeted_search(status: ResourceIndexFieldValueStatus) -> bool {
    matches!(
        status,
        ResourceIndexFieldValueStatus::Unknown
            | ResourceIndexFieldValueStatus::Conflict
            | ResourceIndexFieldValueStatus::NeedsConfirmation
    )
}

fn migrate_llm_checkpoint_scheduling_controls(state: &mut ResourceStagedLlmCheckpoint) {
    state
        .original_request
        .migrate_legacy_external_scheduling_controls();
    if let Some(request) = &mut state.pending_request {
        request.migrate_legacy_external_scheduling_controls();
    }
}

fn effective_fact_value_assemblies(
    batches: &[ResourceStagedFactValuesBatchCheckpoint],
) -> Result<Vec<ResourceFactValuesAssembly>, ResourceStagedIndexRuntimeError> {
    let mut by_key = BTreeMap::<ResourceIndexFactKey, ResourceFactValuesAssembly>::new();
    for batch in batches {
        let values = batch.values.clone().ok_or_else(invalid_checkpoint)?;
        let generated = values
            .generated_values
            .first()
            .ok_or_else(invalid_checkpoint)?;
        if values.generated_values.len() != 1 {
            return Err(invalid_checkpoint());
        }
        by_key.insert(
            ResourceIndexFactKey {
                item_id: generated.item_id.clone(),
                field_id: generated.value.field_id.clone(),
            },
            values,
        );
    }
    Ok(by_key.into_values().collect())
}

fn field_applies_to_target(field: &ResourceFactFieldContract, target: &ResourceFactTarget) -> bool {
    matches!(
        (&field.scope, &target.scope),
        (
            ResourceFactFieldScope::Package,
            crate::fact_stage::ResourceFactTargetScope::Package
        ) | (
            ResourceFactFieldScope::Item,
            crate::fact_stage::ResourceFactTargetScope::Item
        ) | (ResourceFactFieldScope::PackageAndItem, _)
    )
}

fn validate_llm_checkpoint(
    state: &ResourceStagedLlmCheckpoint,
    expected_original: &LlmToolboxSubmitRequest,
    catalog: &ResourceIndexPromptCatalog,
) -> Result<(), ResourceStagedIndexRuntimeError> {
    if &state.original_request != expected_original
        || state.attempts.len() > usize::from(STAGED_MAX_REPAIR_ATTEMPTS) + 1
        || state
            .attempts
            .iter()
            .filter(|attempt| attempt.accepted)
            .count()
            > 1
        || state
            .attempts
            .windows(2)
            .any(|pair| pair[0].step_id == pair[1].step_id)
    {
        return Err(invalid_checkpoint());
    }
    let mut original_recompiled = expected_original.clone();
    let expected_original_prompt = compile_existing_request(
        &mut original_recompiled,
        catalog,
        &state.original_prompt.prompt_id,
        0,
    )?;
    if original_recompiled != *expected_original
        || state.original_prompt != expected_original_prompt
    {
        return Err(invalid_checkpoint());
    }

    let mut expected_request = expected_original.clone();
    let mut expected_prompt = expected_original_prompt;
    let mut terminal = false;
    for (index, attempt) in state.attempts.iter().enumerate() {
        let attempt_index = u8::try_from(index).map_err(|_| invalid_checkpoint())?;
        if terminal
            || attempt.step_id != expected_request.step_id
            || attempt.prompt != expected_prompt
            || attempt.prompt.attempt_index != attempt_index
            || attempt.completed_at_unix_ms == 0
            || attempt.accepted == attempt.diagnostic.is_some()
        {
            return Err(invalid_checkpoint());
        }
        if attempt.accepted {
            terminal = true;
            continue;
        }
        let next_attempt = attempt_index
            .checked_add(1)
            .ok_or_else(invalid_checkpoint)?;
        if next_attempt > STAGED_MAX_REPAIR_ATTEMPTS {
            terminal = true;
            continue;
        }
        let diagnostic = attempt.diagnostic.as_ref().ok_or_else(invalid_checkpoint)?;
        if diagnostic.field_paths.is_empty() {
            terminal = true;
            continue;
        }
        let (request, compiled) = build_catalog_retry_request(
            expected_original,
            catalog,
            &state.original_prompt.prompt_id,
            &attempt.output,
            diagnostic,
            next_attempt,
        )?;
        expected_request = request;
        expected_prompt = prompt_metadata(next_attempt, &compiled);
    }

    match (&state.pending_request, &state.pending_prompt) {
        (Some(request), Some(prompt)) if !terminal => {
            request
                .validate_external()
                .map_err(|_| invalid_checkpoint())?;
            if request != &expected_request || prompt != &expected_prompt {
                return Err(invalid_checkpoint());
            }
        }
        (None, None) if terminal => {}
        _ => return Err(invalid_checkpoint()),
    }
    if state.accepted_attempt().is_some() && state.pending_request.is_some() {
        return Err(invalid_checkpoint());
    }
    Ok(())
}

fn llm_checkpoint_owns_exact_request(
    state: &ResourceStagedLlmCheckpoint,
    catalog: &ResourceIndexPromptCatalog,
    candidate: &LlmToolboxSubmitRequest,
    allow_legacy_static_retry: bool,
) -> Result<bool, ResourceStagedIndexRuntimeError> {
    let mut expected_request = state.original_request.clone();
    if resource_index_request_matches_submission_variant(&expected_request, candidate)
        || allow_legacy_static_retry
            && resource_index_request_matches_legacy_submission_variant(
                &expected_request,
                candidate,
            )
    {
        return Ok(true);
    }
    for (index, attempt) in state.attempts.iter().enumerate() {
        if attempt.step_id != expected_request.step_id || attempt.accepted {
            return Ok(false);
        }
        let next_attempt = u8::try_from(index)
            .map_err(|_| invalid_checkpoint())?
            .checked_add(1)
            .ok_or_else(invalid_checkpoint)?;
        if next_attempt > STAGED_MAX_REPAIR_ATTEMPTS {
            return Ok(false);
        }
        let Some(diagnostic) = attempt.diagnostic.as_ref() else {
            return Ok(false);
        };
        if diagnostic.field_paths.is_empty() {
            return Ok(false);
        }
        expected_request = build_catalog_repair_request(
            &state.original_request,
            catalog,
            &attempt.output,
            diagnostic,
            next_attempt,
        )?
        .0;
        if resource_index_request_matches_submission_variant(&expected_request, candidate)
            || allow_legacy_static_retry
                && resource_index_request_matches_legacy_submission_variant(
                    &expected_request,
                    candidate,
                )
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn validate_frozen_for_review(
    state: &ResourceStagedLlmCheckpoint,
    frozen: Option<&ResourceStagedFrozenForReview>,
    expected_code: &str,
) -> Result<(), ResourceStagedIndexRuntimeError> {
    let frozen = frozen.ok_or_else(invalid_checkpoint)?;
    let final_attempt = state.attempts.last().ok_or_else(invalid_checkpoint)?;
    if state.pending_request.is_some()
        || state.pending_prompt.is_some()
        || state.accepted_attempt().is_some()
        || state.attempts.len() != usize::from(STAGED_MAX_REPAIR_ATTEMPTS) + 1
        || state
            .attempts
            .iter()
            .any(|attempt| attempt.accepted || attempt.diagnostic.is_none())
        || frozen.code != expected_code
        || frozen.step_id != final_attempt.step_id
        || frozen.frozen_at_unix_ms != final_attempt.completed_at_unix_ms
        || frozen.diagnostic != final_attempt.diagnostic
    {
        return Err(invalid_checkpoint());
    }
    Ok(())
}

fn assemble_snapshot(
    revision: u64,
    generation: u64,
    credential_revision: u64,
    source_fingerprint: &str,
    values: &ResourceStagedFactValuesCheckpoint,
    classifications: &[ResourceIndexClassificationFact],
    completed_at_unix_ms: u64,
) -> Result<ResourceIndexFactSnapshot, ResourceStagedIndexRuntimeError> {
    let snapshot = ResourceIndexFactSnapshot {
        schema_id: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
        revision,
        generation,
        credential_revision,
        source_fingerprint_sha256: source_fingerprint.to_owned(),
        item_ids: values.item_ids.clone(),
        required_facts: values.required_facts.clone(),
        script_values: values.script_values.clone(),
        generated_values: values.generated_values.clone(),
        human_overrides: Vec::new(),
        classifications: classifications.to_vec(),
        requires_review: true,
        captured_at_unix_ms: completed_at_unix_ms,
    };
    snapshot.validate().map_err(|_| invalid_checkpoint())?;
    Ok(snapshot)
}

fn accumulated_verified_prerequisites(
    batches: &[ResourceStagedFactValuesBatchCheckpoint],
) -> Result<ResourceFactVerifiedFacts, ResourceStagedIndexRuntimeError> {
    let mut by_target = BTreeMap::<
        (crate::fact_stage::ResourceFactTargetScope, Option<String>),
        BTreeMap<String, yichen_contracts::ResourceIndexFieldValue>,
    >::new();
    for batch in batches {
        let Some(values) = &batch.values else {
            continue;
        };
        for target in &values.verified_facts.targets {
            let fields = by_target
                .entry((target.scope.clone(), target.item_id.clone()))
                .or_default();
            for value in &target.fields {
                fields.insert(value.field_id.clone(), value.clone());
            }
        }
    }
    Ok(ResourceFactVerifiedFacts {
        schema_id: crate::fact_stage::RESOURCE_FACT_VALUES_SCHEMA_ID.to_owned(),
        schema_version: crate::fact_stage::RESOURCE_FACT_STAGE_SCHEMA_VERSION,
        targets: by_target
            .into_iter()
            .map(|((scope, item_id), fields)| ResourceFactVerifiedTarget {
                scope,
                item_id,
                fields: fields.into_values().collect(),
            })
            .collect(),
    })
}

fn fact_value_batch_completed_at(batch: &ResourceStagedFactValuesBatchCheckpoint) -> Option<u64> {
    batch
        .llm
        .accepted_attempt()
        .map(|attempt| attempt.completed_at_unix_ms)
        .or_else(|| {
            batch
                .frozen_for_review
                .as_ref()
                .map(|frozen| frozen.frozen_at_unix_ms)
        })
}

fn classification_batch_completed_at(
    batch: &ResourceStagedClassificationBatchCheckpoint,
) -> Option<u64> {
    batch
        .llm
        .accepted_attempt()
        .map(|attempt| attempt.completed_at_unix_ms)
        .or_else(|| {
            batch
                .frozen_for_review
                .as_ref()
                .map(|frozen| frozen.frozen_at_unix_ms)
        })
}

fn deterministic_query_plan_fallback(
    spec: &crate::fact_stage::ResourceFactValuesBatchSpec,
    input: &ResourceFactMechanicalInput,
) -> Result<ResourceFactQueryPlan, ResourceStagedIndexRuntimeError> {
    let [target] = spec.targets.as_slice() else {
        return Err(invalid_checkpoint());
    };
    let anchor = match target.scope {
        crate::fact_stage::ResourceFactTargetScope::Package => input
            .package_candidate_names
            .iter()
            .chain(
                input
                    .items
                    .iter()
                    .flat_map(|item| item.candidate_names.iter()),
            )
            .find(|candidate| strong_search_anchor(candidate))
            .or_else(|| input.package_candidate_names.first())
            .cloned()
            .ok_or_else(invalid_checkpoint)?,
        crate::fact_stage::ResourceFactTargetScope::Item => {
            let item_id = target.item_id.as_deref().ok_or_else(invalid_checkpoint)?;
            let item = input
                .items
                .iter()
                .find(|item| item.item_id == item_id)
                .ok_or_else(invalid_checkpoint)?;
            item.candidate_names
                .iter()
                .find(|candidate| strong_search_anchor(candidate))
                .or_else(|| item.candidate_names.first())
                .cloned()
                .ok_or_else(invalid_checkpoint)?
        }
    };
    let suffix = match target.scope {
        crate::fact_stage::ResourceFactTargetScope::Package => {
            "official collection identity creator origin type release"
        }
        crate::fact_stage::ResourceFactTargetScope::Item => {
            "official product identity creator origin type version release"
        }
    };
    let query = quoted_search_query(&anchor, suffix);
    Ok(ResourceFactQueryPlan {
        targets: vec![ResourceFactTargetQueries {
            scope: target.scope.clone(),
            item_id: target.item_id.clone(),
            queries: vec![query],
        }],
    })
}

fn quoted_search_query(anchor: &str, suffix: &str) -> String {
    let normalized_anchor = anchor
        .replace('"', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let reserved_chars = suffix.chars().count().saturating_add(3);
    let max_anchor_chars =
        crate::fact_stage::RESOURCE_FACT_STAGE_MAX_QUERY_CHARS.saturating_sub(reserved_chars);
    let bounded_anchor = normalized_anchor
        .chars()
        .take(max_anchor_chars)
        .collect::<String>();
    format!("\"{bounded_anchor}\" {suffix}")
}

fn normalized_search_anchor(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn strong_search_anchor(value: &str) -> bool {
    let normalized = normalized_search_anchor(value);
    let length = normalized.chars().count();
    let minimum_length = if value.is_ascii() { 4 } else { 2 };
    if length < minimum_length {
        return false;
    }
    !matches!(
        normalized.as_str(),
        "resource"
            | "resources"
            | "package"
            | "collection"
            | "software"
            | "game"
            | "video"
            | "audio"
            | "music"
            | "image"
            | "images"
            | "text"
            | "document"
            | "documents"
            | "artbook"
            | "合集"
            | "资源"
            | "文件"
            | "软件"
            | "游戏"
            | "视频"
            | "音频"
            | "图片"
            | "文本"
            | "画集"
    )
}

fn quoted_query_anchors(query: &str) -> Vec<String> {
    let mut anchors = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for character in query.chars() {
        if character == '"' {
            if quoted {
                let value = current.trim();
                if strong_search_anchor(value) {
                    anchors.push(normalized_search_anchor(value));
                }
                current.clear();
            }
            quoted = !quoted;
        } else if quoted {
            current.push(character);
        }
    }
    anchors
}

fn search_target_anchors(
    input: &ResourceFactMechanicalInput,
    search: &ResourceStagedSearchCheckpoint,
) -> Vec<String> {
    let mut anchors = quoted_query_anchors(&search.request.query);
    let candidates = match search.target.scope {
        crate::fact_stage::ResourceFactTargetScope::Package => input
            .package_candidate_names
            .iter()
            .chain(
                input
                    .items
                    .iter()
                    .flat_map(|item| item.candidate_names.iter()),
            )
            .collect::<Vec<_>>(),
        crate::fact_stage::ResourceFactTargetScope::Item => search
            .target
            .item_id
            .as_deref()
            .and_then(|item_id| input.items.iter().find(|item| item.item_id == item_id))
            .map(|item| item.candidate_names.iter().collect::<Vec<_>>())
            .unwrap_or_default(),
    };
    for candidate in candidates {
        if strong_search_anchor(candidate) {
            anchors.push(normalized_search_anchor(candidate));
        }
    }
    let mut observed = BTreeSet::new();
    anchors.retain(|anchor| observed.insert(anchor.clone()));
    anchors
}

const RESOURCE_STAGED_SEARCH_REJECTED_OFF_TOPIC_CODE: &str = "resource_search.off_topic";

/// Produces the immutable, bounded search audit for one completed Stage 1 fact
/// unit. Only the explicitly copied review fields leave the runtime checkpoint.
pub fn project_resource_staged_search_diagnostics(
    checkpoint: &ResourceStagedIndexCheckpoint,
    review_unit: &ResourceIndexFactReviewUnit,
    fact_snapshot: &ResourceIndexFactSnapshot,
) -> Result<ResourceIndexReviewSearchDiagnostics, ResourceStagedIndexRuntimeError> {
    checkpoint.validate()?;
    review_unit.validate().map_err(|_| invalid_checkpoint())?;
    fact_snapshot.validate().map_err(|_| invalid_checkpoint())?;
    if checkpoint.fact_snapshot.as_ref() != Some(fact_snapshot)
        || checkpoint.run_id != review_unit.origin_run_id
        || checkpoint.source_fingerprint != review_unit.source_fingerprint_sha256
        || checkpoint.source_fingerprint != fact_snapshot.source_fingerprint_sha256
        || checkpoint.fact_generation != review_unit.fact_generation
    {
        return Err(invalid_checkpoint());
    }

    let required_facts = fact_snapshot
        .required_facts
        .iter()
        .map(|key| (key.item_id.as_deref(), key.field_id.as_str()))
        .collect::<BTreeSet<_>>();
    for search in &checkpoint.searches {
        let completed_at_unix_ms = search
            .result
            .as_ref()
            .map(|result| result.retrieved_at_unix_ms)
            .or(search.exhausted_at_unix_ms)
            .ok_or_else(invalid_checkpoint)?;
        let target_item_id = match (&search.target.scope, &search.target.item_id) {
            (crate::fact_stage::ResourceFactTargetScope::Package, None) => None,
            (crate::fact_stage::ResourceFactTargetScope::Item, Some(item_id))
                if review_unit.item_ids.binary_search(item_id).is_ok() =>
            {
                Some(item_id.as_str())
            }
            _ => return Err(invalid_checkpoint()),
        };
        if completed_at_unix_ms > review_unit.completed_at_unix_ms
            || search
                .covered_field_ids
                .iter()
                .any(|field_id| !required_facts.contains(&(target_item_id, field_id.as_str())))
            || !matches!(
                (search.purpose, search.query_origin),
                (
                    ResourceFactSearchPurpose::BroadIdentity,
                    ResourceIndexReviewSearchQueryOrigin::ModelPlanned
                        | ResourceIndexReviewSearchQueryOrigin::DeterministicFallback
                        | ResourceIndexReviewSearchQueryOrigin::LegacyUnknown
                ) | (
                    ResourceFactSearchPurpose::IdentityAuthority
                        | ResourceFactSearchPurpose::LocalizedNames
                        | ResourceFactSearchPurpose::EditionRelease
                        | ResourceFactSearchPurpose::ContentLanguage
                        | ResourceFactSearchPurpose::ClassificationDisambiguation,
                    ResourceIndexReviewSearchQueryOrigin::TargetedFollowup
                        | ResourceIndexReviewSearchQueryOrigin::LegacyUnknown
                )
            )
        {
            return Err(invalid_checkpoint());
        }
    }

    let total_search_count =
        u32::try_from(checkpoint.searches.len()).map_err(|_| invalid_checkpoint())?;
    let mut searches = Vec::new();
    for (index, search) in checkpoint
        .searches
        .iter()
        .take(RESOURCE_INDEX_REVIEW_MAX_SEARCH_DIAGNOSTICS)
        .enumerate()
    {
        let diagnostic = project_staged_search_diagnostic(checkpoint, index, search)?;
        let mut candidate_searches = searches.clone();
        candidate_searches.push(diagnostic.clone());
        let retained = u32::try_from(candidate_searches.len()).map_err(|_| invalid_checkpoint())?;
        let candidate = ResourceIndexReviewSearchDiagnostics {
            origin_run_id: checkpoint.run_id.clone(),
            source_fingerprint_sha256: checkpoint.source_fingerprint.clone(),
            total_search_count,
            omitted_search_count: total_search_count
                .checked_sub(retained)
                .ok_or_else(invalid_checkpoint)?,
            searches: candidate_searches,
        };
        if serde_json::to_vec(&candidate)
            .map_err(|_| invalid_checkpoint())?
            .len()
            > RESOURCE_INDEX_REVIEW_MAX_SEARCH_DIAGNOSTICS_BYTES
        {
            break;
        }
        searches.push(diagnostic);
    }
    let retained = u32::try_from(searches.len()).map_err(|_| invalid_checkpoint())?;
    let diagnostics = ResourceIndexReviewSearchDiagnostics {
        origin_run_id: checkpoint.run_id.clone(),
        source_fingerprint_sha256: checkpoint.source_fingerprint.clone(),
        total_search_count,
        omitted_search_count: total_search_count
            .checked_sub(retained)
            .ok_or_else(invalid_checkpoint)?,
        searches,
    };
    diagnostics
        .validate_against(review_unit, fact_snapshot)
        .map_err(|_| invalid_checkpoint())?;
    Ok(diagnostics)
}

fn project_staged_search_diagnostic(
    checkpoint: &ResourceStagedIndexCheckpoint,
    search_index: usize,
    search: &ResourceStagedSearchCheckpoint,
) -> Result<ResourceIndexReviewSearchDiagnostic, ResourceStagedIndexRuntimeError> {
    let sequence = u32::try_from(search_index + 1).map_err(|_| invalid_checkpoint())?;
    let attempt_count = if search.result.is_some() {
        search
            .failure_count
            .checked_add(1)
            .ok_or_else(invalid_checkpoint)?
    } else {
        search.failure_count
    };
    let kind = if search.purpose == ResourceFactSearchPurpose::BroadIdentity {
        ResourceIndexReviewSearchKind::Broad
    } else {
        ResourceIndexReviewSearchKind::Targeted
    };
    let completed_at_unix_ms = search
        .result
        .as_ref()
        .map(|result| result.retrieved_at_unix_ms)
        .or(search.exhausted_at_unix_ms)
        .ok_or_else(invalid_checkpoint)?;
    let mut diagnostic = ResourceIndexReviewSearchDiagnostic {
        sequence,
        target_item_id: search.target.item_id.clone(),
        kind,
        query_origin: search.query_origin,
        covered_field_ids: search.covered_field_ids.clone(),
        query: search.request.query.clone(),
        provider: None,
        outcome: ResourceIndexReviewSearchOutcome::SearchFailed,
        relevance_mode: ResourceIndexReviewSearchRelevanceMode::Evaluated,
        attempt_count,
        last_error_code: search.last_error_code.clone(),
        completed_at_unix_ms,
        provider_truncated: false,
        raw_result_count: 0,
        evidence_accepted_result_count: 0,
        rejected_result_count: 0,
        omitted_result_summary_count: 0,
        result_summaries: Vec::new(),
    };
    if let Some(result) = &search.result {
        let filtered = filtered_search_result_at(checkpoint, search_index, result)?;
        let accepted_urls = filtered
            .results
            .iter()
            .map(|entry| entry.url.as_str())
            .collect::<BTreeSet<_>>();
        let raw_result_count =
            u32::try_from(result.results.len()).map_err(|_| invalid_checkpoint())?;
        let evidence_accepted_result_count =
            u32::try_from(accepted_urls.len()).map_err(|_| invalid_checkpoint())?;
        let rejected_result_count = raw_result_count
            .checked_sub(evidence_accepted_result_count)
            .ok_or_else(invalid_checkpoint)?;
        let result_summaries = result
            .results
            .iter()
            .take(RESOURCE_INDEX_REVIEW_MAX_SEARCH_RESULT_SUMMARIES_PER_SEARCH)
            .map(|entry| {
                let accepted = accepted_urls.contains(entry.url.as_str());
                ResourceIndexReviewSearchResultSummary {
                    rank: entry.rank,
                    title: entry.title.clone(),
                    url: entry.url.clone(),
                    snippet: entry.snippet.clone(),
                    disposition: if accepted {
                        ResourceIndexReviewSearchResultDisposition::EvidenceAccepted
                    } else {
                        ResourceIndexReviewSearchResultDisposition::Rejected
                    },
                    reason_code: (!accepted)
                        .then(|| RESOURCE_STAGED_SEARCH_REJECTED_OFF_TOPIC_CODE.to_owned()),
                }
            })
            .collect::<Vec<_>>();
        diagnostic.provider = Some(result.provider);
        diagnostic.outcome = if raw_result_count == 0 {
            ResourceIndexReviewSearchOutcome::NoResults
        } else if evidence_accepted_result_count == 0 {
            ResourceIndexReviewSearchOutcome::AllResultsRejected
        } else {
            ResourceIndexReviewSearchOutcome::EvidenceFound
        };
        diagnostic.completed_at_unix_ms = result.retrieved_at_unix_ms;
        diagnostic.provider_truncated = result.truncated;
        diagnostic.raw_result_count = raw_result_count;
        diagnostic.evidence_accepted_result_count = evidence_accepted_result_count;
        diagnostic.rejected_result_count = rejected_result_count;
        diagnostic.omitted_result_summary_count = raw_result_count
            .checked_sub(u32::try_from(result_summaries.len()).map_err(|_| invalid_checkpoint())?)
            .ok_or_else(invalid_checkpoint)?;
        diagnostic.result_summaries = result_summaries;
    }
    diagnostic.validate().map_err(|_| invalid_checkpoint())?;
    Ok(diagnostic)
}

fn filtered_search_result(
    input: &ResourceFactMechanicalInput,
    search: &ResourceStagedSearchCheckpoint,
    result: &LlmWebSearchResult,
    supplemental_anchors: &[String],
) -> Result<LlmWebSearchResult, ResourceStagedIndexRuntimeError> {
    if result.query != search.request.query {
        return Err(invalid_checkpoint());
    }
    let mut anchors = search_target_anchors(input, search);
    anchors.extend(supplemental_anchors.iter().cloned());
    let mut observed = BTreeSet::new();
    anchors.retain(|anchor| observed.insert(anchor.clone()));
    let mut filtered = result.clone();
    filtered.results = result
        .results
        .iter()
        .filter(|entry| {
            let searchable_text = normalized_search_anchor(&format!(
                "{} {} {}",
                entry.title,
                entry.snippet,
                normalized_result_host(&entry.url).unwrap_or_default()
            ));
            anchors
                .iter()
                .any(|anchor| searchable_text.contains(anchor))
        })
        .cloned()
        .enumerate()
        .map(|(index, mut entry)| {
            entry.rank = u32::try_from(index + 1).unwrap_or(u32::MAX);
            entry
        })
        .collect();
    filtered.validate().map_err(|_| invalid_checkpoint())?;
    Ok(filtered)
}

fn base_verified_search_anchors(
    checkpoint: &ResourceStagedIndexCheckpoint,
    search: &ResourceStagedSearchCheckpoint,
) -> Vec<String> {
    if search.purpose == ResourceFactSearchPurpose::BroadIdentity {
        return Vec::new();
    }
    let Some(item_id) = search.target.item_id.as_deref() else {
        return Vec::new();
    };
    let mut anchors = checkpoint
        .fact_value_batches
        .iter()
        .filter(|batch| {
            !batch
                .prepared
                .request
                .step_id
                .contains("-fact-values-refinement-")
        })
        .filter_map(|batch| batch.values.as_ref())
        .flat_map(|values| values.generated_values.iter())
        .filter(|generated| {
            generated.item_id.as_deref() == Some(item_id)
                && generated.value.status == ResourceIndexFieldValueStatus::Known
                && matches!(
                    generated.value.field_id.as_str(),
                    "fact.official_original_names"
                        | "fact.translated_names"
                        | "fact.chinese_names"
                        | "fact.english_names"
                        | "fact.creators"
                )
        })
        .flat_map(|generated| generated.value.values.iter())
        .filter_map(Value::as_str)
        .filter(|value| strong_search_anchor(value))
        .map(normalized_search_anchor)
        .collect::<Vec<_>>();
    let mut observed = BTreeSet::new();
    anchors.retain(|anchor| observed.insert(anchor.clone()));
    anchors
}

fn normalized_result_host(url: &str) -> Option<String> {
    let (_, remainder) = url.split_once("://")?;
    let authority = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = authority
        .split(':')
        .next()
        .unwrap_or_default()
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

fn filtered_search_result_at(
    checkpoint: &ResourceStagedIndexCheckpoint,
    search_index: usize,
    result: &LlmWebSearchResult,
) -> Result<LlmWebSearchResult, ResourceStagedIndexRuntimeError> {
    let search = checkpoint
        .searches
        .get(search_index)
        .ok_or_else(invalid_checkpoint)?;
    let supplemental_anchors = base_verified_search_anchors(checkpoint, search);
    filtered_search_result(
        &checkpoint.mechanical_input,
        search,
        result,
        &supplemental_anchors,
    )
}

fn search_coverage_receipt(
    checkpoint: &ResourceStagedIndexCheckpoint,
    search_index: usize,
    result: &LlmWebSearchResult,
) -> Result<ResourceFactSearchCoverageReceipt, ResourceStagedIndexRuntimeError> {
    let search = checkpoint
        .searches
        .get(search_index)
        .ok_or_else(invalid_checkpoint)?;
    let filtered = filtered_search_result_at(checkpoint, search_index, result)?;
    let receipt = ResourceFactSearchCoverageReceipt {
        receipt_id: format!("{}-coverage", search.step_id),
        target: ResourceFactTarget {
            scope: search.target.scope.clone(),
            item_id: search.target.item_id.clone(),
        },
        purpose: search.purpose,
        covered_field_ids: search.covered_field_ids.clone(),
        query: search.request.query.clone(),
        outcome: if filtered.results.is_empty() {
            ResourceFactSearchCoverageOutcome::NoSearchResults
        } else {
            ResourceFactSearchCoverageOutcome::EvidenceFound
        },
        result_count: u32::try_from(filtered.results.len()).map_err(|_| invalid_checkpoint())?,
        completed_at_unix_ms: result.retrieved_at_unix_ms,
    };
    receipt.validate().map_err(|_| invalid_checkpoint())?;
    Ok(receipt)
}

fn empty_evidence_bundle() -> ResourceFactEvidenceBundle {
    ResourceFactEvidenceBundle {
        schema_id: crate::fact_stage::RESOURCE_FACT_EVIDENCE_SCHEMA_ID.to_owned(),
        schema_version: crate::fact_stage::RESOURCE_FACT_STAGE_SCHEMA_VERSION,
        targets: Vec::new(),
    }
}

fn searchable_item_ids(
    gates: &[ResourceStagedIdentityGateBatchCheckpoint],
) -> Result<BTreeSet<String>, ResourceStagedIndexRuntimeError> {
    gates
        .iter()
        .filter_map(|batch| {
            batch
                .result
                .as_ref()
                .map(|result| (batch, result))
                .filter(|(_, result)| {
                    result.decision == ResourceFactIdentityGateDecision::Searchable
                })
        })
        .map(|(batch, result)| {
            if batch.item_id != result.item_id {
                Err(invalid_checkpoint())
            } else {
                Ok(batch.item_id.clone())
            }
        })
        .collect()
}

fn reviewed_item_ids(
    gates: &[ResourceStagedIdentityGateBatchCheckpoint],
) -> Result<BTreeSet<String>, ResourceStagedIndexRuntimeError> {
    gates
        .iter()
        .filter_map(|batch| {
            batch
                .result
                .as_ref()
                .map(|result| (batch, result))
                .filter(|(_, result)| result.decision == ResourceFactIdentityGateDecision::Review)
        })
        .map(|(batch, result)| {
            if batch.item_id != result.item_id {
                Err(invalid_checkpoint())
            } else {
                Ok(batch.item_id.clone())
            }
        })
        .collect()
}

fn model_fact_keys_after_identity_gates(
    mechanical_input: &ResourceFactMechanicalInput,
    fields: &[ResourceFactFieldContract],
    gates: &[ResourceStagedIdentityGateBatchCheckpoint],
) -> Result<BTreeSet<ResourceIndexFactKey>, ResourceStagedIndexRuntimeError> {
    let searchable = if gates.is_empty() {
        mechanical_input
            .items
            .iter()
            .map(|item| item.item_id.clone())
            .collect()
    } else {
        let searchable = searchable_item_ids(gates)?;
        let reviewed = reviewed_item_ids(gates)?;
        if searchable.len() + reviewed.len() != mechanical_input.items.len() {
            return Err(invalid_checkpoint());
        }
        searchable
    };
    let mut keys = BTreeSet::new();
    for field in fields {
        if matches!(
            field.scope,
            ResourceFactFieldScope::Package | ResourceFactFieldScope::PackageAndItem
        ) {
            keys.insert(ResourceIndexFactKey {
                item_id: None,
                field_id: field.field_id.clone(),
            });
        }
        if matches!(
            field.scope,
            ResourceFactFieldScope::Item | ResourceFactFieldScope::PackageAndItem
        ) {
            for item in &mechanical_input.items {
                if searchable.contains(&item.item_id) {
                    keys.insert(ResourceIndexFactKey {
                        item_id: Some(item.item_id.clone()),
                        field_id: field.field_id.clone(),
                    });
                }
            }
        }
    }
    Ok(keys)
}

fn searchable_mechanical_input(
    mechanical_input: &ResourceFactMechanicalInput,
    gates: &[ResourceStagedIdentityGateBatchCheckpoint],
) -> Result<ResourceFactMechanicalInput, ResourceStagedIndexRuntimeError> {
    if gates.is_empty() {
        return Ok(mechanical_input.clone());
    }
    let searchable = searchable_item_ids(gates)?;
    let mut filtered = mechanical_input.clone();
    filtered
        .items
        .retain(|item| searchable.contains(&item.item_id));
    Ok(filtered)
}

fn searchable_verified_facts(
    verified_facts: &ResourceFactVerifiedFacts,
    mechanical_input: &ResourceFactMechanicalInput,
) -> ResourceFactVerifiedFacts {
    let item_ids = mechanical_input
        .items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<BTreeSet<_>>();
    ResourceFactVerifiedFacts {
        schema_id: verified_facts.schema_id.clone(),
        schema_version: verified_facts.schema_version,
        targets: verified_facts
            .targets
            .iter()
            .filter(|target| {
                target.item_id.is_none()
                    || target
                        .item_id
                        .as_deref()
                        .is_some_and(|item_id| item_ids.contains(item_id))
            })
            .cloned()
            .collect(),
    }
}

fn identity_review_fact_values_assembly(
    run_id: &str,
    routes: &ResourceStagedIndexRouteSnapshot,
    mechanical_input: &ResourceFactMechanicalInput,
    fields: &[ResourceFactFieldContract],
    gates: &[ResourceStagedIdentityGateBatchCheckpoint],
    recorded_at_unix_ms: u64,
) -> Result<Option<ResourceFactValuesAssembly>, ResourceStagedIndexRuntimeError> {
    let reviewed = reviewed_item_ids(gates)?;
    if reviewed.is_empty() {
        return Ok(None);
    }
    let provenance = ResourceIndexFactProvenance {
        kind: ResourceIndexFactProvenanceKind::ModelGenerated,
        producer_id: "yichen.resource.fact_stage.identity_gate_review".to_owned(),
        run_id: Some(run_id.to_owned()),
        model_ref: Some(format!(
            "{}/{}@{}",
            routes.query_plan.channel_id,
            routes.query_plan.model_id,
            routes.query_plan.definition_fingerprint
        )),
        source_urls: Vec::new(),
        recorded_at_unix_ms,
    };
    let mut required_facts = Vec::new();
    let mut generated_values = Vec::new();
    let mut targets = Vec::new();
    for item in &mechanical_input.items {
        if !reviewed.contains(&item.item_id) {
            continue;
        }
        let mut target_fields = Vec::new();
        for field in fields {
            if !matches!(
                field.scope,
                ResourceFactFieldScope::Item | ResourceFactFieldScope::PackageAndItem
            ) {
                continue;
            }
            let value = ResourceIndexFieldValue {
                field_id: field.field_id.clone(),
                status: ResourceIndexFieldValueStatus::Unknown,
                values: Vec::new(),
                evidence_urls: Vec::new(),
            };
            value.validate().map_err(|_| invalid_checkpoint())?;
            required_facts.push(ResourceIndexFactKey {
                item_id: Some(item.item_id.clone()),
                field_id: field.field_id.clone(),
            });
            generated_values.push(ResourceIndexGeneratedFactValue {
                item_id: Some(item.item_id.clone()),
                value: value.clone(),
                provenance: provenance.clone(),
            });
            target_fields.push(value);
        }
        if !target_fields.is_empty() {
            targets.push(ResourceFactVerifiedTarget {
                scope: crate::fact_stage::ResourceFactTargetScope::Item,
                item_id: Some(item.item_id.clone()),
                fields: target_fields,
            });
        }
    }
    provenance.validate().map_err(|_| invalid_checkpoint())?;
    if generated_values.is_empty() {
        return Ok(None);
    }
    Ok(Some(ResourceFactValuesAssembly {
        item_ids: mechanical_item_ids(mechanical_input),
        required_facts,
        script_values: Vec::new(),
        generated_values,
        verified_facts: ResourceFactVerifiedFacts {
            schema_id: crate::fact_stage::RESOURCE_FACT_VALUES_SCHEMA_ID.to_owned(),
            schema_version: crate::fact_stage::RESOURCE_FACT_STAGE_SCHEMA_VERSION,
            targets,
        },
    }))
}

fn identity_review_classifications(
    run_id: &str,
    routes: &ResourceStagedIndexRouteSnapshot,
    mechanical_input: &ResourceFactMechanicalInput,
    gates: &[ResourceStagedIdentityGateBatchCheckpoint],
    recorded_at_unix_ms: u64,
) -> Result<Vec<ResourceIndexClassificationFact>, ResourceStagedIndexRuntimeError> {
    let reviewed = reviewed_item_ids(gates)?;
    mechanical_input
        .items
        .iter()
        .filter(|item| reviewed.contains(&item.item_id))
        .map(|item| {
            let fact = ResourceIndexClassificationFact {
                item_id: item.item_id.clone(),
                generated: ResourceIndexClassificationValue {
                    status: ResourceIndexFieldValueStatus::NeedsConfirmation,
                    classification_id: None,
                    confidence_basis_points: None,
                    rationale: Some(
                        "Identity search gate requires human review before factual classification."
                            .to_owned(),
                    ),
                    provenance: ResourceIndexFactProvenance {
                        kind: ResourceIndexFactProvenanceKind::ModelGenerated,
                        producer_id: "yichen.resource.fact_stage.identity_gate_review".to_owned(),
                        run_id: Some(run_id.to_owned()),
                        model_ref: Some(format!(
                            "{}/{}@{}",
                            routes.query_plan.channel_id,
                            routes.query_plan.model_id,
                            routes.query_plan.definition_fingerprint
                        )),
                        source_urls: Vec::new(),
                        recorded_at_unix_ms,
                    },
                },
                human_override: None,
            };
            fact.validate().map_err(|_| invalid_checkpoint())?;
            Ok(fact)
        })
        .collect()
}

fn frozen_fact_values_assembly(
    run_id: &str,
    routes: &ResourceStagedIndexRouteSnapshot,
    mechanical_input: &ResourceFactMechanicalInput,
    prepared: &ResourceFactPreparedValuesBatch,
    frozen_at_unix_ms: u64,
) -> Result<ResourceFactValuesAssembly, ResourceStagedIndexRuntimeError> {
    let [target] = prepared.spec.targets.as_slice() else {
        return Err(invalid_checkpoint());
    };
    let [field_id] = prepared.spec.field_ids.as_slice() else {
        return Err(invalid_checkpoint());
    };
    let value = ResourceIndexFieldValue {
        field_id: field_id.clone(),
        status: ResourceIndexFieldValueStatus::Unknown,
        values: Vec::new(),
        evidence_urls: Vec::new(),
    };
    let provenance = ResourceIndexFactProvenance {
        kind: ResourceIndexFactProvenanceKind::ModelGenerated,
        producer_id: "yichen.resource.fact_stage.frozen_for_review".to_owned(),
        run_id: Some(run_id.to_owned()),
        model_ref: Some(format!(
            "{}/{}@{}",
            routes.fact_values.channel_id,
            routes.fact_values.model_id,
            routes.fact_values.definition_fingerprint
        )),
        source_urls: Vec::new(),
        recorded_at_unix_ms: frozen_at_unix_ms,
    };
    value
        .validate()
        .and_then(|_| provenance.validate())
        .map_err(|_| invalid_checkpoint())?;
    Ok(ResourceFactValuesAssembly {
        item_ids: mechanical_item_ids(mechanical_input),
        required_facts: vec![ResourceIndexFactKey {
            item_id: target.item_id.clone(),
            field_id: field_id.clone(),
        }],
        script_values: Vec::new(),
        generated_values: vec![ResourceIndexGeneratedFactValue {
            item_id: target.item_id.clone(),
            value: value.clone(),
            provenance,
        }],
        verified_facts: ResourceFactVerifiedFacts {
            schema_id: crate::fact_stage::RESOURCE_FACT_VALUES_SCHEMA_ID.to_owned(),
            schema_version: crate::fact_stage::RESOURCE_FACT_STAGE_SCHEMA_VERSION,
            targets: vec![ResourceFactVerifiedTarget {
                scope: target.scope.clone(),
                item_id: target.item_id.clone(),
                fields: vec![value],
            }],
        },
    })
}

fn frozen_classification_values(
    run_id: &str,
    routes: &ResourceStagedIndexRouteSnapshot,
    prepared: &ResourceFactPreparedClassificationBatch,
    frozen_at_unix_ms: u64,
) -> Result<Vec<ResourceIndexClassificationFact>, ResourceStagedIndexRuntimeError> {
    let [item_id] = prepared.spec.item_ids.as_slice() else {
        return Err(invalid_checkpoint());
    };
    let fact = ResourceIndexClassificationFact {
        item_id: item_id.clone(),
        generated: ResourceIndexClassificationValue {
            status: ResourceIndexFieldValueStatus::Unknown,
            classification_id: None,
            confidence_basis_points: None,
            rationale: Some(
                "Automatic classification exhausted its bounded attempts; review is required."
                    .to_owned(),
            ),
            provenance: ResourceIndexFactProvenance {
                kind: ResourceIndexFactProvenanceKind::ModelGenerated,
                producer_id: "yichen.resource.fact_stage.classifier.frozen_for_review".to_owned(),
                run_id: Some(run_id.to_owned()),
                model_ref: Some(format!(
                    "{}/{}@{}",
                    routes.classification.channel_id,
                    routes.classification.model_id,
                    routes.classification.definition_fingerprint
                )),
                source_urls: Vec::new(),
                recorded_at_unix_ms: frozen_at_unix_ms,
            },
        },
        human_override: None,
    };
    fact.validate().map_err(|_| invalid_checkpoint())?;
    Ok(vec![fact])
}

fn assemble_facts_receipt(
    run_id: &str,
    attempt_generation: u32,
    snapshot: &ResourceIndexFactSnapshot,
    status: ResourceIndexStageReceiptStatus,
) -> Result<ResourceIndexFactsReceipt, ResourceStagedIndexRuntimeError> {
    let receipt = ResourceIndexFactsReceipt {
        receipt_id: step_id(attempt_generation, "facts-receipt"),
        run_id: run_id.to_owned(),
        status,
        fact_snapshot_revision: snapshot.revision,
        fact_snapshot_sha256: snapshot
            .canonical_sha256()
            .map_err(|_| invalid_checkpoint())?,
        completed_at_unix_ms: snapshot.captured_at_unix_ms,
    };
    receipt.validate().map_err(|_| invalid_checkpoint())?;
    Ok(receipt)
}

fn fact_commit_token(
    snapshot: &ResourceIndexFactSnapshot,
    receipt: &ResourceIndexFactsReceipt,
) -> Result<String, ResourceStagedIndexRuntimeError> {
    let bytes = serde_json::to_vec(&(snapshot, receipt)).map_err(|_| invalid_checkpoint())?;
    Ok(crate::sha256_hex(&bytes))
}

fn classification_launch_token(
    snapshot: &ResourceIndexFactSnapshot,
    receipt: &ResourceIndexFactsReceipt,
    launches: &[ResourceStagedPipelineLaunch],
) -> Result<String, ResourceStagedIndexRuntimeError> {
    let bytes = serde_json::to_vec(&(
        snapshot
            .canonical_sha256()
            .map_err(|_| invalid_checkpoint())?,
        receipt,
        launches,
    ))
    .map_err(|_| invalid_checkpoint())?;
    Ok(crate::sha256_hex(&bytes))
}

fn generation_context(
    run_id: &str,
    route: &LlmToolboxRoute,
    recorded_at_unix_ms: u64,
) -> ResourceFactGenerationContext {
    ResourceFactGenerationContext {
        run_id: run_id.to_owned(),
        model_ref: format!(
            "{}/{}@{}",
            route.channel_id, route.model_id, route.definition_fingerprint
        ),
        recorded_at_unix_ms,
    }
}

fn submit_action(
    state_revision: u64,
    state: &ResourceStagedLlmCheckpoint,
) -> Result<ResourceStagedIndexAction, ResourceStagedIndexRuntimeError> {
    let request = state
        .pending_request
        .as_ref()
        .ok_or_else(invalid_checkpoint)?;
    let prompt = state
        .pending_prompt
        .as_ref()
        .ok_or_else(invalid_checkpoint)?;
    Ok(ResourceStagedIndexAction::SubmitLlm {
        expected_state_revision: state_revision,
        step_id: request.step_id.clone(),
        request: request.clone(),
        prompt: prompt.clone(),
        execution_timeout_ms: prompt.execution_timeout_ms,
    })
}

fn accepted_attempt(
    step_id: &str,
    output: Value,
    completed_at_unix_ms: u64,
    prompt: ResourceStagedPromptMetadata,
) -> ResourceStagedLlmAttempt {
    ResourceStagedLlmAttempt {
        step_id: step_id.to_owned(),
        output,
        completed_at_unix_ms,
        accepted: true,
        diagnostic: None,
        prompt,
    }
}

fn rejected_attempt(
    step_id: &str,
    output: Value,
    completed_at_unix_ms: u64,
    error: &ResourceFactStageIoError,
    prompt: ResourceStagedPromptMetadata,
) -> ResourceStagedLlmAttempt {
    ResourceStagedLlmAttempt {
        step_id: step_id.to_owned(),
        output,
        completed_at_unix_ms,
        accepted: false,
        diagnostic: Some(error.into()),
        prompt,
    }
}

fn frozen_route(route: &LlmToolboxRoute) -> ResourceStagedFrozenRoute {
    ResourceStagedFrozenRoute {
        binding: ResourceStagedModelBinding {
            kind: ResourceStagedModelBindingKind::Explicit,
            channel_id: route.channel_id.clone(),
            model_id: route.model_id.clone(),
        },
        route: route.clone(),
        operation: LlmToolboxOperation::Chat,
        required_capabilities: Vec::new(),
    }
}

fn mechanical_item_ids(input: &ResourceFactMechanicalInput) -> Vec<String> {
    input
        .items
        .iter()
        .map(|item| item.item_id.clone())
        .collect()
}

fn step_id(attempt_generation: u32, suffix: &str) -> String {
    format!("attempt-{attempt_generation}-staged-{suffix}")
}

fn repair_suffix(step_id: &str) -> Option<u8> {
    step_id
        .rsplit_once("-repair-")
        .and_then(|(_, suffix)| suffix.parse::<u8>().ok())
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_bounded_text(value: &str, maximum_chars: usize) -> bool {
    value.trim() == value
        && !value.is_empty()
        && value.chars().count() <= maximum_chars
        && !value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fact_stage::{
        ResourceFactMechanicalItemInput, builtin_resource_fact_field_contracts,
    };
    use serde_json::json;
    use yichen_contracts::{
        LlmWebSearchBackend, LlmWebSearchEntry, LlmWebSearchProvider, ResourceBoundaryKind,
        ResourceIndexFactReviewUnitStatus, ResourceManagerFactCompleteness,
        ResourceManagerItemScriptFacts, ResourceManagerPackageScriptFacts,
        ResourceManagerSourceRef, previous_resource_index_prompt_catalog,
    };

    const TEST_TIME: u64 = 1_784_800_000_000;

    fn route(channel: &str, model: &str, fingerprint: char) -> LlmToolboxRoute {
        LlmToolboxRoute {
            channel_id: channel.to_owned(),
            model_id: model.to_owned(),
            definition_fingerprint: fingerprint.to_string().repeat(64),
        }
    }

    fn routes() -> ResourceStagedIndexRouteSnapshot {
        ResourceStagedIndexRouteSnapshot {
            query_plan: route("openai", "ark-code-latest", 'a'),
            fact_values: route("openai", "ark-code-latest", 'a'),
            classification: route("yichen_local", "qwen3_5_2b_q8_0", 'b'),
        }
    }

    fn package_facts() -> ResourceManagerPackageScriptFacts {
        ResourceManagerPackageScriptFacts {
            boundary_kind: ResourceBoundaryKind::Directory,
            primary_entry_ref: ".".to_owned(),
            folder_modified_at_unix_ms: Some(TEST_TIME),
            indexed_folder_modified_at_unix_ms: None,
            total_size_bytes: Some(1_024),
            observed_at_unix_ms: TEST_TIME,
            extractor_id: "yichen.resource.metadata".to_owned(),
            extractor_version: "1".to_owned(),
            completeness: ResourceManagerFactCompleteness::Complete,
        }
    }

    fn mechanical(
        package_name: &str,
        item_id: &str,
        candidate_name: &str,
        source_ref: &str,
        format: &str,
    ) -> ResourceFactMechanicalInput {
        ResourceFactMechanicalInput {
            package_candidate_names: vec![package_name.to_owned()],
            package_script_facts: package_facts(),
            package_reference_context: Vec::new(),
            items: vec![ResourceFactMechanicalItemInput {
                item_id: item_id.to_owned(),
                candidate_names: vec![candidate_name.to_owned()],
                item_instruction: String::new(),
                direct_child_name_sample: Vec::new(),
                direct_child_total_count: None,
                source_refs: vec![ResourceManagerSourceRef {
                    relative_ref: source_ref.to_owned(),
                    role: "primary".to_owned(),
                }],
                script_facts: ResourceManagerItemScriptFacts {
                    total_size_bytes: 1_024,
                    modified_at_unix_ms: Some(TEST_TIME),
                    inspected_at_unix_ms: TEST_TIME,
                    detected_formats: vec![format.to_owned()],
                    facets: Vec::new(),
                    completeness: ResourceManagerFactCompleteness::Complete,
                    lightweight_technical: None,
                },
            }],
        }
    }

    fn classification_options() -> Vec<ResourceFactClassificationOption> {
        vec![
            ResourceFactClassificationOption {
                classification_id: "animation".to_owned(),
                display_name: "Animation".to_owned(),
                explanation: "Animated film or series.".to_owned(),
            },
            ResourceFactClassificationOption {
                classification_id: "audio_music".to_owned(),
                display_name: "Audio and music".to_owned(),
                explanation: "Music, recording, or soundtrack.".to_owned(),
            },
            ResourceFactClassificationOption {
                classification_id: "software_game".to_owned(),
                display_name: "Software and game".to_owned(),
                explanation: "Software, utility, or video game.".to_owned(),
            },
        ]
    }

    fn pipeline_bindings() -> Vec<ResourceStagedClassificationPipelineBinding> {
        classification_options()
            .into_iter()
            .enumerate()
            .map(
                |(index, option)| ResourceStagedClassificationPipelineBinding {
                    classification_id: option.classification_id.clone(),
                    pipeline_id: format!("resource.index_pipeline.{}", option.classification_id),
                    pipeline_version: 1,
                    plan_hash: format!("{:x}", index + 1).repeat(64),
                },
            )
            .collect()
    }

    fn start(
        run_id: &str,
        mode: ResourceIndexStageExecutionMode,
        mechanical_input: ResourceFactMechanicalInput,
    ) -> ResourceStagedIndexStart {
        ResourceStagedIndexStart {
            run_id: run_id.to_owned(),
            attempt_generation: 1,
            execution_mode: mode,
            source_fingerprint: "f".repeat(64),
            credential_revision: 7,
            fact_snapshot_revision: 3,
            fact_generation: 2,
            mechanical_input,
            field_contracts: builtin_resource_fact_field_contracts(),
            classification_options: classification_options(),
            classification_pipeline_bindings: pipeline_bindings(),
            prompt_catalog: previous_resource_index_prompt_catalog(),
            operator_prompt: String::new(),
            max_output_tokens: 8_192,
            routes: routes(),
        }
    }

    #[test]
    fn empty_review_boundary_completes_without_paid_fact_work() {
        let mechanical_input = ResourceFactMechanicalInput {
            package_candidate_names: vec!["Review-only package".to_owned()],
            package_script_facts: package_facts(),
            package_reference_context: Vec::new(),
            items: Vec::new(),
        };
        let checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-empty-review-boundary",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical_input,
        ))
        .expect("empty reviewed boundary is a valid Stage 1 checkpoint");

        let budget = checkpoint.frozen_budget().expect("empty-work budget");
        assert_eq!(budget.query_plan_batches, 0);
        assert_eq!(budget.fact_value_batches, 0);
        assert_eq!(budget.classification_batches, 0);
        assert_eq!(budget.max_model_submissions, 0);
        assert!(matches!(
            checkpoint.next_action().expect("review-only commit"),
            ResourceStagedIndexAction::CommitFacts { .. }
        ));
        assert!(
            checkpoint
                .fact_snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.item_ids.is_empty())
        );

        let encoded = checkpoint.encode().expect("durable empty checkpoint");
        assert_eq!(
            ResourceStagedIndexCheckpoint::decode(&encoded).expect("recover empty checkpoint"),
            checkpoint
        );
    }

    #[test]
    fn legacy_frozen_checkpoint_drops_caller_timeout_before_resume() {
        let checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-legacy-timeout-resume",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("current checkpoint");
        let mut encoded = checkpoint.encode().expect("encoded checkpoint");
        for pointer in [
            "/identity_gate_batches/0/llm/original_request/parameters",
            "/identity_gate_batches/0/llm/pending_request/parameters",
        ] {
            encoded
                .pointer_mut(pointer)
                .and_then(Value::as_object_mut)
                .expect("legacy request parameters")
                .insert("timeout_ms".to_owned(), json!(1_200_000));
        }

        let recovered = ResourceStagedIndexCheckpoint::decode(&encoded)
            .expect("legacy checkpoint is migrated at the durable read boundary");
        let ResourceStagedIndexAction::SubmitLlm { request, .. } = recovered
            .next_action()
            .expect("recovered request remains executable")
        else {
            panic!("legacy checkpoint must resume its pending model request");
        };
        assert!(request.parameters.get("timeout_ms").is_none());
        request
            .validate_external()
            .expect("recovered request uses the current public boundary");
    }

    fn model_output(payload: Value) -> Value {
        json!({"data": {"text": payload.to_string()}})
    }

    fn query_plan_output(checkpoint: &ResourceStagedIndexCheckpoint) -> Value {
        if checkpoint
            .identity_gate_batches
            .iter()
            .any(|batch| batch.llm.pending_request.is_some())
        {
            return model_output(json!({
                "decision": "searchable",
                "reason": "The package and item names identify one distinguishable entity.",
            }));
        }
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
            .map(|target| {
                let label = target
                    .item_id
                    .as_ref()
                    .and_then(|item_id| {
                        checkpoint
                            .mechanical_input
                            .items
                            .iter()
                            .find(|item| &item.item_id == item_id)
                    })
                    .and_then(|item| item.candidate_names.first())
                    .or_else(|| checkpoint.mechanical_input.package_candidate_names.first())
                    .expect("target candidate name");
                json!({
                    "scope": target.scope,
                    "item_id": target.item_id,
                    "queries": [format!("{label} exact identity")],
                })
            })
            .collect::<Vec<_>>();
        model_output(json!({
            "schema_id": crate::fact_stage::RESOURCE_FACT_QUERY_PLAN_SCHEMA_ID,
            "schema_version": crate::fact_stage::RESOURCE_FACT_STAGE_SCHEMA_VERSION,
            "targets": targets,
        }))
    }

    fn invalid_query_plan_output(checkpoint: &ResourceStagedIndexCheckpoint) -> Value {
        if checkpoint
            .identity_gate_batches
            .iter()
            .any(|batch| batch.llm.pending_request.is_some())
        {
            return model_output(json!({}));
        }
        let mut payload = query_plan_output(checkpoint);
        let text = payload
            .pointer_mut("/data/text")
            .and_then(|value| value.as_str())
            .expect("text");
        let mut decoded = serde_json::from_str::<Value>(text).expect("JSON");
        decoded["targets"].as_array_mut().expect("targets").pop();
        payload["data"]["text"] = Value::String(decoded.to_string());
        payload
    }

    fn anchorless_query_plan_output(checkpoint: &ResourceStagedIndexCheckpoint) -> Value {
        let mut payload = query_plan_output(checkpoint);
        let text = payload
            .pointer("/data/text")
            .and_then(Value::as_str)
            .expect("text");
        let mut decoded = serde_json::from_str::<Value>(text).expect("JSON");
        decoded["targets"][0]["queries"] =
            json!(["official software identity creator origin type"]);
        payload["data"]["text"] = Value::String(decoded.to_string());
        payload
    }

    fn search_result(query: &str, ordinal: usize) -> LlmWebSearchResult {
        LlmWebSearchResult {
            schema_version: "1.0".to_owned(),
            backend: LlmWebSearchBackend::LocalNoApi,
            provider: LlmWebSearchProvider::So360Html,
            query: query.to_owned(),
            results: vec![LlmWebSearchEntry {
                rank: 1,
                title: format!("{query} authoritative result {ordinal}"),
                url: format!("https://example.com/resource/{ordinal}"),
                snippet: "CPU-Z CPUZ United States software CPUID 2.16 English Test value; published 2026-07-23."
                    .to_owned(),
                published_at: None,
            }],
            retrieved_at_unix_ms: TEST_TIME + ordinal as u64,
            truncated: false,
        }
    }

    fn fact_values_output(checkpoint: &ResourceStagedIndexCheckpoint) -> Value {
        let batch = checkpoint
            .fact_value_batches
            .iter()
            .find(|batch| batch.llm.pending_request.is_some())
            .expect("pending fact-value batch");
        let mut targets = Vec::new();
        for target in &batch.prepared.spec.targets {
            let evidence_url = checkpoint
                .searches
                .iter()
                .find(|search| {
                    search.target.scope == target.scope && search.target.item_id == target.item_id
                })
                .and_then(|search| search.result.as_ref())
                .and_then(|result| result.results.first())
                .map(|entry| entry.url.clone())
                .expect("target evidence");
            let fields = batch
                .prepared
                .spec
                .field_ids
                .iter()
                .map(|field_id| {
                    let value = match field_id.as_str() {
                        "fact.origin_regions" => json!("United States"),
                        "fact.official_original_names"
                        | "fact.chinese_names"
                        | "fact.english_names" => json!("CPU-Z"),
                        "fact.aliases" => json!("CPUZ"),
                        "fact.resource_type" => json!("software"),
                        "fact.creators" => json!("CPUID"),
                        "fact.series" => json!("CPU-Z"),
                        "fact.edition_identifiers" => json!("2.16"),
                        "fact.release_date" => json!("2026-07-23"),
                        "fact.languages" => json!("English"),
                        _ => json!("Test value"),
                    };
                    json!({
                        "field_id": field_id,
                        "status": "known",
                        "values": [value],
                        "evidence_urls": [evidence_url.clone()],
                    })
                })
                .collect::<Vec<_>>();
            targets.push(json!({
                "scope": target.scope,
                "item_id": target.item_id,
                "fields": fields,
            }));
        }
        model_output(json!({
            "schema_id": crate::fact_stage::RESOURCE_FACT_VALUES_SCHEMA_ID,
            "schema_version": crate::fact_stage::RESOURCE_FACT_STAGE_SCHEMA_VERSION,
            "targets": targets,
        }))
    }

    fn invalid_fact_values_output(checkpoint: &ResourceStagedIndexCheckpoint) -> Value {
        let mut payload = fact_values_output(checkpoint);
        let text = payload
            .pointer_mut("/data/text")
            .and_then(|value| value.as_str())
            .expect("text");
        let mut decoded = serde_json::from_str::<Value>(text).expect("JSON");
        decoded["targets"][0]["fields"]
            .as_array_mut()
            .expect("fields")
            .pop();
        payload["data"]["text"] = Value::String(decoded.to_string());
        payload
    }

    fn fact_values_output_with_statuses(
        checkpoint: &ResourceStagedIndexCheckpoint,
        statuses: &[(&str, &str)],
    ) -> Value {
        let mut payload = fact_values_output(checkpoint);
        let text = payload
            .pointer("/data/text")
            .and_then(Value::as_str)
            .expect("text");
        let mut decoded = serde_json::from_str::<Value>(text).expect("JSON");
        for target in decoded["targets"].as_array_mut().expect("targets") {
            for field in target["fields"].as_array_mut().expect("fields") {
                let field_id = field["field_id"].as_str().expect("field id");
                let Some((_, status)) = statuses
                    .iter()
                    .find(|(candidate, _)| *candidate == field_id)
                else {
                    continue;
                };
                field["status"] = Value::String((*status).to_owned());
                field["values"] = json!([]);
                if matches!(*status, "unknown" | "not_available") {
                    field["evidence_urls"] = json!([]);
                }
            }
        }
        payload["data"]["text"] = Value::String(decoded.to_string());
        payload
    }

    fn unknown_fact_values_output_without_search_evidence(
        checkpoint: &ResourceStagedIndexCheckpoint,
    ) -> Value {
        let batch = checkpoint
            .fact_value_batches
            .iter()
            .find(|batch| batch.llm.pending_request.is_some())
            .expect("pending fact-value batch");
        let targets = batch
            .prepared
            .spec
            .targets
            .iter()
            .map(|target| {
                let fields = batch
                    .prepared
                    .spec
                    .field_ids
                    .iter()
                    .map(|field_id| {
                        json!({
                            "field_id": field_id,
                            "status": "unknown",
                            "values": [],
                            "evidence_urls": [],
                        })
                    })
                    .collect::<Vec<_>>();
                json!({
                    "scope": target.scope,
                    "item_id": target.item_id,
                    "fields": fields,
                })
            })
            .collect::<Vec<_>>();
        model_output(json!({
            "schema_id": crate::fact_stage::RESOURCE_FACT_VALUES_SCHEMA_ID,
            "schema_version": crate::fact_stage::RESOURCE_FACT_STAGE_SCHEMA_VERSION,
            "targets": targets,
        }))
    }

    fn complete_fact_value_batches(
        checkpoint: &mut ResourceStagedIndexCheckpoint,
        completed_at_unix_ms: u64,
    ) {
        let mut offset = 0_u64;
        while checkpoint.fact_values.is_none() {
            assert!(
                offset < 256,
                "fact-value test driver did not converge: {:?}",
                checkpoint.next_action()
            );
            let (revision, step) = take_submit(checkpoint);
            let output = fact_values_output(checkpoint);
            checkpoint
                .apply_llm_output(revision, &step, output, completed_at_unix_ms + offset)
                .expect("fact values");
            offset += 1;
        }
    }

    fn complete_base_fact_value_batches_with_statuses(
        checkpoint: &mut ResourceStagedIndexCheckpoint,
        completed_at_unix_ms: u64,
        statuses: &[(&str, &str)],
    ) {
        let mut offset = 0_u64;
        while checkpoint.fact_value_batches.iter().any(|batch| {
            !batch
                .prepared
                .request
                .step_id
                .contains("-fact-values-refinement-")
                && batch.values.is_none()
        }) {
            let (revision, step) = take_submit(checkpoint);
            let output = fact_values_output_with_statuses(checkpoint, statuses);
            checkpoint
                .apply_llm_output(revision, &step, output, completed_at_unix_ms + offset)
                .expect("base fact values");
            offset += 1;
        }
    }

    fn classification_output(
        checkpoint: &ResourceStagedIndexCheckpoint,
        classification_id: &str,
    ) -> Value {
        let batch = checkpoint
            .classification_batches
            .iter()
            .find(|batch| batch.llm.pending_request.is_some())
            .expect("pending classification batch");
        let classifications = batch
            .prepared
            .spec
            .item_ids
            .iter()
            .map(|item_id| {
                let evidence_url = checkpoint
                    .searches
                    .iter()
                    .find(|search| search.target.item_id.as_deref() == Some(item_id))
                    .and_then(|search| search.result.as_ref())
                    .and_then(|result| result.results.first())
                    .map(|entry| entry.url.clone())
                    .expect("item evidence");
                json!({
                    "item_id": item_id,
                    "status": "known",
                    "classification_id": classification_id,
                    "confidence_basis_points": 9_000,
                    "rationale": "The verified identity and source evidence match this class.",
                    "evidence_urls": [evidence_url],
                })
            })
            .collect::<Vec<_>>();
        model_output(json!({
            "schema_id": crate::fact_stage::RESOURCE_FACT_CLASSIFICATION_SCHEMA_ID,
            "schema_version": crate::fact_stage::RESOURCE_FACT_STAGE_SCHEMA_VERSION,
            "classifications": classifications,
        }))
    }

    fn invalid_classification_output(
        checkpoint: &ResourceStagedIndexCheckpoint,
        classification_id: &str,
    ) -> Value {
        let mut payload = classification_output(checkpoint, classification_id);
        let text = payload
            .pointer_mut("/data/text")
            .and_then(|value| value.as_str())
            .expect("text");
        let mut decoded = serde_json::from_str::<Value>(text).expect("JSON");
        decoded["classifications"]
            .as_array_mut()
            .expect("classifications")
            .pop();
        payload["data"]["text"] = Value::String(decoded.to_string());
        payload
    }

    fn unknown_classification_output(checkpoint: &ResourceStagedIndexCheckpoint) -> Value {
        let batch = checkpoint
            .classification_batches
            .iter()
            .find(|batch| batch.llm.pending_request.is_some())
            .expect("pending classification batch");
        let classifications = batch
            .prepared
            .spec
            .item_ids
            .iter()
            .map(|item_id| {
                json!({
                    "item_id": item_id,
                    "status": "unknown",
                    "classification_id": null,
                    "confidence_basis_points": null,
                    "rationale": "The supplied facts did not establish one registered class.",
                    "evidence_urls": [],
                })
            })
            .collect::<Vec<_>>();
        model_output(json!({
            "schema_id": crate::fact_stage::RESOURCE_FACT_CLASSIFICATION_SCHEMA_ID,
            "schema_version": crate::fact_stage::RESOURCE_FACT_STAGE_SCHEMA_VERSION,
            "classifications": classifications,
        }))
    }

    fn take_submit(checkpoint: &ResourceStagedIndexCheckpoint) -> (u64, String) {
        match checkpoint.next_action().expect("action") {
            ResourceStagedIndexAction::SubmitLlm {
                expected_state_revision,
                step_id,
                ..
            } => (expected_state_revision, step_id),
            other => panic!("expected submit, got {other:?}"),
        }
    }

    fn complete_searches(checkpoint: &mut ResourceStagedIndexCheckpoint) {
        let mut ordinal = 1;
        loop {
            match checkpoint.next_action().expect("search action") {
                ResourceStagedIndexAction::WebSearch {
                    expected_state_revision,
                    step_id,
                    request,
                } => {
                    checkpoint
                        .apply_web_search_result(
                            expected_state_revision,
                            &step_id,
                            search_result(&request.query, ordinal),
                        )
                        .expect("search accepted");
                    ordinal += 1;
                }
                ResourceStagedIndexAction::SubmitLlm {
                    expected_state_revision,
                    step_id,
                    ..
                } if step_id.contains("-staged-qplan-")
                    || step_id.contains("-staged-identity-gate-") =>
                {
                    let output = query_plan_output(checkpoint);
                    checkpoint
                        .apply_llm_output(
                            expected_state_revision,
                            &step_id,
                            output,
                            TEST_TIME + ordinal as u64,
                        )
                        .expect("query-plan batch accepted");
                }
                ResourceStagedIndexAction::SubmitLlm { .. } => break,
                other => panic!("unexpected search phase action: {other:?}"),
            }
        }
    }

    fn advance_to_first_search(
        checkpoint: &mut ResourceStagedIndexCheckpoint,
    ) -> (u64, String, LlmWebSearchRequest) {
        loop {
            match checkpoint.next_action().expect("search preparation action") {
                ResourceStagedIndexAction::SubmitLlm {
                    expected_state_revision,
                    step_id,
                    ..
                } => {
                    let output = query_plan_output(checkpoint);
                    checkpoint
                        .apply_llm_output(
                            expected_state_revision,
                            &step_id,
                            output,
                            TEST_TIME + expected_state_revision,
                        )
                        .expect("search preparation output accepted");
                }
                ResourceStagedIndexAction::WebSearch {
                    expected_state_revision,
                    step_id,
                    request,
                } => return (expected_state_revision, step_id, request),
                other => panic!("expected search preparation, got {other:?}"),
            }
        }
    }

    fn complete_facts_only(
        mechanical_input: ResourceFactMechanicalInput,
        classification_id: &str,
    ) -> ResourceStagedIndexCheckpoint {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-facts-only",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical_input,
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 100,
            )
            .expect("query plan");
        complete_searches(&mut checkpoint);
        complete_fact_value_batches(&mut checkpoint, TEST_TIME + 200);
        let (revision, step) = take_submit(&checkpoint);
        let output = classification_output(&checkpoint, classification_id);
        checkpoint
            .apply_llm_output(revision, &step, output, TEST_TIME + 300)
            .expect("classification");
        let ResourceStagedIndexAction::CommitFacts {
            expected_state_revision,
            step_id,
            commit_token,
            ..
        } = checkpoint.next_action().expect("commit action")
        else {
            panic!("expected commit");
        };
        checkpoint
            .apply_facts_committed(expected_state_revision, &step_id, &commit_token)
            .expect("commit ack");
        checkpoint
    }

    fn review_unit_for(checkpoint: &ResourceStagedIndexCheckpoint) -> ResourceIndexFactReviewUnit {
        let snapshot = checkpoint.fact_snapshot.as_ref().expect("fact snapshot");
        ResourceIndexFactReviewUnit {
            unit_id: "unit-stage1-search-diagnostics".to_owned(),
            item_ids: snapshot.item_ids.clone(),
            containing_group: None,
            internal_group_key: "group-stage1-search-diagnostics".to_owned(),
            unit_fact_sha256: "b".repeat(64),
            source_fingerprint_sha256: checkpoint.source_fingerprint.clone(),
            fact_generation: snapshot.generation,
            origin_run_id: checkpoint.run_id.clone(),
            completed_at_unix_ms: snapshot.captured_at_unix_ms,
            status: ResourceIndexFactReviewUnitStatus::Pending,
            reviewed_at_unix_ms: None,
        }
    }

    fn request_user_content(request: &LlmToolboxSubmitRequest) -> &str {
        request
            .input
            .pointer("/messages/1/content")
            .and_then(Value::as_str)
            .expect("user message content")
    }

    #[test]
    fn item_instruction_is_frozen_in_the_identity_gate_request() {
        let mut input = start(
            "run-item-instruction",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical(
                "Dark Souls",
                "item-1",
                "Dark Souls Artbook",
                "artbook",
                "directory",
            ),
        );
        input.mechanical_input.items[0].item_instruction =
            "Treat the numbered volume label as an identity anchor.".to_owned();
        let checkpoint =
            ResourceStagedIndexCheckpoint::new_stage1(input).expect("staged checkpoint");
        let ResourceStagedIndexAction::SubmitLlm {
            request, prompt, ..
        } = checkpoint.next_action().expect("identity gate")
        else {
            panic!("identity gate must be the first action");
        };
        assert_eq!(prompt.prompt_id, "identity.gate");
        assert_eq!(prompt.attempt_index, 0);
        assert!(
            request_user_content(&request)
                .contains("Treat the numbered volume label as an identity anchor.")
        );
        assert!(checkpoint.query_plan_batches.is_empty());
        let encoded = checkpoint.encode().expect("encoded checkpoint");
        let decoded = ResourceStagedIndexCheckpoint::decode(&encoded).expect("decoded checkpoint");
        assert_eq!(
            decoded.mechanical_input.items[0].item_instruction,
            checkpoint.mechanical_input.items[0].item_instruction
        );
        let mut tampered = decoded;
        tampered.mechanical_input.items[0]
            .item_instruction
            .push_str(" Changed after planning.");
        assert!(tampered.validate().is_err());
    }

    #[test]
    fn searchable_identity_gate_stages_catalog_query_plan_before_web_search() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-catalog-qplan-sequence",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 1,
            )
            .expect("identity gate");

        let ResourceStagedIndexAction::SubmitLlm {
            expected_state_revision,
            step_id,
            request,
            prompt,
            ..
        } = checkpoint.next_action().expect("query plan")
        else {
            panic!("query planning must precede search");
        };
        assert_eq!(prompt.prompt_id, "query.plan");
        assert!(request_user_content(&request).contains("CPU-Z"));
        assert_eq!(checkpoint.query_plan_batches.len(), 1);
        assert_eq!(
            checkpoint
                .frozen_budget()
                .expect("planning budget")
                .query_plan_batches,
            2
        );
        assert!(checkpoint.query_plan.is_none());

        checkpoint
            .apply_llm_output(
                expected_state_revision,
                &step_id,
                query_plan_output(&checkpoint),
                TEST_TIME + 2,
            )
            .expect("query plan");
        let ResourceStagedIndexAction::WebSearch { request, .. } =
            checkpoint.next_action().expect("web search")
        else {
            panic!("accepted query plan must produce a search");
        };
        assert!(normalized_search_anchor(&request.query).contains("cpuz"));
        assert_eq!(
            checkpoint.searches[0].query_origin,
            ResourceIndexReviewSearchQueryOrigin::ModelPlanned
        );
    }

    #[test]
    fn anchorless_query_plan_uses_quoted_fallback_after_three_attempts() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-qplan-anchor-fallback",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 1,
            )
            .expect("identity gate");

        for attempt in 0..=STAGED_MAX_REPAIR_ATTEMPTS {
            let (revision, step) = take_submit(&checkpoint);
            checkpoint
                .apply_llm_output(
                    revision,
                    &step,
                    anchorless_query_plan_output(&checkpoint),
                    TEST_TIME + 10 + u64::from(attempt),
                )
                .expect("anchorless query is durably rejected");
        }

        let batch = &checkpoint.query_plan_batches[0];
        assert_eq!(batch.llm.attempts.len(), 3);
        assert!(batch.llm.pending_request.is_none());
        assert!(batch.frozen_for_review.is_some());
        let ResourceStagedIndexAction::WebSearch { request, .. } =
            checkpoint.next_action().expect("fallback search")
        else {
            panic!("three rejected attempts must use the deterministic fallback");
        };
        assert!(
            request.query.starts_with("\"CPU-Z\" "),
            "fallback query was {}",
            request.query
        );
        assert_eq!(
            checkpoint.searches[0].query_origin,
            ResourceIndexReviewSearchQueryOrigin::DeterministicFallback
        );
    }

    #[test]
    fn catalog_repair_has_an_exact_independent_prompt_envelope() {
        let input = start(
            "run-catalog-repair",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical(
                "Dark Souls",
                "item-1",
                "Dark Souls Artbook",
                "artbook",
                "directory",
            ),
        );
        let mut checkpoint =
            ResourceStagedIndexCheckpoint::new_stage1(input).expect("staged checkpoint");
        let ResourceStagedIndexAction::SubmitLlm {
            expected_state_revision: revision,
            step_id: step,
            request: original_request,
            prompt: original_prompt,
            ..
        } = checkpoint.next_action().expect("identity gate")
        else {
            panic!("identity gate must be submitted");
        };

        checkpoint
            .apply_llm_output(revision, &step, model_output(json!({})), TEST_TIME + 100)
            .expect("invalid output is durably archived and repaired");

        let ResourceStagedIndexAction::SubmitLlm {
            request,
            prompt,
            execution_timeout_ms,
            ..
        } = checkpoint.next_action().expect("repair action")
        else {
            panic!("invalid output must schedule a repair");
        };
        assert!(request.step_id.ends_with("-repair-1"));
        assert_eq!(prompt.prompt_id, "repair.structured_output");
        assert_eq!(prompt.attempt_index, 1);
        assert_eq!(execution_timeout_ms, prompt.execution_timeout_ms);
        assert!(original_request.parameters.get("timeout_ms").is_none());
        assert!(request.parameters.get("timeout_ms").is_none());
        request
            .validate_external()
            .expect("repair request leaves scheduling to Workbench");
        assert!(execution_timeout_ms >= original_prompt.execution_timeout_ms);
        assert_ne!(prompt.request_sha256, original_prompt.request_sha256);
        assert_ne!(request.parameters, original_request.parameters);
        checkpoint
            .validate_persisted_invocation_request(&request)
            .expect("exact repair request belongs to checkpoint");
        let mut tampered = request.clone();
        tampered.parameters["temperature"] = json!(0.5);
        assert!(
            checkpoint
                .validate_persisted_invocation_request(&tampered)
                .is_err()
        );
        checkpoint
            .validate()
            .expect("repair checkpoint remains valid");
    }

    #[test]
    fn semantic_validation_retry_reuses_the_original_task_prompt() {
        let checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-semantic-retry",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical(
                "Dark Souls",
                "item-1",
                "Dark Souls Artbook",
                "artbook",
                "directory",
            ),
        ))
        .expect("staged checkpoint");
        let ResourceStagedIndexAction::SubmitLlm {
            request: original_request,
            prompt: original_prompt,
            ..
        } = checkpoint.next_action().expect("identity gate")
        else {
            panic!("identity gate must be submitted");
        };
        let diagnostic = ResourceStagedValidationDiagnostic {
            kind: ResourceStagedFactValidationKind::EvidenceMismatch,
            field_paths: vec!["identity_gate.reason".to_owned()],
        };
        let (request, compiled) = build_catalog_retry_request(
            &original_request,
            &checkpoint.prompt_catalog,
            &original_prompt.prompt_id,
            &model_output(json!({"decision": "resource", "reason": "unsupported"})),
            &diagnostic,
            1,
        )
        .expect("semantic retry");
        assert!(request.step_id.ends_with("-repair-1"));
        assert_eq!(compiled.prompt_id, original_prompt.prompt_id);
        let messages = request.input["messages"].as_array().expect("messages");
        let system = messages[0]["content"].as_str().expect("system");
        let user = messages[1]["content"].as_str().expect("user");
        assert!(!system.contains("Correct only the JSON shape"));
        assert!(user.contains("retry_feedback"));
        assert!(user.contains("evidence_mismatch"));
    }

    #[test]
    fn identity_review_freezes_the_item_without_search_or_fact_llm() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-identity-review",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical(
                "Mixed archive",
                "item-ambiguous",
                "Misc",
                "misc",
                "directory",
            ),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                model_output(json!({
                    "decision": "review",
                    "reason": "The generic item label does not identify one distinguishable entity.",
                })),
                TEST_TIME + 10,
            )
            .expect("review gate accepted");

        assert!(checkpoint.searches.is_empty());
        assert!(checkpoint.fact_value_batches.is_empty());
        assert!(checkpoint.classification_batches.is_empty());
        assert_eq!(
            checkpoint.classifications[0].generated.status,
            ResourceIndexFieldValueStatus::NeedsConfirmation
        );
        assert!(
            checkpoint
                .fact_values
                .as_ref()
                .expect("review facts")
                .generated_values
                .iter()
                .all(|value| value.value.status == ResourceIndexFieldValueStatus::Unknown)
        );
        assert!(matches!(
            checkpoint.next_action().expect("review snapshot commit"),
            ResourceStagedIndexAction::CommitFacts { .. }
        ));
        ResourceStagedIndexCheckpoint::decode(&checkpoint.encode().expect("encode review"))
            .expect("review checkpoint resumes");
    }

    #[test]
    fn automatic_mode_stops_after_stage1_when_classification_has_no_pipeline() {
        let mut input = start(
            "run-no-pipeline",
            ResourceIndexStageExecutionMode::Automatic,
            mechanical(
                "Whisper of the House",
                "item-whisper",
                "Whisper of the House",
                "Whisper.exe",
                "exe",
            ),
        );
        input
            .classification_pipeline_bindings
            .retain(|binding| binding.classification_id != "software_game");
        let mut checkpoint =
            ResourceStagedIndexCheckpoint::new_stage1(input).expect("catalog-only option accepted");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 100,
            )
            .expect("query plan");
        complete_searches(&mut checkpoint);
        complete_fact_value_batches(&mut checkpoint, TEST_TIME + 200);
        let (revision, step) = take_submit(&checkpoint);
        let output = classification_output(&checkpoint, "software_game");
        checkpoint
            .apply_llm_output(revision, &step, output, TEST_TIME + 300)
            .expect("classification");
        let ResourceStagedIndexAction::CommitFacts {
            expected_state_revision,
            step_id,
            commit_token,
            ..
        } = checkpoint.next_action().expect("commit action")
        else {
            panic!("expected commit");
        };
        checkpoint
            .apply_facts_committed(expected_state_revision, &step_id, &commit_token)
            .expect("commit ack");
        assert!(matches!(
            checkpoint.next_action().expect("Stage 1 terminal outcome"),
            ResourceStagedIndexAction::Completed {
                outcome: ResourceStagedIndexOutcome::FactsCommitted,
                ..
            }
        ));
        assert_eq!(
            checkpoint.current_work_index as usize,
            checkpoint.work.len()
        );
    }

    #[test]
    fn mixed_bound_and_unbound_items_launch_only_the_bound_pipeline() {
        let facts = complete_facts_only(
            mechanical("Mixed package", "item-software", "CPU-Z", "cpuz.exe", "exe"),
            "software_game",
        );
        let mut mechanical_input = facts.mechanical_input.clone();
        let mut second_item = mechanical_input.items[0].clone();
        second_item.item_id = "item-unbound".to_owned();
        second_item.candidate_names = vec!["Loose artwork".to_owned()];
        second_item.source_refs[0].relative_ref = "artwork".to_owned();
        mechanical_input.items.push(second_item);
        mechanical_input
            .items
            .sort_by(|left, right| left.item_id.cmp(&right.item_id));

        let mut snapshot = facts.fact_snapshot.clone().expect("fact snapshot");
        snapshot.item_ids.push("item-unbound".to_owned());
        snapshot.item_ids.sort();
        let mut unbound = snapshot.classifications[0].clone();
        unbound.item_id = "item-unbound".to_owned();
        unbound.generated.classification_id = Some("animation".to_owned());
        snapshot.classifications.push(unbound);
        snapshot
            .classifications
            .sort_by(|left, right| left.item_id.cmp(&right.item_id));
        let mut receipt = facts.facts_receipt.clone().expect("facts receipt");
        receipt.fact_snapshot_sha256 = snapshot.canonical_sha256().expect("snapshot digest");
        let mut bindings = facts.classification_pipeline_bindings.clone();
        bindings.retain(|binding| binding.classification_id != "animation");
        let classification = ResourceStagedIndexCheckpoint::from_completed_facts(
            ResourceStagedClassificationStart {
                run_id: "run-mixed-bindings".to_owned(),
                attempt_generation: 2,
                source_fingerprint: facts.source_fingerprint.clone(),
                credential_revision: facts.credential_revision,
                mechanical_input,
                field_contracts: facts.field_contracts.clone(),
                classification_options: facts.classification_options.clone(),
                classification_pipeline_bindings: bindings,
                max_output_tokens: facts.max_output_tokens,
                fact_snapshot: snapshot,
                facts_receipt: receipt,
            },
        )
        .expect("mixed binding start");
        let ResourceStagedIndexAction::BeginClassificationPipelines { launches, .. } =
            classification.next_action().expect("bound pipeline launch")
        else {
            panic!("expected a bound pipeline launch");
        };
        assert_eq!(launches.len(), 1);
        assert_eq!(launches[0].classification_id, "software_game");
        assert_eq!(launches[0].item_ids, vec!["item-software".to_owned()]);
    }

    #[test]
    fn four_representative_resource_shapes_freeze_exact_inputs() {
        let shapes = [
            (
                "run-cpuz",
                mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
            ),
            (
                "run-elden-ost",
                mechanical(
                    "Elden Ring OST",
                    "item-elden-ost",
                    "Elden Ring Original Soundtrack",
                    "01_Elden Ring.mp3",
                    "mp3",
                ),
            ),
            (
                "run-whisper",
                mechanical(
                    "Whisper of the House",
                    "item-whisper",
                    "Whisper of the House",
                    "Whisper.exe",
                    "exe",
                ),
            ),
            (
                "run-tamayura",
                mechanical("玉响", "item-tamayura", "たまゆら", "01.mkv", "mkv"),
            ),
        ];
        for (run_id, input) in shapes {
            let checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
                run_id,
                ResourceIndexStageExecutionMode::Automatic,
                input.clone(),
            ))
            .expect("shape accepted");
            assert_eq!(checkpoint.mechanical_input, input);
            assert_eq!(checkpoint.engine_version, 3);
            assert_eq!(checkpoint.work.len(), 1);
            assert!(matches!(
                checkpoint.next_action().expect("action"),
                ResourceStagedIndexAction::SubmitLlm { .. }
            ));
            let encoded = checkpoint.encode().expect("encode");
            assert_eq!(
                ResourceStagedIndexCheckpoint::decode(&encoded)
                    .expect("decode")
                    .mechanical_input,
                input
            );
        }
    }

    #[test]
    fn attempt_generation_keeps_resume_keys_stable_and_retry_keys_distinct() {
        let input = mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe");
        let first = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-shared-ledger",
            ResourceIndexStageExecutionMode::FactsOnly,
            input.clone(),
        ))
        .expect("first attempt");
        let mut second_start = start(
            "run-shared-ledger",
            ResourceIndexStageExecutionMode::FactsOnly,
            input,
        );
        second_start.attempt_generation = 2;
        let second =
            ResourceStagedIndexCheckpoint::new_stage1(second_start).expect("second attempt");
        let first_action = first.next_action().expect("first action");
        let second_action = second.next_action().expect("second action");
        let (
            ResourceStagedIndexAction::SubmitLlm {
                step_id: first_step,
                request: first_request,
                ..
            },
            ResourceStagedIndexAction::SubmitLlm {
                step_id: second_step,
                request: second_request,
                ..
            },
        ) = (first_action.clone(), second_action)
        else {
            panic!("expected LLM work");
        };
        assert_eq!(first_step, "attempt-1-staged-identity-gate-item-001");
        assert_eq!(second_step, "attempt-2-staged-identity-gate-item-001");
        assert_ne!(first_step, second_step);
        assert_eq!(first_request.job_id, "run-shared-ledger");
        assert_eq!(second_request.job_id, "run-shared-ledger");
        let resumed = ResourceStagedIndexCheckpoint::decode(&first.encode().expect("encode"))
            .expect("resume");
        assert_eq!(resumed.next_action().expect("stable resume"), first_action);

        let mut legacy_start = start(
            "run-legacy-fourth-attempt",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        );
        legacy_start.attempt_generation = RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS;
        assert!(
            ResourceStagedIndexCheckpoint::new_stage1(legacy_start.clone()).is_err(),
            "new work remains capped at three generations"
        );
        let legacy = ResourceStagedIndexCheckpoint::resume_legacy_stage1(legacy_start)
            .expect("persisted fourth generation resumes explicitly");
        let legacy =
            ResourceStagedIndexCheckpoint::decode(&legacy.encode().expect("encode legacy"))
                .expect("fourth-generation checkpoint decodes");
        assert_eq!(
            legacy.attempt_generation,
            RESOURCE_MANAGER_INDEX_LEGACY_MAX_ATTEMPTS
        );

        let mut invalid = start(
            "run-invalid-attempt",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        );
        invalid.attempt_generation = 0;
        assert_eq!(
            ResourceStagedIndexCheckpoint::new_stage1(invalid)
                .expect_err("zero generation rejected")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidStart
        );
    }

    #[test]
    fn frozen_budget_accepts_sixteen_items_and_sixty_four_custom_fields() {
        let mut mechanical_input =
            mechanical("Budget package", "item-01", "Item 01", "01.bin", "bin");
        let template = mechanical_input.items[0].clone();
        mechanical_input.items = (1..=16)
            .map(|index| {
                let mut item = template.clone();
                item.item_id = format!("item-{index:02}");
                item.candidate_names = vec![format!("Item {index:02}")];
                item.source_refs[0].relative_ref = format!("{index:02}.bin");
                item
            })
            .collect();
        let mut field_contracts = builtin_resource_fact_field_contracts();
        let template_field = field_contracts[0].clone();
        field_contracts.extend((1..=64).map(|index| {
            let mut field = template_field.clone();
            field.field_id = format!("custom.field_{index:02}");
            field.display_name = format!("Custom field {index:02}");
            field.explanation = format!("Custom fact number {index:02}.");
            field.filling_requirement =
                "Return the exact source-supported value or explicit unknown.".to_owned();
            field
        }));
        let mut staged_start = start(
            "run-max-supported-shape",
            ResourceIndexStageExecutionMode::Automatic,
            mechanical_input,
        );
        staged_start.field_contracts = field_contracts;
        let checkpoint =
            ResourceStagedIndexCheckpoint::new_stage1(staged_start).expect("supported maximum");
        let budget = checkpoint.frozen_budget().expect("frozen budget");
        let field_count =
            u32::try_from(checkpoint.field_contracts.len()).expect("bounded field count");
        assert_eq!(budget.fact_value_batches, 16 * field_count * 2);
        assert_eq!(budget.classification_batches, 16 * field_count * 3);
        assert_eq!(
            budget.max_model_submissions,
            (budget.query_plan_batches + budget.fact_value_batches + budget.classification_batches)
                * (u32::from(STAGED_MAX_REPAIR_ATTEMPTS) + 1)
        );
        assert_eq!(
            budget.max_web_searches,
            u32::try_from(checkpoint.mechanical_input.items.len()).expect("item targets")
                * u32::try_from(crate::fact_stage::RESOURCE_FACT_STAGE_MAX_SEARCHES_PER_ITEM)
                    .expect("per-item search budget")
        );
        assert_eq!(
            budget.max_actions,
            budget.max_model_submissions + budget.max_web_searches + 3
        );
        assert!(budget.max_model_submissions <= RESOURCE_STAGED_INDEX_MAX_MODEL_SUBMISSIONS);
        assert!(budget.max_actions <= RESOURCE_STAGED_INDEX_MAX_ACTIONS);
        assert_eq!(
            checkpoint.action_loop_limit().expect("loop limit"),
            RESOURCE_STAGED_INDEX_ACTION_LOOP_LIMIT
        );
        assert_eq!(
            checkpoint
                .validate_next_model_submission()
                .expect("first paid submission"),
            1
        );
        let resumed =
            ResourceStagedIndexCheckpoint::decode(&checkpoint.encode().expect("encode budget"))
                .expect("decode budget");
        assert_eq!(resumed.frozen_budget().expect("resumed budget"), budget);
        assert_eq!(
            resumed.action_loop_limit().expect("resumed loop limit"),
            4_096
        );
        assert_eq!(
            resumed
                .validate_next_model_submission()
                .expect("resumed paid ordinal"),
            1
        );

        let mut excessive = start(
            "run-over-budget",
            ResourceIndexStageExecutionMode::Automatic,
            checkpoint.mechanical_input.clone(),
        );
        excessive.field_contracts = checkpoint.field_contracts.clone();
        excessive.classification_options = (1..=9)
            .map(|index| ResourceFactClassificationOption {
                classification_id: format!("class-{index:02}"),
                display_name: format!("Class {index:02}"),
                explanation: format!("Classification option {index:02}."),
            })
            .collect();
        excessive.classification_pipeline_bindings = excessive
            .classification_options
            .iter()
            .enumerate()
            .map(
                |(index, option)| ResourceStagedClassificationPipelineBinding {
                    classification_id: option.classification_id.clone(),
                    pipeline_id: format!("resource.index_pipeline.{}", option.classification_id),
                    pipeline_version: 1,
                    plan_hash: format!("{:x}", index + 1).repeat(64),
                },
            )
            .collect();
        assert_eq!(
            ResourceStagedIndexCheckpoint::new_stage1(excessive)
                .expect_err("paid-work budget exceeded before first action")
                .code(),
            "resource.staged_index_work_budget_exceeded"
        );
    }

    #[test]
    fn actual_submission_and_driver_fences_have_exact_boundaries() {
        assert!(validate_actual_model_submission_ordinal(256).is_ok());
        assert_eq!(
            validate_actual_model_submission_ordinal(257)
                .expect_err("257th paid submission rejected")
                .code(),
            "resource.staged_index_model_submission_limit"
        );
        assert!(validate_archived_model_submission_count(256).is_ok());
        assert_eq!(
            validate_archived_model_submission_count(257)
                .expect_err("checkpoint cannot archive 257 submissions")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint
        );
        assert_eq!(RESOURCE_STAGED_INDEX_ACTION_LOOP_LIMIT, 4_096);
        assert_eq!(RESOURCE_STAGED_INDEX_MAX_WEB_SEARCHES, 2_048);
        let excessive_search_capacity = ResourceStagedIndexBudget {
            query_plan_batches: 1,
            fact_value_batches: 1,
            classification_batches: 1,
            max_web_searches: 2_049,
            max_model_submissions: 9,
            max_actions: 2_061,
        };
        assert_eq!(
            validate_stage1_budget_limits(&excessive_search_capacity, false)
                .expect_err("search capacity rejected before paid work")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint
        );
    }

    #[test]
    fn recovery_during_search_does_not_repeat_completed_query() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-search-recovery",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        let query_output = query_plan_output(&checkpoint);
        checkpoint
            .apply_llm_output(revision, &step, query_output.clone(), TEST_TIME + 10)
            .expect("query");
        let (expected_state_revision, step_id, request) = advance_to_first_search(&mut checkpoint);
        assert_eq!(request.limit, Some(5));
        let first_result = search_result(&request.query, 1);
        checkpoint
            .apply_web_search_result(expected_state_revision, &step_id, first_result.clone())
            .expect("first result");
        let encoded = checkpoint.encode().expect("encode");
        let mut resumed = ResourceStagedIndexCheckpoint::decode(&encoded).expect("resume");
        let ResourceStagedIndexAction::SubmitLlm {
            step_id: resumed_step,
            ..
        } = resumed.next_action().expect("next")
        else {
            panic!("the single broad search must advance to fact filling");
        };
        assert_ne!(resumed_step, step_id);
        let revision_before_retry = resumed.state_revision;
        assert_eq!(
            resumed
                .apply_web_search_result(1, &step_id, first_result)
                .expect("idempotent"),
            ResourceStagedApplyDisposition::Idempotent
        );
        assert_eq!(resumed.state_revision, revision_before_retry);

        assert_eq!(
            resumed
                .apply_llm_output(1, &step, query_output, TEST_TIME + 10)
                .expect("query idempotent"),
            ResourceStagedApplyDisposition::Idempotent
        );
    }

    #[test]
    fn recovery_after_repair_preserves_exact_repair_request() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-repair-recovery",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 10,
            )
            .expect("query");
        complete_searches(&mut checkpoint);
        let (revision, base_step) = take_submit(&checkpoint);
        let invalid = invalid_fact_values_output(&checkpoint);
        checkpoint
            .apply_llm_output(revision, &base_step, invalid.clone(), TEST_TIME + 20)
            .expect("rejected and repair staged");
        let repair_action = checkpoint.next_action().expect("repair");
        let encoded = checkpoint.encode().expect("encode");
        let mut resumed = ResourceStagedIndexCheckpoint::decode(&encoded).expect("resume");
        assert_eq!(resumed.next_action().expect("same repair"), repair_action);
        let revision_before_retry = resumed.state_revision;
        assert_eq!(
            resumed
                .apply_llm_output(1, &base_step, invalid, TEST_TIME + 20)
                .expect("old output idempotent"),
            ResourceStagedApplyDisposition::Idempotent
        );
        assert_eq!(resumed.state_revision, revision_before_retry);

        let ResourceStagedIndexAction::SubmitLlm {
            expected_state_revision,
            step_id: repair_one,
            ..
        } = resumed.next_action().expect("first repair")
        else {
            panic!("expected first repair");
        };
        let invalid = invalid_fact_values_output(&resumed);
        resumed
            .apply_llm_output(
                expected_state_revision,
                &repair_one,
                invalid,
                TEST_TIME + 21,
            )
            .expect("second repair staged");
        assert_eq!(resumed.repair_attempt, 2);
        let ResourceStagedIndexAction::SubmitLlm {
            expected_state_revision,
            step_id: repair_two,
            ..
        } = resumed.next_action().expect("second repair")
        else {
            panic!("expected second repair");
        };
        let invalid = invalid_fact_values_output(&resumed);
        resumed
            .apply_llm_output(
                expected_state_revision,
                &repair_two,
                invalid,
                TEST_TIME + 22,
            )
            .expect("third total attempt freezes this field");
        assert_eq!(resumed.repair_attempt, 0);
        assert!(resumed.fact_value_batches[0].frozen_for_review.is_some());
        assert_eq!(
            resumed.fact_value_batches[0]
                .values
                .as_ref()
                .expect("frozen value")
                .generated_values[0]
                .value
                .status,
            ResourceIndexFieldValueStatus::Unknown
        );
        assert!(matches!(
            resumed.next_action().expect("next field continues"),
            ResourceStagedIndexAction::SubmitLlm { .. }
        ));
        ResourceStagedIndexCheckpoint::decode(&resumed.encode().expect("encode frozen"))
            .expect("frozen field is recoverable");
    }

    #[test]
    fn non_initial_stage1_call_accepts_a_physical_retry_without_repeating_query_planning() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-stage1-physical-retry",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, query_step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &query_step,
                query_plan_output(&checkpoint),
                TEST_TIME + 10,
            )
            .expect("query plan");
        complete_searches(&mut checkpoint);
        let ResourceStagedIndexAction::SubmitLlm {
            expected_state_revision,
            request,
            ..
        } = checkpoint.next_action().expect("fact values")
        else {
            panic!("expected non-initial fact-values request");
        };
        let query_plan = checkpoint.query_plan.clone();
        let searches = checkpoint.searches.clone();
        let physical_retry = crate::resource_index_advance_submission_retry_request(&request, 2)
            .expect("second physical call");
        assert!(
            physical_retry.parameters["max_tokens"].as_u64()
                > request.parameters["max_tokens"].as_u64()
        );
        assert!(physical_retry.parameters.get("timeout_ms").is_none());
        checkpoint
            .validate_persisted_invocation_request(&physical_retry)
            .expect("physical retry belongs to the pending logical request");
        let mut legacy_static_retry = request.clone();
        legacy_static_retry.step_id = format!("{}-submit-retry-2", request.step_id);
        assert!(
            checkpoint
                .validate_persisted_invocation_request(&legacy_static_retry)
                .is_err(),
            "current validation rejects the former static-budget retry"
        );
        checkpoint
            .validate_legacy_persisted_invocation_request(&legacy_static_retry)
            .expect("historical read path accepts the exact static-budget retry");
        let mut drifted_retry = physical_retry.clone();
        drifted_retry.parameters["max_tokens"] = json!(
            drifted_retry.parameters["max_tokens"]
                .as_u64()
                .expect("max tokens")
                - 1
        );
        assert!(
            checkpoint
                .validate_persisted_invocation_request(&drifted_retry)
                .is_err()
        );
        checkpoint
            .apply_llm_output(
                expected_state_revision,
                crate::resource_index_submission_semantic_step_id(&physical_retry.step_id),
                fact_values_output(&checkpoint),
                TEST_TIME + 20,
            )
            .expect("retry output advances the existing checkpoint");
        assert_eq!(checkpoint.query_plan, query_plan);
        assert_eq!(checkpoint.searches, searches);
    }

    #[test]
    fn query_and_classification_repairs_resume_the_exact_pending_batch() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-batched-repair-recovery",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");

        let (revision, base_query_step) = take_submit(&checkpoint);
        let invalid_query = invalid_query_plan_output(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &base_query_step,
                invalid_query.clone(),
                TEST_TIME + 10,
            )
            .expect("query repair staged");
        let query_repair = checkpoint.next_action().expect("query repair");
        assert!(matches!(
            &query_repair,
            ResourceStagedIndexAction::SubmitLlm { step_id, request, .. }
                if step_id.ends_with("-repair-1")
                    && request.step_id == *step_id
                    && request.operation == LlmToolboxOperation::Chat
        ));
        let encoded = checkpoint.encode().expect("encode query repair");
        let mut checkpoint =
            ResourceStagedIndexCheckpoint::decode(&encoded).expect("resume query repair");
        assert_eq!(
            checkpoint.next_action().expect("same query repair"),
            query_repair
        );
        let revision_before_replay = checkpoint.state_revision;
        assert_eq!(
            checkpoint
                .apply_llm_output(1, &base_query_step, invalid_query, TEST_TIME + 10)
                .expect("old query result is idempotent"),
            ResourceStagedApplyDisposition::Idempotent
        );
        assert_eq!(checkpoint.state_revision, revision_before_replay);

        let (revision, repair_step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &repair_step,
                query_plan_output(&checkpoint),
                TEST_TIME + 11,
            )
            .expect("query repair accepted");
        complete_searches(&mut checkpoint);

        complete_fact_value_batches(&mut checkpoint, TEST_TIME + 20);

        let (revision, base_classification_step) = take_submit(&checkpoint);
        let invalid_classification = invalid_classification_output(&checkpoint, "software_game");
        checkpoint
            .apply_llm_output(
                revision,
                &base_classification_step,
                invalid_classification.clone(),
                TEST_TIME + 30,
            )
            .expect("classification repair staged");
        let classification_repair = checkpoint.next_action().expect("classification repair");
        assert!(
            matches!(
                &classification_repair,
                ResourceStagedIndexAction::SubmitLlm { step_id, request, .. }
                    if step_id.ends_with("-repair-1")
                        && request.step_id == *step_id
            ),
            "unexpected classification repair: {classification_repair:?}"
        );
        let frozen_facts = checkpoint.fact_values.clone();
        let frozen_evidence = checkpoint.searches.clone();
        let encoded = checkpoint.encode().expect("encode classification repair");
        let mut checkpoint =
            ResourceStagedIndexCheckpoint::decode(&encoded).expect("resume classification repair");
        assert_eq!(
            checkpoint
                .next_action()
                .expect("same classification repair"),
            classification_repair
        );
        assert_eq!(checkpoint.fact_values, frozen_facts);
        assert_eq!(checkpoint.searches, frozen_evidence);
        let revision_before_replay = checkpoint.state_revision;
        assert_eq!(
            checkpoint
                .apply_llm_output(
                    1,
                    &base_classification_step,
                    invalid_classification,
                    TEST_TIME + 30,
                )
                .expect("old classification result is idempotent"),
            ResourceStagedApplyDisposition::Idempotent
        );
        assert_eq!(checkpoint.state_revision, revision_before_replay);

        let (revision, repair_step) = take_submit(&checkpoint);
        let repaired = classification_output(&checkpoint, "software_game");
        checkpoint
            .apply_llm_output(revision, &repair_step, repaired, TEST_TIME + 31)
            .expect("classification repair accepted");
        assert!(checkpoint.classification_completed);
        assert!(matches!(
            checkpoint.next_action().expect("commit follows"),
            ResourceStagedIndexAction::CommitFacts { .. }
        ));
    }

    #[test]
    fn unresolved_classification_is_accepted_once_then_commits_for_review() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-classification-semantic-retries",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 10,
            )
            .expect("query");
        complete_searches(&mut checkpoint);
        complete_fact_value_batches(&mut checkpoint, TEST_TIME + 20);

        let (revision, step) = take_submit(&checkpoint);
        assert!(!step.contains("-repair-"));
        let output = unknown_classification_output(&checkpoint);
        checkpoint
            .apply_llm_output(revision, &step, output, TEST_TIME + 100)
            .expect("valid unresolved classification is accepted without semantic retries");
        assert!(checkpoint.classification_completed);
        let snapshot = checkpoint.fact_snapshot.as_ref().expect("snapshot");
        assert!(snapshot.is_terminal());
        assert!(!snapshot.can_enter_classification_stage());
        assert!(matches!(
            checkpoint.next_action().expect("facts commit"),
            ResourceStagedIndexAction::CommitFacts { .. }
        ));
    }

    #[test]
    fn crash_before_commit_resumes_at_commit_without_paid_work() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-precommit",
            ResourceIndexStageExecutionMode::Automatic,
            mechanical(
                "Elden Ring OST",
                "item-elden",
                "Elden Ring Original Soundtrack",
                "01.mp3",
                "mp3",
            ),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 10,
            )
            .expect("query");
        complete_searches(&mut checkpoint);
        complete_fact_value_batches(&mut checkpoint, TEST_TIME + 20);
        let (revision, step) = take_submit(&checkpoint);
        let output = classification_output(&checkpoint, "audio_music");
        checkpoint
            .apply_llm_output(revision, &step, output, TEST_TIME + 30)
            .expect("classification");
        let before = checkpoint.next_action().expect("commit");
        assert!(matches!(
            before,
            ResourceStagedIndexAction::CommitFacts { .. }
        ));
        let mut resumed =
            ResourceStagedIndexCheckpoint::decode(&checkpoint.encode().expect("encode"))
                .expect("resume");
        assert_eq!(resumed.next_action().expect("same commit"), before);
        let ResourceStagedIndexAction::CommitFacts {
            expected_state_revision,
            step_id,
            commit_token,
            ..
        } = before
        else {
            unreachable!();
        };
        resumed
            .apply_facts_committed(expected_state_revision, &step_id, &commit_token)
            .expect("commit");
        assert!(matches!(
            resumed.next_action().expect("automatic dispatch"),
            ResourceStagedIndexAction::BeginClassificationPipelines { .. }
        ));
    }

    #[test]
    fn facts_only_can_handoff_to_external_classification_pipeline_without_stage1() {
        let facts = complete_facts_only(
            mechanical(
                "Whisper of the House",
                "item-whisper",
                "Whisper of the House",
                "Whisper.exe",
                "exe",
            ),
            "software_game",
        );
        assert!(matches!(
            facts.next_action().expect("complete"),
            ResourceStagedIndexAction::Completed {
                outcome: ResourceStagedIndexOutcome::FactsCommitted,
                ..
            }
        ));
        let snapshot = facts.fact_snapshot.clone().expect("snapshot");
        let receipt = facts.facts_receipt.clone().expect("receipt");
        let mut classification = ResourceStagedIndexCheckpoint::from_completed_facts(
            ResourceStagedClassificationStart {
                run_id: "run-external-classification".to_owned(),
                attempt_generation: 2,
                source_fingerprint: facts.source_fingerprint.clone(),
                credential_revision: facts.credential_revision,
                mechanical_input: facts.mechanical_input.clone(),
                field_contracts: facts.field_contracts.clone(),
                classification_options: facts.classification_options.clone(),
                classification_pipeline_bindings: facts.classification_pipeline_bindings.clone(),
                max_output_tokens: facts.max_output_tokens,
                fact_snapshot: snapshot,
                facts_receipt: receipt,
            },
        )
        .expect("external start");
        assert!(classification.query_plan_batches.is_empty());
        assert!(classification.searches.is_empty());
        let ResourceStagedIndexAction::BeginClassificationPipelines {
            expected_state_revision,
            step_id,
            launch_token,
            launches,
            ..
        } = classification.next_action().expect("launch")
        else {
            panic!("expected launch");
        };
        assert_eq!(launches.len(), 1);
        assert_eq!(launches[0].classification_id, "software_game");
        classification
            .apply_classification_pipelines_started(
                expected_state_revision,
                &step_id,
                &launch_token,
            )
            .expect("launch ack");
        assert!(matches!(
            classification.next_action().expect("complete"),
            ResourceStagedIndexAction::Completed {
                outcome: ResourceStagedIndexOutcome::ClassificationPipelinesStarted,
                ..
            }
        ));
    }

    #[test]
    fn external_classification_accepts_older_same_source_credential_lineage_only() {
        let facts = complete_facts_only(
            mechanical(
                "Whisper of the House",
                "item-whisper",
                "Whisper of the House",
                "Whisper.exe",
                "exe",
            ),
            "software_game",
        );
        let mut snapshot = facts.fact_snapshot.clone().expect("snapshot");
        snapshot.credential_revision = 1;
        let mut receipt = facts.facts_receipt.clone().expect("receipt");
        receipt.fact_snapshot_sha256 = snapshot.canonical_sha256().expect("snapshot digest");
        let baseline = ResourceStagedClassificationStart {
            run_id: "run-external-lineage".to_owned(),
            attempt_generation: 2,
            source_fingerprint: facts.source_fingerprint.clone(),
            credential_revision: 2,
            mechanical_input: facts.mechanical_input.clone(),
            field_contracts: facts.field_contracts.clone(),
            classification_options: facts.classification_options.clone(),
            classification_pipeline_bindings: facts.classification_pipeline_bindings.clone(),
            max_output_tokens: facts.max_output_tokens,
            fact_snapshot: snapshot,
            facts_receipt: receipt,
        };
        let checkpoint = ResourceStagedIndexCheckpoint::from_completed_facts(baseline.clone())
            .expect("older same-source facts remain routable");
        assert_eq!(checkpoint.credential_revision, 2);
        assert_eq!(
            checkpoint
                .fact_snapshot
                .as_ref()
                .expect("frozen snapshot")
                .credential_revision,
            1
        );
        let resumed =
            ResourceStagedIndexCheckpoint::decode(&checkpoint.encode().expect("encode lineage"))
                .expect("decode lineage");
        assert_eq!(
            resumed.next_action().expect("resume action"),
            checkpoint.next_action().expect("original action")
        );

        let mut newer_snapshot = baseline.clone();
        newer_snapshot.fact_snapshot.credential_revision = 3;
        newer_snapshot.facts_receipt.fact_snapshot_sha256 = newer_snapshot
            .fact_snapshot
            .canonical_sha256()
            .expect("newer digest");
        assert_eq!(
            ResourceStagedIndexCheckpoint::from_completed_facts(newer_snapshot)
                .expect_err("future credential lineage rejected")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidStart
        );

        let mut wrong_source = baseline.clone();
        wrong_source.source_fingerprint = "e".repeat(64);
        assert_eq!(
            ResourceStagedIndexCheckpoint::from_completed_facts(wrong_source)
                .expect_err("source fingerprint drift rejected")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidStart
        );

        let mut wrong_receipt = baseline.clone();
        wrong_receipt.facts_receipt.fact_snapshot_sha256 = "d".repeat(64);
        assert_eq!(
            ResourceStagedIndexCheckpoint::from_completed_facts(wrong_receipt)
                .expect_err("receipt digest drift rejected")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidStart
        );

        let mut wrong_items = baseline.clone();
        wrong_items.mechanical_input.items[0].item_id = "item-other".to_owned();
        assert_eq!(
            ResourceStagedIndexCheckpoint::from_completed_facts(wrong_items)
                .expect_err("item-set drift rejected")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidStart
        );

        let mut blocked = baseline;
        let generated = &mut blocked.fact_snapshot.classifications[0].generated;
        generated.status = yichen_contracts::ResourceIndexFieldValueStatus::Unknown;
        generated.classification_id = None;
        generated.confidence_basis_points = None;
        blocked.facts_receipt.fact_snapshot_sha256 = blocked
            .fact_snapshot
            .canonical_sha256()
            .expect("blocked digest");
        assert_eq!(
            ResourceStagedIndexCheckpoint::from_completed_facts(blocked)
                .expect_err("non-routable facts rejected")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidStart
        );
    }

    #[test]
    fn decoder_rejects_unknown_v3_fields_and_result_drift() {
        let checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-strict",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("玉响", "item-tamayura", "たまゆら", "01.mkv", "mkv"),
        ))
        .expect("start");
        let mut encoded = checkpoint.encode().expect("encode");
        encoded["unexpected"] = json!(true);
        assert_eq!(
            ResourceStagedIndexCheckpoint::decode(&encoded)
                .expect_err("unknown fields rejected")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint
        );

        let mut checkpoint = checkpoint;
        let (revision, step) = take_submit(&checkpoint);
        let output = query_plan_output(&checkpoint);
        checkpoint
            .apply_llm_output(revision, &step, output, TEST_TIME + 1)
            .expect("accepted");
        assert_eq!(
            checkpoint
                .apply_llm_output(1, &step, json!({"data": {"text": "{}"}}), TEST_TIME + 1)
                .expect_err("drift rejected")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::ResultDrift
        );
    }

    #[test]
    fn web_search_failures_are_durable_bounded_and_retry_the_same_action() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-search-failure-retry",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("玉响", "item-tamayura", "たまゆら", "01.mkv", "mkv"),
        ))
        .expect("start");
        let (first_revision, step_id, request) = advance_to_first_search(&mut checkpoint);

        for expected_count in 1..RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES {
            assert_eq!(
                checkpoint
                    .apply_web_search_failure(
                        checkpoint.state_revision,
                        &step_id,
                        "llm.web_search.rate_limited",
                        TEST_TIME + u64::from(expected_count),
                    )
                    .expect("retryable failure checkpointed"),
                ResourceStagedWebSearchFailureDisposition::RetryPending {
                    failure_count: expected_count,
                }
            );
            let recovered = ResourceStagedIndexCheckpoint::decode(
                &checkpoint.encode().expect("encode failed search"),
            )
            .expect("recover failed search");
            assert_eq!(recovered, checkpoint);
            assert!(matches!(
                recovered.next_action().expect("same search remains pending"),
                ResourceStagedIndexAction::WebSearch {
                    step_id: ref recovered_step,
                    request: ref recovered_request,
                    ..
                } if recovered_step == &step_id && recovered_request == &request
            ));
        }

        assert_eq!(
            checkpoint
                .apply_web_search_failure(
                    first_revision,
                    &step_id,
                    "llm.web_search.rate_limited",
                    TEST_TIME + 10,
                )
                .expect_err("stale revision rejected")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::CasConflict
        );
        assert_eq!(
            checkpoint
                .apply_web_search_failure(
                    checkpoint.state_revision,
                    &step_id,
                    "llm.web_search.rate_limited",
                    TEST_TIME + 20,
                )
                .expect("bounded no-result failure checkpointed"),
            ResourceStagedWebSearchFailureDisposition::Exhausted {
                failure_count: RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES,
            }
        );
        checkpoint
            .next_action()
            .expect("third search failure continues with the next action");
        assert_eq!(checkpoint.failure, None);
        let exhausted = checkpoint
            .searches
            .iter()
            .find(|search| search.step_id == step_id)
            .expect("exhausted search retained");
        assert_eq!(exhausted.exhausted_at_unix_ms, Some(TEST_TIME + 20));
        assert!(exhausted.result.is_none());
        let diagnostic = project_staged_search_diagnostic(&checkpoint, 0, exhausted)
            .expect("failed search diagnostic");
        assert_eq!(
            diagnostic.outcome,
            ResourceIndexReviewSearchOutcome::SearchFailed
        );
        assert_eq!(
            diagnostic.attempt_count,
            RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES
        );
        assert_eq!(
            diagnostic.last_error_code.as_deref(),
            Some("llm.web_search.rate_limited")
        );
        assert!(diagnostic.result_summaries.is_empty());
        let failed_coverage = checkpoint
            .search_coverage_receipts
            .iter()
            .find(|receipt| receipt.receipt_id == format!("{step_id}-coverage"))
            .expect("failed search coverage retained");
        assert_eq!(
            failed_coverage.outcome,
            ResourceFactSearchCoverageOutcome::SearchFailed
        );
        let mut targeted_failed_coverage = failed_coverage.clone();
        targeted_failed_coverage.purpose = ResourceFactSearchPurpose::LocalizedNames;
        targeted_failed_coverage.covered_field_ids = vec!["fact.aliases".to_owned()];
        targeted_failed_coverage
            .validate()
            .expect("failed targeted coverage remains structurally valid");
        assert!(!targeted_failed_coverage.covers(&targeted_failed_coverage.target, "fact.aliases"));
        ResourceStagedIndexCheckpoint::decode(
            &checkpoint.encode().expect("encode terminal search"),
        )
        .expect("recover terminal search");
    }

    #[test]
    fn successful_web_search_preserves_nonterminal_failure_history() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-search-failure-then-success",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("玉响", "item-tamayura", "たまゆら", "01.mkv", "mkv"),
        ))
        .expect("start");
        let (_, step_id, request) = advance_to_first_search(&mut checkpoint);
        checkpoint
            .apply_web_search_failure(
                checkpoint.state_revision,
                &step_id,
                "llm.web_search.rate_limited",
                TEST_TIME + 1,
            )
            .expect("failure checkpointed");
        checkpoint
            .apply_web_search_result(
                checkpoint.state_revision,
                &step_id,
                search_result(&request.query, 1),
            )
            .expect("later search succeeds");

        let search = checkpoint
            .searches
            .iter()
            .find(|search| search.step_id == step_id)
            .expect("search retained");
        assert!(search.result.is_some());
        assert_eq!(search.failure_count, 1);
        assert_eq!(
            search.last_error_code.as_deref(),
            Some("llm.web_search.rate_limited")
        );
        ResourceStagedIndexCheckpoint::decode(&checkpoint.encode().expect("encode recovery"))
            .expect("recover successful retry");
    }

    #[test]
    fn search_relevance_filters_evidence_without_rewriting_raw_checkpoint_result() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-search-relevance-filter",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, step_id, request) = advance_to_first_search(&mut checkpoint);
        let raw = LlmWebSearchResult {
            schema_version: "1.0".to_owned(),
            backend: LlmWebSearchBackend::LocalNoApi,
            provider: LlmWebSearchProvider::So360Html,
            query: request.query,
            results: vec![
                LlmWebSearchEntry {
                    rank: 1,
                    title: "中央处理器基础知识".to_owned(),
                    url: "https://example.com/generic-cpu".to_owned(),
                    snippet: "介绍处理器、主板和内存层级。".to_owned(),
                    published_at: None,
                },
                LlmWebSearchEntry {
                    rank: 2,
                    title: "CPU-Z | System information software | CPUID".to_owned(),
                    url: "https://www.cpuid.com/softwares/cpu-z.html".to_owned(),
                    snippet: "CPU-Z is system information software published by CPUID.".to_owned(),
                    published_at: None,
                },
            ],
            retrieved_at_unix_ms: TEST_TIME + 20,
            truncated: false,
        };
        checkpoint
            .apply_web_search_result(revision, &step_id, raw.clone())
            .expect("raw result accepted");

        assert_eq!(
            checkpoint.searches[0]
                .result
                .as_ref()
                .expect("raw result retained")
                .results
                .len(),
            2
        );
        assert_eq!(
            checkpoint.search_coverage_receipts[0].outcome,
            ResourceFactSearchCoverageOutcome::EvidenceFound
        );
        assert_eq!(checkpoint.search_coverage_receipts[0].result_count, 1);
        let evidence = checkpoint
            .broad_evidence_bundle()
            .expect("filtered evidence");
        assert_eq!(
            evidence.targets[0].allowed_urls,
            vec!["https://www.cpuid.com/softwares/cpu-z.html".to_owned()]
        );
        let diagnostic = project_staged_search_diagnostic(&checkpoint, 0, &checkpoint.searches[0])
            .expect("bounded search diagnostic");
        assert_eq!(
            diagnostic.query_origin,
            ResourceIndexReviewSearchQueryOrigin::ModelPlanned
        );
        assert_eq!(
            diagnostic.outcome,
            ResourceIndexReviewSearchOutcome::EvidenceFound
        );
        assert_eq!(diagnostic.evidence_accepted_result_count, 1);
        assert_eq!(diagnostic.rejected_result_count, 1);
        assert_eq!(
            diagnostic.result_summaries[0].disposition,
            ResourceIndexReviewSearchResultDisposition::Rejected
        );
        assert_eq!(
            diagnostic.result_summaries[0].reason_code.as_deref(),
            Some(RESOURCE_STAGED_SEARCH_REJECTED_OFF_TOPIC_CODE)
        );
        assert_eq!(
            diagnostic.result_summaries[1].disposition,
            ResourceIndexReviewSearchResultDisposition::EvidenceAccepted
        );
        assert_eq!(
            diagnostic.result_summaries[1].snippet,
            "CPU-Z is system information software published by CPUID."
        );

        let resumed = ResourceStagedIndexCheckpoint::decode(
            &checkpoint.encode().expect("relevance checkpoint"),
        )
        .expect("resume relevance checkpoint");
        let revision_before_replay = checkpoint.state_revision;
        assert_eq!(
            checkpoint
                .apply_web_search_result(1, &step_id, raw)
                .expect("raw result replay is idempotent"),
            ResourceStagedApplyDisposition::Idempotent
        );
        assert_eq!(checkpoint.state_revision, revision_before_replay);
        assert_eq!(resumed, checkpoint);
    }

    #[test]
    fn completed_checkpoint_projects_only_bounded_review_search_fields() {
        let checkpoint = complete_facts_only(
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
            "software_game",
        );
        let snapshot = checkpoint.fact_snapshot.as_ref().expect("fact snapshot");
        let unit = review_unit_for(&checkpoint);
        let diagnostics = project_resource_staged_search_diagnostics(&checkpoint, &unit, snapshot)
            .expect("completed search projection");

        assert_eq!(diagnostics.origin_run_id, checkpoint.run_id);
        assert_eq!(
            diagnostics.source_fingerprint_sha256,
            checkpoint.source_fingerprint
        );
        assert_eq!(
            diagnostics.total_search_count,
            u32::try_from(checkpoint.searches.len()).expect("bounded search count")
        );
        assert_eq!(diagnostics.omitted_search_count, 0);
        assert!(!diagnostics.searches.is_empty());
        diagnostics
            .validate_against(&unit, snapshot)
            .expect("review binding");
        let encoded = serde_json::to_string(&diagnostics).expect("diagnostic JSON");
        for forbidden in [
            "\"prompt\"",
            "\"output\"",
            "\"input\"",
            "\"api_key\"",
            "\"authorization\"",
            "\"page_content\"",
        ] {
            assert!(
                !encoded.contains(forbidden),
                "projection leaked forbidden field {forbidden}"
            );
        }
    }

    #[test]
    fn unrelated_cpu_result_cannot_support_a_known_cpu_z_fact() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-unrelated-known-rejected",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, step_id, request) = advance_to_first_search(&mut checkpoint);
        let generic_url = "https://example.com/generic-cpu";
        checkpoint
            .apply_web_search_result(
                revision,
                &step_id,
                LlmWebSearchResult {
                    schema_version: "1.0".to_owned(),
                    backend: LlmWebSearchBackend::LocalNoApi,
                    provider: LlmWebSearchProvider::So360Html,
                    query: request.query,
                    results: vec![LlmWebSearchEntry {
                        rank: 1,
                        title: "CPU architecture and processor hierarchy".to_owned(),
                        url: generic_url.to_owned(),
                        snippet: "A generic description of central processing units.".to_owned(),
                        published_at: None,
                    }],
                    retrieved_at_unix_ms: TEST_TIME + 30,
                    truncated: false,
                },
            )
            .expect("raw generic result retained");
        assert_eq!(
            checkpoint.search_coverage_receipts[0].outcome,
            ResourceFactSearchCoverageOutcome::NoSearchResults
        );
        assert_eq!(checkpoint.search_coverage_receipts[0].result_count, 0);
        let diagnostic = project_staged_search_diagnostic(&checkpoint, 0, &checkpoint.searches[0])
            .expect("all-rejected diagnostic");
        assert_eq!(
            diagnostic.outcome,
            ResourceIndexReviewSearchOutcome::AllResultsRejected
        );
        assert_eq!(diagnostic.evidence_accepted_result_count, 0);
        assert_eq!(diagnostic.rejected_result_count, 1);
        assert_eq!(
            diagnostic.result_summaries[0].disposition,
            ResourceIndexReviewSearchResultDisposition::Rejected
        );

        let batch_index = checkpoint
            .fact_value_batches
            .iter()
            .position(|batch| batch.llm.pending_request.is_some())
            .expect("pending fact batch");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                fact_values_output(&checkpoint),
                TEST_TIME + 31,
            )
            .expect("unsupported known value is canonicalized safely");
        let generated = checkpoint.fact_value_batches[batch_index]
            .values
            .as_ref()
            .expect("accepted fact assembly")
            .generated_values
            .first()
            .expect("generated fact");
        assert_eq!(
            generated.value.status,
            ResourceIndexFieldValueStatus::Unknown
        );
        assert!(generated.value.evidence_urls.is_empty());
        assert!(
            checkpoint
                .broad_evidence_bundle()
                .expect("empty filtered evidence")
                .targets[0]
                .allowed_urls
                .is_empty()
        );
    }

    #[test]
    fn targeted_search_accepts_a_verified_authority_host_without_repeating_cpu_z() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-targeted-authority-host",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, broad_step, request) = advance_to_first_search(&mut checkpoint);
        checkpoint
            .apply_web_search_result(
                revision,
                &broad_step,
                LlmWebSearchResult {
                    schema_version: "1.0".to_owned(),
                    backend: LlmWebSearchBackend::LocalNoApi,
                    provider: LlmWebSearchProvider::So360Html,
                    query: request.query,
                    results: vec![LlmWebSearchEntry {
                        rank: 1,
                        title: "CPU-Z | System information software | CPUID".to_owned(),
                        url: "https://www.cpuid.com/softwares/cpu-z.html".to_owned(),
                        snippet: "CPU-Z CPUZ United States software CPUID 2.16 English Test value; published 2026-07-23.".to_owned(),
                        published_at: None,
                    }],
                    retrieved_at_unix_ms: TEST_TIME + 1,
                    truncated: false,
                },
            )
            .expect("broad authority result");
        complete_base_fact_value_batches_with_statuses(
            &mut checkpoint,
            TEST_TIME + 10,
            &[("fact.origin_regions", "unknown")],
        );
        let targeted_index = checkpoint
            .searches
            .iter()
            .position(|search| search.purpose == ResourceFactSearchPurpose::IdentityAuthority)
            .expect("targeted authority search");
        let targeted = checkpoint.searches[targeted_index].clone();
        assert!(targeted.request.query.contains("CPUID"));
        let privacy = LlmWebSearchResult {
            schema_version: "1.0".to_owned(),
            backend: LlmWebSearchBackend::LocalNoApi,
            provider: LlmWebSearchProvider::So360Html,
            query: targeted.request.query.clone(),
            results: vec![LlmWebSearchEntry {
                rank: 1,
                title: "Privacy policy | CPUID".to_owned(),
                url: "https://www.cpuid.com/privacy-policy.html".to_owned(),
                snippet: "CPUID EURL is located in Dunkerque, France.".to_owned(),
                published_at: None,
            }],
            retrieved_at_unix_ms: TEST_TIME + 100,
            truncated: false,
        };
        assert_eq!(
            filtered_search_result_at(&checkpoint, targeted_index, &privacy)
                .expect("authority result filtering")
                .results
                .len(),
            1
        );
        checkpoint
            .apply_web_search_result(checkpoint.state_revision, &targeted.step_id, privacy)
            .expect("verified authority host result");
        let receipt = checkpoint
            .search_coverage_receipts
            .iter()
            .find(|receipt| receipt.receipt_id == format!("{}-coverage", targeted.step_id))
            .expect("targeted receipt");
        assert_eq!(
            receipt.outcome,
            ResourceFactSearchCoverageOutcome::EvidenceFound
        );
        assert_eq!(receipt.result_count, 1);
    }

    #[test]
    fn download_host_is_not_promoted_to_authority_by_a_prior_name_match() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-download-host-is-not-authority",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, broad_step, request) = advance_to_first_search(&mut checkpoint);
        checkpoint
            .apply_web_search_result(
                revision,
                &broad_step,
                LlmWebSearchResult {
                    schema_version: "1.0".to_owned(),
                    backend: LlmWebSearchBackend::LocalNoApi,
                    provider: LlmWebSearchProvider::So360Html,
                    query: request.query,
                    results: vec![LlmWebSearchEntry {
                        rank: 1,
                        title: "CPU-Z download".to_owned(),
                        url: "https://www.onlinedown.net/soft/123.html".to_owned(),
                        snippet: "CPU-Z software by CPUID; United States; English; version 2.16."
                            .to_owned(),
                        published_at: None,
                    }],
                    retrieved_at_unix_ms: TEST_TIME + 1,
                    truncated: false,
                },
            )
            .expect("broad download result");
        complete_base_fact_value_batches_with_statuses(
            &mut checkpoint,
            TEST_TIME + 10,
            &[("fact.origin_regions", "unknown")],
        );
        let targeted_index = checkpoint
            .searches
            .iter()
            .position(|search| search.purpose == ResourceFactSearchPurpose::IdentityAuthority)
            .expect("targeted authority search");
        let targeted = &checkpoint.searches[targeted_index];
        let generic_download_page = LlmWebSearchResult {
            schema_version: "1.0".to_owned(),
            backend: LlmWebSearchBackend::LocalNoApi,
            provider: LlmWebSearchProvider::So360Html,
            query: targeted.request.query.clone(),
            results: vec![LlmWebSearchEntry {
                rank: 1,
                title: "Privacy policy".to_owned(),
                url: "https://www.onlinedown.net/help/privacy.html".to_owned(),
                snippet: "General download service policy.".to_owned(),
                published_at: None,
            }],
            retrieved_at_unix_ms: TEST_TIME + 100,
            truncated: false,
        };
        assert!(
            filtered_search_result_at(&checkpoint, targeted_index, &generic_download_page)
                .expect("download result filtering")
                .results
                .is_empty()
        );
    }

    #[test]
    fn cpu_z_identity_queries_are_exact_focused_and_not_overloaded() {
        assert!(strong_search_anchor("CPU-Z"));
        assert!(!strong_search_anchor("CPU"));
        let creator_query = targeted_search_query(
            "CPU-Z",
            None,
            Some("software"),
            ResourceFactSearchPurpose::IdentityAuthority,
            &["fact.creators".to_owned()],
        );
        assert!(creator_query.starts_with("\"CPU-Z\" "));
        for facet in ["开发者", "作者", "开发商"] {
            assert!(
                creator_query.contains(facet),
                "missing {facet} in {creator_query}"
            );
        }
        assert!(!creator_query.contains("国家"));
        assert!(!creator_query.contains("资源类型"));

        let combined_query = targeted_search_query(
            "CPU-Z",
            None,
            Some("software"),
            ResourceFactSearchPurpose::IdentityAuthority,
            &["fact.creators".to_owned(), "fact.origin_regions".to_owned()],
        );
        assert_eq!(combined_query, "\"CPU-Z\" 开发公司 哪国 开发者 作者");
        assert!(!combined_query.contains("publisher"));
        assert!(!combined_query.contains("resource type"));

        let publication_query = targeted_search_query(
            "The Rust Programming Language",
            None,
            Some("book"),
            ResourceFactSearchPurpose::IdentityAuthority,
            &["fact.creators".to_owned(), "fact.origin_regions".to_owned()],
        );
        assert_eq!(
            publication_query,
            "\"The Rust Programming Language\" 作者 出版社 来源国家"
        );
        assert!(!publication_query.contains("开发公司"));

        let identity_query = targeted_search_query(
            "CPU-Z",
            Some("CPUID"),
            Some("software"),
            ResourceFactSearchPurpose::IdentityAuthority,
            &[
                "fact.origin_regions".to_owned(),
                "fact.resource_type".to_owned(),
            ],
        );
        assert!(identity_query.starts_with("\"CPU-Z\" CPUID "));
        for facet in ["来源", "国家", "地区", "资源类型"] {
            assert!(
                identity_query.contains(facet),
                "missing {facet} in {identity_query}"
            );
        }
        assert!(!identity_query.contains("开发者"));
        assert!(!identity_query.contains("作者"));
    }

    #[test]
    fn legacy_search_checkpoint_defaults_failure_metadata() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-legacy-search-failure-fields",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("玉响", "item-tamayura", "たまゆら", "01.mkv", "mkv"),
        ))
        .expect("start");
        advance_to_first_search(&mut checkpoint);
        let mut encoded = checkpoint.encode().expect("encode");
        let search = encoded["searches"][0]
            .as_object_mut()
            .expect("encoded search object");
        search.remove("failure_count");
        search.remove("last_error_code");
        search.remove("query_origin");

        let decoded =
            ResourceStagedIndexCheckpoint::decode(&encoded).expect("legacy search checkpoint");
        assert_eq!(decoded.searches[0].failure_count, 0);
        assert_eq!(decoded.searches[0].last_error_code, None);
        assert_eq!(
            decoded.searches[0].query_origin,
            ResourceIndexReviewSearchQueryOrigin::LegacyUnknown
        );
    }

    #[test]
    fn checkpoint_rejects_tampered_web_search_failure_metadata() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-tampered-search-failure",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("玉响", "item-tamayura", "たまゆら", "01.mkv", "mkv"),
        ))
        .expect("start");
        let (_, step_id, _) = advance_to_first_search(&mut checkpoint);

        checkpoint.searches[0].failure_count = 1;
        assert_eq!(
            checkpoint
                .validate()
                .expect_err("positive count requires an error code")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint
        );
        checkpoint.searches[0].last_error_code = Some("llm.web_search.rate_limited".to_owned());
        checkpoint.searches[0].failure_count =
            RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES.saturating_add(1);
        assert_eq!(
            checkpoint
                .validate()
                .expect_err("failure count is bounded")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint
        );
        checkpoint.searches[0].failure_count = RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES;
        checkpoint.failure = Some(ResourceStagedTerminalFailure {
            step_id,
            code: "llm.web_search.runtime_unavailable".to_owned(),
            diagnostic: None,
        });
        assert_eq!(
            checkpoint
                .validate()
                .expect_err("terminal failure must match the exhausted search")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint
        );
    }

    #[test]
    fn broad_only_absence_becomes_unknown_then_targeted_coverage_allows_it() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-targeted-alias-search",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 10,
            )
            .expect("query plan");
        complete_searches(&mut checkpoint);
        complete_base_fact_value_batches_with_statuses(
            &mut checkpoint,
            TEST_TIME + 100,
            &[("fact.aliases", "not_available")],
        );

        assert_eq!(checkpoint.searches.len(), 2);
        let targeted = &checkpoint.searches[1];
        assert_eq!(targeted.purpose, ResourceFactSearchPurpose::LocalizedNames);
        assert_eq!(targeted.covered_field_ids, vec!["fact.aliases"]);
        assert!(targeted.result.is_none());
        assert!(checkpoint.fact_values.is_none());
        let broad_aliases = checkpoint
            .fact_value_batches
            .iter()
            .find_map(|batch| {
                batch
                    .values
                    .as_ref()?
                    .generated_values
                    .iter()
                    .find(|generated| generated.value.field_id == "fact.aliases")
            })
            .expect("broad aliases value");
        assert_eq!(
            broad_aliases.value.status,
            ResourceIndexFieldValueStatus::Unknown
        );

        complete_searches(&mut checkpoint);
        assert_eq!(checkpoint.search_coverage_receipts.len(), 2);
        let target = ResourceFactTarget {
            scope: crate::fact_stage::ResourceFactTargetScope::Item,
            item_id: Some("item-cpuz".to_owned()),
        };
        assert!(checkpoint.search_coverage_receipts[1].covers(&target, "fact.aliases"));
        assert_eq!(
            checkpoint
                .fact_value_batches
                .iter()
                .filter(|batch| {
                    batch
                        .prepared
                        .request
                        .step_id
                        .contains("-fact-values-refinement-")
                })
                .count(),
            1
        );

        let encoded = checkpoint.encode().expect("encode targeted checkpoint");
        checkpoint =
            ResourceStagedIndexCheckpoint::decode(&encoded).expect("targeted checkpoint resumes");
        let (revision, step) = take_submit(&checkpoint);
        let output =
            fact_values_output_with_statuses(&checkpoint, &[("fact.aliases", "not_available")]);
        checkpoint
            .apply_llm_output(revision, &step, output, TEST_TIME + 300)
            .expect("covered absence accepted");

        let aliases = checkpoint
            .fact_values
            .as_ref()
            .expect("merged values")
            .verified_facts
            .targets
            .iter()
            .find(|candidate| candidate.item_id.as_deref() == Some("item-cpuz"))
            .and_then(|target| {
                target
                    .fields
                    .iter()
                    .find(|field| field.field_id == "fact.aliases")
            })
            .expect("aliases");
        assert_eq!(aliases.status, ResourceIndexFieldValueStatus::NotAvailable);
        assert!(aliases.values.is_empty());
    }

    #[test]
    fn translated_name_unknown_creates_one_focused_targeted_search() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-distinct-localized-name-searches",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical(
                "Dark Souls",
                "item-dark-souls",
                "DARK SOULS",
                "game",
                "directory",
            ),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 10,
            )
            .expect("identity gate");
        let (_, broad_step, _) = advance_to_first_search(&mut checkpoint);
        for attempt in 1..=RESOURCE_STAGED_INDEX_MAX_WEB_SEARCH_FAILURES {
            checkpoint
                .apply_web_search_failure(
                    checkpoint.state_revision,
                    &broad_step,
                    "llm.web_search.upstream_unavailable",
                    TEST_TIME + 10 + u64::from(attempt),
                )
                .expect("broad search failure recorded");
        }
        let mut offset = 0_u64;
        while checkpoint.fact_value_batches.iter().any(|batch| {
            !batch
                .prepared
                .request
                .step_id
                .contains("-fact-values-refinement-")
                && batch.values.is_none()
        }) {
            let (revision, step) = take_submit(&checkpoint);
            let output = unknown_fact_values_output_without_search_evidence(&checkpoint);
            checkpoint
                .apply_llm_output(revision, &step, output, TEST_TIME + 100 + offset)
                .expect("unknown base facts remain eligible for targeted search");
            offset += 1;
        }

        let localized = checkpoint
            .searches
            .iter()
            .filter(|search| {
                search.purpose == ResourceFactSearchPurpose::LocalizedNames
                    && search.covered_field_ids == ["fact.translated_names"]
            })
            .collect::<Vec<_>>();
        assert_eq!(localized.len(), 1);
        assert_eq!(
            localized[0].covered_field_ids,
            vec!["fact.translated_names".to_owned()]
        );
        assert!(
            localized[0]
                .request
                .query
                .contains("official translated localized romanized title")
        );

        complete_searches(&mut checkpoint);
        let localized_receipts = checkpoint
            .search_coverage_receipts
            .iter()
            .filter(|receipt| {
                receipt.purpose == ResourceFactSearchPurpose::LocalizedNames
                    && receipt.covered_field_ids == ["fact.translated_names"]
            })
            .collect::<Vec<_>>();
        assert_eq!(localized_receipts.len(), 1);
    }

    #[test]
    fn multiple_targeted_refinements_rebuild_following_prompts_without_invalidating_checkpoint() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-multiple-targeted-refinements",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpu-z_2.16-cn.zip", "zip"),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 10,
            )
            .expect("identity gate");
        complete_searches(&mut checkpoint);
        complete_base_fact_value_batches_with_statuses(
            &mut checkpoint,
            TEST_TIME + 100,
            &[
                ("fact.origin_regions", "unknown"),
                ("fact.official_original_names", "unknown"),
                ("fact.translated_names", "unknown"),
                ("fact.aliases", "unknown"),
                ("fact.resource_type", "unknown"),
                ("fact.edition_identifiers", "unknown"),
                ("fact.release_date", "unknown"),
                ("fact.languages", "unknown"),
            ],
        );
        complete_searches(&mut checkpoint);

        let refinement_steps = checkpoint
            .fact_value_batches
            .iter()
            .filter(|batch| {
                batch
                    .prepared
                    .request
                    .step_id
                    .contains("-fact-values-refinement-")
            })
            .count();
        assert!(
            refinement_steps >= 3,
            "fixture must exercise multiple sequential refinement prompts"
        );

        for expected_field in ["fact.origin_regions", "fact.official_original_names"] {
            let pending_field = checkpoint
                .fact_value_batches
                .iter()
                .find(|batch| batch.llm.pending_request.is_some())
                .and_then(|batch| batch.prepared.spec.field_ids.first())
                .expect("pending refinement field");
            assert_eq!(pending_field, expected_field);
            let (revision, step) = take_submit(&checkpoint);
            let output =
                fact_values_output_with_statuses(&checkpoint, &[(expected_field, "unknown")]);
            checkpoint
                .apply_llm_output(revision, &step, output, TEST_TIME + 300)
                .expect("unknown refinement accepted");
        }
        let pending_field = checkpoint
            .fact_value_batches
            .iter()
            .find(|batch| batch.llm.pending_request.is_some())
            .and_then(|batch| batch.prepared.spec.field_ids.first())
            .expect("third pending refinement field");
        assert_eq!(pending_field, "fact.translated_names");
        let evidence_urls = checkpoint
            .searches
            .iter()
            .filter_map(|search| search.result.as_ref())
            .flat_map(|result| result.results.iter())
            .map(|entry| entry.url.clone())
            .collect::<Vec<_>>();
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                model_output(json!({
                    "schema_id": crate::fact_stage::RESOURCE_FACT_VALUES_SCHEMA_ID,
                    "schema_version": crate::fact_stage::RESOURCE_FACT_STAGE_SCHEMA_VERSION,
                    "targets": [{
                        "scope": "item",
                        "item_id": "item-cpuz",
                        "fields": [{
                            "field_id": "fact.translated_names",
                            "status": "known",
                            "values": ["CPU-Z"],
                            "evidence_urls": evidence_urls,
                        }],
                    }],
                })),
                TEST_TIME + 302,
            )
            .expect("multi-citation translated-name refinement accepted");

        complete_fact_value_batches(&mut checkpoint, TEST_TIME + 300);
        checkpoint
            .validate()
            .expect("all rebuilt refinement prompts remain valid");
        ResourceStagedIndexCheckpoint::decode(
            &checkpoint
                .encode()
                .expect("encode completed multi-refinement checkpoint"),
        )
        .expect("completed multi-refinement checkpoint resumes");
    }

    #[test]
    fn conflict_and_confirmation_also_request_targeted_searches() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-targeted-search-for-ambiguous-facts",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical(
                "Dark Souls",
                "item-dark-souls",
                "DARK SOULS",
                "game",
                "directory",
            ),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 10,
            )
            .expect("identity gate");
        complete_searches(&mut checkpoint);
        complete_base_fact_value_batches_with_statuses(
            &mut checkpoint,
            TEST_TIME + 100,
            &[
                ("fact.translated_names", "conflict"),
                ("fact.release_date", "needs_confirmation"),
            ],
        );

        assert!(checkpoint.searches.iter().any(|search| {
            search.purpose == ResourceFactSearchPurpose::LocalizedNames
                && search.covered_field_ids == ["fact.translated_names"]
        }));
        assert!(checkpoint.searches.iter().any(|search| {
            search.purpose == ResourceFactSearchPurpose::EditionRelease
                && search
                    .covered_field_ids
                    .contains(&"fact.release_date".to_owned())
        }));
    }

    #[test]
    fn targeted_searches_cover_every_unresolved_merged_focus_within_the_bounded_budget() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-targeted-search-cap",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 10,
            )
            .expect("query plan");
        complete_searches(&mut checkpoint);
        complete_base_fact_value_batches_with_statuses(
            &mut checkpoint,
            TEST_TIME + 100,
            &[
                ("fact.origin_regions", "unknown"),
                ("fact.translated_names", "unknown"),
                ("fact.edition_identifiers", "unknown"),
                ("fact.resource_type", "unknown"),
                ("fact.aliases", "unknown"),
                ("fact.languages", "unknown"),
            ],
        );

        assert_eq!(checkpoint.searches.len(), 6);
        assert!(
            checkpoint.searches.len()
                <= crate::fact_stage::RESOURCE_FACT_STAGE_MAX_SEARCHES_PER_ITEM
        );
        let purposes = checkpoint
            .searches
            .iter()
            .map(|search| search.purpose)
            .collect::<BTreeSet<_>>();
        assert!(purposes.contains(&ResourceFactSearchPurpose::BroadIdentity));
        assert!(purposes.contains(&ResourceFactSearchPurpose::IdentityAuthority));
        assert!(purposes.contains(&ResourceFactSearchPurpose::LocalizedNames));
        assert!(purposes.contains(&ResourceFactSearchPurpose::EditionRelease));
        assert!(purposes.contains(&ResourceFactSearchPurpose::ContentLanguage));
        assert!(!purposes.contains(&ResourceFactSearchPurpose::ClassificationDisambiguation));
        let identity = checkpoint
            .searches
            .iter()
            .find(|search| search.purpose == ResourceFactSearchPurpose::IdentityAuthority)
            .expect("identity-authority search");
        assert!(
            identity
                .covered_field_ids
                .contains(&"fact.origin_regions".to_owned())
        );
        assert!(
            identity
                .covered_field_ids
                .contains(&"fact.resource_type".to_owned())
        );
        ResourceStagedIndexCheckpoint::decode(
            &checkpoint.encode().expect("encode bounded searches"),
        )
        .expect("pending bounded searches are recoverable");
    }

    #[test]
    fn conflict_and_confirmation_schedule_only_their_targeted_searches() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-no-purposeless-searches",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 10,
            )
            .expect("query plan");
        complete_searches(&mut checkpoint);
        complete_base_fact_value_batches_with_statuses(
            &mut checkpoint,
            TEST_TIME + 100,
            &[
                ("fact.aliases", "conflict"),
                ("fact.languages", "needs_confirmation"),
            ],
        );

        assert_eq!(checkpoint.searches.len(), 3);
        assert!(
            checkpoint
                .searches
                .iter()
                .any(|search| { search.purpose == ResourceFactSearchPurpose::BroadIdentity })
        );
        assert!(checkpoint.searches.iter().any(|search| {
            search.purpose == ResourceFactSearchPurpose::LocalizedNames
                && search.covered_field_ids == ["fact.aliases"]
        }));
        assert!(checkpoint.searches.iter().any(|search| {
            search.purpose == ResourceFactSearchPurpose::ContentLanguage
                && search.covered_field_ids == ["fact.languages"]
        }));
        assert!(
            checkpoint.fact_values.is_none(),
            "ambiguous facts remain provisional until their targeted searches complete"
        );
    }

    #[test]
    fn checkpoint_rejects_tampered_search_coverage_receipt() {
        let mut checkpoint = ResourceStagedIndexCheckpoint::new_stage1(start(
            "run-tampered-search-coverage",
            ResourceIndexStageExecutionMode::FactsOnly,
            mechanical("CPU-Z", "item-cpuz", "CPU-Z", "cpuz.exe", "exe"),
        ))
        .expect("start");
        let (revision, step) = take_submit(&checkpoint);
        checkpoint
            .apply_llm_output(
                revision,
                &step,
                query_plan_output(&checkpoint),
                TEST_TIME + 10,
            )
            .expect("query plan");
        complete_searches(&mut checkpoint);
        complete_base_fact_value_batches_with_statuses(
            &mut checkpoint,
            TEST_TIME + 100,
            &[("fact.aliases", "unknown")],
        );
        complete_searches(&mut checkpoint);

        checkpoint.search_coverage_receipts[1].covered_field_ids =
            vec!["fact.languages".to_owned()];
        assert_eq!(
            checkpoint
                .validate()
                .expect_err("receipt drift rejected")
                .kind(),
            ResourceStagedIndexRuntimeErrorKind::InvalidCheckpoint
        );
    }
}
