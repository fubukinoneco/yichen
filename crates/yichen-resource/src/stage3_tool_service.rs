//! Trusted Workbench tool surface for Stage 3 temporary semantic work.
//!
//! The model can read only bounded projections from one frozen Stage 3
//! session. Writes are limited to a typed temporary authoring or verification
//! draft guarded by owner/run/session/generation/source/package/TTL fences and
//! optimistic CAS. This module cannot publish a corpus or mutate review state.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use postgres::Row;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LlmWorkbenchToolExecutionAuthority, LlmWorkbenchToolPackageRef,
    RESOURCE_STAGE3_READ_HANDLER_REF, RESOURCE_STAGE3_READ_TOOL_NAME,
    RESOURCE_STAGE3_TOOL_MAX_OPERATION_RECEIPTS, RESOURCE_STAGE3_TOOL_MAX_TOTAL_RECORDS,
    RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST, RESOURCE_STAGE3_TOOL_PACKAGE_ID,
    RESOURCE_STAGE3_TOOL_PACKAGE_VERSION, RESOURCE_STAGE3_WRITE_HANDLER_REF,
    RESOURCE_STAGE3_WRITE_TOOL_NAME, ResourceStage3ArtifactRef, ResourceStage3CandidateManifest,
    ResourceStage3OcrResult, ResourceStage3SemanticRecord, ResourceStage3Session,
    ResourceStage3SessionState, ResourceStage3ToolArtifactSummary,
    ResourceStage3ToolCandidateSummary, ResourceStage3ToolContextSummary, ResourceStage3ToolDraft,
    ResourceStage3ToolMode, ResourceStage3ToolNodeSummary, ResourceStage3ToolOcrSummary,
    ResourceStage3ToolOcrTextChunk, ResourceStage3ToolOperationReceipt,
    ResourceStage3ToolReadAction, ResourceStage3ToolReadEntry, ResourceStage3ToolReadPage,
    ResourceStage3ToolReadRequest, ResourceStage3ToolSessionSummary,
    ResourceStage3ToolSourceSummary, ResourceStage3ToolTrustedContext,
    ResourceStage3ToolWriteAction, ResourceStage3ToolWriteRequest,
    ResourceStage3VerificationRecord, SidecarHostRequest,
    resource_stage3_tool_package_binding_is_supported,
    resource_stage3_tool_package_digest_is_supported,
    resource_stage3_tool_package_ref_is_supported,
};

use crate::stage3_storage::{Stage3StorageErrorKind, Stage3StoredNode};
use crate::storage::PostgresResourceIdentityStore;

pub const RESOURCE_STAGE3_TOOL_DRAFT_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_tool_drafts (
    draft_id text PRIMARY KEY CHECK (length(draft_id) BETWEEN 1 AND 128),
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    run_id text NOT NULL CHECK (length(run_id) BETWEEN 1 AND 128),
    session_id text NOT NULL
        REFERENCES yichen_resource.resource_stage3_sessions(session_id) ON DELETE CASCADE,
    resource_id bigint NOT NULL REFERENCES yichen_resource.identities(resource_id),
    generation bigint NOT NULL CHECK (generation > 0),
    mode text NOT NULL CHECK (mode IN ('semantic_authoring', 'verification')),
    parent_draft_id text
        REFERENCES yichen_resource.resource_stage3_tool_drafts(draft_id),
    source_fence_sha256 text NOT NULL CHECK (source_fence_sha256 ~ '^[0-9a-f]{64}$'),
    tool_package_sha256 text NOT NULL CHECK (tool_package_sha256 ~ '^[0-9a-f]{64}$'),
    bound_ocr_experiment_id text CHECK (
        bound_ocr_experiment_id IS NULL OR length(bound_ocr_experiment_id) BETWEEN 1 AND 128
    ),
    bound_ocr_source_sha256 text CHECK (
        bound_ocr_source_sha256 IS NULL OR bound_ocr_source_sha256 ~ '^[0-9a-f]{64}$'
    ),
    revision bigint NOT NULL CHECK (revision > 0),
    finalized boolean NOT NULL,
    semantic_payload jsonb NOT NULL CHECK (jsonb_typeof(semantic_payload) = 'array'),
    verification_payload jsonb NOT NULL CHECK (jsonb_typeof(verification_payload) = 'array'),
    operation_receipts jsonb NOT NULL CHECK (jsonb_typeof(operation_receipts) = 'array'),
    final_digest text CHECK (final_digest IS NULL OR final_digest ~ '^[0-9a-f]{64}$'),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    UNIQUE (owner_id, run_id),
    CHECK (
        (bound_ocr_experiment_id IS NULL AND bound_ocr_source_sha256 IS NULL)
        OR (bound_ocr_experiment_id IS NOT NULL AND bound_ocr_source_sha256 IS NOT NULL)
    ),
    CHECK (
        (mode = 'semantic_authoring' AND parent_draft_id IS NULL
            AND jsonb_array_length(verification_payload) = 0)
        OR (mode = 'verification' AND parent_draft_id IS NOT NULL
            AND jsonb_array_length(semantic_payload) = 0)
    ),
    CHECK ((finalized AND final_digest IS NOT NULL) OR (NOT finalized AND final_digest IS NULL)),
    CHECK (jsonb_array_length(operation_receipts) <= 256),
    CHECK (octet_length(semantic_payload::text) <= 1048576),
    CHECK (octet_length(verification_payload::text) <= 1048576),
    CHECK (octet_length(operation_receipts::text) <= 262144)
);

CREATE UNIQUE INDEX IF NOT EXISTS resource_stage3_tool_drafts_active_writer
ON yichen_resource.resource_stage3_tool_drafts(owner_id, session_id, generation, mode)
WHERE NOT finalized;

CREATE INDEX IF NOT EXISTS resource_stage3_tool_drafts_session
ON yichen_resource.resource_stage3_tool_drafts(owner_id, session_id, generation, mode, revision);
"#;

pub const LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION: &str = "llm.workbench.tool_packages.call";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3ToolErrorKind {
    InvalidInput,
    NotFound,
    Conflict,
    Forbidden,
    Expired,
    InvalidState,
    Storage,
    Integrity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage3ToolCorrectionContext {
    None,
    BaseRevision { current_revision: u64 },
    OperationId { current_revision: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3ToolError {
    kind: Stage3ToolErrorKind,
    code: &'static str,
    correction: Stage3ToolCorrectionContext,
}

impl Stage3ToolError {
    #[must_use]
    pub const fn new(kind: Stage3ToolErrorKind, code: &'static str) -> Self {
        Self {
            kind,
            code,
            correction: Stage3ToolCorrectionContext::None,
        }
    }

    #[must_use]
    pub const fn kind(&self) -> Stage3ToolErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }
}

impl fmt::Display for Stage3ToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Stage 3 tool error: {}", self.code)
    }
}

impl std::error::Error for Stage3ToolError {}

/// Projects only business-repairable failures to the model. Draft concurrency,
/// operation identity, authority and storage details stay inside the host.
#[must_use]
pub fn stage3_tool_model_correction_result(error: &Stage3ToolError) -> Option<Value> {
    if !matches!(error.correction, Stage3ToolCorrectionContext::None) {
        return None;
    }
    let (issue_code, path, message) = match error.code {
        "resource.stage3.tool.arguments_invalid" => (
            error.code,
            "$",
            "Match the tool input schema exactly, including required fields, field types and allowed action fields.",
        ),
        "resource.stage3.tool.read_invalid" => (
            error.code,
            "$",
            "Repair the read request fields and choose an action allowed by this run context.",
        ),
        "resource.stage3.tool.write_invalid" => (
            error.code,
            "$",
            "Repair the write request fields and choose an action allowed by this run mode.",
        ),
        "resource.stage3.tool.cursor_invalid" => (
            error.code,
            "$.cursor",
            "Use a decimal cursor string. Use \"0\" for the first page and otherwise reuse the exact next_cursor returned by the previous page.",
        ),
        "resource.stage3.tool.record_limit_reached" => (
            error.code,
            "$.records",
            "The resulting draft exceeds the record limit. Keep only the records required by the task or update existing record IDs.",
        ),
        "resource.stage3.tool.payload_too_large" => (
            error.code,
            "$.records",
            "The resulting draft payload is too large. Reduce the submitted record batch or shorten record text without changing completed work.",
        ),
        "resource.stage3.tool.evidence_outside_session" => (
            error.code,
            "$.records[*].evidence_node_ids",
            "Use only node IDs returned by this session's read tools.",
        ),
        "resource.stage3.tool.semantic_record_outside_parent" => (
            error.code,
            "$.records[*].semantic_record_id",
            "Use only semantic_record_id values returned from the finalized parent authoring draft.",
        ),
        "resource.stage3.tool.semantic_records_required" => (
            error.code,
            "$.kind",
            "Write at least one grounded semantic record before finalizing the authoring draft.",
        ),
        "resource.stage3.tool.verification_coverage_incomplete" => (
            error.code,
            "$.kind",
            "Write exactly one verification record for every parent semantic record before finalizing.",
        ),
        "resource.stage3.tool.ocr_not_bound" => (
            error.code,
            "$.kind",
            "This run has no bound OCR result. Use the available frozen source, artifact and node reads instead.",
        ),
        _ => return None,
    };
    Some(serde_json::json!({
        "accepted": false,
        "disposition": "validation_failed",
        "issues": [{
        "code": issue_code,
        "path": path,
        "message": message,
        }],
    }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareStage3ToolContextRequest {
    pub run_id: String,
    pub draft_id: String,
    pub mode: ResourceStage3ToolMode,
    pub bound_ocr_experiment_id: Option<String>,
    pub bound_ocr_source_sha256: Option<String>,
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequireFinalizedStage3ToolDraftRequest {
    pub owner_id: String,
    pub draft_id: String,
    pub session_id: String,
    pub resource_id: u64,
    pub generation: u64,
    pub mode: ResourceStage3ToolMode,
    pub source_fence_sha256: String,
    pub tool_package_sha256: String,
    pub expected_parent_draft_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateStage3ToolDraftCommand {
    pub context: ResourceStage3ToolTrustedContext,
    pub parent_draft_id: Option<String>,
    pub now_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage3ToolBindingSnapshot {
    pub session: ResourceStage3Session,
    pub draft: ResourceStage3ToolDraft,
    pub parent_authoring: Option<ResourceStage3ToolDraft>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3ToolRepositoryPage<T> {
    pub entries: Vec<T>,
    pub next_offset: Option<usize>,
}

pub trait Stage3ToolRepository: Clone {
    fn create_tool_draft(
        &self,
        draft: &ResourceStage3ToolDraft,
        now_unix_ms: u64,
    ) -> Result<ResourceStage3ToolDraft, Stage3ToolError>;

    fn load_tool_binding(
        &self,
        owner_id: &str,
        draft_id: &str,
    ) -> Result<Stage3ToolBindingSnapshot, Stage3ToolError>;

    fn compare_and_swap_tool_draft(
        &self,
        expected_revision: u64,
        next: &ResourceStage3ToolDraft,
        expires_at_unix_ms: u64,
    ) -> Result<ResourceStage3ToolDraft, Stage3ToolError>;

    fn list_tool_artifacts(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        offset: usize,
        limit: usize,
    ) -> Result<Stage3ToolRepositoryPage<ResourceStage3ToolArtifactSummary>, Stage3ToolError>;

    fn list_tool_nodes(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        offset: usize,
        limit: usize,
    ) -> Result<Stage3ToolRepositoryPage<ResourceStage3ToolNodeSummary>, Stage3ToolError>;

    fn load_tool_candidate(
        &self,
        context: &ResourceStage3ToolTrustedContext,
    ) -> Result<Option<ResourceStage3CandidateManifest>, Stage3ToolError>;

    fn load_tool_node_ids(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        node_ids: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>, Stage3ToolError>;

    fn load_bound_ocr_result(
        &self,
        context: &ResourceStage3ToolTrustedContext,
    ) -> Result<ResourceStage3OcrResult, Stage3ToolError>;
}

#[must_use]
pub fn stage3_tool_package_ref() -> LlmWorkbenchToolPackageRef {
    LlmWorkbenchToolPackageRef {
        package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
        package_version: RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
        package_digest: RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned(),
    }
}

pub fn stage3_tool_package_ref_for_frozen_session(
    session: &ResourceStage3Session,
) -> Result<LlmWorkbenchToolPackageRef, Stage3ToolError> {
    session
        .validate()
        .map_err(|_| invalid_tool("resource.stage3.tool.session_binding_invalid"))?;
    validate_session_package(session)?;
    let package_version = session.tool_package_version.parse::<u32>().map_err(|_| {
        tool_error(
            Stage3ToolErrorKind::Forbidden,
            "resource.stage3.tool.package_binding_mismatch",
        )
    })?;
    if !resource_stage3_tool_package_ref_is_supported(
        &session.tool_package_id,
        package_version,
        &session.tool_package_sha256,
    ) {
        return Err(tool_error(
            Stage3ToolErrorKind::Forbidden,
            "resource.stage3.tool.package_binding_mismatch",
        ));
    }
    Ok(LlmWorkbenchToolPackageRef {
        package_id: session.tool_package_id.clone(),
        package_version,
        package_digest: session.tool_package_sha256.clone(),
    })
}

pub fn prepare_stage3_tool_trusted_context(
    session: &ResourceStage3Session,
    request: PrepareStage3ToolContextRequest,
) -> Result<ResourceStage3ToolTrustedContext, Stage3ToolError> {
    session
        .validate()
        .map_err(|_| invalid_tool("resource.stage3.tool.session_invalid"))?;
    validate_session_package(session)?;
    let active_state = match request.mode {
        ResourceStage3ToolMode::SemanticAuthoring => ResourceStage3SessionState::Analyzing,
        ResourceStage3ToolMode::Verification => ResourceStage3SessionState::Validating,
    };
    if session.state != active_state {
        return Err(tool_error(
            Stage3ToolErrorKind::InvalidState,
            "resource.stage3.tool.session_state_invalid",
        ));
    }
    let context = ResourceStage3ToolTrustedContext {
        owner_id: session.owner_id.clone(),
        run_id: request.run_id,
        draft_id: request.draft_id,
        session_id: session.session_id.clone(),
        resource_id: session.resource_id,
        generation: session.generation,
        mode: request.mode,
        source_fence_sha256: session.source.source_fence_sha256.clone(),
        tool_package_sha256: session.tool_package_sha256.clone(),
        bound_ocr_experiment_id: request.bound_ocr_experiment_id,
        bound_ocr_source_sha256: request.bound_ocr_source_sha256,
        expires_at_unix_ms: request.expires_at_unix_ms,
    };
    context
        .validate()
        .map_err(|_| invalid_tool("resource.stage3.tool.context_invalid"))?;
    Ok(context)
}

pub fn prepare_finalized_stage3_tool_context(
    session: &ResourceStage3Session,
    request: PrepareStage3ToolContextRequest,
) -> Result<ResourceStage3ToolTrustedContext, Stage3ToolError> {
    session
        .validate()
        .map_err(|_| invalid_tool("resource.stage3.tool.session_invalid"))?;
    validate_session_package(session)?;
    let state_allowed = match request.mode {
        ResourceStage3ToolMode::SemanticAuthoring => matches!(
            session.state,
            ResourceStage3SessionState::Analyzing
                | ResourceStage3SessionState::Validating
                | ResourceStage3SessionState::ReadyForReview
        ),
        ResourceStage3ToolMode::Verification => matches!(
            session.state,
            ResourceStage3SessionState::Validating | ResourceStage3SessionState::ReadyForReview
        ),
    };
    if !state_allowed {
        return Err(tool_error(
            Stage3ToolErrorKind::InvalidState,
            "resource.stage3.tool.finalized_context_state_invalid",
        ));
    }
    let context = ResourceStage3ToolTrustedContext {
        owner_id: session.owner_id.clone(),
        run_id: request.run_id,
        draft_id: request.draft_id,
        session_id: session.session_id.clone(),
        resource_id: session.resource_id,
        generation: session.generation,
        mode: request.mode,
        source_fence_sha256: session.source.source_fence_sha256.clone(),
        tool_package_sha256: session.tool_package_sha256.clone(),
        bound_ocr_experiment_id: request.bound_ocr_experiment_id,
        bound_ocr_source_sha256: request.bound_ocr_source_sha256,
        expires_at_unix_ms: request.expires_at_unix_ms,
    };
    context
        .validate()
        .map_err(|_| invalid_tool("resource.stage3.tool.context_invalid"))?;
    Ok(context)
}

#[derive(Clone)]
pub struct Stage3ToolService<R> {
    repository: R,
}

impl<R: Stage3ToolRepository> Stage3ToolService<R> {
    #[must_use]
    pub const fn new(repository: R) -> Self {
        Self { repository }
    }

    pub fn create_draft(
        &self,
        command: &CreateStage3ToolDraftCommand,
    ) -> Result<ResourceStage3ToolDraft, Stage3ToolError> {
        command
            .context
            .validate()
            .map_err(|_| invalid_tool("resource.stage3.tool.context_invalid"))?;
        ensure_not_expired(&command.context, command.now_unix_ms)?;
        match command.context.mode {
            ResourceStage3ToolMode::SemanticAuthoring if command.parent_draft_id.is_some() => {
                return Err(invalid_tool("resource.stage3.tool.parent_invalid"));
            }
            ResourceStage3ToolMode::Verification if command.parent_draft_id.is_none() => {
                return Err(invalid_tool("resource.stage3.tool.parent_required"));
            }
            _ => {}
        }
        let draft = ResourceStage3ToolDraft {
            draft_id: command.context.draft_id.clone(),
            owner_id: command.context.owner_id.clone(),
            run_id: command.context.run_id.clone(),
            session_id: command.context.session_id.clone(),
            resource_id: command.context.resource_id,
            generation: command.context.generation,
            mode: command.context.mode,
            parent_draft_id: command.parent_draft_id.clone(),
            source_fence_sha256: command.context.source_fence_sha256.clone(),
            tool_package_sha256: command.context.tool_package_sha256.clone(),
            bound_ocr_experiment_id: command.context.bound_ocr_experiment_id.clone(),
            bound_ocr_source_sha256: command.context.bound_ocr_source_sha256.clone(),
            revision: 1,
            finalized: false,
            semantic_records: Vec::new(),
            verification_records: Vec::new(),
            applied_operations: Vec::new(),
            final_digest: None,
            expires_at_unix_ms: command.context.expires_at_unix_ms,
            created_at_unix_ms: command.now_unix_ms,
            updated_at_unix_ms: command.now_unix_ms,
        };
        draft
            .validate()
            .map_err(|_| invalid_tool("resource.stage3.tool.draft_invalid"))?;
        validate_draft_payload_sizes(&draft)?;
        self.repository
            .create_tool_draft(&draft, command.now_unix_ms)
    }

    pub fn require_finalized_tool_draft(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        expected_mode: ResourceStage3ToolMode,
        expected_parent_draft_id: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<Stage3ToolBindingSnapshot, Stage3ToolError> {
        if context.mode != expected_mode {
            return Err(tool_error(
                Stage3ToolErrorKind::Forbidden,
                "resource.stage3.tool.mode_mismatch",
            ));
        }
        let binding = self.verified_binding(context, now_unix_ms)?;
        if !binding.draft.finalized
            || binding.draft.final_digest.is_none()
            || binding.draft.parent_draft_id.as_deref() != expected_parent_draft_id
            || (expected_mode == ResourceStage3ToolMode::SemanticAuthoring
                && binding.parent_authoring.is_some())
            || (expected_mode == ResourceStage3ToolMode::Verification
                && binding
                    .parent_authoring
                    .as_ref()
                    .is_none_or(|parent| !parent.finalized || parent.final_digest.is_none()))
        {
            return Err(tool_error(
                Stage3ToolErrorKind::InvalidState,
                "resource.stage3.tool.finalized_binding_required",
            ));
        }
        Ok(binding)
    }

    pub fn require_finalized_tool_draft_for_recovery(
        &self,
        request: &RequireFinalizedStage3ToolDraftRequest,
    ) -> Result<Stage3ToolBindingSnapshot, Stage3ToolError> {
        if request.owner_id.trim().is_empty()
            || request.draft_id.trim().is_empty()
            || request.session_id.trim().is_empty()
            || request.resource_id == 0
            || request.generation == 0
            || request.source_fence_sha256.len() != 64
            || !resource_stage3_tool_package_digest_is_supported(&request.tool_package_sha256)
        {
            return Err(invalid_tool(
                "resource.stage3.tool.finalized_request_invalid",
            ));
        }
        let binding = self
            .repository
            .load_tool_binding(&request.owner_id, &request.draft_id)?;
        validate_recovered_finalized_binding(request, &binding)?;
        Ok(binding)
    }

    pub fn read(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        request: &ResourceStage3ToolReadRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceStage3ToolReadPage, Stage3ToolError> {
        context
            .validate()
            .map_err(|_| invalid_tool("resource.stage3.tool.context_invalid"))?;
        context.validate_read(request).map_err(|_| {
            if read_action_has_invalid_cursor(&request.action) {
                invalid_tool("resource.stage3.tool.cursor_invalid")
            } else {
                invalid_tool("resource.stage3.tool.read_invalid")
            }
        })?;
        let binding = self.verified_binding(context, now_unix_ms)?;
        if request.base_revision != binding.draft.revision {
            return Err(base_revision_conflict_tool(binding.draft.revision));
        }
        let revision = binding.draft.revision;
        let finalized = binding.draft.finalized;
        let mut page = match &request.action {
            ResourceStage3ToolReadAction::ReadContext => single_entry(
                revision,
                finalized,
                ResourceStage3ToolReadEntry::Context(ResourceStage3ToolContextSummary {
                    run_id: context.run_id.clone(),
                    draft_id: context.draft_id.clone(),
                    mode: context.mode,
                    generation: context.generation,
                    revision,
                    finalized,
                    final_digest: binding.draft.final_digest.clone(),
                    ocr_result_bound: context.bound_ocr_experiment_id.is_some(),
                }),
            ),
            ResourceStage3ToolReadAction::ReadFrozenSource => single_entry(
                revision,
                finalized,
                ResourceStage3ToolReadEntry::Source(ResourceStage3ToolSourceSummary {
                    resource_id: binding.session.resource_id,
                    content_scope: binding.session.source.content_scope,
                    byte_length: binding.session.source.byte_length,
                    content_sha256: binding.session.source.content_sha256.clone(),
                    encoding: binding.session.source.encoding,
                    decoder_version: binding.session.source.decoder_version.clone(),
                    source_fence_sha256: binding.session.source.source_fence_sha256.clone(),
                }),
            ),
            ResourceStage3ToolReadAction::ReadFrozenSession => single_entry(
                revision,
                finalized,
                ResourceStage3ToolReadEntry::Session(session_summary(&binding.session)),
            ),
            ResourceStage3ToolReadAction::ReadArtifactPage { cursor, page_size } => {
                let offset = parse_cursor(cursor)?;
                let repository_page = self.repository.list_tool_artifacts(
                    context,
                    offset,
                    usize::from(*page_size),
                )?;
                ResourceStage3ToolReadPage {
                    revision,
                    finalized,
                    next_cursor: repository_page.next_offset.map(|value| value.to_string()),
                    entries: repository_page
                        .entries
                        .into_iter()
                        .map(ResourceStage3ToolReadEntry::Artifact)
                        .collect(),
                }
            }
            ResourceStage3ToolReadAction::ReadNodePage { cursor, page_size } => {
                let offset = parse_cursor(cursor)?;
                let repository_page =
                    self.repository
                        .list_tool_nodes(context, offset, usize::from(*page_size))?;
                ResourceStage3ToolReadPage {
                    revision,
                    finalized,
                    next_cursor: repository_page.next_offset.map(|value| value.to_string()),
                    entries: repository_page
                        .entries
                        .into_iter()
                        .map(ResourceStage3ToolReadEntry::Node)
                        .collect(),
                }
            }
            ResourceStage3ToolReadAction::ReadCandidateSummary => {
                let entries = self
                    .repository
                    .load_tool_candidate(context)?
                    .map(candidate_summary)
                    .map(ResourceStage3ToolReadEntry::Candidate)
                    .into_iter()
                    .collect();
                ResourceStage3ToolReadPage {
                    revision,
                    finalized,
                    next_cursor: None,
                    entries,
                }
            }
            ResourceStage3ToolReadAction::ReadSemanticRecordPage { cursor, page_size } => {
                let records = if context.mode == ResourceStage3ToolMode::SemanticAuthoring {
                    &binding.draft.semantic_records
                } else {
                    &binding
                        .parent_authoring
                        .as_ref()
                        .ok_or_else(integrity_tool)?
                        .semantic_records
                };
                vector_page(records, cursor, *page_size, revision, finalized, |record| {
                    ResourceStage3ToolReadEntry::SemanticRecord(record.clone())
                })?
            }
            ResourceStage3ToolReadAction::ReadVerificationRecordPage { cursor, page_size } => {
                vector_page(
                    &binding.draft.verification_records,
                    cursor,
                    *page_size,
                    revision,
                    finalized,
                    |record| ResourceStage3ToolReadEntry::VerificationRecord(record.clone()),
                )?
            }
            ResourceStage3ToolReadAction::ReadBoundOcrSummary => {
                let result = self.repository.load_bound_ocr_result(context)?;
                validate_bound_ocr_result(context, &result)?;
                single_entry(
                    revision,
                    finalized,
                    ResourceStage3ToolReadEntry::OcrSummary(ResourceStage3ToolOcrSummary {
                        experiment_id: result.experiment_id,
                        source_sha256: result.source_sha256,
                        engine_id: result.engine_id,
                        engine_version: result.engine_version,
                        model_revision: result.model_revision,
                        config_sha256: result.config_sha256,
                        page_count: result.pages.len() as u64,
                        wall_time_ms: result.wall_time_ms,
                        peak_rss_bytes: result.peak_rss_bytes,
                        output_sha256: result.output_sha256,
                    }),
                )
            }
            ResourceStage3ToolReadAction::ReadBoundOcrTextPage { cursor, page_size } => {
                let result = self.repository.load_bound_ocr_result(context)?;
                validate_bound_ocr_result(context, &result)?;
                let chunks = ocr_text_chunks(&result);
                vector_page(&chunks, cursor, *page_size, revision, finalized, |chunk| {
                    ResourceStage3ToolReadEntry::OcrTextChunk(chunk.clone())
                })?
            }
        };
        if page.entries.len() > 8 {
            return Err(integrity_tool());
        }
        page.revision = revision;
        Ok(page)
    }

    pub fn write(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        request: &ResourceStage3ToolWriteRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceStage3ToolOperationReceipt, Stage3ToolError> {
        context
            .validate()
            .map_err(|_| invalid_tool("resource.stage3.tool.context_invalid"))?;
        context
            .validate_write(request)
            .map_err(|_| invalid_tool("resource.stage3.tool.write_invalid"))?;
        // The host revision is a CAS implementation detail, not part of the
        // business operation's replay identity.
        let request_sha256 = digest_json(&request.action)?;
        let binding = self.verified_binding(context, now_unix_ms)?;
        if let Some(receipt) = replay_receipt(&binding.draft, request, &request_sha256)? {
            return Ok(receipt);
        }
        if request.base_revision != binding.draft.revision {
            return Err(base_revision_conflict_tool(binding.draft.revision));
        }
        if binding.draft.finalized {
            return Err(tool_error(
                Stage3ToolErrorKind::InvalidState,
                "resource.stage3.tool.draft_finalized",
            ));
        }
        if binding.draft.applied_operations.len() >= RESOURCE_STAGE3_TOOL_MAX_OPERATION_RECEIPTS {
            return Err(tool_error(
                Stage3ToolErrorKind::InvalidState,
                "resource.stage3.tool.operation_limit_reached",
            ));
        }

        let mut next = binding.draft.clone();
        match &request.action {
            ResourceStage3ToolWriteAction::UpsertSemanticRecords { records } => {
                self.validate_semantic_evidence(context, records)?;
                let mut merged: BTreeMap<String, ResourceStage3SemanticRecord> = next
                    .semantic_records
                    .into_iter()
                    .map(|record| (record.record_id.clone(), record))
                    .collect();
                for record in records {
                    merged.insert(record.record_id.clone(), record.clone());
                }
                if merged.len() > RESOURCE_STAGE3_TOOL_MAX_TOTAL_RECORDS {
                    return Err(invalid_tool("resource.stage3.tool.record_limit_reached"));
                }
                next.semantic_records = merged.into_values().collect();
            }
            ResourceStage3ToolWriteAction::UpsertVerificationRecords { records } => {
                let parent = binding
                    .parent_authoring
                    .as_ref()
                    .ok_or_else(integrity_tool)?;
                self.validate_verification_evidence(context, parent, records)?;
                let mut merged: BTreeMap<String, ResourceStage3VerificationRecord> = next
                    .verification_records
                    .into_iter()
                    .map(|record| (record.verification_id.clone(), record))
                    .collect();
                for record in records {
                    merged.insert(record.verification_id.clone(), record.clone());
                }
                if merged.len() > RESOURCE_STAGE3_TOOL_MAX_TOTAL_RECORDS {
                    return Err(invalid_tool("resource.stage3.tool.record_limit_reached"));
                }
                next.verification_records = merged.into_values().collect();
            }
            ResourceStage3ToolWriteAction::Finalize => {
                finalize_draft(&mut next, binding.parent_authoring.as_ref())?;
            }
        }
        next.revision = next.revision.saturating_add(1);
        next.updated_at_unix_ms = now_unix_ms;
        let receipt = ResourceStage3ToolOperationReceipt {
            operation_id: request.operation_id.clone(),
            request_sha256,
            resulting_revision: next.revision,
            finalized: next.finalized,
            final_digest: next.final_digest.clone(),
        };
        next.applied_operations.push(receipt.clone());
        next.validate()
            .map_err(|_| invalid_tool("resource.stage3.tool.draft_invalid"))?;
        validate_draft_payload_sizes(&next)?;
        match self.repository.compare_and_swap_tool_draft(
            request.base_revision,
            &next,
            context.expires_at_unix_ms,
        ) {
            Ok(stored) if stored == next => Ok(receipt),
            Ok(_) => Err(integrity_tool()),
            Err(error) if error.kind() == Stage3ToolErrorKind::Conflict => {
                let latest = self.verified_binding(context, now_unix_ms)?;
                replay_receipt(&latest.draft, request, &receipt.request_sha256)?
                    .ok_or_else(|| base_revision_conflict_tool(latest.draft.revision))
            }
            Err(error) => Err(error),
        }
    }

    fn verified_binding(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        now_unix_ms: u64,
    ) -> Result<Stage3ToolBindingSnapshot, Stage3ToolError> {
        context
            .validate()
            .map_err(|_| invalid_tool("resource.stage3.tool.context_invalid"))?;
        ensure_not_expired(context, now_unix_ms)?;
        let binding = self
            .repository
            .load_tool_binding(&context.owner_id, &context.draft_id)?;
        validate_binding(context, &binding, now_unix_ms)?;
        Ok(binding)
    }

    fn validate_semantic_evidence(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        records: &[ResourceStage3SemanticRecord],
    ) -> Result<(), Stage3ToolError> {
        let requested = records
            .iter()
            .flat_map(|record| {
                std::iter::once(record.node_id.clone())
                    .chain(record.evidence_node_ids.iter().cloned())
            })
            .collect::<BTreeSet<_>>();
        let stored = self.repository.load_tool_node_ids(context, &requested)?;
        if stored != requested {
            return Err(tool_error(
                Stage3ToolErrorKind::Forbidden,
                "resource.stage3.tool.evidence_outside_session",
            ));
        }
        Ok(())
    }

    fn validate_verification_evidence(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        parent: &ResourceStage3ToolDraft,
        records: &[ResourceStage3VerificationRecord],
    ) -> Result<(), Stage3ToolError> {
        let semantic_ids = parent
            .semantic_records
            .iter()
            .map(|record| record.record_id.as_str())
            .collect::<BTreeSet<_>>();
        if records
            .iter()
            .any(|record| !semantic_ids.contains(record.semantic_record_id.as_str()))
        {
            return Err(tool_error(
                Stage3ToolErrorKind::Forbidden,
                "resource.stage3.tool.semantic_record_outside_parent",
            ));
        }
        let requested = records
            .iter()
            .flat_map(|record| record.evidence_node_ids.iter().cloned())
            .collect::<BTreeSet<_>>();
        let stored = self.repository.load_tool_node_ids(context, &requested)?;
        if stored != requested {
            return Err(tool_error(
                Stage3ToolErrorKind::Forbidden,
                "resource.stage3.tool.evidence_outside_session",
            ));
        }
        Ok(())
    }
}

impl<R: Stage3ToolRepository> Stage3ToolService<R> {
    fn read_for_model(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        action: ResourceStage3ToolReadAction,
        now_unix_ms: u64,
    ) -> Result<Value, Stage3ToolError> {
        for attempt in 0..2 {
            let revision = self.verified_binding(context, now_unix_ms)?.draft.revision;
            match self.read(
                context,
                &ResourceStage3ToolReadRequest {
                    base_revision: revision,
                    action: action.clone(),
                },
                now_unix_ms,
            ) {
                Ok(page) => return project_model_read_page(page),
                Err(error) if attempt == 0 && error.kind() == Stage3ToolErrorKind::Conflict => {}
                Err(error) => return Err(error),
            }
        }
        Err(conflict_tool())
    }

    fn write_for_model(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        action: ResourceStage3ToolWriteAction,
        operation_seed: &str,
        now_unix_ms: u64,
    ) -> Result<Value, Stage3ToolError> {
        let accepted_record_count = match &action {
            ResourceStage3ToolWriteAction::UpsertSemanticRecords { records } => records.len(),
            ResourceStage3ToolWriteAction::UpsertVerificationRecords { records } => records.len(),
            ResourceStage3ToolWriteAction::Finalize => 0,
        };
        for attempt in 0..2 {
            let revision = self.verified_binding(context, now_unix_ms)?.draft.revision;
            let request = ResourceStage3ToolWriteRequest {
                operation_id: host_operation_id(context, operation_seed, &action)?,
                base_revision: revision,
                action: action.clone(),
            };
            match self.write(context, &request, now_unix_ms) {
                Ok(receipt) => {
                    return Ok(serde_json::json!({
                        "accepted": true,
                        "disposition": if receipt.finalized { "finalized" } else { "applied" },
                        "accepted_record_count": accepted_record_count,
                        "finalized": receipt.finalized,
                        "issues": [],
                    }));
                }
                Err(error) if attempt == 0 && error.kind() == Stage3ToolErrorKind::Conflict => {}
                Err(error) => return Err(error),
            }
        }
        Err(conflict_tool())
    }
}

fn host_operation_id(
    context: &ResourceStage3ToolTrustedContext,
    operation_seed: &str,
    action: &ResourceStage3ToolWriteAction,
) -> Result<String, Stage3ToolError> {
    let identity = serde_json::json!({
        "run_id": context.run_id,
        "draft_id": context.draft_id,
        "operation_seed": operation_seed,
        "action": action,
    });
    Ok(format!("host-{}", digest_json(&identity)?))
}

fn project_model_read_page(page: ResourceStage3ToolReadPage) -> Result<Value, Stage3ToolError> {
    let mut entries = serde_json::to_value(page.entries).map_err(|_| integrity_tool())?;
    remove_model_internal_fields(&mut entries);
    Ok(serde_json::json!({
        "finalized": page.finalized,
        "next_cursor": page.next_cursor,
        "entries": entries,
    }))
}

fn remove_model_internal_fields(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|name, _| {
                !matches!(
                    name.as_str(),
                    "revision"
                        | "generation"
                        | "run_id"
                        | "draft_id"
                        | "session_id"
                        | "final_digest"
                        | "content_sha256"
                        | "source_fence_sha256"
                        | "decoder_version"
                        | "read_pipeline_id"
                        | "read_pipeline_sha256"
                        | "rag_pipeline_id"
                        | "rag_pipeline_sha256"
                        | "prompt_bundle_sha256"
                        | "tool_package_id"
                        | "tool_package_version"
                        | "tool_package_sha256"
                        | "body_sha256"
                        | "analysis_revision"
                        | "manifest_sha256"
                        | "source_sha256"
                        | "config_sha256"
                        | "output_sha256"
                        | "page_source_sha256"
                )
            });
            for child in fields.values_mut() {
                remove_model_internal_fields(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                remove_model_internal_fields(item);
            }
        }
        _ => {}
    }
}

fn parse_model_read_action(
    arguments: Value,
) -> Result<ResourceStage3ToolReadAction, Stage3ToolError> {
    ensure_model_action_shape(&arguments, false)?;
    serde_json::from_value(arguments)
        .map_err(|_| invalid_tool("resource.stage3.tool.arguments_invalid"))
}

fn parse_model_write_action(
    arguments: Value,
) -> Result<ResourceStage3ToolWriteAction, Stage3ToolError> {
    ensure_model_action_shape(&arguments, true)?;
    serde_json::from_value(arguments)
        .map_err(|_| invalid_tool("resource.stage3.tool.arguments_invalid"))
}

fn ensure_model_action_shape(arguments: &Value, write: bool) -> Result<(), Stage3ToolError> {
    let object = arguments
        .as_object()
        .ok_or_else(|| invalid_tool("resource.stage3.tool.arguments_invalid"))?;
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_tool("resource.stage3.tool.arguments_invalid"))?;
    let allowed = if write {
        match kind {
            "upsert_semantic_records" | "upsert_verification_records" => &["kind", "records"][..],
            "finalize" => &["kind"][..],
            _ => return Err(invalid_tool("resource.stage3.tool.arguments_invalid")),
        }
    } else {
        match kind {
            "read_artifact_page"
            | "read_node_page"
            | "read_semantic_record_page"
            | "read_verification_record_page"
            | "read_bound_ocr_text_page" => &["kind", "cursor", "page_size"][..],
            "read_context"
            | "read_frozen_source"
            | "read_frozen_session"
            | "read_candidate_summary"
            | "read_bound_ocr_summary" => &["kind"][..],
            _ => return Err(invalid_tool("resource.stage3.tool.arguments_invalid")),
        }
    };
    if object.keys().any(|name| !allowed.contains(&name.as_str())) {
        return Err(invalid_tool("resource.stage3.tool.arguments_invalid"));
    }
    Ok(())
}

#[derive(Clone)]
pub struct Stage3ToolHostHandler<R> {
    service: Stage3ToolService<R>,
}

impl<R: Stage3ToolRepository> Stage3ToolHostHandler<R> {
    #[must_use]
    pub const fn new(repository: R) -> Self {
        Self {
            service: Stage3ToolService::new(repository),
        }
    }

    pub fn handle(
        &self,
        handler_ref: &str,
        arguments: Value,
        protected_context: &ResourceStage3ToolTrustedContext,
        now_unix_ms: u64,
    ) -> Result<Value, Stage3ToolError> {
        self.handle_with_operation_seed(
            handler_ref,
            arguments,
            protected_context,
            "direct-host-call",
            now_unix_ms,
        )
    }

    fn handle_with_operation_seed(
        &self,
        handler_ref: &str,
        arguments: Value,
        protected_context: &ResourceStage3ToolTrustedContext,
        operation_seed: &str,
        now_unix_ms: u64,
    ) -> Result<Value, Stage3ToolError> {
        let value = match handler_ref {
            RESOURCE_STAGE3_READ_HANDLER_REF => {
                let action = parse_model_read_action(arguments)?;
                self.service
                    .read_for_model(protected_context, action, now_unix_ms)?
            }
            RESOURCE_STAGE3_WRITE_HANDLER_REF => {
                let action = parse_model_write_action(arguments)?;
                self.service.write_for_model(
                    protected_context,
                    action,
                    operation_seed,
                    now_unix_ms,
                )?
            }
            _ => {
                return Err(tool_error(
                    Stage3ToolErrorKind::Forbidden,
                    "resource.stage3.tool.handler_mismatch",
                ));
            }
        };
        Ok(value)
    }

    /// Parses the authenticated sidecar host envelope and verifies that its
    /// protected context is exactly the context registered by the desktop run
    /// route before dispatching either fixed Stage 3 handler.
    pub fn dispatch_sidecar_request(
        &self,
        host_request: &SidecarHostRequest,
        expected_context: Option<&ResourceStage3ToolTrustedContext>,
        now_unix_ms: u64,
    ) -> Result<Value, Stage3ToolError> {
        if host_request.operation != LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION {
            return Err(tool_error(
                Stage3ToolErrorKind::Forbidden,
                "resource.stage3.tool.host_operation_mismatch",
            ));
        }
        let payload: Stage3ToolPackageCallPayload =
            serde_json::from_value(host_request.payload.clone())
                .map_err(|_| invalid_tool("resource.stage3.tool.host_payload_invalid"))?;
        payload
            .execution_authority
            .validate(now_unix_ms)
            .map_err(|_| invalid_tool("resource.stage3.tool.execution_authority_expired"))?;
        if expected_context.is_some_and(|expected| expected != &payload.protected_context) {
            return Err(tool_error(
                Stage3ToolErrorKind::Forbidden,
                "resource.stage3.tool.protected_context_mismatch",
            ));
        }
        let mut protected_context = payload.protected_context;
        protected_context.expires_at_unix_ms = protected_context
            .expires_at_unix_ms
            .min(payload.execution_authority.expires_at_unix_ms);
        self.handle_with_operation_seed(
            &payload.handler_ref,
            payload.arguments,
            &protected_context,
            &host_request.gateway_request_id,
            now_unix_ms,
        )
    }

    #[must_use]
    pub const fn supported_tool_names() -> [&'static str; 2] {
        [
            RESOURCE_STAGE3_READ_TOOL_NAME,
            RESOURCE_STAGE3_WRITE_TOOL_NAME,
        ]
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage3ToolPackageCallPayload {
    handler_ref: String,
    arguments: Value,
    protected_context: ResourceStage3ToolTrustedContext,
    execution_authority: LlmWorkbenchToolExecutionAuthority,
}

fn validate_session_package(session: &ResourceStage3Session) -> Result<(), Stage3ToolError> {
    if !resource_stage3_tool_package_binding_is_supported(
        &session.tool_package_id,
        &session.tool_package_version,
        &session.tool_package_sha256,
    ) {
        return Err(tool_error(
            Stage3ToolErrorKind::Forbidden,
            "resource.stage3.tool.package_binding_mismatch",
        ));
    }
    Ok(())
}

fn ensure_not_expired(
    context: &ResourceStage3ToolTrustedContext,
    now_unix_ms: u64,
) -> Result<(), Stage3ToolError> {
    if now_unix_ms == 0 || now_unix_ms >= context.expires_at_unix_ms {
        return Err(tool_error(
            Stage3ToolErrorKind::Expired,
            "resource.stage3.tool.binding_expired",
        ));
    }
    Ok(())
}

fn validate_recovered_finalized_binding(
    request: &RequireFinalizedStage3ToolDraftRequest,
    binding: &Stage3ToolBindingSnapshot,
) -> Result<(), Stage3ToolError> {
    binding.session.validate().map_err(|_| integrity_tool())?;
    binding.draft.validate().map_err(|_| integrity_tool())?;
    validate_session_package(&binding.session)?;
    let draft = &binding.draft;
    if !draft.finalized
        || draft.final_digest.is_none()
        || draft.owner_id != request.owner_id
        || draft.draft_id != request.draft_id
        || draft.session_id != request.session_id
        || draft.resource_id != request.resource_id
        || draft.generation != request.generation
        || draft.mode != request.mode
        || draft.source_fence_sha256 != request.source_fence_sha256
        || draft.tool_package_sha256 != request.tool_package_sha256
        || draft.parent_draft_id != request.expected_parent_draft_id
        || binding.session.owner_id != request.owner_id
        || binding.session.session_id != request.session_id
        || binding.session.resource_id != request.resource_id
        || binding.session.generation != request.generation
        || binding.session.source.source_fence_sha256 != request.source_fence_sha256
        || binding.session.tool_package_sha256 != request.tool_package_sha256
    {
        return Err(tool_error(
            Stage3ToolErrorKind::Forbidden,
            "resource.stage3.tool.finalized_binding_mismatch",
        ));
    }
    let state_allowed = match request.mode {
        ResourceStage3ToolMode::SemanticAuthoring => matches!(
            binding.session.state,
            ResourceStage3SessionState::Analyzing
                | ResourceStage3SessionState::Validating
                | ResourceStage3SessionState::ReadyForReview
        ),
        ResourceStage3ToolMode::Verification => matches!(
            binding.session.state,
            ResourceStage3SessionState::Validating | ResourceStage3SessionState::ReadyForReview
        ),
    };
    if !state_allowed {
        return Err(tool_error(
            Stage3ToolErrorKind::InvalidState,
            "resource.stage3.tool.finalized_context_state_invalid",
        ));
    }
    match request.mode {
        ResourceStage3ToolMode::SemanticAuthoring => {
            if binding.parent_authoring.is_some() {
                return Err(integrity_tool());
            }
        }
        ResourceStage3ToolMode::Verification => {
            let parent = binding
                .parent_authoring
                .as_ref()
                .ok_or_else(integrity_tool)?;
            parent.validate().map_err(|_| integrity_tool())?;
            if !parent.finalized
                || parent.mode != ResourceStage3ToolMode::SemanticAuthoring
                || parent.draft_id.as_str()
                    != request
                        .expected_parent_draft_id
                        .as_deref()
                        .ok_or_else(integrity_tool)?
                || parent.owner_id != draft.owner_id
                || parent.session_id != draft.session_id
                || parent.resource_id != draft.resource_id
                || parent.generation != draft.generation
                || parent.source_fence_sha256 != draft.source_fence_sha256
                || parent.tool_package_sha256 != draft.tool_package_sha256
            {
                return Err(integrity_tool());
            }
        }
    }
    let mut recalculated = draft.clone();
    recalculated.finalized = false;
    recalculated.final_digest = None;
    finalize_draft(&mut recalculated, binding.parent_authoring.as_ref())?;
    if recalculated.final_digest != draft.final_digest {
        return Err(integrity_tool());
    }
    Ok(())
}

fn validate_binding(
    context: &ResourceStage3ToolTrustedContext,
    binding: &Stage3ToolBindingSnapshot,
    now_unix_ms: u64,
) -> Result<(), Stage3ToolError> {
    binding.session.validate().map_err(|_| integrity_tool())?;
    binding.draft.validate().map_err(|_| integrity_tool())?;
    validate_session_package(&binding.session)?;
    let draft = &binding.draft;
    if draft.owner_id != context.owner_id
        || draft.run_id != context.run_id
        || draft.draft_id != context.draft_id
        || draft.session_id != context.session_id
        || draft.resource_id != context.resource_id
        || draft.generation != context.generation
        || draft.mode != context.mode
        || draft.source_fence_sha256 != context.source_fence_sha256
        || draft.tool_package_sha256 != context.tool_package_sha256
        || draft.bound_ocr_experiment_id != context.bound_ocr_experiment_id
        || draft.bound_ocr_source_sha256 != context.bound_ocr_source_sha256
        || draft.expires_at_unix_ms != context.expires_at_unix_ms
        || now_unix_ms >= draft.expires_at_unix_ms
        || binding.session.owner_id != context.owner_id
        || binding.session.session_id != context.session_id
        || binding.session.resource_id != context.resource_id
        || binding.session.generation != context.generation
        || binding.session.source.source_fence_sha256 != context.source_fence_sha256
        || binding.session.tool_package_sha256 != context.tool_package_sha256
    {
        return Err(tool_error(
            Stage3ToolErrorKind::Forbidden,
            "resource.stage3.tool.binding_mismatch",
        ));
    }
    let state_allowed = match context.mode {
        ResourceStage3ToolMode::SemanticAuthoring if draft.finalized => matches!(
            binding.session.state,
            ResourceStage3SessionState::Analyzing
                | ResourceStage3SessionState::Validating
                | ResourceStage3SessionState::ReadyForReview
        ),
        ResourceStage3ToolMode::SemanticAuthoring => {
            binding.session.state == ResourceStage3SessionState::Analyzing
        }
        ResourceStage3ToolMode::Verification if draft.finalized => matches!(
            binding.session.state,
            ResourceStage3SessionState::Validating | ResourceStage3SessionState::ReadyForReview
        ),
        ResourceStage3ToolMode::Verification => {
            binding.session.state == ResourceStage3SessionState::Validating
        }
    };
    if !state_allowed {
        return Err(tool_error(
            Stage3ToolErrorKind::InvalidState,
            "resource.stage3.tool.session_state_invalid",
        ));
    }
    match context.mode {
        ResourceStage3ToolMode::SemanticAuthoring => {
            if draft.parent_draft_id.is_some() || binding.parent_authoring.is_some() {
                return Err(integrity_tool());
            }
        }
        ResourceStage3ToolMode::Verification => {
            let parent = binding
                .parent_authoring
                .as_ref()
                .ok_or_else(integrity_tool)?;
            parent.validate().map_err(|_| integrity_tool())?;
            if !parent.finalized
                || parent.mode != ResourceStage3ToolMode::SemanticAuthoring
                || draft.parent_draft_id.as_deref() != Some(parent.draft_id.as_str())
                || parent.owner_id != draft.owner_id
                || parent.session_id != draft.session_id
                || parent.resource_id != draft.resource_id
                || parent.generation != draft.generation
                || parent.source_fence_sha256 != draft.source_fence_sha256
                || parent.tool_package_sha256 != draft.tool_package_sha256
            {
                return Err(integrity_tool());
            }
        }
    }
    Ok(())
}

fn replay_receipt(
    draft: &ResourceStage3ToolDraft,
    request: &ResourceStage3ToolWriteRequest,
    request_sha256: &str,
) -> Result<Option<ResourceStage3ToolOperationReceipt>, Stage3ToolError> {
    let Some(receipt) = draft
        .applied_operations
        .iter()
        .find(|receipt| receipt.operation_id == request.operation_id)
    else {
        return Ok(None);
    };
    if receipt.request_sha256 != request_sha256 {
        return Err(operation_id_conflict_tool(draft.revision));
    }
    Ok(Some(receipt.clone()))
}

fn finalize_draft(
    draft: &mut ResourceStage3ToolDraft,
    parent: Option<&ResourceStage3ToolDraft>,
) -> Result<(), Stage3ToolError> {
    let final_digest = match draft.mode {
        ResourceStage3ToolMode::SemanticAuthoring => {
            if draft.semantic_records.is_empty() {
                return Err(tool_error(
                    Stage3ToolErrorKind::InvalidState,
                    "resource.stage3.tool.semantic_records_required",
                ));
            }
            digest_json(&Stage3ToolFinalDigestBody {
                schema_version: 1,
                mode: draft.mode,
                session_id: &draft.session_id,
                generation: draft.generation,
                source_fence_sha256: &draft.source_fence_sha256,
                parent_digest: None,
                records: &draft.semantic_records,
            })?
        }
        ResourceStage3ToolMode::Verification => {
            let parent = parent.ok_or_else(integrity_tool)?;
            let semantic_ids = parent
                .semantic_records
                .iter()
                .map(|record| record.record_id.as_str())
                .collect::<BTreeSet<_>>();
            let verification_ids = draft
                .verification_records
                .iter()
                .map(|record| record.semantic_record_id.as_str())
                .collect::<BTreeSet<_>>();
            if semantic_ids.is_empty()
                || semantic_ids != verification_ids
                || verification_ids.len() != draft.verification_records.len()
            {
                return Err(tool_error(
                    Stage3ToolErrorKind::InvalidState,
                    "resource.stage3.tool.verification_coverage_incomplete",
                ));
            }
            digest_json(&Stage3ToolFinalDigestBody {
                schema_version: 1,
                mode: draft.mode,
                session_id: &draft.session_id,
                generation: draft.generation,
                source_fence_sha256: &draft.source_fence_sha256,
                parent_digest: parent.final_digest.as_deref(),
                records: &draft.verification_records,
            })?
        }
    };
    draft.finalized = true;
    draft.final_digest = Some(final_digest);
    Ok(())
}

#[derive(Serialize)]
struct Stage3ToolFinalDigestBody<'a, T> {
    schema_version: u16,
    mode: ResourceStage3ToolMode,
    session_id: &'a str,
    generation: u64,
    source_fence_sha256: &'a str,
    parent_digest: Option<&'a str>,
    records: &'a T,
}

fn session_summary(session: &ResourceStage3Session) -> ResourceStage3ToolSessionSummary {
    ResourceStage3ToolSessionSummary {
        session_id: session.session_id.clone(),
        resource_id: session.resource_id,
        generation: session.generation,
        read_pipeline_id: session.read_pipeline.pipeline_id.clone(),
        read_pipeline_sha256: session.read_pipeline.pipeline_sha256.clone(),
        rag_pipeline_id: session
            .rag_pipeline
            .as_ref()
            .map(|binding| binding.pipeline_id.clone()),
        rag_pipeline_sha256: session
            .rag_pipeline
            .as_ref()
            .map(|binding| binding.pipeline_sha256.clone()),
        prompt_bundle_sha256: session.prompt_bundle_sha256.clone(),
        tool_package_id: session.tool_package_id.clone(),
        tool_package_version: session.tool_package_version.clone(),
        tool_package_sha256: session.tool_package_sha256.clone(),
        state: session.state,
        revision: session.revision,
    }
}

fn candidate_summary(
    candidate: ResourceStage3CandidateManifest,
) -> ResourceStage3ToolCandidateSummary {
    ResourceStage3ToolCandidateSummary {
        candidate_id: candidate.candidate_id,
        generation: candidate.generation,
        source_fence_sha256: candidate.source_fence_sha256,
        manifest_sha256: candidate.manifest_sha256,
        state: candidate.state,
        artifact_count: candidate.artifact_ids.len() as u64,
        node_count: candidate.node_count,
        retrieval_node_count: candidate.retrieval_node_count,
        unresolved_effect_count: candidate.unresolved_effect_count,
    }
}

fn validate_bound_ocr_result(
    context: &ResourceStage3ToolTrustedContext,
    result: &ResourceStage3OcrResult,
) -> Result<(), Stage3ToolError> {
    result.validate().map_err(|_| integrity_tool())?;
    if result.experiment_id
        != context
            .bound_ocr_experiment_id
            .as_deref()
            .unwrap_or_default()
        || result.source_sha256
            != context
                .bound_ocr_source_sha256
                .as_deref()
                .unwrap_or_default()
    {
        return Err(integrity_tool());
    }
    Ok(())
}

fn ocr_text_chunks(result: &ResourceStage3OcrResult) -> Vec<ResourceStage3ToolOcrTextChunk> {
    let mut chunks = Vec::new();
    for page in &result.pages {
        for (chunk_index, text) in split_utf8_chunks(&page.text, 4_096).into_iter().enumerate() {
            chunks.push(ResourceStage3ToolOcrTextChunk {
                page_index: page.page_index,
                chunk_index: u32::try_from(chunk_index).unwrap_or(u32::MAX),
                page_source_sha256: page.source_sha256.clone(),
                text: text.to_owned(),
            });
        }
    }
    chunks
}

fn bounded_tool_text(value: Option<String>, maximum_bytes: usize) -> (Option<String>, bool) {
    let Some(value) = value else {
        return (None, false);
    };
    if value.len() <= maximum_bytes {
        return (Some(value), false);
    }
    let end = utf8_boundary_at_or_before(&value, maximum_bytes);
    (Some(value[..end].to_owned()), true)
}

fn split_utf8_chunks(value: &str, maximum_bytes: usize) -> Vec<&str> {
    if value.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < value.len() {
        let relative_end = utf8_boundary_at_or_before(&value[start..], maximum_bytes);
        let end = start.saturating_add(relative_end.max(1)).min(value.len());
        chunks.push(&value[start..end]);
        start = end;
    }
    chunks
}

fn utf8_boundary_at_or_before(value: &str, maximum_bytes: usize) -> usize {
    let mut end = value.len().min(maximum_bytes);
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    if end == 0 && !value.is_empty() {
        value.chars().next().map(char::len_utf8).unwrap_or_default()
    } else {
        end
    }
}

fn single_entry(
    revision: u64,
    finalized: bool,
    entry: ResourceStage3ToolReadEntry,
) -> ResourceStage3ToolReadPage {
    ResourceStage3ToolReadPage {
        revision,
        finalized,
        next_cursor: None,
        entries: vec![entry],
    }
}

fn vector_page<T, F>(
    values: &[T],
    cursor: &Option<String>,
    page_size: u16,
    revision: u64,
    finalized: bool,
    map: F,
) -> Result<ResourceStage3ToolReadPage, Stage3ToolError>
where
    F: Fn(&T) -> ResourceStage3ToolReadEntry,
{
    let offset = parse_cursor(cursor)?;
    let end = offset
        .saturating_add(usize::from(page_size))
        .min(values.len());
    let entries = values
        .get(offset..end)
        .unwrap_or_default()
        .iter()
        .map(map)
        .collect();
    Ok(ResourceStage3ToolReadPage {
        revision,
        finalized,
        next_cursor: (end < values.len()).then(|| end.to_string()),
        entries,
    })
}

fn parse_cursor(cursor: &Option<String>) -> Result<usize, Stage3ToolError> {
    cursor
        .as_deref()
        .unwrap_or("0")
        .parse::<usize>()
        .map_err(|_| invalid_tool("resource.stage3.tool.cursor_invalid"))
}

fn read_action_has_invalid_cursor(action: &ResourceStage3ToolReadAction) -> bool {
    let cursor = match action {
        ResourceStage3ToolReadAction::ReadArtifactPage { cursor, .. }
        | ResourceStage3ToolReadAction::ReadNodePage { cursor, .. }
        | ResourceStage3ToolReadAction::ReadSemanticRecordPage { cursor, .. }
        | ResourceStage3ToolReadAction::ReadVerificationRecordPage { cursor, .. }
        | ResourceStage3ToolReadAction::ReadBoundOcrTextPage { cursor, .. } => cursor,
        ResourceStage3ToolReadAction::ReadContext
        | ResourceStage3ToolReadAction::ReadFrozenSource
        | ResourceStage3ToolReadAction::ReadFrozenSession
        | ResourceStage3ToolReadAction::ReadCandidateSummary
        | ResourceStage3ToolReadAction::ReadBoundOcrSummary => return false,
    };
    cursor
        .as_deref()
        .is_some_and(|value| value.parse::<usize>().is_err())
}

fn digest_json(value: &impl Serialize) -> Result<String, Stage3ToolError> {
    let bytes = serde_json::to_vec(value).map_err(|_| integrity_tool())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn validate_draft_payload_sizes(draft: &ResourceStage3ToolDraft) -> Result<(), Stage3ToolError> {
    let semantic = serde_json::to_vec(&draft.semantic_records).map_err(|_| integrity_tool())?;
    let verification =
        serde_json::to_vec(&draft.verification_records).map_err(|_| integrity_tool())?;
    let operations = serde_json::to_vec(&draft.applied_operations).map_err(|_| integrity_tool())?;
    if semantic.len() > 1_048_576 || verification.len() > 1_048_576 || operations.len() > 262_144 {
        return Err(invalid_tool("resource.stage3.tool.payload_too_large"));
    }
    Ok(())
}

fn tool_error(kind: Stage3ToolErrorKind, code: &'static str) -> Stage3ToolError {
    Stage3ToolError::new(kind, code)
}

fn invalid_tool(code: &'static str) -> Stage3ToolError {
    tool_error(Stage3ToolErrorKind::InvalidInput, code)
}

fn conflict_tool() -> Stage3ToolError {
    tool_error(
        Stage3ToolErrorKind::Conflict,
        "resource.stage3.tool.revision_conflict",
    )
}

fn base_revision_conflict_tool(current_revision: u64) -> Stage3ToolError {
    Stage3ToolError {
        kind: Stage3ToolErrorKind::Conflict,
        code: "resource.stage3.tool.revision_conflict",
        correction: Stage3ToolCorrectionContext::BaseRevision { current_revision },
    }
}

fn operation_id_conflict_tool(current_revision: u64) -> Stage3ToolError {
    Stage3ToolError {
        kind: Stage3ToolErrorKind::Conflict,
        code: "resource.stage3.tool.revision_conflict",
        correction: Stage3ToolCorrectionContext::OperationId { current_revision },
    }
}

fn integrity_tool() -> Stage3ToolError {
    tool_error(
        Stage3ToolErrorKind::Integrity,
        "resource.stage3.tool.storage_integrity",
    )
}

impl Stage3ToolRepository for PostgresResourceIdentityStore {
    fn create_tool_draft(
        &self,
        draft: &ResourceStage3ToolDraft,
        now_unix_ms: u64,
    ) -> Result<ResourceStage3ToolDraft, Stage3ToolError> {
        draft
            .validate()
            .map_err(|_| invalid_tool("resource.stage3.tool.draft_invalid"))?;
        if now_unix_ms == 0 || now_unix_ms >= draft.expires_at_unix_ms {
            return Err(tool_error(
                Stage3ToolErrorKind::Expired,
                "resource.stage3.tool.binding_expired",
            ));
        }
        let mut client = self.client().map_err(|_| storage_tool())?;
        let mut transaction = client.transaction().map_err(map_postgres_tool_error)?;
        let session_row = transaction
            .query_opt(
                "SELECT session_payload
                 FROM yichen_resource.resource_stage3_sessions
                 WHERE owner_id = $1 AND session_id = $2
                 FOR SHARE",
                &[&draft.owner_id, &draft.session_id],
            )
            .map_err(map_postgres_tool_error)?
            .ok_or_else(not_found_tool)?;
        let session: ResourceStage3Session = parse_json(session_row.get("session_payload"))?;
        validate_draft_session_for_create(draft, &session)?;

        if let Some(row) = transaction
            .query_opt(
                "SELECT * FROM yichen_resource.resource_stage3_tool_drafts
                 WHERE owner_id = $1 AND run_id = $2
                 FOR SHARE",
                &[&draft.owner_id, &draft.run_id],
            )
            .map_err(map_postgres_tool_error)?
        {
            let existing = parse_draft_row(&row)?;
            if existing == *draft {
                transaction.commit().map_err(map_postgres_tool_error)?;
                return Ok(existing);
            }
            return Err(conflict_tool());
        }

        let mode = enum_text(draft.mode)?;
        let generation = to_i64(draft.generation)?;
        let resource_id = to_i64(draft.resource_id)?;
        let now = to_i64(now_unix_ms)?;
        transaction
            .execute(
                "DELETE FROM yichen_resource.resource_stage3_tool_drafts
                 WHERE owner_id = $1 AND session_id = $2 AND generation = $3
                   AND mode = $4 AND NOT finalized AND expires_at_unix_ms <= $5",
                &[&draft.owner_id, &draft.session_id, &generation, &mode, &now],
            )
            .map_err(map_postgres_tool_error)?;

        if let Some(parent_id) = &draft.parent_draft_id {
            let row = transaction
                .query_opt(
                    "SELECT * FROM yichen_resource.resource_stage3_tool_drafts
                     WHERE owner_id = $1 AND draft_id = $2
                     FOR SHARE",
                    &[&draft.owner_id, parent_id],
                )
                .map_err(map_postgres_tool_error)?
                .ok_or_else(not_found_tool)?;
            let parent = parse_draft_row(&row)?;
            validate_parent_for_verification(draft, &parent)?;
        }

        let semantic = json_value(&draft.semantic_records)?;
        let verification = json_value(&draft.verification_records)?;
        let operations = json_value(&draft.applied_operations)?;
        let revision = to_i64(draft.revision)?;
        let expires = to_i64(draft.expires_at_unix_ms)?;
        let created = to_i64(draft.created_at_unix_ms)?;
        let updated = to_i64(draft.updated_at_unix_ms)?;
        transaction
            .execute(
                "INSERT INTO yichen_resource.resource_stage3_tool_drafts(
                    draft_id, owner_id, run_id, session_id, resource_id, generation,
                    mode, parent_draft_id, source_fence_sha256, tool_package_sha256,
                    bound_ocr_experiment_id, bound_ocr_source_sha256, revision, finalized,
                    semantic_payload, verification_payload, operation_receipts, final_digest,
                    expires_at_unix_ms, created_at_unix_ms, updated_at_unix_ms
                 ) VALUES (
                    $1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                    $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21
                 )",
                &[
                    &draft.draft_id,
                    &draft.owner_id,
                    &draft.run_id,
                    &draft.session_id,
                    &resource_id,
                    &generation,
                    &mode,
                    &draft.parent_draft_id,
                    &draft.source_fence_sha256,
                    &draft.tool_package_sha256,
                    &draft.bound_ocr_experiment_id,
                    &draft.bound_ocr_source_sha256,
                    &revision,
                    &draft.finalized,
                    &semantic,
                    &verification,
                    &operations,
                    &draft.final_digest,
                    &expires,
                    &created,
                    &updated,
                ],
            )
            .map_err(map_postgres_tool_error)?;
        transaction.commit().map_err(map_postgres_tool_error)?;
        Ok(draft.clone())
    }

    fn load_tool_binding(
        &self,
        owner_id: &str,
        draft_id: &str,
    ) -> Result<Stage3ToolBindingSnapshot, Stage3ToolError> {
        let draft = load_postgres_draft(self, owner_id, draft_id)?;
        let session = self
            .load_stage3_session(owner_id, &draft.session_id)
            .map_err(map_stage3_storage_tool_error)?;
        let parent_authoring = draft
            .parent_draft_id
            .as_deref()
            .map(|parent| load_postgres_draft(self, owner_id, parent))
            .transpose()?;
        Ok(Stage3ToolBindingSnapshot {
            session,
            draft,
            parent_authoring,
        })
    }

    fn compare_and_swap_tool_draft(
        &self,
        expected_revision: u64,
        next: &ResourceStage3ToolDraft,
        expires_at_unix_ms: u64,
    ) -> Result<ResourceStage3ToolDraft, Stage3ToolError> {
        next.validate()
            .map_err(|_| invalid_tool("resource.stage3.tool.draft_invalid"))?;
        if expected_revision == 0
            || expires_at_unix_ms == 0
            || next.revision != expected_revision.saturating_add(1)
        {
            return Err(invalid_tool("resource.stage3.tool.revision_invalid"));
        }
        let mut client = self.client().map_err(|_| storage_tool())?;
        let mut transaction = client.transaction().map_err(map_postgres_tool_error)?;
        let row = transaction
            .query_opt(
                "SELECT * FROM yichen_resource.resource_stage3_tool_drafts
                 WHERE owner_id = $1 AND draft_id = $2
                 FOR UPDATE",
                &[&next.owner_id, &next.draft_id],
            )
            .map_err(map_postgres_tool_error)?
            .ok_or_else(not_found_tool)?;
        let current = parse_draft_row(&row)?;
        if current.revision != expected_revision
            || current.finalized
            || immutable_draft_binding(&current) != immutable_draft_binding(next)
        {
            return Err(conflict_tool());
        }
        let semantic = json_value(&next.semantic_records)?;
        let verification = json_value(&next.verification_records)?;
        let operations = json_value(&next.applied_operations)?;
        let revision = to_i64(next.revision)?;
        let expected = to_i64(expected_revision)?;
        let updated = to_i64(next.updated_at_unix_ms)?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.resource_stage3_tool_drafts
                 SET revision = $1, finalized = $2, semantic_payload = $3,
                     verification_payload = $4, operation_receipts = $5,
                     final_digest = $6, updated_at_unix_ms = $7
                 WHERE owner_id = $8 AND draft_id = $9 AND revision = $10 AND NOT finalized
                   AND (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint < $11",
                &[
                    &revision,
                    &next.finalized,
                    &semantic,
                    &verification,
                    &operations,
                    &next.final_digest,
                    &updated,
                    &next.owner_id,
                    &next.draft_id,
                    &expected,
                    &to_i64(expires_at_unix_ms)?,
                ],
            )
            .map_err(map_postgres_tool_error)?;
        if changed != 1 {
            return Err(conflict_tool());
        }
        transaction.commit().map_err(map_postgres_tool_error)?;
        Ok(next.clone())
    }

    fn list_tool_artifacts(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        offset: usize,
        limit: usize,
    ) -> Result<Stage3ToolRepositoryPage<ResourceStage3ToolArtifactSummary>, Stage3ToolError> {
        let mut client = self.client().map_err(|_| storage_tool())?;
        let fetch = limit.saturating_add(1);
        let rows = client
            .query(
                "SELECT a.artifact_payload
                 FROM yichen_resource.resource_stage3_artifacts a
                 JOIN yichen_resource.resource_stage3_sessions s ON s.session_id = a.session_id
                 WHERE s.owner_id = $1 AND s.session_id = $2 AND s.generation = $3
                 ORDER BY a.artifact_kind, a.artifact_id
                 OFFSET $4 LIMIT $5",
                &[
                    &context.owner_id,
                    &context.session_id,
                    &to_i64(context.generation)?,
                    &to_i64(offset as u64)?,
                    &to_i64(fetch as u64)?,
                ],
            )
            .map_err(map_postgres_tool_error)?;
        let mut entries = rows
            .into_iter()
            .map(|row| parse_json::<ResourceStage3ArtifactRef>(row.get("artifact_payload")))
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let summaries = entries
            .into_iter()
            .map(|artifact| ResourceStage3ToolArtifactSummary {
                artifact_id: artifact.artifact_id,
                kind: artifact.kind,
                schema_id: artifact.schema_id,
                schema_version: artifact.schema_version,
                content_sha256: artifact.content_sha256,
                byte_length: artifact.byte_length,
                record_count: artifact.record_count,
                source_artifact_id: artifact.source_artifact_id,
            })
            .collect();
        Ok(Stage3ToolRepositoryPage {
            entries: summaries,
            next_offset: has_more.then(|| offset.saturating_add(limit)),
        })
    }

    fn list_tool_nodes(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        offset: usize,
        limit: usize,
    ) -> Result<Stage3ToolRepositoryPage<ResourceStage3ToolNodeSummary>, Stage3ToolError> {
        let mut client = self.client().map_err(|_| storage_tool())?;
        let fetch = limit.saturating_add(1);
        let rows = client
            .query(
                "SELECT n.node_payload, n.text_body
                 FROM yichen_resource.resource_stage3_nodes n
                 JOIN yichen_resource.resource_stage3_sessions s ON s.session_id = n.session_id
                 WHERE s.owner_id = $1 AND s.session_id = $2 AND s.generation = $3
                 ORDER BY n.ordinal, n.node_id
                 OFFSET $4 LIMIT $5",
                &[
                    &context.owner_id,
                    &context.session_id,
                    &to_i64(context.generation)?,
                    &to_i64(offset as u64)?,
                    &to_i64(fetch as u64)?,
                ],
            )
            .map_err(map_postgres_tool_error)?;
        let mut entries = rows
            .into_iter()
            .map(|row| {
                let node =
                    parse_json::<yichen_contracts::ResourceStage3Node>(row.get("node_payload"))?;
                let stored = Stage3StoredNode {
                    node,
                    text: row.get("text_body"),
                };
                let (text, text_truncated) = bounded_tool_text(stored.text, 4_096);
                Ok(ResourceStage3ToolNodeSummary {
                    node_id: stored.node.node_id,
                    parent_node_id: stored.node.parent_node_id,
                    kind: stored.node.kind,
                    ordinal: stored.node.ordinal,
                    title: stored.node.title,
                    source_locator: stored.node.source_locator,
                    body_sha256: stored.node.body_sha256,
                    analysis_revision: stored.node.analysis_revision,
                    retrievable: stored.node.retrievable,
                    text,
                    text_truncated,
                })
            })
            .collect::<Result<Vec<_>, Stage3ToolError>>()?;
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        Ok(Stage3ToolRepositoryPage {
            entries,
            next_offset: has_more.then(|| offset.saturating_add(limit)),
        })
    }

    fn load_tool_candidate(
        &self,
        context: &ResourceStage3ToolTrustedContext,
    ) -> Result<Option<ResourceStage3CandidateManifest>, Stage3ToolError> {
        let mut client = self.client().map_err(|_| storage_tool())?;
        client
            .query_opt(
                "SELECT c.candidate_payload
                 FROM yichen_resource.resource_stage3_candidates c
                 JOIN yichen_resource.resource_stage3_sessions s ON s.session_id = c.session_id
                 WHERE s.owner_id = $1 AND s.session_id = $2 AND s.generation = $3",
                &[
                    &context.owner_id,
                    &context.session_id,
                    &to_i64(context.generation)?,
                ],
            )
            .map_err(map_postgres_tool_error)?
            .map(|row| parse_json(row.get("candidate_payload")))
            .transpose()
    }

    fn load_tool_node_ids(
        &self,
        context: &ResourceStage3ToolTrustedContext,
        node_ids: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>, Stage3ToolError> {
        if node_ids.is_empty() {
            return Ok(BTreeSet::new());
        }
        let values = node_ids.iter().cloned().collect::<Vec<_>>();
        let mut client = self.client().map_err(|_| storage_tool())?;
        let rows = client
            .query(
                "SELECT n.node_id
                 FROM yichen_resource.resource_stage3_nodes n
                 JOIN yichen_resource.resource_stage3_sessions s ON s.session_id = n.session_id
                 WHERE s.owner_id = $1 AND s.session_id = $2 AND s.generation = $3
                   AND n.node_id = ANY($4)",
                &[
                    &context.owner_id,
                    &context.session_id,
                    &to_i64(context.generation)?,
                    &values,
                ],
            )
            .map_err(map_postgres_tool_error)?;
        Ok(rows
            .into_iter()
            .map(|row| row.get::<_, String>("node_id"))
            .collect())
    }

    fn load_bound_ocr_result(
        &self,
        context: &ResourceStage3ToolTrustedContext,
    ) -> Result<ResourceStage3OcrResult, Stage3ToolError> {
        let experiment_id = context
            .bound_ocr_experiment_id
            .as_deref()
            .ok_or_else(|| invalid_tool("resource.stage3.tool.ocr_not_bound"))?;
        let mut client = self.client().map_err(|_| storage_tool())?;
        let row = client
            .query_opt(
                "SELECT result_payload
                 FROM yichen_resource.resource_stage3_ocr_experiments
                 WHERE owner_id = $1 AND resource_id = $2 AND experiment_id = $3
                   AND state = 'completed' AND result_payload IS NOT NULL",
                &[
                    &context.owner_id,
                    &to_i64(context.resource_id)?,
                    &experiment_id,
                ],
            )
            .map_err(map_postgres_tool_error)?
            .ok_or_else(not_found_tool)?;
        parse_json(row.get("result_payload"))
    }
}

fn load_postgres_draft(
    store: &PostgresResourceIdentityStore,
    owner_id: &str,
    draft_id: &str,
) -> Result<ResourceStage3ToolDraft, Stage3ToolError> {
    let mut client = store.client().map_err(|_| storage_tool())?;
    let row = client
        .query_opt(
            "SELECT * FROM yichen_resource.resource_stage3_tool_drafts
             WHERE owner_id = $1 AND draft_id = $2",
            &[&owner_id, &draft_id],
        )
        .map_err(map_postgres_tool_error)?
        .ok_or_else(not_found_tool)?;
    parse_draft_row(&row)
}

fn parse_draft_row(row: &Row) -> Result<ResourceStage3ToolDraft, Stage3ToolError> {
    let mode = parse_enum_text(row.get("mode"))?;
    let draft = ResourceStage3ToolDraft {
        draft_id: row.get("draft_id"),
        owner_id: row.get("owner_id"),
        run_id: row.get("run_id"),
        session_id: row.get("session_id"),
        resource_id: from_i64(row.get("resource_id"))?,
        generation: from_i64(row.get("generation"))?,
        mode,
        parent_draft_id: row.get("parent_draft_id"),
        source_fence_sha256: row.get("source_fence_sha256"),
        tool_package_sha256: row.get("tool_package_sha256"),
        bound_ocr_experiment_id: row.get("bound_ocr_experiment_id"),
        bound_ocr_source_sha256: row.get("bound_ocr_source_sha256"),
        revision: from_i64(row.get("revision"))?,
        finalized: row.get("finalized"),
        semantic_records: parse_json(row.get("semantic_payload"))?,
        verification_records: parse_json(row.get("verification_payload"))?,
        applied_operations: parse_json(row.get("operation_receipts"))?,
        final_digest: row.get("final_digest"),
        expires_at_unix_ms: from_i64(row.get("expires_at_unix_ms"))?,
        created_at_unix_ms: from_i64(row.get("created_at_unix_ms"))?,
        updated_at_unix_ms: from_i64(row.get("updated_at_unix_ms"))?,
    };
    draft.validate().map_err(|_| integrity_tool())?;
    Ok(draft)
}

fn validate_draft_session_for_create(
    draft: &ResourceStage3ToolDraft,
    session: &ResourceStage3Session,
) -> Result<(), Stage3ToolError> {
    session.validate().map_err(|_| integrity_tool())?;
    validate_session_package(session)?;
    let expected_state = match draft.mode {
        ResourceStage3ToolMode::SemanticAuthoring => ResourceStage3SessionState::Analyzing,
        ResourceStage3ToolMode::Verification => ResourceStage3SessionState::Validating,
    };
    if session.owner_id != draft.owner_id
        || session.session_id != draft.session_id
        || session.resource_id != draft.resource_id
        || session.generation != draft.generation
        || session.source.source_fence_sha256 != draft.source_fence_sha256
        || session.tool_package_sha256 != draft.tool_package_sha256
        || session.state != expected_state
    {
        return Err(tool_error(
            Stage3ToolErrorKind::Forbidden,
            "resource.stage3.tool.binding_mismatch",
        ));
    }
    Ok(())
}

fn validate_parent_for_verification(
    draft: &ResourceStage3ToolDraft,
    parent: &ResourceStage3ToolDraft,
) -> Result<(), Stage3ToolError> {
    if draft.mode != ResourceStage3ToolMode::Verification
        || parent.mode != ResourceStage3ToolMode::SemanticAuthoring
        || !parent.finalized
        || parent.final_digest.is_none()
        || parent.owner_id != draft.owner_id
        || parent.session_id != draft.session_id
        || parent.resource_id != draft.resource_id
        || parent.generation != draft.generation
        || parent.source_fence_sha256 != draft.source_fence_sha256
        || parent.tool_package_sha256 != draft.tool_package_sha256
    {
        return Err(tool_error(
            Stage3ToolErrorKind::Forbidden,
            "resource.stage3.tool.parent_invalid",
        ));
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
struct ImmutableDraftBinding<'a> {
    draft_id: &'a str,
    owner_id: &'a str,
    run_id: &'a str,
    session_id: &'a str,
    resource_id: u64,
    generation: u64,
    mode: ResourceStage3ToolMode,
    parent_draft_id: &'a Option<String>,
    source_fence_sha256: &'a str,
    tool_package_sha256: &'a str,
    bound_ocr_experiment_id: &'a Option<String>,
    bound_ocr_source_sha256: &'a Option<String>,
    expires_at_unix_ms: u64,
    created_at_unix_ms: u64,
}

fn immutable_draft_binding(draft: &ResourceStage3ToolDraft) -> ImmutableDraftBinding<'_> {
    ImmutableDraftBinding {
        draft_id: &draft.draft_id,
        owner_id: &draft.owner_id,
        run_id: &draft.run_id,
        session_id: &draft.session_id,
        resource_id: draft.resource_id,
        generation: draft.generation,
        mode: draft.mode,
        parent_draft_id: &draft.parent_draft_id,
        source_fence_sha256: &draft.source_fence_sha256,
        tool_package_sha256: &draft.tool_package_sha256,
        bound_ocr_experiment_id: &draft.bound_ocr_experiment_id,
        bound_ocr_source_sha256: &draft.bound_ocr_source_sha256,
        expires_at_unix_ms: draft.expires_at_unix_ms,
        created_at_unix_ms: draft.created_at_unix_ms,
    }
}

fn json_value(value: &impl Serialize) -> Result<Value, Stage3ToolError> {
    serde_json::to_value(value).map_err(|_| integrity_tool())
}

fn parse_json<T: DeserializeOwned>(value: Value) -> Result<T, Stage3ToolError> {
    serde_json::from_value(value).map_err(|_| integrity_tool())
}

fn enum_text(value: impl Serialize) -> Result<String, Stage3ToolError> {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(integrity_tool)
}

fn parse_enum_text<T: DeserializeOwned>(value: String) -> Result<T, Stage3ToolError> {
    serde_json::from_value(Value::String(value)).map_err(|_| integrity_tool())
}

fn to_i64(value: u64) -> Result<i64, Stage3ToolError> {
    i64::try_from(value).map_err(|_| invalid_tool("resource.stage3.tool.integer_out_of_range"))
}

fn from_i64(value: i64) -> Result<u64, Stage3ToolError> {
    u64::try_from(value).map_err(|_| integrity_tool())
}

fn map_postgres_tool_error(error: postgres::Error) -> Stage3ToolError {
    if error.code().is_some_and(|code| code.code() == "23505") {
        conflict_tool()
    } else if error.code().is_some_and(|code| code.code() == "23503") {
        tool_error(
            Stage3ToolErrorKind::NotFound,
            "resource.stage3.tool.binding_not_found",
        )
    } else {
        storage_tool()
    }
}

fn map_stage3_storage_tool_error(
    error: crate::stage3_storage::Stage3StorageError,
) -> Stage3ToolError {
    match error.kind() {
        Stage3StorageErrorKind::InvalidInput => {
            invalid_tool("resource.stage3.tool.storage_input_invalid")
        }
        Stage3StorageErrorKind::NotFound => not_found_tool(),
        Stage3StorageErrorKind::RevisionConflict => conflict_tool(),
        Stage3StorageErrorKind::StorageUnavailable => storage_tool(),
        Stage3StorageErrorKind::StorageIntegrity => integrity_tool(),
    }
}

fn not_found_tool() -> Stage3ToolError {
    tool_error(
        Stage3ToolErrorKind::NotFound,
        "resource.stage3.tool.binding_not_found",
    )
}

fn storage_tool() -> Stage3ToolError {
    tool_error(
        Stage3ToolErrorKind::Storage,
        "resource.stage3.tool.storage_unavailable",
    )
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use yichen_contracts::{
        ResourceBoundaryKind, ResourceStage3ContentScope, ResourceStage3Node,
        ResourceStage3NodeKind, ResourceStage3PipelineBinding, ResourceStage3SemanticRecordKind,
        ResourceStage3SourceEncoding, ResourceStage3SourceLocator, ResourceStage3SourceRef,
        ResourceStage3VerificationVerdict,
    };

    use super::*;

    #[derive(Clone)]
    struct FakeRepository {
        state: Arc<Mutex<FakeState>>,
    }

    struct FakeState {
        session: ResourceStage3Session,
        drafts: BTreeMap<String, ResourceStage3ToolDraft>,
        nodes: Vec<Stage3StoredNode>,
        artifacts: Vec<ResourceStage3ArtifactRef>,
        candidate: Option<ResourceStage3CandidateManifest>,
        ocr: Option<ResourceStage3OcrResult>,
        force_cas_conflict_once: bool,
    }

    impl Stage3ToolRepository for FakeRepository {
        fn create_tool_draft(
            &self,
            draft: &ResourceStage3ToolDraft,
            _now_unix_ms: u64,
        ) -> Result<ResourceStage3ToolDraft, Stage3ToolError> {
            let mut state = self.state.lock().expect("state");
            validate_draft_session_for_create(draft, &state.session)?;
            if let Some(parent_id) = &draft.parent_draft_id {
                let parent = state.drafts.get(parent_id).ok_or_else(not_found_tool)?;
                validate_parent_for_verification(draft, parent)?;
            }
            if state.drafts.values().any(|current| {
                !current.finalized
                    && current.owner_id == draft.owner_id
                    && current.session_id == draft.session_id
                    && current.generation == draft.generation
                    && current.mode == draft.mode
            }) {
                return Err(conflict_tool());
            }
            state.drafts.insert(draft.draft_id.clone(), draft.clone());
            Ok(draft.clone())
        }

        fn load_tool_binding(
            &self,
            owner_id: &str,
            draft_id: &str,
        ) -> Result<Stage3ToolBindingSnapshot, Stage3ToolError> {
            let state = self.state.lock().expect("state");
            let draft = state
                .drafts
                .get(draft_id)
                .filter(|draft| draft.owner_id == owner_id)
                .cloned()
                .ok_or_else(not_found_tool)?;
            let parent_authoring = draft
                .parent_draft_id
                .as_ref()
                .map(|parent| state.drafts.get(parent).cloned().ok_or_else(not_found_tool))
                .transpose()?;
            Ok(Stage3ToolBindingSnapshot {
                session: state.session.clone(),
                draft,
                parent_authoring,
            })
        }

        fn compare_and_swap_tool_draft(
            &self,
            expected_revision: u64,
            next: &ResourceStage3ToolDraft,
            _expires_at_unix_ms: u64,
        ) -> Result<ResourceStage3ToolDraft, Stage3ToolError> {
            let mut state = self.state.lock().expect("state");
            if state.force_cas_conflict_once {
                state.force_cas_conflict_once = false;
                return Err(conflict_tool());
            }
            let current = state
                .drafts
                .get(&next.draft_id)
                .ok_or_else(not_found_tool)?;
            if current.revision != expected_revision || current.finalized {
                return Err(conflict_tool());
            }
            state.drafts.insert(next.draft_id.clone(), next.clone());
            Ok(next.clone())
        }

        fn list_tool_artifacts(
            &self,
            _context: &ResourceStage3ToolTrustedContext,
            offset: usize,
            limit: usize,
        ) -> Result<Stage3ToolRepositoryPage<ResourceStage3ToolArtifactSummary>, Stage3ToolError>
        {
            let state = self.state.lock().expect("state");
            let values = state
                .artifacts
                .iter()
                .map(|artifact| ResourceStage3ToolArtifactSummary {
                    artifact_id: artifact.artifact_id.clone(),
                    kind: artifact.kind,
                    schema_id: artifact.schema_id.clone(),
                    schema_version: artifact.schema_version,
                    content_sha256: artifact.content_sha256.clone(),
                    byte_length: artifact.byte_length,
                    record_count: artifact.record_count,
                    source_artifact_id: artifact.source_artifact_id.clone(),
                })
                .collect::<Vec<_>>();
            Ok(fake_page(&values, offset, limit))
        }

        fn list_tool_nodes(
            &self,
            _context: &ResourceStage3ToolTrustedContext,
            offset: usize,
            limit: usize,
        ) -> Result<Stage3ToolRepositoryPage<ResourceStage3ToolNodeSummary>, Stage3ToolError>
        {
            let state = self.state.lock().expect("state");
            let values = state
                .nodes
                .iter()
                .map(|stored| {
                    let (text, text_truncated) = bounded_tool_text(stored.text.clone(), 4_096);
                    ResourceStage3ToolNodeSummary {
                        node_id: stored.node.node_id.clone(),
                        parent_node_id: stored.node.parent_node_id.clone(),
                        kind: stored.node.kind,
                        ordinal: stored.node.ordinal,
                        title: stored.node.title.clone(),
                        source_locator: stored.node.source_locator.clone(),
                        body_sha256: stored.node.body_sha256.clone(),
                        analysis_revision: stored.node.analysis_revision,
                        retrievable: stored.node.retrievable,
                        text,
                        text_truncated,
                    }
                })
                .collect::<Vec<_>>();
            Ok(fake_page(&values, offset, limit))
        }

        fn load_tool_candidate(
            &self,
            _context: &ResourceStage3ToolTrustedContext,
        ) -> Result<Option<ResourceStage3CandidateManifest>, Stage3ToolError> {
            Ok(self.state.lock().expect("state").candidate.clone())
        }

        fn load_tool_node_ids(
            &self,
            _context: &ResourceStage3ToolTrustedContext,
            node_ids: &BTreeSet<String>,
        ) -> Result<BTreeSet<String>, Stage3ToolError> {
            let state = self.state.lock().expect("state");
            Ok(state
                .nodes
                .iter()
                .map(|stored| stored.node.node_id.clone())
                .filter(|node_id| node_ids.contains(node_id))
                .collect())
        }

        fn load_bound_ocr_result(
            &self,
            _context: &ResourceStage3ToolTrustedContext,
        ) -> Result<ResourceStage3OcrResult, Stage3ToolError> {
            self.state
                .lock()
                .expect("state")
                .ocr
                .clone()
                .ok_or_else(not_found_tool)
        }
    }

    fn fake_page<T: Clone>(
        values: &[T],
        offset: usize,
        limit: usize,
    ) -> Stage3ToolRepositoryPage<T> {
        let end = offset.saturating_add(limit).min(values.len());
        Stage3ToolRepositoryPage {
            entries: values.get(offset..end).unwrap_or_default().to_vec(),
            next_offset: (end < values.len()).then_some(end),
        }
    }

    fn session(state: ResourceStage3SessionState) -> ResourceStage3Session {
        let mut source = ResourceStage3SourceRef {
            owner_id: "owner-1".to_owned(),
            workspace_id: None,
            entry_id: "entry-1".to_owned(),
            resource_id: 1,
            subject: yichen_contracts::ResourceStage3Subject::Resource,
            credential_revision: 1,
            boundary_kind: ResourceBoundaryKind::SingleFile,
            primary_entry_ref: "book.txt".to_owned(),
            controlled_file_reference_id: "controlled-1".to_owned(),
            content_scope: ResourceStage3ContentScope::WholeFile,
            byte_length: 5,
            modified_at_unix_ms: 1,
            content_sha256: "a".repeat(64),
            encoding: ResourceStage3SourceEncoding::Utf8,
            decoder_version: "stage3-text-decoder-v1".to_owned(),
            source_fence_sha256: String::new(),
        };
        source.source_fence_sha256 = source.canonical_fence_sha256().expect("fence");
        ResourceStage3Session {
            session_id: "session-1".to_owned(),
            owner_id: "owner-1".to_owned(),
            workspace_id: None,
            resource_id: 1,
            generation: 1,
            source,
            parser_binding: None,
            read_pipeline: ResourceStage3PipelineBinding {
                pipeline_id: "stage3.read.direct_text".to_owned(),
                pipeline_version: 1,
                pipeline_sha256: "b".repeat(64),
            },
            rag_pipeline: Some(ResourceStage3PipelineBinding {
                pipeline_id: "stage3.rag.deterministic_baseline".to_owned(),
                pipeline_version: 1,
                pipeline_sha256: "c".repeat(64),
            }),
            prompt_bundle_sha256: "d".repeat(64),
            tool_package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
            tool_package_version: RESOURCE_STAGE3_TOOL_PACKAGE_VERSION.to_string(),
            tool_package_sha256: RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned(),
            state,
            operation_ordinal: 6,
            revision: 7,
            last_error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 7,
        }
    }

    fn node(id: &str) -> Stage3StoredNode {
        Stage3StoredNode {
            node: ResourceStage3Node {
                node_id: id.to_owned(),
                session_id: "session-1".to_owned(),
                parent_node_id: None,
                kind: ResourceStage3NodeKind::Segment,
                ordinal: 1,
                title: None,
                source_locator: ResourceStage3SourceLocator {
                    normalized_start_byte: 0,
                    normalized_end_byte: 5,
                    start_line: 1,
                    end_line: 1,
                    original_start_byte: Some(0),
                    original_end_byte: Some(5),
                },
                body_artifact_id: "artifact-1".to_owned(),
                body_sha256: "e".repeat(64),
                analysis_revision: None,
                retrievable: true,
            },
            text: Some("facts".to_owned()),
        }
    }

    fn repository(state: ResourceStage3SessionState) -> FakeRepository {
        FakeRepository {
            state: Arc::new(Mutex::new(FakeState {
                session: session(state),
                drafts: BTreeMap::new(),
                nodes: vec![node("node-1")],
                artifacts: Vec::new(),
                candidate: None,
                ocr: None,
                force_cas_conflict_once: false,
            })),
        }
    }

    fn context(
        session: &ResourceStage3Session,
        mode: ResourceStage3ToolMode,
        draft_id: &str,
    ) -> ResourceStage3ToolTrustedContext {
        prepare_stage3_tool_trusted_context(
            session,
            PrepareStage3ToolContextRequest {
                run_id: format!("run-{draft_id}"),
                draft_id: draft_id.to_owned(),
                mode,
                bound_ocr_experiment_id: None,
                bound_ocr_source_sha256: None,
                expires_at_unix_ms: 1_000,
            },
        )
        .expect("context")
    }

    fn create_authoring(
        repository: &FakeRepository,
    ) -> (
        Stage3ToolService<FakeRepository>,
        ResourceStage3ToolTrustedContext,
    ) {
        let service = Stage3ToolService::new(repository.clone());
        let current = repository.state.lock().expect("state").session.clone();
        let context = context(
            &current,
            ResourceStage3ToolMode::SemanticAuthoring,
            "draft-authoring",
        );
        service
            .create_draft(&CreateStage3ToolDraftCommand {
                context: context.clone(),
                parent_draft_id: None,
                now_unix_ms: 10,
            })
            .expect("draft");
        (service, context)
    }

    fn semantic_write(base_revision: u64, operation_id: &str) -> ResourceStage3ToolWriteRequest {
        ResourceStage3ToolWriteRequest {
            operation_id: operation_id.to_owned(),
            base_revision,
            action: ResourceStage3ToolWriteAction::UpsertSemanticRecords {
                records: vec![ResourceStage3SemanticRecord {
                    record_id: "semantic-1".to_owned(),
                    node_id: "node-1".to_owned(),
                    record_kind: ResourceStage3SemanticRecordKind::Claim,
                    statement: "A fact grounded in node one".to_owned(),
                    evidence_node_ids: vec!["node-1".to_owned()],
                }],
            },
        }
    }

    #[test]
    fn package_ref_and_session_context_use_real_manifest_digest() {
        let session = session(ResourceStage3SessionState::Analyzing);
        let reference = stage3_tool_package_ref();
        assert_eq!(session.tool_package_sha256, reference.package_digest);
        assert_eq!(
            reference.package_version,
            RESOURCE_STAGE3_TOOL_PACKAGE_VERSION
        );
        assert_eq!(
            stage3_tool_package_ref_for_frozen_session(&session).expect("current binding"),
            reference
        );

        let mut legacy = session.clone();
        legacy.tool_package_version =
            yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION.to_string();
        legacy.tool_package_sha256 =
            yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST.to_owned();
        assert!(validate_session_package(&legacy).is_ok());
        let legacy_context = prepare_stage3_tool_trusted_context(
            &legacy,
            PrepareStage3ToolContextRequest {
                run_id: "run-legacy".to_owned(),
                draft_id: "draft-legacy".to_owned(),
                mode: ResourceStage3ToolMode::SemanticAuthoring,
                bound_ocr_experiment_id: None,
                bound_ocr_source_sha256: None,
                expires_at_unix_ms: 100,
            },
        )
        .expect("legacy frozen session remains resumable");
        assert_eq!(
            legacy_context.tool_package_sha256,
            yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST
        );
        assert_eq!(
            stage3_tool_package_ref_for_frozen_session(&legacy)
                .expect("legacy frozen package reference"),
            LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
                package_version: yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION,
                package_digest: yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST
                    .to_owned(),
            }
        );

        let mut placeholder = session.clone();
        placeholder.tool_package_sha256 = "f".repeat(64);
        assert!(stage3_tool_package_ref_for_frozen_session(&placeholder).is_err());
        assert!(
            prepare_stage3_tool_trusted_context(
                &placeholder,
                PrepareStage3ToolContextRequest {
                    run_id: "run-1".to_owned(),
                    draft_id: "draft-1".to_owned(),
                    mode: ResourceStage3ToolMode::SemanticAuthoring,
                    bound_ocr_experiment_id: None,
                    bound_ocr_source_sha256: None,
                    expires_at_unix_ms: 100,
                },
            )
            .is_err()
        );
    }

    #[test]
    fn finalized_v1_and_v2_bindings_are_durable_without_workbench_run_state() {
        for (package_version, package_digest) in [
            (
                RESOURCE_STAGE3_TOOL_PACKAGE_VERSION,
                RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST,
            ),
            (
                yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION,
                yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST,
            ),
        ] {
            let repository = repository(ResourceStage3SessionState::Analyzing);
            {
                let mut state = repository.state.lock().expect("state");
                state.session.tool_package_version = package_version.to_string();
                state.session.tool_package_sha256 = package_digest.to_owned();
            }
            let service = Stage3ToolService::new(repository.clone());
            let frozen = repository.state.lock().expect("state").session.clone();
            let context = context(
                &frozen,
                ResourceStage3ToolMode::SemanticAuthoring,
                "draft-durable",
            );
            service
                .create_draft(&CreateStage3ToolDraftCommand {
                    context: context.clone(),
                    parent_draft_id: None,
                    now_unix_ms: 10,
                })
                .expect("create frozen draft");
            service
                .write(&context, &semantic_write(1, "durable-record"), 20)
                .expect("write durable record");
            service
                .write(
                    &context,
                    &ResourceStage3ToolWriteRequest {
                        operation_id: "durable-finalize".to_owned(),
                        base_revision: 2,
                        action: ResourceStage3ToolWriteAction::Finalize,
                    },
                    21,
                )
                .expect("finalize durable draft");

            // No Workbench run snapshot is represented in this repository.
            // Recovery is proven exclusively from the frozen session, the
            // host-owned draft, and its recomputed final digest.
            let recovered = service
                .require_finalized_tool_draft_for_recovery(
                    &RequireFinalizedStage3ToolDraftRequest {
                        owner_id: frozen.owner_id.clone(),
                        draft_id: context.draft_id.clone(),
                        session_id: frozen.session_id.clone(),
                        resource_id: frozen.resource_id,
                        generation: frozen.generation,
                        mode: ResourceStage3ToolMode::SemanticAuthoring,
                        source_fence_sha256: frozen.source.source_fence_sha256.clone(),
                        tool_package_sha256: package_digest.to_owned(),
                        expected_parent_draft_id: None,
                    },
                )
                .expect("durable finalized truth survives missing run state");
            assert!(recovered.draft.finalized);
            assert!(recovered.draft.final_digest.is_some());
            assert_eq!(recovered.draft.tool_package_sha256, package_digest);
            assert_eq!(
                recovered.session.tool_package_version,
                package_version.to_string()
            );
        }
    }

    #[test]
    fn write_is_exactly_replay_safe_and_drift_conflicts() {
        let repository = repository(ResourceStage3SessionState::Analyzing);
        let (service, context) = create_authoring(&repository);
        let request = semantic_write(1, "operation-1");
        let first = service.write(&context, &request, 20).expect("write");
        let replay = service.write(&context, &request, 21).expect("replay");
        assert_eq!(first, replay);
        let mut drift = request;
        if let ResourceStage3ToolWriteAction::UpsertSemanticRecords { records } = &mut drift.action
        {
            records[0].statement = "drift".to_owned();
        }
        assert_eq!(
            service
                .write(&context, &drift, 22)
                .expect_err("drift")
                .kind(),
            Stage3ToolErrorKind::Conflict
        );
    }

    #[test]
    fn stale_cas_does_not_overwrite_and_unknown_evidence_is_forbidden() {
        let repository = repository(ResourceStage3SessionState::Analyzing);
        let (service, context) = create_authoring(&repository);
        let mut request = semantic_write(1, "operation-1");
        if let ResourceStage3ToolWriteAction::UpsertSemanticRecords { records } =
            &mut request.action
        {
            records[0].evidence_node_ids = vec!["node-outside".to_owned()];
        }
        assert_eq!(
            service
                .write(&context, &request, 20)
                .expect_err("unknown evidence")
                .kind(),
            Stage3ToolErrorKind::Forbidden
        );
        repository
            .state
            .lock()
            .expect("state")
            .force_cas_conflict_once = true;
        assert_eq!(
            service
                .write(&context, &semantic_write(1, "operation-2"), 21)
                .expect_err("cas conflict")
                .kind(),
            Stage3ToolErrorKind::Conflict
        );
    }

    #[test]
    fn model_write_is_business_only_and_host_retries_one_cas_conflict() {
        let repository = repository(ResourceStage3SessionState::Analyzing);
        let (_service, context) = create_authoring(&repository);
        repository
            .state
            .lock()
            .expect("state")
            .force_cas_conflict_once = true;
        let handler = Stage3ToolHostHandler::new(repository.clone());
        let action = semantic_write(99, "ignored-model-operation").action;
        let arguments = serde_json::to_value(action).expect("business arguments");
        let result = handler
            .handle(
                RESOURCE_STAGE3_WRITE_HANDLER_REF,
                arguments.clone(),
                &context,
                20,
            )
            .expect("host retries once");
        let replay = handler
            .handle(RESOURCE_STAGE3_WRITE_HANDLER_REF, arguments, &context, 21)
            .expect("same host invocation is replay-safe");
        assert_eq!(replay, result);
        assert_eq!(result["accepted"], true);
        assert_eq!(result["disposition"], "applied");
        assert_eq!(result["accepted_record_count"], 1);
        assert_eq!(result["finalized"], false);
        let encoded = result.to_string();
        for forbidden in ["revision", "operation", "receipt", "sha256", "digest"] {
            assert!(
                !encoded.contains(forbidden),
                "model result leaked {forbidden}"
            );
        }

        let state = repository.state.lock().expect("state");
        let stored = state.drafts.get(&context.draft_id).expect("draft");
        assert_eq!(stored.revision, 2);
        assert_eq!(stored.applied_operations.len(), 1);
        assert!(
            stored.applied_operations[0]
                .operation_id
                .starts_with("host-")
        );
        assert_eq!(stored.applied_operations[0].request_sha256.len(), 64);
        drop(state);

        assert_eq!(
            handler
                .handle(
                    RESOURCE_STAGE3_WRITE_HANDLER_REF,
                    serde_json::json!({
                        "kind": "finalize",
                        "base_revision": 2,
                    }),
                    &context,
                    21,
                )
                .expect_err("model cannot submit host fields")
                .kind(),
            Stage3ToolErrorKind::InvalidInput
        );
    }

    #[test]
    fn finalize_fences_the_lane_and_verification_requires_full_parent_coverage() {
        let repository = repository(ResourceStage3SessionState::Analyzing);
        let (service, authoring_context) = create_authoring(&repository);
        service
            .write(&authoring_context, &semantic_write(1, "author-1"), 20)
            .expect("semantic");
        let finalized = service
            .write(
                &authoring_context,
                &ResourceStage3ToolWriteRequest {
                    operation_id: "author-finalize".to_owned(),
                    base_revision: 2,
                    action: ResourceStage3ToolWriteAction::Finalize,
                },
                21,
            )
            .expect("finalize");
        assert!(finalized.finalized);
        let finalized_authoring = service
            .require_finalized_tool_draft(
                &authoring_context,
                ResourceStage3ToolMode::SemanticAuthoring,
                None,
                21,
            )
            .expect("runner loads the finalized authoring revision");
        assert_eq!(finalized_authoring.draft.revision, 3);
        assert_eq!(
            service
                .write(
                    &authoring_context,
                    &semantic_write(3, "author-after-finalize"),
                    22,
                )
                .expect_err("closed")
                .kind(),
            Stage3ToolErrorKind::InvalidState
        );

        {
            let mut state = repository.state.lock().expect("state");
            state.session.state = ResourceStage3SessionState::Validating;
            state.session.revision += 1;
            state.session.operation_ordinal += 1;
            state.session.updated_at_unix_ms += 1;
        }
        let validating = repository.state.lock().expect("state").session.clone();
        let recovered_authoring_context = prepare_finalized_stage3_tool_context(
            &validating,
            PrepareStage3ToolContextRequest {
                run_id: "run-draft-authoring".to_owned(),
                draft_id: "draft-authoring".to_owned(),
                mode: ResourceStage3ToolMode::SemanticAuthoring,
                bound_ocr_experiment_id: None,
                bound_ocr_source_sha256: None,
                expires_at_unix_ms: 1_000,
            },
        )
        .expect("rebuild finalized authoring context from validating session");
        assert_eq!(
            service
                .require_finalized_tool_draft(
                    &recovered_authoring_context,
                    ResourceStage3ToolMode::SemanticAuthoring,
                    None,
                    30,
                )
                .expect("finalized authoring remains readable")
                .draft
                .revision,
            3
        );
        assert_eq!(
            service
                .require_finalized_tool_draft_for_recovery(
                    &RequireFinalizedStage3ToolDraftRequest {
                        owner_id: validating.owner_id.clone(),
                        draft_id: "draft-authoring".to_owned(),
                        session_id: validating.session_id.clone(),
                        resource_id: validating.resource_id,
                        generation: validating.generation,
                        mode: ResourceStage3ToolMode::SemanticAuthoring,
                        source_fence_sha256: validating.source.source_fence_sha256.clone(),
                        tool_package_sha256: validating.tool_package_sha256.clone(),
                        expected_parent_draft_id: None,
                    },
                )
                .expect("recovery loader returns durable finalized revision")
                .draft
                .revision,
            3
        );
        let verification_context = context(
            &validating,
            ResourceStage3ToolMode::Verification,
            "draft-verification",
        );
        service
            .create_draft(&CreateStage3ToolDraftCommand {
                context: verification_context.clone(),
                parent_draft_id: Some("draft-authoring".to_owned()),
                now_unix_ms: 30,
            })
            .expect("verification draft");
        assert_eq!(
            service
                .write(
                    &verification_context,
                    &ResourceStage3ToolWriteRequest {
                        operation_id: "verify-finalize-empty".to_owned(),
                        base_revision: 1,
                        action: ResourceStage3ToolWriteAction::Finalize,
                    },
                    31,
                )
                .expect_err("coverage")
                .kind(),
            Stage3ToolErrorKind::InvalidState
        );
        service
            .write(
                &verification_context,
                &ResourceStage3ToolWriteRequest {
                    operation_id: "verify-1".to_owned(),
                    base_revision: 1,
                    action: ResourceStage3ToolWriteAction::UpsertVerificationRecords {
                        records: vec![ResourceStage3VerificationRecord {
                            verification_id: "verification-1".to_owned(),
                            semantic_record_id: "semantic-1".to_owned(),
                            verdict: ResourceStage3VerificationVerdict::Supported,
                            note: "supported by node one".to_owned(),
                            evidence_node_ids: vec!["node-1".to_owned()],
                        }],
                    },
                },
                32,
            )
            .expect("verification");
        assert!(
            service
                .write(
                    &verification_context,
                    &ResourceStage3ToolWriteRequest {
                        operation_id: "verify-finalize".to_owned(),
                        base_revision: 2,
                        action: ResourceStage3ToolWriteAction::Finalize,
                    },
                    33,
                )
                .expect("verification finalize")
                .finalized
        );
        let finalized_verification = service
            .require_finalized_tool_draft(
                &verification_context,
                ResourceStage3ToolMode::Verification,
                Some("draft-authoring"),
                33,
            )
            .expect("runner loads the finalized verification revision and parent");
        assert_eq!(finalized_verification.draft.revision, 3);
        assert_eq!(
            finalized_verification
                .parent_authoring
                .as_ref()
                .map(|draft| draft.draft_id.as_str()),
            Some("draft-authoring")
        );
        assert_eq!(
            service
                .require_finalized_tool_draft(
                    &verification_context,
                    ResourceStage3ToolMode::Verification,
                    Some("forged-parent"),
                    33,
                )
                .expect_err("parent drift")
                .kind(),
            Stage3ToolErrorKind::InvalidState
        );
    }

    #[test]
    fn host_handler_rejects_authority_in_model_arguments_and_unknown_handler() {
        let repository = repository(ResourceStage3SessionState::Analyzing);
        let (_service, context) = create_authoring(&repository);
        let handler = Stage3ToolHostHandler::new(repository);
        let arguments = serde_json::json!({
            "base_revision": 1,
            "action": {"kind": "read_context"},
            "owner_id": "attacker"
        });
        assert_eq!(
            handler
                .handle(RESOURCE_STAGE3_READ_HANDLER_REF, arguments, &context, 20)
                .expect_err("unknown field")
                .kind(),
            Stage3ToolErrorKind::InvalidInput
        );
        assert_eq!(
            handler
                .handle("resource.stage3.arbitrary_sql", Value::Null, &context, 20)
                .expect_err("handler")
                .kind(),
            Stage3ToolErrorKind::Forbidden
        );

        let mut mismatched = context.clone();
        mismatched.run_id = "run-attacker".to_owned();
        let host_request = SidecarHostRequest {
            protocol_version: 1,
            parent_request_id: "parent-1".to_owned(),
            gateway_request_id: "gateway-1".to_owned(),
            operation: LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION.to_owned(),
            payload: serde_json::json!({
                "handler_ref": RESOURCE_STAGE3_READ_HANDLER_REF,
                "arguments": {"kind": "read_context"},
                "protected_context": mismatched,
                "execution_authority": {
                    "authority_id": "tool-authority-1",
                    "expires_at_unix_ms": 900,
                },
            }),
        };
        assert_eq!(
            handler
                .dispatch_sidecar_request(&host_request, Some(&context), 20)
                .expect_err("registered context must win")
                .kind(),
            Stage3ToolErrorKind::Forbidden
        );

        let expired_request = SidecarHostRequest {
            payload: serde_json::json!({
                "handler_ref": RESOURCE_STAGE3_READ_HANDLER_REF,
                "arguments": {"kind": "read_context"},
                "protected_context": context.clone(),
                "execution_authority": {
                    "authority_id": "tool-authority-expired",
                    "expires_at_unix_ms": 20,
                },
            }),
            ..host_request
        };
        assert_eq!(
            handler
                .dispatch_sidecar_request(&expired_request, Some(&context), 20)
                .expect_err("expired authority must not reach the repository")
                .kind(),
            Stage3ToolErrorKind::InvalidInput
        );
    }

    #[test]
    fn model_boundary_returns_business_views_and_keeps_security_failures_terminal() {
        let repository = repository(ResourceStage3SessionState::Analyzing);
        let (service, context) = create_authoring(&repository);
        let handler = Stage3ToolHostHandler::new(repository);
        let valid = handler
            .handle(
                RESOURCE_STAGE3_READ_HANDLER_REF,
                serde_json::json!({"kind": "read_context"}),
                &context,
                20,
            )
            .expect("valid read");
        assert!(valid.get("revision").is_none());
        assert_eq!(valid["finalized"], false);
        assert_eq!(valid["entries"][0]["value"]["mode"], "semantic_authoring");
        let encoded = valid.to_string();
        for forbidden in [
            "revision",
            "sha256",
            "digest",
            "run_id",
            "draft_id",
            "session_id",
        ] {
            assert!(
                !encoded.contains(forbidden),
                "model view leaked {forbidden}"
            );
        }
        assert!(valid.get("accepted").is_none());
        assert!(valid.get("disposition").is_none());

        let invalid_arguments = handler
            .handle(
                RESOURCE_STAGE3_READ_HANDLER_REF,
                serde_json::json!({"kind": "read_context", "owner_id": "attacker"}),
                &context,
                20,
            )
            .expect_err("authority fields are not model arguments");
        let correction = stage3_tool_model_correction_result(&invalid_arguments)
            .expect("schema errors are model-correctable");
        assert_eq!(correction["accepted"], false);
        assert_eq!(correction["disposition"], "validation_failed");
        assert_eq!(correction["issues"][0]["path"], "$");

        for terminal in [
            tool_error(
                Stage3ToolErrorKind::Forbidden,
                "resource.stage3.tool.protected_context_mismatch",
            ),
            tool_error(
                Stage3ToolErrorKind::InvalidInput,
                "resource.stage3.tool.execution_authority_expired",
            ),
            storage_tool(),
            integrity_tool(),
            conflict_tool(),
        ] {
            assert!(
                stage3_tool_model_correction_result(&terminal).is_none(),
                "terminal host error was incorrectly exposed as a model correction: {}",
                terminal.code()
            );
        }

        let mut invalid_context = context.clone();
        invalid_context.owner_id.clear();
        let context_error = service
            .read(
                &invalid_context,
                &ResourceStage3ToolReadRequest {
                    base_revision: 1,
                    action: ResourceStage3ToolReadAction::ReadContext,
                },
                20,
            )
            .expect_err("host context");
        assert_eq!(context_error.code(), "resource.stage3.tool.context_invalid");
        assert!(stage3_tool_model_correction_result(&context_error).is_none());
    }

    #[test]
    fn model_correction_reports_business_repairs_but_hides_host_concurrency() {
        let repository = repository(ResourceStage3SessionState::Analyzing);
        let (service, context) = create_authoring(&repository);

        let cursor_error = service
            .read(
                &context,
                &ResourceStage3ToolReadRequest {
                    base_revision: 1,
                    action: ResourceStage3ToolReadAction::ReadNodePage {
                        cursor: Some("not-a-cursor".to_owned()),
                        page_size: 1,
                    },
                },
                20,
            )
            .expect_err("cursor");
        let cursor = stage3_tool_model_correction_result(&cursor_error).expect("cursor correction");
        assert_eq!(cursor["disposition"], "validation_failed");
        assert_eq!(cursor["issues"][0]["path"], "$.cursor");

        let revision_error = service
            .read(
                &context,
                &ResourceStage3ToolReadRequest {
                    base_revision: 9,
                    action: ResourceStage3ToolReadAction::ReadContext,
                },
                20,
            )
            .expect_err("revision");
        assert!(stage3_tool_model_correction_result(&revision_error).is_none());

        let applied = service
            .write(&context, &semantic_write(1, "operation-1"), 21)
            .expect("first operation");
        assert_eq!(applied.resulting_revision, 2);
        let mut reused = semantic_write(2, "operation-1");
        let ResourceStage3ToolWriteAction::UpsertSemanticRecords { records } = &mut reused.action
        else {
            panic!("semantic write fixture")
        };
        records[0].statement = "Different arguments under the same operation ID".to_owned();
        let operation_error = service
            .write(&context, &reused, 22)
            .expect_err("operation ID collision");
        assert!(stage3_tool_model_correction_result(&operation_error).is_none());
    }

    #[test]
    fn model_correction_classifies_business_constraints_without_hiding_host_failures() {
        let cases = [
            (
                invalid_tool("resource.stage3.tool.record_limit_reached"),
                "$.records",
            ),
            (
                invalid_tool("resource.stage3.tool.payload_too_large"),
                "$.records",
            ),
            (
                tool_error(
                    Stage3ToolErrorKind::Forbidden,
                    "resource.stage3.tool.evidence_outside_session",
                ),
                "$.records[*].evidence_node_ids",
            ),
            (
                tool_error(
                    Stage3ToolErrorKind::Forbidden,
                    "resource.stage3.tool.semantic_record_outside_parent",
                ),
                "$.records[*].semantic_record_id",
            ),
            (
                tool_error(
                    Stage3ToolErrorKind::InvalidState,
                    "resource.stage3.tool.semantic_records_required",
                ),
                "$.kind",
            ),
            (
                tool_error(
                    Stage3ToolErrorKind::InvalidState,
                    "resource.stage3.tool.verification_coverage_incomplete",
                ),
                "$.kind",
            ),
        ];
        for (error, path) in cases {
            let correction = stage3_tool_model_correction_result(&error)
                .expect("business constraint should be model-correctable");
            assert_eq!(correction["accepted"], false);
            assert_eq!(correction["disposition"], "validation_failed");
            assert_eq!(correction["issues"][0]["path"], path);
        }
    }

    #[test]
    fn expired_or_source_drifted_context_is_rejected_before_read() {
        let repository = repository(ResourceStage3SessionState::Analyzing);
        let (service, mut context) = create_authoring(&repository);
        assert_eq!(
            service
                .read(
                    &context,
                    &ResourceStage3ToolReadRequest {
                        base_revision: 1,
                        action: ResourceStage3ToolReadAction::ReadFrozenSession,
                    },
                    1_000,
                )
                .expect_err("expired")
                .kind(),
            Stage3ToolErrorKind::Expired
        );
        context.source_fence_sha256 = "f".repeat(64);
        assert_eq!(
            service
                .read(
                    &context,
                    &ResourceStage3ToolReadRequest {
                        base_revision: 1,
                        action: ResourceStage3ToolReadAction::ReadFrozenSource,
                    },
                    20,
                )
                .expect_err("source drift")
                .kind(),
            Stage3ToolErrorKind::Forbidden
        );
    }

    #[test]
    fn migration_has_typed_payload_cas_ttl_and_unique_active_writer() {
        for invariant in [
            "resource_stage3_tool_drafts",
            "semantic_payload jsonb",
            "verification_payload jsonb",
            "operation_receipts jsonb",
            "source_fence_sha256",
            "expires_at_unix_ms",
            "WHERE NOT finalized",
            "UNIQUE (owner_id, run_id)",
        ] {
            assert!(
                RESOURCE_STAGE3_TOOL_DRAFT_MIGRATION_SQL.contains(invariant),
                "missing migration invariant: {invariant}"
            );
        }
    }

    #[test]
    fn ocr_and_node_text_are_split_on_utf8_boundaries_with_bounded_results() {
        let source = "界".repeat(2_000);
        let chunks = split_utf8_chunks(&source, 4_096);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|chunk| chunk.len() <= 4_096));
        assert_eq!(chunks.concat(), source);

        let (bounded, truncated) = bounded_tool_text(Some(source), 4_096);
        assert!(truncated);
        assert!(bounded.as_deref().is_some_and(|text| text.len() <= 4_096));
    }
}
