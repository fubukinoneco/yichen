use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, RESOURCE_STAGE1_MAX_CANDIDATES_PER_WRITE,
    RESOURCE_STAGE1_MAX_FACT_FIELDS_PER_WRITE, RESOURCE_STAGE1_MAX_SOURCE_ENTRIES,
    RESOURCE_STAGE1_MAX_VERIFICATION_ISSUES, ResourceStage1CandidateValue,
    ResourceStage1ClassificationState, ResourceStage1FactCompleteness, ResourceStage1FactSource,
    ResourceStage1FactState, ResourceStage1PendingResourceTargetKind,
    ResourceStage1RunBindingStage, ResourceStage1VerificationIssue,
    ResourceStage1VerificationState, ResourceStage1VerificationVerdict,
};

use crate::resource_stage1_pending::{
    invalid, validate_json, validate_json_object, validate_sha256,
};

pub const RESOURCE_STAGE1_TOOL_MAX_PAGE_SIZE: u16 = 128;
pub const RESOURCE_STAGE1_TOOL_MAX_RESULT_ITEMS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1ToolName {
    BoundaryRead,
    BoundaryWrite,
    FactRead,
    FactWrite,
    VerificationRead,
    VerificationWrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "tool", content = "action", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceStage1ToolAction {
    BoundaryRead(ResourceStage1BoundaryReadAction),
    BoundaryWrite(ResourceStage1BoundaryWriteAction),
    FactRead(ResourceStage1FactReadAction),
    FactWrite(ResourceStage1FactWriteAction),
    VerificationRead(ResourceStage1VerificationReadAction),
    VerificationWrite(ResourceStage1VerificationWriteAction),
}

impl ResourceStage1ToolAction {
    #[must_use]
    pub const fn tool_name(&self) -> ResourceStage1ToolName {
        match self {
            Self::BoundaryRead(_) => ResourceStage1ToolName::BoundaryRead,
            Self::BoundaryWrite(_) => ResourceStage1ToolName::BoundaryWrite,
            Self::FactRead(_) => ResourceStage1ToolName::FactRead,
            Self::FactWrite(_) => ResourceStage1ToolName::FactWrite,
            Self::VerificationRead(_) => ResourceStage1ToolName::VerificationRead,
            Self::VerificationWrite(_) => ResourceStage1ToolName::VerificationWrite,
        }
    }

    #[must_use]
    pub const fn binding_stage(&self) -> ResourceStage1RunBindingStage {
        match self {
            Self::BoundaryRead(_) | Self::BoundaryWrite(_) => {
                ResourceStage1RunBindingStage::Boundary
            }
            Self::FactRead(_) | Self::FactWrite(_) => ResourceStage1RunBindingStage::Research,
            Self::VerificationRead(_) | Self::VerificationWrite(_) => {
                ResourceStage1RunBindingStage::Verification
            }
        }
    }

    fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::BoundaryRead(action) => action.validate(),
            Self::BoundaryWrite(action) => action.validate(),
            Self::FactRead(action) => action.validate(),
            Self::FactWrite(action) => action.validate(),
            Self::VerificationRead(action) => action.validate(),
            Self::VerificationWrite(action) => action.validate(),
        }
    }
}

/// Model-visible input. No owner, session, run, target, source fence, token,
/// table, SQL, or column grant is accepted here; those are injected only by
/// `ResourceStage1ToolContext` at the trusted host boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1ToolRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub base_revision: u64,
    pub action: ResourceStage1ToolAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceStage1BoundaryReadAction {
    Context,
    InspectDirectory {
        node_ref: String,
        cursor: Option<String>,
        page_size: u16,
    },
    InspectGroupPage {
        group_id: String,
        cursor: Option<String>,
        page_size: u16,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceStage1BoundaryWriteAction {
    UpsertCandidateBatch {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        draft_revision: u64,
        candidates: Vec<ResourceStage1CandidateDraft>,
    },
    RemoveCandidateBatch {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        draft_revision: u64,
        candidate_local_keys: Vec<String>,
    },
    Finalize {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        draft_revision: u64,
    },
}

/// Local keys are draft-scoped. A completed earlier write batch in the same
/// trusted draft may be referenced by local key; the resource service still
/// translates it to a canonical candidate ID only after binding/fence checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1CandidateDraft {
    pub local_key: String,
    pub candidate_value: ResourceStage1CandidateValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceStage1FactReadAction {
    Context,
    ReadFieldPage {
        cursor: Option<String>,
        page_size: u16,
    },
    ReadClassificationPage {
        cursor: Option<String>,
        page_size: u16,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceStage1FactWriteAction {
    /// New Stage 1 model contract: one complete candidate row. The host owns
    /// revision sequencing and finalization; the model only supplies facts,
    /// their temporary review metadata, and the final dynamic classification.
    SubmitFactRow {
        identity_state: ResourceStage1IdentityInputState,
        #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
        identity_candidate: Option<Value>,
        fields: Vec<ResourceStage1FactFieldResearchInput>,
        classification_state: ResourceStage1ClassificationState,
        classification_id: Option<String>,
    },
    /// Historical multi-call actions remain readable for persisted runs. New
    /// Workbench manifests expose only `SubmitFactRow`.
    UpsertIdentity {
        state: ResourceStage1IdentityInputState,
        #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
        identity_candidate: Option<Value>,
    },
    UpsertClassification {
        state: ResourceStage1ClassificationState,
        classification_id: Option<String>,
    },
    UpsertFields {
        fields: Vec<ResourceStage1FactFieldResearchInput>,
    },
    Finalize,
}

/// B uses a transport-local identity state so the service can reject an
/// accidental request to write a C verification value through B's tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1IdentityInputState {
    Confirmed,
    Unresolved,
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1FactFieldResearchInput {
    pub field_id: String,
    pub state: ResourceStage1FactState,
    #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
    pub candidate_value: Option<Value>,
    pub candidate_sources: Vec<ResourceStage1FactSource>,
    pub completeness: ResourceStage1FactCompleteness,
    pub research_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceStage1VerificationReadAction {
    Context,
    ReadFieldPage {
        cursor: Option<String>,
        page_size: u16,
    },
    ReadClassificationPage {
        cursor: Option<String>,
        page_size: u16,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceStage1VerificationWriteAction {
    UpsertIdentityVerification {
        state: ResourceStage1VerificationState,
        #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
        suggested_identity: Option<Value>,
        sources: Vec<ResourceStage1FactSource>,
        note: Option<String>,
    },
    UpsertClassificationVerification {
        state: ResourceStage1VerificationState,
        suggested_classification_id: Option<String>,
        sources: Vec<ResourceStage1FactSource>,
        note: Option<String>,
    },
    UpsertFieldVerifications {
        fields: Vec<ResourceStage1FactFieldVerificationInput>,
    },
    Finalize {
        verification_verdict: ResourceStage1VerificationVerdict,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1FactFieldVerificationInput {
    pub field_id: String,
    pub state: ResourceStage1VerificationState,
    #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
    pub verified_value: Option<Value>,
    pub sources: Vec<ResourceStage1FactSource>,
    pub issues: Vec<ResourceStage1VerificationIssue>,
    pub note: Option<String>,
}

/// This context crosses only the protected Python-to-Rust host gateway. It is
/// deliberately not TypeScript-exported and must not be placed in prompts,
/// public run snapshots, ordinary logs, or model tool parameters.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1ToolContext {
    pub owner_id: String,
    pub session_id: String,
    pub generation: u64,
    pub binding_id: String,
    pub public_run_id: String,
    pub target_id: String,
    pub stage: ResourceStage1RunBindingStage,
    pub private_token: String,
    pub source_fence_sha256: String,
    pub idempotency_key: String,
    pub expires_at_unix_ms: u64,
}

/// Explicit host-only wrapper. Keeping it separate from `ResourceStage1ToolRequest`
/// makes it impossible for an untrusted tool argument to impersonate a session.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1TrustedToolCall {
    pub context: ResourceStage1ToolContext,
    pub request: ResourceStage1ToolRequest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1ToolResultDisposition {
    Applied,
    Replayed,
    RevisionConflict,
    ValidationFailed,
    Forbidden,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1ToolReceipt {
    pub receipt_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub current_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub written_row_count: u64,
    pub agent_finalized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1ToolValidationIssue {
    pub code: String,
    pub message: String,
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub blocking_component: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub expected_value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub repair_hint_code: Option<String>,
}

/// Read pages are server-generated and intentionally generic: the fixed tool
/// request contract controls what may be read, while the frozen session schema
/// controls every returned data value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1ToolReadPage {
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub entries: Vec<Value>,
    pub next_cursor: Option<String>,
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1ToolResult {
    pub tool: ResourceStage1ToolName,
    pub disposition: ResourceStage1ToolResultDisposition,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub current_revision: u64,
    pub receipt: Option<ResourceStage1ToolReceipt>,
    pub issues: Vec<ResourceStage1ToolValidationIssue>,
    pub read_page: Option<ResourceStage1ToolReadPage>,
}

impl ResourceStage1ToolRequest {
    #[must_use]
    pub const fn tool_name(&self) -> ResourceStage1ToolName {
        self.action.tool_name()
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.base_revision == 0 {
            return Err(invalid(
                "resource_stage1_tool_request.base_revision",
                "must be positive",
            ));
        }
        self.action.validate()
    }
}

impl ResourceStage1BoundaryReadAction {
    fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Context => Ok(()),
            Self::InspectDirectory {
                node_ref,
                cursor,
                page_size,
            } => {
                validate_identifier("resource_stage1_boundary_read.node_ref", node_ref)?;
                validate_page(
                    "resource_stage1_boundary_read",
                    cursor.as_deref(),
                    *page_size,
                )
            }
            Self::InspectGroupPage {
                group_id,
                cursor,
                page_size,
            } => {
                validate_identifier("resource_stage1_boundary_read.group_id", group_id)?;
                validate_page(
                    "resource_stage1_boundary_read",
                    cursor.as_deref(),
                    *page_size,
                )
            }
        }
    }
}

impl ResourceStage1BoundaryWriteAction {
    fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::UpsertCandidateBatch {
                draft_revision,
                candidates,
            } => {
                if *draft_revision == 0
                    || candidates.is_empty()
                    || candidates.len() > RESOURCE_STAGE1_MAX_CANDIDATES_PER_WRITE
                {
                    return Err(invalid(
                        "resource_stage1_boundary_write.candidates",
                        "requires one bounded positive-revision candidate batch",
                    ));
                }
                let mut keys = BTreeSet::new();
                let mut package_count = 0_usize;
                for candidate in candidates {
                    candidate.validate()?;
                    if !keys.insert(candidate.local_key.as_str()) {
                        return Err(invalid(
                            "resource_stage1_boundary_write.candidates",
                            "must use unique local keys",
                        ));
                    }
                    if candidate.candidate_value.target_kind
                        == ResourceStage1PendingResourceTargetKind::Package
                    {
                        package_count += 1;
                    }
                }
                if package_count > 1 {
                    return Err(invalid(
                        "resource_stage1_boundary_write.candidates.target_kind",
                        "must contain at most one package candidate",
                    ));
                }
                Ok(())
            }
            Self::RemoveCandidateBatch {
                draft_revision,
                candidate_local_keys,
            } => {
                if *draft_revision == 0
                    || candidate_local_keys.is_empty()
                    || candidate_local_keys.len() > RESOURCE_STAGE1_MAX_CANDIDATES_PER_WRITE
                {
                    return Err(invalid(
                        "resource_stage1_boundary_write.candidate_local_keys",
                        "requires one bounded positive-revision key batch",
                    ));
                }
                validate_unique_identifiers(
                    "resource_stage1_boundary_write.candidate_local_keys",
                    candidate_local_keys,
                )
            }
            Self::Finalize { draft_revision } => {
                if *draft_revision == 0 {
                    return Err(invalid(
                        "resource_stage1_boundary_write.draft_revision",
                        "must be positive",
                    ));
                }
                Ok(())
            }
        }
    }
}

impl ResourceStage1CandidateDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage1_candidate_draft.local_key", &self.local_key)?;
        self.candidate_value.validate()
    }
}

impl ResourceStage1FactReadAction {
    fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Context => Ok(()),
            Self::ReadFieldPage { cursor, page_size }
            | Self::ReadClassificationPage { cursor, page_size } => {
                validate_page("resource_stage1_fact_read", cursor.as_deref(), *page_size)
            }
        }
    }
}

impl ResourceStage1FactWriteAction {
    fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::SubmitFactRow {
                identity_state,
                identity_candidate,
                fields,
                classification_state,
                classification_id,
            } => {
                Self::UpsertIdentity {
                    state: *identity_state,
                    identity_candidate: identity_candidate.clone(),
                }
                .validate()?;
                Self::UpsertClassification {
                    state: *classification_state,
                    classification_id: classification_id.clone(),
                }
                .validate()?;
                if fields.len() > RESOURCE_STAGE1_MAX_FACT_FIELDS_PER_WRITE {
                    return Err(invalid(
                        "resource_stage1_fact_write.fields",
                        "exceeds the complete field-row limit",
                    ));
                }
                let mut field_ids = BTreeSet::new();
                for field in fields {
                    field.validate()?;
                    if !field_ids.insert(field.field_id.as_str()) {
                        return Err(invalid(
                            "resource_stage1_fact_write.fields",
                            "must use one input per field",
                        ));
                    }
                }
                Ok(())
            }
            Self::UpsertIdentity {
                state,
                identity_candidate,
            } => {
                if *state == ResourceStage1IdentityInputState::Confirmed
                    && identity_candidate.is_none()
                {
                    return Err(invalid(
                        "resource_stage1_fact_write.identity_candidate",
                        "is required for a confirmed identity",
                    ));
                }
                if let Some(candidate) = identity_candidate {
                    validate_json_object(
                        "resource_stage1_fact_write.identity_candidate",
                        candidate,
                    )?;
                }
                Ok(())
            }
            Self::UpsertClassification {
                classification_id, ..
            } => {
                let classification_id = classification_id.as_deref().ok_or_else(|| {
                    invalid(
                        "resource_stage1_fact_write.classification_id",
                        "is required as the selected dynamic classification candidate",
                    )
                })?;
                validate_identifier(
                    "resource_stage1_fact_write.classification_id",
                    classification_id,
                )
            }
            Self::UpsertFields { fields } => {
                if fields.is_empty() || fields.len() > RESOURCE_STAGE1_MAX_FACT_FIELDS_PER_WRITE {
                    return Err(invalid(
                        "resource_stage1_fact_write.fields",
                        "requires one bounded non-empty field batch",
                    ));
                }
                let mut field_ids = BTreeSet::new();
                for field in fields {
                    field.validate()?;
                    if !field_ids.insert(field.field_id.as_str()) {
                        return Err(invalid(
                            "resource_stage1_fact_write.fields",
                            "must use one input per field",
                        ));
                    }
                }
                Ok(())
            }
            Self::Finalize => Ok(()),
        }
    }
}

impl ResourceStage1FactFieldResearchInput {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_stage1_fact_field_research.field_id",
            &self.field_id,
        )?;
        if self.state == ResourceStage1FactState::Known && self.candidate_value.is_none() {
            return Err(invalid(
                "resource_stage1_fact_field_research.candidate_value",
                "is required for a known fact",
            ));
        }
        if self.state == ResourceStage1FactState::Known && self.candidate_sources.is_empty() {
            return Err(invalid(
                "resource_stage1_fact_field_research.candidate_sources",
                "requires at least one source for a known fact",
            ));
        }
        if let Some(value) = &self.candidate_value {
            validate_json("resource_stage1_fact_field_research.candidate_value", value)?;
        }
        validate_sources(
            "resource_stage1_fact_field_research.candidate_sources",
            &self.candidate_sources,
        )?;
        validate_optional_text(
            "resource_stage1_fact_field_research.research_note",
            self.research_note.as_deref(),
            16_384,
        )
    }
}

impl ResourceStage1VerificationReadAction {
    fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Context => Ok(()),
            Self::ReadFieldPage { cursor, page_size }
            | Self::ReadClassificationPage { cursor, page_size } => validate_page(
                "resource_stage1_verification_read",
                cursor.as_deref(),
                *page_size,
            ),
        }
    }
}

impl ResourceStage1VerificationWriteAction {
    fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::UpsertIdentityVerification {
                state,
                suggested_identity,
                sources,
                note,
            } => {
                if let Some(value) = suggested_identity {
                    validate_json_object(
                        "resource_stage1_verification_write.suggested_identity",
                        value,
                    )?;
                }
                if (*state != ResourceStage1VerificationState::Pending
                    || suggested_identity.is_some())
                    && sources.is_empty()
                {
                    return Err(invalid(
                        "resource_stage1_verification_write.identity_sources",
                        "requires at least one source for a verification result",
                    ));
                }
                validate_sources(
                    "resource_stage1_verification_write.identity_sources",
                    sources,
                )?;
                validate_optional_text(
                    "resource_stage1_verification_write.identity_note",
                    note.as_deref(),
                    16_384,
                )
            }
            Self::UpsertClassificationVerification {
                state,
                suggested_classification_id,
                sources,
                note,
            } => {
                if *state == ResourceStage1VerificationState::Confirmed
                    && suggested_classification_id.is_some()
                {
                    return Err(invalid(
                        "resource_stage1_verification_write.suggested_classification_id",
                        "must be absent when the existing classification is confirmed",
                    ));
                }
                if let Some(classification_id) = suggested_classification_id {
                    validate_identifier(
                        "resource_stage1_verification_write.suggested_classification_id",
                        classification_id,
                    )?;
                }
                if (*state != ResourceStage1VerificationState::Pending
                    || suggested_classification_id.is_some())
                    && sources.is_empty()
                {
                    return Err(invalid(
                        "resource_stage1_verification_write.classification_sources",
                        "requires at least one source for a verification result",
                    ));
                }
                validate_sources(
                    "resource_stage1_verification_write.classification_sources",
                    sources,
                )?;
                validate_optional_text(
                    "resource_stage1_verification_write.classification_note",
                    note.as_deref(),
                    16_384,
                )
            }
            Self::UpsertFieldVerifications { fields } => {
                if fields.is_empty() || fields.len() > RESOURCE_STAGE1_MAX_FACT_FIELDS_PER_WRITE {
                    return Err(invalid(
                        "resource_stage1_verification_write.fields",
                        "requires one bounded non-empty field batch",
                    ));
                }
                let mut field_ids = BTreeSet::new();
                for field in fields {
                    field.validate()?;
                    if !field_ids.insert(field.field_id.as_str()) {
                        return Err(invalid(
                            "resource_stage1_verification_write.fields",
                            "must use one input per field",
                        ));
                    }
                }
                Ok(())
            }
            Self::Finalize { .. } => Ok(()),
        }
    }
}

impl ResourceStage1FactFieldVerificationInput {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_stage1_fact_field_verification.field_id",
            &self.field_id,
        )?;
        if let Some(value) = &self.verified_value {
            validate_json(
                "resource_stage1_fact_field_verification.verified_value",
                value,
            )?;
        }
        if self.state == ResourceStage1VerificationState::Confirmed && self.verified_value.is_none()
        {
            return Err(invalid(
                "resource_stage1_fact_field_verification.verified_value",
                "is required when a field verification is confirmed",
            ));
        }
        let source_free_null_result = self.state != ResourceStage1VerificationState::Pending
            && self.verified_value.is_none()
            && self.sources.is_empty();
        if source_free_null_result {
            if self.state != ResourceStage1VerificationState::NeedsReview {
                return Err(invalid(
                    "resource_stage1_fact_field_verification.state",
                    "must be needs_review for a source-free null result",
                ));
            }
            if self.issues.is_empty() && self.note.is_none() {
                return Err(invalid(
                    "resource_stage1_fact_field_verification.issues",
                    "requires at least one issue or note for a source-free null result",
                ));
            }
        }
        validate_sources(
            "resource_stage1_fact_field_verification.sources",
            &self.sources,
        )?;
        if self.issues.len() > RESOURCE_STAGE1_MAX_VERIFICATION_ISSUES {
            return Err(invalid(
                "resource_stage1_fact_field_verification.issues",
                "exceeds the issue limit",
            ));
        }
        for issue in &self.issues {
            issue.validate()?;
        }
        validate_optional_text(
            "resource_stage1_fact_field_verification.note",
            self.note.as_deref(),
            16_384,
        )
    }
}

impl ResourceStage1ToolContext {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage1_tool_context.owner_id", &self.owner_id)?;
        validate_identifier("resource_stage1_tool_context.session_id", &self.session_id)?;
        validate_identifier("resource_stage1_tool_context.binding_id", &self.binding_id)?;
        validate_identifier(
            "resource_stage1_tool_context.public_run_id",
            &self.public_run_id,
        )?;
        validate_identifier("resource_stage1_tool_context.target_id", &self.target_id)?;
        validate_identifier(
            "resource_stage1_tool_context.idempotency_key",
            &self.idempotency_key,
        )?;
        if self.generation == 0 || self.expires_at_unix_ms == 0 {
            return Err(invalid(
                "resource_stage1_tool_context",
                "requires positive generation and expiry",
            ));
        }
        if self.private_token.is_empty()
            || self.private_token.len() > 2_048
            || self.private_token.contains('\0')
        {
            return Err(invalid(
                "resource_stage1_tool_context.private_token",
                "must be a bounded opaque token",
            ));
        }
        validate_sha256(
            "resource_stage1_tool_context.source_fence_sha256",
            &self.source_fence_sha256,
        )
    }
}

impl ResourceStage1TrustedToolCall {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.request.validate()?;
        if self.context.stage != self.request.action.binding_stage() {
            return Err(invalid(
                "resource_stage1_trusted_tool_call.stage",
                "does not match the fixed tool stage",
            ));
        }
        Ok(())
    }
}

impl ResourceStage1ToolReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.current_revision == 0 {
            return Err(invalid(
                "resource_stage1_tool_receipt.current_revision",
                "must be positive",
            ));
        }
        validate_sha256(
            "resource_stage1_tool_receipt.receipt_sha256",
            &self.receipt_sha256,
        )
    }
}

impl ResourceStage1ToolValidationIssue {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage1_tool_validation_issue.code", &self.code)?;
        validate_optional_text(
            "resource_stage1_tool_validation_issue.path",
            self.path.as_deref(),
            512,
        )?;
        validate_optional_text(
            "resource_stage1_tool_validation_issue.blocking_component",
            self.blocking_component.as_deref(),
            512,
        )?;
        if let Some(expected_value) = self.expected_value.as_ref() {
            validate_json(
                "resource_stage1_tool_validation_issue.expected_value",
                expected_value,
            )?;
        }
        if let Some(repair_hint_code) = self.repair_hint_code.as_deref() {
            validate_identifier(
                "resource_stage1_tool_validation_issue.repair_hint_code",
                repair_hint_code,
            )?;
        }
        validate_text(
            "resource_stage1_tool_validation_issue.message",
            &self.message,
            4_096,
        )
    }
}

impl ResourceStage1ToolReadPage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.entries.len() > RESOURCE_STAGE1_TOOL_MAX_RESULT_ITEMS {
            return Err(invalid(
                "resource_stage1_tool_read_page.entries",
                "exceeds the result limit",
            ));
        }
        for entry in &self.entries {
            validate_json("resource_stage1_tool_read_page.entries", entry)?;
        }
        if let Some(cursor) = &self.next_cursor {
            validate_identifier("resource_stage1_tool_read_page.next_cursor", cursor)?;
        }
        if self.complete != self.next_cursor.is_none() {
            return Err(invalid(
                "resource_stage1_tool_read_page",
                "complete must agree with the next cursor",
            ));
        }
        Ok(())
    }
}

impl ResourceStage1ToolResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.current_revision == 0 || self.issues.len() > RESOURCE_STAGE1_MAX_VERIFICATION_ISSUES
        {
            return Err(invalid(
                "resource_stage1_tool_result",
                "contains invalid revision or issue count",
            ));
        }
        for issue in &self.issues {
            issue.validate()?;
        }
        if let Some(receipt) = &self.receipt {
            receipt.validate()?;
        }
        if let Some(page) = &self.read_page {
            page.validate()?;
        }
        if matches!(
            self.disposition,
            ResourceStage1ToolResultDisposition::Applied
                | ResourceStage1ToolResultDisposition::Replayed
        ) && self.receipt.is_none()
            && self.read_page.is_none()
        {
            return Err(invalid(
                "resource_stage1_tool_result",
                "a successful result requires a receipt or read page",
            ));
        }
        Ok(())
    }
}

fn validate_sources(
    field: &'static str,
    sources: &[ResourceStage1FactSource],
) -> Result<(), ContractValidationError> {
    if sources.len() > RESOURCE_STAGE1_MAX_SOURCE_ENTRIES {
        return Err(invalid(field, "exceeds the source limit"));
    }
    let mut locators = BTreeSet::new();
    for source in sources {
        source.validate()?;
        if !locators.insert(source.locator.as_str()) {
            return Err(invalid(field, "must not repeat a source locator"));
        }
    }
    Ok(())
}

fn validate_page(
    field: &'static str,
    cursor: Option<&str>,
    page_size: u16,
) -> Result<(), ContractValidationError> {
    if page_size == 0 || page_size > RESOURCE_STAGE1_TOOL_MAX_PAGE_SIZE {
        return Err(invalid(field, "uses an invalid page size"));
    }
    if let Some(cursor) = cursor {
        validate_identifier(field, cursor)?;
    }
    Ok(())
}

fn validate_unique_identifiers(
    field: &'static str,
    values: &[String],
) -> Result<(), ContractValidationError> {
    let mut seen = BTreeSet::new();
    for value in values {
        validate_identifier(field, value)?;
        if !seen.insert(value.as_str()) {
            return Err(invalid(field, "must use unique identifiers"));
        }
    }
    Ok(())
}

fn validate_optional_text(
    field: &'static str,
    value: Option<&str>,
    maximum_chars: usize,
) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        validate_text(field, value, maximum_chars)?;
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    maximum_chars: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.chars().count() > maximum_chars || value.contains('\0') {
        return Err(invalid(field, "must be non-empty bounded text without NUL"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn request() -> ResourceStage1ToolRequest {
        ResourceStage1ToolRequest {
            base_revision: 1,
            action: ResourceStage1ToolAction::FactWrite(
                ResourceStage1FactWriteAction::UpsertIdentity {
                    state: ResourceStage1IdentityInputState::Confirmed,
                    identity_candidate: Some(json!({"name": "Example"})),
                },
            ),
        }
    }

    fn boundary_candidate(
        local_key: &str,
        target_kind: ResourceStage1PendingResourceTargetKind,
    ) -> ResourceStage1CandidateDraft {
        ResourceStage1CandidateDraft {
            local_key: local_key.to_owned(),
            candidate_value: ResourceStage1CandidateValue {
                target_kind,
                parent_candidate_ref: None,
                mechanical_label: format!("Candidate {local_key}"),
                relation: crate::ResourceStage1PendingResourceRelation::Standalone,
                containing_group: None,
                source_node_refs: vec![format!("node-{local_key}")],
                component_refs: Vec::new(),
                attachment_refs: Vec::new(),
                excluded_refs: Vec::new(),
                snapshot_selectors: Vec::new(),
                boundary_state: crate::ResourceStage1BoundaryState::Ready,
                boundary_note: None,
            },
        }
    }

    #[test]
    fn model_requests_cannot_select_a_stage_or_context() {
        request().validate().expect("valid model request");
        assert_eq!(request().tool_name(), ResourceStage1ToolName::FactWrite);
    }

    #[test]
    fn boundary_write_rejects_more_than_one_package_in_a_batch() {
        let action = ResourceStage1BoundaryWriteAction::UpsertCandidateBatch {
            draft_revision: 1,
            candidates: vec![
                boundary_candidate(
                    "package-one",
                    ResourceStage1PendingResourceTargetKind::Package,
                ),
                boundary_candidate(
                    "package-two",
                    ResourceStage1PendingResourceTargetKind::Package,
                ),
            ],
        };

        assert_eq!(
            action
                .validate()
                .expect_err("one draft cannot accept two package candidates")
                .field(),
            "resource_stage1_boundary_write.candidates.target_kind"
        );
    }

    #[test]
    fn boundary_write_allows_item_only_incremental_batches() {
        ResourceStage1BoundaryWriteAction::UpsertCandidateBatch {
            draft_revision: 1,
            candidates: vec![boundary_candidate(
                "item-one",
                ResourceStage1PendingResourceTargetKind::Item,
            )],
        }
        .validate()
        .expect("a later item-only batch need not repeat the package candidate");
    }

    #[test]
    fn trusted_context_cannot_cross_fixed_stage_boundary() {
        let call = ResourceStage1TrustedToolCall {
            context: ResourceStage1ToolContext {
                owner_id: "owner-1".to_owned(),
                session_id: "session-1".to_owned(),
                generation: 1,
                binding_id: "binding-1".to_owned(),
                public_run_id: "run-1".to_owned(),
                target_id: "target-1".to_owned(),
                stage: ResourceStage1RunBindingStage::Verification,
                private_token: "opaque-token".to_owned(),
                source_fence_sha256: DIGEST.to_owned(),
                idempotency_key: "tool-call-1".to_owned(),
                expires_at_unix_ms: 1,
            },
            request: request(),
        };
        assert!(call.validate().is_err());
    }

    #[test]
    fn known_classification_requires_an_explicit_choice() {
        let action = ResourceStage1FactWriteAction::UpsertClassification {
            state: ResourceStage1ClassificationState::Known,
            classification_id: None,
        };
        assert!(action.validate().is_err());
    }

    #[test]
    fn known_research_field_requires_a_source() {
        let known = ResourceStage1FactFieldResearchInput {
            field_id: "standard_name".to_owned(),
            state: ResourceStage1FactState::Known,
            candidate_value: Some(json!("Example")),
            candidate_sources: Vec::new(),
            completeness: ResourceStage1FactCompleteness::Complete,
            research_note: None,
        };
        assert_eq!(
            known
                .validate()
                .expect_err("known facts need evidence")
                .field(),
            "resource_stage1_fact_field_research.candidate_sources"
        );

        for state in [
            ResourceStage1FactState::Unresolved,
            ResourceStage1FactState::Conflict,
        ] {
            let unresolved = ResourceStage1FactFieldResearchInput {
                state,
                candidate_value: None,
                completeness: ResourceStage1FactCompleteness::Unknown,
                ..known.clone()
            };
            unresolved
                .validate()
                .expect("unresolved and conflicting facts may have no source");
        }
    }

    #[test]
    fn verification_result_shape_preserves_dynamic_field_evidence_policy() {
        let identity = ResourceStage1VerificationWriteAction::UpsertIdentityVerification {
            state: ResourceStage1VerificationState::Confirmed,
            suggested_identity: None,
            sources: Vec::new(),
            note: None,
        };
        assert_eq!(
            identity
                .validate()
                .expect_err("identity result needs evidence")
                .field(),
            "resource_stage1_verification_write.identity_sources"
        );

        let classification =
            ResourceStage1VerificationWriteAction::UpsertClassificationVerification {
                state: ResourceStage1VerificationState::NeedsReview,
                suggested_classification_id: Some("resource.game".to_owned()),
                sources: Vec::new(),
                note: None,
            };
        assert_eq!(
            classification
                .validate()
                .expect_err("classification result needs evidence")
                .field(),
            "resource_stage1_verification_write.classification_sources"
        );

        let field = ResourceStage1FactFieldVerificationInput {
            field_id: "standard_name".to_owned(),
            state: ResourceStage1VerificationState::Confirmed,
            verified_value: None,
            sources: Vec::new(),
            issues: Vec::new(),
            note: None,
        };
        assert_eq!(
            field
                .validate()
                .expect_err("confirmed fields need a value")
                .field(),
            "resource_stage1_fact_field_verification.verified_value"
        );

        let confirmed_without_source = ResourceStage1FactFieldVerificationInput {
            verified_value: Some(serde_json::json!("Example")),
            ..field.clone()
        };
        confirmed_without_source
            .validate()
            .expect("the frozen field contract decides whether evidence is required");

        let evidence_free_unknown = ResourceStage1FactFieldVerificationInput {
            state: ResourceStage1VerificationState::NeedsReview,
            verified_value: None,
            issues: vec![ResourceStage1VerificationIssue {
                code: "not_found".to_owned(),
                message: "No supportable value was found.".to_owned(),
            }],
            ..field.clone()
        };
        evidence_free_unknown
            .validate()
            .expect("an explained evidence-free needs-review result is structurally valid");

        let unexplained_unknown = ResourceStage1FactFieldVerificationInput {
            issues: Vec::new(),
            ..evidence_free_unknown
        };
        assert_eq!(
            unexplained_unknown
                .validate()
                .expect_err("an evidence-free result needs an issue or note")
                .field(),
            "resource_stage1_fact_field_verification.issues"
        );

        let pending = ResourceStage1VerificationWriteAction::UpsertIdentityVerification {
            state: ResourceStage1VerificationState::Pending,
            suggested_identity: None,
            sources: Vec::new(),
            note: None,
        };
        pending
            .validate()
            .expect("a pending verification without a result may have no source");
    }

    #[test]
    fn stage1_repair_tool_validation_issue_fields_are_backward_compatible_and_preserve_null() {
        let legacy: ResourceStage1ToolValidationIssue = serde_json::from_value(json!({
            "code": "legacy_validation",
            "message": "Legacy validation message.",
            "path": null
        }))
        .expect("legacy issue shape remains readable");
        let encoded_legacy = serde_json::to_value(&legacy).expect("legacy issue serializes");
        assert!(encoded_legacy.get("blocking_component").is_none());

        let repair = ResourceStage1ToolValidationIssue {
            code: "confirmed_identity_suggestion_mismatch".to_owned(),
            message: "Use the canonical confirmed identity shape.".to_owned(),
            path: Some("action.suggested_identity".to_owned()),
            blocking_component: Some("identity".to_owned()),
            expected_value: Some(Value::Null),
            repair_hint_code: Some("use_null_for_confirmed_identity".to_owned()),
        };
        repair.validate().expect("host repair issue is valid");
        let encoded_repair = serde_json::to_value(&repair).expect("repair issue serializes");
        assert_eq!(encoded_repair.get("expected_value"), Some(&Value::Null));
    }
}
