use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceStage3ArtifactKind, ResourceStage3ArtifactRef, ResourceStage3CandidateGate,
    ResourceStage3CandidateManifest, ResourceStage3CandidateState,
    ResourceStage3CorpusReviewPending, ResourceStage3CorpusTier, ResourceStage3GateStatus,
    ResourceStage3Node, ResourceStage3ReviewDecision, ResourceStage3ReviewDecisionRecord,
    ResourceStage3Session, ResourceStage3SessionState, ResourceStage3TestCorpus,
};

use super::Stage3DomainError;

pub const RESOURCE_STAGE3_GATE_SOURCE_INTEGRITY: &str = "source-integrity";
pub const RESOURCE_STAGE3_GATE_TEXT_NORMALIZATION: &str = "text-normalization";
pub const RESOURCE_STAGE3_GATE_STRUCTURE_INTEGRITY: &str = "structure-integrity";
pub const RESOURCE_STAGE3_GATE_EVIDENCE_COVERAGE: &str = "evidence-coverage";
pub const RESOURCE_STAGE3_GATE_REVISION_RECONCILIATION: &str = "revision-reconciliation-closure";
pub const RESOURCE_STAGE3_GATE_RETRIEVAL_PROJECTION: &str = "retrieval-projection";
pub const RESOURCE_STAGE3_GATE_AUDIT_COMPLETENESS: &str = "audit-completeness";
pub const RESOURCE_STAGE3_GATE_NO_UNRESOLVED_EFFECTS: &str = "no-unresolved-effects";
pub const RESOURCE_STAGE3_GATE_SEMANTIC_FINALIZED: &str = "semantic-authoring-finalized";
pub const RESOURCE_STAGE3_GATE_VERIFICATION_FINALIZED: &str = "independent-verification-finalized";

pub const RESOURCE_STAGE3_REQUIRED_READY_GATE_IDS: &[&str] = &[
    RESOURCE_STAGE3_GATE_SOURCE_INTEGRITY,
    RESOURCE_STAGE3_GATE_TEXT_NORMALIZATION,
    RESOURCE_STAGE3_GATE_STRUCTURE_INTEGRITY,
    RESOURCE_STAGE3_GATE_EVIDENCE_COVERAGE,
    RESOURCE_STAGE3_GATE_REVISION_RECONCILIATION,
    RESOURCE_STAGE3_GATE_RETRIEVAL_PROJECTION,
    RESOURCE_STAGE3_GATE_AUDIT_COMPLETENESS,
    RESOURCE_STAGE3_GATE_NO_UNRESOLVED_EFFECTS,
    RESOURCE_STAGE3_GATE_SEMANTIC_FINALIZED,
    RESOURCE_STAGE3_GATE_VERIFICATION_FINALIZED,
];

pub const RESOURCE_STAGE3_REQUIRED_READY_ARTIFACTS: &[ResourceStage3ArtifactKind] = &[
    ResourceStage3ArtifactKind::SourceOriginal,
    ResourceStage3ArtifactKind::NormalizedText,
    ResourceStage3ArtifactKind::SourceMap,
    ResourceStage3ArtifactKind::Structure,
    ResourceStage3ArtifactKind::Evidence,
    ResourceStage3ArtifactKind::Analysis,
    ResourceStage3ArtifactKind::RetrievalProjection,
];

const STAGE3_TEST_CORPUS_ID_PREFIX: &str = "stage3-test-resource";

#[derive(Serialize)]
struct CandidateDigestBody<'a> {
    candidate_id: &'a str,
    session_id: &'a str,
    generation: u64,
    source_fence_sha256: &'a str,
    state: ResourceStage3CandidateState,
    artifact_ids: &'a [String],
    node_count: u64,
    retrieval_node_count: u64,
    gates: &'a [ResourceStage3CandidateGate],
    unresolved_effect_count: u64,
    created_at_unix_ms: u64,
}

#[derive(Serialize)]
struct ReplacementSessionIdentity<'a> {
    prior_session_id: &'a str,
    pending_id: &'a str,
    decision_id: &'a str,
    candidate_manifest_sha256: &'a str,
    generation: u64,
}

pub fn stage3_test_corpus_id(
    resource_id: u64,
    subject: &yichen_contracts::ResourceStage3Subject,
) -> Result<String, Stage3DomainError> {
    if resource_id == 0 {
        return Err(Stage3DomainError::validation(
            "test-corpus resource identity must be positive",
        ));
    }
    subject
        .validate()
        .map_err(|_| Stage3DomainError::validation("test-corpus subject identity is invalid"))?;
    let suffix = match subject {
        yichen_contracts::ResourceStage3Subject::Resource => resource_id.to_string(),
        yichen_contracts::ResourceStage3Subject::Item { item_id } => {
            let digest = sha256_hex(item_id.as_bytes());
            format!("{resource_id}-item-{}", &digest[..32])
        }
    };
    Ok(format!("{STAGE3_TEST_CORPUS_ID_PREFIX}-{suffix}"))
}

pub fn select_stage3_test_corpus_root_artifact(
    candidate: &ResourceStage3CandidateManifest,
    artifacts: &[ResourceStage3ArtifactRef],
) -> Result<String, Stage3DomainError> {
    candidate
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    let candidate_ids = candidate
        .artifact_ids
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let mut loaded_ids = BTreeSet::new();
    let mut roots = Vec::new();
    for artifact in artifacts {
        artifact
            .validate()
            .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
        if artifact.session_id != candidate.session_id
            || artifact.generation != candidate.generation
            || !candidate_ids.contains(artifact.artifact_id.as_str())
            || !loaded_ids.insert(artifact.artifact_id.as_str())
        {
            return Err(Stage3DomainError::integrity(
                "test-corpus artifacts must exactly belong to the accepted candidate",
            ));
        }
        if artifact.kind == ResourceStage3ArtifactKind::RetrievalProjection {
            roots.push(artifact.artifact_id.clone());
        }
    }
    if loaded_ids != candidate_ids || roots.len() != 1 {
        return Err(Stage3DomainError::integrity(
            "test corpus requires exactly one retrieval-projection root artifact",
        ));
    }
    Ok(roots.remove(0))
}

pub fn build_stage3_replacement_session(
    prior: &ResourceStage3Session,
    decision: &ResourceStage3ReviewDecisionRecord,
) -> Result<ResourceStage3Session, Stage3DomainError> {
    let generation = prior
        .generation
        .checked_add(1)
        .ok_or_else(|| Stage3DomainError::validation("replacement generation overflow"))?;
    build_stage3_replacement_session_at_generation(prior, decision, generation)
}

pub fn build_stage3_replacement_session_at_generation(
    prior: &ResourceStage3Session,
    decision: &ResourceStage3ReviewDecisionRecord,
    generation: u64,
) -> Result<ResourceStage3Session, Stage3DomainError> {
    prior
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    decision
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    if prior.state != ResourceStage3SessionState::ReadyForReview
        || decision.decision != ResourceStage3ReviewDecision::ReturnForNewGeneration
    {
        return Err(Stage3DomainError::invalid_state(
            "replacement sessions require a returned ready-for-review generation",
        ));
    }
    if generation <= prior.generation {
        return Err(Stage3DomainError::validation(
            "replacement generation must be newer than the returned generation",
        ));
    }
    let identity = ReplacementSessionIdentity {
        prior_session_id: &prior.session_id,
        pending_id: &decision.pending_id,
        decision_id: &decision.decision_id,
        candidate_manifest_sha256: &decision.candidate_manifest_sha256,
        generation,
    };
    let identity_bytes = serde_json::to_vec(&identity)
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    let identity_sha256 = sha256_hex(&identity_bytes);
    let replacement = ResourceStage3Session {
        session_id: format!("stage3-return-{}", &identity_sha256[..40]),
        owner_id: prior.owner_id.clone(),
        workspace_id: prior.workspace_id.clone(),
        resource_id: prior.resource_id,
        generation,
        source: prior.source.clone(),
        parser_binding: prior.parser_binding.clone(),
        read_pipeline: prior.read_pipeline.clone(),
        rag_pipeline: prior.rag_pipeline.clone(),
        prompt_bundle_sha256: prior.prompt_bundle_sha256.clone(),
        tool_package_id: prior.tool_package_id.clone(),
        tool_package_version: prior.tool_package_version.clone(),
        tool_package_sha256: prior.tool_package_sha256.clone(),
        state: ResourceStage3SessionState::Queued,
        operation_ordinal: 0,
        revision: 1,
        last_error_code: None,
        created_at_unix_ms: decision.decided_at_unix_ms,
        updated_at_unix_ms: decision.decided_at_unix_ms,
    };
    replacement
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    Ok(replacement)
}

pub fn build_stage3_candidate_manifest(
    candidate_id: &str,
    session: &ResourceStage3Session,
    artifacts: &[ResourceStage3ArtifactRef],
    nodes: &[ResourceStage3Node],
    gates: Vec<ResourceStage3CandidateGate>,
    unresolved_effect_count: u64,
    created_at_unix_ms: u64,
) -> Result<ResourceStage3CandidateManifest, Stage3DomainError> {
    session
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    if session.state != ResourceStage3SessionState::Validating {
        return Err(Stage3DomainError::invalid_state(
            "candidate manifests can only be finalized from validating sessions",
        ));
    }
    if candidate_id.trim().is_empty()
        || artifacts.is_empty()
        || nodes.is_empty()
        || gates.is_empty()
    {
        return Err(Stage3DomainError::validation(
            "candidate identity, artifacts, nodes and gates are required",
        ));
    }
    let mut artifact_ids = BTreeSet::new();
    let mut artifact_kinds = BTreeSet::new();
    for artifact in artifacts {
        artifact
            .validate()
            .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
        if artifact.session_id != session.session_id || artifact.generation != session.generation {
            return Err(Stage3DomainError::integrity(
                "candidate artifacts must belong to the frozen session generation",
            ));
        }
        if !artifact_ids.insert(artifact.artifact_id.clone()) {
            return Err(Stage3DomainError::integrity(
                "candidate artifacts must use unique IDs",
            ));
        }
        artifact_kinds.insert(artifact.kind);
    }
    for required in RESOURCE_STAGE3_REQUIRED_READY_ARTIFACTS {
        if !artifact_kinds.contains(required) {
            return Err(Stage3DomainError::integrity(format!(
                "candidate is missing required {required:?} artifact"
            )));
        }
    }

    let mut node_ids = BTreeSet::new();
    let mut retrieval_node_count = 0_u64;
    for node in nodes {
        node.validate()
            .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
        if node.session_id != session.session_id
            || !artifact_ids.contains(&node.body_artifact_id)
            || !node_ids.insert(node.node_id.as_str())
        {
            return Err(Stage3DomainError::integrity(
                "candidate nodes must be unique, session-bound and backed by candidate artifacts",
            ));
        }
        retrieval_node_count += u64::from(node.retrievable);
    }
    if retrieval_node_count == 0 {
        return Err(Stage3DomainError::integrity(
            "candidate requires at least one retrievable node",
        ));
    }

    validate_stage3_new_candidate_materials(artifacts, nodes, &gates)?;

    let ready = unresolved_effect_count == 0
        && gates
            .iter()
            .all(|gate| gate.status == ResourceStage3GateStatus::Passed);
    let state = if ready {
        ResourceStage3CandidateState::ReadyForReview
    } else {
        ResourceStage3CandidateState::Building
    };
    let artifact_ids = artifact_ids.into_iter().collect::<Vec<_>>();
    let mut candidate = ResourceStage3CandidateManifest {
        candidate_id: candidate_id.to_owned(),
        session_id: session.session_id.clone(),
        generation: session.generation,
        source_fence_sha256: session.source.source_fence_sha256.clone(),
        manifest_sha256: "0".repeat(64),
        state,
        artifact_ids,
        node_count: nodes.len() as u64,
        retrieval_node_count,
        gates,
        unresolved_effect_count,
        created_at_unix_ms,
    };
    candidate.manifest_sha256 = candidate_digest(&candidate)?;
    candidate
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    Ok(candidate)
}

/// Fail-closed invariants for newly submitted Stage 3 candidates. Historical
/// manifests remain readable through their versioned contract, while every
/// new ready candidate must prove the Workbench analysis path was completed.
pub fn validate_stage3_new_candidate_materials(
    artifacts: &[ResourceStage3ArtifactRef],
    nodes: &[ResourceStage3Node],
    gates: &[ResourceStage3CandidateGate],
) -> Result<(), Stage3DomainError> {
    let artifacts_by_id = artifacts
        .iter()
        .map(|artifact| (artifact.artifact_id.as_str(), artifact))
        .collect::<BTreeMap<_, _>>();
    let analysis_artifacts = artifacts
        .iter()
        .filter(|artifact| artifact.kind == ResourceStage3ArtifactKind::Analysis)
        .collect::<Vec<_>>();
    let evidence_artifacts = artifacts
        .iter()
        .filter(|artifact| artifact.kind == ResourceStage3ArtifactKind::Evidence)
        .collect::<Vec<_>>();
    if analysis_artifacts.len() != 1 || evidence_artifacts.len() != 1 {
        return Err(Stage3DomainError::integrity(
            "new candidates require exactly one evidence artifact and one analysis artifact",
        ));
    }
    let analysis = analysis_artifacts[0];
    if analysis.source_artifact_id.as_deref() != Some(evidence_artifacts[0].artifact_id.as_str()) {
        return Err(Stage3DomainError::integrity(
            "analysis artifact must derive from the candidate evidence artifact",
        ));
    }

    let gate_ids = gates
        .iter()
        .map(|gate| gate.gate_id.as_str())
        .collect::<BTreeSet<_>>();
    if let Some(missing) = RESOURCE_STAGE3_REQUIRED_READY_GATE_IDS
        .iter()
        .find(|gate_id| !gate_ids.contains(**gate_id))
    {
        return Err(Stage3DomainError::integrity(format!(
            "candidate is missing required {missing} gate"
        )));
    }

    let mut analysis_node_count = 0_u64;
    for node in nodes {
        let body_kind = artifacts_by_id
            .get(node.body_artifact_id.as_str())
            .map(|artifact| artifact.kind)
            .ok_or_else(|| {
                Stage3DomainError::integrity(
                    "candidate node body is not present in the artifact set",
                )
            })?;
        let backed_by_analysis = body_kind == ResourceStage3ArtifactKind::Analysis;
        if backed_by_analysis {
            if node.kind != yichen_contracts::ResourceStage3NodeKind::Retrieval
                || !node.retrievable
                || node.analysis_revision.is_none()
            {
                return Err(Stage3DomainError::integrity(
                    "analysis-backed nodes must be revisioned retrievable projections",
                ));
            }
            analysis_node_count = analysis_node_count
                .checked_add(1)
                .ok_or_else(|| Stage3DomainError::integrity("analysis node count overflowed"))?;
        } else if node.analysis_revision.is_some() {
            return Err(Stage3DomainError::integrity(
                "analysis revision cannot be attached to a non-analysis artifact",
            ));
        }
    }
    if analysis_node_count == 0 || analysis.record_count != analysis_node_count {
        return Err(Stage3DomainError::integrity(
            "analysis artifact records must map one-to-one to retrievable analysis nodes",
        ));
    }
    Ok(())
}

pub fn build_stage3_review_pending(
    pending_id: &str,
    session: &ResourceStage3Session,
    candidate: &ResourceStage3CandidateManifest,
    summary: &str,
    created_at_unix_ms: u64,
) -> Result<ResourceStage3CorpusReviewPending, Stage3DomainError> {
    session
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    candidate
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    if session.state != ResourceStage3SessionState::ReadyForReview
        || candidate.state != ResourceStage3CandidateState::ReadyForReview
        || candidate.session_id != session.session_id
        || candidate.generation != session.generation
        || candidate.source_fence_sha256 != session.source.source_fence_sha256
        || candidate_digest(candidate)? != candidate.manifest_sha256
    {
        return Err(Stage3DomainError::invalid_state(
            "review pending requires one digest-bound ready candidate and matching terminal session",
        ));
    }
    let pending = ResourceStage3CorpusReviewPending {
        pending_id: pending_id.to_owned(),
        candidate_id: candidate.candidate_id.clone(),
        candidate_manifest_sha256: candidate.manifest_sha256.clone(),
        owner_id: session.owner_id.clone(),
        resource_id: session.resource_id,
        subject: session.source.subject.clone(),
        generation: session.generation,
        content_scope: session.source.content_scope,
        source_fence_sha256: session.source.source_fence_sha256.clone(),
        summary: summary.to_owned(),
        artifact_ids: candidate.artifact_ids.clone(),
        node_count: candidate.node_count,
        retrieval_node_count: candidate.retrieval_node_count,
        created_at_unix_ms,
    };
    pending
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    Ok(pending)
}

pub fn build_stage3_test_corpus(
    corpus_id: &str,
    corpus_version: u64,
    root_artifact_id: &str,
    pending: &ResourceStage3CorpusReviewPending,
    candidate: &ResourceStage3CandidateManifest,
    decision: &ResourceStage3ReviewDecisionRecord,
    published_at_unix_ms: u64,
) -> Result<ResourceStage3TestCorpus, Stage3DomainError> {
    pending
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    candidate
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    decision
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    if decision.decision != ResourceStage3ReviewDecision::PublishTestCorpus
        || decision.pending_id != pending.pending_id
        || decision.candidate_manifest_sha256 != candidate.manifest_sha256
        || pending.candidate_id != candidate.candidate_id
        || pending.candidate_manifest_sha256 != candidate.manifest_sha256
        || candidate.state != ResourceStage3CandidateState::ReadyForReview
        || candidate_digest(candidate)? != candidate.manifest_sha256
        || !candidate
            .artifact_ids
            .iter()
            .any(|artifact_id| artifact_id == root_artifact_id)
    {
        return Err(Stage3DomainError::invalid_state(
            "test-corpus publication requires an accepted, matching and digest-bound candidate",
        ));
    }
    let corpus = ResourceStage3TestCorpus {
        corpus_id: corpus_id.to_owned(),
        corpus_version,
        owner_id: pending.owner_id.clone(),
        resource_id: pending.resource_id,
        subject: pending.subject.clone(),
        generation: pending.generation,
        source_fence_sha256: pending.source_fence_sha256.clone(),
        content_scope: pending.content_scope,
        candidate_id: candidate.candidate_id.clone(),
        candidate_manifest_sha256: candidate.manifest_sha256.clone(),
        root_artifact_id: root_artifact_id.to_owned(),
        node_count: candidate.node_count,
        corpus_tier: ResourceStage3CorpusTier::Test,
        default_query_enabled: false,
        publication_decision_id: decision.decision_id.clone(),
        published_by: decision.decided_by.clone(),
        published_at_unix_ms,
    };
    corpus
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    Ok(corpus)
}

fn candidate_digest(
    candidate: &ResourceStage3CandidateManifest,
) -> Result<String, Stage3DomainError> {
    let body = CandidateDigestBody {
        candidate_id: &candidate.candidate_id,
        session_id: &candidate.session_id,
        generation: candidate.generation,
        source_fence_sha256: &candidate.source_fence_sha256,
        state: candidate.state,
        artifact_ids: &candidate.artifact_ids,
        node_count: candidate.node_count,
        retrieval_node_count: candidate.retrieval_node_count,
        gates: &candidate.gates,
        unresolved_effect_count: candidate.unresolved_effect_count,
        created_at_unix_ms: candidate.created_at_unix_ms,
    };
    let bytes = serde_json::to_vec(&body)
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    Ok(sha256_hex(&bytes))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        RESOURCE_STAGE3_DECODER_VERSION, ResourceBoundaryKind, ResourceStage3ContentScope,
        ResourceStage3NodeKind, ResourceStage3PipelineBinding, ResourceStage3SourceEncoding,
        ResourceStage3SourceLocator, ResourceStage3SourceRef,
    };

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
            controlled_file_reference_id: "file-ref-1".to_owned(),
            content_scope: ResourceStage3ContentScope::WholeFile,
            byte_length: 4,
            modified_at_unix_ms: 1,
            content_sha256: "a".repeat(64),
            encoding: ResourceStage3SourceEncoding::Utf8,
            decoder_version: RESOURCE_STAGE3_DECODER_VERSION.to_owned(),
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
                pipeline_id: "stage3.rag.narrative".to_owned(),
                pipeline_version: 1,
                pipeline_sha256: "c".repeat(64),
            }),
            prompt_bundle_sha256: "d".repeat(64),
            tool_package_id: "resource_index.stage3".to_owned(),
            tool_package_version: "1.0.0".to_owned(),
            tool_package_sha256: "e".repeat(64),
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

    fn node() -> ResourceStage3Node {
        ResourceStage3Node {
            node_id: "node-1".to_owned(),
            session_id: "session-1".to_owned(),
            parent_node_id: None,
            kind: ResourceStage3NodeKind::Retrieval,
            ordinal: 0,
            title: None,
            source_locator: ResourceStage3SourceLocator {
                normalized_start_byte: 0,
                normalized_end_byte: 4,
                start_line: 1,
                end_line: 1,
                original_start_byte: Some(0),
                original_end_byte: Some(4),
            },
            body_artifact_id: "artifact-analysis".to_owned(),
            body_sha256: "f".repeat(64),
            analysis_revision: Some(1),
            retrievable: true,
        }
    }

    fn gates(status: ResourceStage3GateStatus) -> Vec<ResourceStage3CandidateGate> {
        RESOURCE_STAGE3_REQUIRED_READY_GATE_IDS
            .iter()
            .map(|gate_id| ResourceStage3CandidateGate {
                gate_id: (*gate_id).to_owned(),
                status,
                summary: "checked".to_owned(),
                checked_at_unix_ms: 10,
            })
            .collect()
    }

    #[test]
    fn candidate_requires_artifact_coverage_and_closes_only_after_passed_gates() {
        let validating = session(ResourceStage3SessionState::Validating);
        let ready = build_stage3_candidate_manifest(
            "candidate-1",
            &validating,
            &artifacts(),
            &[node()],
            gates(ResourceStage3GateStatus::Passed),
            0,
            10,
        )
        .expect("candidate");
        assert_eq!(ready.state, ResourceStage3CandidateState::ReadyForReview);

        let building = build_stage3_candidate_manifest(
            "candidate-2",
            &validating,
            &artifacts(),
            &[node()],
            gates(ResourceStage3GateStatus::Warning),
            1,
            10,
        )
        .expect("building candidate");
        assert_eq!(building.state, ResourceStage3CandidateState::Building);

        let mut missing = artifacts();
        missing.retain(|item| item.kind != ResourceStage3ArtifactKind::SourceMap);
        assert!(
            build_stage3_candidate_manifest(
                "candidate-3",
                &validating,
                &missing,
                &[node()],
                gates(ResourceStage3GateStatus::Passed),
                0,
                10,
            )
            .is_err()
        );

        let mut missing_analysis = artifacts();
        missing_analysis.retain(|item| item.kind != ResourceStage3ArtifactKind::Analysis);
        assert!(
            build_stage3_candidate_manifest(
                "candidate-4",
                &validating,
                &missing_analysis,
                &[node()],
                gates(ResourceStage3GateStatus::Passed),
                0,
                10,
            )
            .is_err()
        );

        let mut wrong_revision = node();
        wrong_revision.body_artifact_id = "artifact-normalized".to_owned();
        assert!(
            build_stage3_candidate_manifest(
                "candidate-5",
                &validating,
                &artifacts(),
                &[wrong_revision],
                gates(ResourceStage3GateStatus::Passed),
                0,
                10,
            )
            .is_err()
        );
    }

    #[test]
    fn review_and_publication_preserve_one_candidate_and_test_isolation() {
        let validating = session(ResourceStage3SessionState::Validating);
        let candidate = build_stage3_candidate_manifest(
            "candidate-1",
            &validating,
            &artifacts(),
            &[node()],
            gates(ResourceStage3GateStatus::Passed),
            0,
            10,
        )
        .expect("candidate");
        let ready_session = session(ResourceStage3SessionState::ReadyForReview);
        let pending = build_stage3_review_pending(
            "pending-1",
            &ready_session,
            &candidate,
            "one whole-file corpus candidate",
            11,
        )
        .expect("pending");
        let decision = ResourceStage3ReviewDecisionRecord {
            decision_id: "decision-1".to_owned(),
            pending_id: pending.pending_id.clone(),
            candidate_manifest_sha256: candidate.manifest_sha256.clone(),
            decision: ResourceStage3ReviewDecision::PublishTestCorpus,
            reason_code: "accepted-for-testing".to_owned(),
            note: String::new(),
            decided_by: "reviewer-1".to_owned(),
            decided_at_unix_ms: 12,
        };
        let corpus = build_stage3_test_corpus(
            "corpus-1",
            1,
            "artifact-retrieval",
            &pending,
            &candidate,
            &decision,
            13,
        )
        .expect("corpus");
        assert_eq!(corpus.corpus_tier, ResourceStage3CorpusTier::Test);
        assert!(!corpus.default_query_enabled);

        let mut rejected = decision;
        rejected.decision = ResourceStage3ReviewDecision::Reject;
        assert!(
            build_stage3_test_corpus(
                "corpus-2",
                1,
                "artifact-retrieval",
                &pending,
                &candidate,
                &rejected,
                13,
            )
            .is_err()
        );
    }

    #[test]
    fn host_owned_corpus_identity_root_and_return_generation_are_deterministic() {
        assert_eq!(
            stage3_test_corpus_id(7, &yichen_contracts::ResourceStage3Subject::Resource)
                .expect("stable corpus id"),
            "stage3-test-resource-7"
        );
        let first_item = yichen_contracts::ResourceStage3Subject::Item {
            item_id: "item-first".to_owned(),
        };
        let second_item = yichen_contracts::ResourceStage3Subject::Item {
            item_id: "item-second".to_owned(),
        };
        let first_item_corpus =
            stage3_test_corpus_id(7, &first_item).expect("first item corpus id");
        assert_eq!(
            first_item_corpus,
            stage3_test_corpus_id(7, &first_item).expect("stable first item corpus id")
        );
        assert_ne!(
            first_item_corpus,
            stage3_test_corpus_id(7, &second_item).expect("second item corpus id")
        );
        assert!(first_item_corpus.starts_with("stage3-test-resource-7-item-"));
        assert!(
            stage3_test_corpus_id(0, &yichen_contracts::ResourceStage3Subject::Resource).is_err()
        );

        let validating = session(ResourceStage3SessionState::Validating);
        let candidate = build_stage3_candidate_manifest(
            "candidate-1",
            &validating,
            &artifacts(),
            &[node()],
            gates(ResourceStage3GateStatus::Passed),
            0,
            10,
        )
        .expect("candidate");
        assert_eq!(
            select_stage3_test_corpus_root_artifact(&candidate, &artifacts())
                .expect("retrieval root"),
            "artifact-retrieval"
        );
        let mut missing_root = artifacts();
        missing_root
            .retain(|artifact| artifact.kind != ResourceStage3ArtifactKind::RetrievalProjection);
        assert!(select_stage3_test_corpus_root_artifact(&candidate, &missing_root).is_err());

        let prior = session(ResourceStage3SessionState::ReadyForReview);
        let decision = ResourceStage3ReviewDecisionRecord {
            decision_id: "decision-return".to_owned(),
            pending_id: "pending-1".to_owned(),
            candidate_manifest_sha256: candidate.manifest_sha256,
            decision: ResourceStage3ReviewDecision::ReturnForNewGeneration,
            reason_code: "needs_revision".to_owned(),
            note: String::new(),
            decided_by: "reviewer-1".to_owned(),
            decided_at_unix_ms: 12,
        };
        let replacement =
            build_stage3_replacement_session(&prior, &decision).expect("replacement session");
        assert_eq!(
            replacement,
            build_stage3_replacement_session(&prior, &decision).expect("deterministic replay")
        );
        assert_eq!(replacement.generation, prior.generation + 1);
        assert_eq!(replacement.source, prior.source);
        assert_eq!(replacement.read_pipeline, prior.read_pipeline);
        assert_eq!(replacement.rag_pipeline, prior.rag_pipeline);
        assert_eq!(replacement.prompt_bundle_sha256, prior.prompt_bundle_sha256);
        assert_eq!(replacement.tool_package_sha256, prior.tool_package_sha256);
        assert_eq!(replacement.state, ResourceStage3SessionState::Queued);
        assert_eq!(replacement.revision, 1);
        assert_eq!(replacement.operation_ordinal, 0);
        let after_newer_run =
            build_stage3_replacement_session_at_generation(&prior, &decision, prior.generation + 4)
                .expect("storage-selected generation");
        assert_eq!(after_newer_run.generation, prior.generation + 4);
        assert_ne!(after_newer_run.session_id, replacement.session_id);
    }
}
