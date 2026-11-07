//! Durable, provider-neutral checkpoint envelope for the Resource DAG runner.
//!
//! The outer batch owns the immutable compiled plans. This envelope stores only
//! the concrete work selected from those plans, each node's frozen Workbench
//! route, validated partial outputs, and the current resumable cursor.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use yichen_contracts::{
    LlmToolboxOperation, LlmToolboxRoute, LlmToolboxSubmitRequest, LlmWebSearchResult,
    RESOURCE_INDEX_MAX_MAX_OUTPUT_TOKENS, ResourceIndexFactSnapshot, ResourceIndexFactsReceipt,
    ResourceIndexModelBindingIntent, ResourceIndexPipelineBatchSnapshot,
    ResourceIndexPipelineCompiledPlan, ResourceIndexPipelineCompiledStep,
    ResourceIndexPipelineFieldProducer, ResourceIndexPipelineNodeKind, ResourceIndexPipelineRole,
    ResourceIndexStageExecutionMode, ResourceIndexStageReceiptStatus, ResourceManagerResourceItem,
};
pub use yichen_contracts::{
    RESOURCE_INDEX_PIPELINE_CHECKPOINT_FIXED_OVERHEAD_MAX_BYTES,
    RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES, RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID,
    RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION, RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK,
    RESOURCE_MANAGER_INDEX_LEGACY_LOGICAL_LLM_MAX_CALLS as RESOURCE_INDEX_STAGED_LEGACY_LOGICAL_LLM_MAX_CALLS,
    RESOURCE_MANAGER_INDEX_LOGICAL_LLM_MAX_CALLS as RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS,
};

use crate::{
    ResourceIndexClassificationDecision, ResourceIndexFieldValue, ResourceIndexFieldValueStatus,
    ResourceIndexItemClassificationResolution, ResourceIndexItemNodeBatchOutput,
    ResourceIndexNodeFieldOutput, project_local_pipeline_field_value,
    validate_pipeline_node_field_values,
};

#[cfg(test)]
use crate::RESOURCE_INDEX_PIPELINE_FIELD_OUTPUT_MAX_BYTES;

pub const RESOURCE_INDEX_PIPELINE_ENGINE_VERSION: u16 = 2;
pub const RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION: u16 = 3;
const RESOURCE_INDEX_STAGED_SUBMISSION_RETRY_MARKER: &str = "-submit-retry-";

pub const RESOURCE_INDEX_PIPELINE_CHECKPOINT_INVALID_CODE: &str =
    "resource.index_pipeline_checkpoint_invalid";
pub const RESOURCE_INDEX_PIPELINE_ENGINE_UNSUPPORTED_CODE: &str =
    "resource.index_pipeline_engine_unsupported";
pub const RESOURCE_INDEX_PIPELINE_ENGINE_UNKNOWN_CODE: &str =
    "resource.index_pipeline_engine_unknown";

#[must_use]
pub fn resource_index_submission_semantic_step_id(step_id: &str) -> &str {
    resource_index_submission_semantic_step_id_with_limit(
        step_id,
        RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS,
    )
}

#[must_use]
pub fn resource_index_legacy_submission_semantic_step_id(step_id: &str) -> &str {
    resource_index_submission_semantic_step_id_with_limit(
        step_id,
        RESOURCE_INDEX_STAGED_LEGACY_LOGICAL_LLM_MAX_CALLS,
    )
}

fn resource_index_submission_semantic_step_id_with_limit(step_id: &str, max_calls: u32) -> &str {
    let Some((semantic, suffix)) =
        step_id.rsplit_once(RESOURCE_INDEX_STAGED_SUBMISSION_RETRY_MARKER)
    else {
        return step_id;
    };
    if suffix
        .parse::<u32>()
        .is_ok_and(|call| (2..=max_calls).contains(&call))
    {
        semantic
    } else {
        step_id
    }
}

#[must_use]
pub fn resource_index_logical_llm_step_id(step_id: &str) -> &str {
    let semantic = resource_index_legacy_submission_semantic_step_id(step_id);
    let Some((logical, repair)) = semantic.rsplit_once("-repair-") else {
        return semantic;
    };
    if repair
        .parse::<u32>()
        .is_ok_and(|value| (1..RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS).contains(&value))
    {
        logical
    } else {
        semantic
    }
}

/// Converts the historical generation-wide counter to the per-logical-call
/// counter used by explicit staged runs. New receipts already store the
/// bounded value; older receipts can be recovered from their semantic repair
/// suffix without replaying completed nodes.
#[must_use]
pub fn resource_index_effective_logical_llm_previous_started_steps(
    step_id: &str,
    recorded_previous_started_steps: u32,
) -> u32 {
    if recorded_previous_started_steps < RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS {
        return recorded_previous_started_steps;
    }
    if resource_index_legacy_submission_semantic_step_id(step_id) != step_id
        && step_id.ends_with(&format!(
            "{RESOURCE_INDEX_STAGED_SUBMISSION_RETRY_MARKER}{}",
            RESOURCE_INDEX_STAGED_LEGACY_LOGICAL_LLM_MAX_CALLS
        ))
        && recorded_previous_started_steps
            == RESOURCE_INDEX_STAGED_LEGACY_LOGICAL_LLM_MAX_CALLS.saturating_sub(1)
    {
        return recorded_previous_started_steps;
    }
    resource_index_legacy_submission_semantic_step_id(step_id)
        .rsplit_once("-repair-")
        .and_then(|(_, suffix)| suffix.parse::<u32>().ok())
        .filter(|attempt| (1..RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS).contains(attempt))
        .unwrap_or(0)
}

#[must_use]
pub fn resource_index_effective_logical_llm_previous_step_ids(
    step_id: &str,
    recorded_previous_started_steps: u32,
    recorded_previous_step_ids: &[String],
) -> Vec<String> {
    if recorded_previous_started_steps < RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS {
        return recorded_previous_step_ids.to_vec();
    }
    if resource_index_legacy_submission_semantic_step_id(step_id) != step_id
        && step_id.ends_with(&format!(
            "{RESOURCE_INDEX_STAGED_SUBMISSION_RETRY_MARKER}{}",
            RESOURCE_INDEX_STAGED_LEGACY_LOGICAL_LLM_MAX_CALLS
        ))
        && recorded_previous_started_steps
            == RESOURCE_INDEX_STAGED_LEGACY_LOGICAL_LLM_MAX_CALLS.saturating_sub(1)
    {
        return recorded_previous_step_ids.to_vec();
    }
    let previous_started_steps = resource_index_effective_logical_llm_previous_started_steps(
        step_id,
        recorded_previous_started_steps,
    );
    let root = resource_index_logical_llm_step_id(step_id);
    (0..previous_started_steps)
        .map(|index| {
            if index == 0 {
                root.to_owned()
            } else {
                format!("{root}-repair-{index}")
            }
        })
        .collect()
}

pub fn resource_index_submission_retry_step_id(
    semantic_step_id: &str,
    call_number: u32,
) -> Result<String, &'static str> {
    if !(2..=RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS).contains(&call_number)
        || resource_index_submission_semantic_step_id(semantic_step_id) != semantic_step_id
    {
        return Err("resource.index_staged_submission_retry_invalid");
    }
    Ok(format!(
        "{semantic_step_id}{RESOURCE_INDEX_STAGED_SUBMISSION_RETRY_MARKER}{call_number}"
    ))
}

/// Builds the next physical provider attempt for one unchanged semantic
/// request. The transformation is deterministic so storage and recovery can
/// authenticate the exact expanded output-token budget. Workbench scheduling
/// remains Workbench-owned.
pub fn resource_index_advance_submission_retry_request(
    request: &LlmToolboxSubmitRequest,
    call_number: u32,
) -> Result<LlmToolboxSubmitRequest, &'static str> {
    let semantic_step_id = resource_index_submission_semantic_step_id(&request.step_id);
    let previous_call_number = if semantic_step_id == request.step_id {
        1
    } else {
        request
            .step_id
            .rsplit_once(RESOURCE_INDEX_STAGED_SUBMISSION_RETRY_MARKER)
            .and_then(|(_, suffix)| suffix.parse::<u32>().ok())
            .ok_or("resource.index_staged_submission_retry_invalid")?
    };
    if call_number != previous_call_number.saturating_add(1)
        || call_number > RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS
    {
        return Err("resource.index_staged_submission_retry_invalid");
    }

    let (numerator, denominator) = match call_number {
        2 => (3_u64, 2_u64),
        3 => (4_u64, 3_u64),
        _ => return Err("resource.index_staged_submission_retry_invalid"),
    };
    let mut next = request.clone();
    next.step_id = resource_index_submission_retry_step_id(semantic_step_id, call_number)?;
    let parameters = next
        .parameters
        .as_object_mut()
        .ok_or("resource.index_staged_submission_retry_invalid")?;
    let max_tokens = parameters
        .get("max_tokens")
        .and_then(serde_json::Value::as_u64)
        .ok_or("resource.index_staged_submission_retry_invalid")?;
    let expanded_tokens = max_tokens
        .saturating_mul(numerator)
        .div_ceil(denominator)
        .min(u64::from(RESOURCE_INDEX_MAX_MAX_OUTPUT_TOKENS));
    parameters.insert(
        "max_tokens".to_owned(),
        serde_json::Value::from(expanded_tokens),
    );
    next.validate_external()
        .map_err(|_| "resource.index_staged_submission_retry_invalid")?;
    Ok(next)
}

/// Accepts only the semantic request itself or one of its deterministic
/// physical retry variants.
#[must_use]
pub fn resource_index_request_matches_submission_variant(
    semantic_request: &LlmToolboxSubmitRequest,
    candidate: &LlmToolboxSubmitRequest,
) -> bool {
    if semantic_request == candidate {
        return true;
    }
    if resource_index_submission_semantic_step_id(&semantic_request.step_id)
        != semantic_request.step_id
        || resource_index_submission_semantic_step_id(&candidate.step_id)
            != semantic_request.step_id
    {
        return false;
    }
    let Some(call_number) = candidate
        .step_id
        .rsplit_once(RESOURCE_INDEX_STAGED_SUBMISSION_RETRY_MARKER)
        .and_then(|(_, suffix)| suffix.parse::<u32>().ok())
        .filter(|call| (2..=RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS).contains(call))
    else {
        return false;
    };
    let mut expected = semantic_request.clone();
    for next_call in 2..=call_number {
        let Ok(next) = resource_index_advance_submission_retry_request(&expected, next_call) else {
            return false;
        };
        expected = next;
    }
    expected == *candidate
}

/// Read/recovery compatibility for requests persisted before physical retries
/// began expanding token and timeout budgets. It never constructs new work.
#[must_use]
pub fn resource_index_request_matches_legacy_submission_variant(
    semantic_request: &LlmToolboxSubmitRequest,
    candidate: &LlmToolboxSubmitRequest,
) -> bool {
    if resource_index_submission_semantic_step_id(&semantic_request.step_id)
        != semantic_request.step_id
        || resource_index_legacy_submission_semantic_step_id(&candidate.step_id)
            != semantic_request.step_id
    {
        return false;
    }
    let Some(call_number) = candidate
        .step_id
        .rsplit_once(RESOURCE_INDEX_STAGED_SUBMISSION_RETRY_MARKER)
        .and_then(|(_, suffix)| suffix.parse::<u32>().ok())
        .filter(|call| (2..=RESOURCE_INDEX_STAGED_LEGACY_LOGICAL_LLM_MAX_CALLS).contains(call))
    else {
        return false;
    };
    let mut expected = semantic_request.clone();
    expected.step_id = format!(
        "{}{RESOURCE_INDEX_STAGED_SUBMISSION_RETRY_MARKER}{call_number}",
        semantic_request.step_id
    );
    expected == *candidate
}

/// Explicit runtime choice for newly created work. This is deliberately
/// separate from the numeric checkpoint header: historical checkpoints must
/// always carry `engine_version`, while a missing choice in an older creation
/// request remains the v2 monolith.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineCheckpointEngine {
    #[default]
    LegacyMonolithV2,
    StagedV3,
}

impl ResourceIndexPipelineCheckpointEngine {
    #[must_use]
    pub const fn engine_version(self) -> u16 {
        match self {
            Self::LegacyMonolithV2 => RESOURCE_INDEX_PIPELINE_ENGINE_VERSION,
            Self::StagedV3 => RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPipelineRuntimeSelection {
    #[serde(default)]
    pub checkpoint_engine: ResourceIndexPipelineCheckpointEngine,
}

/// Both known engines keep the activity cursor at the context top level
/// (`work`, `current_work_index`, and `repair_attempt`). The staged payload may
/// evolve behind that bounded projection without changing polling SQL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceIndexPipelineCheckpointHeader {
    pub schema_id: String,
    pub schema_version: u16,
    pub checkpoint_engine: ResourceIndexPipelineCheckpointEngine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceIndexPipelineCheckpointDecodeErrorKind {
    InvalidCheckpoint,
    UnsupportedEngine,
    UnknownEngine,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceIndexPipelineCheckpointDecodeError {
    kind: ResourceIndexPipelineCheckpointDecodeErrorKind,
    observed_engine_version: Option<u64>,
}

impl ResourceIndexPipelineCheckpointDecodeError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexPipelineCheckpointDecodeErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn observed_engine_version(&self) -> Option<u64> {
        self.observed_engine_version
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.kind {
            ResourceIndexPipelineCheckpointDecodeErrorKind::InvalidCheckpoint => {
                RESOURCE_INDEX_PIPELINE_CHECKPOINT_INVALID_CODE
            }
            ResourceIndexPipelineCheckpointDecodeErrorKind::UnsupportedEngine => {
                RESOURCE_INDEX_PIPELINE_ENGINE_UNSUPPORTED_CODE
            }
            ResourceIndexPipelineCheckpointDecodeErrorKind::UnknownEngine => {
                RESOURCE_INDEX_PIPELINE_ENGINE_UNKNOWN_CODE
            }
        }
    }
}

impl std::fmt::Display for ResourceIndexPipelineCheckpointDecodeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for ResourceIndexPipelineCheckpointDecodeError {}

fn checkpoint_decode_error(
    kind: ResourceIndexPipelineCheckpointDecodeErrorKind,
    observed_engine_version: Option<u64>,
) -> ResourceIndexPipelineCheckpointDecodeError {
    ResourceIndexPipelineCheckpointDecodeError {
        kind,
        observed_engine_version,
    }
}

/// Reads only the common version header. The numeric wire field is required:
/// defaulting is reserved for new-work selection, never persisted checkpoints.
pub fn inspect_resource_index_pipeline_checkpoint_header(
    value: &serde_json::Value,
) -> Result<ResourceIndexPipelineCheckpointHeader, ResourceIndexPipelineCheckpointDecodeError> {
    let object = value.as_object().ok_or_else(|| {
        checkpoint_decode_error(
            ResourceIndexPipelineCheckpointDecodeErrorKind::InvalidCheckpoint,
            None,
        )
    })?;
    let schema_id = object
        .get("schema_id")
        .and_then(serde_json::Value::as_str)
        .filter(|value| *value == RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID)
        .ok_or_else(|| {
            checkpoint_decode_error(
                ResourceIndexPipelineCheckpointDecodeErrorKind::InvalidCheckpoint,
                None,
            )
        })?;
    let schema_version = object
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u16::try_from(value).ok())
        .filter(|value| *value == RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION)
        .ok_or_else(|| {
            checkpoint_decode_error(
                ResourceIndexPipelineCheckpointDecodeErrorKind::InvalidCheckpoint,
                None,
            )
        })?;
    let observed_engine_version = object
        .get("engine_version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| {
            checkpoint_decode_error(
                ResourceIndexPipelineCheckpointDecodeErrorKind::InvalidCheckpoint,
                None,
            )
        })?;
    let checkpoint_engine = match observed_engine_version {
        value if value == u64::from(RESOURCE_INDEX_PIPELINE_ENGINE_VERSION) => {
            ResourceIndexPipelineCheckpointEngine::LegacyMonolithV2
        }
        value if value == u64::from(RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION) => {
            ResourceIndexPipelineCheckpointEngine::StagedV3
        }
        value => {
            return Err(checkpoint_decode_error(
                ResourceIndexPipelineCheckpointDecodeErrorKind::UnknownEngine,
                Some(value),
            ));
        }
    };
    Ok(ResourceIndexPipelineCheckpointHeader {
        schema_id: schema_id.to_owned(),
        schema_version,
        checkpoint_engine,
    })
}

/// Dispatches and structurally decodes the v2 wire representation, applying
/// only its pure compatibility migration. Execution and storage boundaries use
/// [`decode_and_normalize_v2_checkpoint`] to additionally bind the result to a
/// frozen snapshot and route.
pub fn decode_resource_index_pipeline_v2_checkpoint(
    value: &serde_json::Value,
) -> Result<ResourceIndexPipelineRunCheckpoint, ResourceIndexPipelineCheckpointDecodeError> {
    let header = inspect_resource_index_pipeline_checkpoint_header(value)?;
    if header.checkpoint_engine == ResourceIndexPipelineCheckpointEngine::StagedV3 {
        return Err(checkpoint_decode_error(
            ResourceIndexPipelineCheckpointDecodeErrorKind::UnsupportedEngine,
            Some(u64::from(RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION)),
        ));
    }
    let mut checkpoint = serde_json::from_value::<ResourceIndexPipelineRunCheckpoint>(
        value.clone(),
    )
    .map_err(|_| {
        checkpoint_decode_error(
            ResourceIndexPipelineCheckpointDecodeErrorKind::InvalidCheckpoint,
            Some(u64::from(RESOURCE_INDEX_PIPELINE_ENGINE_VERSION)),
        )
    })?;
    checkpoint.migrate_legacy_evidence();
    Ok(checkpoint)
}

/// Decodes, upgrades, and strictly validates one persisted v2 checkpoint.
///
/// Compatibility migration is deliberately memory-only. Callers persist the
/// returned value at their next normal write boundary, so a failed decode can
/// never partially rewrite durable state.
pub fn decode_and_normalize_v2_checkpoint(
    value: &serde_json::Value,
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    batch_default_route: &LlmToolboxRoute,
) -> Result<ResourceIndexPipelineRunCheckpoint, ResourceIndexPipelineCheckpointDecodeError> {
    let checkpoint = decode_resource_index_pipeline_v2_checkpoint(value)?;
    checkpoint
        .validate(snapshot, batch_default_route)
        .map_err(|_| {
            checkpoint_decode_error(
                ResourceIndexPipelineCheckpointDecodeErrorKind::InvalidCheckpoint,
                Some(u64::from(RESOURCE_INDEX_PIPELINE_ENGINE_VERSION)),
            )
        })?;
    Ok(checkpoint)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResourceIndexPipelineSemanticCoverage {
    pub expected_fields: u32,
    pub known_fields: u32,
    pub not_available_fields: u32,
    pub unknown_fields: u32,
    pub conflict_fields: u32,
    pub needs_confirmation_fields: u32,
    pub missing_fields: u32,
}

impl ResourceIndexPipelineSemanticCoverage {
    #[must_use]
    pub const fn has_gaps(self) -> bool {
        self.known_fields.saturating_add(self.not_available_fields) != self.expected_fields
    }

    fn observe(&mut self, status: ResourceIndexFieldValueStatus) {
        self.expected_fields = self.expected_fields.saturating_add(1);
        match status {
            ResourceIndexFieldValueStatus::Known => {
                self.known_fields = self.known_fields.saturating_add(1);
            }
            ResourceIndexFieldValueStatus::NotAvailable => {
                self.not_available_fields = self.not_available_fields.saturating_add(1);
            }
            ResourceIndexFieldValueStatus::Unknown => {
                self.unknown_fields = self.unknown_fields.saturating_add(1);
            }
            ResourceIndexFieldValueStatus::Conflict => {
                self.conflict_fields = self.conflict_fields.saturating_add(1);
            }
            ResourceIndexFieldValueStatus::NeedsConfirmation => {
                self.needs_confirmation_fields = self.needs_confirmation_fields.saturating_add(1);
            }
        }
    }

    fn observe_missing(&mut self) {
        self.expected_fields = self.expected_fields.saturating_add(1);
        self.missing_fields = self.missing_fields.saturating_add(1);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResourceIndexPipelineMaterializedNode {
    pub node_id: String,
    pub operation: String,
    pub kind: ResourceIndexPipelineNodeKind,
    pub fields: Vec<ResourceIndexFieldValue>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResourceIndexPipelineItemMaterialization {
    pub nodes: Vec<ResourceIndexPipelineMaterializedNode>,
    pub semantic_coverage: ResourceIndexPipelineSemanticCoverage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineWorkKind {
    Classification,
    ItemFields,
    PackageFields,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPipelineFrozenNodeRoute {
    pub binding: ResourceIndexModelBindingIntent,
    pub route: LlmToolboxRoute,
    pub operation: LlmToolboxOperation,
    pub required_capabilities: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPipelineFrozenRouteEntry {
    pub pipeline_id: String,
    pub plan_hash: String,
    pub node_id: String,
    pub target: ResourceIndexPipelineFrozenNodeRoute,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPipelineWork {
    pub ordinal: u32,
    pub kind: ResourceIndexPipelineWorkKind,
    pub pipeline_id: String,
    pub plan_hash: String,
    pub node_id: String,
    pub step_id: String,
    pub item_ids: Vec<String>,
    pub frozen_route: ResourceIndexPipelineFrozenNodeRoute,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPipelineItemOutputCheckpoint {
    pub step_id: String,
    pub pipeline_id: String,
    pub plan_hash: String,
    pub output: ResourceIndexItemNodeBatchOutput,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPipelinePackageOutputCheckpoint {
    pub step_id: String,
    pub pipeline_id: String,
    pub plan_hash: String,
    pub output: ResourceIndexNodeFieldOutput,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPipelineItemSearchEvidence {
    pub item_id: String,
    pub result: LlmWebSearchResult,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPipelineSearchEvidenceCheckpoint {
    pub step_id: String,
    pub pipeline_id: String,
    pub plan_hash: String,
    pub node_id: String,
    pub items: Vec<ResourceIndexPipelineItemSearchEvidence>,
}

/// Immutable Stage 1 handoff carried by a v2 classification-pipeline checkpoint.
///
/// The receipt binds the complete canonical fact snapshot, including its
/// credential revision, item identities, and effective classifications. The v2
/// checkpoint additionally binds that snapshot to its own source fingerprint
/// and, once present, its legacy classification projection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPipelineStage1FactsBinding {
    pub execution_mode: ResourceIndexStageExecutionMode,
    pub fact_snapshot: ResourceIndexFactSnapshot,
    pub facts_receipt: ResourceIndexFactsReceipt,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPipelineRunCheckpoint {
    pub schema_id: String,
    pub schema_version: u16,
    pub engine_version: u16,
    pub catalog_generation: u64,
    pub profile_id: String,
    pub root_plan_hash: String,
    pub source_fingerprint: String,
    pub frozen_routes: Vec<ResourceIndexPipelineFrozenRouteEntry>,
    pub classification: Option<ResourceIndexClassificationDecision>,
    pub work: Vec<ResourceIndexPipelineWork>,
    pub current_work_index: u32,
    pub repair_attempt: u8,
    #[serde(default)]
    pub retained_evidence_by_item: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub search_evidence_by_step: BTreeMap<String, ResourceIndexPipelineSearchEvidenceCheckpoint>,
    /// Read-only compatibility bridge for checkpoints written by the first
    /// pipeline prototype. The executor migrates it from item outputs before
    /// validation and never writes new global evidence.
    #[serde(
        default,
        rename = "retained_evidence_urls",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub legacy_retained_evidence_urls: Vec<String>,
    pub item_outputs: Vec<ResourceIndexPipelineItemOutputCheckpoint>,
    pub package_output: Option<ResourceIndexPipelinePackageOutputCheckpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage1_facts: Option<ResourceIndexPipelineStage1FactsBinding>,
}

impl ResourceIndexPipelineRunCheckpoint {
    #[must_use]
    pub fn new(
        snapshot: &ResourceIndexPipelineBatchSnapshot,
        source_fingerprint: String,
        frozen_routes: Vec<ResourceIndexPipelineFrozenRouteEntry>,
        classification_work: ResourceIndexPipelineWork,
    ) -> Self {
        Self {
            schema_id: RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION,
            engine_version: RESOURCE_INDEX_PIPELINE_ENGINE_VERSION,
            catalog_generation: snapshot.catalog_generation,
            profile_id: snapshot.profile_id.clone(),
            root_plan_hash: snapshot.root_plan.plan_hash.clone(),
            source_fingerprint,
            frozen_routes,
            classification: None,
            work: vec![classification_work],
            current_work_index: 0,
            repair_attempt: 0,
            retained_evidence_by_item: BTreeMap::new(),
            search_evidence_by_step: BTreeMap::new(),
            legacy_retained_evidence_urls: Vec::new(),
            item_outputs: Vec::new(),
            package_output: None,
            stage1_facts: None,
        }
    }

    #[must_use]
    pub fn new_from_stage1_facts(
        snapshot: &ResourceIndexPipelineBatchSnapshot,
        source_fingerprint: String,
        frozen_routes: Vec<ResourceIndexPipelineFrozenRouteEntry>,
        classification: ResourceIndexClassificationDecision,
        stage1_facts: ResourceIndexPipelineStage1FactsBinding,
        work: Vec<ResourceIndexPipelineWork>,
    ) -> Self {
        let retained_evidence_by_item =
            stage1_retained_evidence_by_item(&classification, &stage1_facts);
        Self {
            schema_id: RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION,
            engine_version: RESOURCE_INDEX_PIPELINE_ENGINE_VERSION,
            catalog_generation: snapshot.catalog_generation,
            profile_id: snapshot.profile_id.clone(),
            root_plan_hash: snapshot.root_plan.plan_hash.clone(),
            source_fingerprint,
            frozen_routes,
            classification: Some(classification),
            work,
            current_work_index: 0,
            repair_attempt: 0,
            retained_evidence_by_item,
            search_evidence_by_step: BTreeMap::new(),
            legacy_retained_evidence_urls: Vec::new(),
            item_outputs: Vec::new(),
            package_output: None,
            stage1_facts: Some(stage1_facts),
        }
    }

    #[must_use]
    pub fn current_work(&self) -> Option<&ResourceIndexPipelineWork> {
        self.work.get(self.current_work_index as usize)
    }

    /// Converts the prototype's package-global evidence list into exact
    /// per-item ownership reconstructed from already validated node outputs.
    pub fn migrate_legacy_evidence(&mut self) {
        if let Some(classification) = &self.classification {
            for item in &classification.items {
                self.retained_evidence_by_item
                    .entry(item.item_id.clone())
                    .or_default();
            }
        }
        if self.legacy_retained_evidence_urls.is_empty() {
            return;
        }
        for output in &self.item_outputs {
            for item in &output.output.items {
                let urls = self
                    .retained_evidence_by_item
                    .entry(item.item_id.clone())
                    .or_default();
                for field in &item.fields {
                    urls.extend(field.evidence_urls.iter().cloned());
                    urls.extend(field.values.iter().filter_map(|value| {
                        value.as_str().and_then(|value| {
                            (value.starts_with("https://") || value.starts_with("http://"))
                                .then(|| value.to_owned())
                        })
                    }));
                }
                urls.sort();
                urls.dedup();
            }
        }
        self.legacy_retained_evidence_urls.clear();
    }

    pub fn validate(
        &self,
        snapshot: &ResourceIndexPipelineBatchSnapshot,
        batch_default_route: &LlmToolboxRoute,
    ) -> Result<(), &'static str> {
        snapshot
            .validate()
            .map_err(|_| "resource.index_pipeline_snapshot_invalid")?;
        batch_default_route
            .validate()
            .map_err(|_| "resource.index_pipeline_route_invalid")?;
        if self.schema_id != RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID
            || self.schema_version != RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION
            || self.engine_version != RESOURCE_INDEX_PIPELINE_ENGINE_VERSION
            || self.catalog_generation != snapshot.catalog_generation
            || self.profile_id != snapshot.profile_id
            || self.root_plan_hash != snapshot.root_plan.plan_hash
            || !is_sha256_hex(&self.source_fingerprint)
            || self.work.is_empty()
            || self.work.len() > RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK
            || self.current_work_index as usize >= self.work.len()
            || self.repair_attempt > 3
            || !self.legacy_retained_evidence_urls.is_empty()
        {
            return Err("resource.index_pipeline_checkpoint_invalid");
        }
        validate_stage1_facts_binding(
            self.stage1_facts.as_ref(),
            &self.source_fingerprint,
            snapshot,
            self.classification.as_ref(),
        )?;
        validate_search_evidence(self, snapshot)?;
        validate_item_evidence(
            &self.retained_evidence_by_item,
            self.classification.as_ref(),
            self.stage1_facts.as_ref(),
            &self.item_outputs,
            &self.search_evidence_by_step,
        )?;
        validate_frozen_routes(
            &self.frozen_routes,
            snapshot,
            batch_default_route,
            self.classification.as_ref(),
            self.stage1_facts.is_some(),
            self.work.len() == 1
                && self.current_work_index == 0
                && self.item_outputs.is_empty()
                && self.package_output.is_none(),
        )?;
        let staged_handoff = self.stage1_facts.is_some();
        if (!staged_handoff
            && (self.work[0].kind != ResourceIndexPipelineWorkKind::Classification
                || self
                    .work
                    .iter()
                    .skip(1)
                    .any(|work| work.kind == ResourceIndexPipelineWorkKind::Classification)))
            || (staged_handoff
                && self
                    .work
                    .iter()
                    .any(|work| work.kind == ResourceIndexPipelineWorkKind::Classification))
            || self
                .work
                .windows(2)
                .any(|pair| pair[0].ordinal >= pair[1].ordinal)
        {
            return Err("resource.index_pipeline_work_invalid");
        }
        for work in &self.work {
            validate_work(work, snapshot, batch_default_route)?;
            let Some(frozen) = self.frozen_routes.iter().find(|frozen| {
                frozen.pipeline_id == work.pipeline_id
                    && frozen.plan_hash == work.plan_hash
                    && frozen.node_id == work.node_id
            }) else {
                return Err("resource.index_pipeline_route_missing");
            };
            if frozen.target != work.frozen_route {
                return Err("resource.index_pipeline_route_drift");
            }
        }
        if self.classification.is_none() && self.work.len() != 1 {
            return Err("resource.index_pipeline_classification_invalid");
        }
        let completed = self.current_work_index as usize;
        if self.item_outputs.len() + usize::from(self.package_output.is_some()) > completed {
            return Err("resource.index_pipeline_output_checkpoint_invalid");
        }
        let completed_step_ids = self.work[..completed]
            .iter()
            .map(|work| work.step_id.as_str())
            .collect::<BTreeSet<_>>();
        let expected_item_step_ids = self.work[..completed]
            .iter()
            .filter(|work| work.kind == ResourceIndexPipelineWorkKind::ItemFields)
            .map(|work| work.step_id.as_str())
            .collect::<BTreeSet<_>>();
        let observed_item_step_ids = self
            .item_outputs
            .iter()
            .map(|output| output.step_id.as_str())
            .collect::<BTreeSet<_>>();
        if observed_item_step_ids.len() != self.item_outputs.len()
            || observed_item_step_ids != expected_item_step_ids
        {
            return Err("resource.index_pipeline_output_checkpoint_invalid");
        }
        for output in &self.item_outputs {
            let Some(work) = self.work[..completed]
                .iter()
                .find(|work| work.step_id == output.step_id)
            else {
                return Err("resource.index_pipeline_output_checkpoint_invalid");
            };
            let output_item_ids = output
                .output
                .items
                .iter()
                .map(|item| item.item_id.as_str())
                .collect::<BTreeSet<_>>();
            if !completed_step_ids.contains(output.step_id.as_str())
                || output.output.items.is_empty()
                || output.pipeline_id != work.pipeline_id
                || output.plan_hash != work.plan_hash
                || output.output.node_id != work.node_id
                || output_item_ids.len() != output.output.items.len()
                || output_item_ids
                    != work
                        .item_ids
                        .iter()
                        .map(String::as_str)
                        .collect::<BTreeSet<_>>()
            {
                return Err("resource.index_pipeline_output_checkpoint_invalid");
            }
        }
        let expected_package_step = self.work[..completed]
            .iter()
            .find(|work| work.kind == ResourceIndexPipelineWorkKind::PackageFields)
            .map(|work| work.step_id.as_str());
        if self
            .package_output
            .as_ref()
            .map(|output| output.step_id.as_str())
            != expected_package_step
        {
            return Err("resource.index_pipeline_output_checkpoint_invalid");
        }
        if let Some(output) = &self.package_output {
            let Some(work) = self.work[..completed]
                .iter()
                .find(|work| work.step_id == output.step_id)
            else {
                return Err("resource.index_pipeline_output_checkpoint_invalid");
            };
            if output.pipeline_id != work.pipeline_id
                || output.plan_hash != work.plan_hash
                || output.output.node_id != work.node_id
            {
                return Err("resource.index_pipeline_output_checkpoint_invalid");
            }
        }
        if serde_json::to_vec(self).map_or(true, |encoded| {
            encoded.len() > RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES
        }) {
            return Err("resource.index_pipeline_checkpoint_limit");
        }
        Ok(())
    }

    pub fn validate_request(
        &self,
        snapshot: &ResourceIndexPipelineBatchSnapshot,
        batch_default_route: &LlmToolboxRoute,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<(), &'static str> {
        self.validate_request_with_retry_compatibility(
            snapshot,
            batch_default_route,
            request,
            false,
        )
    }

    pub fn validate_legacy_request(
        &self,
        snapshot: &ResourceIndexPipelineBatchSnapshot,
        batch_default_route: &LlmToolboxRoute,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<(), &'static str> {
        self.validate_request_with_retry_compatibility(snapshot, batch_default_route, request, true)
    }

    fn validate_request_with_retry_compatibility(
        &self,
        snapshot: &ResourceIndexPipelineBatchSnapshot,
        batch_default_route: &LlmToolboxRoute,
        request: &LlmToolboxSubmitRequest,
        allow_legacy_retry: bool,
    ) -> Result<(), &'static str> {
        self.validate(snapshot, batch_default_route)?;
        request
            .validate()
            .map_err(|_| "resource.index_pipeline_request_invalid")?;
        let mut semantic_request = request.clone();
        semantic_request.step_id = if allow_legacy_retry {
            resource_index_legacy_submission_semantic_step_id(&request.step_id)
        } else {
            resource_index_submission_semantic_step_id(&request.step_id)
        }
        .to_owned();
        let current = self
            .current_work()
            .ok_or("resource.index_pipeline_checkpoint_invalid")?;
        let expected_step_id = if self.repair_attempt == 0 {
            current.step_id.clone()
        } else {
            format!("{}-repair-{}", current.step_id, self.repair_attempt)
        };
        if semantic_request.step_id != expected_step_id
            || semantic_request.channel_id.as_deref()
                != Some(current.frozen_route.route.channel_id.as_str())
            || semantic_request.model_id.as_deref()
                != Some(current.frozen_route.route.model_id.as_str())
            || semantic_request.definition_fingerprint.as_deref()
                != Some(current.frozen_route.route.definition_fingerprint.as_str())
            || semantic_request.operation != current.frozen_route.operation
            || semantic_request.required_capabilities != current.frozen_route.required_capabilities
        {
            return Err("resource.index_pipeline_request_drift");
        }
        Ok(())
    }
}

fn validate_stage1_facts_binding(
    binding: Option<&ResourceIndexPipelineStage1FactsBinding>,
    source_fingerprint: &str,
    pipeline_snapshot: &ResourceIndexPipelineBatchSnapshot,
    classification: Option<&ResourceIndexClassificationDecision>,
) -> Result<(), &'static str> {
    let Some(binding) = binding else {
        return Ok(());
    };
    if !matches!(
        binding.execution_mode,
        ResourceIndexStageExecutionMode::Automatic
            | ResourceIndexStageExecutionMode::ClassificationPipeline
    ) {
        return Err("resource.index_pipeline_stage1_facts_invalid");
    }
    binding
        .fact_snapshot
        .validate()
        .map_err(|_| "resource.index_pipeline_stage1_facts_invalid")?;
    binding
        .facts_receipt
        .validate()
        .map_err(|_| "resource.index_pipeline_stage1_facts_invalid")?;
    let snapshot_digest = binding
        .fact_snapshot
        .canonical_sha256()
        .map_err(|_| "resource.index_pipeline_stage1_facts_invalid")?;
    if binding.fact_snapshot.source_fingerprint_sha256 != source_fingerprint
        || binding.facts_receipt.status != ResourceIndexStageReceiptStatus::Completed
        || binding.facts_receipt.fact_snapshot_revision != binding.fact_snapshot.revision
        || binding.facts_receipt.fact_snapshot_sha256 != snapshot_digest
        || !binding.fact_snapshot.can_enter_classification_stage()
    {
        return Err("resource.index_pipeline_stage1_facts_invalid");
    }
    let Some(classification) = classification else {
        return Err("resource.index_pipeline_stage1_facts_invalid");
    };
    if classification.profile_id != pipeline_snapshot.profile_id
        || classification.items.is_empty()
        || classification
            .items
            .windows(2)
            .any(|pair| pair[0].item_id >= pair[1].item_id)
        || classification.items.iter().any(|decision| {
            binding
                .fact_snapshot
                .item_ids
                .binary_search(&decision.item_id)
                .is_err()
        })
    {
        return Err("resource.index_pipeline_stage1_facts_invalid");
    }
    for decision in &classification.items {
        let fact = binding
            .fact_snapshot
            .classifications
            .iter()
            .find(|fact| fact.item_id == decision.item_id)
            .ok_or("resource.index_pipeline_stage1_facts_invalid")?;
        let effective = fact.effective();
        let Some(classification_id) = effective.classification_id.as_deref() else {
            return Err("resource.index_pipeline_stage1_facts_invalid");
        };
        let Some(plan) = pipeline_snapshot
            .item_plans
            .iter()
            .find(|plan| plan.classification_id == classification_id)
        else {
            return Err("resource.index_pipeline_stage1_facts_invalid");
        };
        if decision.item_id != fact.item_id
            || decision.resolution != ResourceIndexItemClassificationResolution::Resolved
            || decision.needs_confirmation
            || decision.classification_id.as_deref() != Some(classification_id)
            || decision.pipeline_id.as_deref() != Some(plan.pipeline_id.as_str())
            || effective
                .confidence_basis_points
                .is_some_and(|confidence| u32::from(confidence) != decision.confidence_basis_points)
        {
            return Err("resource.index_pipeline_stage1_facts_invalid");
        }
    }
    Ok(())
}

fn validate_search_evidence(
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
    snapshot: &ResourceIndexPipelineBatchSnapshot,
) -> Result<(), &'static str> {
    if checkpoint.stage1_facts.is_none() && !checkpoint.search_evidence_by_step.is_empty() {
        return Err("resource.index_pipeline_search_evidence_invalid");
    }
    for (step_id, evidence) in &checkpoint.search_evidence_by_step {
        let Some((work_index, work)) = checkpoint
            .work
            .iter()
            .enumerate()
            .find(|(_, work)| &work.step_id == step_id)
        else {
            return Err("resource.index_pipeline_search_evidence_invalid");
        };
        let Some((_, step)) = find_plan_step(work, snapshot) else {
            return Err("resource.index_pipeline_search_evidence_invalid");
        };
        if evidence.step_id != *step_id
            || evidence.pipeline_id != work.pipeline_id
            || evidence.plan_hash != work.plan_hash
            || evidence.node_id != work.node_id
            || work.kind != ResourceIndexPipelineWorkKind::ItemFields
            || !step
                .capability_hints
                .iter()
                .any(|capability| capability == "network_search")
            || work_index > checkpoint.current_work_index as usize
            || evidence
                .items
                .iter()
                .map(|item| item.item_id.as_str())
                .ne(work.item_ids.iter().map(String::as_str))
        {
            return Err("resource.index_pipeline_search_evidence_invalid");
        }
        for item in &evidence.items {
            item.result
                .validate()
                .map_err(|_| "resource.index_pipeline_search_evidence_invalid")?;
            let retained = checkpoint
                .retained_evidence_by_item
                .get(&item.item_id)
                .ok_or("resource.index_pipeline_search_evidence_invalid")?;
            if item
                .result
                .results
                .iter()
                .any(|result| !retained.contains(&result.url))
            {
                return Err("resource.index_pipeline_search_evidence_invalid");
            }
        }
    }
    Ok(())
}

#[must_use]
pub fn pipeline_step_replaced_by_stage1_facts(step: &ResourceIndexPipelineCompiledStep) -> bool {
    step.capability_hints
        .iter()
        .any(|hint| hint == "stage_fact_compatibility")
}

fn project_stage1_fields_for_pipeline_step(
    snapshot: &ResourceIndexFactSnapshot,
    item: &ResourceManagerResourceItem,
    step: &ResourceIndexPipelineCompiledStep,
) -> Result<Vec<ResourceIndexFieldValue>, &'static str> {
    snapshot
        .validate()
        .map_err(|_| "resource.index_pipeline_stage1_facts_invalid")?;
    if !snapshot
        .item_ids
        .iter()
        .any(|item_id| item_id == &item.item_id)
    {
        return Err("resource.index_pipeline_stage1_facts_invalid");
    }
    step.fields
        .iter()
        .map(|compiled| {
            let source_field_id = match compiled.field.field_id.as_str() {
                "document.display_title" | "music.display_title" | "software.display_name" => {
                    Some("fact.canonical_title")
                }
                "document.concise_summary" | "software.local_summary" => {
                    Some("fact.media_description")
                }
                "music.search_keywords" => Some("fact.search_keywords"),
                _ => None,
            };
            let source = source_field_id.and_then(|field_id| {
                snapshot
                    .human_overrides
                    .iter()
                    .find(|fact| {
                        fact.item_id.as_deref() == Some(item.item_id.as_str())
                            && fact.value.field_id == field_id
                    })
                    .map(|fact| &fact.value)
                    .or_else(|| {
                        snapshot
                            .generated_values
                            .iter()
                            .find(|fact| {
                                fact.item_id.as_deref() == Some(item.item_id.as_str())
                                    && fact.value.field_id == field_id
                            })
                            .map(|fact| &fact.value)
                    })
                    .or_else(|| {
                        snapshot
                            .script_values
                            .iter()
                            .find(|fact| {
                                fact.item_id.as_deref() == Some(item.item_id.as_str())
                                    && fact.value.field_id == field_id
                            })
                            .map(|fact| &fact.value)
                    })
            });
            Ok(ResourceIndexFieldValue {
                field_id: compiled.field.field_id.clone(),
                status: source.map_or(ResourceIndexFieldValueStatus::Unknown, |value| match value
                    .status
                {
                    yichen_contracts::ResourceIndexFieldValueStatus::Known => {
                        ResourceIndexFieldValueStatus::Known
                    }
                    yichen_contracts::ResourceIndexFieldValueStatus::NotAvailable => {
                        ResourceIndexFieldValueStatus::NotAvailable
                    }
                    yichen_contracts::ResourceIndexFieldValueStatus::Unknown => {
                        ResourceIndexFieldValueStatus::Unknown
                    }
                    yichen_contracts::ResourceIndexFieldValueStatus::Conflict => {
                        ResourceIndexFieldValueStatus::Conflict
                    }
                    yichen_contracts::ResourceIndexFieldValueStatus::NeedsConfirmation => {
                        ResourceIndexFieldValueStatus::NeedsConfirmation
                    }
                }),
                values: source.map_or_else(Vec::new, |value| value.values.clone()),
                evidence_urls: source.map_or_else(Vec::new, |value| value.evidence_urls.clone()),
            })
        })
        .collect()
}

pub fn materialize_resource_index_item_pipeline(
    plan: &ResourceIndexPipelineCompiledPlan,
    item: &ResourceManagerResourceItem,
    item_outputs: &[ResourceIndexPipelineItemOutputCheckpoint],
    retained_evidence_urls: &[String],
) -> Result<ResourceIndexPipelineItemMaterialization, &'static str> {
    materialize_resource_index_item_pipeline_until(
        plan,
        item,
        item_outputs,
        retained_evidence_urls,
        None,
        None,
    )
}

pub fn materialize_resource_index_item_pipeline_with_stage1(
    plan: &ResourceIndexPipelineCompiledPlan,
    item: &ResourceManagerResourceItem,
    item_outputs: &[ResourceIndexPipelineItemOutputCheckpoint],
    retained_evidence_urls: &[String],
    stage1_facts: &ResourceIndexFactSnapshot,
) -> Result<ResourceIndexPipelineItemMaterialization, &'static str> {
    materialize_resource_index_item_pipeline_until(
        plan,
        item,
        item_outputs,
        retained_evidence_urls,
        None,
        Some(stage1_facts),
    )
}

pub fn materialize_resource_index_item_pipeline_before(
    plan: &ResourceIndexPipelineCompiledPlan,
    item: &ResourceManagerResourceItem,
    item_outputs: &[ResourceIndexPipelineItemOutputCheckpoint],
    retained_evidence_urls: &[String],
    stop_before_node_id: &str,
) -> Result<ResourceIndexPipelineItemMaterialization, &'static str> {
    materialize_resource_index_item_pipeline_until(
        plan,
        item,
        item_outputs,
        retained_evidence_urls,
        Some(stop_before_node_id),
        None,
    )
}

pub fn materialize_resource_index_item_pipeline_before_with_stage1(
    plan: &ResourceIndexPipelineCompiledPlan,
    item: &ResourceManagerResourceItem,
    item_outputs: &[ResourceIndexPipelineItemOutputCheckpoint],
    retained_evidence_urls: &[String],
    stop_before_node_id: &str,
    stage1_facts: &ResourceIndexFactSnapshot,
) -> Result<ResourceIndexPipelineItemMaterialization, &'static str> {
    materialize_resource_index_item_pipeline_until(
        plan,
        item,
        item_outputs,
        retained_evidence_urls,
        Some(stop_before_node_id),
        Some(stage1_facts),
    )
}

fn materialize_resource_index_item_pipeline_until(
    plan: &ResourceIndexPipelineCompiledPlan,
    item: &ResourceManagerResourceItem,
    item_outputs: &[ResourceIndexPipelineItemOutputCheckpoint],
    retained_evidence_urls: &[String],
    stop_before_node_id: Option<&str>,
    stage1_facts: Option<&ResourceIndexFactSnapshot>,
) -> Result<ResourceIndexPipelineItemMaterialization, &'static str> {
    if plan.role != ResourceIndexPipelineRole::ResourceItem
        || item.validate().is_err()
        || retained_evidence_urls
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
    {
        return Err("resource.index_pipeline_item_runtime_invalid");
    }
    let mut nodes = Vec::with_capacity(plan.steps.len());
    let mut completed = BTreeSet::<String>::new();
    let mut published_fields = BTreeSet::<String>::new();
    let mut semantic_coverage = ResourceIndexPipelineSemanticCoverage::default();
    let mut found_stop = stop_before_node_id.is_none();
    for step in &plan.steps {
        if stop_before_node_id == Some(step.node_id.as_str()) {
            found_stop = true;
            break;
        }
        if step
            .dependency_node_ids
            .iter()
            .any(|dependency| !completed.contains(dependency))
        {
            return Err("resource.index_pipeline_dependency_not_completed");
        }
        let fields = match step.kind {
            ResourceIndexPipelineNodeKind::Script | ResourceIndexPipelineNodeKind::Policy => step
                .fields
                .iter()
                .map(|compiled| project_local_pipeline_field_value(step, compiled, item))
                .collect::<Vec<_>>(),
            ResourceIndexPipelineNodeKind::Llm => {
                let mut matching = item_outputs.iter().filter(|output| {
                    output.pipeline_id == plan.pipeline_id
                        && output.plan_hash == plan.plan_hash
                        && output.output.node_id == step.node_id
                });
                let output = matching.next();
                if matching.next().is_some() {
                    return Err("resource.index_pipeline_output_checkpoint_duplicate");
                }
                if let Some(output) = output {
                    output
                        .output
                        .items
                        .iter()
                        .find(|output| output.item_id == item.item_id)
                        .ok_or("resource.index_pipeline_item_output_missing")?
                        .fields
                        .clone()
                } else if pipeline_step_replaced_by_stage1_facts(step)
                    && let Some(snapshot) = stage1_facts
                {
                    project_stage1_fields_for_pipeline_step(snapshot, item, step)?
                } else {
                    return Err("resource.index_pipeline_output_checkpoint_missing");
                }
            }
            ResourceIndexPipelineNodeKind::Commit => {
                return Err("resource.index_pipeline_item_commit_forbidden");
            }
        };
        if step.fields.iter().any(|compiled| {
            !matches!(
                (step.kind, compiled.field.producer),
                (
                    ResourceIndexPipelineNodeKind::Script,
                    ResourceIndexPipelineFieldProducer::Script
                ) | (
                    ResourceIndexPipelineNodeKind::Llm,
                    ResourceIndexPipelineFieldProducer::Llm
                ) | (
                    ResourceIndexPipelineNodeKind::Policy,
                    ResourceIndexPipelineFieldProducer::Policy
                )
            )
        }) {
            return Err("resource.index_pipeline_field_producer_mismatch");
        }
        validate_pipeline_node_field_values(step, &fields, retained_evidence_urls)
            .map_err(|_| "resource.index_pipeline_node_output_invalid")?;
        for field in &fields {
            if !published_fields.insert(field.field_id.clone()) {
                return Err("resource.index_pipeline_duplicate_field_output");
            }
            if step.kind == ResourceIndexPipelineNodeKind::Llm {
                semantic_coverage.observe(field.status);
            }
        }
        completed.insert(step.node_id.clone());
        nodes.push(ResourceIndexPipelineMaterializedNode {
            node_id: step.node_id.clone(),
            operation: step.operation.clone(),
            kind: step.kind,
            fields,
        });
    }
    if !found_stop {
        return Err("resource.index_pipeline_stop_node_missing");
    }
    if stop_before_node_id.is_none() && !completed.contains(&plan.terminal_node_id) {
        return Err("resource.index_pipeline_terminal_not_completed");
    }
    Ok(ResourceIndexPipelineItemMaterialization {
        nodes,
        semantic_coverage,
    })
}

#[must_use]
pub fn inspect_resource_index_item_semantic_coverage(
    plan: &ResourceIndexPipelineCompiledPlan,
    item: &ResourceManagerResourceItem,
) -> ResourceIndexPipelineSemanticCoverage {
    let mut coverage = ResourceIndexPipelineSemanticCoverage::default();
    for field_id in plan
        .steps
        .iter()
        .filter(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
        .flat_map(|step| &step.fields)
        .map(|compiled| compiled.field.field_id.as_str())
    {
        let status = item
            .llm_semantics
            .pipeline_fields
            .get(field_id)
            .and_then(|value| value.get("status"))
            .and_then(serde_json::Value::as_str);
        match status {
            Some("known") => coverage.observe(ResourceIndexFieldValueStatus::Known),
            Some("not_available") => {
                coverage.observe(ResourceIndexFieldValueStatus::NotAvailable);
            }
            Some("unknown") => coverage.observe(ResourceIndexFieldValueStatus::Unknown),
            Some("conflict") => coverage.observe(ResourceIndexFieldValueStatus::Conflict),
            Some("needs_confirmation") => {
                coverage.observe(ResourceIndexFieldValueStatus::NeedsConfirmation);
            }
            Some(_) | None => coverage.observe_missing(),
        }
    }
    coverage
}

fn validate_frozen_routes(
    frozen_routes: &[ResourceIndexPipelineFrozenRouteEntry],
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    batch_default_route: &LlmToolboxRoute,
    classification: Option<&ResourceIndexClassificationDecision>,
    staged_handoff: bool,
    allow_classifier_only: bool,
) -> Result<(), &'static str> {
    let expected_all = std::iter::once(&snapshot.root_plan)
        .chain(&snapshot.item_plans)
        .flat_map(|plan| {
            plan.steps
                .iter()
                .filter(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
                .map(move |step| {
                    (
                        plan.pipeline_id.clone(),
                        plan.plan_hash.clone(),
                        step.node_id.clone(),
                    )
                })
        })
        .collect::<BTreeSet<_>>();
    let classifier = snapshot
        .root_plan
        .steps
        .iter()
        .find(|step| step.operation == "resource.index.classify_and_resolve_items")
        .ok_or("resource.index_pipeline_routes_invalid")?;
    let expected_classifier = BTreeSet::from([(
        snapshot.root_plan.pipeline_id.clone(),
        snapshot.root_plan.plan_hash.clone(),
        classifier.node_id.clone(),
    )]);
    let observed = frozen_routes
        .iter()
        .map(|route| {
            (
                route.pipeline_id.clone(),
                route.plan_hash.clone(),
                route.node_id.clone(),
            )
        })
        .collect::<BTreeSet<_>>();
    let expected_selected = selected_route_keys(
        snapshot,
        classification,
        &expected_classifier,
        staged_handoff,
    )?;
    if frozen_routes.is_empty()
        || frozen_routes.len() > RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK
        || observed.len() != frozen_routes.len()
        || (observed != expected_selected
            && (staged_handoff || observed != expected_all)
            && !(allow_classifier_only && !staged_handoff && observed == expected_classifier))
    {
        return Err("resource.index_pipeline_routes_invalid");
    }
    let mut previous: Option<(&str, &str, &str)> = None;
    for route in frozen_routes {
        let key = (
            route.pipeline_id.as_str(),
            route.plan_hash.as_str(),
            route.node_id.as_str(),
        );
        if previous.is_some_and(|previous| previous >= key) {
            return Err("resource.index_pipeline_routes_invalid");
        }
        previous = Some(key);
        let work = ResourceIndexPipelineWork {
            ordinal: 1,
            kind: if route.pipeline_id == snapshot.root_plan.pipeline_id
                && route.node_id == "classify_and_resolve_items"
            {
                ResourceIndexPipelineWorkKind::Classification
            } else if route.pipeline_id == snapshot.root_plan.pipeline_id {
                ResourceIndexPipelineWorkKind::PackageFields
            } else {
                ResourceIndexPipelineWorkKind::ItemFields
            },
            pipeline_id: route.pipeline_id.clone(),
            plan_hash: route.plan_hash.clone(),
            node_id: route.node_id.clone(),
            step_id: "route-validation-placeholder".to_owned(),
            item_ids: if route.pipeline_id == snapshot.root_plan.pipeline_id {
                Vec::new()
            } else {
                vec!["route-validation-placeholder".to_owned()]
            },
            frozen_route: route.target.clone(),
        };
        let (plan, step) =
            find_plan_step(&work, snapshot).ok_or("resource.index_pipeline_route_unknown")?;
        if plan.plan_hash != route.plan_hash
            || step.execution_binding.as_ref() != Some(&route.target.binding)
        {
            return Err("resource.index_pipeline_binding_drift");
        }
        route
            .target
            .route
            .validate()
            .map_err(|_| "resource.index_pipeline_route_invalid")?;
        match &route.target.binding {
            ResourceIndexModelBindingIntent::UseDefault => {
                if &route.target.route != batch_default_route {
                    return Err("resource.index_pipeline_default_route_drift");
                }
            }
            ResourceIndexModelBindingIntent::Explicit {
                channel_id,
                model_id,
            } => {
                if route.target.route.channel_id != *channel_id
                    || route.target.route.model_id != *model_id
                {
                    return Err("resource.index_pipeline_explicit_route_drift");
                }
            }
        }
    }
    Ok(())
}

fn selected_route_keys(
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    classification: Option<&ResourceIndexClassificationDecision>,
    classifier: &BTreeSet<(String, String, String)>,
    staged_handoff: bool,
) -> Result<BTreeSet<(String, String, String)>, &'static str> {
    // Before classification there can be no selected item pipeline. Accept the
    // classifier-only staged snapshot. A full set remains valid solely so an
    // already persisted prototype checkpoint can resume.
    let Some(classification) = classification else {
        return Ok(classifier.clone());
    };
    if classification.items.iter().any(|item| {
        item.resolution == ResourceIndexItemClassificationResolution::Unresolved
            || item.needs_confirmation
            || item.pipeline_id.is_none()
            || item.classification_id.is_none()
    }) {
        return Ok(classifier.clone());
    }
    let selected_pipeline_ids = classification
        .items
        .iter()
        .map(|item| {
            item.pipeline_id
                .as_deref()
                .ok_or("resource.index_pipeline_routes_invalid")
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    if selected_pipeline_ids.iter().any(|pipeline_id| {
        !snapshot
            .item_plans
            .iter()
            .any(|plan| plan.pipeline_id == *pipeline_id)
    }) {
        return Err("resource.index_pipeline_routes_invalid");
    }
    let mut selected = if staged_handoff {
        BTreeSet::new()
    } else {
        classifier.clone()
    };
    let aggregate = snapshot
        .root_plan
        .steps
        .iter()
        .find(|step| step.operation == "resource.index.aggregate_package_semantics")
        .ok_or("resource.index_pipeline_routes_invalid")?;
    selected.insert((
        snapshot.root_plan.pipeline_id.clone(),
        snapshot.root_plan.plan_hash.clone(),
        aggregate.node_id.clone(),
    ));
    selected.extend(
        snapshot
            .item_plans
            .iter()
            .filter(|plan| selected_pipeline_ids.contains(plan.pipeline_id.as_str()))
            .flat_map(|plan| {
                plan.steps
                    .iter()
                    .filter(|step| {
                        step.kind == ResourceIndexPipelineNodeKind::Llm
                            && !(staged_handoff && pipeline_step_replaced_by_stage1_facts(step))
                    })
                    .map(move |step| {
                        (
                            plan.pipeline_id.clone(),
                            plan.plan_hash.clone(),
                            step.node_id.clone(),
                        )
                    })
            }),
    );
    Ok(selected)
}

fn validate_item_evidence(
    evidence: &BTreeMap<String, Vec<String>>,
    classification: Option<&ResourceIndexClassificationDecision>,
    stage1_facts: Option<&ResourceIndexPipelineStage1FactsBinding>,
    item_outputs: &[ResourceIndexPipelineItemOutputCheckpoint],
    searches: &BTreeMap<String, ResourceIndexPipelineSearchEvidenceCheckpoint>,
) -> Result<(), &'static str> {
    let Some(classification) = classification else {
        return evidence
            .is_empty()
            .then_some(())
            .ok_or("resource.index_pipeline_evidence_invalid");
    };
    let item_ids = classification
        .items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<BTreeSet<_>>();
    if evidence.keys().map(String::as_str).collect::<BTreeSet<_>>() != item_ids
        || evidence.values().any(|urls| !is_sorted_unique_urls(urls))
    {
        return Err("resource.index_pipeline_evidence_invalid");
    }
    let mut expected = item_ids
        .iter()
        .map(|item_id| ((*item_id).to_owned(), BTreeSet::new()))
        .collect::<BTreeMap<_, _>>();
    if let Some(stage1_facts) = stage1_facts {
        for (item_id, urls) in stage1_retained_evidence_by_item(classification, stage1_facts) {
            let Some(expected_urls) = expected.get_mut(&item_id) else {
                return Err("resource.index_pipeline_evidence_invalid");
            };
            expected_urls.extend(urls);
        }
    }
    for search in searches.values() {
        for item in &search.items {
            let Some(urls) = expected.get_mut(&item.item_id) else {
                return Err("resource.index_pipeline_evidence_invalid");
            };
            urls.extend(item.result.results.iter().map(|result| result.url.clone()));
        }
    }
    for item in item_outputs.iter().flat_map(|output| &output.output.items) {
        let Some(urls) = expected.get_mut(&item.item_id) else {
            return Err("resource.index_pipeline_evidence_invalid");
        };
        for field in &item.fields {
            urls.extend(field.evidence_urls.iter().cloned());
            if field.status == ResourceIndexFieldValueStatus::Known {
                urls.extend(field.values.iter().filter_map(|value| {
                    value.as_str().and_then(|value| {
                        (value.starts_with("https://") || value.starts_with("http://"))
                            .then(|| value.to_owned())
                    })
                }));
            }
        }
    }
    if evidence.iter().any(|(item_id, urls)| {
        expected.get(item_id).is_none_or(|expected| {
            urls.iter().map(String::as_str).collect::<BTreeSet<_>>()
                != expected.iter().map(String::as_str).collect::<BTreeSet<_>>()
        })
    }) {
        return Err("resource.index_pipeline_evidence_invalid");
    }
    Ok(())
}

fn stage1_retained_evidence_by_item(
    classification: &ResourceIndexClassificationDecision,
    stage1_facts: &ResourceIndexPipelineStage1FactsBinding,
) -> BTreeMap<String, Vec<String>> {
    let mut effective_fields = BTreeMap::<(String, String), Vec<String>>::new();
    for fact in stage1_facts
        .fact_snapshot
        .script_values
        .iter()
        .map(|fact| (fact.item_id.as_deref(), &fact.value))
        .chain(
            stage1_facts
                .fact_snapshot
                .generated_values
                .iter()
                .map(|fact| (fact.item_id.as_deref(), &fact.value)),
        )
        .chain(
            stage1_facts
                .fact_snapshot
                .human_overrides
                .iter()
                .map(|fact| (fact.item_id.as_deref(), &fact.value)),
        )
    {
        let Some(item_id) = fact.0 else {
            continue;
        };
        if !classification
            .items
            .iter()
            .any(|item| item.item_id == item_id)
        {
            continue;
        }
        let value = fact.1;
        let mut urls = value.evidence_urls.clone();
        if value.status == yichen_contracts::ResourceIndexFieldValueStatus::Known {
            urls.extend(value.values.iter().filter_map(|value| {
                value.as_str().and_then(|value| {
                    (value.starts_with("https://") || value.starts_with("http://"))
                        .then(|| value.to_owned())
                })
            }));
        }
        urls.sort();
        urls.dedup();
        effective_fields.insert((item_id.to_owned(), value.field_id.clone()), urls);
    }

    classification
        .items
        .iter()
        .map(|item| {
            let mut urls = effective_fields
                .iter()
                .filter(|((item_id, _), _)| item_id == &item.item_id)
                .flat_map(|(_, urls)| urls.iter().cloned())
                .collect::<Vec<_>>();
            urls.sort();
            urls.dedup();
            (item.item_id.clone(), urls)
        })
        .collect()
}

fn validate_work(
    work: &ResourceIndexPipelineWork,
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    batch_default_route: &LlmToolboxRoute,
) -> Result<(), &'static str> {
    let (plan, step) =
        find_plan_step(work, snapshot).ok_or("resource.index_pipeline_work_unknown")?;
    if work.ordinal == 0
        || work.step_id.is_empty()
        || work.step_id.len() > 255
        || work.step_id.contains(char::is_whitespace)
        || work.node_id != step.node_id
        || work.plan_hash != plan.plan_hash
        || work.pipeline_id != plan.pipeline_id
        || step.kind != ResourceIndexPipelineNodeKind::Llm
        || work.frozen_route.operation != LlmToolboxOperation::Chat
        || work
            .frozen_route
            .required_capabilities
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
    {
        return Err("resource.index_pipeline_work_invalid");
    }
    work.frozen_route
        .route
        .validate()
        .map_err(|_| "resource.index_pipeline_route_invalid")?;
    if step.execution_binding.as_ref() != Some(&work.frozen_route.binding) {
        return Err("resource.index_pipeline_binding_drift");
    }
    match &work.frozen_route.binding {
        ResourceIndexModelBindingIntent::UseDefault => {
            if &work.frozen_route.route != batch_default_route {
                return Err("resource.index_pipeline_default_route_drift");
            }
        }
        ResourceIndexModelBindingIntent::Explicit {
            channel_id,
            model_id,
        } => {
            if work.frozen_route.route.channel_id != *channel_id
                || work.frozen_route.route.model_id != *model_id
            {
                return Err("resource.index_pipeline_explicit_route_drift");
            }
        }
    }
    match work.kind {
        ResourceIndexPipelineWorkKind::Classification => {
            if plan.role != ResourceIndexPipelineRole::PublishedRoot
                || step.operation != "resource.index.classify_and_resolve_items"
                || !work.item_ids.is_empty()
            {
                return Err("resource.index_pipeline_classification_work_invalid");
            }
        }
        ResourceIndexPipelineWorkKind::ItemFields => {
            if plan.role != ResourceIndexPipelineRole::ResourceItem
                || work.item_ids.is_empty()
                || work.item_ids.windows(2).any(|pair| pair[0] >= pair[1])
            {
                return Err("resource.index_pipeline_item_work_invalid");
            }
        }
        ResourceIndexPipelineWorkKind::PackageFields => {
            if plan.role != ResourceIndexPipelineRole::PublishedRoot
                || step.operation != "resource.index.aggregate_package_semantics"
                || !work.item_ids.is_empty()
            {
                return Err("resource.index_pipeline_package_work_invalid");
            }
        }
    }
    Ok(())
}

fn find_plan_step<'a>(
    work: &ResourceIndexPipelineWork,
    snapshot: &'a ResourceIndexPipelineBatchSnapshot,
) -> Option<(
    &'a ResourceIndexPipelineCompiledPlan,
    &'a ResourceIndexPipelineCompiledStep,
)> {
    let plan = std::iter::once(&snapshot.root_plan)
        .chain(&snapshot.item_plans)
        .find(|plan| plan.pipeline_id == work.pipeline_id && plan.plan_hash == work.plan_hash)?;
    let step = plan
        .steps
        .iter()
        .find(|step| step.node_id == work.node_id)?;
    Some((plan, step))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_sorted_unique_urls(values: &[String]) -> bool {
    values.iter().all(|value| {
        (value.starts_with("https://") || value.starts_with("http://"))
            && !value.contains(char::is_whitespace)
            && !value.contains('\0')
            && value.len() <= 4_096
    }) && !values.windows(2).any(|pair| pair[0] >= pair[1])
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID, RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
        ResourceIndexClassificationFact, ResourceIndexClassificationValue, ResourceIndexFactKey,
        ResourceIndexFactProvenance, ResourceIndexFactProvenanceKind,
        ResourceIndexFieldValueStatus as StageFactValueStatus, ResourceIndexGeneratedFactValue,
        ResourceManagerFactCompleteness, ResourceManagerItemLlmSemantics,
        ResourceManagerItemScriptFacts, ResourceManagerSourceRef,
    };

    use super::*;
    use crate::resource_index_pipeline_batch_snapshot;

    #[test]
    fn physical_submission_retries_expand_tokens_without_caller_scheduling() {
        let base = LlmToolboxSubmitRequest {
            job_id: "resource-index-run-retry-budget".to_owned(),
            step_id: "attempt-1-fact-item-001".to_owned(),
            channel_id: None,
            model_id: None,
            definition_fingerprint: None,
            operation: LlmToolboxOperation::Chat,
            required_capabilities: Vec::new(),
            input: json!({"messages": [{"role": "user", "content": "index"}]}),
            parameters: json!({"max_tokens": 512}),
        };
        let second = resource_index_advance_submission_retry_request(&base, 2)
            .expect("second physical call");
        assert_eq!(second.step_id, "attempt-1-fact-item-001-submit-retry-2");
        assert_eq!(second.parameters["max_tokens"], 768);
        assert!(second.parameters.get("timeout_ms").is_none());
        assert!(resource_index_request_matches_submission_variant(
            &base, &second
        ));

        let third = resource_index_advance_submission_retry_request(&second, 3)
            .expect("third physical call");
        assert_eq!(third.step_id, "attempt-1-fact-item-001-submit-retry-3");
        assert_eq!(third.parameters["max_tokens"], 1_024);
        assert!(third.parameters.get("timeout_ms").is_none());
        assert!(resource_index_request_matches_submission_variant(
            &base, &third
        ));

        let mut drifted = third;
        drifted.parameters["max_tokens"] = json!(1_023);
        assert!(!resource_index_request_matches_submission_variant(
            &base, &drifted
        ));
        assert!(resource_index_advance_submission_retry_request(&base, 3).is_err());

        let mut legacy_second = base.clone();
        legacy_second.step_id = "attempt-1-fact-item-001-submit-retry-2".to_owned();
        assert!(!resource_index_request_matches_submission_variant(
            &base,
            &legacy_second
        ));
        assert!(resource_index_request_matches_legacy_submission_variant(
            &base,
            &legacy_second
        ));
        let mut legacy_fourth = base.clone();
        legacy_fourth.step_id = "attempt-1-fact-item-001-submit-retry-4".to_owned();
        assert!(resource_index_request_matches_legacy_submission_variant(
            &base,
            &legacy_fourth
        ));
        assert_eq!(
            resource_index_effective_logical_llm_previous_started_steps(&legacy_fourth.step_id, 3),
            3
        );
        assert!(!resource_index_request_matches_legacy_submission_variant(
            &base, &second
        ));

        let mut historical = base.clone();
        historical.parameters["timeout_ms"] = json!(60_000);
        assert!(historical.validate().is_ok());
        assert!(historical.validate_external().is_err());
        assert!(historical.migrate_legacy_external_scheduling_controls());
        assert_eq!(historical, base);
    }

    #[test]
    fn legacy_generation_history_rebases_to_the_current_logical_node() {
        let legacy = (0..31)
            .map(|index| format!("legacy-step-{index}"))
            .collect::<Vec<_>>();
        assert_eq!(
            resource_index_effective_logical_llm_previous_started_steps(
                "attempt-1-node-repair-2",
                31,
            ),
            2
        );
        assert_eq!(
            resource_index_effective_logical_llm_previous_step_ids(
                "attempt-1-node-repair-2",
                31,
                &legacy,
            ),
            vec![
                "attempt-1-node".to_owned(),
                "attempt-1-node-repair-1".to_owned(),
            ]
        );
    }

    fn route(channel_id: &str, model_id: &str, seed: char) -> LlmToolboxRoute {
        LlmToolboxRoute {
            channel_id: channel_id.to_owned(),
            model_id: model_id.to_owned(),
            definition_fingerprint: seed.to_string().repeat(64),
        }
    }

    fn checkpoint_fixture() -> (
        ResourceIndexPipelineBatchSnapshot,
        LlmToolboxRoute,
        ResourceIndexPipelineRunCheckpoint,
    ) {
        let snapshot = resource_index_pipeline_batch_snapshot("quick").expect("quick snapshot");
        let default_route = route("default-channel", "default-model", 'a');
        let mut frozen_routes = std::iter::once(&snapshot.root_plan)
            .chain(&snapshot.item_plans)
            .flat_map(|plan| {
                plan.steps
                    .iter()
                    .filter(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
                    .map(|step| {
                        let binding = step.execution_binding.clone().expect("LLM binding");
                        let resolved = match &binding {
                            ResourceIndexModelBindingIntent::UseDefault => default_route.clone(),
                            ResourceIndexModelBindingIntent::Explicit {
                                channel_id,
                                model_id,
                            } => LlmToolboxRoute {
                                channel_id: channel_id.clone(),
                                model_id: model_id.clone(),
                                definition_fingerprint: "b".repeat(64),
                            },
                        };
                        ResourceIndexPipelineFrozenRouteEntry {
                            pipeline_id: plan.pipeline_id.clone(),
                            plan_hash: plan.plan_hash.clone(),
                            node_id: step.node_id.clone(),
                            target: ResourceIndexPipelineFrozenNodeRoute {
                                binding,
                                route: resolved,
                                operation: LlmToolboxOperation::Chat,
                                required_capabilities: Vec::new(),
                            },
                        }
                    })
            })
            .collect::<Vec<_>>();
        frozen_routes.sort_by(|left, right| {
            left.pipeline_id
                .cmp(&right.pipeline_id)
                .then_with(|| left.plan_hash.cmp(&right.plan_hash))
                .then_with(|| left.node_id.cmp(&right.node_id))
        });
        let classifier = snapshot
            .root_plan
            .steps
            .iter()
            .find(|step| step.operation == "resource.index.classify_and_resolve_items")
            .expect("classifier");
        let classifier_route = frozen_routes
            .iter()
            .find(|route| route.node_id == classifier.node_id)
            .expect("classifier route")
            .clone();
        let frozen = classifier_route.target.clone();
        let work = ResourceIndexPipelineWork {
            ordinal: 1,
            kind: ResourceIndexPipelineWorkKind::Classification,
            pipeline_id: snapshot.root_plan.pipeline_id.clone(),
            plan_hash: snapshot.root_plan.plan_hash.clone(),
            node_id: classifier.node_id.clone(),
            step_id: "attempt-1-dag-01-classifier".to_owned(),
            item_ids: Vec::new(),
            frozen_route: frozen,
        };
        let checkpoint = ResourceIndexPipelineRunCheckpoint::new(
            &snapshot,
            "c".repeat(64),
            vec![classifier_route],
            work,
        );
        (snapshot, default_route, checkpoint)
    }

    fn attach_stage1_facts(
        checkpoint: &mut ResourceIndexPipelineRunCheckpoint,
        snapshot: &ResourceIndexPipelineBatchSnapshot,
        execution_mode: ResourceIndexStageExecutionMode,
    ) {
        let selected = snapshot.item_plans.first().expect("item plan");
        let item_id = "item-001".to_owned();
        let provenance = ResourceIndexFactProvenance {
            kind: ResourceIndexFactProvenanceKind::ModelGenerated,
            producer_id: "resource.fact_stage".to_owned(),
            run_id: Some("resource-fact-run-1".to_owned()),
            model_ref: Some("default-channel/default-model".to_owned()),
            source_urls: vec!["https://example.test/facts".to_owned()],
            recorded_at_unix_ms: 10,
        };
        let fact_snapshot = ResourceIndexFactSnapshot {
            schema_id: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
            revision: 7,
            generation: 2,
            credential_revision: 3,
            source_fingerprint_sha256: checkpoint.source_fingerprint.clone(),
            item_ids: vec![item_id.clone()],
            required_facts: Vec::new(),
            script_values: Vec::new(),
            generated_values: Vec::new(),
            human_overrides: Vec::new(),
            classifications: vec![ResourceIndexClassificationFact {
                item_id: item_id.clone(),
                generated: ResourceIndexClassificationValue {
                    status: StageFactValueStatus::Known,
                    classification_id: Some(selected.classification_id.clone()),
                    confidence_basis_points: Some(9_000),
                    rationale: Some("Stage 1 resolved this item.".to_owned()),
                    provenance,
                },
                human_override: None,
            }],
            requires_review: true,
            captured_at_unix_ms: 20,
        };
        let facts_receipt = ResourceIndexFactsReceipt {
            receipt_id: "resource-facts-receipt-1".to_owned(),
            run_id: "resource-fact-run-1".to_owned(),
            status: ResourceIndexStageReceiptStatus::Completed,
            fact_snapshot_revision: fact_snapshot.revision,
            fact_snapshot_sha256: fact_snapshot
                .canonical_sha256()
                .expect("canonical fact snapshot"),
            completed_at_unix_ms: 20,
        };
        checkpoint.classification = Some(ResourceIndexClassificationDecision {
            profile_id: snapshot.profile_id.clone(),
            items: vec![crate::ResourceIndexItemClassificationDecision {
                item_id: item_id.clone(),
                resolution: ResourceIndexItemClassificationResolution::Resolved,
                pipeline_id: Some(selected.pipeline_id.clone()),
                classification_id: Some(selected.classification_id.clone()),
                confidence_basis_points: 9_000,
                needs_confirmation: false,
                rationale: "Stage 1 handoff.".to_owned(),
            }],
        });
        checkpoint
            .retained_evidence_by_item
            .insert(item_id, Vec::new());
        checkpoint.stage1_facts = Some(ResourceIndexPipelineStage1FactsBinding {
            execution_mode,
            fact_snapshot,
            facts_receipt,
        });
        let default_route = checkpoint
            .frozen_routes
            .first()
            .expect("classifier route")
            .target
            .route
            .clone();
        let mut routes = Vec::new();
        let mut work = Vec::new();
        let mut ordinal = 1_u32;
        for (plan, item_ids) in [
            (selected, vec!["item-001".to_owned()]),
            (&snapshot.root_plan, Vec::new()),
        ] {
            for step in &plan.steps {
                let is_aggregate = step.operation == "resource.index.aggregate_package_semantics";
                if step.kind != ResourceIndexPipelineNodeKind::Llm
                    || pipeline_step_replaced_by_stage1_facts(step)
                    || plan.role == ResourceIndexPipelineRole::PublishedRoot && !is_aggregate
                {
                    continue;
                }
                let binding = step.execution_binding.clone().expect("LLM fixture binding");
                let route = match &binding {
                    ResourceIndexModelBindingIntent::UseDefault => default_route.clone(),
                    ResourceIndexModelBindingIntent::Explicit {
                        channel_id,
                        model_id,
                    } => LlmToolboxRoute {
                        channel_id: channel_id.clone(),
                        model_id: model_id.clone(),
                        definition_fingerprint: "b".repeat(64),
                    },
                };
                let target = ResourceIndexPipelineFrozenNodeRoute {
                    binding,
                    route,
                    operation: LlmToolboxOperation::Chat,
                    required_capabilities: Vec::new(),
                };
                routes.push(ResourceIndexPipelineFrozenRouteEntry {
                    pipeline_id: plan.pipeline_id.clone(),
                    plan_hash: plan.plan_hash.clone(),
                    node_id: step.node_id.clone(),
                    target: target.clone(),
                });
                work.push(ResourceIndexPipelineWork {
                    ordinal,
                    kind: if is_aggregate {
                        ResourceIndexPipelineWorkKind::PackageFields
                    } else {
                        ResourceIndexPipelineWorkKind::ItemFields
                    },
                    pipeline_id: plan.pipeline_id.clone(),
                    plan_hash: plan.plan_hash.clone(),
                    node_id: step.node_id.clone(),
                    step_id: format!("attempt-1-dag-{ordinal:02}-{}", step.node_id),
                    item_ids: item_ids.clone(),
                    frozen_route: target,
                });
                ordinal = ordinal.saturating_add(1);
            }
        }
        routes.sort_by(|left, right| {
            left.pipeline_id
                .cmp(&right.pipeline_id)
                .then_with(|| left.plan_hash.cmp(&right.plan_hash))
                .then_with(|| left.node_id.cmp(&right.node_id))
        });
        checkpoint.frozen_routes = routes;
        checkpoint.work = work;
        checkpoint.current_work_index = 0;
    }

    fn refresh_stage1_receipt_digest(checkpoint: &mut ResourceIndexPipelineRunCheckpoint) {
        let binding = checkpoint.stage1_facts.as_mut().expect("Stage 1 binding");
        binding.facts_receipt.fact_snapshot_revision = binding.fact_snapshot.revision;
        binding.facts_receipt.fact_snapshot_sha256 = binding
            .fact_snapshot
            .canonical_sha256()
            .expect("canonical mutated snapshot");
    }

    #[test]
    fn runtime_selection_defaults_old_requests_to_v2_and_accepts_explicit_v3() {
        let legacy = serde_json::from_value::<ResourceIndexPipelineRuntimeSelection>(json!({}))
            .expect("legacy selection");
        assert_eq!(
            legacy.checkpoint_engine,
            ResourceIndexPipelineCheckpointEngine::LegacyMonolithV2
        );
        assert_eq!(
            legacy.checkpoint_engine.engine_version(),
            RESOURCE_INDEX_PIPELINE_ENGINE_VERSION
        );

        let staged = serde_json::from_value::<ResourceIndexPipelineRuntimeSelection>(json!({
            "checkpoint_engine": "staged_v3"
        }))
        .expect("explicit staged selection");
        assert_eq!(
            staged.checkpoint_engine,
            ResourceIndexPipelineCheckpointEngine::StagedV3
        );
        assert_eq!(
            staged.checkpoint_engine.engine_version(),
            RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION
        );
    }

    #[test]
    fn checkpoint_decoder_requires_header_and_strictly_decodes_v2() {
        let (_, _, checkpoint) = checkpoint_fixture();
        let value = serde_json::to_value(&checkpoint).expect("checkpoint JSON");
        assert!(
            value.get("stage1_facts").is_none(),
            "legacy v2 wire must not gain an empty Stage 1 field"
        );
        assert_eq!(
            decode_resource_index_pipeline_v2_checkpoint(&value).expect("strict v2 wire"),
            checkpoint
        );

        let mut missing_version = value.clone();
        missing_version
            .as_object_mut()
            .expect("checkpoint object")
            .remove("engine_version");
        let missing_error = decode_resource_index_pipeline_v2_checkpoint(&missing_version)
            .expect_err("persisted checkpoint cannot default the engine");
        assert_eq!(
            missing_error.kind(),
            ResourceIndexPipelineCheckpointDecodeErrorKind::InvalidCheckpoint
        );
        assert_eq!(
            missing_error.code(),
            RESOURCE_INDEX_PIPELINE_CHECKPOINT_INVALID_CODE
        );

        let mut unknown_field = value;
        unknown_field
            .as_object_mut()
            .expect("checkpoint object")
            .insert("future_field".to_owned(), json!(true));
        assert_eq!(
            decode_resource_index_pipeline_v2_checkpoint(&unknown_field)
                .expect_err("v2 remains deny-unknown-fields")
                .kind(),
            ResourceIndexPipelineCheckpointDecodeErrorKind::InvalidCheckpoint
        );
    }

    #[test]
    fn v2_checkpoint_carries_exact_completed_stage1_facts_for_downstream_modes() {
        for execution_mode in [
            ResourceIndexStageExecutionMode::Automatic,
            ResourceIndexStageExecutionMode::ClassificationPipeline,
        ] {
            let (snapshot, default_route, mut checkpoint) = checkpoint_fixture();
            attach_stage1_facts(&mut checkpoint, &snapshot, execution_mode);
            checkpoint
                .validate(&snapshot, &default_route)
                .expect("exact completed Stage 1 handoff");

            let encoded = serde_json::to_value(&checkpoint).expect("bound v2 checkpoint");
            let decoded = decode_and_normalize_v2_checkpoint(&encoded, &snapshot, &default_route)
                .expect("strict Stage 1 binding survives v2 decode");
            assert_eq!(decoded, checkpoint);
            assert_eq!(
                decoded
                    .stage1_facts
                    .as_ref()
                    .expect("Stage 1 binding")
                    .execution_mode,
                execution_mode
            );
        }
    }

    #[test]
    fn stage1_handoff_retains_exact_item_evidence_for_projected_pipeline_fields() {
        let (snapshot, default_route, mut checkpoint) = checkpoint_fixture();
        attach_stage1_facts(
            &mut checkpoint,
            &snapshot,
            ResourceIndexStageExecutionMode::Automatic,
        );
        let evidence_url = "https://example.test/elden-ring-soundtrack".to_owned();
        {
            let binding = checkpoint.stage1_facts.as_mut().expect("Stage 1 binding");
            binding
                .fact_snapshot
                .required_facts
                .push(ResourceIndexFactKey {
                    item_id: Some("item-001".to_owned()),
                    field_id: "fact.canonical_title".to_owned(),
                });
            binding
                .fact_snapshot
                .generated_values
                .push(ResourceIndexGeneratedFactValue {
                    item_id: Some("item-001".to_owned()),
                    value: yichen_contracts::ResourceIndexFieldValue {
                        field_id: "fact.canonical_title".to_owned(),
                        status: StageFactValueStatus::Known,
                        values: vec![json!("Elden Ring Original Soundtrack")],
                        evidence_urls: vec![evidence_url.clone()],
                    },
                    provenance: ResourceIndexFactProvenance {
                        kind: ResourceIndexFactProvenanceKind::ModelGenerated,
                        producer_id: "resource.fact_stage".to_owned(),
                        run_id: Some("resource-fact-run-1".to_owned()),
                        model_ref: Some("default-channel/default-model".to_owned()),
                        source_urls: vec![evidence_url.clone()],
                        recorded_at_unix_ms: 10,
                    },
                });
        }
        refresh_stage1_receipt_digest(&mut checkpoint);

        let rebuilt = ResourceIndexPipelineRunCheckpoint::new_from_stage1_facts(
            &snapshot,
            checkpoint.source_fingerprint.clone(),
            checkpoint.frozen_routes.clone(),
            checkpoint.classification.clone().expect("classification"),
            checkpoint.stage1_facts.clone().expect("Stage 1 binding"),
            checkpoint.work.clone(),
        );
        assert_eq!(
            rebuilt.retained_evidence_by_item.get("item-001"),
            Some(&vec![evidence_url])
        );
        rebuilt
            .validate(&snapshot, &default_route)
            .expect("verified Stage 1 evidence remains valid in Stage 2");
    }

    #[test]
    fn v2_checkpoint_rejects_stage1_binding_outside_downstream_modes() {
        for execution_mode in [
            ResourceIndexStageExecutionMode::LegacyMonolith,
            ResourceIndexStageExecutionMode::FactsOnly,
        ] {
            let (snapshot, default_route, mut checkpoint) = checkpoint_fixture();
            attach_stage1_facts(&mut checkpoint, &snapshot, execution_mode);
            assert_eq!(
                checkpoint
                    .validate(&snapshot, &default_route)
                    .expect_err("non-downstream mode cannot carry Stage 1 facts"),
                "resource.index_pipeline_stage1_facts_invalid"
            );
        }
    }

    #[test]
    fn v2_checkpoint_rejects_stage1_receipt_snapshot_and_classification_drift() {
        let (snapshot, default_route, mut exact) = checkpoint_fixture();
        attach_stage1_facts(
            &mut exact,
            &snapshot,
            ResourceIndexStageExecutionMode::ClassificationPipeline,
        );
        exact
            .validate(&snapshot, &default_route)
            .expect("exact Stage 1 fixture");

        let mut wrong_digest = exact.clone();
        wrong_digest
            .stage1_facts
            .as_mut()
            .expect("Stage 1 binding")
            .facts_receipt
            .fact_snapshot_sha256 = "d".repeat(64);
        assert!(wrong_digest.validate(&snapshot, &default_route).is_err());

        let mut wrong_revision = exact.clone();
        wrong_revision
            .stage1_facts
            .as_mut()
            .expect("Stage 1 binding")
            .facts_receipt
            .fact_snapshot_revision += 1;
        assert!(wrong_revision.validate(&snapshot, &default_route).is_err());

        let mut wrong_source = exact.clone();
        wrong_source
            .stage1_facts
            .as_mut()
            .expect("Stage 1 binding")
            .fact_snapshot
            .source_fingerprint_sha256 = "e".repeat(64);
        refresh_stage1_receipt_digest(&mut wrong_source);
        assert!(
            wrong_source.validate(&snapshot, &default_route).is_err(),
            "a self-consistent receipt cannot detach facts from the v2 source"
        );

        let mut wrong_credential_revision = exact.clone();
        wrong_credential_revision
            .stage1_facts
            .as_mut()
            .expect("Stage 1 binding")
            .fact_snapshot
            .credential_revision += 1;
        assert!(
            wrong_credential_revision
                .validate(&snapshot, &default_route)
                .is_err(),
            "the canonical receipt must bind the credential revision"
        );

        let mut wrong_item = exact.clone();
        {
            let binding = wrong_item.stage1_facts.as_mut().expect("Stage 1 binding");
            binding.fact_snapshot.item_ids[0] = "item-002".to_owned();
            binding.fact_snapshot.classifications[0].item_id = "item-002".to_owned();
        }
        refresh_stage1_receipt_digest(&mut wrong_item);
        assert!(
            wrong_item.validate(&snapshot, &default_route).is_err(),
            "a re-digested snapshot cannot change the v2 item set"
        );

        let mut wrong_classification = exact.clone();
        let alternate = snapshot.item_plans.get(1).expect("alternate item plan");
        wrong_classification
            .stage1_facts
            .as_mut()
            .expect("Stage 1 binding")
            .fact_snapshot
            .classifications[0]
            .generated
            .classification_id = Some(alternate.classification_id.clone());
        refresh_stage1_receipt_digest(&mut wrong_classification);
        assert!(
            wrong_classification
                .validate(&snapshot, &default_route)
                .is_err(),
            "a re-digested snapshot cannot drift from the v2 classification"
        );

        let mut missing_classification = exact;
        missing_classification.classification = None;
        missing_classification.retained_evidence_by_item.clear();
        assert!(
            missing_classification
                .validate(&snapshot, &default_route)
                .is_err(),
            "Stage 2 facts require the exact classification projection"
        );
    }

    #[test]
    fn v2_decoder_strictly_rejects_unknown_stage1_binding_fields() {
        let (snapshot, default_route, mut checkpoint) = checkpoint_fixture();
        attach_stage1_facts(
            &mut checkpoint,
            &snapshot,
            ResourceIndexStageExecutionMode::Automatic,
        );
        let mut encoded = serde_json::to_value(checkpoint).expect("bound checkpoint JSON");
        encoded
            .get_mut("stage1_facts")
            .and_then(serde_json::Value::as_object_mut)
            .expect("Stage 1 binding object")
            .insert("unverified_future_field".to_owned(), json!(true));
        assert_eq!(
            decode_and_normalize_v2_checkpoint(&encoded, &snapshot, &default_route)
                .expect_err("unknown Stage 1 fields must fail closed")
                .kind(),
            ResourceIndexPipelineCheckpointDecodeErrorKind::InvalidCheckpoint
        );
    }

    #[test]
    fn checkpoint_decoder_distinguishes_known_v3_from_unknown_versions() {
        let (_, _, checkpoint) = checkpoint_fixture();
        let mut staged = serde_json::to_value(checkpoint).expect("checkpoint JSON");
        staged.as_object_mut().expect("checkpoint object").insert(
            "engine_version".to_owned(),
            json!(RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION),
        );
        assert_eq!(
            inspect_resource_index_pipeline_checkpoint_header(&staged)
                .expect("known staged header")
                .checkpoint_engine,
            ResourceIndexPipelineCheckpointEngine::StagedV3
        );
        let staged_error = decode_resource_index_pipeline_v2_checkpoint(&staged)
            .expect_err("v3 cannot enter the v2 executor");
        assert_eq!(
            staged_error.kind(),
            ResourceIndexPipelineCheckpointDecodeErrorKind::UnsupportedEngine
        );
        assert_eq!(
            staged_error.code(),
            RESOURCE_INDEX_PIPELINE_ENGINE_UNSUPPORTED_CODE
        );

        staged
            .as_object_mut()
            .expect("checkpoint object")
            .insert("engine_version".to_owned(), json!(91));
        let unknown_error = decode_resource_index_pipeline_v2_checkpoint(&staged)
            .expect_err("unknown engines fail separately");
        assert_eq!(
            unknown_error.kind(),
            ResourceIndexPipelineCheckpointDecodeErrorKind::UnknownEngine
        );
        assert_eq!(unknown_error.observed_engine_version(), Some(91));
        assert_eq!(
            unknown_error.code(),
            RESOURCE_INDEX_PIPELINE_ENGINE_UNKNOWN_CODE
        );
    }

    #[test]
    fn checkpoint_rejects_frozen_route_and_request_drift() {
        let (snapshot, default_route, checkpoint) = checkpoint_fixture();
        checkpoint
            .validate(&snapshot, &default_route)
            .expect("exact frozen checkpoint");
        let work = checkpoint.current_work().expect("current work");
        let request = LlmToolboxSubmitRequest {
            job_id: "resource-index-run-test".to_owned(),
            step_id: work.step_id.clone(),
            channel_id: Some(work.frozen_route.route.channel_id.clone()),
            model_id: Some(work.frozen_route.route.model_id.clone()),
            definition_fingerprint: Some(work.frozen_route.route.definition_fingerprint.clone()),
            operation: work.frozen_route.operation,
            required_capabilities: work.frozen_route.required_capabilities.clone(),
            input: json!({"messages": [{"role": "user", "content": "classify"}]}),
            parameters: json!({}),
        };
        checkpoint
            .validate_request(&snapshot, &default_route, &request)
            .expect("exact request");

        let mut drifted_request = request;
        drifted_request.model_id = Some("different-model".to_owned());
        assert!(
            checkpoint
                .validate_request(&snapshot, &default_route, &drifted_request)
                .is_err()
        );

        let mut drifted_checkpoint = checkpoint;
        drifted_checkpoint.frozen_routes[0]
            .target
            .route
            .definition_fingerprint = "d".repeat(64);
        assert!(
            drifted_checkpoint
                .validate(&snapshot, &default_route)
                .is_err()
        );
    }

    #[test]
    fn checkpoint_budget_tracks_all_paid_outputs_and_bounded_derived_state() {
        assert_eq!(
            RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES,
            RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK
                * RESOURCE_INDEX_PIPELINE_FIELD_OUTPUT_MAX_BYTES
                * 2
                + RESOURCE_INDEX_PIPELINE_CHECKPOINT_FIXED_OVERHEAD_MAX_BYTES
        );
        const {
            assert!(
                RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES
                    > RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK
                        * RESOURCE_INDEX_PIPELINE_FIELD_OUTPUT_MAX_BYTES
            )
        };
        let (_, _, checkpoint) = checkpoint_fixture();
        let ordinary_checkpoint_bytes = serde_json::to_vec(&checkpoint)
            .expect("ordinary checkpoint serialization")
            .len();
        assert!(
            ordinary_checkpoint_bytes < RESOURCE_INDEX_PIPELINE_CHECKPOINT_FIXED_OVERHEAD_MAX_BYTES,
            "the hard ceiling must not become a preallocated steady-state buffer"
        );
    }

    #[test]
    fn classifier_only_checkpoint_accepts_pending_and_confirmed_decisions() {
        let (snapshot, default_route, mut checkpoint) = checkpoint_fixture();
        checkpoint.classification = Some(ResourceIndexClassificationDecision {
            profile_id: snapshot.profile_id.clone(),
            items: vec![crate::ResourceIndexItemClassificationDecision {
                item_id: "item-1".to_owned(),
                resolution: ResourceIndexItemClassificationResolution::Unresolved,
                pipeline_id: None,
                classification_id: None,
                confidence_basis_points: 3_000,
                needs_confirmation: true,
                rationale: "The evidence is ambiguous.".to_owned(),
            }],
        });
        checkpoint
            .retained_evidence_by_item
            .insert("item-1".to_owned(), Vec::new());
        checkpoint
            .validate(&snapshot, &default_route)
            .expect("pending classifier-only checkpoint");

        let selected = snapshot.item_plans.first().expect("item plan");
        let item = &mut checkpoint
            .classification
            .as_mut()
            .expect("classification")
            .items[0];
        item.resolution = ResourceIndexItemClassificationResolution::Resolved;
        item.pipeline_id = Some(selected.pipeline_id.clone());
        item.classification_id = Some(selected.classification_id.clone());
        item.needs_confirmation = false;
        checkpoint
            .validate(&snapshot, &default_route)
            .expect("confirmed classifier-only checkpoint");
    }

    #[test]
    fn legacy_checkpoint_with_empty_global_evidence_gains_item_ownership() {
        let (snapshot, _, mut checkpoint) = checkpoint_fixture();
        let selected = snapshot.item_plans.first().expect("item plan");
        checkpoint.classification = Some(ResourceIndexClassificationDecision {
            profile_id: snapshot.profile_id.clone(),
            items: vec![crate::ResourceIndexItemClassificationDecision {
                item_id: "item-001".to_owned(),
                resolution: crate::ResourceIndexItemClassificationResolution::Resolved,
                pipeline_id: Some(selected.pipeline_id.clone()),
                classification_id: Some(selected.classification_id.clone()),
                confidence_basis_points: 9_000,
                needs_confirmation: false,
                rationale: "fixture".to_owned(),
            }],
        });
        checkpoint.migrate_legacy_evidence();
        assert_eq!(
            checkpoint.retained_evidence_by_item,
            BTreeMap::from([("item-001".to_owned(), Vec::new())])
        );
    }

    #[test]
    fn checkpoint_decoder_normalizes_legacy_evidence_before_strict_validation() {
        let (snapshot, default_route, mut checkpoint) = checkpoint_fixture();
        checkpoint.legacy_retained_evidence_urls =
            vec!["https://legacy.example/evidence".to_owned()];
        let encoded = serde_json::to_value(checkpoint).expect("legacy checkpoint JSON");

        let normalized = decode_and_normalize_v2_checkpoint(&encoded, &snapshot, &default_route)
            .expect("legacy checkpoint normalizes");

        assert!(normalized.legacy_retained_evidence_urls.is_empty());
        normalized
            .validate(&snapshot, &default_route)
            .expect("normalized checkpoint remains strict");
        assert!(
            serde_json::to_value(&normalized)
                .expect("normalized wire")
                .get("retained_evidence_urls")
                .is_none(),
            "the next persistence boundary must not rewrite the legacy field"
        );
    }

    #[test]
    fn item_runtime_executes_local_and_terminal_nodes_and_reports_semantic_gaps() {
        let snapshot = resource_index_pipeline_batch_snapshot("quick").expect("quick snapshot");
        let plan = snapshot
            .item_plans
            .iter()
            .find(|plan| plan.classification_id == "resource.software")
            .expect("software plan");
        let item = ResourceManagerResourceItem {
            item_id: "software-001".to_owned(),
            source_labels: vec!["CPU-Z 2.16.zip".to_owned()],
            boundary_kind: Some(yichen_contracts::ResourceBoundaryKind::SingleFile),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: "CPU-Z 2.16.zip".to_owned(),
                role: "resource".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 1024,
                modified_at_unix_ms: Some(10),
                inspected_at_unix_ms: 10,
                detected_formats: vec!["zip".to_owned()],
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Complete,
                lightweight_technical: None,
            },
            llm_semantics: ResourceManagerItemLlmSemantics::default(),
            knowledge_indexed: false,
            information_indexed: false,
        };
        let outputs = plan
            .steps
            .iter()
            .filter(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
            .map(|step| ResourceIndexPipelineItemOutputCheckpoint {
                step_id: format!("fixture-{}", step.node_id),
                pipeline_id: plan.pipeline_id.clone(),
                plan_hash: plan.plan_hash.clone(),
                output: ResourceIndexItemNodeBatchOutput {
                    node_id: step.node_id.clone(),
                    items: vec![crate::ResourceIndexItemNodeFieldOutput {
                        item_id: item.item_id.clone(),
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
                },
            })
            .collect::<Vec<_>>();

        let materialized = materialize_resource_index_item_pipeline(plan, &item, &outputs, &[])
            .expect("closed item graph");
        assert_eq!(
            materialized.nodes.last().map(|node| node.node_id.as_str()),
            Some(plan.terminal_node_id.as_str())
        );
        assert!(materialized.nodes.iter().any(|node| {
            node.operation == "resource.index.enforce_static_software_boundary"
                && node.fields.first().is_some_and(|field| {
                    field.status == ResourceIndexFieldValueStatus::Known
                        && field.values == vec![json!("static_read_only")]
                })
        }));
        assert!(materialized.semantic_coverage.has_gaps());
        assert_eq!(materialized.semantic_coverage.known_fields, 0);
        assert!(materialized.semantic_coverage.unknown_fields > 0);

        let first_llm = plan
            .steps
            .iter()
            .find(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
            .expect("LLM step");
        let before = materialize_resource_index_item_pipeline_before(
            plan,
            &item,
            &[],
            &[],
            &first_llm.node_id,
        )
        .expect("local prefix");
        assert!(before.nodes.iter().all(|node| {
            matches!(
                node.kind,
                ResourceIndexPipelineNodeKind::Script | ResourceIndexPipelineNodeKind::Policy
            )
        }));
    }
}
