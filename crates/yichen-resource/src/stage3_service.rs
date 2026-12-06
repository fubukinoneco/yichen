//! Stage 3 application service.
//!
//! The service coordinates deterministic text preparation, the session CAS
//! state machine, candidate submission, unified review closure, immutable test
//! corpus publication and explicitly test-scoped lexical queries. Workbench
//! model execution and managed artifact byte storage remain adapter concerns;
//! callers must supply their frozen artifact references and candidate gates.

use std::collections::BTreeMap;
use std::fmt;

use sha2::{Digest, Sha256};

use yichen_contracts::{
    RESOURCE_STAGE3_DECODER_VERSION, RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST,
    RESOURCE_STAGE3_TOOL_PACKAGE_ID, RESOURCE_STAGE3_TOOL_PACKAGE_VERSION, ResourceBoundaryKind,
    ResourceStage3ArtifactKind, ResourceStage3ArtifactRef, ResourceStage3CandidateGate,
    ResourceStage3ContentScope, ResourceStage3GateStatus, ResourceStage3ParserBinding,
    ResourceStage3PipelineBinding, ResourceStage3QueryRequest, ResourceStage3QueryResult,
    ResourceStage3ReviewDecision, ResourceStage3ReviewDecisionOutcome,
    ResourceStage3ReviewDecisionRecord, ResourceStage3Session, ResourceStage3SessionState,
    ResourceStage3SourceRef, ResourceStage3StartSelection, ResourceStage3ToolDraft,
    ResourceStage3ToolMode, resource_stage3_tool_package_binding_is_supported,
};

use crate::stage3::{
    RESOURCE_STAGE3_GATE_AUDIT_COMPLETENESS, RESOURCE_STAGE3_GATE_EVIDENCE_COVERAGE,
    RESOURCE_STAGE3_GATE_NO_UNRESOLVED_EFFECTS, RESOURCE_STAGE3_GATE_RETRIEVAL_PROJECTION,
    RESOURCE_STAGE3_GATE_REVISION_RECONCILIATION, RESOURCE_STAGE3_GATE_SEMANTIC_FINALIZED,
    RESOURCE_STAGE3_GATE_SOURCE_INTEGRITY, RESOURCE_STAGE3_GATE_STRUCTURE_INTEGRITY,
    RESOURCE_STAGE3_GATE_TEXT_NORMALIZATION, RESOURCE_STAGE3_GATE_VERIFICATION_FINALIZED,
    Stage3DecodedText, Stage3DomainError, Stage3DomainErrorKind, Stage3StructuredDocument,
    advance_stage3_session, build_stage3_candidate_manifest, build_stage3_review_pending,
    build_stage3_structure, build_stage3_workbench_enrichment, decode_stage3_text,
    prepare_stage3_analysis_artifact_target,
};
use crate::stage3_storage::{
    ClaimStage3ExecutionRequest, CommitStage3CandidateRequest, CreateStage3SessionRequest,
    CreateStage3SessionResult, DecideStage3ReviewRequest, ReleaseStage3ExecutionRequest,
    Stage3ExecutionAuthority, Stage3ExecutionClaim, Stage3PreReviewMaterialStagingReceipt,
    Stage3PreReviewMaterialStagingRequest, Stage3ReviewCandidate, Stage3StorageError,
    Stage3StorageErrorKind, Stage3StoredNode, compute_stage3_start_request_fingerprint,
};
use crate::storage::PostgresResourceIdentityStore;

pub const RESOURCE_STAGE3_DIRECT_TEXT_PIPELINE_ID: &str = "stage3.read.direct_text";
pub const RESOURCE_STAGE3_DIRECT_TEXT_PIPELINE_VERSION: u64 = 1;
pub const RESOURCE_STAGE3_DIRECT_TEXT_PARSER_ID: &str = "stage3.parser.direct_text";
pub const RESOURCE_STAGE3_DIRECT_TEXT_PARSER_VERSION: u64 = 1;
pub const RESOURCE_STAGE3_BASELINE_RAG_PIPELINE_ID: &str = "stage3.rag.deterministic_baseline";
pub const RESOURCE_STAGE3_BASELINE_RAG_PIPELINE_VERSION: u64 = 1;
pub const RESOURCE_STAGE3_TOOL_PROMPT_BUNDLE_ID: &str = "stage3.prompt.semantic_verification.v5";
pub const RESOURCE_STAGE3_BASELINE_PROMPT_BUNDLE_ID: &str = RESOURCE_STAGE3_TOOL_PROMPT_BUNDLE_ID;
const DIRECT_TEXT_PIPELINE_DECLARATION: &str =
    "stage3.read.direct_text@1|single_file|strict_text_gate|utf8-bom-utf16bom|lf-normalize";
const DIRECT_TEXT_PARSER_DECLARATION: &str =
    "stage3.parser.direct_text@1|stage3-text-decoder-v1|single_file|byte-fenced";
const BASELINE_RAG_PIPELINE_DECLARATION: &str =
    "stage3.rag.deterministic_baseline@1|headings|4096-byte-chunks|source-lineage|lexical-v1";
const STAGE3_TOOL_PROMPT_BUNDLE_DECLARATION: &str = "stage3.prompt.semantic_verification.v5|task-first|semantic-authoring|independent-verification|frozen-source-node-evidence-only|no-external-facts|business-write-finalize";
pub const RESOURCE_STAGE3_EXECUTION_LEASE_MS: u64 = 120_000;
pub const RESOURCE_STAGE3_WAIT_BACKOFF_MIN_MS: u64 = 3_000;
pub const RESOURCE_STAGE3_WAIT_BACKOFF_MAX_MS: u64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3ExecutionYield {
    Progressed,
    Waiting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareStage3SourceRefRequest {
    pub owner_id: String,
    pub workspace_id: Option<String>,
    pub entry_id: String,
    pub resource_id: u64,
    pub subject: yichen_contracts::ResourceStage3Subject,
    pub credential_revision: u64,
    pub boundary_kind: ResourceBoundaryKind,
    pub primary_entry_ref: String,
    pub controlled_file_reference_id: String,
    pub modified_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3PreparedSource {
    pub source: ResourceStage3SourceRef,
    pub decoded: Stage3DecodedText,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareStage3SessionRequest {
    pub session_id: String,
    pub generation: u64,
    pub source: ResourceStage3SourceRef,
    pub selection: ResourceStage3StartSelection,
    pub now_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3StartIdentity {
    pub session_id: String,
    pub idempotency_key: String,
}

pub fn stage3_start_identity(
    owner_id: &str,
    entry_id: &str,
    subject: &yichen_contracts::ResourceStage3Subject,
    command_id: &str,
) -> Result<Stage3StartIdentity, Stage3ServiceError> {
    if owner_id.trim().is_empty()
        || owner_id.len() > 256
        || entry_id.trim().is_empty()
        || entry_id.len() > 512
        || command_id.trim().is_empty()
        || command_id.len() > 128
        || subject.validate().is_err()
        || [owner_id, entry_id, command_id]
            .into_iter()
            .any(|value| value.chars().any(char::is_control))
    {
        return Err(invalid_service("stage 3 start identity is invalid"));
    }
    let mut digest = Sha256::new();
    digest.update(b"stage3-start-v1");
    for value in [owner_id, entry_id] {
        digest.update((value.len() as u64).to_le_bytes());
        digest.update(value.as_bytes());
    }
    let subject_bytes = serde_json::to_vec(subject)
        .map_err(|_| invalid_service("stage 3 subject identity is invalid"))?;
    digest.update((subject_bytes.len() as u64).to_le_bytes());
    digest.update(subject_bytes);
    digest.update((command_id.len() as u64).to_le_bytes());
    digest.update(command_id.as_bytes());
    let digest = format!("{:x}", digest.finalize());
    Ok(Stage3StartIdentity {
        session_id: format!("stage3-session-{digest}"),
        idempotency_key: format!("stage3-start-{digest}"),
    })
}

pub fn stage3_start_request_fingerprint(
    session: &ResourceStage3Session,
) -> Result<String, Stage3ServiceError> {
    compute_stage3_start_request_fingerprint(session).map_err(service_storage)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3ManagedArtifactDraft {
    pub artifact: ResourceStage3ArtifactRef,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3DeterministicBaseline {
    pub prepared: Stage3PreparedText,
    pub artifacts: Vec<Stage3ManagedArtifactDraft>,
    pub nodes: Vec<Stage3StoredNode>,
    pub gates: Vec<ResourceStage3CandidateGate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3EnrichedCandidateInputs {
    pub analysis_artifact: Stage3ManagedArtifactDraft,
    pub artifacts: Vec<ResourceStage3ArtifactRef>,
    pub nodes: Vec<Stage3StoredNode>,
    pub workbench_gates: Vec<ResourceStage3CandidateGate>,
    pub unresolved_effect_count: u64,
    pub candidate_timestamp_unix_ms: u64,
}

impl Stage3DeterministicBaseline {
    #[must_use]
    pub fn artifact_refs(&self) -> Vec<ResourceStage3ArtifactRef> {
        self.artifacts
            .iter()
            .map(|draft| draft.artifact.clone())
            .collect()
    }
}

pub fn build_stage3_enriched_candidate_inputs(
    session: &ResourceStage3Session,
    semantic_authoring: &ResourceStage3ToolDraft,
    verification: &ResourceStage3ToolDraft,
    staged_artifacts: &[ResourceStage3ArtifactRef],
    staged_nodes: &[Stage3StoredNode],
) -> Result<Stage3EnrichedCandidateInputs, Stage3ServiceError> {
    let target = prepare_stage3_analysis_artifact_target(session).map_err(service_domain)?;
    let enrichment = build_stage3_workbench_enrichment(
        session,
        semantic_authoring,
        verification,
        staged_artifacts,
        staged_nodes,
        target,
    )
    .map_err(service_domain)?;
    let analysis_artifact = Stage3ManagedArtifactDraft {
        artifact: enrichment.analysis_artifact.artifact,
        bytes: enrichment.analysis_artifact.bytes,
    };
    let mut artifacts = staged_artifacts.to_vec();
    artifacts.push(analysis_artifact.artifact.clone());
    artifacts.sort_by(|left, right| left.artifact_id.cmp(&right.artifact_id));
    let candidate_timestamp_unix_ms = verification.updated_at_unix_ms;
    let closure_status = if enrichment.unresolved_effect_count == 0 {
        ResourceStage3GateStatus::Passed
    } else {
        ResourceStage3GateStatus::Failed
    };
    let workbench_gates = [
        (
            RESOURCE_STAGE3_GATE_SEMANTIC_FINALIZED,
            ResourceStage3GateStatus::Passed,
            "semantic authoring draft and evidence digest are finalized",
        ),
        (
            RESOURCE_STAGE3_GATE_VERIFICATION_FINALIZED,
            ResourceStage3GateStatus::Passed,
            "independent verification covers the finalized semantic parent",
        ),
        (
            RESOURCE_STAGE3_GATE_REVISION_RECONCILIATION,
            closure_status,
            "verification reconciles every semantic record against frozen evidence",
        ),
        (
            RESOURCE_STAGE3_GATE_AUDIT_COMPLETENESS,
            ResourceStage3GateStatus::Passed,
            "analysis records retain semantic, verification, evidence and digest lineage",
        ),
        (
            RESOURCE_STAGE3_GATE_NO_UNRESOLVED_EFFECTS,
            closure_status,
            "no needs-revision or rejected semantic effects remain",
        ),
    ]
    .into_iter()
    .map(|(gate_id, status, summary)| ResourceStage3CandidateGate {
        gate_id: gate_id.to_owned(),
        status,
        summary: summary.to_owned(),
        checked_at_unix_ms: candidate_timestamp_unix_ms,
    })
    .collect();
    Ok(Stage3EnrichedCandidateInputs {
        analysis_artifact,
        artifacts,
        nodes: enrichment.enriched_nodes,
        workbench_gates,
        unresolved_effect_count: enrichment.unresolved_effect_count,
        candidate_timestamp_unix_ms,
    })
}

#[must_use]
pub fn stage3_direct_text_pipeline_binding() -> ResourceStage3PipelineBinding {
    ResourceStage3PipelineBinding {
        pipeline_id: RESOURCE_STAGE3_DIRECT_TEXT_PIPELINE_ID.to_owned(),
        pipeline_version: RESOURCE_STAGE3_DIRECT_TEXT_PIPELINE_VERSION,
        pipeline_sha256: sha256_hex(DIRECT_TEXT_PIPELINE_DECLARATION.as_bytes()),
    }
}

#[must_use]
pub fn stage3_direct_text_parser_binding() -> ResourceStage3ParserBinding {
    ResourceStage3ParserBinding {
        parser_id: RESOURCE_STAGE3_DIRECT_TEXT_PARSER_ID.to_owned(),
        parser_version: RESOURCE_STAGE3_DIRECT_TEXT_PARSER_VERSION,
        decoder_version: RESOURCE_STAGE3_DECODER_VERSION.to_owned(),
        parser_sha256: sha256_hex(DIRECT_TEXT_PARSER_DECLARATION.as_bytes()),
    }
}

#[must_use]
pub fn stage3_deterministic_rag_pipeline_binding() -> ResourceStage3PipelineBinding {
    ResourceStage3PipelineBinding {
        pipeline_id: RESOURCE_STAGE3_BASELINE_RAG_PIPELINE_ID.to_owned(),
        pipeline_version: RESOURCE_STAGE3_BASELINE_RAG_PIPELINE_VERSION,
        pipeline_sha256: sha256_hex(BASELINE_RAG_PIPELINE_DECLARATION.as_bytes()),
    }
}

#[must_use]
pub fn stage3_default_start_selection() -> ResourceStage3StartSelection {
    ResourceStage3StartSelection {
        parser: stage3_direct_text_parser_binding(),
        read_pipeline: stage3_direct_text_pipeline_binding(),
        rag_pipeline: stage3_deterministic_rag_pipeline_binding(),
    }
}

pub fn validate_stage3_start_selection(
    selection: &ResourceStage3StartSelection,
) -> Result<(), Stage3ServiceError> {
    selection
        .validate()
        .map_err(|error| invalid_service_owned(error.to_string()))?;
    if selection != &stage3_default_start_selection() {
        return Err(Stage3ServiceError {
            kind: Stage3ServiceErrorKind::InvalidInput,
            code: "resource.stage3.pipeline_selection_unsupported".to_owned(),
            message: "the requested parser or knowledge pipeline version is not published"
                .to_owned(),
        });
    }
    Ok(())
}

#[must_use]
pub fn stage3_tool_prompt_bundle_sha256() -> String {
    sha256_hex(STAGE3_TOOL_PROMPT_BUNDLE_DECLARATION.as_bytes())
}

pub fn build_stage3_tool_prompt(
    mode: ResourceStage3ToolMode,
    session: &ResourceStage3Session,
) -> Result<String, Stage3ServiceError> {
    session
        .validate()
        .map_err(|error| invalid_service_owned(error.to_string()))?;
    let (required_state, goal) = match mode {
        ResourceStage3ToolMode::SemanticAuthoring => (
            ResourceStage3SessionState::Analyzing,
            "Read the frozen Stage 3 source, artifacts, and nodes through resource_stage3_read. Author concise semantic records directly supported by cited node IDs. Use resource_stage3_write with kind=upsert_semantic_records for each useful batch, then use kind=finalize after every record has exact evidence. Add no external facts and do not infer beyond the cited text.",
        ),
        ResourceStage3ToolMode::Verification => (
            ResourceStage3SessionState::Validating,
            "Independently verify every record in the finalized parent semantic draft against the frozen Stage 3 nodes read through resource_stage3_read. Mark each record supported, needs_revision, or rejected and cite exact node IDs. Use resource_stage3_write with kind=upsert_verification_records for each useful batch, then use kind=finalize when every parent record has one verification result. Do not rewrite the source, publish a corpus, or introduce external facts.",
        ),
    };
    let current_prompt = stage3_tool_prompt_bundle_sha256();
    if session.state != required_state
        || session.prompt_bundle_sha256 != current_prompt
        || !resource_stage3_tool_package_binding_is_supported(
            &session.tool_package_id,
            &session.tool_package_version,
            &session.tool_package_sha256,
        )
    {
        return Err(Stage3ServiceError {
            kind: Stage3ServiceErrorKind::InvalidState,
            code: "resource.stage3.tool_prompt_binding_mismatch".to_owned(),
            message: "the tool prompt must match the frozen session state and package binding"
                .to_owned(),
        });
    }
    Ok(format!("Execute the following task:\n{goal}"))
}

pub fn prepare_stage3_source_ref(
    request: PrepareStage3SourceRefRequest,
    source_bytes: &[u8],
    max_source_bytes: usize,
) -> Result<Stage3PreparedSource, Stage3ServiceError> {
    let decoded = decode_stage3_text(
        &request.primary_entry_ref,
        request.boundary_kind,
        source_bytes,
        max_source_bytes,
    )
    .map_err(service_domain)?;
    let mut source = ResourceStage3SourceRef {
        owner_id: request.owner_id,
        workspace_id: request.workspace_id,
        entry_id: request.entry_id,
        resource_id: request.resource_id,
        subject: request.subject,
        credential_revision: request.credential_revision,
        boundary_kind: request.boundary_kind,
        primary_entry_ref: request.primary_entry_ref,
        controlled_file_reference_id: request.controlled_file_reference_id,
        content_scope: ResourceStage3ContentScope::WholeFile,
        byte_length: source_bytes.len() as u64,
        modified_at_unix_ms: request.modified_at_unix_ms,
        content_sha256: decoded.original_sha256.clone(),
        encoding: decoded.encoding,
        decoder_version: decoded.decoder_version.to_owned(),
        source_fence_sha256: String::new(),
    };
    source.source_fence_sha256 = source
        .canonical_fence_sha256()
        .map_err(|error| invalid_service_owned(error.to_string()))?;
    source
        .validate()
        .map_err(|error| invalid_service_owned(error.to_string()))?;
    Ok(Stage3PreparedSource { source, decoded })
}

pub fn prepare_stage3_session(
    request: PrepareStage3SessionRequest,
) -> Result<ResourceStage3Session, Stage3ServiceError> {
    request
        .source
        .validate()
        .map_err(|error| invalid_service_owned(error.to_string()))?;
    validate_stage3_start_selection(&request.selection)?;
    if request.selection.parser.decoder_version != request.source.decoder_version {
        return Err(invalid_service(
            "selected parser does not match the source decoder version",
        ));
    }
    let session = ResourceStage3Session {
        session_id: request.session_id,
        owner_id: request.source.owner_id.clone(),
        workspace_id: request.source.workspace_id.clone(),
        resource_id: request.source.resource_id,
        generation: request.generation,
        source: request.source,
        parser_binding: Some(request.selection.parser),
        read_pipeline: request.selection.read_pipeline,
        rag_pipeline: Some(request.selection.rag_pipeline),
        prompt_bundle_sha256: stage3_tool_prompt_bundle_sha256(),
        tool_package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
        tool_package_version: RESOURCE_STAGE3_TOOL_PACKAGE_VERSION.to_string(),
        tool_package_sha256: RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned(),
        state: ResourceStage3SessionState::Queued,
        operation_ordinal: 0,
        revision: 1,
        last_error_code: None,
        created_at_unix_ms: request.now_unix_ms,
        updated_at_unix_ms: request.now_unix_ms,
    };
    session
        .validate()
        .map_err(|error| invalid_service_owned(error.to_string()))?;
    Ok(session)
}

pub fn build_stage3_deterministic_baseline(
    session: &ResourceStage3Session,
    source_bytes: &[u8],
    max_source_bytes: usize,
    _requested_at_unix_ms: u64,
) -> Result<Stage3DeterministicBaseline, Stage3ServiceError> {
    let created_at_unix_ms = session.created_at_unix_ms;
    if !matches!(
        session.state,
        ResourceStage3SessionState::Analyzing | ResourceStage3SessionState::Validating
    ) || created_at_unix_ms == 0
    {
        return Err(Stage3ServiceError {
            kind: Stage3ServiceErrorKind::InvalidState,
            code: "resource.stage3.invalid_state".to_owned(),
            message:
                "the deterministic baseline is built only from an analyzing or validating session"
                    .to_owned(),
        });
    }
    let identity = &sha256_hex(session.session_id.as_bytes())[..20];
    let original_id = format!("stage3-{identity}-original");
    let normalized_id = format!("stage3-{identity}-normalized");
    let source_map_id = format!("stage3-{identity}-source-map");
    let structure_id = format!("stage3-{identity}-structure");
    let evidence_id = format!("stage3-{identity}-evidence");
    let retrieval_id = format!("stage3-{identity}-retrieval");
    let prepared = prepare_stage3_text(
        session,
        &session.source.primary_entry_ref,
        source_bytes,
        &normalized_id,
        max_source_bytes,
    )?;

    let source_map_payload = serde_json::to_vec(
        &prepared
            .decoded
            .source_map
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "normalized_start_byte": entry.normalized_start_byte,
                    "normalized_end_byte": entry.normalized_end_byte,
                    "original_start_byte": entry.original_start_byte,
                    "original_end_byte": entry.original_end_byte,
                })
            })
            .collect::<Vec<_>>(),
    )
    .map_err(|error| invalid_service_owned(error.to_string()))?;
    let structure_payload = serde_json::to_vec(&prepared.structure.nodes)
        .map_err(|error| invalid_service_owned(error.to_string()))?;
    let evidence_payload = serde_json::to_vec(
        &prepared
            .structure
            .nodes
            .iter()
            .map(|node| {
                serde_json::json!({
                    "node_id": node.node_id,
                    "body_sha256": node.body_sha256,
                    "source_locator": node.source_locator,
                })
            })
            .collect::<Vec<_>>(),
    )
    .map_err(|error| invalid_service_owned(error.to_string()))?;
    let retrieval_payload = serde_json::to_vec(
        &prepared
            .structure
            .chunks
            .iter()
            .map(|chunk| {
                serde_json::json!({
                    "node_id": chunk.node.node_id,
                    "body_sha256": chunk.node.body_sha256,
                    "text": chunk.text,
                })
            })
            .collect::<Vec<_>>(),
    )
    .map_err(|error| invalid_service_owned(error.to_string()))?;

    let artifacts = vec![
        managed_artifact(
            session,
            &original_id,
            ResourceStage3ArtifactKind::SourceOriginal,
            "yichen.stage3.source_original",
            None,
            source_bytes.to_vec(),
            1,
            created_at_unix_ms,
        )?,
        managed_artifact(
            session,
            &normalized_id,
            ResourceStage3ArtifactKind::NormalizedText,
            "yichen.stage3.normalized_text",
            Some(&original_id),
            prepared.decoded.text.as_bytes().to_vec(),
            1,
            created_at_unix_ms,
        )?,
        managed_artifact(
            session,
            &source_map_id,
            ResourceStage3ArtifactKind::SourceMap,
            "yichen.stage3.source_map",
            Some(&original_id),
            source_map_payload,
            prepared.decoded.source_map.len() as u64,
            created_at_unix_ms,
        )?,
        managed_artifact(
            session,
            &structure_id,
            ResourceStage3ArtifactKind::Structure,
            "yichen.stage3.structure",
            Some(&normalized_id),
            structure_payload,
            prepared.structure.nodes.len() as u64,
            created_at_unix_ms,
        )?,
        managed_artifact(
            session,
            &evidence_id,
            ResourceStage3ArtifactKind::Evidence,
            "yichen.stage3.source_evidence",
            Some(&structure_id),
            evidence_payload,
            prepared.structure.nodes.len() as u64,
            created_at_unix_ms,
        )?,
        managed_artifact(
            session,
            &retrieval_id,
            ResourceStage3ArtifactKind::RetrievalProjection,
            "yichen.stage3.lexical_projection",
            Some(&evidence_id),
            retrieval_payload,
            prepared.structure.chunks.len() as u64,
            created_at_unix_ms,
        )?,
    ];

    let chunk_text = prepared
        .structure
        .chunks
        .iter()
        .map(|chunk| (chunk.node.node_id.as_str(), chunk.text.as_str()))
        .collect::<BTreeMap<_, _>>();
    let nodes = prepared
        .structure
        .nodes
        .iter()
        .map(|node| Stage3StoredNode {
            node: node.clone(),
            text: chunk_text
                .get(node.node_id.as_str())
                .map(|text| (*text).to_owned()),
        })
        .collect::<Vec<_>>();
    let gates = [
        (
            RESOURCE_STAGE3_GATE_SOURCE_INTEGRITY,
            "source bytes match the frozen source fence",
        ),
        (
            RESOURCE_STAGE3_GATE_TEXT_NORMALIZATION,
            "text decoded and normalized deterministically",
        ),
        (
            RESOURCE_STAGE3_GATE_STRUCTURE_INTEGRITY,
            "stable structure and chunk locators validated",
        ),
        (
            RESOURCE_STAGE3_GATE_EVIDENCE_COVERAGE,
            "every structural and retrieval node retains source evidence",
        ),
        (
            RESOURCE_STAGE3_GATE_RETRIEVAL_PROJECTION,
            "retrieval nodes retain source evidence",
        ),
    ]
    .into_iter()
    .map(|(gate_id, summary)| ResourceStage3CandidateGate {
        gate_id: gate_id.to_owned(),
        status: ResourceStage3GateStatus::Passed,
        summary: summary.to_owned(),
        checked_at_unix_ms: created_at_unix_ms,
    })
    .collect();
    Ok(Stage3DeterministicBaseline {
        prepared,
        artifacts,
        nodes,
        gates,
    })
}

#[allow(clippy::too_many_arguments)]
fn managed_artifact(
    session: &ResourceStage3Session,
    artifact_id: &str,
    kind: ResourceStage3ArtifactKind,
    schema_id: &str,
    source_artifact_id: Option<&str>,
    bytes: Vec<u8>,
    record_count: u64,
    created_at_unix_ms: u64,
) -> Result<Stage3ManagedArtifactDraft, Stage3ServiceError> {
    let artifact = ResourceStage3ArtifactRef {
        artifact_id: artifact_id.to_owned(),
        session_id: session.session_id.clone(),
        generation: session.generation,
        kind,
        schema_id: schema_id.to_owned(),
        schema_version: 1,
        content_sha256: sha256_hex(&bytes),
        byte_length: bytes.len() as u64,
        record_count,
        managed_ref: format!("managed-{artifact_id}"),
        source_artifact_id: source_artifact_id.map(str::to_owned),
        created_at_unix_ms,
    };
    artifact
        .validate()
        .map_err(|error| invalid_service_owned(error.to_string()))?;
    Ok(Stage3ManagedArtifactDraft { artifact, bytes })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3ServiceErrorKind {
    InvalidInput,
    UnsupportedFileType,
    SourceEmpty,
    UnsupportedEncoding,
    SourceTooLarge,
    InvalidState,
    NotFound,
    RevisionConflict,
    StorageUnavailable,
    Integrity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3ServiceError {
    kind: Stage3ServiceErrorKind,
    code: String,
    message: String,
}

impl Stage3ServiceError {
    #[must_use]
    pub fn kind(&self) -> Stage3ServiceErrorKind {
        self.kind
    }

    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for Stage3ServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Stage 3 service error [{}]: {}",
            self.code, self.message
        )
    }
}

impl std::error::Error for Stage3ServiceError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3PreparedText {
    pub decoded: Stage3DecodedText,
    pub structure: Stage3StructuredDocument,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SubmitStage3CandidateCommand {
    pub expected_session_revision: u64,
    pub validating_session: ResourceStage3Session,
    pub artifacts: Vec<ResourceStage3ArtifactRef>,
    pub nodes: Vec<Stage3StoredNode>,
    pub gates: Vec<ResourceStage3CandidateGate>,
    pub unresolved_effect_count: u64,
    pub candidate_id: String,
    pub pending_id: String,
    pub review_summary: String,
    pub now_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage3CandidateSubmission {
    pub session: ResourceStage3Session,
    pub review: Stage3ReviewCandidate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecideStage3ReviewCommand {
    pub owner_id: String,
    pub pending_id: String,
    pub expected_revision: u64,
    pub expected_draft_revision: u64,
    pub expected_decision_revision: u64,
    pub expected_publication_revision: u64,
    pub decision_id: String,
    pub decision: ResourceStage3ReviewDecision,
    pub reason_code: String,
    pub note: String,
    pub decided_by: String,
    pub now_unix_ms: u64,
}

pub type Stage3ReviewDecisionOutcome = ResourceStage3ReviewDecisionOutcome;

pub trait Stage3KnowledgeBaseStore: Send + Sync {
    fn create_session(
        &self,
        request: &CreateStage3SessionRequest,
    ) -> Result<CreateStage3SessionResult, Stage3StorageError>;

    fn load_session(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> Result<ResourceStage3Session, Stage3StorageError>;

    fn list_resumable_sessions(
        &self,
        owner_id: &str,
        limit: u32,
    ) -> Result<Vec<ResourceStage3Session>, Stage3StorageError>;

    fn compare_and_swap_session(
        &self,
        expected_revision: u64,
        next: &ResourceStage3Session,
    ) -> Result<ResourceStage3Session, Stage3StorageError>;

    fn stage_pre_review_materials(
        &self,
        request: &Stage3PreReviewMaterialStagingRequest,
    ) -> Result<Stage3PreReviewMaterialStagingReceipt, Stage3StorageError>;

    fn commit_candidate(
        &self,
        request: &CommitStage3CandidateRequest,
    ) -> Result<Stage3ReviewCandidate, Stage3StorageError>;

    fn load_review_candidate(
        &self,
        owner_id: &str,
        pending_id: &str,
    ) -> Result<Stage3ReviewCandidate, Stage3StorageError>;

    fn decide_review(
        &self,
        request: &DecideStage3ReviewRequest,
    ) -> Result<ResourceStage3ReviewDecisionOutcome, Stage3StorageError>;

    fn query_test_corpus(
        &self,
        request: &ResourceStage3QueryRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceStage3QueryResult, Stage3StorageError>;
}

impl Stage3KnowledgeBaseStore for PostgresResourceIdentityStore {
    fn create_session(
        &self,
        request: &CreateStage3SessionRequest,
    ) -> Result<CreateStage3SessionResult, Stage3StorageError> {
        PostgresResourceIdentityStore::create_stage3_session(self, request)
    }

    fn load_session(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> Result<ResourceStage3Session, Stage3StorageError> {
        PostgresResourceIdentityStore::load_stage3_session(self, owner_id, session_id)
    }

    fn list_resumable_sessions(
        &self,
        owner_id: &str,
        limit: u32,
    ) -> Result<Vec<ResourceStage3Session>, Stage3StorageError> {
        PostgresResourceIdentityStore::list_stage3_resumable_sessions(self, owner_id, limit)
    }

    fn compare_and_swap_session(
        &self,
        expected_revision: u64,
        next: &ResourceStage3Session,
    ) -> Result<ResourceStage3Session, Stage3StorageError> {
        PostgresResourceIdentityStore::compare_and_swap_stage3_session(
            self,
            expected_revision,
            next,
        )
    }

    fn stage_pre_review_materials(
        &self,
        request: &Stage3PreReviewMaterialStagingRequest,
    ) -> Result<Stage3PreReviewMaterialStagingReceipt, Stage3StorageError> {
        PostgresResourceIdentityStore::stage_stage3_pre_review_materials(self, request)
    }

    fn commit_candidate(
        &self,
        request: &CommitStage3CandidateRequest,
    ) -> Result<Stage3ReviewCandidate, Stage3StorageError> {
        PostgresResourceIdentityStore::commit_stage3_candidate_for_review(self, request)
    }

    fn load_review_candidate(
        &self,
        owner_id: &str,
        pending_id: &str,
    ) -> Result<Stage3ReviewCandidate, Stage3StorageError> {
        PostgresResourceIdentityStore::load_stage3_review_candidate(self, owner_id, pending_id)
    }

    fn decide_review(
        &self,
        request: &DecideStage3ReviewRequest,
    ) -> Result<ResourceStage3ReviewDecisionOutcome, Stage3StorageError> {
        PostgresResourceIdentityStore::decide_stage3_review(self, request)
    }

    fn query_test_corpus(
        &self,
        request: &ResourceStage3QueryRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceStage3QueryResult, Stage3StorageError> {
        PostgresResourceIdentityStore::query_stage3_test_corpus(self, request, now_unix_ms)
    }
}

#[derive(Debug)]
pub struct Stage3KnowledgeBaseService<S> {
    store: S,
}

impl<S> Stage3KnowledgeBaseService<S> {
    #[must_use]
    pub const fn new(store: S) -> Self {
        Self { store }
    }

    #[must_use]
    pub fn store(&self) -> &S {
        &self.store
    }
}

impl<S: Stage3KnowledgeBaseStore> Stage3KnowledgeBaseService<S> {
    pub fn create_session(
        &self,
        request: &CreateStage3SessionRequest,
    ) -> Result<CreateStage3SessionResult, Stage3ServiceError> {
        self.store.create_session(request).map_err(service_storage)
    }

    pub fn session_status(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> Result<ResourceStage3Session, Stage3ServiceError> {
        self.store
            .load_session(owner_id, session_id)
            .map_err(service_storage)
    }

    pub fn list_resumable_sessions(
        &self,
        owner_id: &str,
        limit: u32,
    ) -> Result<Vec<ResourceStage3Session>, Stage3ServiceError> {
        self.store
            .list_resumable_sessions(owner_id, limit)
            .map_err(service_storage)
    }

    pub fn advance_session(
        &self,
        owner_id: &str,
        session_id: &str,
        expected_revision: u64,
        next: ResourceStage3SessionState,
        error_code: Option<String>,
        now_unix_ms: u64,
    ) -> Result<ResourceStage3Session, Stage3ServiceError> {
        let current = self
            .store
            .load_session(owner_id, session_id)
            .map_err(service_storage)?;
        let next =
            advance_stage3_session(&current, expected_revision, next, error_code, now_unix_ms)
                .map_err(service_domain)?;
        self.store
            .compare_and_swap_session(expected_revision, &next)
            .map_err(service_storage)
    }

    pub fn cancel_session(
        &self,
        owner_id: &str,
        session_id: &str,
        expected_revision: u64,
        now_unix_ms: u64,
    ) -> Result<ResourceStage3Session, Stage3ServiceError> {
        self.advance_session(
            owner_id,
            session_id,
            expected_revision,
            ResourceStage3SessionState::Cancelled,
            None,
            now_unix_ms,
        )
    }

    pub fn prepare_text_source(
        &self,
        session: &ResourceStage3Session,
        file_name: &str,
        bytes: &[u8],
        normalized_artifact_id: &str,
        max_source_bytes: usize,
    ) -> Result<Stage3PreparedText, Stage3ServiceError> {
        prepare_stage3_text(
            session,
            file_name,
            bytes,
            normalized_artifact_id,
            max_source_bytes,
        )
    }

    pub fn stage_pre_review_materials(
        &self,
        request: &Stage3PreReviewMaterialStagingRequest,
    ) -> Result<Stage3PreReviewMaterialStagingReceipt, Stage3ServiceError> {
        self.store
            .stage_pre_review_materials(request)
            .map_err(service_storage)
    }

    pub fn submit_candidate_for_review(
        &self,
        command: SubmitStage3CandidateCommand,
    ) -> Result<Stage3CandidateSubmission, Stage3ServiceError> {
        let (ready_session, request) = prepare_stage3_candidate_commit(command)?;
        let review = self
            .store
            .commit_candidate(&request)
            .map_err(service_storage)?;
        Ok(Stage3CandidateSubmission {
            session: ready_session,
            review,
        })
    }

    pub fn review_detail(
        &self,
        owner_id: &str,
        pending_id: &str,
    ) -> Result<Stage3ReviewCandidate, Stage3ServiceError> {
        self.store
            .load_review_candidate(owner_id, pending_id)
            .map_err(service_storage)
    }

    pub fn decide_review(
        &self,
        command: DecideStage3ReviewCommand,
    ) -> Result<Stage3ReviewDecisionOutcome, Stage3ServiceError> {
        let pair = self
            .store
            .load_review_candidate(&command.owner_id, &command.pending_id)
            .map_err(service_storage)?;
        let decision = ResourceStage3ReviewDecisionRecord {
            decision_id: command.decision_id,
            pending_id: command.pending_id,
            candidate_manifest_sha256: pair.candidate.manifest_sha256.clone(),
            decision: command.decision,
            reason_code: command.reason_code,
            note: command.note,
            decided_by: command.decided_by,
            decided_at_unix_ms: command.now_unix_ms,
        };
        decision.validate().map_err(|error| Stage3ServiceError {
            kind: Stage3ServiceErrorKind::InvalidInput,
            code: "resource.stage3.validation_failed".to_owned(),
            message: error.to_string(),
        })?;
        let outcome = self
            .store
            .decide_review(&DecideStage3ReviewRequest {
                owner_id: command.owner_id,
                pending_id: decision.pending_id.clone(),
                expected_revision: command.expected_revision,
                expected_draft_revision: command.expected_draft_revision,
                expected_decision_revision: command.expected_decision_revision,
                expected_publication_revision: command.expected_publication_revision,
                decision,
            })
            .map_err(service_storage)?;
        outcome.validate().map_err(|error| Stage3ServiceError {
            kind: Stage3ServiceErrorKind::Integrity,
            code: "resource.stage3.review_outcome_invalid".to_owned(),
            message: error.to_string(),
        })?;
        Ok(outcome)
    }

    pub fn query_test_corpus(
        &self,
        request: &ResourceStage3QueryRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceStage3QueryResult, Stage3ServiceError> {
        self.store
            .query_test_corpus(request, now_unix_ms)
            .map_err(service_storage)
    }
}

fn prepare_stage3_text(
    session: &ResourceStage3Session,
    file_name: &str,
    bytes: &[u8],
    normalized_artifact_id: &str,
    max_source_bytes: usize,
) -> Result<Stage3PreparedText, Stage3ServiceError> {
    session
        .validate()
        .map_err(|error| invalid_service_owned(error.to_string()))?;
    let decoded = decode_stage3_text(
        file_name,
        session.source.boundary_kind,
        bytes,
        max_source_bytes,
    )
    .map_err(service_domain)?;
    if file_name != session.source.primary_entry_ref
        || session.source.byte_length != bytes.len() as u64
        || session.source.content_sha256 != decoded.original_sha256
        || session.source.encoding != decoded.encoding
        || session.source.decoder_version != decoded.decoder_version
    {
        return Err(Stage3ServiceError {
            kind: Stage3ServiceErrorKind::RevisionConflict,
            code: "resource.stage3.source_changed".to_owned(),
            message: "the supplied text bytes do not match the frozen Stage 3 source".to_owned(),
        });
    }
    let structure = build_stage3_structure(&session.session_id, normalized_artifact_id, &decoded)
        .map_err(service_domain)?;
    Ok(Stage3PreparedText { decoded, structure })
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn service_domain(domain: Stage3DomainError) -> Stage3ServiceError {
    let kind = match domain.kind() {
        Stage3DomainErrorKind::Validation => Stage3ServiceErrorKind::InvalidInput,
        Stage3DomainErrorKind::UnsupportedFileType => Stage3ServiceErrorKind::UnsupportedFileType,
        Stage3DomainErrorKind::SourceEmpty => Stage3ServiceErrorKind::SourceEmpty,
        Stage3DomainErrorKind::UnsupportedEncoding => Stage3ServiceErrorKind::UnsupportedEncoding,
        Stage3DomainErrorKind::SourceTooLarge => Stage3ServiceErrorKind::SourceTooLarge,
        Stage3DomainErrorKind::InvalidState => Stage3ServiceErrorKind::InvalidState,
        Stage3DomainErrorKind::Integrity => Stage3ServiceErrorKind::Integrity,
    };
    Stage3ServiceError {
        kind,
        code: domain.code().to_owned(),
        message: domain.message().to_owned(),
    }
}

impl Stage3KnowledgeBaseService<PostgresResourceIdentityStore> {
    pub fn claim_next_execution(
        &self,
        owner_id: &str,
        worker_id: &str,
        execution_token: &str,
        now_unix_ms: u64,
    ) -> Result<Option<Stage3ExecutionClaim>, Stage3ServiceError> {
        self.store
            .claim_next_stage3_execution(&ClaimStage3ExecutionRequest {
                owner_id: owner_id.to_owned(),
                worker_id: worker_id.to_owned(),
                execution_token: execution_token.to_owned(),
                now_unix_ms,
                lease_expires_at_unix_ms: now_unix_ms
                    .saturating_add(RESOURCE_STAGE3_EXECUTION_LEASE_MS),
            })
            .map_err(service_storage)
    }

    pub fn renew_execution(
        &self,
        authority: &Stage3ExecutionAuthority,
        now_unix_ms: u64,
    ) -> Result<Stage3ExecutionAuthority, Stage3ServiceError> {
        self.store
            .renew_stage3_execution(
                authority,
                now_unix_ms,
                now_unix_ms.saturating_add(RESOURCE_STAGE3_EXECUTION_LEASE_MS),
            )
            .map_err(service_storage)
    }

    pub fn release_execution(
        &self,
        claim: &Stage3ExecutionClaim,
        disposition: Stage3ExecutionYield,
        now_unix_ms: u64,
    ) -> Result<(), Stage3ServiceError> {
        let (resume_not_before_unix_ms, reset_attempt_count) = match disposition {
            Stage3ExecutionYield::Progressed => (now_unix_ms, true),
            Stage3ExecutionYield::Waiting => (
                now_unix_ms.saturating_add(stage3_wait_backoff_ms(claim.attempt_count)),
                false,
            ),
        };
        self.store
            .release_stage3_execution(&ReleaseStage3ExecutionRequest {
                authority: claim.authority.clone(),
                now_unix_ms,
                resume_not_before_unix_ms,
                reset_attempt_count,
            })
            .map_err(service_storage)
    }

    pub fn advance_claimed_session(
        &self,
        claim: &Stage3ExecutionClaim,
        next: ResourceStage3SessionState,
        error_code: Option<String>,
        now_unix_ms: u64,
    ) -> Result<ResourceStage3Session, Stage3ServiceError> {
        let next = advance_stage3_session(
            &claim.session,
            claim.session.revision,
            next,
            error_code,
            now_unix_ms,
        )
        .map_err(service_domain)?;
        self.store
            .compare_and_swap_claimed_stage3_session(
                &claim.authority,
                now_unix_ms,
                claim.session.revision,
                &next,
            )
            .map_err(service_storage)
    }

    pub fn stage_pre_review_materials_claimed(
        &self,
        claim: &Stage3ExecutionClaim,
        request: &Stage3PreReviewMaterialStagingRequest,
        now_unix_ms: u64,
    ) -> Result<Stage3PreReviewMaterialStagingReceipt, Stage3ServiceError> {
        self.store
            .stage_stage3_pre_review_materials_claimed(request, &claim.authority, now_unix_ms)
            .map_err(service_storage)
    }

    pub fn submit_candidate_for_review_claimed(
        &self,
        claim: &Stage3ExecutionClaim,
        command: SubmitStage3CandidateCommand,
    ) -> Result<Stage3CandidateSubmission, Stage3ServiceError> {
        let now_unix_ms = command.now_unix_ms;
        let (ready_session, request) = prepare_stage3_candidate_commit(command)?;
        let review = self
            .store
            .commit_stage3_candidate_for_review_claimed(&request, &claim.authority, now_unix_ms)
            .map_err(service_storage)?;
        Ok(Stage3CandidateSubmission {
            session: ready_session,
            review,
        })
    }
}

fn prepare_stage3_candidate_commit(
    command: SubmitStage3CandidateCommand,
) -> Result<(ResourceStage3Session, CommitStage3CandidateRequest), Stage3ServiceError> {
    if command.validating_session.revision != command.expected_session_revision
        || command.validating_session.state != ResourceStage3SessionState::Validating
        || command.now_unix_ms == 0
    {
        return Err(invalid_service(
            "candidate submission requires the expected validating session revision",
        ));
    }
    let nodes = command
        .nodes
        .iter()
        .map(|stored| stored.node.clone())
        .collect::<Vec<_>>();
    let candidate = build_stage3_candidate_manifest(
        &command.candidate_id,
        &command.validating_session,
        &command.artifacts,
        &nodes,
        command.gates,
        command.unresolved_effect_count,
        command.now_unix_ms,
    )
    .map_err(service_domain)?;
    if candidate.state != yichen_contracts::ResourceStage3CandidateState::ReadyForReview {
        return Err(Stage3ServiceError {
            kind: Stage3ServiceErrorKind::InvalidState,
            code: "resource.stage3.candidate_not_ready".to_owned(),
            message: "failed gates or unresolved effects prevent review submission".to_owned(),
        });
    }
    let ready_session = advance_stage3_session(
        &command.validating_session,
        command.expected_session_revision,
        ResourceStage3SessionState::ReadyForReview,
        None,
        command.now_unix_ms,
    )
    .map_err(service_domain)?;
    let pending = build_stage3_review_pending(
        &command.pending_id,
        &ready_session,
        &candidate,
        &command.review_summary,
        command.now_unix_ms,
    )
    .map_err(service_domain)?;
    let expected_session_revision = command.expected_session_revision;
    Ok((
        ready_session.clone(),
        CommitStage3CandidateRequest {
            expected_session_revision,
            ready_session,
            artifacts: command.artifacts,
            nodes: command.nodes,
            candidate,
            pending,
        },
    ))
}

fn stage3_wait_backoff_ms(attempt_count: u64) -> u64 {
    let shift = attempt_count.saturating_sub(1).min(5) as u32;
    RESOURCE_STAGE3_WAIT_BACKOFF_MIN_MS
        .saturating_mul(1_u64 << shift)
        .min(RESOURCE_STAGE3_WAIT_BACKOFF_MAX_MS)
}

fn service_storage(storage: Stage3StorageError) -> Stage3ServiceError {
    let (kind, code, message) = match storage.kind() {
        Stage3StorageErrorKind::InvalidInput => (
            Stage3ServiceErrorKind::InvalidInput,
            "resource.stage3.storage.invalid_input",
            "the Stage 3 storage request is invalid",
        ),
        Stage3StorageErrorKind::NotFound => (
            Stage3ServiceErrorKind::NotFound,
            "resource.stage3.storage.not_found",
            "the Stage 3 record was not found",
        ),
        Stage3StorageErrorKind::RevisionConflict => (
            Stage3ServiceErrorKind::RevisionConflict,
            "resource.stage3.storage.revision_conflict",
            "the Stage 3 record changed before this operation committed",
        ),
        Stage3StorageErrorKind::StorageUnavailable => (
            Stage3ServiceErrorKind::StorageUnavailable,
            "resource.stage3.storage.unavailable",
            "the Stage 3 store is unavailable",
        ),
        Stage3StorageErrorKind::StorageIntegrity => (
            Stage3ServiceErrorKind::Integrity,
            "resource.stage3.storage.integrity_failed",
            "the Stage 3 store rejected inconsistent data",
        ),
    };
    Stage3ServiceError {
        kind,
        code: code.to_owned(),
        message: message.to_owned(),
    }
}

fn invalid_service(message: &str) -> Stage3ServiceError {
    invalid_service_owned(message.to_owned())
}

fn invalid_service_owned(message: String) -> Stage3ServiceError {
    Stage3ServiceError {
        kind: Stage3ServiceErrorKind::InvalidInput,
        code: "resource.stage3.validation_failed".to_owned(),
        message,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use sha2::{Digest, Sha256};
    use yichen_contracts::{
        RESOURCE_STAGE3_DECODER_VERSION, ResourceBoundaryKind, ResourceStage3ArtifactKind,
        ResourceStage3CandidateState, ResourceStage3ContentScope, ResourceStage3GateStatus,
        ResourceStage3Node, ResourceStage3NodeKind, ResourceStage3PipelineBinding,
        ResourceStage3QueryNamespace, ResourceStage3SourceEncoding, ResourceStage3SourceLocator,
        ResourceStage3SourceRef, ResourceStage3TestCorpus,
    };

    use crate::stage3::{Stage3LexicalDocument, Stage3LexicalIndex};

    use super::*;

    #[test]
    fn waiting_backoff_is_bounded_exponential_and_progress_can_rotate_immediately() {
        assert_eq!(stage3_wait_backoff_ms(1), 3_000);
        assert_eq!(stage3_wait_backoff_ms(2), 6_000);
        assert_eq!(stage3_wait_backoff_ms(5), 48_000);
        assert_eq!(stage3_wait_backoff_ms(6), 60_000);
        assert_eq!(stage3_wait_backoff_ms(u64::MAX), 60_000);
        assert_eq!(RESOURCE_STAGE3_EXECUTION_LEASE_MS, 120_000);
    }

    #[test]
    fn start_identity_is_stable_per_owner_entry_command_and_separates_new_commands() {
        let subject = yichen_contracts::ResourceStage3Subject::Resource;
        let first =
            stage3_start_identity("owner-1", "entry-1", &subject, "command-1").expect("identity");
        let replay =
            stage3_start_identity("owner-1", "entry-1", &subject, "command-1").expect("replay");
        let next =
            stage3_start_identity("owner-1", "entry-1", &subject, "command-2").expect("next");
        assert_eq!(first, replay);
        assert_ne!(first, next);
        assert!(first.session_id.len() <= 128);
        assert!(first.idempotency_key.len() <= 128);
        assert!(stage3_start_identity("owner-1", "entry\n1", &subject, "command-1").is_err());
    }

    #[derive(Default)]
    struct FakeState {
        session: Option<ResourceStage3Session>,
        last_resumable_list_request: Option<(String, u32)>,
        review: Option<Stage3ReviewCandidate>,
        artifacts: Vec<ResourceStage3ArtifactRef>,
        nodes: Vec<Stage3StoredNode>,
        material_staging_count: u64,
        corpus: Option<ResourceStage3TestCorpus>,
        replacement_session: Option<ResourceStage3Session>,
        decision_outcome: Option<ResourceStage3ReviewDecisionOutcome>,
        decision_commit_count: u64,
    }

    #[derive(Clone, Default)]
    struct FakeStore {
        state: Arc<Mutex<FakeState>>,
    }

    impl FakeStore {
        fn with_session(session: ResourceStage3Session) -> Self {
            Self {
                state: Arc::new(Mutex::new(FakeState {
                    session: Some(session),
                    ..FakeState::default()
                })),
            }
        }
    }

    impl Stage3KnowledgeBaseStore for FakeStore {
        fn create_session(
            &self,
            request: &CreateStage3SessionRequest,
        ) -> Result<CreateStage3SessionResult, Stage3StorageError> {
            let mut state = self.state.lock().expect("fake lock");
            state.session = Some(request.session.clone());
            Ok(CreateStage3SessionResult {
                session: request.session.clone(),
                disposition: crate::stage3_storage::CreateStage3SessionDisposition::Created,
            })
        }

        fn load_session(
            &self,
            owner_id: &str,
            session_id: &str,
        ) -> Result<ResourceStage3Session, Stage3StorageError> {
            self.state
                .lock()
                .expect("fake lock")
                .session
                .clone()
                .filter(|session| session.owner_id == owner_id && session.session_id == session_id)
                .ok_or_else(|| Stage3StorageError::new(Stage3StorageErrorKind::NotFound))
        }

        fn list_resumable_sessions(
            &self,
            owner_id: &str,
            limit: u32,
        ) -> Result<Vec<ResourceStage3Session>, Stage3StorageError> {
            let mut state = self.state.lock().expect("fake lock");
            state.last_resumable_list_request = Some((owner_id.to_owned(), limit));
            if owner_id.is_empty() || limit == 0 || limit > 200 {
                return Err(Stage3StorageError::new(
                    Stage3StorageErrorKind::InvalidInput,
                ));
            }
            Ok(state
                .session
                .iter()
                .filter(|session| {
                    session.owner_id == owner_id
                        && matches!(
                            session.state,
                            ResourceStage3SessionState::Queued
                                | ResourceStage3SessionState::Preflight
                                | ResourceStage3SessionState::Reading
                                | ResourceStage3SessionState::Cleaning
                                | ResourceStage3SessionState::Structuring
                                | ResourceStage3SessionState::Analyzing
                                | ResourceStage3SessionState::Validating
                        )
                })
                .take(limit as usize)
                .cloned()
                .collect())
        }

        fn compare_and_swap_session(
            &self,
            expected_revision: u64,
            next: &ResourceStage3Session,
        ) -> Result<ResourceStage3Session, Stage3StorageError> {
            let mut state = self.state.lock().expect("fake lock");
            if state
                .session
                .as_ref()
                .is_none_or(|current| current.revision != expected_revision)
            {
                return Err(Stage3StorageError::new(
                    Stage3StorageErrorKind::RevisionConflict,
                ));
            }
            state.session = Some(next.clone());
            Ok(next.clone())
        }

        fn stage_pre_review_materials(
            &self,
            request: &Stage3PreReviewMaterialStagingRequest,
        ) -> Result<Stage3PreReviewMaterialStagingReceipt, Stage3StorageError> {
            let mut state = self.state.lock().expect("fake lock");
            if state.session.as_ref() != Some(&request.analyzing_session)
                || request.expected_session_revision != request.analyzing_session.revision
                || request.analyzing_session.state != ResourceStage3SessionState::Analyzing
            {
                return Err(Stage3StorageError::new(
                    Stage3StorageErrorKind::RevisionConflict,
                ));
            }
            if (!state.artifacts.is_empty() && state.artifacts != request.artifacts)
                || (!state.nodes.is_empty() && state.nodes != request.nodes)
            {
                return Err(Stage3StorageError::new(
                    Stage3StorageErrorKind::StorageIntegrity,
                ));
            }
            state.artifacts = request.artifacts.clone();
            state.nodes = request.nodes.clone();
            state.material_staging_count += 1;
            Ok(Stage3PreReviewMaterialStagingReceipt {
                session_id: request.analyzing_session.session_id.clone(),
                generation: request.analyzing_session.generation,
                source_fence_sha256: request.analyzing_session.source.source_fence_sha256.clone(),
                artifact_count: request.artifacts.len() as u64,
                node_count: request.nodes.len() as u64,
            })
        }

        fn commit_candidate(
            &self,
            request: &CommitStage3CandidateRequest,
        ) -> Result<Stage3ReviewCandidate, Stage3StorageError> {
            let mut state = self.state.lock().expect("fake lock");
            if state
                .session
                .as_ref()
                .is_none_or(|current| current.revision != request.expected_session_revision)
            {
                return Err(Stage3StorageError::new(
                    Stage3StorageErrorKind::RevisionConflict,
                ));
            }
            let review = Stage3ReviewCandidate {
                pending: request.pending.clone(),
                candidate: request.candidate.clone(),
            };
            state.session = Some(request.ready_session.clone());
            state.artifacts = request.artifacts.clone();
            state.nodes = request.nodes.clone();
            state.review = Some(review.clone());
            Ok(review)
        }

        fn load_review_candidate(
            &self,
            owner_id: &str,
            pending_id: &str,
        ) -> Result<Stage3ReviewCandidate, Stage3StorageError> {
            self.state
                .lock()
                .expect("fake lock")
                .review
                .clone()
                .filter(|review| {
                    review.pending.owner_id == owner_id && review.pending.pending_id == pending_id
                })
                .ok_or_else(|| Stage3StorageError::new(Stage3StorageErrorKind::NotFound))
        }

        fn decide_review(
            &self,
            request: &DecideStage3ReviewRequest,
        ) -> Result<ResourceStage3ReviewDecisionOutcome, Stage3StorageError> {
            let mut state = self.state.lock().expect("fake lock");
            if let Some(existing) = &state.decision_outcome {
                if existing.decision == request.decision {
                    return Ok(existing.clone());
                }
                return Err(Stage3StorageError::new(
                    Stage3StorageErrorKind::RevisionConflict,
                ));
            }
            if request.expected_revision != 1
                || request.expected_draft_revision != 0
                || request.expected_decision_revision != 0
                || request.expected_publication_revision != 0
            {
                return Err(Stage3StorageError::new(
                    Stage3StorageErrorKind::RevisionConflict,
                ));
            }
            let review = state
                .review
                .clone()
                .filter(|review| {
                    review.pending.owner_id == request.owner_id
                        && review.pending.pending_id == request.pending_id
                        && review.candidate.manifest_sha256
                            == request.decision.candidate_manifest_sha256
                })
                .ok_or_else(|| Stage3StorageError::new(Stage3StorageErrorKind::RevisionConflict))?;
            let (corpus, replacement_session) = match request.decision.decision {
                ResourceStage3ReviewDecision::PublishTestCorpus => {
                    let corpus_id = crate::stage3::stage3_test_corpus_id(
                        review.pending.resource_id,
                        &review.pending.subject,
                    )
                    .map_err(|_| {
                        Stage3StorageError::new(Stage3StorageErrorKind::StorageIntegrity)
                    })?;
                    let root = crate::stage3::select_stage3_test_corpus_root_artifact(
                        &review.candidate,
                        &state.artifacts,
                    )
                    .map_err(|_| {
                        Stage3StorageError::new(Stage3StorageErrorKind::StorageIntegrity)
                    })?;
                    let corpus = crate::stage3::build_stage3_test_corpus(
                        &corpus_id,
                        1,
                        &root,
                        &review.pending,
                        &review.candidate,
                        &request.decision,
                        request.decision.decided_at_unix_ms,
                    )
                    .map_err(|_| {
                        Stage3StorageError::new(Stage3StorageErrorKind::StorageIntegrity)
                    })?;
                    state.corpus = Some(corpus.clone());
                    (Some(corpus), None)
                }
                ResourceStage3ReviewDecision::ReturnForNewGeneration => {
                    let prior = state.session.as_ref().ok_or_else(|| {
                        Stage3StorageError::new(Stage3StorageErrorKind::StorageIntegrity)
                    })?;
                    let replacement =
                        crate::stage3::build_stage3_replacement_session(prior, &request.decision)
                            .map_err(|_| {
                            Stage3StorageError::new(Stage3StorageErrorKind::StorageIntegrity)
                        })?;
                    state.replacement_session = Some(replacement.clone());
                    (None, Some(replacement))
                }
                ResourceStage3ReviewDecision::Reject => (None, None),
            };
            let outcome = ResourceStage3ReviewDecisionOutcome {
                decision: request.decision.clone(),
                corpus,
                replacement_session,
            };
            state.decision_commit_count += 1;
            state.decision_outcome = Some(outcome.clone());
            Ok(outcome)
        }

        fn query_test_corpus(
            &self,
            request: &ResourceStage3QueryRequest,
            now_unix_ms: u64,
        ) -> Result<ResourceStage3QueryResult, Stage3StorageError> {
            request
                .validate()
                .map_err(|_| Stage3StorageError::new(Stage3StorageErrorKind::InvalidInput))?;
            let state = self.state.lock().expect("fake lock");
            let corpus = state.corpus.as_ref().filter(|corpus| {
                corpus.owner_id == request.owner_id
                    && request
                        .corpus_id
                        .as_ref()
                        .is_none_or(|corpus_id| corpus_id == &corpus.corpus_id)
            });
            let mut documents = Vec::new();
            if let Some(corpus) = corpus {
                for stored in state.nodes.iter().filter(|stored| stored.node.retrievable) {
                    documents.push(Stage3LexicalDocument {
                        corpus_id: corpus.corpus_id.clone(),
                        corpus_version: corpus.corpus_version,
                        node_id: stored.node.node_id.clone(),
                        node_kind: stored.node.kind,
                        text: stored.text.clone().expect("retrievable text"),
                        source_locator: stored.node.source_locator.clone(),
                        body_sha256: stored.node.body_sha256.clone(),
                        analysis_revision: stored.node.analysis_revision,
                    });
                }
            }
            let hits = if documents.is_empty() {
                Vec::new()
            } else {
                Stage3LexicalIndex::build(documents)
                    .and_then(|index| index.search(&request.query, request.top_k))
                    .expect("fake lexical index")
                    .into_iter()
                    .map(crate::stage3::Stage3LexicalMatch::into_query_hit)
                    .collect()
            };
            Ok(ResourceStage3QueryResult {
                query: request.query.clone(),
                projection_id: "stage3.lexical.v1".to_owned(),
                hits,
                executed_at_unix_ms: now_unix_ms,
            })
        }
    }

    fn digest(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn session(state: ResourceStage3SessionState, source_bytes: &[u8]) -> ResourceStage3Session {
        let mut source = ResourceStage3SourceRef {
            owner_id: "owner-1".to_owned(),
            workspace_id: None,
            entry_id: "entry-1".to_owned(),
            resource_id: 1,
            subject: yichen_contracts::ResourceStage3Subject::Resource,
            credential_revision: 1,
            boundary_kind: ResourceBoundaryKind::SingleFile,
            primary_entry_ref: "book.txt".to_owned(),
            controlled_file_reference_id: "file-ref-1".to_owned(),
            content_scope: ResourceStage3ContentScope::WholeFile,
            byte_length: source_bytes.len() as u64,
            modified_at_unix_ms: 1,
            content_sha256: digest(source_bytes),
            encoding: ResourceStage3SourceEncoding::Utf8,
            decoder_version: RESOURCE_STAGE3_DECODER_VERSION.to_owned(),
            source_fence_sha256: String::new(),
        };
        source.source_fence_sha256 = source.canonical_fence_sha256().expect("source fence");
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
                pipeline_id: "stage3.rag.baseline".to_owned(),
                pipeline_version: 1,
                pipeline_sha256: "c".repeat(64),
            }),
            prompt_bundle_sha256: "d".repeat(64),
            tool_package_id: "resource_index.stage3".to_owned(),
            tool_package_version: RESOURCE_STAGE3_TOOL_PACKAGE_VERSION.to_string(),
            tool_package_sha256: RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned(),
            state,
            operation_ordinal: 7,
            revision: 8,
            last_error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 8,
        }
    }

    fn artifact(kind: ResourceStage3ArtifactKind, suffix: &str) -> ResourceStage3ArtifactRef {
        ResourceStage3ArtifactRef {
            artifact_id: format!("artifact-{suffix}"),
            session_id: "session-1".to_owned(),
            generation: 1,
            kind,
            schema_id: format!("stage3.{suffix}"),
            schema_version: 1,
            content_sha256: "a".repeat(64),
            byte_length: 10,
            record_count: 1,
            managed_ref: format!("managed-{suffix}"),
            source_artifact_id: None,
            created_at_unix_ms: 10,
        }
    }

    fn artifacts() -> Vec<ResourceStage3ArtifactRef> {
        let mut analysis = artifact(ResourceStage3ArtifactKind::Analysis, "analysis");
        analysis.source_artifact_id = Some("artifact-evidence".to_owned());
        vec![
            artifact(ResourceStage3ArtifactKind::SourceOriginal, "original"),
            artifact(ResourceStage3ArtifactKind::NormalizedText, "normalized"),
            artifact(ResourceStage3ArtifactKind::SourceMap, "source-map"),
            artifact(ResourceStage3ArtifactKind::Structure, "structure"),
            artifact(ResourceStage3ArtifactKind::Evidence, "evidence"),
            analysis,
            artifact(ResourceStage3ArtifactKind::RetrievalProjection, "retrieval"),
        ]
    }

    fn stored_node(text: &str) -> Stage3StoredNode {
        Stage3StoredNode {
            node: ResourceStage3Node {
                node_id: "node-1".to_owned(),
                session_id: "session-1".to_owned(),
                parent_node_id: None,
                kind: ResourceStage3NodeKind::Retrieval,
                ordinal: 0,
                title: None,
                source_locator: ResourceStage3SourceLocator {
                    normalized_start_byte: 0,
                    normalized_end_byte: text.len() as u64,
                    start_line: 1,
                    end_line: 1,
                    original_start_byte: Some(0),
                    original_end_byte: Some(text.len() as u64),
                },
                body_artifact_id: "artifact-analysis".to_owned(),
                body_sha256: digest(text.as_bytes()),
                analysis_revision: Some(1),
                retrievable: true,
            },
            text: Some(text.to_owned()),
        }
    }

    fn submit(service: &Stage3KnowledgeBaseService<FakeStore>) -> Stage3CandidateSubmission {
        service
            .submit_candidate_for_review(SubmitStage3CandidateCommand {
                expected_session_revision: 8,
                validating_session: session(
                    ResourceStage3SessionState::Validating,
                    b"philosophy and ethics",
                ),
                artifacts: artifacts(),
                nodes: vec![stored_node("philosophy and ethics")],
                gates: crate::stage3::RESOURCE_STAGE3_REQUIRED_READY_GATE_IDS
                    .iter()
                    .map(|gate_id| ResourceStage3CandidateGate {
                        gate_id: (*gate_id).to_owned(),
                        status: ResourceStage3GateStatus::Passed,
                        summary: "checked".to_owned(),
                        checked_at_unix_ms: 10,
                    })
                    .collect(),
                unresolved_effect_count: 0,
                candidate_id: "candidate-1".to_owned(),
                pending_id: "pending-1".to_owned(),
                review_summary: "whole file test corpus".to_owned(),
                now_unix_ms: 10,
            })
            .expect("candidate submission")
    }

    fn review_command(
        decision_id: &str,
        decision: ResourceStage3ReviewDecision,
    ) -> DecideStage3ReviewCommand {
        DecideStage3ReviewCommand {
            owner_id: "owner-1".to_owned(),
            pending_id: "pending-1".to_owned(),
            expected_revision: 1,
            expected_draft_revision: 0,
            expected_decision_revision: 0,
            expected_publication_revision: 0,
            decision_id: decision_id.to_owned(),
            decision,
            reason_code: "reviewed".to_owned(),
            note: String::new(),
            decided_by: "reviewer-1".to_owned(),
            now_unix_ms: 11,
        }
    }

    #[test]
    fn deterministic_text_preparation_enforces_frozen_source_and_text_gate() {
        let bytes = b"# Heading\r\nA paragraph.";
        let service = Stage3KnowledgeBaseService::new(FakeStore::default());
        let prepared = service
            .prepare_text_source(
                &session(ResourceStage3SessionState::Reading, bytes),
                "book.txt",
                bytes,
                "artifact-normalized",
                1024,
            )
            .expect("prepared text");
        assert_eq!(prepared.decoded.text, "# Heading\nA paragraph.");
        assert!(!prepared.structure.chunks.is_empty());

        let error = service
            .prepare_text_source(
                &session(ResourceStage3SessionState::Reading, bytes),
                "book.pdf",
                bytes,
                "artifact-normalized",
                1024,
            )
            .expect_err("PDF is not a Stage 3 v1 source");
        assert_eq!(error.kind(), Stage3ServiceErrorKind::UnsupportedFileType);
    }

    #[test]
    fn unsupported_preflight_is_durable_and_readable_through_session_status() {
        let mut queued = session(ResourceStage3SessionState::Queued, b"plain text");
        queued.operation_ordinal = 0;
        queued.revision = 1;
        queued.updated_at_unix_ms = 1;
        let service = Stage3KnowledgeBaseService::new(FakeStore::with_session(queued.clone()));
        let preflight = service
            .advance_session(
                &queued.owner_id,
                &queued.session_id,
                queued.revision,
                ResourceStage3SessionState::Preflight,
                None,
                2,
            )
            .expect("preflight");
        let unsupported = service
            .advance_session(
                &preflight.owner_id,
                &preflight.session_id,
                preflight.revision,
                ResourceStage3SessionState::Unsupported,
                Some(yichen_contracts::RESOURCE_STAGE3_UNSUPPORTED_FILE_TYPE_CODE.to_owned()),
                3,
            )
            .expect("unsupported closure");

        assert_eq!(
            service
                .session_status(&unsupported.owner_id, &unsupported.session_id)
                .expect("terminal status"),
            unsupported
        );
    }

    #[test]
    fn source_session_and_baseline_builders_remove_desktop_magic_constants() {
        let bytes = b"# Ethics\nPhilosophy asks how people should live.";
        let prepared_source = prepare_stage3_source_ref(
            PrepareStage3SourceRefRequest {
                owner_id: "owner-1".to_owned(),
                workspace_id: None,
                entry_id: "entry-1".to_owned(),
                resource_id: 1,
                subject: yichen_contracts::ResourceStage3Subject::Resource,
                credential_revision: 1,
                boundary_kind: ResourceBoundaryKind::SingleFile,
                primary_entry_ref: "book.txt".to_owned(),
                controlled_file_reference_id: "file-ref-1".to_owned(),
                modified_at_unix_ms: 1,
            },
            bytes,
            1024,
        )
        .expect("prepared source");
        let queued = prepare_stage3_session(PrepareStage3SessionRequest {
            session_id: "session-built".to_owned(),
            generation: 1,
            source: prepared_source.source,
            selection: stage3_default_start_selection(),
            now_unix_ms: 1,
        })
        .expect("seeded session");
        assert_eq!(queued.read_pipeline, stage3_direct_text_pipeline_binding());
        assert_eq!(
            queued.rag_pipeline,
            Some(stage3_deterministic_rag_pipeline_binding())
        );
        assert_eq!(
            queued.prompt_bundle_sha256,
            stage3_tool_prompt_bundle_sha256()
        );

        let mut analyzing = queued;
        for (next, now) in [
            (ResourceStage3SessionState::Preflight, 2),
            (ResourceStage3SessionState::Reading, 3),
            (ResourceStage3SessionState::Cleaning, 4),
            (ResourceStage3SessionState::Structuring, 5),
            (ResourceStage3SessionState::Analyzing, 6),
        ] {
            analyzing = advance_stage3_session(&analyzing, analyzing.revision, next, None, now)
                .expect("baseline transition");
        }
        let baseline = build_stage3_deterministic_baseline(&analyzing, bytes, 1024, 8)
            .expect("deterministic baseline");
        let replay = build_stage3_deterministic_baseline(&analyzing, bytes, 1024, 999)
            .expect("deterministic replay");
        assert_eq!(baseline, replay);
        assert!(
            baseline
                .artifacts
                .iter()
                .all(|draft| draft.artifact.created_at_unix_ms == analyzing.created_at_unix_ms)
        );
        assert!(
            baseline
                .artifacts
                .iter()
                .any(|draft| { draft.artifact.kind == ResourceStage3ArtifactKind::Evidence })
        );
        assert!(baseline.nodes.iter().any(|node| node.node.retrievable));
        let semantic_prompt =
            build_stage3_tool_prompt(ResourceStage3ToolMode::SemanticAuthoring, &analyzing)
                .expect("frozen semantic prompt");
        assert!(semantic_prompt.contains("cited node IDs"));
        assert!(semantic_prompt.contains("resource_stage3_write"));
        assert!(semantic_prompt.contains("upsert_semantic_records"));
        assert!(!semantic_prompt.contains("base_revision"));
        assert!(!semantic_prompt.contains("current_revision"));
        assert!(!semantic_prompt.contains("operation_id"));
        assert!(semantic_prompt.contains("kind=finalize"));
        assert!(semantic_prompt.starts_with("Execute the following task:\n"));
        assert!(!semantic_prompt.contains("Session:"));
        assert!(!semantic_prompt.contains("Source fence:"));

        let service = Stage3KnowledgeBaseService::new(FakeStore::with_session(analyzing.clone()));
        let staging = Stage3PreReviewMaterialStagingRequest {
            expected_session_revision: analyzing.revision,
            analyzing_session: analyzing.clone(),
            artifacts: baseline.artifact_refs(),
            nodes: baseline.nodes.clone(),
        };
        let staged = service
            .stage_pre_review_materials(&staging)
            .expect("analyzing materials are visible to Workbench");
        assert_eq!(staged.node_count, baseline.nodes.len() as u64);
        assert_eq!(
            staged,
            service
                .stage_pre_review_materials(&staging)
                .expect("exact material staging replay")
        );
        let validating = service
            .advance_session(
                &analyzing.owner_id,
                &analyzing.session_id,
                analyzing.revision,
                ResourceStage3SessionState::Validating,
                None,
                7,
            )
            .expect("verification state");
        let verification_prompt =
            build_stage3_tool_prompt(ResourceStage3ToolMode::Verification, &validating)
                .expect("frozen verification prompt");
        assert!(verification_prompt.contains("every record"));
        assert!(verification_prompt.contains("resource_stage3_write"));
        assert!(verification_prompt.contains("upsert_verification_records"));
        assert!(!verification_prompt.contains("base_revision"));
        assert!(!verification_prompt.contains("current_revision"));
        assert!(!verification_prompt.contains("operation_id"));
        assert!(verification_prompt.contains("kind=finalize"));
        let error = service
            .submit_candidate_for_review(SubmitStage3CandidateCommand {
                expected_session_revision: validating.revision,
                validating_session: validating,
                artifacts: baseline.artifact_refs(),
                nodes: baseline.nodes,
                gates: baseline.gates,
                unresolved_effect_count: 0,
                candidate_id: "candidate-built".to_owned(),
                pending_id: "pending-built".to_owned(),
                review_summary: "deterministic baseline".to_owned(),
                now_unix_ms: 9,
            })
            .expect_err("deterministic baseline cannot bypass Workbench analysis");
        assert_eq!(error.kind(), Stage3ServiceErrorKind::Integrity);
    }

    #[test]
    fn frozen_stage3_v1_session_keeps_its_prompt_binding_during_resume() {
        let mut legacy = session(ResourceStage3SessionState::Analyzing, b"legacy");
        legacy.prompt_bundle_sha256 = stage3_tool_prompt_bundle_sha256();
        legacy.tool_package_version =
            yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION.to_string();
        legacy.tool_package_sha256 =
            yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST.to_owned();
        let prompt = build_stage3_tool_prompt(ResourceStage3ToolMode::SemanticAuthoring, &legacy)
            .expect("frozen v1 session remains resumable");
        assert!(prompt.contains("resource_stage3_write"));
    }

    #[test]
    fn candidate_review_publication_and_lexical_query_form_a_real_test_only_loop() {
        let store = FakeStore::with_session(session(
            ResourceStage3SessionState::Validating,
            b"philosophy and ethics",
        ));
        let service = Stage3KnowledgeBaseService::new(store);
        let submission = submit(&service);
        assert_eq!(
            submission.review.candidate.state,
            ResourceStage3CandidateState::ReadyForReview
        );

        let outcome = service
            .decide_review(review_command(
                "decision-1",
                ResourceStage3ReviewDecision::PublishTestCorpus,
            ))
            .expect("publish test corpus");
        let corpus = outcome.corpus.expect("published corpus");
        assert_eq!(corpus.corpus_id, "stage3-test-resource-1");
        assert_eq!(corpus.root_artifact_id, "artifact-retrieval");
        assert!(!corpus.default_query_enabled);

        let result = service
            .query_test_corpus(
                &ResourceStage3QueryRequest {
                    owner_id: "owner-1".to_owned(),
                    namespace: ResourceStage3QueryNamespace::Test,
                    corpus_id: Some("stage3-test-resource-1".to_owned()),
                    query: "philosophy".to_owned(),
                    top_k: 5,
                    include_source_preview: true,
                },
                12,
            )
            .expect("lexical query");
        assert_eq!(result.projection_id, "stage3.lexical.v1");
        assert_eq!(result.hits.len(), 1);
        assert!(result.hits[0].preview.contains("philosophy"));
    }

    #[test]
    fn returned_review_never_creates_a_corpus() {
        let store = FakeStore::with_session(session(
            ResourceStage3SessionState::Validating,
            b"philosophy and ethics",
        ));
        let service = Stage3KnowledgeBaseService::new(store);
        submit(&service);
        let outcome = service
            .decide_review(DecideStage3ReviewCommand {
                reason_code: "needs_revision".to_owned(),
                note: "split headings again".to_owned(),
                ..review_command(
                    "decision-return",
                    ResourceStage3ReviewDecision::ReturnForNewGeneration,
                )
            })
            .expect("return review");
        assert!(outcome.corpus.is_none());
        let replacement = outcome
            .replacement_session
            .expect("repository-created replacement session");
        assert_eq!(replacement.generation, 2);
        assert_eq!(
            replacement.source,
            session(
                ResourceStage3SessionState::Validating,
                b"philosophy and ethics"
            )
            .source
        );
        assert_eq!(replacement.state, ResourceStage3SessionState::Queued);
        assert_eq!(
            service
                .store()
                .state
                .lock()
                .expect("fake lock")
                .session
                .as_ref()
                .expect("prior session")
                .state,
            ResourceStage3SessionState::ReadyForReview
        );
        assert!(
            service
                .store()
                .state
                .lock()
                .expect("fake lock")
                .corpus
                .is_none()
        );
    }

    #[test]
    fn exact_review_replay_is_idempotent_but_payload_drift_conflicts() {
        let store = FakeStore::with_session(session(
            ResourceStage3SessionState::Validating,
            b"philosophy and ethics",
        ));
        let service = Stage3KnowledgeBaseService::new(store);
        submit(&service);
        let command = review_command(
            "decision-replay",
            ResourceStage3ReviewDecision::PublishTestCorpus,
        );
        let first = service
            .decide_review(command.clone())
            .expect("first publication");
        let replay = service
            .decide_review(command.clone())
            .expect("exact replay");
        assert_eq!(first, replay);
        assert_eq!(
            service
                .store()
                .state
                .lock()
                .expect("fake lock")
                .decision_commit_count,
            1
        );

        let error = service
            .decide_review(DecideStage3ReviewCommand {
                note: "changed after commit".to_owned(),
                ..command
            })
            .expect_err("same decision identity with drift must conflict");
        assert_eq!(error.kind(), Stage3ServiceErrorKind::RevisionConflict);
    }

    #[test]
    fn common_review_full_header_cas_rejects_a_stale_publication_revision() {
        let store = FakeStore::with_session(session(
            ResourceStage3SessionState::Validating,
            b"philosophy and ethics",
        ));
        let service = Stage3KnowledgeBaseService::new(store);
        submit(&service);
        let error = service
            .decide_review(DecideStage3ReviewCommand {
                expected_publication_revision: 1,
                ..review_command("decision-stale", ResourceStage3ReviewDecision::Reject)
            })
            .expect_err("stale common publication revision");
        assert_eq!(error.kind(), Stage3ServiceErrorKind::RevisionConflict);
        assert_eq!(
            service
                .store()
                .state
                .lock()
                .expect("fake lock")
                .decision_commit_count,
            0
        );
    }

    #[test]
    fn concurrent_exact_decisions_commit_once_and_return_one_corpus() {
        let store = FakeStore::with_session(session(
            ResourceStage3SessionState::Validating,
            b"philosophy and ethics",
        ));
        let setup = Stage3KnowledgeBaseService::new(store.clone());
        submit(&setup);
        let command = review_command(
            "decision-concurrent",
            ResourceStage3ReviewDecision::PublishTestCorpus,
        );
        let left_store = store.clone();
        let left_command = command.clone();
        let left = std::thread::spawn(move || {
            Stage3KnowledgeBaseService::new(left_store).decide_review(left_command)
        });
        let right = std::thread::spawn(move || {
            Stage3KnowledgeBaseService::new(store).decide_review(command)
        });
        let left = left.join().expect("left thread").expect("left decision");
        let right = right.join().expect("right thread").expect("right decision");
        assert_eq!(left, right);
        assert_eq!(
            setup
                .store()
                .state
                .lock()
                .expect("fake lock")
                .decision_commit_count,
            1
        );
    }

    #[test]
    fn service_lists_owner_scoped_resumable_sessions_with_a_bounded_request() {
        let expected = session(ResourceStage3SessionState::Reading, b"resume me");
        let service = Stage3KnowledgeBaseService::new(FakeStore::with_session(expected.clone()));

        assert_eq!(
            service
                .list_resumable_sessions("owner-1", 25)
                .expect("resumable sessions"),
            vec![expected]
        );
        assert_eq!(
            service
                .store()
                .state
                .lock()
                .expect("fake lock")
                .last_resumable_list_request,
            Some(("owner-1".to_owned(), 25))
        );
    }

    #[test]
    fn service_maps_an_invalid_resumable_session_limit() {
        let service = Stage3KnowledgeBaseService::new(FakeStore::default());
        let error = service
            .list_resumable_sessions("owner-1", 201)
            .expect_err("limits above the repository bound are rejected");
        assert_eq!(error.kind(), Stage3ServiceErrorKind::InvalidInput);
        assert_eq!(error.code(), "resource.stage3.storage.invalid_input");
    }
}
