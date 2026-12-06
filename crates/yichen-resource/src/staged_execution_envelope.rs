//! Durable outer envelope for new boundary-first staged resource indexing.
//!
//! Historical raw v2/v3 checkpoints remain owned by their compatibility
//! executors. New staged runs persist this envelope from the first shallow
//! boundary decision through facts and an optional classification pipeline.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LlmToolboxOperation, LlmToolboxRoute, LlmToolboxSubmitRequest, RESOURCE_INDEX_FACT_MAX_ITEMS,
    RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES, RESOURCE_INDEX_PROMPT_ATTEMPTS,
    RESOURCE_MANAGER_INDEX_STAGED_EXECUTION_CONTEXT_MAX_BYTES,
    RESOURCE_MANAGER_INDEX_STAGED_EXECUTION_CONTEXT_SCHEMA_ID, ResourceIndexBoundaryReviewEntry,
    ResourceIndexPipelineBatchSnapshot, ResourceIndexPromptCatalog,
    ResourceIndexStageExecutionMode,
};

use crate::fact_research_v4::{
    RESOURCE_FACT_RESEARCH_CHECKPOINT_INVALID_CODE, RESOURCE_FACT_RESEARCH_ENGINE_OBSOLETE_CODE,
    ResourceFactResearchCommitUnitKind, ResourceFactResearchRestartDisposition,
    ResourceFactResearchV4Action, ResourceFactResearchV4Checkpoint,
    ResourceFactResearchV4CheckpointHeader, ResourceFactResearchV4ErrorKind,
    inspect_resource_fact_research_v4_checkpoint_header,
};
use crate::fact_review_unit::{
    resource_index_fact_review_internal_group_key, resource_index_fact_review_unit_id,
};
use crate::pipeline_runtime::{
    RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID, RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION,
    RESOURCE_INDEX_PIPELINE_ENGINE_VERSION, ResourceIndexPipelineRunCheckpoint,
    resource_index_request_matches_submission_variant,
};
use crate::prompt_catalog_runtime::{
    ResourceIndexCompiledPrompt, ResourceIndexPromptDynamicPayload,
    apply_resource_index_prompt_to_request,
};
use crate::resource_boundary_index::{
    RESOURCE_BOUNDARY_MODEL_OUTPUT_MAX_BYTES, ResourceBoundaryActivePhase,
    ResourceBoundaryIndexCheckpoint, ResourceBoundaryIndexProjection,
    ResourceBoundaryRuntimeStatus, ResourceBoundaryWorkItem, ResourceBoundaryWorkItemKind,
    apply_resource_boundary_work_output, build_resource_boundary_directory_request,
    build_resource_boundary_entry_request, parse_resource_boundary_directory_output,
    parse_resource_boundary_entry_output, prepare_next_resource_boundary_work,
    project_resource_boundary_checkpoint, resource_boundary_source_fingerprint_sha256,
};
use crate::staged_index_runtime::{ResourceStagedIndexAction, ResourceStagedIndexCheckpoint};

pub const RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_ID: &str =
    RESOURCE_MANAGER_INDEX_STAGED_EXECUTION_CONTEXT_SCHEMA_ID;
pub const RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION: u16 = 3;
pub const RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION: u16 = 3;
pub const RESOURCE_STAGED_BOUNDARY_DIRECTORY_PROMPT_ID: &str = "boundary.directory_decision";
pub const RESOURCE_STAGED_BOUNDARY_ENTRY_PROMPT_ID: &str = "boundary.entry_role";
pub const RESOURCE_STAGED_BOUNDARY_ATTEMPTS: usize = RESOURCE_INDEX_PROMPT_ATTEMPTS;
pub const RESOURCE_STAGED_EXECUTION_ENVELOPE_MAX_BYTES: usize =
    RESOURCE_MANAGER_INDEX_STAGED_EXECUTION_CONTEXT_MAX_BYTES;

const MAX_ROOT_BYTES: usize = 32 * 1_024;
const MAX_FILE_NAME_BYTES: usize = 1_024;
const MAX_PACKAGE_NAME_BYTES: usize = 1_024;
const SHA256_HEX_BYTES: usize = 64;
const LEGACY_RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION: u16 = 1;
const LEGACY_RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION: u16 = 1;
const PREVIOUS_RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION: u16 = 2;
const PREVIOUS_RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION: u16 = 2;
const FACT_UNIT_PLAN_SCHEMA_ID: &str = "yichen.resource_staged_execution.fact_unit_plan";
const FACT_UNIT_PLAN_SCHEMA_VERSION: u16 = 1;
const FACT_UNIT_RUN_ID_SCHEMA_ID: &str = "yichen.resource_staged_execution.fact_unit_run";
const FACT_UNIT_RUN_ID_PREFIX: &str = "resource-unit-";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedExecutionRootBinding {
    pub canonical_root: String,
    pub package_name: String,
}

impl ResourceStagedExecutionRootBinding {
    pub fn from_package_root(
        package_root: &Path,
    ) -> Result<Self, ResourceStagedExecutionEnvelopeError> {
        let canonical_root = package_root
            .canonicalize()
            .map_err(|_| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidRoot))?;
        if !canonical_root.is_dir() {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidRoot,
            ));
        }
        let package_name = canonical_root
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| valid_bounded_text(name, MAX_PACKAGE_NAME_BYTES))
            .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidRoot))?
            .to_owned();
        let canonical_root = canonical_root
            .to_str()
            .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidRoot))?;
        let binding = Self {
            canonical_root: canonical_root.to_owned(),
            package_name,
        };
        validate_root_binding(&binding)?;
        Ok(binding)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedExecutionCredentialBinding {
    pub credential_file_name: String,
    pub credential_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedExecutionBinding {
    pub run_id: String,
    pub entry_id: String,
    pub attempt_generation: u32,
    pub execution_mode: ResourceIndexStageExecutionMode,
    pub credential: ResourceStagedExecutionCredentialBinding,
    pub root: ResourceStagedExecutionRootBinding,
    pub frozen_route: LlmToolboxRoute,
    pub prompt_catalog_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedBoundaryPreparedWork {
    pub work_id: String,
    pub ordinal: u64,
    pub kind: ResourceBoundaryWorkItemKind,
    pub boundary_relative_path: String,
    pub entry_relative_path: Option<String>,
    pub step_id: String,
    pub attempt_index: u8,
    pub prompt_id: String,
    pub prompt_version: u64,
    pub template_sha256: String,
    pub request_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedLastAppliedWork {
    pub work_id: String,
    pub ordinal: u64,
    pub step_id: String,
    pub attempt_index: u8,
    pub prompt_id: String,
    pub prompt_version: u64,
    pub template_sha256: String,
    pub request_sha256: String,
}

impl From<&ResourceStagedBoundaryPreparedWork> for ResourceStagedLastAppliedWork {
    fn from(work: &ResourceStagedBoundaryPreparedWork) -> Self {
        Self {
            work_id: work.work_id.clone(),
            ordinal: work.ordinal,
            step_id: work.step_id.clone(),
            attempt_index: work.attempt_index,
            prompt_id: work.prompt_id.clone(),
            prompt_version: work.prompt_version,
            template_sha256: work.template_sha256.clone(),
            request_sha256: work.request_sha256.clone(),
        }
    }
}

/// Immutable boundary output carried through all later phases. The projection
/// owns the per-boundary shallow digests and their aggregate source fingerprint;
/// it never contains a retained child listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedBoundaryHandoff {
    pub projection: ResourceBoundaryIndexProjection,
    pub review: Vec<ResourceIndexBoundaryReviewEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// One indivisible Stage 1 execution and review-save unit.
pub struct ResourceStagedFactUnitPlanEntry {
    pub ordinal: u32,
    pub unit_id: String,
    pub unit_run_id: String,
    pub item_ids: Vec<String>,
    pub boundary_relative_paths: Vec<String>,
    pub containing_group: Option<String>,
    pub internal_group_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Canonical selected-coverage plan frozen before the first fact unit starts.
pub struct ResourceStagedFactUnitPlan {
    pub plan_sha256: String,
    #[serde(default)]
    pub selection: ResourceStagedFactUnitPlanSelection,
    pub entries: Vec<ResourceStagedFactUnitPlanEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "item_ids", rename_all = "snake_case")]
pub enum ResourceStagedFactUnitPlanSelection {
    #[default]
    All,
    Targeted(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
#[allow(clippy::large_enum_variant)]
pub enum ResourceStagedExecutionPhase {
    Boundary {
        checkpoint: ResourceBoundaryIndexCheckpoint,
        current_work: Option<ResourceStagedBoundaryPreparedWork>,
    },
    /// Schema v1 compatibility only. It may be decoded but never transitioned.
    Facts {
        boundary: ResourceStagedBoundaryHandoff,
        checkpoint: ResourceStagedIndexCheckpoint,
    },
    FactUnits {
        boundary: ResourceStagedBoundaryHandoff,
        plan: ResourceStagedFactUnitPlan,
        current_unit_index: u32,
        checkpoint: ResourceStagedIndexCheckpoint,
    },
    /// Current Stage 1 item research. This is a separate variant so an old
    /// query-plan checkpoint can never be decoded or resumed as v4 research.
    FactUnitsV4 {
        boundary: ResourceStagedBoundaryHandoff,
        plan: ResourceStagedFactUnitPlan,
        current_unit_index: u32,
        completed_unit_ids: Vec<String>,
        checkpoint: ResourceFactResearchV4Checkpoint,
    },
    BoundaryReviewReady {
        boundary: ResourceStagedBoundaryHandoff,
    },
    ReviewReady {
        boundary: ResourceStagedBoundaryHandoff,
        plan: ResourceStagedFactUnitPlan,
        completed_unit_ids: Vec<String>,
    },
    Pipeline {
        boundary: ResourceStagedBoundaryHandoff,
        checkpoint: ResourceIndexPipelineRunCheckpoint,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStagedExecutionEnvelope {
    pub schema_id: String,
    pub schema_version: u16,
    pub engine_version: u16,
    pub state_revision: u64,
    pub binding: ResourceStagedExecutionBinding,
    pub phase: ResourceStagedExecutionPhase,
    pub last_applied_work: Option<ResourceStagedLastAppliedWork>,
}

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum ResourceStagedBoundaryApplyDisposition {
    Applied,
    RetryPrepared { request: LlmToolboxSubmitRequest },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceStagedBoundaryInvocationState {
    Current,
    ConsumedByRetry,
    Applied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceStagedExecutionEnvelopeErrorKind {
    InvalidEnvelope,
    UnsupportedVersion,
    EnvelopeTooLarge,
    InvalidBinding,
    BindingMismatch,
    InvalidRoot,
    InvalidCredential,
    InvalidCatalog,
    PromptCompilationFailed,
    BoundaryRuntimeFailed,
    WorkMismatch,
    RequestMismatch,
    InvalidTransition,
    InvalidFactsCheckpoint,
    InvalidFactResearchCheckpoint,
    ObsoleteFactResearchEngine,
    InvalidFactUnitPlan,
    FactUnitMismatch,
    InvalidPipelineCheckpoint,
}

#[derive(Debug)]
pub struct ResourceStagedExecutionEnvelopeError {
    kind: ResourceStagedExecutionEnvelopeErrorKind,
}

impl ResourceStagedExecutionEnvelopeError {
    #[must_use]
    pub const fn kind(&self) -> ResourceStagedExecutionEnvelopeErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.kind {
            ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope => {
                "resource.staged_execution_envelope_invalid"
            }
            ResourceStagedExecutionEnvelopeErrorKind::UnsupportedVersion => {
                "resource.staged_execution_envelope_unsupported"
            }
            ResourceStagedExecutionEnvelopeErrorKind::EnvelopeTooLarge => {
                "resource.staged_execution_envelope_too_large"
            }
            ResourceStagedExecutionEnvelopeErrorKind::InvalidBinding => {
                "resource.staged_execution_binding_invalid"
            }
            ResourceStagedExecutionEnvelopeErrorKind::BindingMismatch => {
                "resource.staged_execution_binding_mismatch"
            }
            ResourceStagedExecutionEnvelopeErrorKind::InvalidRoot => {
                "resource.staged_execution_root_invalid"
            }
            ResourceStagedExecutionEnvelopeErrorKind::InvalidCredential => {
                "resource.staged_execution_credential_invalid"
            }
            ResourceStagedExecutionEnvelopeErrorKind::InvalidCatalog => {
                "resource.staged_execution_prompt_catalog_invalid"
            }
            ResourceStagedExecutionEnvelopeErrorKind::PromptCompilationFailed => {
                "resource.staged_execution_prompt_compile_failed"
            }
            ResourceStagedExecutionEnvelopeErrorKind::BoundaryRuntimeFailed => {
                "resource.staged_execution_boundary_runtime_failed"
            }
            ResourceStagedExecutionEnvelopeErrorKind::WorkMismatch => {
                "resource.staged_execution_boundary_work_mismatch"
            }
            ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch => {
                "resource.staged_execution_boundary_request_mismatch"
            }
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition => {
                "resource.staged_execution_transition_invalid"
            }
            ResourceStagedExecutionEnvelopeErrorKind::InvalidFactsCheckpoint => {
                "resource.staged_execution_facts_checkpoint_invalid"
            }
            ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint => {
                RESOURCE_FACT_RESEARCH_CHECKPOINT_INVALID_CODE
            }
            ResourceStagedExecutionEnvelopeErrorKind::ObsoleteFactResearchEngine => {
                RESOURCE_FACT_RESEARCH_ENGINE_OBSOLETE_CODE
            }
            ResourceStagedExecutionEnvelopeErrorKind::InvalidFactUnitPlan => {
                "resource.staged_execution_fact_unit_plan_invalid"
            }
            ResourceStagedExecutionEnvelopeErrorKind::FactUnitMismatch => {
                "resource.staged_execution_fact_unit_mismatch"
            }
            ResourceStagedExecutionEnvelopeErrorKind::InvalidPipelineCheckpoint => {
                "resource.staged_execution_pipeline_checkpoint_invalid"
            }
        }
    }
}

impl fmt::Display for ResourceStagedExecutionEnvelopeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for ResourceStagedExecutionEnvelopeError {}

impl ResourceStagedExecutionEnvelope {
    pub fn validate(&self) -> Result<(), ResourceStagedExecutionEnvelopeError> {
        if self.schema_id != RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_ID
            || !supported_envelope_version_pair(self.schema_version, self.engine_version)
        {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::UnsupportedVersion,
            ));
        }
        let version_phase_is_valid = match (self.schema_version, self.engine_version) {
            (
                LEGACY_RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION,
                LEGACY_RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
            ) => matches!(self.phase, ResourceStagedExecutionPhase::Facts { .. }),
            (
                PREVIOUS_RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION,
                PREVIOUS_RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
            ) => !matches!(
                self.phase,
                ResourceStagedExecutionPhase::Facts { .. }
                    | ResourceStagedExecutionPhase::FactUnitsV4 { .. }
            ),
            (
                RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION,
                RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
            ) => !matches!(
                self.phase,
                ResourceStagedExecutionPhase::Facts { .. }
                    | ResourceStagedExecutionPhase::FactUnits { .. }
            ),
            _ => false,
        };
        if !version_phase_is_valid {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::UnsupportedVersion,
            ));
        }
        validate_execution_binding(&self.binding)?;
        if let Some(last) = &self.last_applied_work {
            validate_last_applied_work(last, &self.binding)?;
        }
        match &self.phase {
            ResourceStagedExecutionPhase::Boundary {
                checkpoint,
                current_work,
            } => {
                validate_boundary_checkpoint_binding(checkpoint, &self.binding)?;
                if let Some(current) = current_work {
                    validate_prepared_work_shape(current, &self.binding)?;
                    validate_prepared_work_against_checkpoint(current, checkpoint)?;
                }
                if let Some(last) = &self.last_applied_work {
                    if last.ordinal >= checkpoint.next_work_ordinal {
                        return Err(envelope_error(
                            ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope,
                        ));
                    }
                }
            }
            ResourceStagedExecutionPhase::Facts {
                boundary,
                checkpoint,
            } => {
                validate_boundary_handoff(boundary, &self.binding)?;
                validate_facts_checkpoint_binding(checkpoint, boundary, &self.binding)?;
            }
            ResourceStagedExecutionPhase::FactUnits {
                boundary,
                plan,
                current_unit_index,
                checkpoint,
            } => {
                validate_boundary_handoff(boundary, &self.binding)?;
                validate_resource_staged_fact_unit_plan(boundary, &self.binding.run_id, plan)?;
                let entry = fact_unit_plan_entry(plan, *current_unit_index)?;
                validate_fact_unit_checkpoint_binding(checkpoint, boundary, &self.binding, entry)?;
            }
            ResourceStagedExecutionPhase::FactUnitsV4 {
                boundary,
                plan,
                current_unit_index,
                completed_unit_ids,
                checkpoint,
            } => {
                validate_boundary_handoff(boundary, &self.binding)?;
                validate_resource_staged_fact_unit_plan(boundary, &self.binding.run_id, plan)?;
                let entry = fact_unit_plan_entry(plan, *current_unit_index)?;
                validate_v4_completed_unit_prefix(plan, *current_unit_index, completed_unit_ids)?;
                validate_fact_research_checkpoint_binding(
                    checkpoint,
                    boundary,
                    &self.binding,
                    entry,
                )?;
            }
            ResourceStagedExecutionPhase::BoundaryReviewReady { boundary } => {
                validate_boundary_handoff(boundary, &self.binding)?;
                if boundary.review.is_empty() || !boundary.projection.requires_review {
                    return Err(envelope_error(
                        ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope,
                    ));
                }
            }
            ResourceStagedExecutionPhase::ReviewReady {
                boundary,
                plan,
                completed_unit_ids,
            } => {
                validate_boundary_handoff(boundary, &self.binding)?;
                validate_resource_staged_fact_unit_plan(boundary, &self.binding.run_id, plan)?;
                let expected = plan
                    .entries
                    .iter()
                    .map(|entry| entry.unit_id.as_str())
                    .collect::<Vec<_>>();
                if completed_unit_ids
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    != expected
                {
                    return Err(envelope_error(
                        ResourceStagedExecutionEnvelopeErrorKind::FactUnitMismatch,
                    ));
                }
            }
            ResourceStagedExecutionPhase::Pipeline {
                boundary,
                checkpoint,
            } => {
                validate_boundary_handoff(boundary, &self.binding)?;
                if !boundary.review.is_empty() {
                    return Err(envelope_error(
                        ResourceStagedExecutionEnvelopeErrorKind::InvalidPipelineCheckpoint,
                    ));
                }
                validate_pipeline_checkpoint_shape(checkpoint, boundary, &self.binding)?;
            }
        }
        let encoded = serde_json::to_vec(self).map_err(|_| {
            envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope)
        })?;
        if encoded.len() > RESOURCE_STAGED_EXECUTION_ENVELOPE_MAX_BYTES {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::EnvelopeTooLarge,
            ));
        }
        Ok(())
    }
}

pub fn initialize_resource_staged_execution_envelope(
    binding: ResourceStagedExecutionBinding,
    checkpoint: ResourceBoundaryIndexCheckpoint,
    prompt_catalog: &ResourceIndexPromptCatalog,
) -> Result<ResourceStagedExecutionEnvelope, ResourceStagedExecutionEnvelopeError> {
    validate_execution_binding(&binding)?;
    validate_prompt_catalog_binding(&binding, prompt_catalog)?;
    validate_boundary_checkpoint_binding(&checkpoint, &binding)?;
    let envelope = ResourceStagedExecutionEnvelope {
        schema_id: RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION,
        engine_version: RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
        state_revision: 0,
        binding,
        phase: ResourceStagedExecutionPhase::Boundary {
            checkpoint,
            current_work: None,
        },
        last_applied_work: None,
    };
    envelope.validate()?;
    Ok(envelope)
}

pub fn encode_resource_staged_execution_envelope(
    envelope: &ResourceStagedExecutionEnvelope,
) -> Result<Value, ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    serde_json::to_value(envelope)
        .map_err(|_| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope))
}

pub fn inspect_resource_staged_execution_fact_research_checkpoint_header(
    value: &Value,
) -> Result<Option<ResourceFactResearchV4CheckpointHeader>, ResourceStagedExecutionEnvelopeError> {
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    if object.get("schema_id").and_then(Value::as_str)
        != Some(RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_ID)
        || object.get("schema_version").and_then(Value::as_u64)
            != Some(u64::from(RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION))
        || object.get("engine_version").and_then(Value::as_u64)
            != Some(u64::from(RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION))
    {
        return Ok(None);
    }
    let Some(phase) = object.get("phase").and_then(Value::as_object) else {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint,
        ));
    };
    if phase.get("phase").and_then(Value::as_str) != Some("fact_units_v4") {
        return Ok(None);
    }
    let checkpoint = phase.get("checkpoint").ok_or_else(|| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint)
    })?;
    inspect_resource_fact_research_v4_checkpoint_header(checkpoint)
        .map(Some)
        .map_err(|error| match error.kind() {
            ResourceFactResearchV4ErrorKind::ObsoleteEngine => {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::ObsoleteFactResearchEngine)
            }
            _ => envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint,
            ),
        })
}

pub fn decode_resource_staged_execution_envelope(
    value: &Value,
) -> Result<ResourceStagedExecutionEnvelope, ResourceStagedExecutionEnvelopeError> {
    let encoded = serde_json::to_vec(value)
        .map_err(|_| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope))?;
    if encoded.len() > RESOURCE_STAGED_EXECUTION_ENVELOPE_MAX_BYTES {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::EnvelopeTooLarge,
        ));
    }
    let object = value
        .as_object()
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope))?;
    if object.get("schema_id").and_then(Value::as_str)
        != Some(RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_ID)
        || !object
            .get("schema_version")
            .and_then(Value::as_u64)
            .zip(object.get("engine_version").and_then(Value::as_u64))
            .and_then(|(schema_version, engine_version)| {
                Some((
                    u16::try_from(schema_version).ok()?,
                    u16::try_from(engine_version).ok()?,
                ))
            })
            .is_some_and(|(schema_version, engine_version)| {
                supported_envelope_version_pair(schema_version, engine_version)
            })
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::UnsupportedVersion,
        ));
    }
    let has_fact_research_checkpoint =
        inspect_resource_staged_execution_fact_research_checkpoint_header(value)?.is_some();
    let mut envelope = serde_json::from_value::<ResourceStagedExecutionEnvelope>(value.clone())
        .map_err(|_| {
            envelope_error(if has_fact_research_checkpoint {
                ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint
            } else {
                ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope
            })
        })?;
    match &mut envelope.phase {
        ResourceStagedExecutionPhase::Facts { checkpoint, .. }
        | ResourceStagedExecutionPhase::FactUnits { checkpoint, .. } => {
            checkpoint.migrate_legacy_external_scheduling_controls();
        }
        _ => {}
    }
    envelope.validate()?;
    Ok(envelope)
}

pub fn resource_staged_fact_unit_internal_group_key(
    containing_group: Option<&str>,
    boundary_relative_paths: &[String],
) -> Result<String, ResourceStagedExecutionEnvelopeError> {
    resource_index_fact_review_internal_group_key(containing_group, boundary_relative_paths)
        .map_err(|_| fact_unit_plan_error())
}

pub fn resource_staged_fact_unit_run_id(
    parent_run_id: &str,
    unit_identity_seed: &str,
) -> Result<String, ResourceStagedExecutionEnvelopeError> {
    if !valid_bounded_text(parent_run_id, MAX_ROOT_BYTES)
        || !valid_bounded_text(unit_identity_seed, MAX_ROOT_BYTES)
    {
        return Err(fact_unit_plan_error());
    }
    let encoded = serde_json::to_vec(&(
        FACT_UNIT_RUN_ID_SCHEMA_ID,
        FACT_UNIT_PLAN_SCHEMA_VERSION,
        parent_run_id,
        unit_identity_seed,
    ))
    .map_err(|_| fact_unit_plan_error())?;
    Ok(format!(
        "{FACT_UNIT_RUN_ID_PREFIX}{}",
        sha256_hex_bytes(&encoded)
    ))
}

fn resource_staged_fact_unit_execution_identity(
    parent_run_id: &str,
    source_fingerprint_sha256: &str,
    item_ids: &[String],
) -> Result<(String, String), ResourceStagedExecutionEnvelopeError> {
    // The executable sub-run must be known before the review unit is built,
    // while the review unit identity intentionally binds that exact sub-run.
    // Use the parent-bound review identity only as a deterministic seed; the
    // externally persisted unit ID is the second, sub-run-bound identity.
    let unit_identity_seed =
        resource_index_fact_review_unit_id(parent_run_id, source_fingerprint_sha256, item_ids)
            .map_err(|_| fact_unit_plan_error())?;
    let unit_run_id = resource_staged_fact_unit_run_id(parent_run_id, &unit_identity_seed)?;
    let unit_id =
        resource_index_fact_review_unit_id(&unit_run_id, source_fingerprint_sha256, item_ids)
            .map_err(|_| fact_unit_plan_error())?;
    Ok((unit_id, unit_run_id))
}

pub fn build_resource_staged_fact_unit_plan(
    boundary: &ResourceStagedBoundaryHandoff,
    parent_run_id: &str,
    entries: Vec<ResourceStagedFactUnitPlanEntry>,
) -> Result<ResourceStagedFactUnitPlan, ResourceStagedExecutionEnvelopeError> {
    build_resource_staged_fact_unit_plan_with_selection(
        boundary,
        parent_run_id,
        ResourceStagedFactUnitPlanSelection::All,
        entries,
    )
}

pub fn build_resource_staged_targeted_fact_unit_plan(
    boundary: &ResourceStagedBoundaryHandoff,
    parent_run_id: &str,
    target_item_ids: Vec<String>,
    entries: Vec<ResourceStagedFactUnitPlanEntry>,
) -> Result<ResourceStagedFactUnitPlan, ResourceStagedExecutionEnvelopeError> {
    build_resource_staged_fact_unit_plan_with_selection(
        boundary,
        parent_run_id,
        ResourceStagedFactUnitPlanSelection::Targeted(target_item_ids),
        entries,
    )
}

fn build_resource_staged_fact_unit_plan_with_selection(
    boundary: &ResourceStagedBoundaryHandoff,
    parent_run_id: &str,
    selection: ResourceStagedFactUnitPlanSelection,
    mut entries: Vec<ResourceStagedFactUnitPlanEntry>,
) -> Result<ResourceStagedFactUnitPlan, ResourceStagedExecutionEnvelopeError> {
    for entry in &mut entries {
        entry.item_ids.sort();
        entry.boundary_relative_paths.sort();
        if !strictly_sorted_unique(&entry.item_ids)
            || !strictly_sorted_unique(&entry.boundary_relative_paths)
        {
            return Err(fact_unit_plan_error());
        }
        entry.internal_group_key = resource_staged_fact_unit_internal_group_key(
            entry.containing_group.as_deref(),
            &entry.boundary_relative_paths,
        )?;
        (entry.unit_id, entry.unit_run_id) = resource_staged_fact_unit_execution_identity(
            parent_run_id,
            &boundary.projection.source_fingerprint_sha256,
            &entry.item_ids,
        )?;
    }
    entries.sort_by(compare_fact_unit_plan_entries);
    for (ordinal, entry) in entries.iter_mut().enumerate() {
        entry.ordinal = u32::try_from(ordinal).map_err(|_| fact_unit_plan_error())?;
    }
    let plan_sha256 = resource_staged_fact_unit_plan_sha256(&selection, &entries)?;
    let plan = ResourceStagedFactUnitPlan {
        plan_sha256,
        selection,
        entries,
    };
    validate_resource_staged_fact_unit_plan(boundary, parent_run_id, &plan)?;
    Ok(plan)
}

pub fn validate_resource_staged_fact_unit_plan(
    boundary: &ResourceStagedBoundaryHandoff,
    parent_run_id: &str,
    plan: &ResourceStagedFactUnitPlan,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    if plan.entries.is_empty()
        || !valid_bounded_text(parent_run_id, MAX_ROOT_BYTES)
        || !valid_sha256_hex(&plan.plan_sha256)
        || plan.plan_sha256
            != resource_staged_fact_unit_plan_sha256(&plan.selection, &plan.entries)?
    {
        return Err(fact_unit_plan_error());
    }

    let mut projection_items = BTreeMap::<&str, Option<&str>>::new();
    for item in &boundary.projection.items {
        if projection_items
            .insert(
                item.boundary_relative_path.as_str(),
                item.containing_group.as_deref(),
            )
            .is_some()
        {
            return Err(fact_unit_plan_error());
        }
    }

    let mut all_item_ids = BTreeSet::<&str>::new();
    let mut all_boundary_paths = BTreeSet::<&str>::new();
    let mut all_internal_group_keys = BTreeSet::<&str>::new();
    let mut total_item_count = 0usize;
    for (ordinal, entry) in plan.entries.iter().enumerate() {
        let expected_ordinal = u32::try_from(ordinal).map_err(|_| fact_unit_plan_error())?;
        if entry.ordinal != expected_ordinal
            || entry.item_ids.len() != entry.boundary_relative_paths.len()
            || entry.item_ids.is_empty()
            || !strictly_sorted_unique(&entry.item_ids)
            || !strictly_sorted_unique(&entry.boundary_relative_paths)
            || ordinal > 0
                && compare_fact_unit_plan_entries(&plan.entries[ordinal - 1], entry)
                    != std::cmp::Ordering::Less
        {
            return Err(fact_unit_plan_error());
        }
        total_item_count = total_item_count
            .checked_add(entry.item_ids.len())
            .ok_or_else(fact_unit_plan_error)?;
        if total_item_count > RESOURCE_INDEX_FACT_MAX_ITEMS {
            return Err(fact_unit_plan_error());
        }

        let expected_group_key = resource_staged_fact_unit_internal_group_key(
            entry.containing_group.as_deref(),
            &entry.boundary_relative_paths,
        )?;
        let (expected_unit_id, expected_unit_run_id) =
            resource_staged_fact_unit_execution_identity(
                parent_run_id,
                &boundary.projection.source_fingerprint_sha256,
                &entry.item_ids,
            )?;
        if entry.internal_group_key != expected_group_key
            || entry.unit_id != expected_unit_id
            || entry.unit_run_id != expected_unit_run_id
            || !all_internal_group_keys.insert(entry.internal_group_key.as_str())
        {
            return Err(fact_unit_plan_error());
        }

        for item_id in &entry.item_ids {
            if !valid_bounded_text(item_id, MAX_ROOT_BYTES)
                || !all_item_ids.insert(item_id.as_str())
            {
                return Err(fact_unit_plan_error());
            }
        }
        for boundary_path in &entry.boundary_relative_paths {
            let Some(projected_group) = projection_items.get(boundary_path.as_str()) else {
                return Err(fact_unit_plan_error());
            };
            if projected_group != &entry.containing_group.as_deref()
                || !all_boundary_paths.insert(boundary_path.as_str())
            {
                return Err(fact_unit_plan_error());
            }
        }
    }
    match &plan.selection {
        ResourceStagedFactUnitPlanSelection::All => {
            if total_item_count != boundary.projection.items.len()
                || all_boundary_paths.len() != projection_items.len()
            {
                return Err(fact_unit_plan_error());
            }
        }
        ResourceStagedFactUnitPlanSelection::Targeted(target_item_ids) => {
            if !strictly_sorted_unique(target_item_ids)
                || target_item_ids
                    .iter()
                    .any(|item_id| !all_item_ids.contains(item_id.as_str()))
                || target_item_ids.len() != all_item_ids.len()
            {
                return Err(fact_unit_plan_error());
            }
        }
    }
    Ok(())
}

pub fn validate_resource_staged_execution_binding(
    envelope: &ResourceStagedExecutionEnvelope,
    expected: &ResourceStagedExecutionBinding,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    validate_execution_binding(expected)?;
    if &envelope.binding != expected {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::BindingMismatch,
        ));
    }
    Ok(())
}

pub fn validate_resource_staged_execution_prompt_catalog(
    envelope: &ResourceStagedExecutionEnvelope,
    prompt_catalog: &ResourceIndexPromptCatalog,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    validate_prompt_catalog_binding(&envelope.binding, prompt_catalog)?;
    if let ResourceStagedExecutionPhase::Boundary {
        current_work: Some(current),
        ..
    } = &envelope.phase
    {
        validate_prompt_metadata(prompt_catalog, current)?;
    }
    if let Some(last) = &envelope.last_applied_work {
        validate_applied_prompt_metadata(prompt_catalog, last)?;
    }
    Ok(())
}

/// Prepares or reconstructs the exact Workbench request for the next atomic
/// boundary decision. A fresh durable work item always starts at catalog
/// attempt zero; an already prepared item is reconstructed byte-for-byte.
pub fn prepare_next_resource_staged_boundary_request(
    envelope: &mut ResourceStagedExecutionEnvelope,
    package_root: &Path,
    prompt_catalog: &ResourceIndexPromptCatalog,
) -> Result<Option<LlmToolboxSubmitRequest>, ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    validate_runtime_root(&envelope.binding.root, package_root)?;
    validate_prompt_catalog_binding(&envelope.binding, prompt_catalog)?;

    let (checkpoint, current_work) = match &envelope.phase {
        ResourceStagedExecutionPhase::Boundary {
            checkpoint,
            current_work,
        } => (checkpoint.clone(), current_work.clone()),
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
            ));
        }
    };

    let mut candidate_checkpoint = checkpoint.clone();
    let work = prepare_next_resource_boundary_work(package_root, &mut candidate_checkpoint)
        .map_err(|_| {
            envelope_error(ResourceStagedExecutionEnvelopeErrorKind::BoundaryRuntimeFailed)
        })?;
    let Some(work) = work else {
        if candidate_checkpoint != checkpoint {
            let mut candidate = envelope.clone();
            candidate.state_revision = next_state_revision(envelope.state_revision)?;
            candidate.phase = ResourceStagedExecutionPhase::Boundary {
                checkpoint: candidate_checkpoint,
                current_work: None,
            };
            validate_resource_staged_execution_transition(envelope, &candidate)?;
            *envelope = candidate;
        }
        return Ok(None);
    };

    let attempt_index = current_work
        .as_ref()
        .map_or(0, |current| current.attempt_index);
    let (prepared, request) =
        compile_boundary_work(&envelope.binding, prompt_catalog, &work, attempt_index)?;
    if let Some(current) = current_work {
        if current != prepared || candidate_checkpoint != checkpoint {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::WorkMismatch,
            ));
        }
        return Ok(Some(request));
    }

    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::Boundary {
        checkpoint: candidate_checkpoint,
        current_work: Some(prepared),
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(Some(request))
}

pub fn validate_resource_staged_boundary_invocation(
    envelope: &ResourceStagedExecutionEnvelope,
    package_root: &Path,
    prompt_catalog: &ResourceIndexPromptCatalog,
    request: &LlmToolboxSubmitRequest,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    validate_runtime_root(&envelope.binding.root, package_root)?;
    if validate_resource_staged_boundary_request(envelope, prompt_catalog, request)?
        != ResourceStagedBoundaryInvocationState::Current
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch,
        ));
    }
    Ok(())
}

pub fn validate_resource_staged_fact_research_invocation(
    envelope: &ResourceStagedExecutionEnvelope,
    request: &LlmToolboxSubmitRequest,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let checkpoint = match &envelope.phase {
        ResourceStagedExecutionPhase::FactUnitsV4 { checkpoint, .. } => checkpoint,
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch,
            ));
        }
    };
    checkpoint
        .validate_persisted_invocation_request(request)
        .map_err(|_| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch))
}

pub fn next_resource_staged_fact_research_request(
    envelope: &ResourceStagedExecutionEnvelope,
) -> Result<LlmToolboxSubmitRequest, ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let checkpoint = match &envelope.phase {
        ResourceStagedExecutionPhase::FactUnitsV4 { checkpoint, .. } => checkpoint,
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch,
            ));
        }
    };
    match checkpoint.next_action().map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint)
    })? {
        Some(ResourceFactResearchV4Action::SubmitLlm { request, .. }) => Ok(request),
        _ => Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch,
        )),
    }
}

/// Classifies a recovered accepted ledger request without applying its output
/// twice. `ConsumedByRetry` is the immediately preceding invalid semantic
/// attempt; `Applied` is fenced by `last_applied_work`.
pub fn classify_resource_staged_boundary_invocation(
    envelope: &ResourceStagedExecutionEnvelope,
    package_root: &Path,
    prompt_catalog: &ResourceIndexPromptCatalog,
    request: &LlmToolboxSubmitRequest,
) -> Result<ResourceStagedBoundaryInvocationState, ResourceStagedExecutionEnvelopeError> {
    validate_runtime_root(&envelope.binding.root, package_root)?;
    validate_resource_staged_boundary_request(envelope, prompt_catalog, request)
}

/// Validates a persisted boundary request using only its durable checkpoint.
/// Storage uses this form so recovery never depends on a directory being
/// currently mounted merely to authenticate an already paid invocation.
pub fn validate_resource_staged_boundary_request(
    envelope: &ResourceStagedExecutionEnvelope,
    prompt_catalog: &ResourceIndexPromptCatalog,
    request: &LlmToolboxSubmitRequest,
) -> Result<ResourceStagedBoundaryInvocationState, ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    validate_prompt_catalog_binding(&envelope.binding, prompt_catalog)?;
    request
        .validate()
        .map_err(|_| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch))?;
    let mut normalized_request = request.clone();
    normalized_request.migrate_legacy_external_scheduling_controls();
    normalized_request
        .validate_external()
        .map_err(|_| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch))?;

    let current_boundary = match &envelope.phase {
        ResourceStagedExecutionPhase::Boundary {
            checkpoint,
            current_work,
        } => Some((checkpoint, current_work.as_ref())),
        _ => None,
    };
    if let Some((checkpoint, Some(current))) = current_boundary {
        let work = boundary_work_from_checkpoint(checkpoint)?;
        let (expected, expected_request) = compile_boundary_work(
            &envelope.binding,
            prompt_catalog,
            &work,
            current.attempt_index,
        )?;
        if &expected == current
            && resource_index_request_matches_submission_variant(
                &expected_request,
                &normalized_request,
            )
        {
            return Ok(ResourceStagedBoundaryInvocationState::Current);
        }
    }
    if let Some(last) = &envelope.last_applied_work {
        if validate_request_against_applied_metadata(
            &envelope.binding,
            prompt_catalog,
            last,
            &normalized_request,
        )
        .is_ok()
        {
            return Ok(ResourceStagedBoundaryInvocationState::Applied);
        }
    }
    if let Some((checkpoint, Some(current))) = current_boundary {
        if current.attempt_index > 0 {
            let work = boundary_work_from_checkpoint(checkpoint)?;
            let (_, consumed_request) = compile_boundary_work(
                &envelope.binding,
                prompt_catalog,
                &work,
                current.attempt_index - 1,
            )?;
            if resource_index_request_matches_submission_variant(
                &consumed_request,
                &normalized_request,
            ) {
                return Ok(ResourceStagedBoundaryInvocationState::ConsumedByRetry);
            }
        }
    }
    Err(envelope_error(
        ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch,
    ))
}

/// Applies one terminal provider output to a cloned boundary checkpoint. Invalid
/// semantic output advances through the template's three frozen attempts; only
/// the third invalid result is projected fail-closed as mandatory review.
pub fn apply_resource_staged_boundary_output(
    envelope: &mut ResourceStagedExecutionEnvelope,
    package_root: &Path,
    prompt_catalog: &ResourceIndexPromptCatalog,
    request: &LlmToolboxSubmitRequest,
    output: &str,
) -> Result<ResourceStagedBoundaryApplyDisposition, ResourceStagedExecutionEnvelopeError> {
    validate_resource_staged_boundary_invocation(envelope, package_root, prompt_catalog, request)?;
    let (mut checkpoint, current) = match &envelope.phase {
        ResourceStagedExecutionPhase::Boundary {
            checkpoint,
            current_work: Some(current),
        } => (checkpoint.clone(), current.clone()),
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::WorkMismatch,
            ));
        }
    };
    let mut work_checkpoint = checkpoint.clone();
    let work = prepare_next_resource_boundary_work(package_root, &mut work_checkpoint)
        .map_err(|_| {
            envelope_error(ResourceStagedExecutionEnvelopeErrorKind::BoundaryRuntimeFailed)
        })?
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::WorkMismatch))?;

    if !boundary_output_is_valid(work.kind, output)
        && usize::from(current.attempt_index) + 1 < RESOURCE_STAGED_BOUNDARY_ATTEMPTS
    {
        let next_attempt = current.attempt_index.checked_add(1).ok_or_else(|| {
            envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition)
        })?;
        let (next_prepared, next_request) =
            compile_boundary_work(&envelope.binding, prompt_catalog, &work, next_attempt)?;
        let mut candidate = envelope.clone();
        candidate.state_revision = next_state_revision(envelope.state_revision)?;
        candidate.phase = ResourceStagedExecutionPhase::Boundary {
            checkpoint,
            current_work: Some(next_prepared),
        };
        validate_resource_staged_execution_transition(envelope, &candidate)?;
        *envelope = candidate;
        return Ok(ResourceStagedBoundaryApplyDisposition::RetryPrepared {
            request: next_request,
        });
    }

    apply_resource_boundary_work_output(&mut checkpoint, &current.work_id, output).map_err(
        |_| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::BoundaryRuntimeFailed),
    )?;
    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::Boundary {
        checkpoint,
        current_work: None,
    };
    candidate.last_applied_work = Some((&current).into());
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(ResourceStagedBoundaryApplyDisposition::Applied)
}

pub fn transition_resource_staged_execution_to_facts(
    envelope: &mut ResourceStagedExecutionEnvelope,
    boundary_review: Vec<ResourceIndexBoundaryReviewEntry>,
    facts_checkpoint: ResourceStagedIndexCheckpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let checkpoint = match &envelope.phase {
        ResourceStagedExecutionPhase::Boundary {
            checkpoint,
            current_work: None,
        } => checkpoint,
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
            ));
        }
    };
    if checkpoint.status == ResourceBoundaryRuntimeStatus::Running {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    let projection = project_resource_boundary_checkpoint(checkpoint).map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::BoundaryRuntimeFailed)
    })?;
    let boundary = ResourceStagedBoundaryHandoff {
        projection,
        review: boundary_review,
    };
    validate_boundary_handoff(&boundary, &envelope.binding)?;
    validate_facts_checkpoint_binding(&facts_checkpoint, &boundary, &envelope.binding)?;

    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::Facts {
        boundary,
        checkpoint: facts_checkpoint,
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn transition_resource_staged_execution_to_fact_units(
    envelope: &mut ResourceStagedExecutionEnvelope,
    boundary_review: Vec<ResourceIndexBoundaryReviewEntry>,
    plan: ResourceStagedFactUnitPlan,
    first_checkpoint: ResourceStagedIndexCheckpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let checkpoint = match &envelope.phase {
        ResourceStagedExecutionPhase::Boundary {
            checkpoint,
            current_work: None,
        } => checkpoint,
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
            ));
        }
    };
    if checkpoint.status == ResourceBoundaryRuntimeStatus::Running {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    let projection = project_resource_boundary_checkpoint(checkpoint).map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::BoundaryRuntimeFailed)
    })?;
    let boundary = ResourceStagedBoundaryHandoff {
        projection,
        review: boundary_review,
    };
    validate_boundary_handoff(&boundary, &envelope.binding)?;
    validate_resource_staged_fact_unit_plan(&boundary, &envelope.binding.run_id, &plan)?;
    let first_entry = fact_unit_plan_entry(&plan, 0)?;
    validate_fact_unit_checkpoint_binding(
        &first_checkpoint,
        &boundary,
        &envelope.binding,
        first_entry,
    )?;

    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::FactUnits {
        boundary,
        plan,
        current_unit_index: 0,
        checkpoint: first_checkpoint,
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn transition_resource_staged_execution_to_fact_units_v4(
    envelope: &mut ResourceStagedExecutionEnvelope,
    boundary_review: Vec<ResourceIndexBoundaryReviewEntry>,
    plan: ResourceStagedFactUnitPlan,
    first_checkpoint: ResourceFactResearchV4Checkpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let checkpoint = match &envelope.phase {
        ResourceStagedExecutionPhase::Boundary {
            checkpoint,
            current_work: None,
        } => checkpoint,
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
            ));
        }
    };
    if checkpoint.status == ResourceBoundaryRuntimeStatus::Running {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    let projection = project_resource_boundary_checkpoint(checkpoint).map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::BoundaryRuntimeFailed)
    })?;
    let boundary = ResourceStagedBoundaryHandoff {
        projection,
        review: boundary_review,
    };
    validate_boundary_handoff(&boundary, &envelope.binding)?;
    validate_resource_staged_fact_unit_plan(&boundary, &envelope.binding.run_id, &plan)?;
    let first_entry = fact_unit_plan_entry(&plan, 0)?;
    validate_fact_research_checkpoint_binding(
        &first_checkpoint,
        &boundary,
        &envelope.binding,
        first_entry,
    )?;
    if first_checkpoint.state_revision != 1
        || first_checkpoint.restart_disposition()
            != ResourceFactResearchRestartDisposition::DiscardWholeUncommittedUnit
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint,
        ));
    }

    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::FactUnitsV4 {
        boundary,
        plan,
        current_unit_index: 0,
        completed_unit_ids: Vec::new(),
        checkpoint: first_checkpoint,
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn complete_resource_staged_boundary_review_ready(
    envelope: &mut ResourceStagedExecutionEnvelope,
    boundary_review: Vec<ResourceIndexBoundaryReviewEntry>,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let checkpoint = match &envelope.phase {
        ResourceStagedExecutionPhase::Boundary {
            checkpoint,
            current_work: None,
        } => checkpoint,
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
            ));
        }
    };
    if checkpoint.status == ResourceBoundaryRuntimeStatus::Running {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    let projection = project_resource_boundary_checkpoint(checkpoint).map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::BoundaryRuntimeFailed)
    })?;
    let boundary = ResourceStagedBoundaryHandoff {
        projection,
        review: boundary_review,
    };
    validate_boundary_handoff(&boundary, &envelope.binding)?;
    if boundary.review.is_empty() {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }

    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::BoundaryReviewReady { boundary };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn update_resource_staged_fact_unit_checkpoint(
    envelope: &mut ResourceStagedExecutionEnvelope,
    next_checkpoint: ResourceStagedIndexCheckpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let (boundary, plan, current_unit_index, previous_checkpoint) = match &envelope.phase {
        ResourceStagedExecutionPhase::FactUnits {
            boundary,
            plan,
            current_unit_index,
            checkpoint,
        } => (
            boundary.clone(),
            plan.clone(),
            *current_unit_index,
            checkpoint,
        ),
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
            ));
        }
    };
    if next_checkpoint.state_revision
        != previous_checkpoint
            .state_revision
            .checked_add(1)
            .ok_or_else(|| {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition)
            })?
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    validate_facts_immutable_binding(previous_checkpoint, &next_checkpoint)?;
    let entry = fact_unit_plan_entry(&plan, current_unit_index)?;
    validate_fact_unit_checkpoint_binding(&next_checkpoint, &boundary, &envelope.binding, entry)?;

    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::FactUnits {
        boundary,
        plan,
        current_unit_index,
        checkpoint: next_checkpoint,
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn update_resource_staged_fact_unit_v4_checkpoint(
    envelope: &mut ResourceStagedExecutionEnvelope,
    next_checkpoint: ResourceFactResearchV4Checkpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let (boundary, plan, current_unit_index, completed_unit_ids, previous_checkpoint) =
        match &envelope.phase {
            ResourceStagedExecutionPhase::FactUnitsV4 {
                boundary,
                plan,
                current_unit_index,
                completed_unit_ids,
                checkpoint,
            } => (
                boundary.clone(),
                plan.clone(),
                *current_unit_index,
                completed_unit_ids.clone(),
                checkpoint,
            ),
            _ => {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
        };
    if next_checkpoint.state_revision
        != previous_checkpoint
            .state_revision
            .checked_add(1)
            .ok_or_else(|| {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition)
            })?
        || next_checkpoint.start != previous_checkpoint.start
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    let entry = fact_unit_plan_entry(&plan, current_unit_index)?;
    validate_fact_research_checkpoint_binding(
        &next_checkpoint,
        &boundary,
        &envelope.binding,
        entry,
    )?;

    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::FactUnitsV4 {
        boundary,
        plan,
        current_unit_index,
        completed_unit_ids,
        checkpoint: next_checkpoint,
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn advance_resource_staged_execution_to_next_fact_unit(
    envelope: &mut ResourceStagedExecutionEnvelope,
    expected_unit_id: &str,
    next_checkpoint: ResourceStagedIndexCheckpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let (boundary, plan, current_unit_index, previous_checkpoint) = match &envelope.phase {
        ResourceStagedExecutionPhase::FactUnits {
            boundary,
            plan,
            current_unit_index,
            checkpoint,
        } => (
            boundary.clone(),
            plan.clone(),
            *current_unit_index,
            checkpoint,
        ),
        _ => return Err(fact_unit_mismatch_error()),
    };
    let current_entry = fact_unit_plan_entry(&plan, current_unit_index)?;
    if current_entry.unit_id != expected_unit_id
        || !facts_checkpoint_ready_to_commit(previous_checkpoint)
    {
        return Err(fact_unit_mismatch_error());
    }
    let next_unit_index = current_unit_index
        .checked_add(1)
        .ok_or_else(fact_unit_mismatch_error)?;
    let next_entry = fact_unit_plan_entry(&plan, next_unit_index)?;
    if next_checkpoint.state_revision != 1 || next_checkpoint.facts_commit_ack.is_some() {
        return Err(fact_unit_mismatch_error());
    }
    validate_fact_unit_checkpoint_binding(
        &next_checkpoint,
        &boundary,
        &envelope.binding,
        next_entry,
    )?;

    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::FactUnits {
        boundary,
        plan,
        current_unit_index: next_unit_index,
        checkpoint: next_checkpoint,
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn advance_resource_staged_execution_to_next_fact_unit_v4(
    envelope: &mut ResourceStagedExecutionEnvelope,
    expected_unit_id: &str,
    next_checkpoint: ResourceFactResearchV4Checkpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let (boundary, plan, current_unit_index, mut completed_unit_ids, previous_checkpoint) =
        match &envelope.phase {
            ResourceStagedExecutionPhase::FactUnitsV4 {
                boundary,
                plan,
                current_unit_index,
                completed_unit_ids,
                checkpoint,
            } => (
                boundary.clone(),
                plan.clone(),
                *current_unit_index,
                completed_unit_ids.clone(),
                checkpoint,
            ),
            _ => return Err(fact_unit_mismatch_error()),
        };
    let current_entry = fact_unit_plan_entry(&plan, current_unit_index)?;
    if current_entry.unit_id != expected_unit_id
        || previous_checkpoint.restart_disposition()
            != ResourceFactResearchRestartDisposition::ReviewUnitAlreadyCommitted
    {
        return Err(fact_unit_mismatch_error());
    }
    let next_unit_index = current_unit_index
        .checked_add(1)
        .ok_or_else(fact_unit_mismatch_error)?;
    let next_entry = fact_unit_plan_entry(&plan, next_unit_index)?;
    if next_checkpoint.state_revision != 1
        || next_checkpoint.restart_disposition()
            != ResourceFactResearchRestartDisposition::DiscardWholeUncommittedUnit
    {
        return Err(fact_unit_mismatch_error());
    }
    validate_fact_research_checkpoint_binding(
        &next_checkpoint,
        &boundary,
        &envelope.binding,
        next_entry,
    )?;
    completed_unit_ids.push(current_entry.unit_id.clone());
    validate_v4_completed_unit_prefix(&plan, next_unit_index, &completed_unit_ids)?;

    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::FactUnitsV4 {
        boundary,
        plan,
        current_unit_index: next_unit_index,
        completed_unit_ids,
        checkpoint: next_checkpoint,
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn complete_resource_staged_execution_review_ready(
    envelope: &mut ResourceStagedExecutionEnvelope,
    expected_unit_id: &str,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let (boundary, plan, current_unit_index, checkpoint) = match &envelope.phase {
        ResourceStagedExecutionPhase::FactUnits {
            boundary,
            plan,
            current_unit_index,
            checkpoint,
        } => (
            boundary.clone(),
            plan.clone(),
            *current_unit_index,
            checkpoint,
        ),
        _ => return Err(fact_unit_mismatch_error()),
    };
    let current_entry = fact_unit_plan_entry(&plan, current_unit_index)?;
    if current_entry.unit_id != expected_unit_id
        || usize::try_from(current_unit_index)
            .ok()
            .and_then(|index| index.checked_add(1))
            != Some(plan.entries.len())
        || !facts_checkpoint_ready_to_commit(checkpoint)
    {
        return Err(fact_unit_mismatch_error());
    }
    let completed_unit_ids = plan
        .entries
        .iter()
        .map(|entry| entry.unit_id.clone())
        .collect();

    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::ReviewReady {
        boundary,
        plan,
        completed_unit_ids,
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn complete_resource_staged_execution_review_ready_v4(
    envelope: &mut ResourceStagedExecutionEnvelope,
    expected_unit_id: &str,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let (boundary, plan, current_unit_index, mut completed_unit_ids, checkpoint) =
        match &envelope.phase {
            ResourceStagedExecutionPhase::FactUnitsV4 {
                boundary,
                plan,
                current_unit_index,
                completed_unit_ids,
                checkpoint,
            } => (
                boundary.clone(),
                plan.clone(),
                *current_unit_index,
                completed_unit_ids.clone(),
                checkpoint,
            ),
            _ => return Err(fact_unit_mismatch_error()),
        };
    let current_entry = fact_unit_plan_entry(&plan, current_unit_index)?;
    if current_entry.unit_id != expected_unit_id
        || usize::try_from(current_unit_index)
            .ok()
            .and_then(|index| index.checked_add(1))
            != Some(plan.entries.len())
        || checkpoint.restart_disposition()
            != ResourceFactResearchRestartDisposition::ReviewUnitAlreadyCommitted
    {
        return Err(fact_unit_mismatch_error());
    }
    completed_unit_ids.push(current_entry.unit_id.clone());
    let expected = plan
        .entries
        .iter()
        .map(|entry| entry.unit_id.as_str())
        .collect::<Vec<_>>();
    if completed_unit_ids
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        != expected
    {
        return Err(fact_unit_mismatch_error());
    }

    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::ReviewReady {
        boundary,
        plan,
        completed_unit_ids,
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn update_resource_staged_facts_checkpoint(
    envelope: &mut ResourceStagedExecutionEnvelope,
    next_checkpoint: ResourceStagedIndexCheckpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let (boundary, previous_checkpoint) = match &envelope.phase {
        ResourceStagedExecutionPhase::Facts {
            boundary,
            checkpoint,
        } => (boundary.clone(), checkpoint),
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
            ));
        }
    };
    if next_checkpoint.state_revision
        != previous_checkpoint
            .state_revision
            .checked_add(1)
            .ok_or_else(|| {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition)
            })?
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    validate_facts_immutable_binding(previous_checkpoint, &next_checkpoint)?;
    validate_facts_checkpoint_binding(&next_checkpoint, &boundary, &envelope.binding)?;
    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::Facts {
        boundary,
        checkpoint: next_checkpoint,
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn transition_resource_staged_execution_to_pipeline(
    envelope: &mut ResourceStagedExecutionEnvelope,
    pipeline_checkpoint: ResourceIndexPipelineRunCheckpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let (boundary, facts_checkpoint) = match &envelope.phase {
        ResourceStagedExecutionPhase::Facts {
            boundary,
            checkpoint,
        } => (boundary.clone(), checkpoint),
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
            ));
        }
    };
    if !boundary.review.is_empty() {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    validate_pipeline_handoff(facts_checkpoint, &pipeline_checkpoint)?;
    validate_pipeline_checkpoint_shape(&pipeline_checkpoint, &boundary, &envelope.binding)?;
    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::Pipeline {
        boundary,
        checkpoint: pipeline_checkpoint,
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn update_resource_staged_pipeline_checkpoint(
    envelope: &mut ResourceStagedExecutionEnvelope,
    next_checkpoint: ResourceIndexPipelineRunCheckpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let (boundary, previous_checkpoint) = match &envelope.phase {
        ResourceStagedExecutionPhase::Pipeline {
            boundary,
            checkpoint,
        } => (boundary.clone(), checkpoint),
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
            ));
        }
    };
    if &next_checkpoint == previous_checkpoint {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    validate_pipeline_immutable_binding(previous_checkpoint, &next_checkpoint)?;
    validate_pipeline_checkpoint_shape(&next_checkpoint, &boundary, &envelope.binding)?;
    let mut candidate = envelope.clone();
    candidate.state_revision = next_state_revision(envelope.state_revision)?;
    candidate.phase = ResourceStagedExecutionPhase::Pipeline {
        boundary,
        checkpoint: next_checkpoint,
    };
    validate_resource_staged_execution_transition(envelope, &candidate)?;
    *envelope = candidate;
    Ok(())
}

pub fn validate_resource_staged_pipeline_checkpoint(
    envelope: &ResourceStagedExecutionEnvelope,
    snapshot: &ResourceIndexPipelineBatchSnapshot,
    batch_default_route: &LlmToolboxRoute,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    envelope.validate()?;
    let (boundary, checkpoint) = match &envelope.phase {
        ResourceStagedExecutionPhase::Pipeline {
            boundary,
            checkpoint,
        } => (boundary, checkpoint),
        _ => {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidPipelineCheckpoint,
            ));
        }
    };
    if batch_default_route != &envelope.binding.frozen_route
        || checkpoint.validate(snapshot, batch_default_route).is_err()
        || checkpoint.source_fingerprint != boundary.projection.source_fingerprint_sha256
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidPipelineCheckpoint,
        ));
    }
    Ok(())
}

/// Pure transition validation for storage CAS and invocation rotation. Equal
/// contexts are allowed because rotating to the next request need not alter the
/// already accepted phase checkpoint.
pub fn validate_resource_staged_execution_transition(
    previous: &ResourceStagedExecutionEnvelope,
    next: &ResourceStagedExecutionEnvelope,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    previous.validate()?;
    next.validate()?;
    if previous == next {
        return Ok(());
    }
    if is_legacy_facts_envelope(previous) || is_legacy_facts_envelope(next) {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    if previous.schema_id != next.schema_id
        || previous.schema_version != next.schema_version
        || previous.engine_version != next.engine_version
        || previous.binding != next.binding
        || next.state_revision
            != previous.state_revision.checked_add(1).ok_or_else(|| {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition)
            })?
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    match (&previous.phase, &next.phase) {
        (
            ResourceStagedExecutionPhase::Boundary {
                checkpoint: previous_checkpoint,
                current_work: previous_work,
            },
            ResourceStagedExecutionPhase::Boundary {
                checkpoint: next_checkpoint,
                current_work: next_work,
            },
        ) => validate_boundary_transition(
            previous,
            next,
            previous_checkpoint,
            previous_work.as_ref(),
            next_checkpoint,
            next_work.as_ref(),
        ),
        (
            ResourceStagedExecutionPhase::Boundary {
                checkpoint,
                current_work: None,
            },
            ResourceStagedExecutionPhase::Facts { boundary, .. },
        ) => {
            let projected = project_resource_boundary_checkpoint(checkpoint).map_err(|_| {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition)
            })?;
            if checkpoint.status == ResourceBoundaryRuntimeStatus::Running
                || projected != boundary.projection
                || previous.last_applied_work != next.last_applied_work
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
            Ok(())
        }
        (
            ResourceStagedExecutionPhase::BoundaryReviewReady {
                boundary: previous_boundary,
            },
            ResourceStagedExecutionPhase::ReviewReady {
                boundary: next_boundary,
                ..
            },
        ) => {
            let next_fences = next_boundary
                .projection
                .observed_fences
                .iter()
                .map(|fence| (fence.boundary_relative_path.as_str(), fence))
                .collect::<BTreeMap<_, _>>();
            if previous_boundary.projection.package_name != next_boundary.projection.package_name
                || previous_boundary.review.is_empty()
                || !previous_boundary.projection.requires_review
                || !next_boundary.review.is_empty()
                || next_boundary.projection.requires_review
                || previous_boundary
                    .projection
                    .observed_fences
                    .iter()
                    .any(|fence| {
                        next_fences
                            .get(fence.boundary_relative_path.as_str())
                            .is_none_or(|next_fence| *next_fence != fence)
                    })
                || previous.last_applied_work != next.last_applied_work
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
            Ok(())
        }
        (
            ResourceStagedExecutionPhase::ReviewReady {
                boundary: previous_boundary,
                plan: previous_plan,
                completed_unit_ids: previous_completed,
            },
            ResourceStagedExecutionPhase::ReviewReady {
                boundary: next_boundary,
                plan: next_plan,
                completed_unit_ids: next_completed,
            },
        ) => {
            let next_fences = next_boundary
                .projection
                .observed_fences
                .iter()
                .map(|fence| (fence.boundary_relative_path.as_str(), fence))
                .collect::<BTreeMap<_, _>>();
            if previous_boundary.projection.package_name != next_boundary.projection.package_name
                || previous_boundary.projection.requires_review
                || next_boundary.projection.requires_review
                || !previous_boundary.review.is_empty()
                || !next_boundary.review.is_empty()
                || previous_plan.entries.is_empty()
                || next_plan.entries.is_empty()
                || previous_completed
                    != &previous_plan
                        .entries
                        .iter()
                        .map(|entry| entry.unit_id.clone())
                        .collect::<Vec<_>>()
                || next_completed
                    != &next_plan
                        .entries
                        .iter()
                        .map(|entry| entry.unit_id.clone())
                        .collect::<Vec<_>>()
                || previous_boundary
                    .projection
                    .observed_fences
                    .iter()
                    .any(|fence| {
                        next_fences
                            .get(fence.boundary_relative_path.as_str())
                            .is_none_or(|next_fence| *next_fence != fence)
                    })
                || previous.last_applied_work != next.last_applied_work
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
            Ok(())
        }
        (
            ResourceStagedExecutionPhase::Boundary {
                checkpoint,
                current_work: None,
            },
            ResourceStagedExecutionPhase::BoundaryReviewReady { boundary },
        ) => {
            let projected = project_resource_boundary_checkpoint(checkpoint).map_err(|_| {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition)
            })?;
            if checkpoint.status == ResourceBoundaryRuntimeStatus::Running
                || projected != boundary.projection
                || boundary.review.is_empty()
                || previous.last_applied_work != next.last_applied_work
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
            Ok(())
        }
        (
            ResourceStagedExecutionPhase::Boundary {
                checkpoint,
                current_work: None,
            },
            ResourceStagedExecutionPhase::FactUnits {
                boundary,
                plan,
                current_unit_index,
                checkpoint: facts_checkpoint,
            },
        ) => {
            let projected = project_resource_boundary_checkpoint(checkpoint).map_err(|_| {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition)
            })?;
            let first_entry = fact_unit_plan_entry(plan, 0)?;
            if checkpoint.status == ResourceBoundaryRuntimeStatus::Running
                || projected != boundary.projection
                || *current_unit_index != 0
                || previous.last_applied_work != next.last_applied_work
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
            validate_fact_unit_checkpoint_binding(
                facts_checkpoint,
                boundary,
                &next.binding,
                first_entry,
            )
        }
        (
            ResourceStagedExecutionPhase::Boundary {
                checkpoint,
                current_work: None,
            },
            ResourceStagedExecutionPhase::FactUnitsV4 {
                boundary,
                plan,
                current_unit_index,
                completed_unit_ids,
                checkpoint: facts_checkpoint,
            },
        ) => {
            let projected = project_resource_boundary_checkpoint(checkpoint).map_err(|_| {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition)
            })?;
            let first_entry = fact_unit_plan_entry(plan, 0)?;
            if checkpoint.status == ResourceBoundaryRuntimeStatus::Running
                || projected != boundary.projection
                || *current_unit_index != 0
                || !completed_unit_ids.is_empty()
                || previous.last_applied_work != next.last_applied_work
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
            validate_fact_research_checkpoint_binding(
                facts_checkpoint,
                boundary,
                &next.binding,
                first_entry,
            )
        }
        (
            ResourceStagedExecutionPhase::FactUnits {
                boundary: previous_boundary,
                plan: previous_plan,
                current_unit_index: previous_unit_index,
                checkpoint: previous_checkpoint,
            },
            ResourceStagedExecutionPhase::FactUnits {
                boundary: next_boundary,
                plan: next_plan,
                current_unit_index: next_unit_index,
                checkpoint: next_checkpoint,
            },
        ) => {
            if previous_boundary != next_boundary
                || previous_plan != next_plan
                || previous.last_applied_work != next.last_applied_work
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
            if previous_unit_index == next_unit_index {
                if next_checkpoint.state_revision
                    != previous_checkpoint
                        .state_revision
                        .checked_add(1)
                        .ok_or_else(|| {
                            envelope_error(
                                ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                            )
                        })?
                {
                    return Err(envelope_error(
                        ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                    ));
                }
                return validate_facts_immutable_binding(previous_checkpoint, next_checkpoint);
            }
            if next_unit_index
                != &previous_unit_index
                    .checked_add(1)
                    .ok_or_else(fact_unit_mismatch_error)?
                || !facts_checkpoint_ready_to_commit(previous_checkpoint)
                || next_checkpoint.state_revision != 1
                || next_checkpoint.facts_commit_ack.is_some()
            {
                return Err(fact_unit_mismatch_error());
            }
            let next_entry = fact_unit_plan_entry(next_plan, *next_unit_index)?;
            validate_fact_unit_checkpoint_binding(
                next_checkpoint,
                next_boundary,
                &next.binding,
                next_entry,
            )
        }
        (
            ResourceStagedExecutionPhase::FactUnitsV4 {
                boundary: previous_boundary,
                plan: previous_plan,
                current_unit_index: previous_unit_index,
                completed_unit_ids: previous_completed,
                checkpoint: previous_checkpoint,
            },
            ResourceStagedExecutionPhase::FactUnitsV4 {
                boundary: next_boundary,
                plan: next_plan,
                current_unit_index: next_unit_index,
                completed_unit_ids: next_completed,
                checkpoint: next_checkpoint,
            },
        ) => {
            if previous_boundary != next_boundary
                || previous_plan != next_plan
                || previous.last_applied_work != next.last_applied_work
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
            if previous_unit_index == next_unit_index {
                if previous_completed != next_completed
                    || next_checkpoint.state_revision
                        != previous_checkpoint
                            .state_revision
                            .checked_add(1)
                            .ok_or_else(|| {
                                envelope_error(
                                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                                )
                            })?
                    || next_checkpoint.start != previous_checkpoint.start
                {
                    return Err(envelope_error(
                        ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                    ));
                }
                let entry = fact_unit_plan_entry(next_plan, *next_unit_index)?;
                return validate_fact_research_checkpoint_binding(
                    next_checkpoint,
                    next_boundary,
                    &next.binding,
                    entry,
                );
            }
            if next_unit_index
                != &previous_unit_index
                    .checked_add(1)
                    .ok_or_else(fact_unit_mismatch_error)?
                || previous_checkpoint.restart_disposition()
                    != ResourceFactResearchRestartDisposition::ReviewUnitAlreadyCommitted
                || next_checkpoint.state_revision != 1
                || next_checkpoint.restart_disposition()
                    != ResourceFactResearchRestartDisposition::DiscardWholeUncommittedUnit
            {
                return Err(fact_unit_mismatch_error());
            }
            let mut expected_completed = previous_completed.clone();
            expected_completed.push(
                fact_unit_plan_entry(previous_plan, *previous_unit_index)?
                    .unit_id
                    .clone(),
            );
            if next_completed != &expected_completed {
                return Err(fact_unit_mismatch_error());
            }
            let next_entry = fact_unit_plan_entry(next_plan, *next_unit_index)?;
            validate_fact_research_checkpoint_binding(
                next_checkpoint,
                next_boundary,
                &next.binding,
                next_entry,
            )
        }
        (
            ResourceStagedExecutionPhase::FactUnits {
                boundary: previous_boundary,
                plan: previous_plan,
                current_unit_index,
                checkpoint,
            },
            ResourceStagedExecutionPhase::ReviewReady {
                boundary: next_boundary,
                plan: next_plan,
                ..
            },
        ) => {
            if previous_boundary != next_boundary
                || previous_plan != next_plan
                || previous.last_applied_work != next.last_applied_work
                || usize::try_from(*current_unit_index)
                    .ok()
                    .and_then(|index| index.checked_add(1))
                    != Some(previous_plan.entries.len())
                || !facts_checkpoint_ready_to_commit(checkpoint)
            {
                return Err(fact_unit_mismatch_error());
            }
            Ok(())
        }
        (
            ResourceStagedExecutionPhase::FactUnitsV4 {
                boundary: previous_boundary,
                plan: previous_plan,
                current_unit_index,
                completed_unit_ids,
                checkpoint,
            },
            ResourceStagedExecutionPhase::ReviewReady {
                boundary: next_boundary,
                plan: next_plan,
                completed_unit_ids: next_completed,
            },
        ) => {
            let mut expected_completed = completed_unit_ids.clone();
            expected_completed.push(
                fact_unit_plan_entry(previous_plan, *current_unit_index)?
                    .unit_id
                    .clone(),
            );
            if previous_boundary != next_boundary
                || previous_plan != next_plan
                || previous.last_applied_work != next.last_applied_work
                || usize::try_from(*current_unit_index)
                    .ok()
                    .and_then(|index| index.checked_add(1))
                    != Some(previous_plan.entries.len())
                || checkpoint.restart_disposition()
                    != ResourceFactResearchRestartDisposition::ReviewUnitAlreadyCommitted
                || next_completed != &expected_completed
            {
                return Err(fact_unit_mismatch_error());
            }
            Ok(())
        }
        (
            ResourceStagedExecutionPhase::Facts {
                boundary: previous_boundary,
                checkpoint: previous_checkpoint,
            },
            ResourceStagedExecutionPhase::Facts {
                boundary: next_boundary,
                checkpoint: next_checkpoint,
            },
        ) => {
            if previous_boundary != next_boundary
                || previous.last_applied_work != next.last_applied_work
                || next_checkpoint.state_revision
                    != previous_checkpoint
                        .state_revision
                        .checked_add(1)
                        .ok_or_else(|| {
                            envelope_error(
                                ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                            )
                        })?
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
            validate_facts_immutable_binding(previous_checkpoint, next_checkpoint)
        }
        (
            ResourceStagedExecutionPhase::Facts {
                boundary: previous_boundary,
                checkpoint: facts_checkpoint,
            },
            ResourceStagedExecutionPhase::Pipeline {
                boundary: next_boundary,
                checkpoint: pipeline_checkpoint,
            },
        ) => {
            if previous_boundary != next_boundary
                || previous.last_applied_work != next.last_applied_work
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
            validate_pipeline_handoff(facts_checkpoint, pipeline_checkpoint)
        }
        (
            ResourceStagedExecutionPhase::Pipeline {
                boundary: previous_boundary,
                checkpoint: previous_checkpoint,
            },
            ResourceStagedExecutionPhase::Pipeline {
                boundary: next_boundary,
                checkpoint: next_checkpoint,
            },
        ) => {
            if previous_boundary != next_boundary
                || previous.last_applied_work != next.last_applied_work
                || previous_checkpoint == next_checkpoint
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
            validate_pipeline_immutable_binding(previous_checkpoint, next_checkpoint)
        }
        _ => Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        )),
    }
}

pub fn validate_resource_staged_execution_value_transition(
    previous: &Value,
    next: &Value,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    let previous = decode_resource_staged_execution_envelope(previous)?;
    let next = decode_resource_staged_execution_envelope(next)?;
    validate_resource_staged_execution_transition(&previous, &next)
}

fn boundary_work_from_checkpoint(
    checkpoint: &ResourceBoundaryIndexCheckpoint,
) -> Result<ResourceBoundaryWorkItem, ResourceStagedExecutionEnvelopeError> {
    let active = checkpoint
        .active_boundary
        .as_ref()
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::WorkMismatch))?;
    let (kind, entry_relative_path, request) = match active.phase {
        ResourceBoundaryActivePhase::DirectoryDecision => (
            ResourceBoundaryWorkItemKind::Directory,
            None,
            build_resource_boundary_directory_request(&active.scan),
        ),
        ResourceBoundaryActivePhase::EntryDecisions => {
            let entry = usize::try_from(active.next_entry_index)
                .ok()
                .and_then(|index| active.scan.entries.get(index))
                .ok_or_else(|| {
                    envelope_error(ResourceStagedExecutionEnvelopeErrorKind::WorkMismatch)
                })?;
            (
                ResourceBoundaryWorkItemKind::Entry,
                Some(entry.relative_path.clone()),
                build_resource_boundary_entry_request(&active.scan, &entry.relative_path),
            )
        }
    };
    let request = request.map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::BoundaryRuntimeFailed)
    })?;
    let target = entry_relative_path
        .as_deref()
        .unwrap_or(&active.scan.boundary_relative_path);
    let kind_label = match kind {
        ResourceBoundaryWorkItemKind::Directory => "directory",
        ResourceBoundaryWorkItemKind::Entry => "entry",
    };
    Ok(ResourceBoundaryWorkItem {
        work_id: format!(
            "resource-boundary-v1/{}/{kind_label}/{target}",
            checkpoint.next_work_ordinal
        ),
        ordinal: checkpoint.next_work_ordinal,
        kind,
        boundary_relative_path: active.scan.boundary_relative_path.clone(),
        entry_relative_path,
        request,
    })
}

fn compile_boundary_work(
    binding: &ResourceStagedExecutionBinding,
    prompt_catalog: &ResourceIndexPromptCatalog,
    work: &ResourceBoundaryWorkItem,
    attempt_index: u8,
) -> Result<
    (ResourceStagedBoundaryPreparedWork, LlmToolboxSubmitRequest),
    ResourceStagedExecutionEnvelopeError,
> {
    validate_prompt_catalog_binding(binding, prompt_catalog)?;
    let prompt_id = boundary_prompt_id(work.kind);
    let step_id =
        resource_staged_boundary_step_id(binding.attempt_generation, work.ordinal, attempt_index);
    let payload = boundary_prompt_payload(prompt_catalog, prompt_id, work)?;
    let mut request = LlmToolboxSubmitRequest {
        job_id: binding.run_id.clone(),
        step_id: step_id.clone(),
        channel_id: Some(binding.frozen_route.channel_id.clone()),
        model_id: Some(binding.frozen_route.model_id.clone()),
        definition_fingerprint: Some(binding.frozen_route.definition_fingerprint.clone()),
        operation: LlmToolboxOperation::Chat,
        required_capabilities: Vec::new(),
        input: json!({}),
        parameters: json!({}),
    };
    let compiled = apply_resource_index_prompt_to_request(
        &mut request,
        prompt_catalog,
        prompt_id,
        payload,
        usize::from(attempt_index),
    )
    .map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::PromptCompilationFailed)
    })?;
    request.validate_external().map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::PromptCompilationFailed)
    })?;
    let prepared = prepared_work(work, step_id, attempt_index, &compiled);
    validate_prepared_work_shape(&prepared, binding)?;
    Ok((prepared, request))
}

fn prepared_work(
    work: &ResourceBoundaryWorkItem,
    step_id: String,
    attempt_index: u8,
    compiled: &ResourceIndexCompiledPrompt,
) -> ResourceStagedBoundaryPreparedWork {
    ResourceStagedBoundaryPreparedWork {
        work_id: work.work_id.clone(),
        ordinal: work.ordinal,
        kind: work.kind,
        boundary_relative_path: work.boundary_relative_path.clone(),
        entry_relative_path: work.entry_relative_path.clone(),
        step_id,
        attempt_index,
        prompt_id: compiled.prompt_id.clone(),
        prompt_version: compiled.prompt_version,
        template_sha256: compiled.template_sha256.clone(),
        request_sha256: compiled.request_sha256.clone(),
    }
}

fn boundary_prompt_payload(
    prompt_catalog: &ResourceIndexPromptCatalog,
    prompt_id: &str,
    work: &ResourceBoundaryWorkItem,
) -> Result<ResourceIndexPromptDynamicPayload, ResourceStagedExecutionEnvelopeError> {
    let source = serde_json::from_str::<Value>(&work.request.user_data_json).map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::BoundaryRuntimeFailed)
    })?;
    let object = source.as_object().ok_or_else(|| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::BoundaryRuntimeFailed)
    })?;
    let template = prompt_catalog
        .template(prompt_id)
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidCatalog))?;
    let task_identity = json!({
        "task": match work.kind {
            ResourceBoundaryWorkItemKind::Directory => "decide_current_directory_boundary",
            ResourceBoundaryWorkItemKind::Entry => "decide_current_entry_role",
        },
        "work_id": work.work_id,
        "ordinal": work.ordinal,
    });
    let package_mechanical_context = Some(json!({
        "package_name": object.get("package_name").cloned().unwrap_or(Value::Null),
        "current_boundary": object.get("current_boundary").cloned().unwrap_or(Value::Null),
        "depth": object.get("depth").cloned().unwrap_or(Value::Null),
        "immediate_entry_count": object
            .get("immediate_entry_count")
            .cloned()
            .unwrap_or(Value::Null),
    }));
    let (item_mechanical_context, untrusted_source_data) = match work.kind {
        ResourceBoundaryWorkItemKind::Directory => (
            None,
            json!({
                "immediate_entry_sample": object
                    .get("immediate_entry_sample")
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "sample_count": object.get("sample_count").cloned().unwrap_or(Value::Null),
                "sample_truncated": object
                    .get("sample_truncated")
                    .cloned()
                    .unwrap_or(Value::Null),
            }),
        ),
        ResourceBoundaryWorkItemKind::Entry => {
            let entry = object.get("entry").cloned().ok_or_else(|| {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::BoundaryRuntimeFailed)
            })?;
            (
                Some(json!({"current_entry": entry.clone()})),
                json!({"current_entry_name_and_metadata": entry}),
            )
        }
    };
    Ok(ResourceIndexPromptDynamicPayload {
        task_identity,
        field_definition: None,
        field_prerequisites: None,
        item_instruction: None,
        package_mechanical_context,
        item_mechanical_context,
        package_reference_context: None,
        item_evidence_hits: None,
        classification_options: None,
        untrusted_source_data,
        response_contract: template.response_schema.clone(),
    })
}

fn validate_execution_binding(
    binding: &ResourceStagedExecutionBinding,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    if !valid_identifier(&binding.run_id)
        || !valid_identifier(&binding.entry_id)
        || binding.attempt_generation == 0
        || binding.execution_mode.is_legacy_compatibility()
        || binding.prompt_catalog_revision == 0
        || binding.frozen_route.validate().is_err()
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidBinding,
        ));
    }
    validate_root_binding(&binding.root)?;
    validate_credential_binding(&binding.credential)?;
    Ok(())
}

fn validate_root_binding(
    root: &ResourceStagedExecutionRootBinding,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    if !valid_bounded_text(&root.canonical_root, MAX_ROOT_BYTES)
        || !valid_bounded_text(&root.package_name, MAX_PACKAGE_NAME_BYTES)
        || root.package_name.contains(['/', '\\'])
        || root
            .canonical_root
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            != Some(root.package_name.as_str())
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidRoot,
        ));
    }
    Ok(())
}

fn validate_credential_binding(
    credential: &ResourceStagedExecutionCredentialBinding,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    if credential.credential_revision == 0
        || !valid_bounded_text(&credential.credential_file_name, MAX_FILE_NAME_BYTES)
        || credential.credential_file_name.contains(['/', '\\'])
        || !credential
            .credential_file_name
            .to_ascii_lowercase()
            .ends_with(".ycr")
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidCredential,
        ));
    }
    Ok(())
}

fn validate_runtime_root(
    expected: &ResourceStagedExecutionRootBinding,
    package_root: &Path,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    let observed = ResourceStagedExecutionRootBinding::from_package_root(package_root)?;
    if &observed != expected {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::BindingMismatch,
        ));
    }
    Ok(())
}

fn validate_prompt_catalog_binding(
    binding: &ResourceStagedExecutionBinding,
    prompt_catalog: &ResourceIndexPromptCatalog,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    if prompt_catalog.validate().is_err()
        || prompt_catalog.revision != binding.prompt_catalog_revision
        || prompt_catalog
            .template(RESOURCE_STAGED_BOUNDARY_DIRECTORY_PROMPT_ID)
            .is_none()
        || prompt_catalog
            .template(RESOURCE_STAGED_BOUNDARY_ENTRY_PROMPT_ID)
            .is_none()
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidCatalog,
        ));
    }
    Ok(())
}

fn validate_boundary_checkpoint_binding(
    checkpoint: &ResourceBoundaryIndexCheckpoint,
    binding: &ResourceStagedExecutionBinding,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    checkpoint
        .validate()
        .map_err(|_| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope))?;
    if checkpoint.package_name != binding.root.package_name
        || !checkpoint
            .ignored_root_entry_names
            .iter()
            .any(|name| name == &binding.credential.credential_file_name)
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::BindingMismatch,
        ));
    }
    Ok(())
}

fn validate_boundary_handoff(
    boundary: &ResourceStagedBoundaryHandoff,
    binding: &ResourceStagedExecutionBinding,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    let projection = &boundary.projection;
    if projection.package_name != binding.root.package_name
        || projection.requires_review == boundary.review.is_empty()
        || projection.requires_review == projection.review.is_empty()
        || !valid_sha256_hex(&projection.source_fingerprint_sha256)
        || resource_boundary_source_fingerprint_sha256(&projection.observed_fences)
            .map_or(true, |digest| {
                digest != projection.source_fingerprint_sha256
            })
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope,
        ));
    }
    let mut previous_review_id: Option<&str> = None;
    for review in &boundary.review {
        review.validate().map_err(|_| {
            envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope)
        })?;
        if previous_review_id.is_some_and(|previous| previous >= review.review_id.as_str()) {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope,
            ));
        }
        previous_review_id = Some(&review.review_id);
    }
    let mut projected_review = projection
        .review
        .iter()
        .map(|review| {
            (
                review.boundary_relative_path.as_str(),
                review.reason.as_str(),
            )
        })
        .collect::<Vec<_>>();
    projected_review.sort_unstable();
    let mut contract_review = boundary
        .review
        .iter()
        .map(|review| {
            (
                review.boundary_relative_path.as_str(),
                review.reason.as_str(),
            )
        })
        .collect::<Vec<_>>();
    contract_review.sort_unstable();
    if contract_review != projected_review {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope,
        ));
    }
    Ok(())
}

fn validate_facts_checkpoint_binding(
    checkpoint: &ResourceStagedIndexCheckpoint,
    boundary: &ResourceStagedBoundaryHandoff,
    binding: &ResourceStagedExecutionBinding,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    checkpoint.validate().map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidFactsCheckpoint)
    })?;
    if checkpoint.run_id != binding.run_id
        || checkpoint.attempt_generation != binding.attempt_generation
        || checkpoint.execution_mode != binding.execution_mode
        || checkpoint.credential_revision != binding.credential.credential_revision
        || checkpoint.source_fingerprint != boundary.projection.source_fingerprint_sha256
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidFactsCheckpoint,
        ));
    }
    Ok(())
}

fn validate_fact_unit_checkpoint_binding(
    checkpoint: &ResourceStagedIndexCheckpoint,
    boundary: &ResourceStagedBoundaryHandoff,
    binding: &ResourceStagedExecutionBinding,
    entry: &ResourceStagedFactUnitPlanEntry,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    checkpoint.validate().map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidFactsCheckpoint)
    })?;
    let mut checkpoint_item_ids = checkpoint
        .mechanical_input
        .items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<Vec<_>>();
    checkpoint_item_ids.sort_unstable();
    let mut checkpoint_boundary_paths = Vec::with_capacity(checkpoint.mechanical_input.items.len());
    for item in &checkpoint.mechanical_input.items {
        let mut boundary_refs = item
            .source_refs
            .iter()
            .filter(|source| source.role == "resource_boundary")
            .map(|source| source.relative_ref.as_str());
        let Some(boundary_ref) = boundary_refs.next() else {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidFactsCheckpoint,
            ));
        };
        if boundary_refs.next().is_some() {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidFactsCheckpoint,
            ));
        }
        checkpoint_boundary_paths.push(boundary_ref);
    }
    checkpoint_boundary_paths.sort_unstable();
    if checkpoint.run_id != entry.unit_run_id
        || checkpoint.attempt_generation != binding.attempt_generation
        || checkpoint.execution_mode != binding.execution_mode
        || checkpoint.credential_revision != binding.credential.credential_revision
        || checkpoint.source_fingerprint != boundary.projection.source_fingerprint_sha256
        || checkpoint_item_ids
            != entry
                .item_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
        || checkpoint_boundary_paths
            != entry
                .boundary_relative_paths
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidFactsCheckpoint,
        ));
    }
    Ok(())
}

fn validate_v4_completed_unit_prefix(
    plan: &ResourceStagedFactUnitPlan,
    current_unit_index: u32,
    completed_unit_ids: &[String],
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    let current_index =
        usize::try_from(current_unit_index).map_err(|_| fact_unit_mismatch_error())?;
    if completed_unit_ids
        != plan
            .entries
            .iter()
            .take(current_index)
            .map(|entry| entry.unit_id.clone())
            .collect::<Vec<_>>()
    {
        return Err(fact_unit_mismatch_error());
    }
    Ok(())
}

fn validate_fact_research_checkpoint_binding(
    checkpoint: &ResourceFactResearchV4Checkpoint,
    boundary: &ResourceStagedBoundaryHandoff,
    binding: &ResourceStagedExecutionBinding,
    entry: &ResourceStagedFactUnitPlanEntry,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    let checkpoint_value = serde_json::to_value(checkpoint).map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint)
    })?;
    inspect_resource_fact_research_v4_checkpoint_header(&checkpoint_value).map_err(|error| {
        match error.kind() {
            ResourceFactResearchV4ErrorKind::ObsoleteEngine => {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::ObsoleteFactResearchEngine)
            }
            _ => envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint,
            ),
        }
    })?;
    checkpoint.validate().map_err(|_| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint)
    })?;
    let start = &checkpoint.start;
    let mut checkpoint_item_ids = start
        .mechanical_input
        .items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<Vec<_>>();
    checkpoint_item_ids.sort_unstable();
    let mut checkpoint_boundary_paths = Vec::with_capacity(start.mechanical_input.items.len());
    for item in &start.mechanical_input.items {
        let mut boundary_refs = item
            .source_refs
            .iter()
            .filter(|source| source.role == "resource_boundary")
            .map(|source| source.relative_ref.as_str());
        let Some(boundary_ref) = boundary_refs.next() else {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint,
            ));
        };
        if boundary_refs.next().is_some() {
            return Err(envelope_error(
                ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint,
            ));
        }
        checkpoint_boundary_paths.push(boundary_ref);
    }
    checkpoint_boundary_paths.sort_unstable();
    let expected_kind = if entry.containing_group.is_some() && entry.item_ids.len() > 1 {
        ResourceFactResearchCommitUnitKind::ContainingGroup
    } else {
        ResourceFactResearchCommitUnitKind::StandaloneItem
    };
    if start.run_id != entry.unit_run_id
        || start.source_fingerprint != boundary.projection.source_fingerprint_sha256
        || start.credential_revision != binding.credential.credential_revision
        || start.route != binding.frozen_route
        || start.commit_unit.unit_id != entry.unit_id
        || start.commit_unit.kind != expected_kind
        || start.review_queue_gate.pending_units != 0
        || checkpoint_item_ids
            != entry
                .item_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
        || checkpoint_boundary_paths
            != entry
                .boundary_relative_paths
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidFactResearchCheckpoint,
        ));
    }
    Ok(())
}

fn validate_pipeline_checkpoint_shape(
    checkpoint: &ResourceIndexPipelineRunCheckpoint,
    boundary: &ResourceStagedBoundaryHandoff,
    binding: &ResourceStagedExecutionBinding,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    if checkpoint.schema_id != RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID
        || checkpoint.schema_version != RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION
        || checkpoint.engine_version != RESOURCE_INDEX_PIPELINE_ENGINE_VERSION
        || checkpoint.source_fingerprint != boundary.projection.source_fingerprint_sha256
        || checkpoint.stage1_facts.as_ref().is_none_or(|stage1| {
            stage1.execution_mode != binding.execution_mode
                || stage1.fact_snapshot.credential_revision
                    != binding.credential.credential_revision
                || stage1.fact_snapshot.source_fingerprint_sha256
                    != boundary.projection.source_fingerprint_sha256
        })
        || serde_json::to_vec(checkpoint).map_or(true, |bytes| {
            bytes.len() > RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES
        })
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidPipelineCheckpoint,
        ));
    }
    Ok(())
}

fn validate_prepared_work_shape(
    work: &ResourceStagedBoundaryPreparedWork,
    binding: &ResourceStagedExecutionBinding,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    if work.work_id.is_empty()
        || work.attempt_index as usize >= RESOURCE_STAGED_BOUNDARY_ATTEMPTS
        || work.prompt_id != boundary_prompt_id(work.kind)
        || work.step_id
            != resource_staged_boundary_step_id(
                binding.attempt_generation,
                work.ordinal,
                work.attempt_index,
            )
        || work.prompt_version == 0
        || !valid_sha256_hex(&work.template_sha256)
        || !valid_sha256_hex(&work.request_sha256)
        || work.boundary_relative_path.is_empty()
        || (work.kind == ResourceBoundaryWorkItemKind::Directory
            && work.entry_relative_path.is_some())
        || (work.kind == ResourceBoundaryWorkItemKind::Entry && work.entry_relative_path.is_none())
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope,
        ));
    }
    Ok(())
}

fn validate_prepared_work_against_checkpoint(
    work: &ResourceStagedBoundaryPreparedWork,
    checkpoint: &ResourceBoundaryIndexCheckpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    let active = checkpoint
        .active_boundary
        .as_ref()
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::WorkMismatch))?;
    let expected_kind = match active.phase {
        crate::resource_boundary_index::ResourceBoundaryActivePhase::DirectoryDecision => {
            ResourceBoundaryWorkItemKind::Directory
        }
        crate::resource_boundary_index::ResourceBoundaryActivePhase::EntryDecisions => {
            ResourceBoundaryWorkItemKind::Entry
        }
    };
    let expected_entry = if expected_kind == ResourceBoundaryWorkItemKind::Entry {
        usize::try_from(active.next_entry_index)
            .ok()
            .and_then(|index| active.scan.entries.get(index))
            .map(|entry| entry.relative_path.as_str())
    } else {
        None
    };
    if work.ordinal != checkpoint.next_work_ordinal
        || work.kind != expected_kind
        || work.boundary_relative_path != active.scan.boundary_relative_path
        || work.entry_relative_path.as_deref() != expected_entry
        || !work.work_id.starts_with(&format!(
            "resource-boundary-v1/{}/",
            checkpoint.next_work_ordinal
        ))
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::WorkMismatch,
        ));
    }
    Ok(())
}

fn validate_last_applied_work(
    work: &ResourceStagedLastAppliedWork,
    binding: &ResourceStagedExecutionBinding,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    if work.work_id.is_empty()
        || work.attempt_index as usize >= RESOURCE_STAGED_BOUNDARY_ATTEMPTS
        || work.prompt_version == 0
        || !matches!(
            work.prompt_id.as_str(),
            RESOURCE_STAGED_BOUNDARY_DIRECTORY_PROMPT_ID | RESOURCE_STAGED_BOUNDARY_ENTRY_PROMPT_ID
        )
        || work.step_id
            != resource_staged_boundary_step_id(
                binding.attempt_generation,
                work.ordinal,
                work.attempt_index,
            )
        || !work
            .work_id
            .starts_with(&format!("resource-boundary-v1/{}/", work.ordinal))
        || !valid_sha256_hex(&work.template_sha256)
        || !valid_sha256_hex(&work.request_sha256)
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope,
        ));
    }
    Ok(())
}

fn validate_prompt_metadata(
    prompt_catalog: &ResourceIndexPromptCatalog,
    work: &ResourceStagedBoundaryPreparedWork,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    let template = prompt_catalog
        .template(&work.prompt_id)
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidCatalog))?;
    if template.version != work.prompt_version
        || template.content_sha256 != work.template_sha256
        || template.parameters.max_output_tokens_by_attempt.len()
            != RESOURCE_STAGED_BOUNDARY_ATTEMPTS
        || template.parameters.timeout_ms_by_attempt.len() != RESOURCE_STAGED_BOUNDARY_ATTEMPTS
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidCatalog,
        ));
    }
    Ok(())
}

fn validate_applied_prompt_metadata(
    prompt_catalog: &ResourceIndexPromptCatalog,
    work: &ResourceStagedLastAppliedWork,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    let template = prompt_catalog
        .template(&work.prompt_id)
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidCatalog))?;
    if template.version != work.prompt_version
        || template.content_sha256 != work.template_sha256
        || template.parameters.max_output_tokens_by_attempt.len()
            != RESOURCE_STAGED_BOUNDARY_ATTEMPTS
        || template.parameters.timeout_ms_by_attempt.len() != RESOURCE_STAGED_BOUNDARY_ATTEMPTS
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidCatalog,
        ));
    }
    Ok(())
}

fn validate_request_against_applied_metadata(
    binding: &ResourceStagedExecutionBinding,
    prompt_catalog: &ResourceIndexPromptCatalog,
    applied: &ResourceStagedLastAppliedWork,
    request: &LlmToolboxSubmitRequest,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    validate_applied_prompt_metadata(prompt_catalog, applied)?;
    let template = prompt_catalog
        .template(&applied.prompt_id)
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidCatalog))?;
    let attempt_index = usize::from(applied.attempt_index);
    let max_tokens = template
        .parameters
        .max_output_tokens_by_attempt
        .get(attempt_index)
        .copied()
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidCatalog))?;
    let execution_timeout_ms = template
        .parameters
        .timeout_ms_by_attempt
        .get(attempt_index)
        .copied()
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidCatalog))?;
    request
        .validate()
        .map_err(|_| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch))?;
    let mut normalized_request = request.clone();
    normalized_request.migrate_legacy_external_scheduling_controls();
    normalized_request
        .validate_external()
        .map_err(|_| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch))?;
    let mut semantic_request = normalized_request.clone();
    semantic_request.step_id = applied.step_id.clone();
    let parameters = semantic_request
        .parameters
        .as_object_mut()
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch))?;
    parameters.insert("max_tokens".to_owned(), json!(max_tokens));
    validate_bound_request(binding, &applied.step_id, &semantic_request)?;
    if !resource_index_request_matches_submission_variant(&semantic_request, &normalized_request)
        || prompt_request_sha256(&semantic_request, execution_timeout_ms)? != applied.request_sha256
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch,
        ));
    }
    Ok(())
}

fn validate_bound_request(
    binding: &ResourceStagedExecutionBinding,
    step_id: &str,
    request: &LlmToolboxSubmitRequest,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    if request.validate_external().is_err()
        || request.job_id != binding.run_id
        || request.step_id != step_id
        || request.channel_id.as_deref() != Some(binding.frozen_route.channel_id.as_str())
        || request.model_id.as_deref() != Some(binding.frozen_route.model_id.as_str())
        || request.definition_fingerprint.as_deref()
            != Some(binding.frozen_route.definition_fingerprint.as_str())
        || request.operation != LlmToolboxOperation::Chat
        || !request.required_capabilities.is_empty()
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch,
        ));
    }
    Ok(())
}

fn prompt_request_sha256(
    request: &LlmToolboxSubmitRequest,
    execution_timeout_ms: u64,
) -> Result<String, ResourceStagedExecutionEnvelopeError> {
    let messages = request
        .input
        .get("messages")
        .and_then(Value::as_array)
        .filter(|messages| messages.len() == 2)
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch))?;
    let system_prompt = messages[0]
        .get("role")
        .and_then(Value::as_str)
        .filter(|role| *role == "system")
        .and_then(|_| messages[0].get("content"))
        .and_then(Value::as_str)
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch))?;
    let user_payload = messages[1]
        .get("role")
        .and_then(Value::as_str)
        .filter(|role| *role == "user")
        .and_then(|_| messages[1].get("content"))
        .and_then(Value::as_str)
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch))
        .and_then(|payload| {
            serde_json::from_str::<Value>(payload).map_err(|_| {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch)
            })
        })?;
    let mut parameters = request.parameters.clone();
    let observed_timeout_ms = parameters
        .as_object_mut()
        .and_then(|parameters| parameters.remove("timeout_ms"))
        .map(|timeout| {
            timeout.as_u64().ok_or_else(|| {
                envelope_error(ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch)
            })
        })
        .transpose()?;
    if observed_timeout_ms.is_some_and(|observed| observed != execution_timeout_ms) {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch,
        ));
    }
    let bytes = serde_json::to_vec(&json!({
        "system_prompt": system_prompt,
        "user_payload": user_payload,
        "parameters": parameters,
        "execution_timeout_ms": execution_timeout_ms,
    }))
    .map_err(|_| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn validate_boundary_transition(
    previous: &ResourceStagedExecutionEnvelope,
    next: &ResourceStagedExecutionEnvelope,
    previous_checkpoint: &ResourceBoundaryIndexCheckpoint,
    previous_work: Option<&ResourceStagedBoundaryPreparedWork>,
    next_checkpoint: &ResourceBoundaryIndexCheckpoint,
    next_work: Option<&ResourceStagedBoundaryPreparedWork>,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    match (previous_work, next_work) {
        (None, Some(next_work)) => {
            if next_work.attempt_index != 0
                || previous.last_applied_work != next.last_applied_work
                || next_checkpoint.next_work_ordinal != previous_checkpoint.next_work_ordinal
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
        }
        (Some(previous_work), Some(next_work)) => {
            if previous_checkpoint != next_checkpoint
                || previous_work.work_id != next_work.work_id
                || previous_work.ordinal != next_work.ordinal
                || previous_work.kind != next_work.kind
                || previous_work.boundary_relative_path != next_work.boundary_relative_path
                || previous_work.entry_relative_path != next_work.entry_relative_path
                || next_work.attempt_index != previous_work.attempt_index + 1
                || previous.last_applied_work != next.last_applied_work
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
        }
        (Some(previous_work), None) => {
            if next_checkpoint.next_work_ordinal != previous_work.ordinal + 1
                || next.last_applied_work
                    != Some(ResourceStagedLastAppliedWork::from(previous_work))
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
        }
        (None, None) => {
            if previous.last_applied_work != next.last_applied_work
                || next_checkpoint.next_work_ordinal != previous_checkpoint.next_work_ordinal
            {
                return Err(envelope_error(
                    ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
                ));
            }
        }
    }
    Ok(())
}

fn validate_facts_immutable_binding(
    previous: &ResourceStagedIndexCheckpoint,
    next: &ResourceStagedIndexCheckpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    if previous.schema_id != next.schema_id
        || previous.schema_version != next.schema_version
        || previous.engine_version != next.engine_version
        || previous.run_id != next.run_id
        || previous.attempt_generation != next.attempt_generation
        || previous.execution_mode != next.execution_mode
        || previous.source_fingerprint != next.source_fingerprint
        || previous.credential_revision != next.credential_revision
        || previous.fact_snapshot_revision != next.fact_snapshot_revision
        || previous.fact_generation != next.fact_generation
        || previous.mechanical_input != next.mechanical_input
        || previous.field_contracts != next.field_contracts
        || previous.classification_options != next.classification_options
        || previous.classification_pipeline_bindings != next.classification_pipeline_bindings
        || previous.prompt_catalog != next.prompt_catalog
        || previous.operator_prompt != next.operator_prompt
        || previous.max_output_tokens != next.max_output_tokens
        || previous.routes != next.routes
        || previous.plan_hash != next.plan_hash
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    Ok(())
}

fn validate_pipeline_handoff(
    facts: &ResourceStagedIndexCheckpoint,
    pipeline: &ResourceIndexPipelineRunCheckpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    let facts_snapshot = facts.fact_snapshot.as_ref().ok_or_else(|| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition)
    })?;
    let facts_receipt = facts.facts_receipt.as_ref().ok_or_else(|| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition)
    })?;
    let stage1 = pipeline.stage1_facts.as_ref().ok_or_else(|| {
        envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition)
    })?;
    if facts.classification_begin_ack.is_none()
        || pipeline.source_fingerprint != facts.source_fingerprint
        || stage1.execution_mode != facts.execution_mode
        || &stage1.fact_snapshot != facts_snapshot
        || &stage1.facts_receipt != facts_receipt
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    Ok(())
}

fn validate_pipeline_immutable_binding(
    previous: &ResourceIndexPipelineRunCheckpoint,
    next: &ResourceIndexPipelineRunCheckpoint,
) -> Result<(), ResourceStagedExecutionEnvelopeError> {
    if previous.schema_id != next.schema_id
        || previous.schema_version != next.schema_version
        || previous.engine_version != next.engine_version
        || previous.catalog_generation != next.catalog_generation
        || previous.profile_id != next.profile_id
        || previous.root_plan_hash != next.root_plan_hash
        || previous.source_fingerprint != next.source_fingerprint
        || previous.frozen_routes != next.frozen_routes
        || previous.stage1_facts != next.stage1_facts
    {
        return Err(envelope_error(
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition,
        ));
    }
    Ok(())
}

fn boundary_output_is_valid(kind: ResourceBoundaryWorkItemKind, output: &str) -> bool {
    if output.len() > RESOURCE_BOUNDARY_MODEL_OUTPUT_MAX_BYTES {
        return false;
    }
    match kind {
        ResourceBoundaryWorkItemKind::Directory => {
            parse_resource_boundary_directory_output(output).is_ok()
        }
        ResourceBoundaryWorkItemKind::Entry => parse_resource_boundary_entry_output(output).is_ok(),
    }
}

const fn boundary_prompt_id(kind: ResourceBoundaryWorkItemKind) -> &'static str {
    match kind {
        ResourceBoundaryWorkItemKind::Directory => RESOURCE_STAGED_BOUNDARY_DIRECTORY_PROMPT_ID,
        ResourceBoundaryWorkItemKind::Entry => RESOURCE_STAGED_BOUNDARY_ENTRY_PROMPT_ID,
    }
}

#[must_use]
pub fn resource_staged_boundary_step_id(
    attempt_generation: u32,
    ordinal: u64,
    attempt_index: u8,
) -> String {
    let base = format!("attempt-{attempt_generation}-boundary-{ordinal}");
    if attempt_index == 0 {
        base
    } else {
        format!("{base}-repair-{attempt_index}")
    }
}

pub(crate) fn supported_envelope_version_pair(schema_version: u16, engine_version: u16) -> bool {
    (schema_version == RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION
        && engine_version == RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION)
        || (schema_version == PREVIOUS_RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION
            && engine_version == PREVIOUS_RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION)
        || (schema_version == LEGACY_RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION
            && engine_version == LEGACY_RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION)
}

fn is_legacy_facts_envelope(envelope: &ResourceStagedExecutionEnvelope) -> bool {
    matches!(
        (
            envelope.schema_version,
            envelope.engine_version,
            &envelope.phase,
        ),
        (
            LEGACY_RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION,
            LEGACY_RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
            ResourceStagedExecutionPhase::Facts { .. },
        ) | (
            PREVIOUS_RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION,
            PREVIOUS_RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
            ResourceStagedExecutionPhase::FactUnits { .. },
        )
    )
}

fn fact_unit_plan_entry(
    plan: &ResourceStagedFactUnitPlan,
    index: u32,
) -> Result<&ResourceStagedFactUnitPlanEntry, ResourceStagedExecutionEnvelopeError> {
    usize::try_from(index)
        .ok()
        .and_then(|index| plan.entries.get(index))
        .ok_or_else(fact_unit_mismatch_error)
}

fn resource_staged_fact_unit_plan_sha256(
    selection: &ResourceStagedFactUnitPlanSelection,
    entries: &[ResourceStagedFactUnitPlanEntry],
) -> Result<String, ResourceStagedExecutionEnvelopeError> {
    let encoded = serde_json::to_vec(&(
        FACT_UNIT_PLAN_SCHEMA_ID,
        FACT_UNIT_PLAN_SCHEMA_VERSION,
        selection,
        entries,
    ))
    .map_err(|_| fact_unit_plan_error())?;
    Ok(sha256_hex_bytes(&encoded))
}

fn compare_fact_unit_plan_entries(
    left: &ResourceStagedFactUnitPlanEntry,
    right: &ResourceStagedFactUnitPlanEntry,
) -> std::cmp::Ordering {
    left.boundary_relative_paths
        .cmp(&right.boundary_relative_paths)
        .then_with(|| left.item_ids.cmp(&right.item_ids))
        .then_with(|| left.containing_group.cmp(&right.containing_group))
}

fn strictly_sorted_unique(values: &[String]) -> bool {
    values
        .windows(2)
        .all(|window| window[0].as_str() < window[1].as_str())
}

fn facts_checkpoint_ready_to_commit(checkpoint: &ResourceStagedIndexCheckpoint) -> bool {
    matches!(
        checkpoint.next_action(),
        Ok(ResourceStagedIndexAction::CommitFacts { .. })
    )
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn next_state_revision(current: u64) -> Result<u64, ResourceStagedExecutionEnvelopeError> {
    current
        .checked_add(1)
        .ok_or_else(|| envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition))
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
}

fn valid_bounded_text(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= max_bytes
        && !value.chars().any(|character| character == '\0')
}

fn valid_sha256_hex(value: &str) -> bool {
    value.len() == SHA256_HEX_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

const fn fact_unit_plan_error() -> ResourceStagedExecutionEnvelopeError {
    envelope_error(ResourceStagedExecutionEnvelopeErrorKind::InvalidFactUnitPlan)
}

const fn fact_unit_mismatch_error() -> ResourceStagedExecutionEnvelopeError {
    envelope_error(ResourceStagedExecutionEnvelopeErrorKind::FactUnitMismatch)
}

const fn envelope_error(
    kind: ResourceStagedExecutionEnvelopeErrorKind,
) -> ResourceStagedExecutionEnvelopeError {
    ResourceStagedExecutionEnvelopeError { kind }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use yichen_contracts::{
        LlmToolboxRoute, ResourceBoundaryKind, ResourceManagerFactCompleteness,
        ResourceManagerItemScriptFacts, ResourceManagerPackageScriptFacts,
        ResourceManagerSourceRef, default_resource_index_prompt_catalog,
        previous_resource_index_prompt_catalog,
    };

    use super::*;
    use crate::fact_research_v4::{
        ResourceFactResearchCommitUnit, ResourceFactResearchReviewQueueGate,
        ResourceFactResearchV4Start,
    };
    use crate::fact_stage::{
        ResourceFactClassificationOption, ResourceFactFieldScope, ResourceFactMechanicalInput,
        ResourceFactMechanicalItemInput, builtin_resource_fact_field_contracts,
    };
    use crate::resource_boundary_index::initialize_resource_boundary_checkpoint_with_ignored_root_entry_names;
    use crate::staged_index_runtime::{
        ResourceStagedClassificationPipelineBinding, ResourceStagedIndexRouteSnapshot,
        ResourceStagedIndexStart,
    };

    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    const TEST_TIME: u64 = 1_784_800_000_000;

    fn fixture() -> (
        std::path::PathBuf,
        ResourceIndexPromptCatalog,
        ResourceStagedExecutionEnvelope,
    ) {
        fixture_with_files(&["game.zip"])
    }

    fn fixture_with_files(
        file_names: &[&str],
    ) -> (
        std::path::PathBuf,
        ResourceIndexPromptCatalog,
        ResourceStagedExecutionEnvelope,
    ) {
        let root = std::env::temp_dir().join(format!(
            "yichen-staged-envelope-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        for file_name in file_names {
            fs::write(root.join(file_name), b"zip").expect("resource");
        }
        fs::write(root.join("resource.ycr"), b"credential").expect("credential");
        let root_binding =
            ResourceStagedExecutionRootBinding::from_package_root(&root).expect("root binding");
        let catalog = previous_resource_index_prompt_catalog();
        let checkpoint = initialize_resource_boundary_checkpoint_with_ignored_root_entry_names(
            &root,
            &["resource.ycr".to_owned()],
        )
        .expect("boundary checkpoint");
        let binding = ResourceStagedExecutionBinding {
            run_id: "resource-index-run-1".to_owned(),
            entry_id: "resource-entry-1".to_owned(),
            attempt_generation: 1,
            execution_mode: ResourceIndexStageExecutionMode::FactsOnly,
            credential: ResourceStagedExecutionCredentialBinding {
                credential_file_name: "resource.ycr".to_owned(),
                credential_revision: 1,
            },
            root: root_binding,
            frozen_route: LlmToolboxRoute {
                channel_id: "channel-1".to_owned(),
                model_id: "model-1".to_owned(),
                definition_fingerprint: "a".repeat(64),
            },
            prompt_catalog_revision: catalog.revision,
        };
        let envelope = initialize_resource_staged_execution_envelope(binding, checkpoint, &catalog)
            .expect("envelope");
        (root, catalog, envelope)
    }

    fn fixture_v4_with_files(
        file_names: &[&str],
    ) -> (
        std::path::PathBuf,
        ResourceIndexPromptCatalog,
        ResourceStagedExecutionEnvelope,
    ) {
        let (root, _, mut envelope) = fixture_with_files(file_names);
        let catalog = default_resource_index_prompt_catalog();
        envelope.binding.prompt_catalog_revision = catalog.revision;
        envelope.validate().expect("v4 boundary envelope");
        (root, catalog, envelope)
    }

    fn complete_boundary(
        envelope: &mut ResourceStagedExecutionEnvelope,
        root: &Path,
        catalog: &ResourceIndexPromptCatalog,
    ) -> ResourceStagedBoundaryHandoff {
        while let Some(request) =
            prepare_next_resource_staged_boundary_request(envelope, root, catalog)
                .expect("prepare boundary")
        {
            let kind = match &envelope.phase {
                ResourceStagedExecutionPhase::Boundary {
                    current_work: Some(work),
                    ..
                } => work.kind,
                _ => panic!("prepared boundary work"),
            };
            let output = match kind {
                ResourceBoundaryWorkItemKind::Directory => {
                    r#"{"decision":"split","reason":"separate visible resources"}"#
                }
                ResourceBoundaryWorkItemKind::Entry => {
                    r#"{"role":"item","reason":"one usable resource boundary"}"#
                }
            };
            assert!(matches!(
                apply_resource_staged_boundary_output(envelope, root, catalog, &request, output,)
                    .expect("apply boundary"),
                ResourceStagedBoundaryApplyDisposition::Applied
            ));
        }
        let checkpoint = match &envelope.phase {
            ResourceStagedExecutionPhase::Boundary {
                checkpoint,
                current_work: None,
            } => checkpoint,
            _ => panic!("completed boundary"),
        };
        assert_eq!(checkpoint.status, ResourceBoundaryRuntimeStatus::Complete);
        ResourceStagedBoundaryHandoff {
            projection: project_resource_boundary_checkpoint(checkpoint).expect("projection"),
            review: Vec::new(),
        }
    }

    fn fact_unit_plan(
        boundary: &ResourceStagedBoundaryHandoff,
        parent_run_id: &str,
    ) -> ResourceStagedFactUnitPlan {
        let entries = boundary
            .projection
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| ResourceStagedFactUnitPlanEntry {
                ordinal: 0,
                unit_id: String::new(),
                unit_run_id: String::new(),
                item_ids: vec![format!("item-{}", index + 1)],
                boundary_relative_paths: vec![item.boundary_relative_path.clone()],
                containing_group: item.containing_group.clone(),
                internal_group_key: String::new(),
            })
            .collect();
        build_resource_staged_fact_unit_plan(boundary, parent_run_id, entries)
            .expect("fact unit plan")
    }

    fn fact_unit_checkpoint(
        envelope: &ResourceStagedExecutionEnvelope,
        boundary: &ResourceStagedBoundaryHandoff,
        entry: &ResourceStagedFactUnitPlanEntry,
    ) -> ResourceStagedIndexCheckpoint {
        let projected = boundary
            .projection
            .items
            .iter()
            .find(|item| {
                entry
                    .boundary_relative_paths
                    .contains(&item.boundary_relative_path)
            })
            .expect("projected fact unit item");
        let route = envelope.binding.frozen_route.clone();
        let classification_options = vec![ResourceFactClassificationOption {
            classification_id: "software_game".to_owned(),
            display_name: "Software and game".to_owned(),
            explanation: "Software, utility, or video game.".to_owned(),
        }];
        let classification_pipeline_bindings = vec![ResourceStagedClassificationPipelineBinding {
            classification_id: "software_game".to_owned(),
            pipeline_id: "resource.index_pipeline.software_game".to_owned(),
            pipeline_version: 1,
            plan_hash: "1".repeat(64),
        }];
        let mechanical_input = ResourceFactMechanicalInput {
            package_candidate_names: vec![envelope.binding.root.package_name.clone()],
            package_script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: Some(TEST_TIME),
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(1_024),
                observed_at_unix_ms: TEST_TIME,
                extractor_id: "yichen.resource.metadata".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            package_reference_context: Vec::new(),
            items: entry
                .item_ids
                .iter()
                .zip(&entry.boundary_relative_paths)
                .map(|(item_id, boundary_path)| ResourceFactMechanicalItemInput {
                    item_id: item_id.clone(),
                    candidate_names: vec![projected.source_label.clone()],
                    item_instruction: String::new(),
                    direct_child_name_sample: Vec::new(),
                    direct_child_total_count: None,
                    source_refs: vec![ResourceManagerSourceRef {
                        relative_ref: boundary_path.clone(),
                        role: "resource_boundary".to_owned(),
                    }],
                    script_facts: ResourceManagerItemScriptFacts {
                        total_size_bytes: 1_024,
                        modified_at_unix_ms: Some(TEST_TIME),
                        inspected_at_unix_ms: TEST_TIME,
                        detected_formats: vec!["zip".to_owned()],
                        facets: Vec::new(),
                        completeness: ResourceManagerFactCompleteness::Complete,
                        lightweight_technical: None,
                    },
                })
                .collect(),
        };
        ResourceStagedIndexCheckpoint::new_stage1(ResourceStagedIndexStart {
            run_id: entry.unit_run_id.clone(),
            attempt_generation: envelope.binding.attempt_generation,
            execution_mode: envelope.binding.execution_mode,
            source_fingerprint: boundary.projection.source_fingerprint_sha256.clone(),
            credential_revision: envelope.binding.credential.credential_revision,
            fact_snapshot_revision: 1,
            fact_generation: 1,
            mechanical_input,
            field_contracts: builtin_resource_fact_field_contracts()
                .into_iter()
                .filter(|field| field.scope == ResourceFactFieldScope::Item)
                .take(1)
                .collect(),
            classification_options,
            classification_pipeline_bindings,
            prompt_catalog: previous_resource_index_prompt_catalog(),
            operator_prompt: String::new(),
            max_output_tokens: 8_192,
            routes: ResourceStagedIndexRouteSnapshot {
                query_plan: route.clone(),
                fact_values: route.clone(),
                classification: route,
            },
        })
        .expect("fact unit checkpoint")
    }

    fn fact_unit_v4_checkpoint(
        envelope: &ResourceStagedExecutionEnvelope,
        boundary: &ResourceStagedBoundaryHandoff,
        entry: &ResourceStagedFactUnitPlanEntry,
    ) -> ResourceFactResearchV4Checkpoint {
        let mechanical_input = fact_unit_checkpoint(envelope, boundary, entry).mechanical_input;
        ResourceFactResearchV4Checkpoint::start(ResourceFactResearchV4Start {
            run_id: entry.unit_run_id.clone(),
            source_fingerprint: boundary.projection.source_fingerprint_sha256.clone(),
            credential_revision: envelope.binding.credential.credential_revision,
            fact_generation: 1,
            mechanical_input,
            field_contracts: crate::fact_stage::compile_resource_fact_field_contracts(&[])
                .expect("current fact contracts"),
            classification_options: vec![ResourceFactClassificationOption {
                classification_id: "software_game".to_owned(),
                display_name: "Software and game".to_owned(),
                explanation: "Software, utility, or video game.".to_owned(),
            }],
            prompt_catalog: default_resource_index_prompt_catalog(),
            route: envelope.binding.frozen_route.clone(),
            commit_unit: ResourceFactResearchCommitUnit {
                unit_id: entry.unit_id.clone(),
                kind: if entry.containing_group.is_some() && entry.item_ids.len() > 1 {
                    ResourceFactResearchCommitUnitKind::ContainingGroup
                } else {
                    ResourceFactResearchCommitUnitKind::StandaloneItem
                },
            },
            review_queue_gate: ResourceFactResearchReviewQueueGate {
                observed_revision: 1,
                pending_units: 0,
            },
        })
        .expect("v4 fact unit checkpoint")
    }

    fn complete_checkpoint_for_review(checkpoint: &mut ResourceStagedIndexCheckpoint) {
        let (expected_state_revision, step_id) =
            match checkpoint.next_action().expect("identity action") {
                ResourceStagedIndexAction::SubmitLlm {
                    expected_state_revision,
                    step_id,
                    ..
                } => (expected_state_revision, step_id),
                other => panic!("expected identity action, got {other:?}"),
            };
        checkpoint
            .apply_llm_output(
                expected_state_revision,
                &step_id,
                json!({
                    "data": {
                        "text": json!({
                            "decision": "review",
                            "reason": "The visible name is ambiguous and requires human review.",
                        })
                        .to_string()
                    }
                }),
                TEST_TIME,
            )
            .expect("apply review decision");
        assert!(facts_checkpoint_ready_to_commit(checkpoint));
    }

    #[test]
    fn strict_round_trip_rejects_unknown_fields_and_binding_drift() {
        let (root, _, envelope) = fixture();
        let encoded = encode_resource_staged_execution_envelope(&envelope).expect("encode");
        assert_eq!(
            decode_resource_staged_execution_envelope(&encoded).expect("decode"),
            envelope
        );

        let mut unknown = encoded.clone();
        unknown
            .as_object_mut()
            .expect("object")
            .insert("unexpected".to_owned(), Value::Bool(true));
        assert_eq!(
            decode_resource_staged_execution_envelope(&unknown)
                .expect_err("unknown field")
                .kind(),
            ResourceStagedExecutionEnvelopeErrorKind::InvalidEnvelope
        );

        let mut expected = envelope.binding.clone();
        expected.credential.credential_revision = 2;
        assert_eq!(
            validate_resource_staged_execution_binding(&envelope, &expected)
                .expect_err("binding drift")
                .kind(),
            ResourceStagedExecutionEnvelopeErrorKind::BindingMismatch
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn catalog_compilation_is_exact_and_recovery_detects_request_drift() {
        let (root, catalog, mut envelope) = fixture_with_files(&["game.exe", "runtime.dll"]);
        let request = prepare_next_resource_staged_boundary_request(&mut envelope, &root, &catalog)
            .expect("prepare")
            .expect("request");
        validate_resource_staged_boundary_invocation(&envelope, &root, &catalog, &request)
            .expect("exact request");
        let current = match &envelope.phase {
            ResourceStagedExecutionPhase::Boundary {
                current_work: Some(current),
                ..
            } => current,
            _ => panic!("prepared boundary"),
        };
        assert_eq!(
            current.prompt_id,
            RESOURCE_STAGED_BOUNDARY_DIRECTORY_PROMPT_ID
        );
        assert_eq!(current.attempt_index, 0);
        assert_eq!(
            request.parameters.get("max_tokens").and_then(Value::as_u64),
            catalog
                .template(RESOURCE_STAGED_BOUNDARY_DIRECTORY_PROMPT_ID)
                .and_then(|template| template.parameters.max_output_tokens_by_attempt.first())
                .map(|value| u64::from(*value))
        );
        assert!(request.parameters.get("timeout_ms").is_none());
        request
            .validate_external()
            .expect("current boundary request leaves scheduling to Workbench");

        let mut historical = request.clone();
        historical.parameters["timeout_ms"] = json!(
            catalog
                .template(RESOURCE_STAGED_BOUNDARY_DIRECTORY_PROMPT_ID)
                .and_then(|template| template.parameters.timeout_ms_by_attempt.first())
                .copied()
                .expect("historical execution timeout")
        );
        validate_resource_staged_boundary_invocation(&envelope, &root, &catalog, &historical)
            .expect("historical frozen request is normalized for recovery");

        let mut tampered = request.clone();
        tampered.parameters["temperature"] = json!(1.0);
        assert_eq!(
            validate_resource_staged_boundary_invocation(&envelope, &root, &catalog, &tampered,)
                .expect_err("request drift")
                .kind(),
            ResourceStagedExecutionEnvelopeErrorKind::RequestMismatch
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn invalid_boundary_output_uses_three_attempts_then_fails_closed() {
        let (root, catalog, mut envelope) = fixture();
        let first = prepare_next_resource_staged_boundary_request(&mut envelope, &root, &catalog)
            .expect("first")
            .expect("first request");
        let first_physical = crate::resource_index_advance_submission_retry_request(&first, 2)
            .expect("second physical call for first semantic attempt");
        validate_resource_staged_boundary_invocation(&envelope, &root, &catalog, &first_physical)
            .expect("exact expanded physical request");
        let second = match apply_resource_staged_boundary_output(
            &mut envelope,
            &root,
            &catalog,
            &first_physical,
            "not json",
        )
        .expect("first invalid")
        {
            ResourceStagedBoundaryApplyDisposition::RetryPrepared { request } => request,
            ResourceStagedBoundaryApplyDisposition::Applied => panic!("must retry"),
        };
        assert_eq!(
            classify_resource_staged_boundary_invocation(
                &envelope,
                &root,
                &catalog,
                &first_physical,
            )
            .expect("consumed first"),
            ResourceStagedBoundaryInvocationState::ConsumedByRetry
        );
        let third = match apply_resource_staged_boundary_output(
            &mut envelope,
            &root,
            &catalog,
            &second,
            "{}",
        )
        .expect("second invalid")
        {
            ResourceStagedBoundaryApplyDisposition::RetryPrepared { request } => request,
            ResourceStagedBoundaryApplyDisposition::Applied => panic!("must retry"),
        };
        let third_physical = crate::resource_index_advance_submission_retry_request(&third, 2)
            .expect("second physical call for third semantic attempt");
        assert!(matches!(
            apply_resource_staged_boundary_output(
                &mut envelope,
                &root,
                &catalog,
                &third_physical,
                "{\"decision\":\"unsupported\",\"reason\":\"bad\"}",
            )
            .expect("third invalid"),
            ResourceStagedBoundaryApplyDisposition::Applied
        ));
        let last = envelope.last_applied_work.as_ref().expect("applied fence");
        assert_eq!(last.step_id, third.step_id);
        assert_eq!(
            last.request_sha256,
            prompt_request_sha256(
                &third,
                catalog
                    .template(&last.prompt_id)
                    .expect("applied template")
                    .parameters
                    .timeout_ms_by_attempt[usize::from(last.attempt_index)],
            )
            .expect("third request digest")
        );
        validate_request_against_applied_metadata(&envelope.binding, &catalog, last, &third)
            .expect("third request matches applied metadata");
        validate_request_against_applied_metadata(
            &envelope.binding,
            &catalog,
            last,
            &third_physical,
        )
        .expect("third physical request matches applied metadata");
        assert_eq!(
            classify_resource_staged_boundary_invocation(
                &envelope,
                &root,
                &catalog,
                &third_physical,
            )
            .expect("applied third"),
            ResourceStagedBoundaryInvocationState::Applied
        );
        match &envelope.phase {
            ResourceStagedExecutionPhase::Boundary {
                checkpoint,
                current_work,
            } => {
                assert!(current_work.is_none());
                assert_eq!(
                    checkpoint.status,
                    ResourceBoundaryRuntimeStatus::AwaitingReview
                );
                assert_eq!(checkpoint.review.len(), 1);
            }
            _ => panic!("boundary phase"),
        }
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn fact_unit_plan_is_deterministic_and_full_parent_paths_disambiguate_groups() {
        let (root, catalog, mut envelope) = fixture_with_files(&["first.zip", "second.zip"]);
        let boundary = complete_boundary(&mut envelope, &root, &catalog);
        let plan = fact_unit_plan(&boundary, &envelope.binding.run_id);
        validate_resource_staged_fact_unit_plan(&boundary, &envelope.binding.run_id, &plan)
            .expect("canonical plan");
        assert_eq!(plan.entries.len(), 2);
        assert_eq!(plan.entries[0].ordinal, 0);
        assert_eq!(plan.entries[1].ordinal, 1);

        let mut reordered = plan.clone();
        reordered.entries.swap(0, 1);
        reordered.entries[0].ordinal = 0;
        reordered.entries[1].ordinal = 1;
        reordered.plan_sha256 =
            resource_staged_fact_unit_plan_sha256(&reordered.selection, &reordered.entries)
                .expect("plan digest");
        assert_eq!(
            validate_resource_staged_fact_unit_plan(
                &boundary,
                &envelope.binding.run_id,
                &reordered,
            )
            .expect_err("non-canonical order")
            .kind(),
            ResourceStagedExecutionEnvelopeErrorKind::InvalidFactUnitPlan
        );

        let mut tampered_key = plan.clone();
        tampered_key.entries[0].internal_group_key.push('0');
        tampered_key.plan_sha256 =
            resource_staged_fact_unit_plan_sha256(&tampered_key.selection, &tampered_key.entries)
                .expect("plan digest");
        assert_eq!(
            validate_resource_staged_fact_unit_plan(
                &boundary,
                &envelope.binding.run_id,
                &tampered_key,
            )
            .expect_err("derived group key cannot drift")
            .kind(),
            ResourceStagedExecutionEnvelopeErrorKind::InvalidFactUnitPlan
        );

        let first_group = resource_staged_fact_unit_internal_group_key(
            Some("Artbooks"),
            &["Extras/Artbooks/one".to_owned()],
        )
        .expect("first full parent");
        let second_group = resource_staged_fact_unit_internal_group_key(
            Some("Artbooks"),
            &["Bonus/Artbooks/two".to_owned()],
        )
        .expect("second full parent");
        assert_ne!(first_group, second_group);

        let mut grouped_boundary = boundary.clone();
        for item in &mut grouped_boundary.projection.items {
            item.boundary_relative_path = format!("Artbooks/{}", item.boundary_relative_path);
            item.containing_group = Some("Artbooks".to_owned());
        }
        let item_scoped_group_entries = grouped_boundary
            .projection
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| ResourceStagedFactUnitPlanEntry {
                ordinal: 0,
                unit_id: String::new(),
                unit_run_id: String::new(),
                item_ids: vec![format!("group-item-{}", index + 1)],
                boundary_relative_paths: vec![item.boundary_relative_path.clone()],
                containing_group: item.containing_group.clone(),
                internal_group_key: String::new(),
            })
            .collect();
        let item_scoped_group_plan = build_resource_staged_fact_unit_plan(
            &grouped_boundary,
            &envelope.binding.run_id,
            item_scoped_group_entries,
        )
        .expect("containing group is display context for exact formal-item units");
        assert_eq!(item_scoped_group_plan.entries.len(), 2);
        assert!(
            item_scoped_group_plan
                .entries
                .iter()
                .all(|entry| entry.item_ids.len() == 1)
        );
        assert_ne!(
            item_scoped_group_plan.entries[0].internal_group_key,
            item_scoped_group_plan.entries[1].internal_group_key
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn previous_fact_unit_engine_is_decode_only_and_cannot_be_reinterpreted() {
        let (root, catalog, mut envelope) = fixture_with_files(&["first.zip", "second.zip"]);
        let boundary = complete_boundary(&mut envelope, &root, &catalog);
        let plan = fact_unit_plan(&boundary, &envelope.binding.run_id);
        let first_checkpoint = fact_unit_checkpoint(&envelope, &boundary, &plan.entries[0]);
        envelope.schema_version = PREVIOUS_RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION;
        envelope.engine_version = PREVIOUS_RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION;
        envelope.validate().expect("previous v2 boundary envelope");

        assert_eq!(
            transition_resource_staged_execution_to_fact_units(
                &mut envelope,
                Vec::new(),
                plan,
                first_checkpoint,
            )
            .expect_err("previous fact engine is never resumed as current work")
            .kind(),
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn v4_fact_units_advance_only_after_atomic_review_commit() {
        let (root, catalog, mut envelope) = fixture_v4_with_files(&["first.zip", "second.zip"]);
        let boundary = complete_boundary(&mut envelope, &root, &catalog);
        let plan = fact_unit_plan(&boundary, &envelope.binding.run_id);
        let first_checkpoint = fact_unit_v4_checkpoint(&envelope, &boundary, &plan.entries[0]);
        let second_checkpoint = fact_unit_v4_checkpoint(&envelope, &boundary, &plan.entries[1]);

        transition_resource_staged_execution_to_fact_units_v4(
            &mut envelope,
            Vec::new(),
            plan.clone(),
            first_checkpoint.clone(),
        )
        .expect("enter v4 fact units");
        assert_eq!(
            advance_resource_staged_execution_to_next_fact_unit_v4(
                &mut envelope,
                &plan.entries[0].unit_id,
                second_checkpoint.clone(),
            )
            .expect_err("unfinished unit cannot advance")
            .kind(),
            ResourceStagedExecutionEnvelopeErrorKind::FactUnitMismatch
        );

        let mut first_request_job_ids = BTreeSet::new();
        let first_commit = loop {
            let checkpoint = match &envelope.phase {
                ResourceStagedExecutionPhase::FactUnitsV4 { checkpoint, .. } => checkpoint.clone(),
                _ => panic!("v4 fact unit"),
            };
            match checkpoint.next_action().expect("v4 action") {
                Some(ResourceFactResearchV4Action::SubmitLlm {
                    expected_state_revision,
                    step_id,
                    request,
                    ..
                }) => {
                    assert_eq!(request.required_capabilities, ["web_search"]);
                    assert!(
                        first_request_job_ids.insert(request.job_id.clone()),
                        "each business step has an isolated Workbench job"
                    );
                    assert!(request.parameters.get("continuation").is_none());
                    assert_eq!(
                        request
                            .input
                            .pointer("/messages")
                            .and_then(serde_json::Value::as_array)
                            .map(Vec::len),
                        Some(2)
                    );
                    let mut next = checkpoint;
                    next.apply_workbench_output_for_job(
                        expected_state_revision,
                        &request.job_id,
                        &step_id,
                        json!({
                            "data": {
                                "text": "{}",
                                "web_sources": [],
                                "tool_receipts": [],
                            }
                        }),
                        TEST_TIME + next.state_revision,
                    )
                    .expect("bounded invalid output freezes unresolved fields");
                    update_resource_staged_fact_unit_v4_checkpoint(&mut envelope, next)
                        .expect("persist one isolated v4 business step");
                }
                Some(ResourceFactResearchV4Action::CommitReview {
                    expected_state_revision,
                    commit_token,
                    ..
                }) => break (checkpoint, expected_state_revision, commit_token),
                None => panic!("uncommitted v4 unit"),
            }
        };
        assert_eq!(
            first_request_job_ids.len(),
            6,
            "three field groups each receive at most two fresh jobs"
        );
        assert_eq!(
            advance_resource_staged_execution_to_next_fact_unit_v4(
                &mut envelope,
                &plan.entries[0].unit_id,
                second_checkpoint.clone(),
            )
            .expect_err("review payload must commit before advancing")
            .kind(),
            ResourceStagedExecutionEnvelopeErrorKind::FactUnitMismatch
        );
        let (mut first_ready, first_revision, first_token) = first_commit;
        first_ready
            .apply_review_commit(first_revision, &first_token)
            .expect("atomic first review commit");
        update_resource_staged_fact_unit_v4_checkpoint(&mut envelope, first_ready)
            .expect("persist first review commit acknowledgement");
        advance_resource_staged_execution_to_next_fact_unit_v4(
            &mut envelope,
            &plan.entries[0].unit_id,
            second_checkpoint.clone(),
        )
        .expect("cross-unit transition");

        assert_eq!(
            complete_resource_staged_execution_review_ready_v4(
                &mut envelope,
                &plan.entries[1].unit_id,
            )
            .expect_err("unfinished final unit")
            .kind(),
            ResourceStagedExecutionEnvelopeErrorKind::FactUnitMismatch
        );
        let (mut second_ready, second_revision, second_token) = loop {
            let checkpoint = match &envelope.phase {
                ResourceStagedExecutionPhase::FactUnitsV4 { checkpoint, .. } => checkpoint.clone(),
                _ => panic!("second v4 fact unit"),
            };
            match checkpoint.next_action().expect("second v4 action") {
                Some(ResourceFactResearchV4Action::SubmitLlm {
                    expected_state_revision,
                    step_id,
                    request,
                    ..
                }) => {
                    let mut next = checkpoint;
                    next.apply_workbench_output_for_job(
                        expected_state_revision,
                        &request.job_id,
                        &step_id,
                        json!({
                            "data": {
                                "text": "{}",
                                "web_sources": [],
                                "tool_receipts": [],
                            }
                        }),
                        TEST_TIME + 100 + next.state_revision,
                    )
                    .expect("bounded invalid output");
                    update_resource_staged_fact_unit_v4_checkpoint(&mut envelope, next)
                        .expect("persist second isolated v4 business step");
                }
                Some(ResourceFactResearchV4Action::CommitReview {
                    expected_state_revision,
                    commit_token,
                    ..
                }) => break (checkpoint, expected_state_revision, commit_token),
                None => panic!("uncommitted second v4 unit"),
            }
        };
        second_ready
            .apply_review_commit(second_revision, &second_token)
            .expect("atomic final review commit");
        update_resource_staged_fact_unit_v4_checkpoint(&mut envelope, second_ready)
            .expect("persist final review acknowledgement");
        complete_resource_staged_execution_review_ready_v4(&mut envelope, &plan.entries[1].unit_id)
            .expect("terminal review-ready transition");

        match &envelope.phase {
            ResourceStagedExecutionPhase::ReviewReady {
                completed_unit_ids, ..
            } => assert_eq!(
                completed_unit_ids,
                &plan
                    .entries
                    .iter()
                    .map(|entry| entry.unit_id.clone())
                    .collect::<Vec<_>>()
            ),
            _ => panic!("review-ready phase"),
        }
        assert!(encode_resource_staged_execution_envelope(&envelope).is_ok());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn obsolete_fact_research_engine_is_identified_before_typed_deserialization() {
        let (root, catalog, mut envelope) = fixture_v4_with_files(&["previous.zip"]);
        let boundary = complete_boundary(&mut envelope, &root, &catalog);
        let plan = fact_unit_plan(&boundary, &envelope.binding.run_id);
        let checkpoint = fact_unit_v4_checkpoint(&envelope, &boundary, &plan.entries[0]);
        transition_resource_staged_execution_to_fact_units_v4(
            &mut envelope,
            Vec::new(),
            plan,
            checkpoint,
        )
        .expect("enter v4 fact units");
        let current = encode_resource_staged_execution_envelope(&envelope).expect("encode current");

        for engine_version in [4, 5, 6] {
            let mut obsolete = current.clone();
            obsolete["phase"]["checkpoint"]["engine_version"] = json!(engine_version);
            let error =
                inspect_resource_staged_execution_fact_research_checkpoint_header(&obsolete)
                    .expect_err("old fact research engine is obsolete");
            assert_eq!(
                error.kind(),
                ResourceStagedExecutionEnvelopeErrorKind::ObsoleteFactResearchEngine
            );
            assert_eq!(error.code(), RESOURCE_FACT_RESEARCH_ENGINE_OBSOLETE_CODE);
            let error = decode_resource_staged_execution_envelope(&obsolete)
                .expect_err("obsolete body is rejected before typed deserialization");
            assert_eq!(error.code(), RESOURCE_FACT_RESEARCH_ENGINE_OBSOLETE_CODE);
        }

        let mut invalid_header = current.clone();
        invalid_header["phase"]["checkpoint"]["engine_version"] = json!(91);
        let error = decode_resource_staged_execution_envelope(&invalid_header)
            .expect_err("unknown current-engine header");
        assert_eq!(error.code(), RESOURCE_FACT_RESEARCH_CHECKPOINT_INVALID_CODE);

        let mut invalid_current_body = current;
        invalid_current_body["phase"]["checkpoint"]
            .as_object_mut()
            .expect("checkpoint")
            .remove("start");
        let error = decode_resource_staged_execution_envelope(&invalid_current_body)
            .expect_err("corrupt current engine body");
        assert_eq!(error.code(), RESOURCE_FACT_RESEARCH_CHECKPOINT_INVALID_CODE);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn legacy_facts_envelope_is_readable_but_cannot_transition() {
        let (root, catalog, mut boundary_envelope) = fixture_with_files(&["legacy.zip"]);
        let boundary = complete_boundary(&mut boundary_envelope, &root, &catalog);
        let plan = fact_unit_plan(&boundary, &boundary_envelope.binding.run_id);
        let mut legacy_entry = plan.entries[0].clone();
        legacy_entry.unit_run_id = boundary_envelope.binding.run_id.clone();
        let checkpoint = fact_unit_checkpoint(&boundary_envelope, &boundary, &legacy_entry);
        let mut legacy = ResourceStagedExecutionEnvelope {
            schema_id: RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_ID.to_owned(),
            schema_version: LEGACY_RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION,
            engine_version: LEGACY_RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
            state_revision: boundary_envelope.state_revision,
            binding: boundary_envelope.binding.clone(),
            phase: ResourceStagedExecutionPhase::Facts {
                boundary,
                checkpoint: checkpoint.clone(),
            },
            last_applied_work: boundary_envelope.last_applied_work.clone(),
        };
        let encoded = encode_resource_staged_execution_envelope(&legacy).expect("legacy encode");
        assert_eq!(
            decode_resource_staged_execution_envelope(&encoded).expect("legacy decode"),
            legacy
        );

        let mut next_checkpoint = checkpoint;
        complete_checkpoint_for_review(&mut next_checkpoint);
        assert_eq!(
            update_resource_staged_facts_checkpoint(&mut legacy, next_checkpoint)
                .expect_err("legacy facts are read-only")
                .kind(),
            ResourceStagedExecutionEnvelopeErrorKind::InvalidTransition
        );
        fs::remove_dir_all(root).expect("cleanup");
    }
}
