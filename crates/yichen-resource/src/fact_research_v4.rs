//! Linear Stage 1 resource-item research through the LLM Workbench.
//!
//! This engine deliberately has no query-plan or search action. The resource
//! checkpoint owns all cross-step context, while every business step uses a
//! fresh isolated Workbench job. A standalone item, or every item in one
//! containing group, becomes one atomic review-queue commit.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LlmToolboxOperation, LlmToolboxRoute, LlmToolboxSubmitRequest,
    RESOURCE_INDEX_FACT_RESEARCH_CONTINUATION_PROMPT_ID, RESOURCE_INDEX_FACT_RESEARCH_PROMPT_ID,
    ResourceIndexClassificationFact, ResourceIndexClassificationValue, ResourceIndexFactKey,
    ResourceIndexFactProvenance, ResourceIndexFactProvenanceKind, ResourceIndexFieldValue,
    ResourceIndexFieldValueStatus, ResourceIndexGeneratedFactValue,
    ResourceIndexPipelineFieldCardinality, ResourceIndexPipelineFieldValueType,
    ResourceIndexPipelineUnknownPolicy, ResourceIndexPromptCatalog,
    ResourceIndexPromptCatalogGeneration, ResourceIndexPromptThinkingMode,
    ResourceIndexScriptFactValue,
};

use crate::fact_stage::{
    ITEM_SOURCE_NAMES_SCRIPT_FIELD_ID, RESOURCE_FACT_STAGE_MAX_OUTPUT_BYTES,
    RESOURCE_FACT_STAGE_TRANSPORT_REQUEST_MAX_BYTES, ResourceFactClassificationOption,
    ResourceFactFieldContract, ResourceFactFieldScope, ResourceFactMechanicalInput,
    ResourceFactStageAssembly, resource_fact_field_allows_not_available,
    resource_fact_submit_transport_size, validate_classification_options, validate_field_contracts,
    validate_mechanical_input,
};

pub const RESOURCE_FACT_RESEARCH_V4_SCHEMA_ID: &str = "yichen.resource.fact_research";
pub const RESOURCE_FACT_RESEARCH_V4_SCHEMA_VERSION: u16 = 4;
pub const RESOURCE_FACT_RESEARCH_V4_ENGINE_VERSION: u16 = 7;
pub const RESOURCE_FACT_RESEARCH_V4_FIELD_GROUP_COUNT: u8 = 3;
pub const RESOURCE_FACT_RESEARCH_V4_ATTEMPTS_PER_FIELD_GROUP: u8 = 2;
pub const RESOURCE_FACT_RESEARCH_V4_MAX_BUSINESS_STEPS: u8 =
    RESOURCE_FACT_RESEARCH_V4_FIELD_GROUP_COUNT
        * RESOURCE_FACT_RESEARCH_V4_ATTEMPTS_PER_FIELD_GROUP;
pub const RESOURCE_FACT_RESEARCH_V4_MAX_TERMINAL_WORKBENCH_FAILURES: usize = 3;
pub const RESOURCE_FACT_RESEARCH_V4_TOOL_BUDGET: u8 = 2;
pub const RESOURCE_FACT_RESEARCH_V4_CHECKPOINT_SCHEMA_ID: &str =
    "yichen.resource.fact_research_checkpoint";
pub const RESOURCE_FACT_RESEARCH_ENGINE_OBSOLETE_CODE: &str =
    "resource.fact_research_engine_obsolete";
pub const RESOURCE_FACT_RESEARCH_CHECKPOINT_INVALID_CODE: &str =
    "resource.fact_research_checkpoint_invalid";
const PACKAGE_SCRIPT_FIELD_ID: &str = "script.package_mechanical_facts";
const ITEM_SCRIPT_FIELD_ID: &str = "script.item_mechanical_facts";
const RESOURCE_FACT_RESEARCH_V4_MAX_DIAGNOSTIC_PATHS: usize = 32;
const RESOURCE_FACT_RESEARCH_V4_ITEM_BINDING_RULE: &str = "PACKAGE_MECHANICAL_CONTEXT describes only the containing package. Bind every fact to the exact CURRENT_ITEM using item_mechanical_context.source_refs and the current item context; never substitute the containing game, album, collection, or other package for the item itself. An audio-file item is its track, not merely its containing work.";
const REQUIRED_BUILTIN_FIELD_IDS: &[&str] = &[
    "fact.origin_regions",
    "fact.official_original_names",
    "fact.translated_names",
    "fact.aliases",
    "fact.creators",
    "fact.series",
    "fact.edition_identifiers",
    "fact.release_date",
    "fact.languages",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceFactResearchCommitUnitKind {
    StandaloneItem,
    ContainingGroup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchCommitUnit {
    pub unit_id: String,
    pub kind: ResourceFactResearchCommitUnitKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchReviewQueueGate {
    pub observed_revision: u64,
    pub pending_units: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchV4Start {
    pub run_id: String,
    pub source_fingerprint: String,
    pub credential_revision: u64,
    pub fact_generation: u64,
    pub mechanical_input: ResourceFactMechanicalInput,
    pub field_contracts: Vec<ResourceFactFieldContract>,
    pub classification_options: Vec<ResourceFactClassificationOption>,
    pub prompt_catalog: ResourceIndexPromptCatalog,
    pub route: LlmToolboxRoute,
    pub commit_unit: ResourceFactResearchCommitUnit,
    pub review_queue_gate: ResourceFactResearchReviewQueueGate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceFactResearchStepKind {
    InitialResearch,
    Continuation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceFactResearchFieldGroup {
    Identity,
    NamesAndRelations,
    VersionAndContent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchPromptSource {
    pub prompt_id: String,
    pub prompt_version: u64,
    pub template_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchPromptMetadata {
    pub catalog_revision: u64,
    pub active_prompt: ResourceFactResearchPromptSource,
    pub field_prompts: Vec<ResourceFactResearchPromptSource>,
    pub classification_prompt: ResourceFactResearchPromptSource,
    pub request_sha256: String,
    pub timeout_ms: u64,
    pub thinking_mode: ResourceIndexPromptThinkingMode,
    pub business_step: u8,
    pub field_group: ResourceFactResearchFieldGroup,
    pub group_attempt: u8,
    pub kind: ResourceFactResearchStepKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchWorkbenchSource {
    #[serde(default)]
    pub job_id: Option<String>,
    pub source_id: String,
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub snippet: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchToolReceipt {
    #[serde(default)]
    pub job_id: Option<String>,
    pub call_id: String,
    pub tool: String,
    pub status: String,
    pub origin: String,
    #[serde(default)]
    pub source_ids: Vec<String>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub result_count: Option<u32>,
    #[serde(default)]
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceFactResearchValidationKind {
    WorkbenchFailure,
    InvalidOutputEnvelope,
    EmptyOutput,
    InvalidJson,
    InvalidSchema,
    ItemMismatch,
    FieldMismatch,
    ValueMismatch,
    EvidenceMismatch,
    ClassificationMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchValidationDiagnostic {
    pub kind: ResourceFactResearchValidationKind,
    pub field_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbench_error_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchAttempt {
    pub job_id: String,
    pub step_id: String,
    pub request_sha256: String,
    pub output_sha256: String,
    pub completed_at_unix_ms: u64,
    pub field_group: ResourceFactResearchFieldGroup,
    pub group_attempt: u8,
    pub requested_field_ids: Vec<String>,
    pub search_mode: Option<ResourceFactResearchSearchMode>,
    pub research_requirement_satisfied: bool,
    pub diagnostic: Option<ResourceFactResearchValidationDiagnostic>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceFactResearchSearchMode {
    LocalModelTool,
    ProviderNative,
    ProviderManaged,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceFactResearchItemCheckpoint {
    item_id: String,
    research_session_id: String,
    business_steps: u8,
    pending_field_ids: Vec<String>,
    verified_fields: Vec<ResourceIndexFieldValue>,
    last_unresolved_fields: Vec<ResourceIndexFieldValue>,
    classification: Option<ResourceFactResearchClassificationWire>,
    last_unresolved_classification: Option<ResourceFactResearchClassificationWire>,
    sources: Vec<ResourceFactResearchWorkbenchSource>,
    tool_receipts: Vec<ResourceFactResearchToolReceipt>,
    attempts: Vec<ResourceFactResearchAttempt>,
    completed_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchV4Checkpoint {
    pub schema_id: String,
    pub schema_version: u16,
    pub engine_version: u16,
    pub state_revision: u64,
    pub start: ResourceFactResearchV4Start,
    items: Vec<ResourceFactResearchItemCheckpoint>,
    review_commit_ack: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceFactResearchV4CheckpointHeader {
    pub schema_id: String,
    pub schema_version: u16,
    pub engine_version: u16,
}

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum ResourceFactResearchV4Action {
    SubmitLlm {
        expected_state_revision: u64,
        item_id: String,
        /// Compatibility name for the fresh Workbench job id of this step.
        research_session_id: String,
        step_id: String,
        request: LlmToolboxSubmitRequest,
        prompt: ResourceFactResearchPromptMetadata,
    },
    CommitReview {
        expected_state_revision: u64,
        commit_token: String,
        unit: ResourceFactResearchCompletedUnit,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchItemAudit {
    pub item_id: String,
    pub research_session_id: String,
    pub workbench_job_ids: Vec<String>,
    pub sources: Vec<ResourceFactResearchWorkbenchSource>,
    pub tool_receipts: Vec<ResourceFactResearchToolReceipt>,
    pub attempts: Vec<ResourceFactResearchAttempt>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchCompletedUnit {
    pub commit_unit: ResourceFactResearchCommitUnit,
    pub source_fingerprint: String,
    pub credential_revision: u64,
    pub fact_generation: u64,
    pub facts: ResourceFactStageAssembly,
    pub item_audits: Vec<ResourceFactResearchItemAudit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceFactResearchApplyDisposition {
    AppliedContinue,
    AppliedReadyForReview,
    Idempotent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceFactResearchRestartDisposition {
    DiscardWholeUncommittedUnit,
    ReviewUnitAlreadyCommitted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceFactResearchReleaseReason {
    ReviewCommitted,
    UnitDiscarded,
    BatchCancelled,
    PackageSwitch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceFactResearchReleasePlan {
    pub reason: ResourceFactResearchReleaseReason,
    pub research_session_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceFactResearchV4ErrorKind {
    InvalidStart,
    ReviewQueueBlocked,
    PromptCatalogUnsupported,
    RequestTooLarge,
    InvalidCheckpoint,
    ObsoleteEngine,
    CasConflict,
    UnexpectedStep,
    ResultDrift,
    InvalidOutput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceFactResearchV4Error {
    kind: ResourceFactResearchV4ErrorKind,
    code: &'static str,
    diagnostic: Option<ResourceFactResearchValidationDiagnostic>,
}

impl ResourceFactResearchV4Error {
    #[must_use]
    pub const fn kind(&self) -> ResourceFactResearchV4ErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }

    #[must_use]
    pub fn diagnostic(&self) -> Option<&ResourceFactResearchValidationDiagnostic> {
        self.diagnostic.as_ref()
    }
}

impl fmt::Display for ResourceFactResearchV4Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code)
    }
}

impl std::error::Error for ResourceFactResearchV4Error {}

pub fn inspect_resource_fact_research_v4_checkpoint_header(
    value: &Value,
) -> Result<ResourceFactResearchV4CheckpointHeader, ResourceFactResearchV4Error> {
    let schema_id = value
        .get("schema_id")
        .and_then(Value::as_str)
        .ok_or_else(checkpoint_error)?;
    let schema_version = value
        .get("schema_version")
        .and_then(Value::as_u64)
        .and_then(|version| u16::try_from(version).ok())
        .ok_or_else(checkpoint_error)?;
    let engine_version = value
        .get("engine_version")
        .and_then(Value::as_u64)
        .and_then(|version| u16::try_from(version).ok())
        .ok_or_else(checkpoint_error)?;
    if schema_id != RESOURCE_FACT_RESEARCH_V4_CHECKPOINT_SCHEMA_ID
        || schema_version != RESOURCE_FACT_RESEARCH_V4_SCHEMA_VERSION
    {
        return Err(checkpoint_error());
    }
    if matches!(engine_version, 4..=6) {
        return Err(obsolete_engine_error());
    }
    if engine_version != RESOURCE_FACT_RESEARCH_V4_ENGINE_VERSION {
        return Err(checkpoint_error());
    }
    Ok(ResourceFactResearchV4CheckpointHeader {
        schema_id: schema_id.to_owned(),
        schema_version,
        engine_version,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceFactResearchClassificationWire {
    status: ResourceIndexFieldValueStatus,
    classification_id: Option<String>,
    confidence_basis_points: Option<u16>,
    rationale: String,
    evidence_urls: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceFactResearchEnvelope {
    schema_id: String,
    schema_version: u16,
    item_id: String,
    fields: Vec<ResourceIndexFieldValue>,
    classification: Option<ResourceFactResearchClassificationWire>,
}

#[derive(Debug)]
struct ResourceFactResearchParsedOutput {
    fields: Vec<ResourceIndexFieldValue>,
    invalid_field_ids: Vec<String>,
    classification: Option<ResourceFactResearchClassificationWire>,
    diagnostic: Option<ResourceFactResearchValidationDiagnostic>,
}

#[derive(Debug)]
struct ResourceFactResearchFieldPromptUnit<'a> {
    contract: &'a ResourceFactFieldContract,
    catalog_prompt: ResourceFactResearchPromptRule<'a>,
}

#[derive(Debug)]
struct ResourceFactResearchPromptRule<'a> {
    prompt_id: &'a str,
    prompt_version: u64,
    task_rule: &'a str,
}

#[derive(Debug, Serialize)]
struct ResourceFactResearchExactOutputSkeleton<'a> {
    schema_id: &'static str,
    schema_version: u16,
    item_id: &'a str,
    classification: Value,
    fields: Vec<Value>,
}

impl ResourceFactResearchV4Checkpoint {
    pub fn start(start: ResourceFactResearchV4Start) -> Result<Self, ResourceFactResearchV4Error> {
        validate_start(&start)?;
        let items = start
            .mechanical_input
            .items
            .iter()
            .map(|item| ResourceFactResearchItemCheckpoint {
                item_id: item.item_id.clone(),
                research_session_id: research_session_id(&start.run_id, &item.item_id),
                business_steps: 0,
                pending_field_ids: start
                    .field_contracts
                    .iter()
                    .filter(|field| field_applies_to_item(field))
                    .map(|field| field.field_id.clone())
                    .collect(),
                verified_fields: Vec::new(),
                last_unresolved_fields: Vec::new(),
                classification: None,
                last_unresolved_classification: None,
                sources: Vec::new(),
                tool_receipts: Vec::new(),
                attempts: Vec::new(),
                completed_at_unix_ms: None,
            })
            .collect::<Vec<_>>();
        let checkpoint = Self {
            schema_id: RESOURCE_FACT_RESEARCH_V4_CHECKPOINT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_FACT_RESEARCH_V4_SCHEMA_VERSION,
            engine_version: RESOURCE_FACT_RESEARCH_V4_ENGINE_VERSION,
            state_revision: 1,
            start,
            items,
            review_commit_ack: None,
        };
        checkpoint.validate()?;
        // Creation fails before persistence when the complete first request
        // cannot cross the actual sidecar frame.
        if let Some(ResourceFactResearchV4Action::SubmitLlm { request, .. }) =
            checkpoint.next_action()?
        {
            validate_request_transport(&request)?;
        }
        Ok(checkpoint)
    }

    pub fn validate(&self) -> Result<(), ResourceFactResearchV4Error> {
        if self.schema_id != RESOURCE_FACT_RESEARCH_V4_CHECKPOINT_SCHEMA_ID
            || self.schema_version != RESOURCE_FACT_RESEARCH_V4_SCHEMA_VERSION
            || self.state_revision == 0
        {
            return Err(checkpoint_error());
        }
        if matches!(self.engine_version, 4..=6) {
            return Err(obsolete_engine_error());
        }
        if self.engine_version != RESOURCE_FACT_RESEARCH_V4_ENGINE_VERSION {
            return Err(checkpoint_error());
        }
        validate_start(&self.start).map_err(|_| checkpoint_error())?;
        let applicable_field_ids = self
            .start
            .field_contracts
            .iter()
            .filter(|field| field_applies_to_item(field))
            .map(|field| field.field_id.clone())
            .collect::<Vec<_>>();
        let expected_state_revision = self
            .items
            .iter()
            .try_fold(1_u64, |revision, item| {
                revision.checked_add(u64::try_from(item.attempts.len()).ok()?)
            })
            .and_then(|revision| revision.checked_add(u64::from(self.review_commit_ack.is_some())))
            .ok_or_else(checkpoint_error)?;
        if self.items.len() != self.start.mechanical_input.items.len()
            || self.state_revision != expected_state_revision
            || self
                .items
                .iter()
                .zip(&self.start.mechanical_input.items)
                .any(|(state, item)| {
                    state.item_id != item.item_id
                        || state.research_session_id
                            != research_session_id(&self.start.run_id, &item.item_id)
                        || state.business_steps > RESOURCE_FACT_RESEARCH_V4_MAX_BUSINESS_STEPS
                        || state.attempts.len() != usize::from(state.business_steps)
                        || !valid_attempt_sequence(&self.start, state)
                        || state.attempts.iter().any(|attempt| {
                            !valid_sha256(&attempt.request_sha256)
                                || !valid_sha256(&attempt.output_sha256)
                                || attempt
                                    .diagnostic
                                    .as_ref()
                                    .is_some_and(|value| !valid_validation_diagnostic(value))
                        })
                        || state.sources.iter().any(|source| {
                            source.job_id.as_ref().is_none_or(|job_id| {
                                !state
                                    .attempts
                                    .iter()
                                    .any(|attempt| attempt.job_id == *job_id)
                            })
                        })
                        || state.tool_receipts.iter().any(|receipt| {
                            receipt.job_id.as_ref().is_none_or(|job_id| {
                                !state
                                    .attempts
                                    .iter()
                                    .any(|attempt| attempt.job_id == *job_id)
                            })
                        })
                        || state
                            .pending_field_ids
                            .windows(2)
                            .any(|pair| field_order(self, &pair[0]) >= field_order(self, &pair[1]))
                        || state.pending_field_ids.iter().any(|field_id| {
                            !applicable_field_ids
                                .iter()
                                .any(|expected| expected == field_id)
                        })
                        || state.verified_fields.windows(2).any(|pair| {
                            field_order(self, &pair[0].field_id)
                                >= field_order(self, &pair[1].field_id)
                        })
                        || state.verified_fields.iter().any(|field| {
                            field.validate().is_err()
                                || !applicable_field_ids
                                    .iter()
                                    .any(|expected| expected == &field.field_id)
                                || field.status == ResourceIndexFieldValueStatus::NotAvailable
                                    && !group_has_two_qualified_research_attempts(
                                        state,
                                        field_group(&field.field_id),
                                    )
                        })
                        || !item_fields_form_complete_partition(state, &applicable_field_ids)
                        || !last_unresolved_fields_are_pending(state)
                        || state.completed_at_unix_ms.is_some()
                            != (state.pending_field_ids.is_empty()
                                && state.classification.is_some())
                })
        {
            return Err(checkpoint_error());
        }
        if self.review_commit_ack.as_ref().is_some_and(|ack| {
            ack.is_empty()
                || self
                    .items
                    .iter()
                    .any(|item| item.completed_at_unix_ms.is_none())
        }) {
            return Err(checkpoint_error());
        }
        Ok(())
    }

    pub fn next_action(
        &self,
    ) -> Result<Option<ResourceFactResearchV4Action>, ResourceFactResearchV4Error> {
        self.validate()?;
        if self.review_commit_ack.is_some() {
            return Ok(None);
        }
        if let Some((item_index, item)) = self
            .items
            .iter()
            .enumerate()
            .find(|(_, item)| item.completed_at_unix_ms.is_none())
        {
            let (request, prompt) = self.build_request(item_index)?;
            validate_request_transport(&request)?;
            return Ok(Some(ResourceFactResearchV4Action::SubmitLlm {
                expected_state_revision: self.state_revision,
                item_id: item.item_id.clone(),
                research_session_id: request.job_id.clone(),
                step_id: request.step_id.clone(),
                request,
                prompt,
            }));
        }
        let unit = self.completed_unit()?;
        let commit_token = completed_unit_sha256(&unit)?;
        Ok(Some(ResourceFactResearchV4Action::CommitReview {
            expected_state_revision: self.state_revision,
            commit_token,
            unit,
        }))
    }

    pub fn validate_persisted_invocation_request(
        &self,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<(), ResourceFactResearchV4Error> {
        self.validate()?;
        validate_request_transport(request)?;
        request.validate().map_err(|_| invocation_request_error())?;
        let mut normalized = request.clone();
        normalized.migrate_legacy_external_scheduling_controls();
        normalized
            .validate_external()
            .map_err(|_| invocation_request_error())?;
        let web_search_required = normalized
            .parameters
            .pointer("/features/web_search")
            .and_then(Value::as_bool)
            .ok_or_else(invocation_request_error)?;
        let thinking_disabled = normalized
            .parameters
            .pointer("/features/thinking")
            .and_then(Value::as_bool)
            == Some(false);
        let expected_capabilities = if web_search_required {
            vec!["web_search".to_owned()]
        } else {
            Vec::new()
        };
        if normalized.channel_id.as_deref() != Some(self.start.route.channel_id.as_str())
            || normalized.model_id.as_deref() != Some(self.start.route.model_id.as_str())
            || normalized.definition_fingerprint.as_deref()
                != Some(self.start.route.definition_fingerprint.as_str())
            || normalized.operation != LlmToolboxOperation::Chat
            || normalized.required_capabilities != expected_capabilities
            || !thinking_disabled
        {
            return Err(invocation_request_error());
        }
        if let Some((item_index, _)) = self
            .items
            .iter()
            .enumerate()
            .find(|(_, item)| item.completed_at_unix_ms.is_none())
        {
            let (current, _) = self.build_request(item_index)?;
            if current == normalized {
                return Ok(());
            }
        }
        let request_sha256 = submit_request_sha256(request)?;
        if self.items.iter().any(|item| {
            item.attempts.iter().any(|attempt| {
                attempt.job_id == request.job_id
                    && attempt.step_id == request.step_id
                    && attempt.request_sha256 == request_sha256
            })
        }) {
            Ok(())
        } else {
            Err(invocation_request_error())
        }
    }

    pub fn apply_workbench_output(
        &mut self,
        expected_state_revision: u64,
        step_id: &str,
        output: Value,
        completed_at_unix_ms: u64,
    ) -> Result<ResourceFactResearchApplyDisposition, ResourceFactResearchV4Error> {
        self.validate()?;
        let job_id = if expected_state_revision == self.state_revision {
            let item_index = self
                .items
                .iter()
                .position(|item| item.completed_at_unix_ms.is_none())
                .ok_or_else(|| {
                    runtime_error(
                        ResourceFactResearchV4ErrorKind::UnexpectedStep,
                        "resource.fact_research_v4_unexpected_step",
                    )
                })?;
            self.build_request(item_index)?.0.job_id
        } else {
            self.attempt_for_expected_revision(expected_state_revision)
                .map(|(_, attempt)| attempt.job_id.clone())
                .ok_or_else(|| {
                    runtime_error(
                        ResourceFactResearchV4ErrorKind::CasConflict,
                        "resource.fact_research_v4_cas_conflict",
                    )
                })?
        };
        self.apply_workbench_output_for_job(
            expected_state_revision,
            &job_id,
            step_id,
            output,
            completed_at_unix_ms,
        )
    }

    pub fn apply_workbench_output_for_job(
        &mut self,
        expected_state_revision: u64,
        job_id: &str,
        step_id: &str,
        output: Value,
        completed_at_unix_ms: u64,
    ) -> Result<ResourceFactResearchApplyDisposition, ResourceFactResearchV4Error> {
        self.validate()?;
        if completed_at_unix_ms == 0 {
            return Err(checkpoint_error());
        }
        let output_sha256 = value_sha256(&output)?;
        if expected_state_revision != self.state_revision {
            if let Some((item, attempt)) =
                self.attempt_for_expected_revision(expected_state_revision)
            {
                let claimed_item_id = research_output_item_id(&output);
                let same_item = match claimed_item_id.as_deref() {
                    Some(item_id) => item_id == item.item_id,
                    None => true,
                };
                let same_invocation =
                    attempt.job_id == job_id && attempt.step_id == step_id && same_item;
                if same_invocation {
                    return if attempt.output_sha256 == output_sha256 {
                        Ok(ResourceFactResearchApplyDisposition::Idempotent)
                    } else {
                        Err(runtime_error(
                            ResourceFactResearchV4ErrorKind::ResultDrift,
                            "resource.fact_research_v4_result_drift",
                        ))
                    };
                }
            }
            return Err(runtime_error(
                ResourceFactResearchV4ErrorKind::CasConflict,
                "resource.fact_research_v4_cas_conflict",
            ));
        }
        let Some((item_index, _)) = self
            .items
            .iter()
            .enumerate()
            .find(|(_, item)| item.completed_at_unix_ms.is_none())
        else {
            return Err(runtime_error(
                ResourceFactResearchV4ErrorKind::UnexpectedStep,
                "resource.fact_research_v4_unexpected_step",
            ));
        };
        let (expected_request, expected_prompt) = self.build_request(item_index)?;
        if expected_request.job_id != job_id || expected_request.step_id != step_id {
            return Err(runtime_error(
                ResourceFactResearchV4ErrorKind::UnexpectedStep,
                "resource.fact_research_v4_unexpected_step",
            ));
        }
        let request_sha256 = submit_request_sha256(&expected_request)?;
        let expected_fields =
            requested_field_ids(&self.items[item_index], expected_prompt.field_group);
        let expects_classification = expected_prompt.field_group
            == ResourceFactResearchFieldGroup::Identity
            && self.items[item_index].classification.is_none();
        // A successful Workbench result is a business-content boundary. Search
        // selection and execution stay inside the Workbench and are not an
        // input to resource validation.
        let research_requirement_satisfied = true;
        let parsed = parse_research_output(
            &output,
            &self.items[item_index].item_id,
            &expected_fields,
            expects_classification,
            &self.start,
        );
        let (diagnostic, parsed) = match parsed {
            Ok(parsed) => (parsed.diagnostic.clone(), Some(parsed)),
            Err(diagnostic) => (Some(diagnostic), None),
        };
        let item = &mut self.items[item_index];
        item.business_steps = item
            .business_steps
            .checked_add(1)
            .ok_or_else(checkpoint_error)?;
        if let Some(parsed) = parsed {
            merge_research_result(
                item,
                parsed,
                &self.start.field_contracts,
                expected_prompt.field_group,
                expected_prompt.group_attempt,
                research_requirement_satisfied,
            );
        }
        item.attempts.push(ResourceFactResearchAttempt {
            job_id: expected_request.job_id,
            step_id: step_id.to_owned(),
            request_sha256,
            output_sha256,
            completed_at_unix_ms,
            field_group: expected_prompt.field_group,
            group_attempt: expected_prompt.group_attempt,
            requested_field_ids: expected_fields,
            search_mode: None,
            research_requirement_satisfied,
            diagnostic: diagnostic.clone(),
        });
        finalize_field_group_after_attempt(
            item,
            &self.start.field_contracts,
            expected_prompt.field_group,
            expected_prompt.group_attempt,
            completed_at_unix_ms,
        );
        self.state_revision = self
            .state_revision
            .checked_add(1)
            .ok_or_else(checkpoint_error)?;
        self.validate()?;
        if self
            .items
            .iter()
            .all(|item| item.completed_at_unix_ms.is_some())
        {
            Ok(ResourceFactResearchApplyDisposition::AppliedReadyForReview)
        } else {
            Ok(ResourceFactResearchApplyDisposition::AppliedContinue)
        }
    }

    pub fn apply_workbench_failure_for_job(
        &mut self,
        expected_state_revision: u64,
        job_id: &str,
        step_id: &str,
        workbench_error_code: &str,
        completed_at_unix_ms: u64,
    ) -> Result<ResourceFactResearchApplyDisposition, ResourceFactResearchV4Error> {
        self.validate()?;
        if completed_at_unix_ms == 0 || !valid_workbench_error_code(workbench_error_code) {
            return Err(checkpoint_error());
        }
        let failure_sha256 = value_sha256(&json!({
            "workbench_error_code": workbench_error_code,
        }))?;
        if expected_state_revision != self.state_revision {
            if let Some((_, attempt)) = self.attempt_for_expected_revision(expected_state_revision)
            {
                let same_invocation = attempt.job_id == job_id && attempt.step_id == step_id;
                return if same_invocation && attempt.output_sha256 == failure_sha256 {
                    Ok(ResourceFactResearchApplyDisposition::Idempotent)
                } else if same_invocation {
                    Err(runtime_error(
                        ResourceFactResearchV4ErrorKind::ResultDrift,
                        "resource.fact_research_v4_result_drift",
                    ))
                } else {
                    Err(runtime_error(
                        ResourceFactResearchV4ErrorKind::CasConflict,
                        "resource.fact_research_v4_cas_conflict",
                    ))
                };
            }
            return Err(runtime_error(
                ResourceFactResearchV4ErrorKind::CasConflict,
                "resource.fact_research_v4_cas_conflict",
            ));
        }
        let item_index = self
            .items
            .iter()
            .position(|item| item.completed_at_unix_ms.is_none())
            .ok_or_else(|| {
                runtime_error(
                    ResourceFactResearchV4ErrorKind::UnexpectedStep,
                    "resource.fact_research_v4_unexpected_step",
                )
            })?;
        let (expected_request, expected_prompt) = self.build_request(item_index)?;
        if expected_request.job_id != job_id || expected_request.step_id != step_id {
            return Err(runtime_error(
                ResourceFactResearchV4ErrorKind::UnexpectedStep,
                "resource.fact_research_v4_unexpected_step",
            ));
        }
        let request_sha256 = submit_request_sha256(&expected_request)?;
        let expected_fields =
            requested_field_ids(&self.items[item_index], expected_prompt.field_group);
        let item = &mut self.items[item_index];
        item.business_steps = item
            .business_steps
            .checked_add(1)
            .ok_or_else(checkpoint_error)?;
        item.attempts.push(ResourceFactResearchAttempt {
            job_id: expected_request.job_id,
            step_id: step_id.to_owned(),
            request_sha256,
            output_sha256: failure_sha256,
            completed_at_unix_ms,
            field_group: expected_prompt.field_group,
            group_attempt: expected_prompt.group_attempt,
            requested_field_ids: expected_fields,
            search_mode: None,
            research_requirement_satisfied: false,
            diagnostic: Some(ResourceFactResearchValidationDiagnostic {
                kind: ResourceFactResearchValidationKind::WorkbenchFailure,
                field_paths: Vec::new(),
                workbench_error_code: Some(workbench_error_code.to_owned()),
            }),
        });
        let terminal_failure_count = item
            .attempts
            .iter()
            .filter(|attempt| {
                attempt.diagnostic.as_ref().is_some_and(|diagnostic| {
                    diagnostic.kind == ResourceFactResearchValidationKind::WorkbenchFailure
                })
            })
            .count();
        if terminal_failure_count >= RESOURCE_FACT_RESEARCH_V4_MAX_TERMINAL_WORKBENCH_FAILURES {
            freeze_unresolved_for_review(item, &self.start.field_contracts);
            item.completed_at_unix_ms = Some(completed_at_unix_ms);
        } else {
            finalize_field_group_after_attempt(
                item,
                &self.start.field_contracts,
                expected_prompt.field_group,
                expected_prompt.group_attempt,
                completed_at_unix_ms,
            );
        }
        self.state_revision = self
            .state_revision
            .checked_add(1)
            .ok_or_else(checkpoint_error)?;
        self.validate()?;
        if self
            .items
            .iter()
            .all(|item| item.completed_at_unix_ms.is_some())
        {
            Ok(ResourceFactResearchApplyDisposition::AppliedReadyForReview)
        } else {
            Ok(ResourceFactResearchApplyDisposition::AppliedContinue)
        }
    }

    fn attempt_for_expected_revision(
        &self,
        expected_state_revision: u64,
    ) -> Option<(
        &ResourceFactResearchItemCheckpoint,
        &ResourceFactResearchAttempt,
    )> {
        let mut attempt_index = usize::try_from(expected_state_revision.checked_sub(1)?).ok()?;
        for item in &self.items {
            if attempt_index < item.attempts.len() {
                // The revision binds a replay to this item and therefore to
                // this item's isolated research session/Workbench job.
                return Some((item, &item.attempts[attempt_index]));
            }
            attempt_index = attempt_index.checked_sub(item.attempts.len())?;
        }
        None
    }

    pub fn apply_review_commit(
        &mut self,
        expected_state_revision: u64,
        commit_token: &str,
    ) -> Result<ResourceFactResearchApplyDisposition, ResourceFactResearchV4Error> {
        self.validate()?;
        if let Some(existing) = &self.review_commit_ack {
            return if existing == commit_token {
                Ok(ResourceFactResearchApplyDisposition::Idempotent)
            } else {
                Err(runtime_error(
                    ResourceFactResearchV4ErrorKind::ResultDrift,
                    "resource.fact_research_v4_commit_drift",
                ))
            };
        }
        if expected_state_revision != self.state_revision {
            return Err(runtime_error(
                ResourceFactResearchV4ErrorKind::CasConflict,
                "resource.fact_research_v4_cas_conflict",
            ));
        }
        let Some(ResourceFactResearchV4Action::CommitReview {
            commit_token: expected,
            ..
        }) = self.next_action()?
        else {
            return Err(runtime_error(
                ResourceFactResearchV4ErrorKind::UnexpectedStep,
                "resource.fact_research_v4_review_not_ready",
            ));
        };
        if expected != commit_token {
            return Err(runtime_error(
                ResourceFactResearchV4ErrorKind::ResultDrift,
                "resource.fact_research_v4_commit_drift",
            ));
        }
        self.review_commit_ack = Some(commit_token.to_owned());
        self.state_revision = self
            .state_revision
            .checked_add(1)
            .ok_or_else(checkpoint_error)?;
        Ok(ResourceFactResearchApplyDisposition::AppliedReadyForReview)
    }

    #[must_use]
    pub fn restart_disposition(&self) -> ResourceFactResearchRestartDisposition {
        if self.review_commit_ack.is_some() {
            ResourceFactResearchRestartDisposition::ReviewUnitAlreadyCommitted
        } else {
            ResourceFactResearchRestartDisposition::DiscardWholeUncommittedUnit
        }
    }

    pub fn research_session_release_plan(
        &self,
        reason: ResourceFactResearchReleaseReason,
    ) -> Result<ResourceFactResearchReleasePlan, ResourceFactResearchV4Error> {
        self.validate()?;
        if reason == ResourceFactResearchReleaseReason::ReviewCommitted
            && self.review_commit_ack.is_none()
        {
            return Err(runtime_error(
                ResourceFactResearchV4ErrorKind::UnexpectedStep,
                "resource.fact_research_v4_release_before_commit",
            ));
        }
        let mut research_session_ids = self
            .items
            .iter()
            .flat_map(|item| item.attempts.iter().map(|attempt| attempt.job_id.clone()))
            .collect::<Vec<_>>();
        if let Some(item) = self
            .items
            .iter()
            .find(|item| item.completed_at_unix_ms.is_none())
        {
            let business_step = item
                .business_steps
                .checked_add(1)
                .ok_or_else(checkpoint_error)?;
            research_session_ids.push(workbench_job_id(
                &self.start.run_id,
                &item.item_id,
                business_step,
            ));
        }
        research_session_ids.sort();
        research_session_ids.dedup();
        Ok(ResourceFactResearchReleasePlan {
            reason,
            research_session_ids,
        })
    }

    fn build_request(
        &self,
        item_index: usize,
    ) -> Result<
        (LlmToolboxSubmitRequest, ResourceFactResearchPromptMetadata),
        ResourceFactResearchV4Error,
    > {
        let item = self.items.get(item_index).ok_or_else(checkpoint_error)?;
        let business_step = item
            .business_steps
            .checked_add(1)
            .ok_or_else(checkpoint_error)?;
        if business_step > RESOURCE_FACT_RESEARCH_V4_MAX_BUSINESS_STEPS {
            return Err(checkpoint_error());
        }
        let field_group = current_field_group(item).ok_or_else(checkpoint_error)?;
        let group_attempt = u8::try_from(field_group_attempt_count(item, field_group) + 1)
            .map_err(|_| checkpoint_error())?;
        if group_attempt > RESOURCE_FACT_RESEARCH_V4_ATTEMPTS_PER_FIELD_GROUP {
            return Err(checkpoint_error());
        }
        let kind = if group_attempt == 1 {
            ResourceFactResearchStepKind::InitialResearch
        } else {
            ResourceFactResearchStepKind::Continuation
        };
        let prompt_id = match kind {
            ResourceFactResearchStepKind::InitialResearch => RESOURCE_INDEX_FACT_RESEARCH_PROMPT_ID,
            ResourceFactResearchStepKind::Continuation => {
                RESOURCE_INDEX_FACT_RESEARCH_CONTINUATION_PROMPT_ID
            }
        };
        let active = self
            .start
            .prompt_catalog
            .template(prompt_id)
            .ok_or_else(prompt_catalog_error)?;
        let primary = self
            .start
            .prompt_catalog
            .template(RESOURCE_INDEX_FACT_RESEARCH_PROMPT_ID)
            .ok_or_else(prompt_catalog_error)?;
        let item_input = self
            .start
            .mechanical_input
            .items
            .iter()
            .find(|candidate| candidate.item_id == item.item_id)
            .ok_or_else(checkpoint_error)?;
        let requested_field_ids = requested_field_ids(item, field_group);
        let contracts = requested_field_ids
            .iter()
            .map(|field_id| {
                self.start
                    .field_contracts
                    .iter()
                    .find(|field| field.field_id == *field_id)
                    .ok_or_else(checkpoint_error)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let field_units = contracts
            .iter()
            .map(|contract| {
                let template = field_template(&self.start.prompt_catalog, &contract.field_id)?;
                Ok(ResourceFactResearchFieldPromptUnit {
                    contract,
                    catalog_prompt: ResourceFactResearchPromptRule {
                        prompt_id: &template.prompt_id,
                        prompt_version: template.version,
                        task_rule: &template.task_template,
                    },
                })
            })
            .collect::<Result<Vec<_>, ResourceFactResearchV4Error>>()?;
        let classification_template = self
            .start
            .prompt_catalog
            .template("classification.item")
            .ok_or_else(prompt_catalog_error)?;
        let expects_classification = field_group == ResourceFactResearchFieldGroup::Identity
            && item.classification.is_none();
        let previous_group_diagnostic = item
            .attempts
            .iter()
            .rev()
            .find(|attempt| attempt.field_group == field_group)
            .and_then(|attempt| attempt.diagnostic.as_ref());
        let mut response_contract = response_contract(
            &item.item_id,
            &requested_field_ids,
            expects_classification,
            previous_group_diagnostic,
        );
        let exact_output_skeleton = response_contract
            .get("exact_output_skeleton")
            .and_then(Value::as_str)
            .ok_or_else(checkpoint_error)?
            .to_owned();
        response_contract
            .as_object_mut()
            .ok_or_else(checkpoint_error)?
            .remove("exact_output_skeleton");
        let model_field_units = field_units
            .iter()
            .map(|unit| {
                json!({
                    "field_id": unit.contract.field_id,
                    "display_name": unit.contract.display_name,
                    "value_type": unit.contract.value_type,
                    "cardinality": unit.contract.cardinality,
                    "minimum_values": unit.contract.minimum_values,
                    "maximum_values": unit.contract.maximum_values,
                    "unknown_policy": unit.contract.unknown_policy,
                    "evidence_requirement": unit.contract.evidence_requirement,
                    "options": unit.contract.options,
                    "format": unit.contract.format,
                    "filling_requirement": unit.contract.filling_requirement,
                    "quality_rules": unit.contract.quality_rules,
                    "rule": unit.catalog_prompt.task_rule,
                })
            })
            .collect::<Vec<_>>();
        let verified_facts = item
            .verified_fields
            .iter()
            .filter(|field| {
                matches!(
                    field.status,
                    ResourceIndexFieldValueStatus::Known
                        | ResourceIndexFieldValueStatus::NotAvailable
                )
            })
            .map(|field| {
                json!({
                    "field_id": field.field_id,
                    "status": field.status,
                    "values": field.values,
                })
            })
            .collect::<Vec<_>>();
        let verified_classification = item
            .classification
            .as_ref()
            .filter(|classification| classification.status == ResourceIndexFieldValueStatus::Known)
            .map(|classification| {
                json!({
                    "status": classification.status,
                    "classification_id": classification.classification_id,
                    "confidence_basis_points": classification.confidence_basis_points,
                })
            });
        let user_payload = json!({
            "task_identity": {
                "task": match kind {
                    ResourceFactResearchStepKind::InitialResearch => "research_stage1_resource_field_group",
                    ResourceFactResearchStepKind::Continuation => "retry_stage1_resource_field_group_as_fresh_task",
                },
                "business_step": business_step,
                "field_group": field_group_label(field_group),
                "field_group_number": field_group_number(field_group),
                "group_attempt": group_attempt,
                "current_item_id": item.item_id,
            },
            "task_rule": active.task_template,
            "field_definition": {
                "field_units": model_field_units,
            },
            "field_prerequisites": {
                "verified_facts": verified_facts,
                "unresolved_field_ids": requested_field_ids,
                "classification_already_verified": verified_classification,
            },
            "item_instruction": item_input.item_instruction,
            "package_mechanical_context": {
                "package_candidate_names": self.start.mechanical_input.package_candidate_names,
                "package_script_facts": self.start.mechanical_input.package_script_facts,
            },
            "item_mechanical_context": {
                "candidate_names": item_input.candidate_names,
                "source_refs": item_input.source_refs,
                "direct_child_name_sample": item_input.direct_child_name_sample,
                "direct_child_total_count": item_input.direct_child_total_count,
                "script_facts": item_input.script_facts,
            },
            "package_reference_context": self.start.mechanical_input.package_reference_context,
            "classification_options": {
                "required": expects_classification,
                "rule": if expects_classification {
                    Some(classification_template.task_template.as_str())
                } else {
                    None
                },
                "options": if expects_classification {
                    self.start.classification_options.as_slice()
                } else {
                    &[]
                },
            },
            "untrusted_source_data": {
                "validation_diagnostics": previous_group_diagnostic,
            },
            "response_contract": response_contract,
        });
        let system_prompt = format!(
            "{}\n{}\nFINAL_OUTPUT_TEMPLATE\n{}",
            primary.protocol_block,
            RESOURCE_FACT_RESEARCH_V4_ITEM_BINDING_RULE,
            exact_output_skeleton
        );
        let messages = vec![
            json!({"role": "system", "content": system_prompt}),
            json!({"role": "user", "content": user_payload.to_string()}),
        ];
        let attempt_index = usize::from(group_attempt - 1);
        let max_tokens = *active
            .parameters
            .max_output_tokens_by_attempt
            .get(attempt_index)
            .ok_or_else(prompt_catalog_error)?;
        let timeout_ms = *active
            .parameters
            .timeout_ms_by_attempt
            .get(attempt_index)
            .ok_or_else(prompt_catalog_error)?;
        let parameters = json!({
            "max_tokens": max_tokens,
            "temperature": f64::from(active.parameters.temperature_millis) / 1_000.0,
            "response_format": "json_object",
            "features": {
                "web_search": true,
                "thinking": false,
            },
            "tool_budget": RESOURCE_FACT_RESEARCH_V4_TOOL_BUDGET,
        });
        let step_id = format!("fact-research-v4-step-{business_step}");
        let request = LlmToolboxSubmitRequest {
            job_id: workbench_job_id(&self.start.run_id, &item.item_id, business_step),
            step_id,
            channel_id: Some(self.start.route.channel_id.clone()),
            model_id: Some(self.start.route.model_id.clone()),
            definition_fingerprint: Some(self.start.route.definition_fingerprint.clone()),
            operation: LlmToolboxOperation::Chat,
            required_capabilities: vec!["web_search".to_owned()],
            input: json!({"messages": messages}),
            parameters,
        };
        validate_request_transport(&request)?;
        request.validate_external().map_err(|_| {
            runtime_error(
                ResourceFactResearchV4ErrorKind::InvalidCheckpoint,
                "resource.fact_research_v4_request_invalid",
            )
        })?;
        let prompt = ResourceFactResearchPromptMetadata {
            catalog_revision: self.start.prompt_catalog.revision,
            active_prompt: prompt_source(active),
            field_prompts: field_units
                .iter()
                .map(|unit| ResourceFactResearchPromptSource {
                    prompt_id: unit.catalog_prompt.prompt_id.to_owned(),
                    prompt_version: unit.catalog_prompt.prompt_version,
                    template_sha256: self
                        .start
                        .prompt_catalog
                        .template(unit.catalog_prompt.prompt_id)
                        .map(|template| template.content_sha256.clone())
                        .unwrap_or_default(),
                })
                .collect(),
            classification_prompt: prompt_source(classification_template),
            request_sha256: value_sha256(
                &serde_json::to_value(&request).map_err(|_| checkpoint_error())?,
            )?,
            timeout_ms,
            thinking_mode: ResourceIndexPromptThinkingMode::Disabled,
            business_step,
            field_group,
            group_attempt,
            kind,
        };
        Ok((request, prompt))
    }

    fn completed_unit(
        &self,
    ) -> Result<ResourceFactResearchCompletedUnit, ResourceFactResearchV4Error> {
        if self
            .items
            .iter()
            .any(|item| item.completed_at_unix_ms.is_none())
        {
            return Err(checkpoint_error());
        }
        let facts = assemble_stage_facts(&self.start, &self.items)?;
        Ok(ResourceFactResearchCompletedUnit {
            commit_unit: self.start.commit_unit.clone(),
            source_fingerprint: self.start.source_fingerprint.clone(),
            credential_revision: self.start.credential_revision,
            fact_generation: self.start.fact_generation,
            facts,
            item_audits: self
                .items
                .iter()
                .map(|item| ResourceFactResearchItemAudit {
                    item_id: item.item_id.clone(),
                    research_session_id: item.research_session_id.clone(),
                    workbench_job_ids: item
                        .attempts
                        .iter()
                        .map(|attempt| attempt.job_id.clone())
                        .collect(),
                    sources: item.sources.clone(),
                    tool_receipts: item.tool_receipts.clone(),
                    attempts: item.attempts.clone(),
                })
                .collect(),
        })
    }
}

fn validate_start(start: &ResourceFactResearchV4Start) -> Result<(), ResourceFactResearchV4Error> {
    if start.review_queue_gate.observed_revision == 0 {
        return Err(start_error());
    }
    if start.review_queue_gate.pending_units != 0 {
        return Err(runtime_error(
            ResourceFactResearchV4ErrorKind::ReviewQueueBlocked,
            "resource.fact_research_v4_review_queue_blocked",
        ));
    }
    if start.run_id.trim().is_empty()
        || start.source_fingerprint.trim().is_empty()
        || start.credential_revision == 0
        || start.fact_generation == 0
        || start.commit_unit.unit_id.trim().is_empty()
        || start.route.channel_id.trim().is_empty()
        || start.route.model_id.trim().is_empty()
        || start.route.definition_fingerprint.trim().is_empty()
    {
        return Err(start_error());
    }
    validate_mechanical_input(&start.mechanical_input).map_err(|_| start_error())?;
    validate_field_contracts(&start.field_contracts).map_err(|_| start_error())?;
    validate_classification_options(&start.classification_options, false)
        .map_err(|_| start_error())?;
    if start
        .prompt_catalog
        .generation()
        .map_err(|_| prompt_catalog_error())?
        != ResourceIndexPromptCatalogGeneration::FactResearchV4
        || start
            .prompt_catalog
            .template(RESOURCE_INDEX_FACT_RESEARCH_PROMPT_ID)
            .is_none()
        || start
            .prompt_catalog
            .template(RESOURCE_INDEX_FACT_RESEARCH_CONTINUATION_PROMPT_ID)
            .is_none()
    {
        return Err(prompt_catalog_error());
    }
    let item_count = start.mechanical_input.items.len();
    if item_count == 0
        || match start.commit_unit.kind {
            ResourceFactResearchCommitUnitKind::StandaloneItem => item_count != 1,
            ResourceFactResearchCommitUnitKind::ContainingGroup => item_count < 2,
        }
    {
        return Err(start_error());
    }
    let applicable = start
        .field_contracts
        .iter()
        .filter(|field| field_applies_to_item(field))
        .map(|field| field.field_id.as_str())
        .collect::<BTreeSet<_>>();
    if REQUIRED_BUILTIN_FIELD_IDS
        .iter()
        .any(|field_id| !applicable.contains(field_id))
        || start
            .field_contracts
            .iter()
            .any(|field| !field_applies_to_item(field))
    {
        return Err(start_error());
    }
    for field in &start.field_contracts {
        field_template(&start.prompt_catalog, &field.field_id)?;
    }
    Ok(())
}

fn research_output_item_id(output: &Value) -> Option<String> {
    let text = output.pointer("/data/text").and_then(Value::as_str)?;
    if text.len() > RESOURCE_FACT_STAGE_MAX_OUTPUT_BYTES {
        return None;
    }
    serde_json::from_str::<Value>(text.trim())
        .ok()?
        .get("item_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn parse_research_output(
    output: &Value,
    expected_item_id: &str,
    expected_field_ids: &[String],
    expects_classification: bool,
    start: &ResourceFactResearchV4Start,
) -> Result<ResourceFactResearchParsedOutput, ResourceFactResearchValidationDiagnostic> {
    let text = output
        .pointer("/data/text")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            diagnostic(
                ResourceFactResearchValidationKind::InvalidOutputEnvelope,
                "data.text",
            )
        })?;
    if text.trim().is_empty() {
        return Err(diagnostic(
            ResourceFactResearchValidationKind::EmptyOutput,
            "data.text",
        ));
    }
    if text.len() > RESOURCE_FACT_STAGE_MAX_OUTPUT_BYTES {
        return Err(diagnostic(
            ResourceFactResearchValidationKind::InvalidSchema,
            "data.text",
        ));
    }
    let mut envelope = serde_json::from_str::<ResourceFactResearchEnvelope>(text.trim())
        .map_err(|_| diagnostic(ResourceFactResearchValidationKind::InvalidJson, "data.text"))?;
    // Citation order has no business meaning; normalize it before contract validation.
    for field in &mut envelope.fields {
        field.evidence_urls.sort();
        field.evidence_urls.dedup();
    }
    if let Some(classification) = &mut envelope.classification {
        classification.evidence_urls.sort();
        classification.evidence_urls.dedup();
    }
    if envelope.schema_id != RESOURCE_FACT_RESEARCH_V4_SCHEMA_ID
        || envelope.schema_version != RESOURCE_FACT_RESEARCH_V4_SCHEMA_VERSION
    {
        return Err(diagnostic(
            ResourceFactResearchValidationKind::InvalidSchema,
            "response",
        ));
    }
    if envelope.item_id != expected_item_id {
        return Err(diagnostic(
            ResourceFactResearchValidationKind::ItemMismatch,
            "item_id",
        ));
    }
    if envelope
        .fields
        .iter()
        .map(|field| field.field_id.as_str())
        .ne(expected_field_ids.iter().map(String::as_str))
    {
        return Err(diagnostic(
            ResourceFactResearchValidationKind::FieldMismatch,
            "fields",
        ));
    }
    if envelope.classification.is_some() != expects_classification {
        return Err(diagnostic(
            ResourceFactResearchValidationKind::ClassificationMismatch,
            "classification",
        ));
    }
    let research_requirement_satisfied = true;
    let allowed_urls = envelope
        .fields
        .iter()
        .flat_map(|field| field.evidence_urls.iter())
        .chain(
            envelope
                .classification
                .iter()
                .flat_map(|classification| classification.evidence_urls.iter()),
        )
        .filter(|url| valid_http_url(url))
        .cloned()
        .collect::<BTreeSet<_>>();
    let contracts = start
        .field_contracts
        .iter()
        .map(|field| (field.field_id.as_str(), field))
        .collect::<BTreeMap<_, _>>();
    let mut accepted_fields = Vec::with_capacity(envelope.fields.len());
    let mut invalid_field_ids = Vec::new();
    let mut value_paths = Vec::new();
    let mut evidence_paths = Vec::new();
    for (index, field) in envelope.fields.iter().enumerate() {
        let Some(contract) = contracts.get(field.field_id.as_str()) else {
            return Err(diagnostic(
                ResourceFactResearchValidationKind::FieldMismatch,
                format!("fields[{index}].field_id"),
            ));
        };
        let mut field_value_paths = Vec::new();
        let mut field_evidence_paths = Vec::new();
        validate_research_field(
            field,
            contract,
            &allowed_urls,
            research_requirement_satisfied,
            format!("fields[{index}]"),
            &mut field_value_paths,
            &mut field_evidence_paths,
        );
        if field_value_paths.is_empty() && field_evidence_paths.is_empty() {
            accepted_fields.push(field.clone());
        } else {
            invalid_field_ids.push(field.field_id.clone());
            for path in field_value_paths {
                push_diagnostic_path(&mut value_paths, path);
            }
            for path in field_evidence_paths {
                push_diagnostic_path(&mut evidence_paths, path);
            }
        }
    }
    let mut accepted_classification = envelope.classification;
    let mut classification_diagnostic = None;
    if let Some(classification) = &accepted_classification {
        if let Err(current) = validate_research_classification(
            classification,
            &start.classification_options,
            &allowed_urls,
        ) {
            accepted_classification = None;
            classification_diagnostic = Some(current);
        }
    }
    let diagnostic =
        partial_validation_diagnostic(value_paths, evidence_paths, classification_diagnostic);
    Ok(ResourceFactResearchParsedOutput {
        fields: accepted_fields,
        invalid_field_ids,
        classification: accepted_classification,
        diagnostic,
    })
}

fn partial_validation_diagnostic(
    value_paths: Vec<String>,
    evidence_paths: Vec<String>,
    classification: Option<ResourceFactResearchValidationDiagnostic>,
) -> Option<ResourceFactResearchValidationDiagnostic> {
    let kind = if !evidence_paths.is_empty() {
        ResourceFactResearchValidationKind::EvidenceMismatch
    } else if !value_paths.is_empty() {
        ResourceFactResearchValidationKind::ValueMismatch
    } else {
        classification.as_ref()?.kind
    };
    let mut field_paths = Vec::new();
    for path in evidence_paths.into_iter().chain(value_paths) {
        push_diagnostic_path(&mut field_paths, path);
    }
    if let Some(classification) = classification {
        for path in classification.field_paths {
            push_diagnostic_path(&mut field_paths, path);
        }
    }
    Some(ResourceFactResearchValidationDiagnostic {
        kind,
        field_paths,
        workbench_error_code: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn validate_research_field(
    value: &ResourceIndexFieldValue,
    contract: &ResourceFactFieldContract,
    allowed_urls: &BTreeSet<String>,
    research_requirement_satisfied: bool,
    base: String,
    value_paths: &mut Vec<String>,
    evidence_paths: &mut Vec<String>,
) {
    if value.validate().is_err()
        || value.field_id != contract.field_id
        || value
            .evidence_urls
            .iter()
            .any(|url| !allowed_urls.contains(url.as_str()))
    {
        push_diagnostic_path(evidence_paths, format!("{base}.evidence_urls"));
    }
    match value.status {
        ResourceIndexFieldValueStatus::Known => {
            let valid_count = value.values.len() >= usize::from(contract.minimum_values)
                && value.values.len() <= usize::from(contract.maximum_values)
                && (contract.cardinality != ResourceIndexPipelineFieldCardinality::Single
                    || value.values.len() == 1);
            let mut unique = BTreeSet::new();
            if !valid_count
                || value.values.iter().any(|candidate| {
                    !field_type_matches(candidate, contract.value_type)
                        || !contract.options.is_empty()
                            && candidate.as_str().is_none_or(|text| {
                                !contract.options.iter().any(|option| option == text)
                            })
                        || !unique.insert(serde_json::to_string(candidate).unwrap_or_default())
                })
            {
                push_diagnostic_path(value_paths, format!("{base}.values"));
            }
        }
        ResourceIndexFieldValueStatus::NotAvailable => {
            if !resource_fact_field_allows_not_available(
                &contract.field_id,
                contract.unknown_policy,
            ) || !research_requirement_satisfied
            {
                push_diagnostic_path(value_paths, format!("{base}.status"));
            }
        }
        ResourceIndexFieldValueStatus::Unknown => {
            if contract.unknown_policy == ResourceIndexPipelineUnknownPolicy::Forbidden {
                push_diagnostic_path(value_paths, format!("{base}.status"));
            }
        }
        ResourceIndexFieldValueStatus::Conflict
        | ResourceIndexFieldValueStatus::NeedsConfirmation => {
            if contract.unknown_policy == ResourceIndexPipelineUnknownPolicy::Forbidden {
                push_diagnostic_path(value_paths, format!("{base}.status"));
            }
        }
    }
}

fn validate_research_classification(
    value: &ResourceFactResearchClassificationWire,
    options: &[ResourceFactClassificationOption],
    allowed_urls: &BTreeSet<String>,
) -> Result<(), ResourceFactResearchValidationDiagnostic> {
    if value.rationale.trim().is_empty()
        || value.rationale.len() > 2_048
        || value
            .evidence_urls
            .iter()
            .any(|url| !allowed_urls.contains(url.as_str()))
    {
        return Err(diagnostic(
            ResourceFactResearchValidationKind::ClassificationMismatch,
            "classification",
        ));
    }
    match value.status {
        ResourceIndexFieldValueStatus::Known => {
            let allowed = options
                .iter()
                .map(|option| option.classification_id.as_str())
                .collect::<BTreeSet<_>>();
            if value
                .classification_id
                .as_deref()
                .is_none_or(|id| !allowed.contains(id))
                || value
                    .confidence_basis_points
                    .is_none_or(|confidence| !(5_000..=10_000).contains(&confidence))
            {
                return Err(diagnostic(
                    ResourceFactResearchValidationKind::ClassificationMismatch,
                    "classification",
                ));
            }
        }
        ResourceIndexFieldValueStatus::NotAvailable => {
            return Err(diagnostic(
                ResourceFactResearchValidationKind::ClassificationMismatch,
                "classification.status",
            ));
        }
        ResourceIndexFieldValueStatus::Unknown
        | ResourceIndexFieldValueStatus::Conflict
        | ResourceIndexFieldValueStatus::NeedsConfirmation => {
            if value.classification_id.is_some() || value.confidence_basis_points.is_some() {
                return Err(diagnostic(
                    ResourceFactResearchValidationKind::ClassificationMismatch,
                    "classification",
                ));
            }
        }
    }
    Ok(())
}

fn merge_research_result(
    item: &mut ResourceFactResearchItemCheckpoint,
    result: ResourceFactResearchParsedOutput,
    contracts: &[ResourceFactFieldContract],
    group: ResourceFactResearchFieldGroup,
    group_attempt: u8,
    research_requirement_satisfied: bool,
) {
    let previous_qualified_research = item
        .attempts
        .iter()
        .any(|attempt| attempt.field_group == group && attempt.research_requirement_satisfied);
    let accept_not_available = group_attempt == RESOURCE_FACT_RESEARCH_V4_ATTEMPTS_PER_FIELD_GROUP
        && previous_qualified_research
        && research_requirement_satisfied;
    let requested_field_ids = result
        .fields
        .iter()
        .map(|field| field.field_id.clone())
        .chain(result.invalid_field_ids.iter().cloned())
        .collect::<BTreeSet<_>>();
    item.last_unresolved_fields
        .retain(|field| !requested_field_ids.contains(&field.field_id));
    let mut resolved_field_ids = BTreeSet::new();
    for field in result.fields {
        if field.status == ResourceIndexFieldValueStatus::Known
            || field.status == ResourceIndexFieldValueStatus::NotAvailable && accept_not_available
        {
            resolved_field_ids.insert(field.field_id.clone());
            item.verified_fields.push(field);
        } else {
            item.last_unresolved_fields.push(field);
        }
    }
    item.last_unresolved_fields
        .extend(
            result
                .invalid_field_ids
                .into_iter()
                .map(|field_id| ResourceIndexFieldValue {
                    field_id,
                    status: ResourceIndexFieldValueStatus::Unknown,
                    values: Vec::new(),
                    evidence_urls: Vec::new(),
                }),
        );
    item.pending_field_ids
        .retain(|field_id| !resolved_field_ids.contains(field_id));
    item.verified_fields
        .sort_by_key(|field| contract_order(contracts, &field.field_id));
    item.verified_fields
        .dedup_by(|left, right| left.field_id == right.field_id);
    item.last_unresolved_fields
        .sort_by_key(|field| contract_order(contracts, &field.field_id));
    if let Some(classification) = result.classification {
        if classification.status == ResourceIndexFieldValueStatus::Known {
            item.classification = Some(classification);
            item.last_unresolved_classification = None;
        } else {
            item.last_unresolved_classification = Some(classification);
        }
    }
}

fn finalize_field_group_after_attempt(
    item: &mut ResourceFactResearchItemCheckpoint,
    contracts: &[ResourceFactFieldContract],
    group: ResourceFactResearchFieldGroup,
    group_attempt: u8,
    completed_at_unix_ms: u64,
) {
    if group_attempt >= RESOURCE_FACT_RESEARCH_V4_ATTEMPTS_PER_FIELD_GROUP {
        let unresolved = item
            .last_unresolved_fields
            .iter()
            .map(|field| (field.field_id.as_str(), field))
            .collect::<BTreeMap<_, _>>();
        let mut retained_pending = Vec::with_capacity(item.pending_field_ids.len());
        for field_id in item.pending_field_ids.drain(..) {
            if field_group(&field_id) != group {
                retained_pending.push(field_id);
                continue;
            }
            let mut review_value = unresolved
                .get(field_id.as_str())
                .map(|field| (*field).clone())
                .unwrap_or(ResourceIndexFieldValue {
                    field_id,
                    status: ResourceIndexFieldValueStatus::Unknown,
                    values: Vec::new(),
                    evidence_urls: Vec::new(),
                });
            if review_value.status == ResourceIndexFieldValueStatus::NotAvailable {
                review_value.status = ResourceIndexFieldValueStatus::Unknown;
                review_value.values.clear();
                review_value.evidence_urls.clear();
            }
            item.verified_fields.push(review_value);
        }
        item.pending_field_ids = retained_pending;
        item.last_unresolved_fields
            .retain(|field| field_group(&field.field_id) != group);
        if group == ResourceFactResearchFieldGroup::Identity && item.classification.is_none() {
            item.classification = Some(
                item.last_unresolved_classification.take().unwrap_or(
                    ResourceFactResearchClassificationWire {
                        status: ResourceIndexFieldValueStatus::Unknown,
                        classification_id: None,
                        confidence_basis_points: None,
                        rationale:
                            "Automatic research did not produce a valid final classification."
                                .to_owned(),
                        evidence_urls: Vec::new(),
                    },
                ),
            );
        }
        item.verified_fields
            .sort_by_key(|field| contract_order(contracts, &field.field_id));
        item.verified_fields
            .dedup_by(|left, right| left.field_id == right.field_id);
    }
    if item.pending_field_ids.is_empty() && item.classification.is_some() {
        item.completed_at_unix_ms = Some(completed_at_unix_ms);
    }
}

fn freeze_unresolved_for_review(
    item: &mut ResourceFactResearchItemCheckpoint,
    contracts: &[ResourceFactFieldContract],
) {
    let unresolved = item
        .last_unresolved_fields
        .iter()
        .map(|field| (field.field_id.as_str(), field))
        .collect::<BTreeMap<_, _>>();
    for field_id in item.pending_field_ids.drain(..) {
        let mut review_value = unresolved
            .get(field_id.as_str())
            .map(|field| (*field).clone())
            .unwrap_or(ResourceIndexFieldValue {
                field_id,
                status: ResourceIndexFieldValueStatus::Unknown,
                values: Vec::new(),
                evidence_urls: Vec::new(),
            });
        if review_value.status == ResourceIndexFieldValueStatus::NotAvailable {
            review_value.status = ResourceIndexFieldValueStatus::Unknown;
            review_value.values.clear();
            review_value.evidence_urls.clear();
        }
        item.verified_fields.push(review_value);
    }
    item.verified_fields
        .sort_by_key(|field| contract_order(contracts, &field.field_id));
    item.verified_fields
        .dedup_by(|left, right| left.field_id == right.field_id);
    item.last_unresolved_fields.clear();
    if item.classification.is_none() {
        item.classification = Some(item.last_unresolved_classification.take().unwrap_or(
            ResourceFactResearchClassificationWire {
                status: ResourceIndexFieldValueStatus::Unknown,
                classification_id: None,
                confidence_basis_points: None,
                rationale:
                    "Automatic research did not produce a valid final classification.".to_owned(),
                evidence_urls: Vec::new(),
            },
        ));
    }
}

fn assemble_stage_facts(
    start: &ResourceFactResearchV4Start,
    items: &[ResourceFactResearchItemCheckpoint],
) -> Result<ResourceFactStageAssembly, ResourceFactResearchV4Error> {
    let recorded_at_unix_ms = items
        .iter()
        .filter_map(|item| item.completed_at_unix_ms)
        .max()
        .ok_or_else(checkpoint_error)?;
    let model_ref = format!(
        "{}/{}/{}",
        start.route.channel_id, start.route.model_id, start.route.definition_fingerprint
    );
    let script_provenance = ResourceIndexFactProvenance {
        kind: ResourceIndexFactProvenanceKind::Script,
        producer_id: "yichen.resource.fact_research_v4.script".to_owned(),
        run_id: None,
        model_ref: None,
        source_urls: Vec::new(),
        recorded_at_unix_ms,
    };
    let mut script_values = vec![ResourceIndexScriptFactValue {
        item_id: None,
        value: ResourceIndexFieldValue {
            field_id: PACKAGE_SCRIPT_FIELD_ID.to_owned(),
            status: ResourceIndexFieldValueStatus::Known,
            values: vec![
                serde_json::to_value(&start.mechanical_input.package_script_facts)
                    .map_err(|_| checkpoint_error())?,
            ],
            evidence_urls: Vec::new(),
        },
        provenance: script_provenance.clone(),
    }];
    for mechanical_item in &start.mechanical_input.items {
        script_values.extend([
            ResourceIndexScriptFactValue {
                item_id: Some(mechanical_item.item_id.clone()),
                value: ResourceIndexFieldValue {
                    field_id: ITEM_SCRIPT_FIELD_ID.to_owned(),
                    status: ResourceIndexFieldValueStatus::Known,
                    values: vec![
                        serde_json::to_value(&mechanical_item.script_facts)
                            .map_err(|_| checkpoint_error())?,
                    ],
                    evidence_urls: Vec::new(),
                },
                provenance: script_provenance.clone(),
            },
            ResourceIndexScriptFactValue {
                item_id: Some(mechanical_item.item_id.clone()),
                value: ResourceIndexFieldValue {
                    field_id: ITEM_SOURCE_NAMES_SCRIPT_FIELD_ID.to_owned(),
                    status: ResourceIndexFieldValueStatus::Known,
                    values: mechanical_item
                        .candidate_names
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                    evidence_urls: Vec::new(),
                },
                provenance: script_provenance.clone(),
            },
        ]);
    }
    script_values.sort_by(|left, right| {
        (&left.item_id, &left.value.field_id).cmp(&(&right.item_id, &right.value.field_id))
    });
    let mut required_facts = Vec::new();
    let mut generated_values = Vec::new();
    let mut classifications = Vec::new();
    for item in items {
        for value in &item.verified_fields {
            required_facts.push(ResourceIndexFactKey {
                item_id: Some(item.item_id.clone()),
                field_id: value.field_id.clone(),
            });
            generated_values.push(ResourceIndexGeneratedFactValue {
                item_id: Some(item.item_id.clone()),
                value: value.clone(),
                provenance: ResourceIndexFactProvenance {
                    kind: ResourceIndexFactProvenanceKind::ModelGenerated,
                    producer_id: "yichen.resource.fact_research_v4.model".to_owned(),
                    run_id: Some(start.run_id.clone()),
                    model_ref: Some(model_ref.clone()),
                    source_urls: value.evidence_urls.clone(),
                    recorded_at_unix_ms,
                },
            });
        }
        let classification = item.classification.as_ref().ok_or_else(checkpoint_error)?;
        classifications.push(ResourceIndexClassificationFact {
            item_id: item.item_id.clone(),
            generated: ResourceIndexClassificationValue {
                status: classification.status,
                classification_id: classification.classification_id.clone(),
                confidence_basis_points: classification.confidence_basis_points,
                rationale: Some(classification.rationale.clone()),
                provenance: ResourceIndexFactProvenance {
                    kind: ResourceIndexFactProvenanceKind::ModelGenerated,
                    producer_id: "yichen.resource.fact_research_v4.classifier".to_owned(),
                    run_id: Some(start.run_id.clone()),
                    model_ref: Some(model_ref.clone()),
                    source_urls: classification.evidence_urls.clone(),
                    recorded_at_unix_ms,
                },
            },
            human_override: None,
        });
    }
    required_facts.sort();
    generated_values.sort_by(|left, right| {
        (&left.item_id, &left.value.field_id).cmp(&(&right.item_id, &right.value.field_id))
    });
    for value in &generated_values {
        value
            .value
            .validate()
            .and_then(|_| value.provenance.validate())
            .map_err(|_| checkpoint_error())?;
    }
    for classification in &classifications {
        classification.validate().map_err(|_| checkpoint_error())?;
    }
    Ok(ResourceFactStageAssembly {
        item_ids: items.iter().map(|item| item.item_id.clone()).collect(),
        required_facts,
        script_values,
        generated_values,
        classifications,
    })
}

fn response_contract(
    item_id: &str,
    field_ids: &[String],
    expects_classification: bool,
    previous_diagnostic: Option<&ResourceFactResearchValidationDiagnostic>,
) -> Value {
    let field_skeleton = field_ids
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
    let classification_skeleton = if expects_classification {
        json!({
            "status": "unknown",
            "classification_id": null,
            "confidence_basis_points": null,
            "rationale": "State briefly why classification is unresolved.",
            "evidence_urls": [],
        })
    } else {
        Value::Null
    };
    let exact_output_skeleton = serde_json::to_string(&ResourceFactResearchExactOutputSkeleton {
        schema_id: RESOURCE_FACT_RESEARCH_V4_SCHEMA_ID,
        schema_version: RESOURCE_FACT_RESEARCH_V4_SCHEMA_VERSION,
        item_id,
        classification: classification_skeleton,
        fields: field_skeleton,
    })
    .expect("the fixed JSON output skeleton is serializable");
    let repair_instruction = previous_diagnostic.and_then(|diagnostic| {
        (diagnostic.kind == ResourceFactResearchValidationKind::InvalidJson).then_some(
            "The previous final answer was invalid JSON. Do not copy its old layout. Copy \
             FINAL_OUTPUT_TEMPLATE, replace only values, and make the final two non-whitespace \
             characters ]}.",
        )
    });
    json!({
        "required_top_level_keys": [
            "schema_id",
            "schema_version",
            "item_id",
            "classification",
            "fields",
        ],
        "fixed_values": {
            "schema_id": RESOURCE_FACT_RESEARCH_V4_SCHEMA_ID,
            "schema_version": RESOURCE_FACT_RESEARCH_V4_SCHEMA_VERSION,
            "item_id": item_id,
        },
        "fields": {
            "record_count": field_ids.len(),
            "field_ids_in_exact_order": field_ids,
            "required_record_keys": ["field_id", "status", "values", "evidence_urls"],
            "status_values": ["known", "not_available", "unknown", "conflict", "needs_confirmation"],
            "known_without_external_source": {
                "evidence_urls": [],
                "meaning": "LLM model knowledge with no external citation; use only when highly confident",
            },
        },
        "classification": if expects_classification {
            json!({
                "required": true,
                "required_keys": [
                    "status",
                    "classification_id",
                    "confidence_basis_points",
                    "rationale",
                    "evidence_urls",
                ],
                "status_values": ["known", "unknown", "conflict", "needs_confirmation"],
                "confidence_rule": "For known use an integer from 5000 through 10000. Example: 9500 means 95 percent; 95 is invalid. For unresolved status use null.",
                "known_without_external_source": {
                    "evidence_urls": [],
                    "meaning": "LLM model knowledge with no external citation; use only when highly confident. The host labels this provenance, so no fixed phrase is required in rationale.",
                },
            })
        } else {
            json!({"required": false, "exact_value": null})
        },
        "exact_output_skeleton": exact_output_skeleton,
        "critical_shape_rules": [
            "Copy FINAL_OUTPUT_TEMPLATE and replace only its values.",
            "Keep classification before fields; fields is the final top-level key.",
            "Return every requested field once in the shown order.",
            "Return raw JSON only and end with ]}.",
        ],
        "research_requirement": "Resolve the requested fields accurately and return only the final business content. Do not report or emit search/tool execution details.",
        "repair_instruction": repair_instruction,
        "output": "The final business answer must contain this one JSON object only. Do not place a query plan, tool call, search summary, Markdown, or prose in the final business answer.",
    })
}

fn field_template<'a>(
    catalog: &'a ResourceIndexPromptCatalog,
    field_id: &str,
) -> Result<&'a yichen_contracts::ResourceIndexPromptTemplate, ResourceFactResearchV4Error> {
    let prompt_id = match field_id {
        "fact.edition_identifiers" => "fact.edition_labels",
        field_id if field_id.starts_with("custom.") => "fact.custom",
        field_id => field_id,
    };
    catalog.template(prompt_id).ok_or_else(prompt_catalog_error)
}

fn field_applies_to_item(field: &ResourceFactFieldContract) -> bool {
    matches!(
        field.scope,
        ResourceFactFieldScope::Item | ResourceFactFieldScope::PackageAndItem
    )
}

fn field_group(field_id: &str) -> ResourceFactResearchFieldGroup {
    match field_id {
        "fact.origin_regions"
        | "fact.official_original_names"
        | "fact.resource_type"
        | "fact.creators" => ResourceFactResearchFieldGroup::Identity,
        "fact.translated_names" | "fact.aliases" | "fact.series" => {
            ResourceFactResearchFieldGroup::NamesAndRelations
        }
        _ => ResourceFactResearchFieldGroup::VersionAndContent,
    }
}

fn field_group_number(group: ResourceFactResearchFieldGroup) -> u8 {
    match group {
        ResourceFactResearchFieldGroup::Identity => 1,
        ResourceFactResearchFieldGroup::NamesAndRelations => 2,
        ResourceFactResearchFieldGroup::VersionAndContent => 3,
    }
}

fn field_group_label(group: ResourceFactResearchFieldGroup) -> &'static str {
    match group {
        ResourceFactResearchFieldGroup::Identity => "identity",
        ResourceFactResearchFieldGroup::NamesAndRelations => "names_and_relations",
        ResourceFactResearchFieldGroup::VersionAndContent => "version_and_content",
    }
}

fn current_field_group(
    item: &ResourceFactResearchItemCheckpoint,
) -> Option<ResourceFactResearchFieldGroup> {
    if item.classification.is_none()
        || item
            .pending_field_ids
            .iter()
            .any(|field_id| field_group(field_id) == ResourceFactResearchFieldGroup::Identity)
    {
        return Some(ResourceFactResearchFieldGroup::Identity);
    }
    item.pending_field_ids
        .iter()
        .map(|field_id| field_group(field_id))
        .min()
}

fn field_group_attempt_count(
    item: &ResourceFactResearchItemCheckpoint,
    group: ResourceFactResearchFieldGroup,
) -> usize {
    item.attempts
        .iter()
        .filter(|attempt| attempt.field_group == group)
        .count()
}

fn requested_field_ids(
    item: &ResourceFactResearchItemCheckpoint,
    group: ResourceFactResearchFieldGroup,
) -> Vec<String> {
    item.pending_field_ids
        .iter()
        .filter(|field_id| field_group(field_id) == group)
        .cloned()
        .collect()
}

fn valid_attempt_sequence(
    start: &ResourceFactResearchV4Start,
    item: &ResourceFactResearchItemCheckpoint,
) -> bool {
    let mut previous_group_number = 0_u8;
    let mut attempts_by_group = [0_u8; RESOURCE_FACT_RESEARCH_V4_FIELD_GROUP_COUNT as usize];
    let mut terminal_failure_count = 0_usize;
    for (index, attempt) in item.attempts.iter().enumerate() {
        let Ok(business_step) = u8::try_from(index + 1) else {
            return false;
        };
        if attempt.job_id != workbench_job_id(&start.run_id, &item.item_id, business_step)
            || attempt.step_id != format!("fact-research-v4-step-{business_step}")
        {
            return false;
        }
        let group_number = field_group_number(attempt.field_group);
        if group_number < previous_group_number
            || group_number > previous_group_number.saturating_add(1)
            || index == 0 && group_number != 1
        {
            return false;
        }
        previous_group_number = group_number;
        let group_index = usize::from(group_number - 1);
        attempts_by_group[group_index] = attempts_by_group[group_index].saturating_add(1);
        if attempts_by_group[group_index] > RESOURCE_FACT_RESEARCH_V4_ATTEMPTS_PER_FIELD_GROUP
            || attempt.group_attempt != attempts_by_group[group_index]
            || attempt.requested_field_ids.windows(2).any(|pair| {
                contract_order(&start.field_contracts, &pair[0])
                    >= contract_order(&start.field_contracts, &pair[1])
            })
            || attempt.requested_field_ids.iter().any(|field_id| {
                start
                    .field_contracts
                    .iter()
                    .find(|contract| contract.field_id == *field_id)
                    .is_none_or(|contract| {
                        !field_applies_to_item(contract)
                            || field_group(field_id) != attempt.field_group
                    })
            })
        {
            return false;
        }
        if attempt.group_attempt == 1 {
            let expected = start
                .field_contracts
                .iter()
                .filter(|field| {
                    field_applies_to_item(field)
                        && field_group(&field.field_id) == attempt.field_group
                })
                .map(|field| field.field_id.as_str());
            if attempt
                .requested_field_ids
                .iter()
                .map(String::as_str)
                .ne(expected)
            {
                return false;
            }
        }
        let workbench_failed = attempt.diagnostic.as_ref().is_some_and(|diagnostic| {
            diagnostic.kind == ResourceFactResearchValidationKind::WorkbenchFailure
        });
        if attempt.search_mode.is_some()
            || attempt.research_requirement_satisfied == workbench_failed
        {
            return false;
        }
        if workbench_failed {
            terminal_failure_count += 1;
            if attempt.research_requirement_satisfied
                || terminal_failure_count
                    > RESOURCE_FACT_RESEARCH_V4_MAX_TERMINAL_WORKBENCH_FAILURES
                || terminal_failure_count
                    == RESOURCE_FACT_RESEARCH_V4_MAX_TERMINAL_WORKBENCH_FAILURES
                    && index + 1 != item.attempts.len()
            {
                return false;
            }
        }
    }
    if terminal_failure_count == RESOURCE_FACT_RESEARCH_V4_MAX_TERMINAL_WORKBENCH_FAILURES
        && item.completed_at_unix_ms.is_none()
    {
        return false;
    }
    if item
        .attempts
        .iter()
        .any(|attempt| attempt.field_group != ResourceFactResearchFieldGroup::Identity)
        && item.classification.is_none()
    {
        return false;
    }
    true
}

fn group_has_two_qualified_research_attempts(
    item: &ResourceFactResearchItemCheckpoint,
    group: ResourceFactResearchFieldGroup,
) -> bool {
    let attempts = item
        .attempts
        .iter()
        .filter(|attempt| attempt.field_group == group)
        .collect::<Vec<_>>();
    attempts.len() == usize::from(RESOURCE_FACT_RESEARCH_V4_ATTEMPTS_PER_FIELD_GROUP)
        && attempts
            .iter()
            .all(|attempt| attempt.research_requirement_satisfied)
}

fn item_fields_form_complete_partition(
    item: &ResourceFactResearchItemCheckpoint,
    applicable_field_ids: &[String],
) -> bool {
    let mut observed = BTreeSet::new();
    if item
        .pending_field_ids
        .iter()
        .chain(item.verified_fields.iter().map(|field| &field.field_id))
        .any(|field_id| !observed.insert(field_id.as_str()))
    {
        return false;
    }
    observed
        == applicable_field_ids
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
}

fn last_unresolved_fields_are_pending(item: &ResourceFactResearchItemCheckpoint) -> bool {
    let pending = item
        .pending_field_ids
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let mut observed = BTreeSet::new();
    item.last_unresolved_fields.iter().all(|field| {
        field.validate().is_ok()
            && field.status != ResourceIndexFieldValueStatus::Known
            && pending.contains(field.field_id.as_str())
            && observed.insert(field.field_id.as_str())
    })
}

fn field_order(checkpoint: &ResourceFactResearchV4Checkpoint, field_id: &str) -> usize {
    contract_order(&checkpoint.start.field_contracts, field_id)
}

fn contract_order(contracts: &[ResourceFactFieldContract], field_id: &str) -> usize {
    contracts
        .iter()
        .position(|field| field.field_id == field_id)
        .unwrap_or(usize::MAX)
}

fn prompt_source(
    template: &yichen_contracts::ResourceIndexPromptTemplate,
) -> ResourceFactResearchPromptSource {
    ResourceFactResearchPromptSource {
        prompt_id: template.prompt_id.clone(),
        prompt_version: template.version,
        template_sha256: template.content_sha256.clone(),
    }
}

fn research_session_id(run_id: &str, item_id: &str) -> String {
    let digest = Sha256::digest(format!("{run_id}\0{item_id}").as_bytes());
    format!("resource-fact-v4-context-{:x}", digest)
}

fn workbench_job_id(run_id: &str, item_id: &str, business_step: u8) -> String {
    let digest =
        Sha256::digest(format!("{run_id}\0{item_id}\0business-step-{business_step}").as_bytes());
    format!("resource-fact-v4-job-{:x}", digest)
}

fn field_type_matches(value: &Value, value_type: ResourceIndexPipelineFieldValueType) -> bool {
    match value_type {
        ResourceIndexPipelineFieldValueType::Text => value
            .as_str()
            .is_some_and(|text| !text.trim().is_empty() && text.len() <= 4_096),
        ResourceIndexPipelineFieldValueType::LongText => value
            .as_str()
            .is_some_and(|text| !text.trim().is_empty() && text.len() <= 65_536),
        ResourceIndexPipelineFieldValueType::Date => value.as_str().is_some_and(valid_iso_date),
        ResourceIndexPipelineFieldValueType::Integer => value.as_i64().is_some(),
        ResourceIndexPipelineFieldValueType::Decimal => value.as_f64().is_some_and(f64::is_finite),
        ResourceIndexPipelineFieldValueType::Boolean => value.is_boolean(),
        ResourceIndexPipelineFieldValueType::Url => value.as_str().is_some_and(valid_http_url),
        ResourceIndexPipelineFieldValueType::JsonObject => value.is_object(),
    }
}

fn valid_iso_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let parse = |range: std::ops::Range<usize>| {
        bytes[range].iter().try_fold(0_u32, |value, byte| {
            byte.is_ascii_digit()
                .then_some(value * 10 + u32::from(*byte - b'0'))
        })
    };
    let (Some(year), Some(month), Some(day)) = (parse(0..4), parse(5..7), parse(8..10)) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}

fn valid_http_url(value: &str) -> bool {
    value.trim() == value
        && value.len() <= 4_096
        && !value.chars().any(char::is_whitespace)
        && value
            .strip_prefix("https://")
            .or_else(|| value.strip_prefix("http://"))
            .is_some_and(|rest| {
                let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
                !authority.is_empty() && !authority.contains('@')
            })
}

fn validate_request_transport(
    request: &LlmToolboxSubmitRequest,
) -> Result<(), ResourceFactResearchV4Error> {
    if resource_fact_submit_transport_size(request)
        > RESOURCE_FACT_STAGE_TRANSPORT_REQUEST_MAX_BYTES
    {
        return Err(runtime_error(
            ResourceFactResearchV4ErrorKind::RequestTooLarge,
            "resource.fact_research_v4_request_too_large",
        ));
    }
    Ok(())
}

fn value_sha256(value: &Value) -> Result<String, ResourceFactResearchV4Error> {
    let bytes = serde_json::to_vec(value).map_err(|_| checkpoint_error())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn submit_request_sha256(
    request: &LlmToolboxSubmitRequest,
) -> Result<String, ResourceFactResearchV4Error> {
    value_sha256(&serde_json::to_value(request).map_err(|_| checkpoint_error())?)
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_workbench_error_code(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_validation_diagnostic(value: &ResourceFactResearchValidationDiagnostic) -> bool {
    if value.field_paths.len() > RESOURCE_FACT_RESEARCH_V4_MAX_DIAGNOSTIC_PATHS
        || value
            .field_paths
            .iter()
            .any(|path| path.is_empty() || path.len() > 512)
    {
        return false;
    }
    match value.kind {
        ResourceFactResearchValidationKind::WorkbenchFailure => {
            value.field_paths.is_empty()
                && value
                    .workbench_error_code
                    .as_deref()
                    .is_some_and(valid_workbench_error_code)
        }
        _ => value.workbench_error_code.is_none(),
    }
}

fn completed_unit_sha256(
    unit: &ResourceFactResearchCompletedUnit,
) -> Result<String, ResourceFactResearchV4Error> {
    let bytes = serde_json::to_vec(unit).map_err(|_| checkpoint_error())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn push_diagnostic_path(paths: &mut Vec<String>, path: String) {
    if paths.len() < RESOURCE_FACT_RESEARCH_V4_MAX_DIAGNOSTIC_PATHS {
        paths.push(path);
    }
}

fn diagnostic(
    kind: ResourceFactResearchValidationKind,
    path: impl Into<String>,
) -> ResourceFactResearchValidationDiagnostic {
    ResourceFactResearchValidationDiagnostic {
        kind,
        field_paths: vec![path.into()],
        workbench_error_code: None,
    }
}

fn start_error() -> ResourceFactResearchV4Error {
    runtime_error(
        ResourceFactResearchV4ErrorKind::InvalidStart,
        "resource.fact_research_v4_start_invalid",
    )
}

fn prompt_catalog_error() -> ResourceFactResearchV4Error {
    runtime_error(
        ResourceFactResearchV4ErrorKind::PromptCatalogUnsupported,
        "resource.fact_research_v4_prompt_catalog_unsupported",
    )
}

fn checkpoint_error() -> ResourceFactResearchV4Error {
    runtime_error(
        ResourceFactResearchV4ErrorKind::InvalidCheckpoint,
        RESOURCE_FACT_RESEARCH_CHECKPOINT_INVALID_CODE,
    )
}

fn obsolete_engine_error() -> ResourceFactResearchV4Error {
    runtime_error(
        ResourceFactResearchV4ErrorKind::ObsoleteEngine,
        RESOURCE_FACT_RESEARCH_ENGINE_OBSOLETE_CODE,
    )
}

fn invocation_request_error() -> ResourceFactResearchV4Error {
    runtime_error(
        ResourceFactResearchV4ErrorKind::UnexpectedStep,
        "resource.fact_research_v4_invocation_request_mismatch",
    )
}

fn runtime_error(
    kind: ResourceFactResearchV4ErrorKind,
    code: &'static str,
) -> ResourceFactResearchV4Error {
    ResourceFactResearchV4Error {
        kind,
        code,
        diagnostic: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        ResourceBoundaryKind, ResourceIndexPromptParameters, ResourceIndexPromptTemplateEdit,
        ResourceManagerFactCompleteness, ResourceManagerItemScriptFacts,
        ResourceManagerPackageScriptFacts, ResourceManagerSourceRef,
        apply_resource_index_prompt_edits, default_resource_index_prompt_catalog,
        previous_resource_index_prompt_catalog,
    };

    const SOURCE_URL: &str = "https://example.test/cpu-z";
    const SOURCE_ID: &str = "src-1111111111111111";

    fn mechanical_input() -> ResourceFactMechanicalInput {
        ResourceFactMechanicalInput {
            package_candidate_names: vec!["CPU-Z".to_owned()],
            package_script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: Some(100),
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(1_024),
                observed_at_unix_ms: 100,
                extractor_id: "yichen.resource.metadata".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            package_reference_context: Vec::new(),
            items: vec![crate::fact_stage::ResourceFactMechanicalItemInput {
                item_id: "item-cpuz".to_owned(),
                candidate_names: vec!["CPU-Z 2.16".to_owned()],
                item_instruction: "Prefer the exact desktop utility, not an unrelated homonym."
                    .to_owned(),
                direct_child_name_sample: Vec::new(),
                direct_child_total_count: None,
                source_refs: vec![ResourceManagerSourceRef {
                    relative_ref: "cpuz.exe".to_owned(),
                    role: "primary".to_owned(),
                }],
                script_facts: ResourceManagerItemScriptFacts {
                    total_size_bytes: 1_024,
                    modified_at_unix_ms: Some(100),
                    inspected_at_unix_ms: 100,
                    detected_formats: vec!["exe".to_owned()],
                    facets: Vec::new(),
                    completeness: ResourceManagerFactCompleteness::Complete,
                    lightweight_technical: None,
                },
            }],
        }
    }

    fn classifications() -> Vec<ResourceFactClassificationOption> {
        vec![ResourceFactClassificationOption {
            classification_id: "software".to_owned(),
            display_name: "Software".to_owned(),
            explanation: "Executable software, application, or utility.".to_owned(),
        }]
    }

    fn start() -> ResourceFactResearchV4Start {
        ResourceFactResearchV4Start {
            run_id: "resource-run-v4-test".to_owned(),
            source_fingerprint: "source-fingerprint-test".to_owned(),
            credential_revision: 1,
            fact_generation: 1,
            mechanical_input: mechanical_input(),
            field_contracts: crate::fact_stage::compile_resource_fact_field_contracts(&[])
                .expect("current fact contracts"),
            classification_options: classifications(),
            prompt_catalog: default_resource_index_prompt_catalog(),
            route: LlmToolboxRoute {
                channel_id: "ollama".to_owned(),
                model_id: "qwen3.5-9b-q8".to_owned(),
                definition_fingerprint: "a".repeat(64),
            },
            commit_unit: ResourceFactResearchCommitUnit {
                unit_id: "unit-cpuz".to_owned(),
                kind: ResourceFactResearchCommitUnitKind::StandaloneItem,
            },
            review_queue_gate: ResourceFactResearchReviewQueueGate {
                observed_revision: 1,
                pending_units: 0,
            },
        }
    }

    fn successful_source() -> Value {
        json!({
            "source_id": SOURCE_ID,
            "url": SOURCE_URL,
            "title": "CPU-Z 2.16 by CPUID and Franck Delattre",
            "snippet": "CPU-Z is a software utility from France. CPUZ belongs to the CPU-Z series. English. Released 2024-01-01.",
            "provider": "test",
        })
    }

    fn search_receipt(call_id: &str, status: &str) -> Value {
        match status {
            "succeeded" => json!({
                "call_id": call_id,
                "tool": "web_search",
                "status": "succeeded",
                "origin": "local_model_tool",
                "source_ids": [SOURCE_ID],
                "duration_ms": 12,
                "query": "model selected query",
                "result_count": 1,
            }),
            "no_results" => json!({
                "call_id": call_id,
                "tool": "web_search",
                "status": "no_results",
                "origin": "local_model_tool",
                "source_ids": [],
                "duration_ms": 9,
                "query": "model selected follow-up",
                "result_count": 0,
            }),
            "failed" => json!({
                "call_id": call_id,
                "tool": "web_search",
                "status": "failed",
                "origin": "local_model_tool",
                "source_ids": [],
                "duration_ms": 9,
                "query": "model selected follow-up",
                "error_code": "llm.web_search.upstream_unavailable",
            }),
            _ => unreachable!(),
        }
    }

    fn known_value(field_id: &str) -> Value {
        let value = match field_id {
            "fact.origin_regions" => json!("France"),
            "fact.official_original_names" => json!("CPU-Z"),
            "fact.translated_names" => json!("CPU-Z"),
            "fact.aliases" => json!("CPUZ"),
            "fact.resource_type" => json!("software utility"),
            "fact.creators" => json!("CPUID"),
            "fact.series" => json!("CPU-Z"),
            "fact.edition_identifiers" => json!("2.16"),
            "fact.release_date" => json!("2024-01-01"),
            "fact.languages" => json!("English"),
            _ => unreachable!(),
        };
        json!({
            "field_id": field_id,
            "status": "known",
            "values": [value],
            "evidence_urls": if field_id == "fact.edition_identifiers" {
                json!([])
            } else {
                json!([SOURCE_URL])
            },
        })
    }

    fn field_value(field_id: &str, not_available: &BTreeSet<&str>) -> Value {
        if not_available.contains(field_id) {
            json!({
                "field_id": field_id,
                "status": "not_available",
                "values": [],
                "evidence_urls": [],
            })
        } else {
            known_value(field_id)
        }
    }

    fn model_output(
        item_id: &str,
        field_ids: &[String],
        not_available: &BTreeSet<&str>,
        classification: bool,
        _sources: Vec<Value>,
        _receipts: Vec<Value>,
    ) -> Value {
        let response = json!({
            "schema_id": RESOURCE_FACT_RESEARCH_V4_SCHEMA_ID,
            "schema_version": RESOURCE_FACT_RESEARCH_V4_SCHEMA_VERSION,
            "item_id": item_id,
            "fields": field_ids
                .iter()
                .map(|field_id| field_value(field_id, not_available))
                .collect::<Vec<_>>(),
            "classification": if classification {
                json!({
                    "status": "known",
                    "classification_id": "software",
                    "confidence_basis_points": 9000,
                    "rationale": "The cited source identifies a software utility.",
                    "evidence_urls": [SOURCE_URL],
                })
            } else {
                Value::Null
            },
        });
        json!({
            "data": {
                "text": response.to_string(),
            },
            "artifacts": [],
            "usage": {},
        })
    }

    fn mark_field_needs_confirmation(output: &mut Value, field_id: &str) {
        let mut response: Value =
            serde_json::from_str(output["data"]["text"].as_str().expect("text")).expect("json");
        let field = response["fields"]
            .as_array_mut()
            .expect("fields")
            .iter_mut()
            .find(|field| field["field_id"] == field_id)
            .expect("field");
        field["status"] = json!("needs_confirmation");
        field["values"] = json!([]);
        field["evidence_urls"] = json!([]);
        output["data"]["text"] = Value::String(response.to_string());
    }

    fn submit_action(
        checkpoint: &ResourceFactResearchV4Checkpoint,
    ) -> (
        u64,
        String,
        LlmToolboxSubmitRequest,
        ResourceFactResearchPromptMetadata,
    ) {
        let Some(ResourceFactResearchV4Action::SubmitLlm {
            expected_state_revision,
            step_id,
            request,
            prompt,
            ..
        }) = checkpoint.next_action().expect("next action")
        else {
            panic!("expected submit");
        };
        (expected_state_revision, step_id, request, prompt)
    }

    fn active_requested_field_ids(checkpoint: &ResourceFactResearchV4Checkpoint) -> Vec<String> {
        let item = checkpoint
            .items
            .iter()
            .find(|item| item.completed_at_unix_ms.is_none())
            .expect("active item");
        let group = current_field_group(item).expect("active field group");
        requested_field_ids(item, group)
    }

    fn apply_current_known(
        checkpoint: &mut ResourceFactResearchV4Checkpoint,
        completed_at_unix_ms: u64,
        call_id: &str,
    ) -> (String, ResourceFactResearchApplyDisposition) {
        let field_ids = active_requested_field_ids(checkpoint);
        let (revision, step_id, request, prompt) = submit_action(checkpoint);
        let classification = prompt.field_group == ResourceFactResearchFieldGroup::Identity
            && checkpoint
                .items
                .iter()
                .find(|item| item.completed_at_unix_ms.is_none())
                .is_some_and(|item| item.classification.is_none());
        let output = model_output(
            checkpoint
                .items
                .iter()
                .find(|item| item.completed_at_unix_ms.is_none())
                .map(|item| item.item_id.as_str())
                .expect("active item"),
            &field_ids,
            &BTreeSet::new(),
            classification,
            vec![successful_source()],
            vec![search_receipt(call_id, "succeeded")],
        );
        let disposition = checkpoint
            .apply_workbench_output_for_job(
                revision,
                &request.job_id,
                &step_id,
                output,
                completed_at_unix_ms,
            )
            .expect("apply current known result");
        (request.job_id, disposition)
    }

    fn complete_active_item_with_known(
        checkpoint: &mut ResourceFactResearchV4Checkpoint,
        first_completed_at_unix_ms: u64,
        call_prefix: &str,
    ) -> Vec<String> {
        let active_item_id = checkpoint
            .items
            .iter()
            .find(|item| item.completed_at_unix_ms.is_none())
            .map(|item| item.item_id.clone())
            .expect("active item");
        let mut job_ids = Vec::new();
        for offset in 0..RESOURCE_FACT_RESEARCH_V4_MAX_BUSINESS_STEPS {
            if checkpoint
                .items
                .iter()
                .find(|item| item.item_id == active_item_id)
                .is_some_and(|item| item.completed_at_unix_ms.is_some())
            {
                break;
            }
            let (job_id, _) = apply_current_known(
                checkpoint,
                first_completed_at_unix_ms + u64::from(offset),
                &format!("{call_prefix}-{offset}"),
            );
            job_ids.push(job_id);
        }
        assert!(
            checkpoint
                .items
                .iter()
                .find(|item| item.item_id == active_item_id)
                .is_some_and(|item| item.completed_at_unix_ms.is_some()),
            "active item must complete within the bounded field groups"
        );
        job_ids
    }

    fn contains_forbidden_transport_key(value: &Value) -> bool {
        match value {
            Value::Object(object) => object.iter().any(|(key, value)| {
                matches!(
                    key.as_str(),
                    "query" | "queries" | "query_plan" | "tools" | "tool_choice"
                ) || contains_forbidden_transport_key(value)
            }),
            Value::Array(values) => values.iter().any(contains_forbidden_transport_key),
            _ => false,
        }
    }

    #[test]
    fn initial_action_is_one_complete_workbench_research_request() {
        let checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        let (_, _, request, prompt) = submit_action(&checkpoint);
        assert_eq!(request.required_capabilities, vec!["web_search"]);
        assert_eq!(
            request.parameters.pointer("/features/web_search"),
            Some(&Value::Bool(true))
        );
        assert_eq!(
            request.parameters.pointer("/features/thinking"),
            Some(&Value::Bool(false))
        );
        assert!(request.parameters.get("provider_options").is_none());
        assert!(request.parameters.get("timeout_ms").is_none());
        request
            .validate_external()
            .expect("resource request leaves scheduling to Workbench");
        assert_eq!(
            request.parameters.get("tool_budget"),
            Some(&json!(RESOURCE_FACT_RESEARCH_V4_TOOL_BUDGET))
        );
        assert_eq!(
            prompt.thinking_mode,
            ResourceIndexPromptThinkingMode::Disabled
        );
        assert!(request.parameters.get("continuation").is_none());
        assert_eq!(
            request
                .input
                .get("messages")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(2)
        );
        assert!(!contains_forbidden_transport_key(&request.input));
        let request_bytes = resource_fact_submit_transport_size(&request);
        assert!(request_bytes <= RESOURCE_FACT_STAGE_TRANSPORT_REQUEST_MAX_BYTES);
        assert!(
            request_bytes < 20 * 1_024,
            "compact initial request is {request_bytes} bytes"
        );
        assert_eq!(
            prompt.active_prompt.prompt_id,
            RESOURCE_INDEX_FACT_RESEARCH_PROMPT_ID
        );
        assert_eq!(prompt.field_prompts.len(), 3);
        let user = request.input["messages"][1]["content"]
            .as_str()
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .expect("user payload");
        assert_eq!(
            user["task_identity"]
                .as_object()
                .expect("task identity")
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "business_step",
                "current_item_id",
                "field_group",
                "field_group_number",
                "group_attempt",
                "task",
            ])
        );
        assert_eq!(
            user.pointer("/field_definition/field_units")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(3)
        );
        let first_field = &user["field_definition"]["field_units"][0];
        assert!(first_field.get("rule").is_some());
        assert!(first_field.get("explanation").is_none());
        assert!(
            first_field
                .get("filling_requirement")
                .and_then(Value::as_str)
                .is_some_and(|requirement| !requirement.trim().is_empty())
        );
        assert!(
            first_field
                .get("quality_rules")
                .and_then(Value::as_array)
                .is_some_and(|rules| !rules.is_empty())
        );
        assert!(first_field.get("catalog_prompt").is_none());
        assert_eq!(
            user.pointer("/classification_options/options/0/classification_id"),
            Some(&json!("software"))
        );
        assert!(user.pointer("/classification_options/rule").is_some());
        assert!(
            user.pointer("/classification_options/catalog_prompt")
                .is_none()
        );
        assert_eq!(
            user["item_mechanical_context"]
                .as_object()
                .expect("compact item context")
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "candidate_names",
                "direct_child_name_sample",
                "direct_child_total_count",
                "script_facts",
                "source_refs",
            ])
        );
        assert_eq!(
            user.pointer("/item_mechanical_context/source_refs/0/relative_ref"),
            Some(&json!("cpuz.exe"))
        );
        assert_eq!(
            user.to_string()
                .matches("Prefer the exact desktop utility, not an unrelated homonym.")
                .count(),
            1
        );
        assert_eq!(
            user.pointer("/response_contract/fields/known_without_external_source/evidence_urls"),
            Some(&json!([]))
        );
        let system = request.input["messages"][0]["content"]
            .as_str()
            .expect("system protocol");
        assert!(!system.trim().is_empty());
        assert!(system.contains("describes only the containing package"));
        assert!(system.contains("audio-file item is its track"));
        let final_template = system
            .split_once("\nFINAL_OUTPUT_TEMPLATE\n")
            .map(|(_, template)| template)
            .expect("raw final template");
        assert!(serde_json::from_str::<Value>(final_template).is_ok());
        assert!(final_template.trim_end().ends_with("]}"));
        let task_rule = user["task_rule"].as_str().expect("active task rule");
        assert!(!system.contains(task_rule));
        let model_visible_messages = request.input["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .filter_map(|message| message["content"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(model_visible_messages.matches(task_rule).count(), 1);
    }

    #[test]
    fn elden_ring_audio_prompt_keeps_track_facts_separate_from_the_parent_game() {
        let mut input = start();
        input.mechanical_input.package_candidate_names = vec!["Elden Ring".to_owned()];
        let item = &mut input.mechanical_input.items[0];
        item.item_id = "item-02-opening".to_owned();
        item.candidate_names = vec!["02_Opening.mp3".to_owned(), "02_Opening".to_owned()];
        item.item_instruction =
            "当前目标是 Elden Ring 文件夹中的音频文件 02_Opening.mp3。".to_owned();
        item.source_refs = vec![ResourceManagerSourceRef {
            relative_ref: "02_Opening.mp3".to_owned(),
            role: "primary".to_owned(),
        }];
        item.script_facts.detected_formats = vec!["mp3".to_owned()];

        assert!(
            input
                .field_contracts
                .iter()
                .all(|field| { field.field_id != "fact.resource_type" })
        );
        assert!(
            input
                .field_contracts
                .iter()
                .find(|field| field.field_id == "fact.translated_names")
                .expect("translated names")
                .filling_requirement
                .contains("每个名称单独成项")
        );
        assert!(
            input
                .field_contracts
                .iter()
                .find(|field| field.field_id == "fact.creators")
                .expect("creators")
                .filling_requirement
                .contains("必须绑定当前资源")
        );
        assert!(
            input
                .field_contracts
                .iter()
                .find(|field| field.field_id == "fact.series")
                .expect("series")
                .filling_requirement
                .contains("父资源包名称绝不是其所属系列")
        );

        let checkpoint = ResourceFactResearchV4Checkpoint::start(input).expect("audio checkpoint");
        let (_, _, request, _) = submit_action(&checkpoint);
        let user = request.input["messages"][1]["content"]
            .as_str()
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .expect("audio user payload");
        assert_eq!(
            user.pointer("/package_mechanical_context/package_candidate_names"),
            Some(&json!(["Elden Ring"]))
        );
        assert_eq!(
            user.pointer("/item_mechanical_context/candidate_names"),
            Some(&json!(["02_Opening.mp3", "02_Opening"]))
        );
        assert_eq!(
            user.pointer("/item_mechanical_context/source_refs/0/relative_ref"),
            Some(&json!("02_Opening.mp3"))
        );
        let system = request.input["messages"][0]["content"]
            .as_str()
            .expect("audio system prompt");
        assert!(system.contains("never substitute the containing game"));
        assert!(system.contains("audio-file item is its track"));
    }

    #[test]
    fn fact_research_forces_request_local_non_thinking_without_rewriting_catalog() {
        let mut input = start();
        let current = input
            .prompt_catalog
            .template(RESOURCE_INDEX_FACT_RESEARCH_PROMPT_ID)
            .expect("research prompt");
        let mut parameters = current.parameters.clone();
        parameters.thinking_mode = ResourceIndexPromptThinkingMode::Enabled;
        input.prompt_catalog = apply_resource_index_prompt_edits(
            &input.prompt_catalog,
            &[yichen_contracts::ResourceIndexPromptTemplateEdit {
                prompt_id: current.prompt_id.clone(),
                expected_version: current.version,
                task_template: current.task_template.clone(),
                parameters,
            }],
            input.prompt_catalog.revision + 1,
        )
        .expect("editable historical catalog");

        let checkpoint = ResourceFactResearchV4Checkpoint::start(input).expect("checkpoint");
        let (_, _, request, prompt) = submit_action(&checkpoint);
        assert_eq!(
            request.parameters.pointer("/features/thinking"),
            Some(&Value::Bool(false))
        );
        assert!(request.parameters.get("provider_options").is_none());
        assert_eq!(
            prompt.thinking_mode,
            ResourceIndexPromptThinkingMode::Disabled
        );
    }

    #[test]
    fn invalid_json_retry_is_a_fresh_job_with_full_prompt_and_ordered_skeleton() {
        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        let pending = active_requested_field_ids(&checkpoint);
        let (revision, step_id, first_request, _) = submit_action(&checkpoint);
        let mut output = model_output(
            "item-cpuz",
            &pending,
            &BTreeSet::new(),
            true,
            vec![successful_source()],
            vec![search_receipt("search-1", "succeeded")],
        );
        output["data"]["text"] = json!("RAW_ASSISTANT_LAYOUT_MUST_NOT_RETURN");
        assert_eq!(
            checkpoint
                .apply_workbench_output(revision, &step_id, output, 1_000)
                .expect("safe format continuation"),
            ResourceFactResearchApplyDisposition::AppliedContinue
        );
        assert!(
            !serde_json::to_string(&checkpoint)
                .expect("serialize checkpoint")
                .contains("RAW_ASSISTANT_LAYOUT_MUST_NOT_RETURN")
        );

        let (_, _, repair, _) = submit_action(&checkpoint);
        assert_ne!(repair.job_id, first_request.job_id);
        assert_eq!(repair.required_capabilities, vec!["web_search"]);
        assert_eq!(
            repair.parameters.pointer("/features/web_search"),
            Some(&Value::Bool(true))
        );
        assert!(repair.parameters.get("continuation").is_none());
        assert_eq!(
            repair
                .input
                .get("messages")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(2)
        );
        checkpoint
            .validate_persisted_invocation_request(&repair)
            .expect("exact format repair request");
        let user = repair.input["messages"][1]["content"]
            .as_str()
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .expect("repair payload");
        assert!(
            !repair
                .input
                .to_string()
                .contains("RAW_ASSISTANT_LAYOUT_MUST_NOT_RETURN"),
            "a fresh job must never receive the prior assistant output"
        );
        assert_eq!(
            user.pointer("/response_contract/required_top_level_keys"),
            Some(&json!([
                "schema_id",
                "schema_version",
                "item_id",
                "classification",
                "fields",
            ]))
        );
        assert!(
            user.pointer("/response_contract/exact_output_skeleton")
                .is_none()
        );
        let system = repair.input["messages"][0]["content"]
            .as_str()
            .expect("system prompt");
        let skeleton = system
            .split_once("\nFINAL_OUTPUT_TEMPLATE\n")
            .map(|(_, skeleton)| skeleton)
            .expect("ordered raw JSON skeleton");
        let skeleton_value = serde_json::from_str::<Value>(skeleton).expect("valid JSON skeleton");
        assert_eq!(
            skeleton_value
                .pointer("/fields")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(3)
        );
        assert!(
            skeleton
                .find("\"classification\":")
                .expect("classification key")
                < skeleton.find("\"fields\":").expect("fields key")
        );
        assert!(skeleton.trim_end().ends_with("]}"));
        assert!(
            user.pointer("/response_contract/repair_instruction")
                .and_then(Value::as_str)
                .is_some_and(|instruction| {
                    instruction.contains("Do not copy its old layout")
                        && instruction.contains("final two non-whitespace characters ]}")
                })
        );
        assert_eq!(
            user.pointer("/response_contract/critical_shape_rules")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(4)
        );
        assert!(
            user.pointer("/response_contract/research_requirement")
                .and_then(Value::as_str)
                .is_some_and(|requirement| {
                    requirement.contains("return only the final business content")
                        && !requirement.contains("web_search")
                        && !requirement.contains("invoke")
                })
        );
    }

    #[test]
    fn persisted_invocation_validator_accepts_only_current_or_applied_exact_request() {
        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        let (revision, step_id, request, _) = submit_action(&checkpoint);
        checkpoint
            .validate_persisted_invocation_request(&request)
            .expect("current exact request");
        let mut historical = request.clone();
        historical.parameters["timeout_ms"] = json!(1_200_000);
        checkpoint
            .validate_persisted_invocation_request(&historical)
            .expect("legacy pending request is normalized for recovery");
        let mut wrong_session = request.clone();
        wrong_session.job_id = "another-resource-session".to_owned();
        assert_eq!(
            checkpoint
                .validate_persisted_invocation_request(&wrong_session)
                .expect_err("wrong session")
                .code(),
            "resource.fact_research_v4_invocation_request_mismatch"
        );
        let pending = active_requested_field_ids(&checkpoint);
        checkpoint
            .apply_workbench_output(
                revision,
                &step_id,
                model_output(
                    "item-cpuz",
                    &pending,
                    &BTreeSet::new(),
                    true,
                    vec![successful_source()],
                    vec![search_receipt("search-1", "succeeded")],
                ),
                1_000,
            )
            .expect("apply");
        checkpoint
            .validate_persisted_invocation_request(&request)
            .expect("applied exact request");
        let mut old_query_plan = request.clone();
        old_query_plan.step_id = "attempt-1-staged-qplan-batch-001".to_owned();
        assert!(
            checkpoint
                .validate_persisted_invocation_request(&old_query_plan)
                .is_err()
        );
        let mut drifted = request;
        drifted.parameters["max_tokens"] = json!(12_287);
        assert!(
            checkpoint
                .validate_persisted_invocation_request(&drifted)
                .is_err()
        );
    }

    #[test]
    fn first_not_available_forces_fresh_job_with_checkpoint_context_and_new_search() {
        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        let (identity_job_id, identity_disposition) =
            apply_current_known(&mut checkpoint, 1_000, "search-identity");
        assert_eq!(
            identity_disposition,
            ResourceFactResearchApplyDisposition::AppliedContinue
        );
        let not_available =
            BTreeSet::from(["fact.translated_names", "fact.aliases", "fact.series"]);
        let pending = active_requested_field_ids(&checkpoint);
        assert_eq!(pending.len(), 3);
        let (revision, step_id, first_request, _) = submit_action(&checkpoint);
        let first = model_output(
            "item-cpuz",
            &pending,
            &not_available,
            false,
            vec![successful_source()],
            vec![search_receipt("search-names-1", "succeeded")],
        );
        assert_eq!(
            checkpoint
                .apply_workbench_output(revision, &step_id, first, 2_000)
                .expect("first result"),
            ResourceFactResearchApplyDisposition::AppliedContinue
        );
        assert_eq!(checkpoint.items[0].pending_field_ids.len(), 6);
        let (revision, step_id, continuation, prompt) = submit_action(&checkpoint);
        assert_ne!(continuation.job_id, first_request.job_id);
        assert_ne!(continuation.job_id, identity_job_id);
        assert!(continuation.parameters.get("continuation").is_none());
        assert_eq!(
            continuation
                .input
                .get("messages")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(2)
        );
        assert_eq!(continuation.required_capabilities, vec!["web_search"]);
        assert_eq!(
            continuation.parameters.pointer("/features/web_search"),
            Some(&Value::Bool(true))
        );
        let continuation_user = continuation.input["messages"][1]["content"]
            .as_str()
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .expect("continuation payload");
        assert!(
            continuation_user
                .pointer("/response_contract/research_requirement")
                .and_then(Value::as_str)
                .is_some_and(|requirement| {
                    requirement.contains("return only the final business content")
                        && !requirement.contains("web_search")
                })
        );
        assert_eq!(
            continuation_user
                .pointer("/field_prerequisites/verified_facts")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(3)
        );
        assert_eq!(
            continuation_user["field_prerequisites"]["verified_facts"][0]
                .as_object()
                .expect("compact verified fact")
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["field_id", "status", "values"])
        );
        assert_eq!(
            prompt.active_prompt.prompt_id,
            RESOURCE_INDEX_FACT_RESEARCH_CONTINUATION_PROMPT_ID
        );
        let second = model_output(
            "item-cpuz",
            &active_requested_field_ids(&checkpoint),
            &not_available,
            false,
            vec![successful_source()],
            vec![search_receipt("search-names-2", "no_results")],
        );
        assert_eq!(
            checkpoint
                .apply_workbench_output(revision, &step_id, second, 3_000)
                .expect("follow-up"),
            ResourceFactResearchApplyDisposition::AppliedContinue
        );
        assert_eq!(
            checkpoint.items[0].pending_field_ids,
            vec![
                "fact.edition_identifiers",
                "fact.release_date",
                "fact.languages",
            ]
        );
        let (version_job_id, disposition) =
            apply_current_known(&mut checkpoint, 4_000, "search-version");
        assert_eq!(
            disposition,
            ResourceFactResearchApplyDisposition::AppliedReadyForReview
        );
        let Some(ResourceFactResearchV4Action::CommitReview {
            expected_state_revision,
            commit_token,
            unit,
        }) = checkpoint.next_action().expect("commit action")
        else {
            panic!("expected commit");
        };
        assert_eq!(unit.facts.generated_values.len(), 9);
        assert!(unit.item_audits[0].tool_receipts.is_empty());
        assert!(unit.item_audits[0].sources.is_empty());
        assert_eq!(
            unit.item_audits[0].workbench_job_ids,
            vec![
                identity_job_id,
                first_request.job_id,
                continuation.job_id,
                version_job_id,
            ]
        );
        assert!(
            checkpoint
                .research_session_release_plan(ResourceFactResearchReleaseReason::ReviewCommitted)
                .is_err()
        );
        checkpoint
            .apply_review_commit(expected_state_revision, &commit_token)
            .expect("commit ack");
        let release = checkpoint
            .research_session_release_plan(ResourceFactResearchReleaseReason::ReviewCommitted)
            .expect("release");
        assert_eq!(release.research_session_ids.len(), 4);
        assert_eq!(
            checkpoint.restart_disposition(),
            ResourceFactResearchRestartDisposition::ReviewUnitAlreadyCommitted
        );
    }

    #[test]
    fn content_only_results_count_as_two_qualified_research_attempts() {
        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        apply_current_known(&mut checkpoint, 1_000, "search-identity");
        let not_available =
            BTreeSet::from(["fact.translated_names", "fact.aliases", "fact.series"]);
        for (attempt, completed_at_unix_ms) in [2_000, 3_000].into_iter().enumerate() {
            let field_ids = active_requested_field_ids(&checkpoint);
            let (revision, step_id, request, _) = submit_action(&checkpoint);
            let output = model_output(
                "item-cpuz",
                &field_ids,
                &not_available,
                false,
                Vec::new(),
                Vec::new(),
            );
            checkpoint
                .apply_workbench_output_for_job(
                    revision,
                    &request.job_id,
                    &step_id,
                    output,
                    completed_at_unix_ms,
                )
                .expect("content-only workbench result");
            let recorded = checkpoint.items[0]
                .attempts
                .get(attempt + 1)
                .expect("names attempt");
            assert_eq!(recorded.search_mode, None);
            assert!(recorded.research_requirement_satisfied);
        }
        assert!(checkpoint.items[0].verified_fields.iter().all(|field| {
            !not_available.contains(field.field_id.as_str())
                || field.status == ResourceIndexFieldValueStatus::NotAvailable
        }));
        assert_eq!(
            apply_current_known(&mut checkpoint, 4_000, "search-version").1,
            ResourceFactResearchApplyDisposition::AppliedReadyForReview
        );
    }

    #[test]
    fn workbench_search_metadata_is_not_a_resource_contract() {
        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        let field_ids = active_requested_field_ids(&checkpoint);
        let (revision, step_id, request, _) = submit_action(&checkpoint);
        let mut output = model_output(
            "item-cpuz",
            &field_ids,
            &BTreeSet::new(),
            true,
            Vec::new(),
            Vec::new(),
        );
        output["data"]["web_sources"] = json!([{"url": "not-a-business-field"}]);
        output["data"]["tool_receipts"] = json!([{"status": "failed"}]);
        output["data"]["research_session"] = json!({"web_search_mode": "unknown"});
        checkpoint
            .apply_workbench_output_for_job(revision, &request.job_id, &step_id, output, 1_000)
            .expect("business content is independent from Workbench diagnostics");
        let attempt = checkpoint.items[0].attempts.last().expect("attempt");
        assert!(attempt.diagnostic.is_none());
        assert_eq!(attempt.search_mode, None);
        assert!(attempt.research_requirement_satisfied);
    }

    #[test]
    fn workbench_search_metadata_does_not_override_business_content() {
        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        apply_current_known(&mut checkpoint, 1_000, "search-identity");
        let not_available = BTreeSet::from(["fact.aliases"]);
        let pending = active_requested_field_ids(&checkpoint);
        let (revision, step_id, _, _) = submit_action(&checkpoint);
        checkpoint
            .apply_workbench_output(
                revision,
                &step_id,
                model_output(
                    "item-cpuz",
                    &pending,
                    &not_available,
                    false,
                    vec![successful_source()],
                    vec![search_receipt("search-names-1", "succeeded")],
                ),
                2_000,
            )
            .expect("first");
        let (revision, step_id, _, _) = submit_action(&checkpoint);
        checkpoint
            .apply_workbench_output(
                revision,
                &step_id,
                model_output(
                    "item-cpuz",
                    &active_requested_field_ids(&checkpoint),
                    &not_available,
                    false,
                    vec![successful_source()],
                    vec![search_receipt("search-names-2", "failed")],
                ),
                3_000,
            )
            .expect("second business result");
        assert_eq!(checkpoint.items[0].business_steps, 3);
        assert_eq!(
            checkpoint.items[0].pending_field_ids,
            vec![
                "fact.edition_identifiers",
                "fact.release_date",
                "fact.languages",
            ]
        );
        assert!(
            checkpoint.items[0]
                .verified_fields
                .iter()
                .any(|field| field.field_id == "fact.aliases"
                    && field.status == ResourceIndexFieldValueStatus::NotAvailable),
            "resource validation consumes the final business content only"
        );
        assert!(checkpoint.items[0].attempts[2].diagnostic.is_none());
        let (_, _, next_request, _) = submit_action(&checkpoint);
        let next_user = next_request.input["messages"][1]["content"]
            .as_str()
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .expect("next group payload");
        assert!(
            next_user
                .pointer("/field_prerequisites/verified_facts")
                .and_then(Value::as_array)
                .is_some_and(|facts| facts.iter().any(|fact| {
                    fact["field_id"] == "fact.aliases" && fact["status"] == "not_available"
                })),
            "accepted business content becomes the next step prerequisite"
        );
        let (_, disposition) = apply_current_known(&mut checkpoint, 4_000, "search-version");
        assert_eq!(
            disposition,
            ResourceFactResearchApplyDisposition::AppliedReadyForReview
        );
        assert!(matches!(
            checkpoint.next_action().expect("commit"),
            Some(ResourceFactResearchV4Action::CommitReview { .. })
        ));
    }

    #[test]
    fn terminal_workbench_failures_advance_as_three_fresh_jobs_then_freeze_for_review() {
        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        let mut job_ids = Vec::new();
        for (index, code) in [
            "llm.final_output_missing",
            "llm.tool_budget_exhausted",
            "llm.generation_timeout",
        ]
        .into_iter()
        .enumerate()
        {
            let (revision, step_id, request, _) = submit_action(&checkpoint);
            assert!(job_ids.iter().all(|job_id| job_id != &request.job_id));
            job_ids.push(request.job_id.clone());
            let disposition = checkpoint
                .apply_workbench_failure_for_job(
                    revision,
                    &request.job_id,
                    &step_id,
                    code,
                    u64::try_from(index + 1).expect("time") * 1_000,
                )
                .expect("bounded failure");
            if index == 0 {
                assert_eq!(
                    checkpoint
                        .apply_workbench_failure_for_job(
                            revision,
                            &request.job_id,
                            &step_id,
                            code,
                            1_000,
                        )
                        .expect("idempotent failure receipt"),
                    ResourceFactResearchApplyDisposition::Idempotent
                );
            }
            if index < 2 {
                assert_eq!(
                    disposition,
                    ResourceFactResearchApplyDisposition::AppliedContinue
                );
                let (_, _, next, _) = submit_action(&checkpoint);
                let user = next.input["messages"][1]["content"]
                    .as_str()
                    .and_then(|content| serde_json::from_str::<Value>(content).ok())
                    .expect("fresh failure retry payload");
                let prior_error = user
                    .pointer("/untrusted_source_data/validation_diagnostics/workbench_error_code");
                if index == 0 {
                    assert_eq!(prior_error, Some(&json!(code)));
                } else {
                    assert_eq!(
                        prior_error, None,
                        "a new field group must not inherit the previous group's failure"
                    );
                    assert_eq!(
                        user.pointer("/field_prerequisites/classification_already_verified"),
                        Some(&Value::Null),
                        "an unknown review classification is not verified context"
                    );
                    assert_eq!(
                        user.pointer("/field_prerequisites/verified_facts")
                            .and_then(Value::as_array)
                            .map(Vec::len),
                        Some(0),
                        "red review fields are not sent back as facts"
                    );
                }
                assert!(!next.input.to_string().contains("assistant"));
            } else {
                assert_eq!(
                    disposition,
                    ResourceFactResearchApplyDisposition::AppliedReadyForReview
                );
            }
        }
        let Some(ResourceFactResearchV4Action::CommitReview { unit, .. }) =
            checkpoint.next_action().expect("review unit")
        else {
            panic!("expected review unit");
        };
        assert_eq!(unit.item_audits[0].workbench_job_ids, job_ids);
        assert!(unit.item_audits[0].attempts.iter().all(|attempt| {
            attempt.diagnostic.as_ref().is_some_and(|diagnostic| {
                diagnostic.kind == ResourceFactResearchValidationKind::WorkbenchFailure
                    && diagnostic.workbench_error_code.is_some()
            })
        }));
        assert!(
            unit.facts
                .generated_values
                .iter()
                .all(|value| { value.value.status == ResourceIndexFieldValueStatus::Unknown })
        );
        assert_eq!(
            unit.facts.classifications[0].generated.status,
            ResourceIndexFieldValueStatus::Unknown
        );
    }

    #[test]
    fn citation_order_is_canonicalized_before_the_review_unit_is_built() {
        const SECOND_SOURCE_ID: &str = "src-2222222222222222";
        const SECOND_SOURCE_URL: &str = "https://z.example.test/cpu-z";

        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        let pending = active_requested_field_ids(&checkpoint);
        let (revision, step_id, request, _) = submit_action(&checkpoint);
        let mut output = model_output(
            "item-cpuz",
            &pending,
            &BTreeSet::new(),
            true,
            vec![
                successful_source(),
                json!({
                    "source_id": SECOND_SOURCE_ID,
                    "url": SECOND_SOURCE_URL,
                    "title": "CPU-Z reference",
                    "snippet": "CPU-Z is a software utility.",
                    "provider": "test",
                }),
            ],
            vec![search_receipt("search-1", "succeeded")],
        );
        let mut response: Value =
            serde_json::from_str(output["data"]["text"].as_str().expect("text")).expect("json");
        response["classification"]["evidence_urls"] = json!([SECOND_SOURCE_URL, SOURCE_URL]);
        output["data"]["text"] = Value::String(response.to_string());

        checkpoint
            .apply_workbench_output_for_job(revision, &request.job_id, &step_id, output, 1_000)
            .expect("citation order is non-semantic");
        complete_active_item_with_known(&mut checkpoint, 2_000, "search-rest");
        let Some(ResourceFactResearchV4Action::CommitReview { unit, .. }) =
            checkpoint.next_action().expect("review unit")
        else {
            panic!("expected review unit");
        };
        assert_eq!(
            unit.facts.classifications[0]
                .generated
                .provenance
                .source_urls,
            vec![SOURCE_URL.to_owned(), SECOND_SOURCE_URL.to_owned()]
        );
    }

    #[test]
    fn needs_confirmation_without_a_source_is_a_valid_red_decision() {
        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        for (attempt, completed_at_unix_ms) in [1_000, 2_000].into_iter().enumerate() {
            let pending = active_requested_field_ids(&checkpoint);
            let (revision, step_id, _, _) = submit_action(&checkpoint);
            let mut output = model_output(
                "item-cpuz",
                &pending,
                &BTreeSet::new(),
                checkpoint.items[0].classification.is_none(),
                vec![successful_source()],
                vec![search_receipt(
                    &format!("search-identity-red-{attempt}"),
                    "succeeded",
                )],
            );
            mark_field_needs_confirmation(&mut output, "fact.origin_regions");
            checkpoint
                .apply_workbench_output(revision, &step_id, output, completed_at_unix_ms)
                .expect("valid red decision");
            assert!(
                checkpoint.items[0]
                    .attempts
                    .last()
                    .and_then(|attempt| attempt.diagnostic.as_ref())
                    .is_none(),
                "a cautious semantic answer is not an evidence or format failure"
            );
        }
        complete_active_item_with_known(&mut checkpoint, 3_000, "search-rest");
        let Some(ResourceFactResearchV4Action::CommitReview { unit, .. }) =
            checkpoint.next_action().expect("commit")
        else {
            panic!("expected commit");
        };
        let origin = unit
            .facts
            .generated_values
            .iter()
            .find(|value| value.value.field_id == "fact.origin_regions")
            .expect("origin");
        assert_eq!(
            origin.value.status,
            ResourceIndexFieldValueStatus::NeedsConfirmation
        );
        assert!(origin.value.evidence_urls.is_empty());
    }

    #[test]
    fn business_content_is_validated_without_hidden_source_ledger() {
        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        let pending = active_requested_field_ids(&checkpoint);
        let mut output = model_output(
            "item-cpuz",
            &pending,
            &BTreeSet::new(),
            true,
            vec![successful_source()],
            vec![search_receipt("search-1", "succeeded")],
        );
        let mut response: Value =
            serde_json::from_str(output["data"]["text"].as_str().expect("text")).expect("json");
        let origin = response["fields"]
            .as_array_mut()
            .expect("fields")
            .iter_mut()
            .find(|field| field["field_id"] == "fact.origin_regions")
            .expect("origin");
        origin["values"] = json!(["Germany"]);
        output["data"]["text"] = Value::String(response.to_string());
        let (revision, step_id, _, _) = submit_action(&checkpoint);
        checkpoint
            .apply_workbench_output(revision, &step_id, output, 1_000)
            .expect("bounded repair");
        assert_eq!(checkpoint.items[0].verified_fields.len(), 3);
        assert_eq!(
            checkpoint.items[0].pending_field_ids,
            vec![
                "fact.translated_names",
                "fact.aliases",
                "fact.series",
                "fact.edition_identifiers",
                "fact.release_date",
                "fact.languages",
            ]
        );
        assert!(checkpoint.items[0].classification.is_some());
        assert!(checkpoint.items[0].attempts[0].diagnostic.is_none());
        let (_, _, continuation, _) = submit_action(&checkpoint);
        let user = continuation.input["messages"][1]["content"]
            .as_str()
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .expect("continuation payload");
        assert_eq!(
            user.pointer("/field_definition/field_units")
                .and_then(Value::as_array)
                .map(|fields| {
                    fields
                        .iter()
                        .map(|field| field["field_id"].as_str().unwrap_or_default())
                        .collect::<Vec<_>>()
                }),
            Some(vec!["fact.translated_names", "fact.aliases", "fact.series",])
        );
        assert_eq!(
            user.pointer("/field_prerequisites/verified_facts")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(3)
        );
        assert_eq!(
            user.pointer("/classification_options/required"),
            Some(&Value::Bool(false))
        );
    }

    #[test]
    fn fresh_job_accepts_citations_from_business_content_without_source_ledger() {
        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        let pending = active_requested_field_ids(&checkpoint);
        let mut first = model_output(
            "item-cpuz",
            &pending,
            &BTreeSet::new(),
            true,
            vec![successful_source()],
            vec![search_receipt("search-1", "succeeded")],
        );
        let mut first_response: Value =
            serde_json::from_str(first["data"]["text"].as_str().expect("text")).expect("json");
        first_response["fields"]
            .as_array_mut()
            .expect("fields")
            .iter_mut()
            .find(|field| field["field_id"] == "fact.origin_regions")
            .expect("origin")["values"] = json!(["Germany"]);
        first["data"]["text"] = Value::String(first_response.to_string());
        let (first_revision, first_step_id, first_request, _) = submit_action(&checkpoint);
        checkpoint
            .apply_workbench_output_for_job(
                first_revision,
                &first_request.job_id,
                &first_step_id,
                first,
                1_000,
            )
            .expect("first job");

        let mut current_source = successful_source();
        current_source["source_id"] = json!("source-current-job");
        current_source["url"] = json!("https://example.com/current-job");
        let mut current_receipt = search_receipt("search-1", "succeeded");
        current_receipt["source_ids"] = json!(["source-current-job"]);
        let (second_revision, second_step_id, second_request, _) = submit_action(&checkpoint);
        assert_ne!(first_request.job_id, second_request.job_id);
        checkpoint
            .apply_workbench_output_for_job(
                second_revision,
                &second_request.job_id,
                &second_step_id,
                model_output(
                    "item-cpuz",
                    &active_requested_field_ids(&checkpoint),
                    &BTreeSet::new(),
                    false,
                    vec![current_source],
                    vec![current_receipt],
                ),
                2_000,
            )
            .expect("second content-only job");
        assert_eq!(
            checkpoint.items[0].pending_field_ids,
            vec![
                "fact.edition_identifiers",
                "fact.release_date",
                "fact.languages",
            ]
        );
        assert!(checkpoint.items[0].attempts[1].diagnostic.is_none());
        assert_eq!(
            checkpoint.items[0].tool_receipts.len(),
            0,
            "Workbench diagnostics are not copied into the resource checkpoint"
        );
    }

    #[test]
    fn known_without_a_source_is_preserved_as_model_knowledge() {
        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        let pending = active_requested_field_ids(&checkpoint);
        let mut output = model_output(
            "item-cpuz",
            &pending,
            &BTreeSet::new(),
            true,
            vec![successful_source()],
            vec![search_receipt("search-1", "succeeded")],
        );
        let mut response: Value =
            serde_json::from_str(output["data"]["text"].as_str().expect("text")).expect("json");
        let origin = response["fields"]
            .as_array_mut()
            .expect("fields")
            .iter_mut()
            .find(|field| field["field_id"] == "fact.origin_regions")
            .expect("origin");
        origin["values"] = json!(["Germany"]);
        origin["evidence_urls"] = json!([]);
        response["classification"]["evidence_urls"] = json!([]);
        response["classification"]["rationale"] =
            json!("This is a software utility according to model knowledge.");
        output["data"]["text"] = Value::String(response.to_string());
        let (revision, step_id, _, _) = submit_action(&checkpoint);
        assert_eq!(
            checkpoint
                .apply_workbench_output(revision, &step_id, output, 1_000)
                .expect("model knowledge"),
            ResourceFactResearchApplyDisposition::AppliedContinue
        );
        assert!(
            checkpoint.items[0].attempts[0].diagnostic.is_none(),
            "host validation records model-knowledge facts but does not judge truth"
        );
        complete_active_item_with_known(&mut checkpoint, 2_000, "search-rest");
        let Some(ResourceFactResearchV4Action::CommitReview { unit, .. }) =
            checkpoint.next_action().expect("commit")
        else {
            panic!("expected commit");
        };
        let origin = unit
            .facts
            .generated_values
            .iter()
            .find(|value| value.value.field_id == "fact.origin_regions")
            .expect("origin fact");
        assert_eq!(origin.value.values, vec![json!("Germany")]);
        assert!(origin.provenance.source_urls.is_empty());
        assert_eq!(
            origin.provenance.kind,
            ResourceIndexFactProvenanceKind::ModelGenerated
        );
        let classification = unit.facts.classifications.first().expect("classification");
        assert!(classification.generated.provenance.source_urls.is_empty());
        assert_eq!(
            classification.generated.provenance.kind,
            ResourceIndexFactProvenanceKind::ModelGenerated
        );
    }

    #[test]
    fn previous_catalog_and_nonempty_review_queue_cannot_start_v4() {
        let mut old = start();
        old.prompt_catalog = previous_resource_index_prompt_catalog();
        assert_eq!(
            ResourceFactResearchV4Checkpoint::start(old)
                .expect_err("old catalog")
                .kind(),
            ResourceFactResearchV4ErrorKind::PromptCatalogUnsupported
        );
        let mut blocked = start();
        blocked.review_queue_gate.pending_units = 1;
        assert_eq!(
            ResourceFactResearchV4Checkpoint::start(blocked)
                .expect_err("review gate")
                .kind(),
            ResourceFactResearchV4ErrorKind::ReviewQueueBlocked
        );
    }

    #[test]
    fn engine_seven_round_trips_and_engine_four_through_six_is_obsolete() {
        let checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        let encoded = serde_json::to_value(&checkpoint).expect("serialize checkpoint");
        assert_eq!(encoded["engine_version"], json!(7));
        assert_eq!(
            inspect_resource_fact_research_v4_checkpoint_header(&encoded)
                .expect("inspect engine seven")
                .engine_version,
            7
        );
        serde_json::from_value::<ResourceFactResearchV4Checkpoint>(encoded.clone())
            .expect("deserialize engine seven")
            .validate()
            .expect("validate engine seven");

        for old_engine in [4, 5, 6] {
            let mut old = encoded.clone();
            old["engine_version"] = json!(old_engine);
            let obsolete = inspect_resource_fact_research_v4_checkpoint_header(&old)
                .expect_err("obsolete header");
            assert_eq!(
                obsolete.kind(),
                ResourceFactResearchV4ErrorKind::ObsoleteEngine
            );
            assert_eq!(obsolete.code(), RESOURCE_FACT_RESEARCH_ENGINE_OBSOLETE_CODE);
            let old =
                serde_json::from_value::<ResourceFactResearchV4Checkpoint>(old).expect("old shape");
            let error = old.validate().expect_err("obsolete engine must not resume");
            assert_eq!(
                error.kind(),
                ResourceFactResearchV4ErrorKind::ObsoleteEngine
            );
            assert_eq!(error.code(), RESOURCE_FACT_RESEARCH_ENGINE_OBSOLETE_CODE);
        }

        let mut corrupt = encoded;
        corrupt["schema_id"] = json!("corrupt");
        corrupt["engine_version"] = json!(5);
        let error = inspect_resource_fact_research_v4_checkpoint_header(&corrupt)
            .expect_err("corrupt shape is not disguised as obsolete");
        assert_eq!(
            error.kind(),
            ResourceFactResearchV4ErrorKind::InvalidCheckpoint
        );
        assert_eq!(error.code(), RESOURCE_FACT_RESEARCH_CHECKPOINT_INVALID_CODE);
    }

    #[test]
    fn engine_seven_checkpoint_rejects_lost_fields_and_unearned_not_available() {
        let mut lost_field = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        lost_field.items[0].pending_field_ids.pop();
        assert_eq!(
            lost_field
                .validate()
                .expect_err("every applicable field remains represented")
                .kind(),
            ResourceFactResearchV4ErrorKind::InvalidCheckpoint
        );

        let mut checkpoint = ResourceFactResearchV4Checkpoint::start(start()).expect("checkpoint");
        apply_current_known(&mut checkpoint, 1_000, "search-identity");
        let not_available =
            BTreeSet::from(["fact.translated_names", "fact.aliases", "fact.series"]);
        for (attempt, completed_at_unix_ms) in [2_000, 3_000].into_iter().enumerate() {
            let field_ids = active_requested_field_ids(&checkpoint);
            let (revision, step_id, request, _) = submit_action(&checkpoint);
            checkpoint
                .apply_workbench_output_for_job(
                    revision,
                    &request.job_id,
                    &step_id,
                    model_output(
                        "item-cpuz",
                        &field_ids,
                        &not_available,
                        false,
                        vec![successful_source()],
                        vec![search_receipt(
                            &format!("search-names-{attempt}"),
                            "succeeded",
                        )],
                    ),
                    completed_at_unix_ms,
                )
                .expect("two searched rounds");
        }
        checkpoint.validate().expect("earned not_available");
        checkpoint.items[0].attempts[1].research_requirement_satisfied = false;
        assert_eq!(
            checkpoint
                .validate()
                .expect_err("not_available requires both persisted searches")
                .kind(),
            ResourceFactResearchV4ErrorKind::InvalidCheckpoint
        );
    }

    #[test]
    fn maximum_classification_fixture_fails_before_sidecar_submission_without_truncation() {
        let mut oversized = start();
        oversized.classification_options = (0
            ..crate::fact_stage::RESOURCE_FACT_STAGE_MAX_CLASSIFICATIONS)
            .map(|index| ResourceFactClassificationOption {
                classification_id: format!("class-{index:03}"),
                display_name: format!("Class {index:03}"),
                explanation: "x".repeat(2_048),
            })
            .collect();
        let error =
            ResourceFactResearchV4Checkpoint::start(oversized).expect_err("transport limit");
        assert_eq!(
            error.kind(),
            ResourceFactResearchV4ErrorKind::RequestTooLarge
        );
        assert_eq!(error.code(), "resource.fact_research_v4_request_too_large");
    }

    #[test]
    fn containing_group_never_commits_a_partial_item_and_restart_discards_it_all() {
        let mut group = start();
        let mut second = group.mechanical_input.items[0].clone();
        group.mechanical_input.items[0].item_id = "item-a".to_owned();
        group.mechanical_input.items[0].source_refs[0].relative_ref = "a.exe".to_owned();
        second.item_id = "item-b".to_owned();
        second.source_refs[0].relative_ref = "b.exe".to_owned();
        group.mechanical_input.items.push(second);
        group.commit_unit = ResourceFactResearchCommitUnit {
            unit_id: "group-cpuz".to_owned(),
            kind: ResourceFactResearchCommitUnitKind::ContainingGroup,
        };
        let mut checkpoint =
            ResourceFactResearchV4Checkpoint::start(group).expect("group checkpoint");
        let first_item_jobs = complete_active_item_with_known(&mut checkpoint, 1_000, "search-a");
        assert_eq!(first_item_jobs.len(), 3);
        assert!(matches!(
            checkpoint.next_action().expect("second item"),
            Some(ResourceFactResearchV4Action::SubmitLlm { item_id, .. })
                if item_id == "item-b"
        ));
        assert_eq!(
            checkpoint.restart_disposition(),
            ResourceFactResearchRestartDisposition::DiscardWholeUncommittedUnit
        );
        let release = checkpoint
            .research_session_release_plan(ResourceFactResearchReleaseReason::BatchCancelled)
            .expect("cancel release");
        assert_eq!(release.research_session_ids.len(), 4);
    }

    #[test]
    fn containing_group_scopes_same_step_id_to_item_session_and_original_revision() {
        let mut group = start();
        let mut second = group.mechanical_input.items[0].clone();
        group.mechanical_input.items[0].item_id = "item-a".to_owned();
        group.mechanical_input.items[0].source_refs[0].relative_ref = "a.exe".to_owned();
        second.item_id = "item-b".to_owned();
        second.source_refs[0].relative_ref = "b.exe".to_owned();
        group.mechanical_input.items.push(second);
        group.commit_unit = ResourceFactResearchCommitUnit {
            unit_id: "group-cpuz".to_owned(),
            kind: ResourceFactResearchCommitUnitKind::ContainingGroup,
        };
        let mut checkpoint =
            ResourceFactResearchV4Checkpoint::start(group).expect("group checkpoint");

        let first_pending = active_requested_field_ids(&checkpoint);
        let (first_revision, first_step_id, first_request, _) = submit_action(&checkpoint);
        let first_output = model_output(
            "item-a",
            &first_pending,
            &BTreeSet::new(),
            true,
            vec![successful_source()],
            vec![search_receipt("search-a", "succeeded")],
        );
        checkpoint
            .apply_workbench_output_for_job(
                first_revision,
                &first_request.job_id,
                &first_step_id,
                first_output.clone(),
                1_000,
            )
            .expect("first item");

        assert_eq!(
            checkpoint
                .apply_workbench_output_for_job(
                    first_revision,
                    &first_request.job_id,
                    &first_step_id,
                    first_output.clone(),
                    1_000,
                )
                .expect("exact replay"),
            ResourceFactResearchApplyDisposition::Idempotent
        );
        let mut drifted_first_output = first_output;
        drifted_first_output["usage"] = json!({"output_tokens": 1});
        assert_eq!(
            checkpoint
                .apply_workbench_output_for_job(
                    first_revision,
                    &first_request.job_id,
                    &first_step_id,
                    drifted_first_output,
                    1_000,
                )
                .expect_err("same invocation cannot change output")
                .kind(),
            ResourceFactResearchV4ErrorKind::ResultDrift
        );
        let remaining_first_jobs =
            complete_active_item_with_known(&mut checkpoint, 2_000, "search-a-rest");
        assert_eq!(remaining_first_jobs.len(), 2);

        let Some(ResourceFactResearchV4Action::SubmitLlm {
            expected_state_revision: second_revision,
            item_id: second_item_id,
            research_session_id: second_session_id,
            step_id: second_step_id,
            request: second_request,
            ..
        }) = checkpoint.next_action().expect("second action")
        else {
            panic!("expected second item submission");
        };
        assert_eq!(second_item_id, "item-b");
        assert_ne!(first_request.job_id, second_session_id);
        assert_eq!(second_request.job_id, second_session_id);
        assert_eq!(first_step_id, second_step_id);

        let second_pending = active_requested_field_ids(&checkpoint);
        let second_output = model_output(
            "item-b",
            &second_pending,
            &BTreeSet::new(),
            true,
            vec![successful_source()],
            vec![search_receipt("search-b", "succeeded")],
        );
        assert_eq!(
            checkpoint
                .apply_workbench_output_for_job(
                    first_revision,
                    &second_request.job_id,
                    &second_step_id,
                    second_output.clone(),
                    2_000,
                )
                .expect_err("old revision cannot target the next item")
                .kind(),
            ResourceFactResearchV4ErrorKind::CasConflict
        );
        assert_eq!(
            checkpoint
                .apply_workbench_output_for_job(
                    second_revision,
                    &second_request.job_id,
                    &second_step_id,
                    second_output,
                    10_000,
                )
                .expect("second item"),
            ResourceFactResearchApplyDisposition::AppliedContinue
        );
        let remaining_second_jobs =
            complete_active_item_with_known(&mut checkpoint, 11_000, "search-b-rest");
        assert_eq!(remaining_second_jobs.len(), 2);
        assert_eq!(checkpoint.items[0].attempts.len(), 3);
        assert_eq!(checkpoint.items[1].attempts.len(), 3);
        assert!(matches!(
            checkpoint.next_action().expect("review action"),
            Some(ResourceFactResearchV4Action::CommitReview { .. })
        ));
    }

    #[test]
    fn production_request_uses_frozen_editable_research_and_field_templates() {
        let catalog = default_resource_index_prompt_catalog();
        let research = catalog
            .template(RESOURCE_INDEX_FACT_RESEARCH_PROMPT_ID)
            .expect("research");
        let creators = catalog.template("fact.creators").expect("creators");
        let edited = apply_resource_index_prompt_edits(
            &catalog,
            &[
                ResourceIndexPromptTemplateEdit {
                    prompt_id: research.prompt_id.clone(),
                    expected_version: research.version,
                    task_template: "VISIBLE_RESEARCH_RULE".to_owned(),
                    parameters: ResourceIndexPromptParameters {
                        max_output_tokens_by_attempt: vec![6_144, 8_192, 12_288],
                        ..research.parameters.clone()
                    },
                },
                ResourceIndexPromptTemplateEdit {
                    prompt_id: creators.prompt_id.clone(),
                    expected_version: creators.version,
                    task_template: "VISIBLE_CREATOR_RULE".to_owned(),
                    parameters: creators.parameters.clone(),
                },
            ],
            2,
        )
        .expect("edits");
        let mut configured = start();
        configured.prompt_catalog = edited;
        let checkpoint = ResourceFactResearchV4Checkpoint::start(configured).expect("checkpoint");
        let (_, _, request, _) = submit_action(&checkpoint);
        let system = request.input["messages"][0]["content"]
            .as_str()
            .expect("system");
        let user = request.input["messages"][1]["content"]
            .as_str()
            .expect("user");
        assert!(!system.contains("VISIBLE_RESEARCH_RULE"));
        assert!(user.contains("VISIBLE_RESEARCH_RULE"));
        assert!(user.contains("VISIBLE_CREATOR_RULE"));
        assert_eq!(
            format!("{system}\n{user}")
                .matches("VISIBLE_RESEARCH_RULE")
                .count(),
            1
        );
    }
}
