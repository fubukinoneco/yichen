use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceStage3ArtifactKind, ResourceStage3ArtifactRef, ResourceStage3Node,
    ResourceStage3NodeKind, ResourceStage3SemanticRecord, ResourceStage3SemanticRecordKind,
    ResourceStage3Session, ResourceStage3SessionState, ResourceStage3ToolDraft,
    ResourceStage3ToolMode, ResourceStage3VerificationRecord, ResourceStage3VerificationVerdict,
    resource_stage3_tool_package_binding_is_supported,
};

use super::{Stage3DomainError, Stage3DomainErrorKind};
use crate::stage3_storage::Stage3StoredNode;

const STAGE3_ANALYSIS_SCHEMA_ID: &str = "yichen.stage3.analysis";
const STAGE3_ANALYSIS_SCHEMA_VERSION: u64 = 1;

/// Host-selected identity for the managed analysis artifact. The model never
/// supplies storage coordinates, paths, or content digests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3AnalysisArtifactTarget {
    pub artifact_id: String,
    pub managed_ref: String,
    pub created_at_unix_ms: u64,
}

pub fn prepare_stage3_analysis_artifact_target(
    session: &ResourceStage3Session,
) -> Result<Stage3AnalysisArtifactTarget, Stage3DomainError> {
    session
        .validate()
        .map_err(|_| integrity("Stage 3 session contract is invalid"))?;
    let identity = sha256_hex(session.session_id.as_bytes());
    let artifact_id = format!("stage3-{}-analysis", &identity[..20]);
    Ok(Stage3AnalysisArtifactTarget {
        managed_ref: format!("managed-{artifact_id}"),
        artifact_id,
        created_at_unix_ms: session.created_at_unix_ms,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3AnalysisArtifactDraft {
    pub artifact: ResourceStage3ArtifactRef,
    pub bytes: Vec<u8>,
}

/// Pure result of merging a finalized authoring and verification pair. The
/// returned node set contains the validated staged nodes plus the supported
/// semantic nodes; candidate, review, and corpus state are deliberately absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3WorkbenchEnrichment {
    pub analysis_artifact: Stage3AnalysisArtifactDraft,
    pub enriched_nodes: Vec<Stage3StoredNode>,
    pub unresolved_effect_count: u64,
}

/// Builds the deterministic Stage 3 analysis projection from frozen Workbench
/// drafts. Only verification records with a `Supported` verdict contribute
/// semantic text or nodes.
pub fn build_stage3_workbench_enrichment(
    session: &ResourceStage3Session,
    semantic_authoring: &ResourceStage3ToolDraft,
    verification: &ResourceStage3ToolDraft,
    staged_artifacts: &[ResourceStage3ArtifactRef],
    staged_nodes: &[Stage3StoredNode],
    target: Stage3AnalysisArtifactTarget,
) -> Result<Stage3WorkbenchEnrichment, Stage3DomainError> {
    validate_frozen_bindings(session, semantic_authoring, verification)?;

    let artifacts = validate_staged_artifacts(session, staged_artifacts, &target)?;
    let evidence_artifact_id = select_evidence_artifact(&artifacts)?;
    let node_map = validate_staged_nodes(session, &artifacts, staged_nodes)?;
    let semantic_records = index_semantic_records(semantic_authoring, &node_map)?;
    let verification_records = index_verification_records(verification, &node_map)?;
    require_verification_coverage(&semantic_records, &verification_records)?;

    let mut supported = Vec::new();
    let mut unresolved_effect_count = 0_u64;
    for (record_id, semantic) in &semantic_records {
        let verified = verification_records
            .get(record_id)
            .ok_or_else(|| integrity("verification coverage changed during enrichment"))?;
        match verified.verdict {
            ResourceStage3VerificationVerdict::Supported => {
                supported.push(build_supported_record(
                    session,
                    semantic_authoring,
                    semantic,
                    verified,
                )?);
            }
            ResourceStage3VerificationVerdict::NeedsRevision
            | ResourceStage3VerificationVerdict::Rejected => {
                unresolved_effect_count = unresolved_effect_count
                    .checked_add(1)
                    .ok_or_else(|| integrity("unresolved effect count overflowed"))?;
            }
        }
    }

    let payload = Stage3AnalysisPayload {
        schema_id: STAGE3_ANALYSIS_SCHEMA_ID,
        schema_version: STAGE3_ANALYSIS_SCHEMA_VERSION,
        session_id: &session.session_id,
        resource_id: session.resource_id,
        generation: session.generation,
        source_fence_sha256: &session.source.source_fence_sha256,
        tool_package_sha256: &session.tool_package_sha256,
        semantic_draft_id: &semantic_authoring.draft_id,
        semantic_final_digest: semantic_authoring
            .final_digest
            .as_deref()
            .ok_or_else(|| integrity("semantic authoring is not finalized"))?,
        verification_draft_id: &verification.draft_id,
        verification_final_digest: verification
            .final_digest
            .as_deref()
            .ok_or_else(|| integrity("verification is not finalized"))?,
        source_artifact_id: evidence_artifact_id,
        unresolved_effect_count,
        records: &supported,
    };
    let bytes = serde_json::to_vec(&payload)
        .map_err(|_| integrity("analysis artifact could not be serialized"))?;
    let artifact = ResourceStage3ArtifactRef {
        artifact_id: target.artifact_id,
        session_id: session.session_id.clone(),
        generation: session.generation,
        kind: ResourceStage3ArtifactKind::Analysis,
        schema_id: STAGE3_ANALYSIS_SCHEMA_ID.to_owned(),
        schema_version: STAGE3_ANALYSIS_SCHEMA_VERSION,
        content_sha256: sha256_hex(&bytes),
        byte_length: bytes.len() as u64,
        record_count: supported.len() as u64,
        managed_ref: target.managed_ref,
        source_artifact_id: Some(evidence_artifact_id.to_owned()),
        created_at_unix_ms: target.created_at_unix_ms,
    };
    artifact
        .validate()
        .map_err(|_| validation("managed analysis artifact identity is invalid"))?;

    let mut enriched_nodes = staged_nodes.to_vec();
    enriched_nodes.sort_by(|left, right| {
        left.node
            .ordinal
            .cmp(&right.node.ordinal)
            .then_with(|| left.node.node_id.cmp(&right.node.node_id))
    });
    let first_semantic_ordinal = enriched_nodes
        .iter()
        .map(|stored| stored.node.ordinal)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| integrity("semantic node ordinal overflowed"))?;
    let existing_node_ids = enriched_nodes
        .iter()
        .map(|stored| stored.node.node_id.clone())
        .collect::<BTreeSet<_>>();
    for (offset, record) in supported.iter().enumerate() {
        if existing_node_ids.contains(record.semantic_node_id.as_str()) {
            return Err(integrity(
                "semantic node identity collides with a staged node",
            ));
        }
        let anchor = node_map
            .get(record.node_id.as_str())
            .ok_or_else(|| integrity("semantic anchor node disappeared"))?;
        let ordinal = first_semantic_ordinal
            .checked_add(offset as u64)
            .ok_or_else(|| integrity("semantic node ordinal overflowed"))?;
        let node = ResourceStage3Node {
            node_id: record.semantic_node_id.clone(),
            session_id: session.session_id.clone(),
            parent_node_id: Some(record.node_id.clone()),
            kind: ResourceStage3NodeKind::Retrieval,
            ordinal,
            title: None,
            source_locator: anchor.node.source_locator.clone(),
            body_artifact_id: artifact.artifact_id.clone(),
            body_sha256: record.statement_sha256.clone(),
            analysis_revision: Some(semantic_authoring.revision),
            retrievable: true,
        };
        node.validate()
            .map_err(|_| integrity("generated semantic node is invalid"))?;
        enriched_nodes.push(Stage3StoredNode {
            node,
            text: Some(record.statement.clone()),
        });
    }

    Ok(Stage3WorkbenchEnrichment {
        analysis_artifact: Stage3AnalysisArtifactDraft { artifact, bytes },
        enriched_nodes,
        unresolved_effect_count,
    })
}

fn validate_frozen_bindings(
    session: &ResourceStage3Session,
    semantic: &ResourceStage3ToolDraft,
    verification: &ResourceStage3ToolDraft,
) -> Result<(), Stage3DomainError> {
    session
        .validate()
        .map_err(|_| integrity("Stage 3 session contract is invalid"))?;
    semantic
        .validate()
        .map_err(|_| integrity("semantic authoring draft contract is invalid"))?;
    verification
        .validate()
        .map_err(|_| integrity("verification draft contract is invalid"))?;
    if session.state != ResourceStage3SessionState::Validating {
        return Err(Stage3DomainError::invalid_state(
            "Workbench enrichment requires a validating Stage 3 session",
        ));
    }
    if !resource_stage3_tool_package_binding_is_supported(
        &session.tool_package_id,
        &session.tool_package_version,
        &session.tool_package_sha256,
    ) {
        return Err(integrity(
            "session is not bound to the installed Stage 3 package",
        ));
    }
    if semantic.mode != ResourceStage3ToolMode::SemanticAuthoring
        || verification.mode != ResourceStage3ToolMode::Verification
        || !semantic.finalized
        || !verification.finalized
        || semantic.parent_draft_id.is_some()
        || verification.parent_draft_id.as_deref() != Some(semantic.draft_id.as_str())
    {
        return Err(integrity(
            "authoring and verification drafts are not an exact finalized parent pair",
        ));
    }
    for draft in [semantic, verification] {
        if draft.owner_id != session.owner_id
            || draft.session_id != session.session_id
            || draft.resource_id != session.resource_id
            || draft.generation != session.generation
            || draft.source_fence_sha256 != session.source.source_fence_sha256
            || draft.tool_package_sha256 != session.tool_package_sha256
        {
            return Err(integrity(
                "Workbench draft binding drifted from the Stage 3 session",
            ));
        }
    }
    let expected_semantic_digest = final_digest_for_draft(semantic, None)?;
    if semantic.final_digest.as_deref() != Some(expected_semantic_digest.as_str()) {
        return Err(integrity(
            "semantic authoring final digest does not bind its records",
        ));
    }
    let expected_verification_digest = final_digest_for_draft(verification, Some(semantic))?;
    if verification.final_digest.as_deref() != Some(expected_verification_digest.as_str()) {
        return Err(integrity(
            "verification final digest does not bind its parent and records",
        ));
    }
    Ok(())
}

fn validate_staged_artifacts<'a>(
    session: &ResourceStage3Session,
    artifacts: &'a [ResourceStage3ArtifactRef],
    target: &Stage3AnalysisArtifactTarget,
) -> Result<BTreeMap<&'a str, &'a ResourceStage3ArtifactRef>, Stage3DomainError> {
    let mut indexed = BTreeMap::new();
    let mut managed_refs = BTreeSet::new();
    for artifact in artifacts {
        artifact
            .validate()
            .map_err(|_| integrity("staged artifact contract is invalid"))?;
        if artifact.session_id != session.session_id || artifact.generation != session.generation {
            return Err(integrity(
                "staged artifact binding drifted from the session",
            ));
        }
        if indexed
            .insert(artifact.artifact_id.as_str(), artifact)
            .is_some()
            || !managed_refs.insert(artifact.managed_ref.as_str())
        {
            return Err(integrity("staged artifacts contain duplicate identities"));
        }
    }
    if indexed.is_empty()
        || indexed.contains_key(target.artifact_id.as_str())
        || managed_refs.contains(target.managed_ref.as_str())
        || target.created_at_unix_ms != session.created_at_unix_ms
    {
        return Err(validation(
            "managed analysis artifact identity collides with staged material",
        ));
    }
    for artifact in artifacts {
        if let Some(source_id) = artifact.source_artifact_id.as_deref()
            && !indexed.contains_key(source_id)
        {
            return Err(integrity("staged artifact source lineage is incomplete"));
        }
    }
    Ok(indexed)
}

fn select_evidence_artifact<'a>(
    artifacts: &'a BTreeMap<&str, &'a ResourceStage3ArtifactRef>,
) -> Result<&'a str, Stage3DomainError> {
    let mut evidence = artifacts
        .values()
        .filter(|artifact| artifact.kind == ResourceStage3ArtifactKind::Evidence);
    let artifact_id = evidence
        .next()
        .map(|artifact| artifact.artifact_id.as_str())
        .ok_or_else(|| integrity("staged material has no evidence artifact"))?;
    if evidence.next().is_some() {
        return Err(integrity(
            "staged material has more than one evidence artifact",
        ));
    }
    Ok(artifact_id)
}

fn validate_staged_nodes<'a>(
    session: &ResourceStage3Session,
    artifacts: &BTreeMap<&str, &ResourceStage3ArtifactRef>,
    nodes: &'a [Stage3StoredNode],
) -> Result<BTreeMap<&'a str, &'a Stage3StoredNode>, Stage3DomainError> {
    let mut indexed = BTreeMap::new();
    for stored in nodes {
        stored
            .node
            .validate()
            .map_err(|_| integrity("staged node contract is invalid"))?;
        if stored.node.session_id != session.session_id
            || !artifacts.contains_key(stored.node.body_artifact_id.as_str())
            || (stored.node.retrievable && stored.text.is_none())
        {
            return Err(integrity("staged node binding or body is incomplete"));
        }
        if let Some(text) = stored.text.as_deref() {
            if text.is_empty() || sha256_hex(text.as_bytes()) != stored.node.body_sha256 {
                return Err(integrity("staged node text does not match its body digest"));
            }
        }
        if indexed
            .insert(stored.node.node_id.as_str(), stored)
            .is_some()
        {
            return Err(integrity("staged nodes contain duplicate identities"));
        }
    }
    if indexed.is_empty() {
        return Err(integrity("Stage 3 enrichment requires staged source nodes"));
    }
    for stored in nodes {
        if let Some(parent_id) = stored.node.parent_node_id.as_deref()
            && !indexed.contains_key(parent_id)
        {
            return Err(integrity("staged node parent lineage is incomplete"));
        }
    }
    Ok(indexed)
}

fn index_semantic_records<'a>(
    draft: &'a ResourceStage3ToolDraft,
    nodes: &BTreeMap<&str, &Stage3StoredNode>,
) -> Result<BTreeMap<&'a str, &'a ResourceStage3SemanticRecord>, Stage3DomainError> {
    let mut indexed = BTreeMap::new();
    for record in &draft.semantic_records {
        if !nodes.contains_key(record.node_id.as_str())
            || record
                .evidence_node_ids
                .iter()
                .any(|node_id| !nodes.contains_key(node_id.as_str()))
        {
            return Err(integrity("semantic record source lineage is incomplete"));
        }
        if indexed.insert(record.record_id.as_str(), record).is_some() {
            return Err(integrity("semantic records contain duplicate identities"));
        }
    }
    if indexed.is_empty() {
        return Err(integrity(
            "finalized semantic authoring contains no records",
        ));
    }
    Ok(indexed)
}

fn index_verification_records<'a>(
    draft: &'a ResourceStage3ToolDraft,
    nodes: &BTreeMap<&str, &Stage3StoredNode>,
) -> Result<BTreeMap<&'a str, &'a ResourceStage3VerificationRecord>, Stage3DomainError> {
    let mut indexed = BTreeMap::new();
    for record in &draft.verification_records {
        if record
            .evidence_node_ids
            .iter()
            .any(|node_id| !nodes.contains_key(node_id.as_str()))
        {
            return Err(integrity(
                "verification record source lineage is incomplete",
            ));
        }
        if indexed
            .insert(record.semantic_record_id.as_str(), record)
            .is_some()
        {
            return Err(integrity(
                "verification contains more than one verdict for a semantic record",
            ));
        }
    }
    Ok(indexed)
}

fn require_verification_coverage(
    semantic: &BTreeMap<&str, &ResourceStage3SemanticRecord>,
    verification: &BTreeMap<&str, &ResourceStage3VerificationRecord>,
) -> Result<(), Stage3DomainError> {
    if semantic.len() != verification.len()
        || semantic.keys().copied().collect::<BTreeSet<_>>()
            != verification.keys().copied().collect::<BTreeSet<_>>()
    {
        return Err(integrity(
            "verification must cover every semantic record exactly once",
        ));
    }
    Ok(())
}

fn build_supported_record(
    session: &ResourceStage3Session,
    semantic_draft: &ResourceStage3ToolDraft,
    semantic: &ResourceStage3SemanticRecord,
    verification: &ResourceStage3VerificationRecord,
) -> Result<Stage3SupportedAnalysisRecord, Stage3DomainError> {
    let mut semantic_evidence_node_ids = semantic.evidence_node_ids.clone();
    semantic_evidence_node_ids.sort();
    semantic_evidence_node_ids.dedup();
    let mut verification_evidence_node_ids = verification.evidence_node_ids.clone();
    verification_evidence_node_ids.sort();
    verification_evidence_node_ids.dedup();
    let statement_sha256 = sha256_hex(semantic.statement.as_bytes());
    let identity = Stage3SemanticNodeIdentity {
        schema_version: 1,
        session_id: &session.session_id,
        generation: session.generation,
        source_fence_sha256: &session.source.source_fence_sha256,
        record_id: &semantic.record_id,
        node_id: &semantic.node_id,
        record_kind: semantic.record_kind,
        statement_sha256: &statement_sha256,
        semantic_evidence_node_ids: &semantic_evidence_node_ids,
        verification_id: &verification.verification_id,
        verification_evidence_node_ids: &verification_evidence_node_ids,
    };
    let identity_bytes = serde_json::to_vec(&identity)
        .map_err(|_| integrity("semantic node identity could not be serialized"))?;
    let semantic_node_id = format!(
        "stage3-analysis-node-{}",
        &sha256_hex(&identity_bytes)[..24]
    );
    Ok(Stage3SupportedAnalysisRecord {
        record_id: semantic.record_id.clone(),
        node_id: semantic.node_id.clone(),
        record_kind: semantic.record_kind,
        statement: semantic.statement.clone(),
        statement_sha256,
        semantic_evidence_node_ids,
        verification_id: verification.verification_id.clone(),
        verification_note: verification.note.clone(),
        verification_evidence_node_ids,
        semantic_node_id,
        analysis_revision: semantic_draft.revision,
    })
}

fn final_digest_for_draft(
    draft: &ResourceStage3ToolDraft,
    parent: Option<&ResourceStage3ToolDraft>,
) -> Result<String, Stage3DomainError> {
    match draft.mode {
        ResourceStage3ToolMode::SemanticAuthoring => digest_json(&Stage3ToolFinalDigestBody {
            schema_version: 1,
            mode: draft.mode,
            session_id: &draft.session_id,
            generation: draft.generation,
            source_fence_sha256: &draft.source_fence_sha256,
            parent_digest: None,
            records: &draft.semantic_records,
        }),
        ResourceStage3ToolMode::Verification => {
            let parent_digest = parent
                .and_then(|value| value.final_digest.as_deref())
                .ok_or_else(|| integrity("verification parent digest is missing"))?;
            digest_json(&Stage3ToolFinalDigestBody {
                schema_version: 1,
                mode: draft.mode,
                session_id: &draft.session_id,
                generation: draft.generation,
                source_fence_sha256: &draft.source_fence_sha256,
                parent_digest: Some(parent_digest),
                records: &draft.verification_records,
            })
        }
    }
}

fn digest_json(value: &impl Serialize) -> Result<String, Stage3DomainError> {
    serde_json::to_vec(value)
        .map(|bytes| sha256_hex(&bytes))
        .map_err(|_| integrity("finalized draft digest could not be recomputed"))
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

#[derive(Serialize)]
struct Stage3AnalysisPayload<'a> {
    schema_id: &'static str,
    schema_version: u64,
    session_id: &'a str,
    resource_id: u64,
    generation: u64,
    source_fence_sha256: &'a str,
    tool_package_sha256: &'a str,
    semantic_draft_id: &'a str,
    semantic_final_digest: &'a str,
    verification_draft_id: &'a str,
    verification_final_digest: &'a str,
    source_artifact_id: &'a str,
    unresolved_effect_count: u64,
    records: &'a [Stage3SupportedAnalysisRecord],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Stage3SupportedAnalysisRecord {
    record_id: String,
    node_id: String,
    record_kind: ResourceStage3SemanticRecordKind,
    statement: String,
    statement_sha256: String,
    semantic_evidence_node_ids: Vec<String>,
    verification_id: String,
    verification_note: String,
    verification_evidence_node_ids: Vec<String>,
    semantic_node_id: String,
    analysis_revision: u64,
}

#[derive(Serialize)]
struct Stage3SemanticNodeIdentity<'a> {
    schema_version: u16,
    session_id: &'a str,
    generation: u64,
    source_fence_sha256: &'a str,
    record_id: &'a str,
    node_id: &'a str,
    record_kind: ResourceStage3SemanticRecordKind,
    statement_sha256: &'a str,
    semantic_evidence_node_ids: &'a [String],
    verification_id: &'a str,
    verification_evidence_node_ids: &'a [String],
}

fn validation(message: impl Into<String>) -> Stage3DomainError {
    Stage3DomainError::new(
        Stage3DomainErrorKind::Validation,
        "resource.stage3.enrichment_invalid",
        message,
    )
}

fn integrity(message: impl Into<String>) -> Stage3DomainError {
    Stage3DomainError::integrity(message)
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST, RESOURCE_STAGE3_TOOL_PACKAGE_ID,
        RESOURCE_STAGE3_TOOL_PACKAGE_VERSION, ResourceBoundaryKind, ResourceStage3CandidateGate,
        ResourceStage3CandidateState, ResourceStage3ContentScope, ResourceStage3GateStatus,
        ResourceStage3PipelineBinding, ResourceStage3ReviewDecision,
        ResourceStage3ReviewDecisionRecord, ResourceStage3SourceEncoding,
        ResourceStage3SourceLocator, ResourceStage3SourceRef, ResourceStage3ToolOperationReceipt,
    };

    fn fixture_session() -> ResourceStage3Session {
        let mut source = ResourceStage3SourceRef {
            owner_id: "owner-stage3".to_owned(),
            workspace_id: Some("workspace-stage3".to_owned()),
            entry_id: "entry-stage3".to_owned(),
            resource_id: 41,
            subject: yichen_contracts::ResourceStage3Subject::Resource,
            credential_revision: 1,
            boundary_kind: ResourceBoundaryKind::SingleFile,
            primary_entry_ref: "books/example.txt".to_owned(),
            controlled_file_reference_id: "controlled-stage3-source".to_owned(),
            content_scope: ResourceStage3ContentScope::WholeFile,
            byte_length: 64,
            modified_at_unix_ms: 10,
            content_sha256: "a".repeat(64),
            encoding: ResourceStage3SourceEncoding::Utf8,
            decoder_version: "stage3-text-decoder-v1".to_owned(),
            source_fence_sha256: String::new(),
        };
        source.source_fence_sha256 = source.canonical_fence_sha256().expect("source fence");
        ResourceStage3Session {
            session_id: "session-stage3".to_owned(),
            owner_id: source.owner_id.clone(),
            workspace_id: source.workspace_id.clone(),
            resource_id: source.resource_id,
            generation: 2,
            source,
            parser_binding: None,
            read_pipeline: pipeline("read-stage3", 'b'),
            rag_pipeline: Some(pipeline("rag-stage3", 'c')),
            prompt_bundle_sha256: "d".repeat(64),
            tool_package_id: RESOURCE_STAGE3_TOOL_PACKAGE_ID.to_owned(),
            tool_package_version: RESOURCE_STAGE3_TOOL_PACKAGE_VERSION.to_string(),
            tool_package_sha256: RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned(),
            state: ResourceStage3SessionState::Validating,
            operation_ordinal: 7,
            revision: 8,
            last_error_code: None,
            created_at_unix_ms: 10,
            updated_at_unix_ms: 20,
        }
    }

    fn pipeline(id: &str, digest_char: char) -> ResourceStage3PipelineBinding {
        ResourceStage3PipelineBinding {
            pipeline_id: id.to_owned(),
            pipeline_version: 1,
            pipeline_sha256: digest_char.to_string().repeat(64),
        }
    }

    fn fixture_artifacts(session: &ResourceStage3Session) -> Vec<ResourceStage3ArtifactRef> {
        vec![
            artifact(
                session,
                "artifact-original",
                ResourceStage3ArtifactKind::SourceOriginal,
                None,
            ),
            artifact(
                session,
                "artifact-normalized",
                ResourceStage3ArtifactKind::NormalizedText,
                Some("artifact-original"),
            ),
            artifact(
                session,
                "artifact-source-map",
                ResourceStage3ArtifactKind::SourceMap,
                Some("artifact-original"),
            ),
            artifact(
                session,
                "artifact-structure",
                ResourceStage3ArtifactKind::Structure,
                Some("artifact-normalized"),
            ),
            artifact(
                session,
                "artifact-evidence",
                ResourceStage3ArtifactKind::Evidence,
                Some("artifact-structure"),
            ),
            artifact(
                session,
                "artifact-retrieval",
                ResourceStage3ArtifactKind::RetrievalProjection,
                Some("artifact-evidence"),
            ),
        ]
    }

    fn artifact(
        session: &ResourceStage3Session,
        artifact_id: &str,
        kind: ResourceStage3ArtifactKind,
        source_artifact_id: Option<&str>,
    ) -> ResourceStage3ArtifactRef {
        ResourceStage3ArtifactRef {
            artifact_id: artifact_id.to_owned(),
            session_id: session.session_id.clone(),
            generation: session.generation,
            kind,
            schema_id: "yichen.stage3.fixture".to_owned(),
            schema_version: 1,
            content_sha256: "e".repeat(64),
            byte_length: 64,
            record_count: 1,
            managed_ref: format!("managed-{artifact_id}"),
            source_artifact_id: source_artifact_id.map(str::to_owned),
            created_at_unix_ms: 11,
        }
    }

    fn fixture_nodes(session: &ResourceStage3Session) -> Vec<Stage3StoredNode> {
        [
            ("node-a", None, 0, "Alpha source text"),
            ("node-b", Some("node-a"), 1, "Beta source text"),
            ("node-c", Some("node-a"), 2, "Gamma source text"),
        ]
        .into_iter()
        .map(|(node_id, parent, ordinal, text)| Stage3StoredNode {
            node: ResourceStage3Node {
                node_id: node_id.to_owned(),
                session_id: session.session_id.clone(),
                parent_node_id: parent.map(str::to_owned),
                kind: ResourceStage3NodeKind::Section,
                ordinal,
                title: None,
                source_locator: ResourceStage3SourceLocator {
                    normalized_start_byte: ordinal * 10,
                    normalized_end_byte: ordinal * 10 + 9,
                    start_line: ordinal + 1,
                    end_line: ordinal + 1,
                    original_start_byte: Some(ordinal * 10),
                    original_end_byte: Some(ordinal * 10 + 9),
                },
                body_artifact_id: "artifact-normalized".to_owned(),
                body_sha256: sha256_hex(text.as_bytes()),
                analysis_revision: None,
                retrievable: true,
            },
            text: Some(text.to_owned()),
        })
        .collect()
    }

    fn semantic_record(
        record_id: &str,
        node_id: &str,
        statement: &str,
    ) -> ResourceStage3SemanticRecord {
        ResourceStage3SemanticRecord {
            record_id: record_id.to_owned(),
            node_id: node_id.to_owned(),
            record_kind: ResourceStage3SemanticRecordKind::Claim,
            statement: statement.to_owned(),
            evidence_node_ids: vec![node_id.to_owned()],
        }
    }

    fn verification_record(
        record_id: &str,
        semantic_record_id: &str,
        verdict: ResourceStage3VerificationVerdict,
        node_id: &str,
    ) -> ResourceStage3VerificationRecord {
        ResourceStage3VerificationRecord {
            verification_id: record_id.to_owned(),
            semantic_record_id: semantic_record_id.to_owned(),
            verdict,
            note: "checked against the frozen source".to_owned(),
            evidence_node_ids: vec![node_id.to_owned()],
        }
    }

    fn drafts(
        session: &ResourceStage3Session,
        semantics: Vec<ResourceStage3SemanticRecord>,
        verifications: Vec<ResourceStage3VerificationRecord>,
    ) -> (ResourceStage3ToolDraft, ResourceStage3ToolDraft) {
        let mut semantic = draft(
            session,
            "draft-semantic",
            ResourceStage3ToolMode::SemanticAuthoring,
            None,
        );
        semantic.semantic_records = semantics;
        semantic.finalized = true;
        semantic.final_digest =
            Some(final_digest_for_draft(&semantic, None).expect("semantic digest"));

        let mut verification = draft(
            session,
            "draft-verification",
            ResourceStage3ToolMode::Verification,
            Some(&semantic.draft_id),
        );
        verification.verification_records = verifications;
        verification.finalized = true;
        verification.final_digest = Some(
            final_digest_for_draft(&verification, Some(&semantic)).expect("verification digest"),
        );
        (semantic, verification)
    }

    fn draft(
        session: &ResourceStage3Session,
        draft_id: &str,
        mode: ResourceStage3ToolMode,
        parent_draft_id: Option<&str>,
    ) -> ResourceStage3ToolDraft {
        ResourceStage3ToolDraft {
            draft_id: draft_id.to_owned(),
            owner_id: session.owner_id.clone(),
            run_id: format!("run-{draft_id}"),
            session_id: session.session_id.clone(),
            resource_id: session.resource_id,
            generation: session.generation,
            mode,
            parent_draft_id: parent_draft_id.map(str::to_owned),
            source_fence_sha256: session.source.source_fence_sha256.clone(),
            tool_package_sha256: session.tool_package_sha256.clone(),
            bound_ocr_experiment_id: None,
            bound_ocr_source_sha256: None,
            revision: 3,
            finalized: false,
            semantic_records: Vec::new(),
            verification_records: Vec::new(),
            applied_operations: Vec::<ResourceStage3ToolOperationReceipt>::new(),
            final_digest: None,
            expires_at_unix_ms: 50_000,
            created_at_unix_ms: 30,
            updated_at_unix_ms: 40,
        }
    }

    fn target() -> Stage3AnalysisArtifactTarget {
        Stage3AnalysisArtifactTarget {
            artifact_id: "artifact-analysis".to_owned(),
            managed_ref: "managed-artifact-analysis".to_owned(),
            created_at_unix_ms: 10,
        }
    }

    #[test]
    fn frozen_stage3_v1_binding_remains_valid_for_enrichment() {
        let mut session = fixture_session();
        session.tool_package_version =
            yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_VERSION.to_string();
        session.tool_package_sha256 =
            yichen_contracts::RESOURCE_STAGE3_TOOL_PACKAGE_LEGACY_V1_DIGEST.to_owned();
        let artifacts = fixture_artifacts(&session);
        let nodes = fixture_nodes(&session);
        let (semantic, verification) = drafts(
            &session,
            vec![semantic_record(
                "record-a",
                "node-a",
                "A supported legacy statement",
            )],
            vec![verification_record(
                "verify-a",
                "record-a",
                ResourceStage3VerificationVerdict::Supported,
                "node-a",
            )],
        );
        assert!(
            build_stage3_workbench_enrichment(
                &session,
                &semantic,
                &verification,
                &artifacts,
                &nodes,
                target(),
            )
            .is_ok()
        );
    }

    #[test]
    fn supported_records_are_ordered_and_keep_source_lineage() {
        let session = fixture_session();
        let artifacts = fixture_artifacts(&session);
        let nodes = fixture_nodes(&session);
        let (semantic, verification) = drafts(
            &session,
            vec![
                semantic_record("record-b", "node-b", "Second supported statement"),
                semantic_record("record-a", "node-a", "First supported statement"),
            ],
            vec![
                verification_record(
                    "verify-b",
                    "record-b",
                    ResourceStage3VerificationVerdict::Supported,
                    "node-b",
                ),
                verification_record(
                    "verify-a",
                    "record-a",
                    ResourceStage3VerificationVerdict::Supported,
                    "node-a",
                ),
            ],
        );

        let result = build_stage3_workbench_enrichment(
            &session,
            &semantic,
            &verification,
            &artifacts,
            &nodes,
            target(),
        )
        .expect("enrichment");

        assert_eq!(result.unresolved_effect_count, 0);
        assert_eq!(result.analysis_artifact.artifact.record_count, 2);
        assert_eq!(
            result
                .analysis_artifact
                .artifact
                .source_artifact_id
                .as_deref(),
            Some("artifact-evidence")
        );
        let semantic_nodes = &result.enriched_nodes[nodes.len()..];
        assert_eq!(
            semantic_nodes
                .iter()
                .map(|stored| stored.text.as_deref().expect("semantic text"))
                .collect::<Vec<_>>(),
            vec!["First supported statement", "Second supported statement"]
        );
        assert_eq!(
            semantic_nodes[0].node.parent_node_id.as_deref(),
            Some("node-a")
        );
        assert_eq!(
            semantic_nodes[1].node.parent_node_id.as_deref(),
            Some("node-b")
        );
        assert!(semantic_nodes.iter().all(|stored| stored.node.retrievable));
    }

    #[test]
    fn unresolved_verdicts_are_counted_but_never_merged() {
        let session = fixture_session();
        let artifacts = fixture_artifacts(&session);
        let nodes = fixture_nodes(&session);
        let (semantic, verification) = drafts(
            &session,
            vec![
                semantic_record("record-a", "node-a", "Supported statement"),
                semantic_record("record-b", "node-b", "Needs revision statement"),
                semantic_record("record-c", "node-c", "Rejected statement"),
            ],
            vec![
                verification_record(
                    "verify-a",
                    "record-a",
                    ResourceStage3VerificationVerdict::Supported,
                    "node-a",
                ),
                verification_record(
                    "verify-b",
                    "record-b",
                    ResourceStage3VerificationVerdict::NeedsRevision,
                    "node-b",
                ),
                verification_record(
                    "verify-c",
                    "record-c",
                    ResourceStage3VerificationVerdict::Rejected,
                    "node-c",
                ),
            ],
        );

        let result = build_stage3_workbench_enrichment(
            &session,
            &semantic,
            &verification,
            &artifacts,
            &nodes,
            target(),
        )
        .expect("enrichment");
        let payload = String::from_utf8(result.analysis_artifact.bytes).expect("analysis json");

        assert_eq!(result.unresolved_effect_count, 2);
        assert_eq!(result.analysis_artifact.artifact.record_count, 1);
        assert_eq!(result.enriched_nodes.len(), nodes.len() + 1);
        assert!(payload.contains("Supported statement"));
        assert!(!payload.contains("Needs revision statement"));
        assert!(!payload.contains("Rejected statement"));
    }

    #[test]
    fn binding_parent_and_finalize_drift_are_rejected() {
        let session = fixture_session();
        let artifacts = fixture_artifacts(&session);
        let nodes = fixture_nodes(&session);
        let (semantic, verification) = drafts(
            &session,
            vec![semantic_record("record-a", "node-a", "Supported statement")],
            vec![verification_record(
                "verify-a",
                "record-a",
                ResourceStage3VerificationVerdict::Supported,
                "node-a",
            )],
        );

        let mut source_drift = semantic.clone();
        source_drift.source_fence_sha256 = "f".repeat(64);
        assert!(
            build_stage3_workbench_enrichment(
                &session,
                &source_drift,
                &verification,
                &artifacts,
                &nodes,
                target(),
            )
            .is_err()
        );

        let mut parent_drift = verification.clone();
        parent_drift.parent_draft_id = Some("another-parent".to_owned());
        assert!(
            build_stage3_workbench_enrichment(
                &session,
                &semantic,
                &parent_drift,
                &artifacts,
                &nodes,
                target(),
            )
            .is_err()
        );

        let mut not_finalized = verification.clone();
        not_finalized.finalized = false;
        not_finalized.final_digest = None;
        assert!(
            build_stage3_workbench_enrichment(
                &session,
                &semantic,
                &not_finalized,
                &artifacts,
                &nodes,
                target(),
            )
            .is_err()
        );

        let mut digest_drift = verification;
        digest_drift.final_digest = Some("0".repeat(64));
        assert!(
            build_stage3_workbench_enrichment(
                &session,
                &semantic,
                &digest_drift,
                &artifacts,
                &nodes,
                target(),
            )
            .is_err()
        );
    }

    #[test]
    fn repeated_enrichment_has_stable_bytes_and_node_ids() {
        let session = fixture_session();
        let artifacts = fixture_artifacts(&session);
        let nodes = fixture_nodes(&session);
        let (semantic, verification) = drafts(
            &session,
            vec![semantic_record("record-a", "node-a", "Stable statement")],
            vec![verification_record(
                "verify-a",
                "record-a",
                ResourceStage3VerificationVerdict::Supported,
                "node-a",
            )],
        );
        let first = build_stage3_workbench_enrichment(
            &session,
            &semantic,
            &verification,
            &artifacts,
            &nodes,
            target(),
        )
        .expect("first enrichment");
        let mut reversed_artifacts = artifacts.clone();
        reversed_artifacts.reverse();
        let mut reversed_nodes = nodes;
        reversed_nodes.reverse();
        let second = build_stage3_workbench_enrichment(
            &session,
            &semantic,
            &verification,
            &reversed_artifacts,
            &reversed_nodes,
            target(),
        )
        .expect("second enrichment");

        assert_eq!(first.analysis_artifact, second.analysis_artifact);
        assert_eq!(first.enriched_nodes, second.enriched_nodes);
    }

    #[test]
    fn finalized_records_reach_analysis_candidate_test_corpus_and_query() {
        let session = fixture_session();
        let staged_artifacts = fixture_artifacts(&session);
        let staged_nodes = fixture_nodes(&session);
        let (semantic, verification) = drafts(
            &session,
            vec![semantic_record(
                "record-query",
                "node-b",
                "Quasaraxiom is the reconciled semantic conclusion",
            )],
            vec![verification_record(
                "verification-query",
                "record-query",
                ResourceStage3VerificationVerdict::Supported,
                "node-b",
            )],
        );
        let enrichment = build_stage3_workbench_enrichment(
            &session,
            &semantic,
            &verification,
            &staged_artifacts,
            &staged_nodes,
            target(),
        )
        .expect("finalized Workbench enrichment");

        let mut artifacts = staged_artifacts;
        artifacts.push(enrichment.analysis_artifact.artifact.clone());
        let gates = crate::stage3::RESOURCE_STAGE3_REQUIRED_READY_GATE_IDS
            .iter()
            .map(|gate_id| ResourceStage3CandidateGate {
                gate_id: (*gate_id).to_owned(),
                status: ResourceStage3GateStatus::Passed,
                summary: "verified".to_owned(),
                checked_at_unix_ms: 40,
            })
            .collect::<Vec<_>>();
        let nodes = enrichment
            .enriched_nodes
            .iter()
            .map(|stored| stored.node.clone())
            .collect::<Vec<_>>();
        let candidate = crate::stage3::build_stage3_candidate_manifest(
            "candidate-enriched",
            &session,
            &artifacts,
            &nodes,
            gates,
            enrichment.unresolved_effect_count,
            40,
        )
        .expect("enriched candidate");
        assert_eq!(
            candidate.state,
            ResourceStage3CandidateState::ReadyForReview
        );
        let semantic_node = enrichment
            .enriched_nodes
            .iter()
            .find(|stored| {
                stored.node.body_artifact_id == enrichment.analysis_artifact.artifact.artifact_id
            })
            .expect("analysis-backed retrieval node");
        assert_eq!(
            semantic_node.node.analysis_revision,
            Some(semantic.revision)
        );
        let expected_locator = semantic_node.node.source_locator.clone();

        let mut ready_session = session.clone();
        ready_session.state = ResourceStage3SessionState::ReadyForReview;
        ready_session.revision += 1;
        ready_session.operation_ordinal += 1;
        let pending = crate::stage3::build_stage3_review_pending(
            "pending-enriched",
            &ready_session,
            &candidate,
            "verified semantic candidate",
            41,
        )
        .expect("review pending");
        let decision = ResourceStage3ReviewDecisionRecord {
            decision_id: "decision-enriched".to_owned(),
            pending_id: pending.pending_id.clone(),
            candidate_manifest_sha256: candidate.manifest_sha256.clone(),
            decision: ResourceStage3ReviewDecision::PublishTestCorpus,
            reason_code: "accepted-for-test".to_owned(),
            note: String::new(),
            decided_by: "reviewer-stage3".to_owned(),
            decided_at_unix_ms: 42,
        };
        let corpus = crate::stage3::build_stage3_test_corpus(
            "stage3-test-resource-41",
            1,
            "artifact-retrieval",
            &pending,
            &candidate,
            &decision,
            42,
        )
        .expect("test corpus");

        let documents = enrichment
            .enriched_nodes
            .into_iter()
            .filter(|stored| stored.node.retrievable)
            .map(|stored| crate::stage3::Stage3LexicalDocument {
                corpus_id: corpus.corpus_id.clone(),
                corpus_version: corpus.corpus_version,
                node_id: stored.node.node_id,
                node_kind: stored.node.kind,
                text: stored.text.expect("retrievable text"),
                source_locator: stored.node.source_locator,
                body_sha256: stored.node.body_sha256,
                analysis_revision: stored.node.analysis_revision,
            })
            .collect();
        let hits = crate::stage3::Stage3LexicalIndex::build(documents)
            .and_then(|index| index.search("quasaraxiom", 5))
            .expect("test corpus query");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].node_kind, ResourceStage3NodeKind::Retrieval);
        assert_eq!(hits[0].analysis_revision, Some(semantic.revision));
        assert_eq!(hits[0].source_locator, expected_locator);
    }
}
