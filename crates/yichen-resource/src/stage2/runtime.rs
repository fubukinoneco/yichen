use std::collections::{BTreeMap, BTreeSet};

use yichen_contracts::{
    ResourceStage2NodeState, ResourceStage2NodeStatus, ResourceStage2PipelineNodeConfig,
    ResourceStage2PipelineVersion, ResourceStage2Session, ResourceStage2SessionState,
    ResourceStage2Stage1FactContext, ResourceStage2Stage1SourceRef, ResourceStage2ToolBindingMode,
};

use super::{
    RESOURCE_STAGE1_PUBLICATION_STAGE_ID, ResolvedStage2Pipeline, Stage2DomainError,
    Stage2DomainErrorKind, stage2_topological_order, validate_stage2_pipeline,
};

/// A durable fence used when Workbench submission may have succeeded but the
/// caller did not receive a response. The node stays Running so its exact run
/// can be cancelled and reconciled, but Stage 2 tools must reject the binding.
pub(crate) const STAGE2_SUBMIT_OUTCOME_UNKNOWN_CODE: &str =
    "resource.stage2.workbench_submit_outcome_unknown";

const STAGE2_FINALIZE_MISSING_CODE: &str = "resource.stage2.finalize_missing";
pub(crate) const STAGE2_RESTART_FROZEN_CODE: &str = "resource.stage2.restart_frozen";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage2RuntimeAction {
    Wait,
    ExecuteInternal {
        node_id: String,
    },
    SubmitWorkbench {
        node_id: String,
        mode: ResourceStage2ToolBindingMode,
    },
    CommitReadyForReview {
        completion_node_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage2RunOutcome {
    Succeeded { tool_finalized: bool },
    Failed { error_code: String },
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2CancellationPlan {
    pub session_id: String,
    pub run_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stage2CleanupCounts {
    pub candidate_fields: u64,
    pub verifications: u64,
    pub artifacts: u64,
}

pub trait Stage2LlmRunGateway {
    fn cancel_run(&mut self, run_id: &str) -> Result<(), Stage2DomainError>;
}

/// The persistent implementation must clear all three lanes in one transaction
/// using both `session_id` and the exact failed `writer_run_id`.
pub trait Stage2RunWriteStore {
    fn clear_exact_run_writes(
        &mut self,
        session_id: &str,
        writer_run_id: &str,
    ) -> Result<Stage2CleanupCounts, Stage2DomainError>;
}

pub fn prepare_stage2_session(
    session_id: &str,
    owner_id: &str,
    resource_id: u64,
    item_id: &str,
    source: ResourceStage2Stage1SourceRef,
    stage1_fact_context: ResourceStage2Stage1FactContext,
    resolved: &ResolvedStage2Pipeline,
) -> Result<ResourceStage2Session, Stage2DomainError> {
    validate_stage2_pipeline(&resolved.pipeline)?;
    if source.stage_id != RESOURCE_STAGE1_PUBLICATION_STAGE_ID {
        return Err(Stage2DomainError::validation(
            "Stage 2 input must reference the Stage 1 publication stage",
        ));
    }
    let session = ResourceStage2Session {
        session_id: session_id.to_owned(),
        owner_id: owner_id.to_owned(),
        resource_id,
        item_id: item_id.to_owned(),
        source_schema_manifest_sha256: source.schema_manifest_sha256.clone(),
        source,
        stage1_fact_context,
        classification_catalog_version: resolved.classification_catalog_version,
        classification_id: resolved.classification.classification_id.clone(),
        pipeline_id: resolved.pipeline_id.clone(),
        pipeline_version: resolved.pipeline.version,
        output_schema_manifest_sha256: resolved.pipeline.output_schema_manifest_sha256.clone(),
        generation: 1,
        revision: 1,
        state: ResourceStage2SessionState::Prepared,
        nodes: stage2_topological_order(&resolved.pipeline)?
            .into_iter()
            .map(|node_id| ResourceStage2NodeState {
                node_id,
                status: ResourceStage2NodeStatus::Pending,
                finalized: false,
                writer_run_id: None,
                attempt_count: 0,
                error_code: None,
                revision: 1,
            })
            .collect(),
    };
    validate_stage2_session_snapshot(&session, &resolved.pipeline)?;
    Ok(session)
}

#[cfg(test)]
pub(crate) fn test_stage2_fact_context(
    resolved: &ResolvedStage2Pipeline,
) -> ResourceStage2Stage1FactContext {
    let classification = yichen_contracts::ResourceStage2Stage1ClassificationFact {
        classification_id: resolved.classification.classification_id.clone(),
        display_name: resolved.classification.display_name.clone(),
        explanation: resolved.classification.explanation.clone(),
    };
    ResourceStage2Stage1FactContext::new(
        serde_json::json!({"title": "Stage 2 fixture"}),
        classification.clone(),
        classification,
        yichen_contracts::ResourceStage2Stage1BoundaryFact {
            target_kind: yichen_contracts::ResourceStage1PendingResourceTargetKind::Item,
            mechanical_label: "stage-2-fixture.txt".to_owned(),
            relation: yichen_contracts::ResourceStage1PendingResourceRelation::Standalone,
            containing_group: None,
        },
        Vec::new(),
    )
    .expect("test Stage 1 fact context")
}

/// Starts a new, explicit generation after the prior generation was frozen.
/// Persistence must create this as a new session with empty pending/artifact
/// rows; no run binding or candidate from the frozen session is inherited.
pub fn prepare_next_stage2_generation(
    new_session_id: &str,
    frozen: &ResourceStage2Session,
    resolved: &ResolvedStage2Pipeline,
) -> Result<ResourceStage2Session, Stage2DomainError> {
    validate_stage2_session_snapshot(frozen, &resolved.pipeline)?;
    require_state(frozen, &[ResourceStage2SessionState::Frozen])?;
    if new_session_id == frozen.session_id {
        return Err(Stage2DomainError::conflict(
            "a new generation requires a new session ID",
        ));
    }
    if frozen.classification_catalog_version != resolved.classification_catalog_version
        || frozen.classification_id != resolved.classification.classification_id
        || frozen.pipeline_id != resolved.pipeline_id
        || frozen.pipeline_version != resolved.pipeline.version
        || frozen.output_schema_manifest_sha256 != resolved.pipeline.output_schema_manifest_sha256
    {
        return Err(Stage2DomainError::conflict(
            "a replacement generation must use the same frozen classification and pipeline version",
        ));
    }
    let mut next = prepare_stage2_session(
        new_session_id,
        &frozen.owner_id,
        frozen.resource_id,
        &frozen.item_id,
        frozen.source.clone(),
        frozen.stage1_fact_context.clone(),
        resolved,
    )?;
    next.generation = frozen
        .generation
        .checked_add(1)
        .ok_or_else(|| Stage2DomainError::conflict("generation overflow"))?;
    next.validate()
        .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
    Ok(next)
}

pub fn validate_stage2_session_snapshot(
    session: &ResourceStage2Session,
    pipeline: &ResourceStage2PipelineVersion,
) -> Result<(), Stage2DomainError> {
    session
        .validate()
        .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
    validate_stage2_pipeline(pipeline)?;
    if session.source.stage_id != RESOURCE_STAGE1_PUBLICATION_STAGE_ID
        || session.pipeline_version != pipeline.version
        || session.output_schema_manifest_sha256 != pipeline.output_schema_manifest_sha256
    {
        return Err(Stage2DomainError::validation(
            "session does not match its frozen source or pipeline manifest",
        ));
    }
    let pipeline_nodes = pipeline
        .nodes
        .iter()
        .map(|node| node.node_id.as_str())
        .collect::<BTreeSet<_>>();
    let mut session_nodes = BTreeSet::new();
    for node in &session.nodes {
        node.validate()
            .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
        if !session_nodes.insert(node.node_id.as_str()) {
            return Err(Stage2DomainError::validation(
                "session node IDs must be unique with positive revisions",
            ));
        }
        match node.status {
            ResourceStage2NodeStatus::Pending => {
                if node.finalized || node.writer_run_id.is_some() || node.error_code.is_some() {
                    return Err(Stage2DomainError::validation(
                        "pending node cannot retain a run, finalization, or error",
                    ));
                }
            }
            ResourceStage2NodeStatus::Running => {
                let error_is_allowed = node.error_code.is_none()
                    || node.error_code.as_deref() == Some(STAGE2_SUBMIT_OUTCOME_UNKNOWN_CODE);
                if node.writer_run_id.as_deref().is_none_or(str::is_empty)
                    || node.attempt_count == 0
                    || !error_is_allowed
                {
                    return Err(Stage2DomainError::validation(
                        "running node requires a writer run and may only retain the uncertain-submission fence; finalized may hold the durable tool fence until Workbench becomes terminal",
                    ));
                }
            }
            ResourceStage2NodeStatus::Succeeded => {
                if !node.finalized
                    || node.writer_run_id.as_deref().is_none_or(str::is_empty)
                    || node.attempt_count == 0
                {
                    return Err(Stage2DomainError::validation(
                        "succeeded node requires both run success and tool finalization",
                    ));
                }
            }
            ResourceStage2NodeStatus::Failed => {
                if node.writer_run_id.as_deref().is_none_or(str::is_empty)
                    || node.attempt_count == 0
                    || node.error_code.as_deref().is_none_or(str::is_empty)
                {
                    return Err(Stage2DomainError::validation(
                        "failed node requires the exact failed run and error code",
                    ));
                }
            }
            ResourceStage2NodeStatus::Skipped => {
                if !node.finalized || node.writer_run_id.is_some() {
                    return Err(Stage2DomainError::validation(
                        "skipped node must be finalized without an active writer run",
                    ));
                }
            }
        }
    }
    if session_nodes != pipeline_nodes {
        return Err(Stage2DomainError::validation(
            "session node set must exactly match the frozen pipeline",
        ));
    }
    if session.state == ResourceStage2SessionState::Prepared
        && session
            .nodes
            .iter()
            .any(|node| node.status != ResourceStage2NodeStatus::Pending)
    {
        return Err(Stage2DomainError::validation(
            "prepared session must not have started nodes",
        ));
    }
    if session.state == ResourceStage2SessionState::ReadyForReview {
        let terminal = session
            .nodes
            .iter()
            .find(|node| node.node_id == pipeline.terminal_node_id)
            .ok_or_else(|| Stage2DomainError::validation("session terminal is missing"))?;
        if terminal.status != ResourceStage2NodeStatus::Succeeded || !terminal.finalized {
            return Err(Stage2DomainError::validation(
                "ReadyForReview requires the completion double gate",
            ));
        }
    }
    Ok(())
}

pub fn start_stage2_session(
    session: &mut ResourceStage2Session,
    pipeline: &ResourceStage2PipelineVersion,
) -> Result<(), Stage2DomainError> {
    validate_stage2_session_snapshot(session, pipeline)?;
    require_state(session, &[ResourceStage2SessionState::Prepared])?;
    session.state = ResourceStage2SessionState::Running;
    bump(&mut session.revision)?;
    Ok(())
}

pub fn pause_stage2_session(session: &mut ResourceStage2Session) -> Result<(), Stage2DomainError> {
    require_state(session, &[ResourceStage2SessionState::Running])?;
    session.state = ResourceStage2SessionState::Paused;
    bump(&mut session.revision)?;
    Ok(())
}

pub fn resume_stage2_session(session: &mut ResourceStage2Session) -> Result<(), Stage2DomainError> {
    require_state(session, &[ResourceStage2SessionState::Paused])?;
    session.state = ResourceStage2SessionState::Running;
    bump(&mut session.revision)?;
    Ok(())
}

pub fn next_stage2_runtime_action(
    session: &ResourceStage2Session,
    pipeline: &ResourceStage2PipelineVersion,
) -> Result<Stage2RuntimeAction, Stage2DomainError> {
    validate_stage2_session_snapshot(session, pipeline)?;
    if session.state != ResourceStage2SessionState::Running {
        return Ok(Stage2RuntimeAction::Wait);
    }
    if session
        .nodes
        .iter()
        .any(|node| node.status == ResourceStage2NodeStatus::Running)
    {
        return Ok(Stage2RuntimeAction::Wait);
    }
    let nodes = session
        .nodes
        .iter()
        .map(|node| (node.node_id.as_str(), node))
        .collect::<BTreeMap<_, _>>();
    let pipeline_nodes = pipeline
        .nodes
        .iter()
        .map(|node| (node.node_id.as_str(), node))
        .collect::<BTreeMap<_, _>>();
    for node_id in stage2_topological_order(pipeline)? {
        let state = nodes
            .get(node_id.as_str())
            .ok_or_else(|| Stage2DomainError::validation("session node is missing"))?;
        if state.status != ResourceStage2NodeStatus::Pending
            || !predecessors_complete(node_id.as_str(), pipeline, &nodes)
        {
            continue;
        }
        let node = pipeline_nodes
            .get(node_id.as_str())
            .ok_or_else(|| Stage2DomainError::validation("pipeline node is missing"))?;
        return Ok(match &node.config {
            ResourceStage2PipelineNodeConfig::PromptStep { .. } => {
                Stage2RuntimeAction::SubmitWorkbench {
                    node_id,
                    mode: ResourceStage2ToolBindingMode::Information,
                }
            }
            ResourceStage2PipelineNodeConfig::FinalVerification { .. } => {
                Stage2RuntimeAction::SubmitWorkbench {
                    node_id,
                    mode: ResourceStage2ToolBindingMode::Verification,
                }
            }
            ResourceStage2PipelineNodeConfig::Completion => {
                Stage2RuntimeAction::CommitReadyForReview {
                    completion_node_id: node_id,
                }
            }
            ResourceStage2PipelineNodeConfig::FixedInput
            | ResourceStage2PipelineNodeConfig::InternalScript { .. }
            | ResourceStage2PipelineNodeConfig::PolicyGate { .. } => {
                Stage2RuntimeAction::ExecuteInternal { node_id }
            }
        });
    }
    Err(Stage2DomainError::invalid_state(
        "running session has no active or schedulable node",
    ))
}

pub fn mark_stage2_node_started(
    session: &mut ResourceStage2Session,
    pipeline: &ResourceStage2PipelineVersion,
    node_id: &str,
    writer_run_id: &str,
) -> Result<(), Stage2DomainError> {
    if writer_run_id.is_empty()
        || !writer_run_id.is_ascii()
        || writer_run_id.chars().any(char::is_whitespace)
    {
        return Err(Stage2DomainError::validation(
            "writer run ID must be non-empty ASCII without whitespace",
        ));
    }
    let action = next_stage2_runtime_action(session, pipeline)?;
    let scheduled_node = match action {
        Stage2RuntimeAction::ExecuteInternal { node_id }
        | Stage2RuntimeAction::SubmitWorkbench { node_id, .. } => node_id,
        Stage2RuntimeAction::CommitReadyForReview { .. } => {
            return Err(Stage2DomainError::invalid_state(
                "completion must be committed with its review record atomically",
            ));
        }
        Stage2RuntimeAction::Wait => {
            return Err(Stage2DomainError::invalid_state(
                "no node is ready to start",
            ));
        }
    };
    if scheduled_node != node_id {
        return Err(Stage2DomainError::conflict(format!(
            "node {node_id} is not the deterministic next node"
        )));
    }
    let node = session_node_mut(session, node_id)?;
    node.status = ResourceStage2NodeStatus::Running;
    node.writer_run_id = Some(writer_run_id.to_owned());
    node.finalized = false;
    node.error_code = None;
    node.attempt_count = node
        .attempt_count
        .checked_add(1)
        .ok_or_else(|| Stage2DomainError::conflict("node attempt count overflow"))?;
    bump(&mut node.revision)?;
    bump(&mut session.revision)?;
    Ok(())
}

pub fn mark_stage2_node_skipped(
    session: &mut ResourceStage2Session,
    pipeline: &ResourceStage2PipelineVersion,
    node_id: &str,
    policy_gate_approved: bool,
) -> Result<(), Stage2DomainError> {
    validate_stage2_session_snapshot(session, pipeline)?;
    require_state(session, &[ResourceStage2SessionState::Running])?;
    let states = session
        .nodes
        .iter()
        .map(|node| (node.node_id.as_str(), node))
        .collect::<BTreeMap<_, _>>();
    if !predecessors_complete(node_id, pipeline, &states) {
        return Err(Stage2DomainError::invalid_state(
            "a branch can only be skipped after its predecessors complete",
        ));
    }
    let pipeline_node = pipeline
        .nodes
        .iter()
        .find(|node| node.node_id == node_id)
        .ok_or_else(|| Stage2DomainError::not_found("pipeline node is missing"))?;
    let produces_required_field = pipeline_node.output_field_ids.iter().any(|field_id| {
        pipeline
            .output_manifest
            .field_definitions
            .iter()
            .find(|field| field.field_id == *field_id)
            .is_some_and(|field| field.minimum_values > 0)
    });
    if !policy_gate_approved
        || produces_required_field
        || matches!(
            pipeline_node.config,
            ResourceStage2PipelineNodeConfig::FixedInput
                | ResourceStage2PipelineNodeConfig::FinalVerification { .. }
                | ResourceStage2PipelineNodeConfig::Completion
        )
    {
        return Err(Stage2DomainError::forbidden(
            "only an optional branch explicitly approved by a policy gate can be skipped",
        ));
    }
    let node = session_node_mut(session, node_id)?;
    if node.status == ResourceStage2NodeStatus::Skipped
        && node.attempt_count == 0
        && node.error_code.is_none()
    {
        // A persisted policy decision may be retried after its acknowledgement
        // is lost. The exact same transition is a no-op, not a new attempt.
        return Ok(());
    }
    if node.status != ResourceStage2NodeStatus::Pending
        || node.writer_run_id.is_some()
        || node.attempt_count != 0
    {
        return Err(Stage2DomainError::conflict(
            "only a never-executed pending branch can be skipped",
        ));
    }
    node.status = ResourceStage2NodeStatus::Skipped;
    node.finalized = true;
    bump(&mut node.revision)?;
    bump(&mut session.revision)?;
    Ok(())
}

pub fn reconcile_stage2_run(
    session: &mut ResourceStage2Session,
    node_id: &str,
    writer_run_id: &str,
    outcome: Stage2RunOutcome,
) -> Result<(), Stage2DomainError> {
    require_state(
        session,
        &[
            ResourceStage2SessionState::Running,
            ResourceStage2SessionState::Paused,
            ResourceStage2SessionState::Cancelling,
        ],
    )?;
    let cancelling = session.state == ResourceStage2SessionState::Cancelling;
    let mut fail_session = false;
    {
        let node = session_node_mut(session, node_id)?;
        require_run(node, writer_run_id)?;
        match outcome {
            Stage2RunOutcome::Succeeded {
                tool_finalized: true,
            } => {
                node.status = ResourceStage2NodeStatus::Succeeded;
                node.finalized = true;
            }
            Stage2RunOutcome::Succeeded {
                tool_finalized: false,
            } if cancelling => {
                node.status = ResourceStage2NodeStatus::Failed;
                node.finalized = false;
                node.error_code = Some(STAGE2_FINALIZE_MISSING_CODE.to_owned());
            }
            Stage2RunOutcome::Succeeded {
                tool_finalized: false,
            } => {
                node.status = ResourceStage2NodeStatus::Failed;
                node.error_code = Some(STAGE2_FINALIZE_MISSING_CODE.to_owned());
                fail_session = true;
            }
            Stage2RunOutcome::Failed { error_code } => {
                if error_code.trim().is_empty() {
                    return Err(Stage2DomainError::validation(
                        "failure requires an error code",
                    ));
                }
                node.status = ResourceStage2NodeStatus::Failed;
                node.error_code = Some(error_code);
                fail_session = !cancelling;
            }
            Stage2RunOutcome::Cancelled => {
                node.status = ResourceStage2NodeStatus::Failed;
                node.finalized = false;
                node.error_code = Some(if cancelling {
                    "resource.stage2.cancelled".to_owned()
                } else {
                    "resource.stage2.unexpected_cancel".to_owned()
                });
                if !cancelling {
                    fail_session = true;
                }
            }
        }
        bump(&mut node.revision)?;
    }
    if fail_session {
        session.state = ResourceStage2SessionState::Failed;
    }
    bump(&mut session.revision)?;
    Ok(())
}

/// The caller must write the pending review record and this returned session
/// snapshot in one database transaction.
pub fn commit_stage2_ready_for_review(
    session: &mut ResourceStage2Session,
    pipeline: &ResourceStage2PipelineVersion,
    commit_run_id: &str,
) -> Result<(), Stage2DomainError> {
    if commit_run_id.trim().is_empty() {
        return Err(Stage2DomainError::validation(
            "review commit run ID is required",
        ));
    }
    match next_stage2_runtime_action(session, pipeline)? {
        Stage2RuntimeAction::CommitReadyForReview { completion_node_id } => {
            let terminal = session_node_mut(session, &completion_node_id)?;
            terminal.status = ResourceStage2NodeStatus::Succeeded;
            terminal.finalized = true;
            terminal.writer_run_id = Some(commit_run_id.to_owned());
            terminal.attempt_count = 1;
            terminal.error_code = None;
            bump(&mut terminal.revision)?;
            session.state = ResourceStage2SessionState::ReadyForReview;
            bump(&mut session.revision)?;
            Ok(())
        }
        _ => Err(Stage2DomainError::invalid_state(
            "completion is not ready for the atomic review commit",
        )),
    }
}

pub fn begin_stage2_cancellation<G: Stage2LlmRunGateway>(
    session: &mut ResourceStage2Session,
    gateway: &mut G,
) -> Result<Stage2CancellationPlan, Stage2DomainError> {
    require_state(
        session,
        &[
            ResourceStage2SessionState::Prepared,
            ResourceStage2SessionState::Running,
            ResourceStage2SessionState::Paused,
            ResourceStage2SessionState::Cancelling,
        ],
    )?;
    let run_ids = session
        .nodes
        .iter()
        .filter(|node| node.status == ResourceStage2NodeStatus::Running)
        .filter_map(|node| node.writer_run_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    if session.state != ResourceStage2SessionState::Cancelling {
        session.state = ResourceStage2SessionState::Cancelling;
        bump(&mut session.revision)?;
    }
    for run_id in &run_ids {
        gateway.cancel_run(run_id).map_err(|error| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::Gateway,
                format!("failed to cancel run {run_id}: {error}"),
            )
        })?;
    }
    Ok(Stage2CancellationPlan {
        session_id: session.session_id.clone(),
        run_ids,
    })
}

pub fn finish_stage2_cancellation(
    session: &mut ResourceStage2Session,
) -> Result<(), Stage2DomainError> {
    require_state(session, &[ResourceStage2SessionState::Cancelling])?;
    if session
        .nodes
        .iter()
        .any(|node| node.status == ResourceStage2NodeStatus::Running)
    {
        return Err(Stage2DomainError::invalid_state(
            "cancellation cannot finish while a run is active",
        ));
    }
    for node in &mut session.nodes {
        if node.status == ResourceStage2NodeStatus::Pending {
            node.status = ResourceStage2NodeStatus::Skipped;
            node.finalized = true;
            bump(&mut node.revision)?;
        }
    }
    session.state = ResourceStage2SessionState::Cancelled;
    bump(&mut session.revision)?;
    Ok(())
}

pub fn freeze_stage2_session_after_restart(
    session: &mut ResourceStage2Session,
) -> Result<(), Stage2DomainError> {
    require_state(
        session,
        &[
            ResourceStage2SessionState::Prepared,
            ResourceStage2SessionState::Running,
            ResourceStage2SessionState::Paused,
            ResourceStage2SessionState::Cancelling,
            ResourceStage2SessionState::Failed,
        ],
    )?;
    for node in &mut session.nodes {
        if node.status == ResourceStage2NodeStatus::Running {
            node.status = ResourceStage2NodeStatus::Failed;
            node.error_code = Some(STAGE2_RESTART_FROZEN_CODE.to_owned());
            bump(&mut node.revision)?;
        }
    }
    session.state = ResourceStage2SessionState::Frozen;
    bump(&mut session.revision)?;
    Ok(())
}

/// Closes a generation whose frozen Stage 1 publication is no longer current.
/// There is no active run at the completion gate, so node history remains
/// intact and only the generation state advances to its non-resumable fence.
pub fn freeze_stage2_session_for_source_change(
    session: &mut ResourceStage2Session,
) -> Result<(), Stage2DomainError> {
    require_state(
        session,
        &[
            ResourceStage2SessionState::Running,
            ResourceStage2SessionState::Paused,
        ],
    )?;
    if session
        .nodes
        .iter()
        .any(|node| node.status == ResourceStage2NodeStatus::Running)
    {
        return Err(Stage2DomainError::invalid_state(
            "source-change completion fence requires no active Stage 2 run",
        ));
    }
    session.state = ResourceStage2SessionState::Frozen;
    bump(&mut session.revision)
}

pub fn reset_failed_stage2_node<S: Stage2RunWriteStore>(
    session: &mut ResourceStage2Session,
    pipeline: &ResourceStage2PipelineVersion,
    node_id: &str,
    store: &mut S,
) -> Result<Stage2CleanupCounts, Stage2DomainError> {
    validate_stage2_session_snapshot(session, pipeline)?;
    require_state(session, &[ResourceStage2SessionState::Failed])?;
    let order = stage2_topological_order(pipeline)?;
    let failed_index = order
        .iter()
        .position(|candidate| candidate == node_id)
        .ok_or_else(|| Stage2DomainError::not_found("failed node is missing"))?;
    if order[failed_index + 1..].iter().any(|later| {
        session
            .nodes
            .iter()
            .find(|node| node.node_id == *later)
            .is_some_and(|node| node.status != ResourceStage2NodeStatus::Pending)
    }) {
        return Err(Stage2DomainError::invalid_state(
            "cannot retry a node after downstream work has started",
        ));
    }
    let writer_run_id = session
        .nodes
        .iter()
        .find(|node| node.node_id == node_id)
        .filter(|node| node.status == ResourceStage2NodeStatus::Failed)
        .and_then(|node| node.writer_run_id.clone())
        .ok_or_else(|| Stage2DomainError::invalid_state("node has no failed writer run"))?;
    let counts = store.clear_exact_run_writes(&session.session_id, &writer_run_id)?;
    let node = session_node_mut(session, node_id)?;
    node.status = ResourceStage2NodeStatus::Pending;
    node.finalized = false;
    node.writer_run_id = None;
    node.error_code = None;
    bump(&mut node.revision)?;
    session.state = ResourceStage2SessionState::Running;
    bump(&mut session.revision)?;
    Ok(counts)
}

fn predecessors_complete(
    node_id: &str,
    pipeline: &ResourceStage2PipelineVersion,
    states: &BTreeMap<&str, &ResourceStage2NodeState>,
) -> bool {
    pipeline
        .edges
        .iter()
        .filter(|edge| edge.to_node == node_id)
        .all(|edge| {
            states.get(edge.from_node.as_str()).is_some_and(|state| {
                matches!(
                    state.status,
                    ResourceStage2NodeStatus::Succeeded | ResourceStage2NodeStatus::Skipped
                ) && state.finalized
            })
        })
}

fn session_node_mut<'a>(
    session: &'a mut ResourceStage2Session,
    node_id: &str,
) -> Result<&'a mut ResourceStage2NodeState, Stage2DomainError> {
    session
        .nodes
        .iter_mut()
        .find(|node| node.node_id == node_id)
        .ok_or_else(|| Stage2DomainError::not_found(format!("session node {node_id} is missing")))
}

fn require_run(
    node: &ResourceStage2NodeState,
    writer_run_id: &str,
) -> Result<(), Stage2DomainError> {
    if node.status != ResourceStage2NodeStatus::Running
        || node.writer_run_id.as_deref() != Some(writer_run_id)
    {
        return Err(Stage2DomainError::conflict(
            "node is not bound to the exact active writer run",
        ));
    }
    Ok(())
}

fn require_state(
    session: &ResourceStage2Session,
    allowed: &[ResourceStage2SessionState],
) -> Result<(), Stage2DomainError> {
    if !allowed.contains(&session.state) {
        return Err(Stage2DomainError::invalid_state(format!(
            "session state {:?} does not allow this transition",
            session.state
        )));
    }
    Ok(())
}

fn bump(value: &mut u64) -> Result<(), Stage2DomainError> {
    *value = value
        .checked_add(1)
        .ok_or_else(|| Stage2DomainError::conflict("revision overflow"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage2::{
        RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID, resolve_stage2_pipeline,
        seed_stage2_catalogs,
    };

    fn fixture() -> (ResourceStage2Session, ResourceStage2PipelineVersion) {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolve");
        let session = prepare_stage2_session(
            "session-1",
            "owner-1",
            1,
            "item-1",
            ResourceStage2Stage1SourceRef {
                record_id: "record-1".to_owned(),
                publication_revision: 1,
                data_revision: 1,
                index_revision: 1,
                stage_id: RESOURCE_STAGE1_PUBLICATION_STAGE_ID.to_owned(),
                schema_manifest_sha256: "a".repeat(64),
            },
            test_stage2_fact_context(&resolved),
            &resolved,
        )
        .expect("prepare");
        (session, resolved.pipeline)
    }

    fn succeed_next(
        session: &mut ResourceStage2Session,
        pipeline: &ResourceStage2PipelineVersion,
        run_id: &str,
    ) {
        let node_id = match next_stage2_runtime_action(session, pipeline).expect("next") {
            Stage2RuntimeAction::ExecuteInternal { node_id }
            | Stage2RuntimeAction::SubmitWorkbench { node_id, .. } => node_id,
            other => panic!("unexpected action: {other:?}"),
        };
        mark_stage2_node_started(session, pipeline, &node_id, run_id).expect("start node");
        reconcile_stage2_run(
            session,
            &node_id,
            run_id,
            Stage2RunOutcome::Succeeded {
                tool_finalized: true,
            },
        )
        .expect("reconcile");
    }

    #[test]
    fn missing_finalize_fails_the_double_gate() {
        let (mut session, pipeline) = fixture();
        start_stage2_session(&mut session, &pipeline).expect("start");
        mark_stage2_node_started(&mut session, &pipeline, "input", "run-1").expect("start input");
        reconcile_stage2_run(
            &mut session,
            "input",
            "run-1",
            Stage2RunOutcome::Succeeded {
                tool_finalized: false,
            },
        )
        .expect("reconcile");
        assert_eq!(session.state, ResourceStage2SessionState::Failed);
        assert_eq!(
            session.nodes[0].error_code.as_deref(),
            Some(STAGE2_FINALIZE_MISSING_CODE)
        );
    }

    #[test]
    fn uncertain_submission_marker_is_a_valid_running_fence() {
        let (mut session, pipeline) = fixture();
        start_stage2_session(&mut session, &pipeline).expect("start");
        mark_stage2_node_started(&mut session, &pipeline, "input", "run-1").expect("start input");
        session.nodes[0].error_code = Some(STAGE2_SUBMIT_OUTCOME_UNKNOWN_CODE.to_owned());
        validate_stage2_session_snapshot(&session, &pipeline)
            .expect("uncertain submit must survive the persistence validator");

        session.nodes[0].error_code = Some("resource.stage2.unexpected_running_error".to_owned());
        assert!(validate_stage2_session_snapshot(&session, &pipeline).is_err());
    }

    #[test]
    fn pause_does_not_cancel_or_clear_the_active_run() {
        let (mut session, pipeline) = fixture();
        start_stage2_session(&mut session, &pipeline).expect("start");
        mark_stage2_node_started(&mut session, &pipeline, "input", "run-1").expect("start input");
        pause_stage2_session(&mut session).expect("pause");
        assert_eq!(session.state, ResourceStage2SessionState::Paused);
        assert_eq!(session.nodes[0].writer_run_id.as_deref(), Some("run-1"));
        assert_eq!(session.nodes[0].status, ResourceStage2NodeStatus::Running);
        reconcile_stage2_run(
            &mut session,
            "input",
            "run-1",
            Stage2RunOutcome::Succeeded {
                tool_finalized: true,
            },
        )
        .expect("reconcile while paused");
        assert_eq!(session.state, ResourceStage2SessionState::Paused);
    }

    #[test]
    fn full_flow_stops_at_atomic_review_action() {
        let (mut session, pipeline) = fixture();
        start_stage2_session(&mut session, &pipeline).expect("start");
        for ordinal in 0..7 {
            succeed_next(&mut session, &pipeline, &format!("run-{ordinal}"));
        }
        assert!(matches!(
            next_stage2_runtime_action(&session, &pipeline).expect("review action"),
            Stage2RuntimeAction::CommitReadyForReview { .. }
        ));
        commit_stage2_ready_for_review(&mut session, &pipeline, "review-commit-1")
            .expect("commit review gate");
        assert_eq!(session.state, ResourceStage2SessionState::ReadyForReview);
    }

    #[test]
    fn skipped_branch_is_finalized_without_a_run_and_cannot_execute() {
        let (mut session, pipeline) = fixture();
        start_stage2_session(&mut session, &pipeline).expect("start");
        succeed_next(&mut session, &pipeline, "run-input");

        let before_skip = session.clone();
        assert!(
            mark_stage2_node_skipped(&mut session, &pipeline, "resource-definition", false)
                .is_err()
        );
        assert_eq!(session, before_skip);
        assert!(
            mark_stage2_node_skipped(&mut session, &pipeline, "resource-definition", true,).is_ok()
        );
        let skipped = session
            .nodes
            .iter()
            .find(|node| node.node_id == "resource-definition")
            .expect("skipped node");
        assert_eq!(skipped.status, ResourceStage2NodeStatus::Skipped);
        assert!(skipped.finalized);
        assert!(skipped.writer_run_id.is_none());
        assert_eq!(skipped.attempt_count, 0);
        assert!(skipped.error_code.is_none());
        let prior_node_revision = before_skip
            .nodes
            .iter()
            .find(|node| node.node_id == "resource-definition")
            .expect("pending node")
            .revision;
        assert_eq!(skipped.revision, prior_node_revision + 1);

        let after_skip = session.clone();
        mark_stage2_node_skipped(&mut session, &pipeline, "resource-definition", true)
            .expect("retrying the same approved skip is idempotent");
        assert_eq!(session, after_skip);

        assert!(
            mark_stage2_node_started(&mut session, &pipeline, "resource-definition", "forged-run",)
                .is_err()
        );
        assert!(
            reconcile_stage2_run(
                &mut session,
                "resource-definition",
                "forged-run",
                Stage2RunOutcome::Succeeded {
                    tool_finalized: true,
                },
            )
            .is_err()
        );
        assert_eq!(session, after_skip);

        assert!(
            mark_stage2_node_skipped(
                &mut session,
                &pipeline,
                pipeline.terminal_node_id.as_str(),
                true,
            )
            .is_err()
        );
    }

    struct CleanupStore {
        seen: Option<(String, String)>,
    }

    impl Stage2RunWriteStore for CleanupStore {
        fn clear_exact_run_writes(
            &mut self,
            session_id: &str,
            writer_run_id: &str,
        ) -> Result<Stage2CleanupCounts, Stage2DomainError> {
            self.seen = Some((session_id.to_owned(), writer_run_id.to_owned()));
            Ok(Stage2CleanupCounts {
                candidate_fields: 2,
                verifications: 0,
                artifacts: 1,
            })
        }
    }

    #[test]
    fn retry_cleans_only_the_failed_writer_run_in_the_same_generation() {
        let (mut session, pipeline) = fixture();
        start_stage2_session(&mut session, &pipeline).expect("start");
        mark_stage2_node_started(&mut session, &pipeline, "input", "failed-run")
            .expect("start input");
        reconcile_stage2_run(
            &mut session,
            "input",
            "failed-run",
            Stage2RunOutcome::Failed {
                error_code: "test.failure".to_owned(),
            },
        )
        .expect("fail");
        let prior_generation = session.generation;
        let mut store = CleanupStore { seen: None };
        let counts =
            reset_failed_stage2_node(&mut session, &pipeline, "input", &mut store).expect("reset");
        assert_eq!(counts.candidate_fields, 2);
        assert_eq!(
            store.seen,
            Some(("session-1".to_owned(), "failed-run".to_owned()))
        );
        assert_eq!(session.generation, prior_generation);
        assert_eq!(session.nodes[0].status, ResourceStage2NodeStatus::Pending);
        assert_eq!(session.nodes[0].writer_run_id, None);
        assert_eq!(session.nodes[0].attempt_count, 1);
        mark_stage2_node_started(&mut session, &pipeline, "input", "retry-run")
            .expect("start fresh retry run");
        assert_eq!(session.nodes[0].attempt_count, 2);
    }

    struct CancelGateway {
        runs: Vec<String>,
    }

    impl Stage2LlmRunGateway for CancelGateway {
        fn cancel_run(&mut self, run_id: &str) -> Result<(), Stage2DomainError> {
            self.runs.push(run_id.to_owned());
            Ok(())
        }
    }

    #[test]
    fn cancel_reentry_is_idempotent_and_restart_requires_a_new_generation() {
        let (mut session, pipeline) = fixture();
        start_stage2_session(&mut session, &pipeline).expect("start");
        mark_stage2_node_started(&mut session, &pipeline, "input", "run-1").expect("start input");
        let mut gateway = CancelGateway { runs: Vec::new() };
        begin_stage2_cancellation(&mut session, &mut gateway).expect("begin cancel");
        assert_eq!(gateway.runs, vec!["run-1"]);
        begin_stage2_cancellation(&mut session, &mut gateway).expect("retry cancel");
        assert_eq!(gateway.runs, vec!["run-1", "run-1"]);

        let (mut restarted, pipeline) = fixture();
        start_stage2_session(&mut restarted, &pipeline).expect("start");
        mark_stage2_node_started(&mut restarted, &pipeline, "input", "lost-run")
            .expect("start input");
        let generation = restarted.generation;
        freeze_stage2_session_after_restart(&mut restarted).expect("freeze");
        assert_eq!(restarted.state, ResourceStage2SessionState::Frozen);
        assert_eq!(restarted.generation, generation);
        assert_eq!(
            restarted.nodes[0].error_code.as_deref(),
            Some(STAGE2_RESTART_FROZEN_CODE)
        );
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolve");
        let next = prepare_next_stage2_generation("session-2", &restarted, &resolved)
            .expect("new generation");
        assert_eq!(next.generation, generation + 1);
        assert_eq!(next.state, ResourceStage2SessionState::Prepared);
        assert!(next.nodes.iter().all(|node| {
            node.status == ResourceStage2NodeStatus::Pending
                && node.writer_run_id.is_none()
                && node.attempt_count == 0
                && !node.finalized
        }));
    }

    struct FlakyCancelGateway {
        calls: Vec<String>,
        failed_once: bool,
    }

    impl Stage2LlmRunGateway for FlakyCancelGateway {
        fn cancel_run(&mut self, run_id: &str) -> Result<(), Stage2DomainError> {
            self.calls.push(run_id.to_owned());
            if run_id == "run-b" && !self.failed_once {
                self.failed_once = true;
                return Err(Stage2DomainError::new(
                    Stage2DomainErrorKind::Gateway,
                    "temporary cancellation failure",
                ));
            }
            Ok(())
        }
    }

    #[test]
    fn cancellation_can_retry_after_one_of_multiple_runs_fails() {
        let (mut session, _) = fixture();
        session.state = ResourceStage2SessionState::Running;
        for (node, run_id) in session.nodes.iter_mut().take(2).zip(["run-a", "run-b"]) {
            node.status = ResourceStage2NodeStatus::Running;
            node.writer_run_id = Some(run_id.to_owned());
            node.attempt_count = 1;
            node.finalized = false;
        }
        let mut gateway = FlakyCancelGateway {
            calls: Vec::new(),
            failed_once: false,
        };
        assert!(begin_stage2_cancellation(&mut session, &mut gateway).is_err());
        assert_eq!(session.state, ResourceStage2SessionState::Cancelling);
        begin_stage2_cancellation(&mut session, &mut gateway).expect("retry cancellation");
        assert_eq!(gateway.calls, vec!["run-a", "run-b", "run-a", "run-b"]);
    }
}
