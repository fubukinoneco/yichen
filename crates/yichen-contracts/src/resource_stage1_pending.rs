use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::resource_stage1_prompt::ResourceStage1DirectPromptCatalog;
use crate::resource_stage1_prompt::resource_stage1_direct_prompt_catalog_sha256;
use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, RESOURCE_INDEX_MAX_CLASSIFICATION_DEFINITIONS,
    ResourceIndexClassificationDefinition, ResourceIndexPipelineFieldContract,
    validate_resource_index_classification_definitions,
};

/// Maximum number of rows a Stage 1 write action can carry. The storage layer
/// uses the same bound for node/reference collections.
pub const RESOURCE_STAGE1_MAX_CANDIDATES_PER_WRITE: usize = 64;
pub const RESOURCE_STAGE1_MAX_REFERENCE_ITEMS: usize = 64;
pub const RESOURCE_STAGE1_MAX_FACT_FIELDS_PER_WRITE: usize = 128;
pub const RESOURCE_STAGE1_MAX_FIELD_CATALOG_ENTRIES: usize = 512;
pub const RESOURCE_STAGE1_MAX_SOURCE_ENTRIES: usize = 64;
pub const RESOURCE_STAGE1_MAX_VERIFICATION_ISSUES: usize = 64;
pub const RESOURCE_STAGE1_MAX_JSON_BYTES: usize = 1_048_576;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1SessionStage {
    Boundary,
    StructureReview,
    Research,
    Verification,
    Review,
    Publishing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1SessionStatus {
    Queued,
    Running,
    Waiting,
    Paused,
    Cancelling,
    Cancelled,
    Failed,
    SourceChanged,
    ReviewReady,
    Publishing,
    Published,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1ReviewAtomicity {
    PerItemWithGroupSummaryAfterAllComplete,
    WholeGroup,
}

/// One frozen resource-package generation. Mutable settings must never be
/// consulted to reinterpret this transport object after it has been created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1Session {
    pub session_id: String,
    pub owner_id: String,
    pub batch_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub engine_id: String,
    pub stage: ResourceStage1SessionStage,
    pub status: ResourceStage1SessionStatus,
    /// When a session is paused, this preserves whether an already submitted
    /// binding was running or the scheduler had not yet started the next one.
    /// It is cleared on resume so pause cannot silently rewrite task order.
    #[serde(default)]
    pub paused_from_status: Option<ResourceStage1SessionStatus>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub state_revision: u64,
    pub root_binding_sha256: String,
    pub source_fence_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub itemization_policy: Value,
    pub itemization_policy_sha256: String,
    pub field_catalog: Vec<ResourceIndexPipelineFieldContract>,
    pub field_catalog_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub classification_catalog_generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub scheme_revision: u64,
    pub classification_definitions: Vec<ResourceIndexClassificationDefinition>,
    pub classification_catalog_sha256: String,
    /// Complete A/B/C business-template snapshot.  The digest is retained for
    /// fast binding comparisons, while this payload makes recovery independent
    /// from later settings edits.
    pub direct_prompt_catalog: ResourceStage1DirectPromptCatalog,
    pub prompt_catalog_sha256: String,
    pub review_atomicity: ResourceStage1ReviewAtomicity,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub confirmed_draft_revision: Option<u64>,
    pub last_error_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1RunBindingStage {
    Boundary,
    Research,
    Verification,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1RunBindingState {
    Prepared,
    Submitted,
    Running,
    AgentFinalized,
    Confirmed,
    Cancelling,
    Cancelled,
    Failed,
    Superseded,
}

/// Binding between one long-running workbench run and one fixed Stage 1
/// target. `target_id` is always present; the boundary run uses the host's
/// deterministic package-root target identifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1RunBinding {
    pub binding_id: String,
    pub session_id: String,
    pub target_id: String,
    pub stage: ResourceStage1RunBindingStage,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub semantic_revision: u64,
    pub public_run_id: String,
    pub internal_job_id: String,
    pub input_sha256: String,
    pub prompt_sha256: String,
    pub private_token_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
    pub state: ResourceStage1RunBindingState,
    pub agent_finalize_sha256: Option<String>,
    pub workbench_terminal_state: Option<String>,
    pub workbench_error_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1PendingResourceVersionState {
    Draft,
    AgentFinalized,
    Confirmed,
    StructureReview,
    Superseded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1PendingResourceTargetKind {
    Package,
    Item,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1PendingResourceRelation {
    Standalone,
    Primary,
    Attachment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1BoundaryState {
    Ready,
    NeedsReview,
}

const fn default_resource_stage1_boundary_state() -> ResourceStage1BoundaryState {
    ResourceStage1BoundaryState::Ready
}

/// A bounded selector for a large homogeneous group. It refers only to a
/// snapshot already issued by the host; it is not a path expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1SnapshotSelector {
    pub snapshot_id: String,
    pub group_id: String,
    pub member_set_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub count: u64,
}

/// Full business structure for one candidate. It intentionally contains no
/// database table name, SQL expression, owner, run binding, or source path.
/// Depending on the caller, `parent_candidate_ref` is either a local action
/// key or an already-issued candidate ID; the trusted service resolves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1CandidateValue {
    pub target_kind: ResourceStage1PendingResourceTargetKind,
    pub parent_candidate_ref: Option<String>,
    pub mechanical_label: String,
    pub relation: ResourceStage1PendingResourceRelation,
    pub containing_group: Option<String>,
    pub source_node_refs: Vec<String>,
    pub component_refs: Vec<String>,
    pub attachment_refs: Vec<String>,
    pub excluded_refs: Vec<String>,
    pub snapshot_selectors: Vec<ResourceStage1SnapshotSelector>,
    /// A omitted value from a historical request remains `Ready`; new A-stage
    /// agents must set `NeedsReview` explicitly when a boundary is unresolved.
    #[serde(default = "default_resource_stage1_boundary_state")]
    pub boundary_state: ResourceStage1BoundaryState,
    pub boundary_note: Option<String>,
}

/// Persisted A-stage candidate row. Candidate IDs are generated by trusted
/// resource services rather than by the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1PendingResource {
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub candidate_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub draft_revision: u64,
    pub version_state: ResourceStage1PendingResourceVersionState,
    pub target_kind: ResourceStage1PendingResourceTargetKind,
    pub parent_candidate_id: Option<String>,
    pub mechanical_label: String,
    pub relation: ResourceStage1PendingResourceRelation,
    pub containing_group: Option<String>,
    pub source_node_refs: Vec<String>,
    pub component_refs: Vec<String>,
    pub attachment_refs: Vec<String>,
    pub excluded_refs: Vec<String>,
    pub snapshot_selectors: Vec<ResourceStage1SnapshotSelector>,
    pub boundary_state: ResourceStage1BoundaryState,
    pub boundary_note: Option<String>,
    pub source_fence_sha256: String,
    pub schema_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub schema_version: u64,
    pub writer_run_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub writer_revision: u64,
    pub row_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1IdentityState {
    Confirmed,
    Unresolved,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1ClassificationState {
    Known,
    Unresolved,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1ResearchStatus {
    NotStarted,
    Queued,
    Running,
    AgentFinalized,
    Confirmed,
    IdentityException,
    Failed,
    Cancelled,
    Superseded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1VerificationStatus {
    NotStarted,
    Queued,
    Running,
    AgentFinalized,
    Confirmed,
    NotApplicable,
    Failed,
    Cancelled,
    Superseded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1VerificationState {
    Pending,
    Confirmed,
    NeedsReview,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1VerificationVerdict {
    Confirmed,
    NeedsReview,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1ReviewKind {
    Normal,
    IdentityException,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1ReviewState {
    NotReady,
    Pending,
    Saved,
    Accepted,
    Denied,
    Superseded,
}

/// One B/C-shared target row. Model tools cannot write review or publication
/// columns; those are present only because the read and storage transports
/// need to project the complete pending state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1PendingFactTarget {
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub target_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_draft_revision: u64,
    pub target_kind: ResourceStage1PendingResourceTargetKind,
    pub identity_state: ResourceStage1IdentityState,
    #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
    pub identity_candidate: Option<Value>,
    /// Written only by B's identity action.  It distinguishes an explicit
    /// unresolved/conflict result from a target row that has not been
    /// researched yet.
    pub identity_research_revision_sha256: Option<String>,
    pub classification_state: ResourceStage1ClassificationState,
    pub classification_id: Option<String>,
    /// Written only by B's classification action for the same reason as the
    /// identity marker above.
    pub classification_research_revision_sha256: Option<String>,
    pub research_revision_sha256: Option<String>,
    pub research_status: ResourceStage1ResearchStatus,
    pub identity_verification: Option<ResourceStage1VerificationState>,
    /// C-stage result is stored separately from B's identity candidate. A
    /// verifier may confirm it without rewriting it, or attach a suggested
    /// replacement for the later human decision.
    #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
    pub identity_verification_candidate: Option<Value>,
    pub identity_verification_sources: Vec<ResourceStage1FactSource>,
    pub identity_verification_note: Option<String>,
    pub classification_verification: Option<ResourceStage1VerificationState>,
    pub classification_verification_id: Option<String>,
    pub classification_verification_sources: Vec<ResourceStage1FactSource>,
    pub classification_verification_note: Option<String>,
    pub verification_verdict: Option<ResourceStage1VerificationVerdict>,
    pub verification_revision_sha256: Option<String>,
    pub verification_status: ResourceStage1VerificationStatus,
    pub review_kind: ResourceStage1ReviewKind,
    pub review_state: ResourceStage1ReviewState,
    pub operator_decision_ref: Option<String>,
    pub reviewed_record_sha256: Option<String>,
    pub writer_research_run_id: Option<String>,
    pub writer_verification_run_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub row_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1FactState {
    Known,
    Unresolved,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1FactCompleteness {
    Complete,
    Partial,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1FactSourceKind {
    Official,
    Primary,
    Catalog,
    Reference,
    Archive,
    SearchResult,
    UserProvided,
    /// The model's own retained knowledge. This is temporary review metadata
    /// and is removed when the user approves the Stage 1 fact row.
    Llm,
}

/// Provenance is intentionally a closed, bounded field-level structure. It
/// does not contain claims about the workbench's internal search mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1FactSource {
    pub kind: ResourceStage1FactSourceKind,
    pub locator: String,
    pub title: String,
    pub support_summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1VerificationIssue {
    pub code: String,
    pub message: String,
}

/// One pending field contains both B's candidate and C's independently
/// written result. C corrections never overwrite B's candidate value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1PendingFactField {
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub target_id: String,
    pub field_id: String,
    pub field_contract_sha256: String,
    pub research_state: ResourceStage1FactState,
    #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
    pub candidate_value: Option<Value>,
    pub candidate_sources: Vec<ResourceStage1FactSource>,
    pub completeness: ResourceStage1FactCompleteness,
    pub research_note: Option<String>,
    pub research_revision_sha256: Option<String>,
    pub verification_state: ResourceStage1VerificationState,
    #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
    pub verified_value: Option<Value>,
    pub verification_sources: Vec<ResourceStage1FactSource>,
    pub verification_issues: Vec<ResourceStage1VerificationIssue>,
    pub verification_note: Option<String>,
    pub verification_revision_sha256: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub row_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceStage1OperatorDecision {
    Structure {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        source_draft_revision: u64,
        structure_decisions: Vec<ResourceStage1StructureDecision>,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        operator_revision: u64,
    },
    Fact {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        confirmed_draft_revision: u64,
        identity_decision: ResourceStage1IdentityDecision,
        classification_decision: ResourceStage1ClassificationDecision,
        field_decisions: Vec<ResourceStage1FieldDecision>,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        operator_revision: u64,
        reviewed_record_sha256: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "action", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceStage1StructureDecision {
    Keep {
        candidate_id: String,
    },
    Replace {
        candidate_id: String,
        candidate_value: ResourceStage1CandidateValue,
    },
    Exclude {
        candidate_id: String,
    },
    Add {
        decision_local_key: String,
        candidate_value: ResourceStage1CandidateValue,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceStage1IdentityDecision {
    UseResearch,
    Replace {
        #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
        value: Value,
    },
    Unresolved,
    Exception,
    Reject,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceStage1ClassificationDecision {
    UseResearch,
    Replace { classification_id: String },
    Unresolved,
    Reject,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1FieldDecision {
    pub field_id: String,
    pub decision: ResourceStage1FieldDecisionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ResourceStage1FieldDecisionKind {
    UseResearch,
    UseVerification,
    Replace {
        #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
        value: Value,
    },
    NotAvailable,
    Exception,
    Unresolved,
    Reject,
}

pub const RESOURCE_STRUCTURE_TASK_ENGINE_ID: &str = "resource.structure_task.v2";

impl ResourceStage1Session {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage1_session.session_id", &self.session_id)?;
        validate_identifier("resource_stage1_session.owner_id", &self.owner_id)?;
        validate_identifier("resource_stage1_session.batch_id", &self.batch_id)?;
        validate_identifier("resource_stage1_session.engine_id", &self.engine_id)?;
        if self.resource_id == 0
            || self.generation == 0
            || self.state_revision == 0
            || self.classification_catalog_generation == 0
            || self.scheme_revision == 0
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
            || self.field_catalog.len() > RESOURCE_STAGE1_MAX_FIELD_CATALOG_ENTRIES
            || self.classification_definitions.len() > RESOURCE_INDEX_MAX_CLASSIFICATION_DEFINITIONS
            || !self.itemization_policy.is_object()
        {
            return Err(invalid(
                "resource_stage1_session",
                "contains invalid generation, frozen catalog, or timestamps",
            ));
        }
        match (self.status, self.paused_from_status) {
            (
                ResourceStage1SessionStatus::Paused,
                Some(
                    ResourceStage1SessionStatus::Queued
                    | ResourceStage1SessionStatus::Running
                    | ResourceStage1SessionStatus::Waiting
                    | ResourceStage1SessionStatus::ReviewReady
                    | ResourceStage1SessionStatus::Publishing,
                ),
            ) => {}
            (status, None) if status != ResourceStage1SessionStatus::Paused => {}
            _ => {
                return Err(invalid(
                    "resource_stage1_session.paused_from_status",
                    "must preserve one resumable status only while paused",
                ));
            }
        }
        validate_json(
            "resource_stage1_session.itemization_policy",
            &self.itemization_policy,
        )?;
        validate_sha256(
            "resource_stage1_session.root_binding_sha256",
            &self.root_binding_sha256,
        )?;
        validate_sha256(
            "resource_stage1_session.source_fence_sha256",
            &self.source_fence_sha256,
        )?;
        validate_sha256(
            "resource_stage1_session.itemization_policy_sha256",
            &self.itemization_policy_sha256,
        )?;
        validate_sha256(
            "resource_stage1_session.field_catalog_sha256",
            &self.field_catalog_sha256,
        )?;
        validate_sha256(
            "resource_stage1_session.classification_catalog_sha256",
            &self.classification_catalog_sha256,
        )?;
        validate_sha256(
            "resource_stage1_session.prompt_catalog_sha256",
            &self.prompt_catalog_sha256,
        )?;
        if self.prompt_catalog_sha256
            != resource_stage1_direct_prompt_catalog_sha256(&self.direct_prompt_catalog)?
        {
            return Err(invalid(
                "resource_stage1_session.prompt_catalog_sha256",
                "does not match the frozen direct prompt catalog",
            ));
        }
        for field in &self.field_catalog {
            field.validate()?;
        }
        ensure_unique_ids(
            "resource_stage1_session.field_catalog",
            self.field_catalog
                .iter()
                .map(|field| field.field_id.as_str()),
        )?;
        if self.engine_id == RESOURCE_STRUCTURE_TASK_ENGINE_ID {
            if !self.field_catalog.is_empty()
                || !self.classification_definitions.is_empty()
                || !matches!(
                    self.stage,
                    ResourceStage1SessionStage::Boundary
                        | ResourceStage1SessionStage::StructureReview
                        | ResourceStage1SessionStage::Publishing
                )
            {
                return Err(invalid(
                    "resource_stage1_session",
                    "structure tasks cannot carry fact catalogs or enter fact stages",
                ));
            }
        } else {
            validate_resource_index_classification_definitions(&self.classification_definitions)?;
        }
        self.direct_prompt_catalog.validate()?;
        if self
            .confirmed_draft_revision
            .is_some_and(|revision| revision == 0)
        {
            return Err(invalid(
                "resource_stage1_session.confirmed_draft_revision",
                "must be positive when present",
            ));
        }
        validate_optional_error_code(
            "resource_stage1_session.last_error_code",
            self.last_error_code.as_deref(),
        )
    }
}

impl ResourceStage1RunBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage1_run_binding.binding_id", &self.binding_id)?;
        validate_identifier("resource_stage1_run_binding.session_id", &self.session_id)?;
        validate_identifier("resource_stage1_run_binding.target_id", &self.target_id)?;
        validate_identifier(
            "resource_stage1_run_binding.public_run_id",
            &self.public_run_id,
        )?;
        validate_identifier(
            "resource_stage1_run_binding.internal_job_id",
            &self.internal_job_id,
        )?;
        if self.semantic_revision == 0
            || self.expires_at_unix_ms == 0
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
        {
            return Err(invalid(
                "resource_stage1_run_binding",
                "contains invalid revisions or timestamps",
            ));
        }
        validate_sha256(
            "resource_stage1_run_binding.input_sha256",
            &self.input_sha256,
        )?;
        validate_sha256(
            "resource_stage1_run_binding.prompt_sha256",
            &self.prompt_sha256,
        )?;
        validate_sha256(
            "resource_stage1_run_binding.private_token_sha256",
            &self.private_token_sha256,
        )?;
        if let Some(digest) = &self.agent_finalize_sha256 {
            validate_sha256("resource_stage1_run_binding.agent_finalize_sha256", digest)?;
        }
        if matches!(
            self.state,
            ResourceStage1RunBindingState::AgentFinalized
                | ResourceStage1RunBindingState::Confirmed
        ) && self.agent_finalize_sha256.is_none()
        {
            return Err(invalid(
                "resource_stage1_run_binding.agent_finalize_sha256",
                "is required after agent finalization",
            ));
        }
        match self.workbench_terminal_state.as_deref() {
            None | Some("succeeded") | Some("failed") | Some("cancelled") => {}
            Some(_) => {
                return Err(invalid(
                    "resource_stage1_run_binding.workbench_terminal_state",
                    "must be a recognized workbench terminal state",
                ));
            }
        }
        if self.state == ResourceStage1RunBindingState::Confirmed
            && self.workbench_terminal_state.as_deref() != Some("succeeded")
        {
            return Err(invalid(
                "resource_stage1_run_binding.workbench_terminal_state",
                "must be succeeded when a binding is confirmed",
            ));
        }
        validate_optional_error_code(
            "resource_stage1_run_binding.workbench_error_code",
            self.workbench_error_code.as_deref(),
        )
    }
}

impl ResourceStage1SnapshotSelector {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_stage1_snapshot_selector.snapshot_id",
            &self.snapshot_id,
        )?;
        validate_identifier("resource_stage1_snapshot_selector.group_id", &self.group_id)?;
        validate_sha256(
            "resource_stage1_snapshot_selector.member_set_sha256",
            &self.member_set_sha256,
        )?;
        if self.count == 0 {
            return Err(invalid(
                "resource_stage1_snapshot_selector.count",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceStage1CandidateValue {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(parent) = &self.parent_candidate_ref {
            validate_identifier("resource_stage1_candidate.parent_candidate_ref", parent)?;
        }
        validate_text(
            "resource_stage1_candidate.mechanical_label",
            &self.mechanical_label,
            1_024,
        )?;
        validate_optional_text(
            "resource_stage1_candidate.containing_group",
            self.containing_group.as_deref(),
            128,
        )?;
        validate_reference_list(
            "resource_stage1_candidate.source_node_refs",
            &self.source_node_refs,
            true,
        )?;
        validate_reference_list(
            "resource_stage1_candidate.component_refs",
            &self.component_refs,
            false,
        )?;
        validate_reference_list(
            "resource_stage1_candidate.attachment_refs",
            &self.attachment_refs,
            false,
        )?;
        validate_reference_list(
            "resource_stage1_candidate.excluded_refs",
            &self.excluded_refs,
            false,
        )?;
        ensure_disjoint_references(
            &self.component_refs,
            &self.attachment_refs,
            &self.excluded_refs,
        )?;
        if self.snapshot_selectors.len() > RESOURCE_STAGE1_MAX_REFERENCE_ITEMS {
            return Err(invalid(
                "resource_stage1_candidate.snapshot_selectors",
                "exceeds the selector limit",
            ));
        }
        let mut selectors = BTreeSet::new();
        for selector in &self.snapshot_selectors {
            selector.validate()?;
            if !selectors.insert((selector.snapshot_id.as_str(), selector.group_id.as_str())) {
                return Err(invalid(
                    "resource_stage1_candidate.snapshot_selectors",
                    "must not repeat a snapshot group",
                ));
            }
        }
        validate_optional_text(
            "resource_stage1_candidate.boundary_note",
            self.boundary_note.as_deref(),
            16_384,
        )?;
        if self.boundary_state == ResourceStage1BoundaryState::NeedsReview
            && self
                .boundary_note
                .as_deref()
                .is_none_or(|note| note.trim().is_empty())
        {
            return Err(invalid(
                "resource_stage1_candidate.boundary_note",
                "is required when the boundary needs review",
            ));
        }
        if self.target_kind == ResourceStage1PendingResourceTargetKind::Package
            && self.parent_candidate_ref.is_some()
        {
            return Err(invalid(
                "resource_stage1_candidate.parent_candidate_ref",
                "a package candidate cannot have a parent",
            ));
        }
        if self.relation == ResourceStage1PendingResourceRelation::Attachment
            && self.parent_candidate_ref.is_none()
        {
            return Err(invalid(
                "resource_stage1_candidate.parent_candidate_ref",
                "an attachment must name its parent candidate",
            ));
        }
        Ok(())
    }
}

impl ResourceStage1PendingResource {
    pub fn candidate_value(&self) -> ResourceStage1CandidateValue {
        ResourceStage1CandidateValue {
            target_kind: self.target_kind,
            parent_candidate_ref: self.parent_candidate_id.clone(),
            mechanical_label: self.mechanical_label.clone(),
            relation: self.relation,
            containing_group: self.containing_group.clone(),
            source_node_refs: self.source_node_refs.clone(),
            component_refs: self.component_refs.clone(),
            attachment_refs: self.attachment_refs.clone(),
            excluded_refs: self.excluded_refs.clone(),
            snapshot_selectors: self.snapshot_selectors.clone(),
            boundary_state: self.boundary_state,
            boundary_note: self.boundary_note.clone(),
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_stage1_pending_resource.session_id",
            &self.session_id,
        )?;
        validate_identifier(
            "resource_stage1_pending_resource.candidate_id",
            &self.candidate_id,
        )?;
        validate_identifier(
            "resource_stage1_pending_resource.schema_id",
            &self.schema_id,
        )?;
        validate_identifier(
            "resource_stage1_pending_resource.writer_run_id",
            &self.writer_run_id,
        )?;
        if self.generation == 0
            || self.draft_revision == 0
            || self.schema_version == 0
            || self.writer_revision == 0
        {
            return Err(invalid(
                "resource_stage1_pending_resource",
                "contains invalid generation or revision",
            ));
        }
        self.candidate_value().validate()?;
        validate_sha256(
            "resource_stage1_pending_resource.source_fence_sha256",
            &self.source_fence_sha256,
        )?;
        validate_sha256(
            "resource_stage1_pending_resource.row_sha256",
            &self.row_sha256,
        )
    }
}

impl ResourceStage1PendingFactTarget {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_stage1_pending_fact_target.session_id",
            &self.session_id,
        )?;
        validate_identifier(
            "resource_stage1_pending_fact_target.target_id",
            &self.target_id,
        )?;
        if self.generation == 0 || self.source_draft_revision == 0 || self.row_revision == 0 {
            return Err(invalid(
                "resource_stage1_pending_fact_target",
                "contains invalid generation or revision",
            ));
        }
        match self.identity_state {
            ResourceStage1IdentityState::Confirmed if self.identity_candidate.is_none() => {
                return Err(invalid(
                    "resource_stage1_pending_fact_target.identity_candidate",
                    "is required for a confirmed identity",
                ));
            }
            _ => {}
        }
        if let Some(identity) = &self.identity_candidate {
            validate_json_object(
                "resource_stage1_pending_fact_target.identity_candidate",
                identity,
            )?;
        }
        validate_optional_sha256(
            "resource_stage1_pending_fact_target.identity_research_revision_sha256",
            self.identity_research_revision_sha256.as_deref(),
        )?;
        match self.identity_verification {
            Some(_) => {
                if let Some(candidate) = &self.identity_verification_candidate {
                    validate_json_object(
                        "resource_stage1_pending_fact_target.identity_verification_candidate",
                        candidate,
                    )?;
                }
                validate_sources(
                    "resource_stage1_pending_fact_target.identity_verification_sources",
                    &self.identity_verification_sources,
                )?;
                validate_optional_text(
                    "resource_stage1_pending_fact_target.identity_verification_note",
                    self.identity_verification_note.as_deref(),
                    16_384,
                )?;
            }
            None if self.identity_verification_candidate.is_some()
                || !self.identity_verification_sources.is_empty()
                || self.identity_verification_note.is_some() =>
            {
                return Err(invalid(
                    "resource_stage1_pending_fact_target.identity_verification",
                    "must exist before its verification payload is stored",
                ));
            }
            None => {}
        }
        if let Some(classification_id) = self.classification_id.as_deref() {
            validate_identifier(
                "resource_stage1_pending_fact_target.classification_id",
                classification_id,
            )?;
        } else if matches!(
            self.research_status,
            ResourceStage1ResearchStatus::AgentFinalized | ResourceStage1ResearchStatus::Confirmed
        ) {
            return Err(invalid(
                "resource_stage1_pending_fact_target.classification_id",
                "is required as the current dynamic classification candidate",
            ));
        }
        validate_optional_sha256(
            "resource_stage1_pending_fact_target.classification_research_revision_sha256",
            self.classification_research_revision_sha256.as_deref(),
        )?;
        match self.classification_verification {
            Some(_) => {
                if let Some(classification_id) = &self.classification_verification_id {
                    validate_identifier(
                        "resource_stage1_pending_fact_target.classification_verification_id",
                        classification_id,
                    )?;
                }
                validate_sources(
                    "resource_stage1_pending_fact_target.classification_verification_sources",
                    &self.classification_verification_sources,
                )?;
                validate_optional_text(
                    "resource_stage1_pending_fact_target.classification_verification_note",
                    self.classification_verification_note.as_deref(),
                    16_384,
                )?;
            }
            None if self.classification_verification_id.is_some()
                || !self.classification_verification_sources.is_empty()
                || self.classification_verification_note.is_some() =>
            {
                return Err(invalid(
                    "resource_stage1_pending_fact_target.classification_verification",
                    "must exist before its verification payload is stored",
                ));
            }
            None => {}
        }
        validate_optional_sha256(
            "resource_stage1_pending_fact_target.research_revision_sha256",
            self.research_revision_sha256.as_deref(),
        )?;
        validate_optional_sha256(
            "resource_stage1_pending_fact_target.verification_revision_sha256",
            self.verification_revision_sha256.as_deref(),
        )?;
        validate_optional_sha256(
            "resource_stage1_pending_fact_target.reviewed_record_sha256",
            self.reviewed_record_sha256.as_deref(),
        )?;
        if matches!(
            self.research_status,
            ResourceStage1ResearchStatus::AgentFinalized | ResourceStage1ResearchStatus::Confirmed
        ) && (self.research_revision_sha256.is_none()
            || self.identity_research_revision_sha256.is_none()
            || self.classification_research_revision_sha256.is_none())
        {
            return Err(invalid(
                "resource_stage1_pending_fact_target.research_revision_sha256",
                "is required after research finalization",
            ));
        }
        if self.research_status == ResourceStage1ResearchStatus::IdentityException
            && (self.research_revision_sha256.is_none()
                || self.identity_research_revision_sha256.is_none())
        {
            return Err(invalid(
                "resource_stage1_pending_fact_target.research_revision_sha256",
                "identity exceptions require a research and identity revision",
            ));
        }
        if matches!(
            self.verification_status,
            ResourceStage1VerificationStatus::AgentFinalized
                | ResourceStage1VerificationStatus::Confirmed
        ) && (self.verification_revision_sha256.is_none()
            || self.verification_verdict.is_none()
            || self.identity_verification.is_none()
            || self.classification_verification.is_none())
        {
            return Err(invalid(
                "resource_stage1_pending_fact_target.verification_revision_sha256",
                "a finalized verification requires a revision and verdict",
            ));
        }
        if self.review_kind == ResourceStage1ReviewKind::IdentityException
            && (self.research_status != ResourceStage1ResearchStatus::IdentityException
                || self.verification_status != ResourceStage1VerificationStatus::NotApplicable)
        {
            return Err(invalid(
                "resource_stage1_pending_fact_target.review_kind",
                "identity exceptions require a finalized exceptional research result",
            ));
        }
        validate_optional_identifier(
            "resource_stage1_pending_fact_target.operator_decision_ref",
            self.operator_decision_ref.as_deref(),
        )?;
        validate_optional_identifier(
            "resource_stage1_pending_fact_target.writer_research_run_id",
            self.writer_research_run_id.as_deref(),
        )?;
        validate_optional_identifier(
            "resource_stage1_pending_fact_target.writer_verification_run_id",
            self.writer_verification_run_id.as_deref(),
        )?;
        Ok(())
    }
}

impl ResourceStage1FactSource {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_text("resource_stage1_fact_source.locator", &self.locator, 2_048)?;
        validate_text("resource_stage1_fact_source.title", &self.title, 1_024)?;
        validate_text(
            "resource_stage1_fact_source.support_summary",
            &self.support_summary,
            8_192,
        )
    }
}

impl ResourceStage1VerificationIssue {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage1_verification_issue.code", &self.code)?;
        validate_text(
            "resource_stage1_verification_issue.message",
            &self.message,
            4_096,
        )
    }
}

impl ResourceStage1PendingFactField {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_stage1_pending_fact_field.session_id",
            &self.session_id,
        )?;
        validate_identifier(
            "resource_stage1_pending_fact_field.target_id",
            &self.target_id,
        )?;
        validate_identifier(
            "resource_stage1_pending_fact_field.field_id",
            &self.field_id,
        )?;
        if self.generation == 0 || self.row_revision == 0 {
            return Err(invalid(
                "resource_stage1_pending_fact_field",
                "contains invalid generation or row revision",
            ));
        }
        validate_sha256(
            "resource_stage1_pending_fact_field.field_contract_sha256",
            &self.field_contract_sha256,
        )?;
        if self.research_state == ResourceStage1FactState::Known && self.candidate_value.is_none() {
            return Err(invalid(
                "resource_stage1_pending_fact_field.candidate_value",
                "is required for a known research value",
            ));
        }
        if let Some(value) = &self.candidate_value {
            validate_json("resource_stage1_pending_fact_field.candidate_value", value)?;
        }
        if let Some(value) = &self.verified_value {
            validate_json("resource_stage1_pending_fact_field.verified_value", value)?;
        }
        validate_sources(
            "resource_stage1_pending_fact_field.candidate_sources",
            &self.candidate_sources,
        )?;
        validate_sources(
            "resource_stage1_pending_fact_field.verification_sources",
            &self.verification_sources,
        )?;
        if self.verification_issues.len() > RESOURCE_STAGE1_MAX_VERIFICATION_ISSUES {
            return Err(invalid(
                "resource_stage1_pending_fact_field.verification_issues",
                "exceeds the issue limit",
            ));
        }
        for issue in &self.verification_issues {
            issue.validate()?;
        }
        validate_optional_text(
            "resource_stage1_pending_fact_field.research_note",
            self.research_note.as_deref(),
            16_384,
        )?;
        validate_optional_text(
            "resource_stage1_pending_fact_field.verification_note",
            self.verification_note.as_deref(),
            16_384,
        )?;
        validate_optional_sha256(
            "resource_stage1_pending_fact_field.research_revision_sha256",
            self.research_revision_sha256.as_deref(),
        )?;
        validate_optional_sha256(
            "resource_stage1_pending_fact_field.verification_revision_sha256",
            self.verification_revision_sha256.as_deref(),
        )
    }
}

impl ResourceStage1OperatorDecision {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Structure {
                source_draft_revision,
                structure_decisions,
                operator_revision,
            } => {
                if *source_draft_revision == 0
                    || *operator_revision == 0
                    || structure_decisions.is_empty()
                    || structure_decisions.len() > RESOURCE_STAGE1_MAX_CANDIDATES_PER_WRITE
                {
                    return Err(invalid(
                        "resource_stage1_operator_decision.structure",
                        "requires one bounded source draft and decision set",
                    ));
                }
                let mut claimed = BTreeSet::new();
                let mut additions = BTreeSet::new();
                for decision in structure_decisions {
                    match decision {
                        ResourceStage1StructureDecision::Keep { candidate_id }
                        | ResourceStage1StructureDecision::Exclude { candidate_id }
                        | ResourceStage1StructureDecision::Replace { candidate_id, .. } => {
                            validate_identifier(
                                "resource_stage1_operator_decision.candidate_id",
                                candidate_id,
                            )?;
                            if !claimed.insert(candidate_id.as_str()) {
                                return Err(invalid(
                                    "resource_stage1_operator_decision.structure_decisions",
                                    "must decide each source candidate at most once",
                                ));
                            }
                        }
                        ResourceStage1StructureDecision::Add {
                            decision_local_key, ..
                        } => {
                            validate_identifier(
                                "resource_stage1_operator_decision.decision_local_key",
                                decision_local_key,
                            )?;
                            if !additions.insert(decision_local_key.as_str()) {
                                return Err(invalid(
                                    "resource_stage1_operator_decision.structure_decisions",
                                    "must use unique added candidate keys",
                                ));
                            }
                        }
                    }
                    match decision {
                        ResourceStage1StructureDecision::Replace {
                            candidate_value, ..
                        }
                        | ResourceStage1StructureDecision::Add {
                            candidate_value, ..
                        } => {
                            candidate_value.validate()?;
                        }
                        ResourceStage1StructureDecision::Keep { .. }
                        | ResourceStage1StructureDecision::Exclude { .. } => {}
                    }
                }
                Ok(())
            }
            Self::Fact {
                confirmed_draft_revision,
                identity_decision,
                classification_decision,
                field_decisions,
                operator_revision,
                reviewed_record_sha256,
            } => {
                if *confirmed_draft_revision == 0
                    || *operator_revision == 0
                    || field_decisions.len() > RESOURCE_STAGE1_MAX_FIELD_CATALOG_ENTRIES
                {
                    return Err(invalid(
                        "resource_stage1_operator_decision.fact",
                        "contains invalid revisions or too many field decisions",
                    ));
                }
                identity_decision.validate()?;
                classification_decision.validate()?;
                let mut field_ids = BTreeSet::new();
                for decision in field_decisions {
                    decision.validate()?;
                    if !field_ids.insert(decision.field_id.as_str()) {
                        return Err(invalid(
                            "resource_stage1_operator_decision.field_decisions",
                            "must use one decision per field",
                        ));
                    }
                }
                validate_optional_sha256(
                    "resource_stage1_operator_decision.reviewed_record_sha256",
                    reviewed_record_sha256.as_deref(),
                )
            }
        }
    }
}

impl ResourceStage1IdentityDecision {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Self::Replace { value } = self {
            validate_json_object("resource_stage1_identity_decision.value", value)?;
        }
        Ok(())
    }
}

impl ResourceStage1ClassificationDecision {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Self::Replace { classification_id } = self {
            validate_identifier(
                "resource_stage1_classification_decision.classification_id",
                classification_id,
            )?;
        }
        Ok(())
    }
}

impl ResourceStage1FieldDecision {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage1_field_decision.field_id", &self.field_id)?;
        if let ResourceStage1FieldDecisionKind::Replace { value } = &self.decision {
            validate_json("resource_stage1_field_decision.value", value)?;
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

fn validate_reference_list(
    field: &'static str,
    refs: &[String],
    required: bool,
) -> Result<(), ContractValidationError> {
    if (required && refs.is_empty()) || refs.len() > RESOURCE_STAGE1_MAX_REFERENCE_ITEMS {
        return Err(invalid(field, "must use a bounded reference collection"));
    }
    let mut seen = BTreeSet::new();
    for reference in refs {
        validate_text(field, reference, 1_024)?;
        if !seen.insert(reference.as_str()) {
            return Err(invalid(field, "must not repeat a reference"));
        }
    }
    Ok(())
}

fn ensure_disjoint_references(
    components: &[String],
    attachments: &[String],
    excluded: &[String],
) -> Result<(), ContractValidationError> {
    let mut seen = BTreeSet::new();
    for reference in components.iter().chain(attachments).chain(excluded) {
        if !seen.insert(reference.as_str()) {
            return Err(invalid(
                "resource_stage1_candidate.references",
                "a component, attachment, or excluded reference cannot overlap",
            ));
        }
    }
    Ok(())
}

fn ensure_unique_ids<'a>(
    field: &'static str,
    values: impl Iterator<Item = &'a str>,
) -> Result<(), ContractValidationError> {
    let mut seen = BTreeSet::new();
    for value in values {
        if !seen.insert(value) {
            return Err(invalid(field, "must use unique IDs"));
        }
    }
    Ok(())
}

fn validate_optional_identifier(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        validate_identifier(field, value)?;
    }
    Ok(())
}

fn validate_optional_error_code(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), ContractValidationError> {
    validate_optional_text(field, value, 255)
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

fn validate_optional_sha256(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        validate_sha256(field, value)?;
    }
    Ok(())
}

pub(crate) fn validate_sha256(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err(invalid(field, "must be a lowercase SHA-256 digest"));
    }
    Ok(())
}

pub(crate) fn validate_json(
    field: &'static str,
    value: &Value,
) -> Result<(), ContractValidationError> {
    let bytes =
        serde_json::to_vec(value).map_err(|_| invalid(field, "must be serializable JSON"))?;
    if bytes.len() > RESOURCE_STAGE1_MAX_JSON_BYTES {
        return Err(invalid(field, "exceeds the JSON size limit"));
    }
    Ok(())
}

pub(crate) fn validate_json_object(
    field: &'static str,
    value: &Value,
) -> Result<(), ContractValidationError> {
    if !value.is_object() {
        return Err(invalid(field, "must be a JSON object"));
    }
    validate_json(field, value)
}

pub(crate) const fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn candidate() -> ResourceStage1CandidateValue {
        ResourceStage1CandidateValue {
            target_kind: ResourceStage1PendingResourceTargetKind::Package,
            parent_candidate_ref: None,
            mechanical_label: "Package root".to_owned(),
            relation: ResourceStage1PendingResourceRelation::Standalone,
            containing_group: None,
            source_node_refs: vec!["node-root".to_owned()],
            component_refs: Vec::new(),
            attachment_refs: Vec::new(),
            excluded_refs: Vec::new(),
            snapshot_selectors: Vec::new(),
            boundary_state: ResourceStage1BoundaryState::Ready,
            boundary_note: None,
        }
    }

    #[test]
    fn candidate_rejects_overlapping_structural_roles() {
        let mut value = candidate();
        value.component_refs = vec!["node-a".to_owned()];
        value.attachment_refs = vec!["node-a".to_owned()];
        assert_eq!(
            value.validate().expect_err("overlap must fail").field(),
            "resource_stage1_candidate.references"
        );
    }

    #[test]
    fn unresolved_boundary_requires_a_specific_review_note() {
        let mut value = candidate();
        value.boundary_state = ResourceStage1BoundaryState::NeedsReview;
        assert!(value.validate().is_err());
        value.boundary_note = Some("两个同名目录是否属于同一资源项尚不明确。".to_owned());
        assert!(value.validate().is_ok());
    }

    #[test]
    fn historical_candidate_without_boundary_state_defaults_to_ready() {
        let mut encoded = serde_json::to_value(candidate()).expect("candidate encodes");
        encoded
            .as_object_mut()
            .expect("candidate object")
            .remove("boundary_state");
        let restored: ResourceStage1CandidateValue =
            serde_json::from_value(encoded).expect("historical candidate decodes");
        assert_eq!(restored.boundary_state, ResourceStage1BoundaryState::Ready);
    }

    #[test]
    fn structure_decision_prevents_duplicate_candidate_actions() {
        let decision = ResourceStage1OperatorDecision::Structure {
            source_draft_revision: 1,
            structure_decisions: vec![
                ResourceStage1StructureDecision::Keep {
                    candidate_id: "candidate-1".to_owned(),
                },
                ResourceStage1StructureDecision::Exclude {
                    candidate_id: "candidate-1".to_owned(),
                },
            ],
            operator_revision: 1,
        };
        assert!(decision.validate().is_err());
    }

    #[test]
    fn confirmed_target_requires_a_locked_research_revision() {
        let target = ResourceStage1PendingFactTarget {
            session_id: "session-1".to_owned(),
            generation: 1,
            target_id: "candidate-1".to_owned(),
            source_draft_revision: 1,
            target_kind: ResourceStage1PendingResourceTargetKind::Item,
            identity_state: ResourceStage1IdentityState::Confirmed,
            identity_candidate: Some(json!({"name": "Example"})),
            identity_research_revision_sha256: None,
            classification_state: ResourceStage1ClassificationState::Known,
            classification_id: Some("resource.game".to_owned()),
            classification_research_revision_sha256: None,
            research_revision_sha256: None,
            research_status: ResourceStage1ResearchStatus::Confirmed,
            identity_verification: None,
            identity_verification_candidate: None,
            identity_verification_sources: Vec::new(),
            identity_verification_note: None,
            classification_verification: None,
            classification_verification_id: None,
            classification_verification_sources: Vec::new(),
            classification_verification_note: None,
            verification_verdict: None,
            verification_revision_sha256: None,
            verification_status: ResourceStage1VerificationStatus::NotStarted,
            review_kind: ResourceStage1ReviewKind::Normal,
            review_state: ResourceStage1ReviewState::NotReady,
            operator_decision_ref: None,
            reviewed_record_sha256: None,
            writer_research_run_id: None,
            writer_verification_run_id: None,
            row_revision: 1,
        };
        assert!(target.validate().is_err());

        let mut finalized = target;
        finalized.research_revision_sha256 = Some(DIGEST.to_owned());
        finalized.identity_research_revision_sha256 = Some(DIGEST.to_owned());
        finalized.classification_research_revision_sha256 = Some(DIGEST.to_owned());
        assert!(finalized.validate().is_ok());

        let mut uncertain_candidate = finalized.clone();
        uncertain_candidate.classification_state = ResourceStage1ClassificationState::Conflict;
        assert!(
            uncertain_candidate.validate().is_ok(),
            "an uncertain classification keeps its current legal candidate for review"
        );

        let mut identity_exception = finalized;
        identity_exception.identity_state = ResourceStage1IdentityState::Unresolved;
        identity_exception.identity_candidate = None;
        identity_exception.classification_state = ResourceStage1ClassificationState::Unresolved;
        identity_exception.classification_id = None;
        identity_exception.classification_research_revision_sha256 = None;
        identity_exception.research_status = ResourceStage1ResearchStatus::IdentityException;
        identity_exception.verification_status = ResourceStage1VerificationStatus::NotApplicable;
        identity_exception.review_kind = ResourceStage1ReviewKind::IdentityException;
        assert!(identity_exception.validate().is_ok());
    }
}
