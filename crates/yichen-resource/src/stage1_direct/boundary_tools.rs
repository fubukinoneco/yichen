//! Fixed A-stage boundary tool service.

use std::collections::BTreeMap;

use yichen_contracts::{
    ResourceStage1BoundaryReadAction, ResourceStage1BoundaryWriteAction,
    ResourceStage1CandidateDraft, ResourceStage1PendingResource,
    ResourceStage1PendingResourceVersionState, ResourceStage1SessionStage,
    ResourceStage1SessionStatus, ResourceStage1ToolAction, ResourceStage1ToolResult,
    ResourceStage1TrustedToolCall,
};

use super::pending_repository::{
    PrepareToolCallOutcome, Stage1PendingMutation, Stage1PendingMutationBody,
    Stage1PendingRepository, commit_with_receipt, hash_value, next_revision, prepare_tool_call,
    read_result, receipt, revision_conflict, validation_failure,
};

pub(crate) fn execute<R>(
    repository: &R,
    call: &ResourceStage1TrustedToolCall,
    now_unix_ms: u64,
) -> Result<ResourceStage1ToolResult, R::Error>
where
    R: Stage1PendingRepository,
{
    let prepared = match prepare_tool_call(repository, call, now_unix_ms)? {
        PrepareToolCallOutcome::Ready(prepared) => prepared,
        PrepareToolCallOutcome::Result(result) => return Ok(result),
    };
    let action = match &call.request.action {
        ResourceStage1ToolAction::BoundaryRead(action) => BoundaryAction::Read(action),
        ResourceStage1ToolAction::BoundaryWrite(action) => BoundaryAction::Write(action),
        _ => unreachable!("dispatcher sends only A-stage actions"),
    };
    if let Err(result) = validate_boundary_state(
        prepared.tool,
        prepared.snapshot.current_revision,
        &prepared.snapshot.session,
        matches!(&action, BoundaryAction::Write(_)),
    ) {
        return Ok(result);
    }
    match action {
        BoundaryAction::Read(action) => repository
            .read_boundary(&prepared.snapshot, action)
            .map(|page| read_result(prepared.tool, prepared.snapshot.current_revision, page)),
        BoundaryAction::Write(action) => {
            if call.request.base_revision != prepared.snapshot.current_revision {
                return Ok(revision_conflict(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "stale_revision",
                ));
            }
            if boundary_draft_revision(action) != prepared.snapshot.binding.semantic_revision {
                return Ok(validation_failure(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "draft_revision_mismatch",
                    "草稿版本必须使用最近一次 context 返回的 draft_revision。",
                ));
            }
            let next = match next_revision(prepared.tool, prepared.snapshot.current_revision) {
                Ok(next) => next,
                Err(result) => return Ok(result),
            };
            let mut session = prepared.snapshot.session.clone();
            if now_unix_ms < session.updated_at_unix_ms {
                return Ok(validation_failure(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "invalid_timestamp",
                    "写入时间不能早于会话当前时间。",
                ));
            }
            session.state_revision = next;
            session.updated_at_unix_ms = now_unix_ms;
            let candidates = match action {
                ResourceStage1BoundaryWriteAction::UpsertCandidateBatch {
                    draft_revision,
                    candidates,
                } => match build_upserts(
                    &prepared,
                    &call.context.public_run_id,
                    next,
                    *draft_revision,
                    candidates,
                ) {
                    Ok(rows) => rows,
                    Err(result) => return Ok(result),
                },
                ResourceStage1BoundaryWriteAction::RemoveCandidateBatch {
                    draft_revision,
                    candidate_local_keys,
                } => match build_removals(
                    &prepared,
                    &call.context.public_run_id,
                    next,
                    *draft_revision,
                    candidate_local_keys,
                ) {
                    Ok(rows) => rows,
                    Err(result) => return Ok(result),
                },
                ResourceStage1BoundaryWriteAction::Finalize { draft_revision } => {
                    match build_finalization(
                        &prepared,
                        &call.context.public_run_id,
                        next,
                        *draft_revision,
                    ) {
                        Ok(rows) => rows,
                        Err(result) => return Ok(result),
                    }
                }
            };
            let agent_finalized =
                matches!(action, ResourceStage1BoundaryWriteAction::Finalize { .. });
            let receipt = receipt(
                &prepared.request_sha256,
                next,
                candidates.len() as u64,
                agent_finalized,
            );
            let mutation = Stage1PendingMutation {
                context: call.context.clone(),
                expected_revision: prepared.snapshot.current_revision,
                request_sha256: prepared.request_sha256.clone(),
                receipt,
                body: Stage1PendingMutationBody::Boundary {
                    session,
                    candidates,
                },
            };
            // The mutation locks the A draft only.  The executor moves the
            // run binding to AgentFinalized after it durably receives this
            // receipt; it alone can later confirm the boundary.
            commit_with_receipt(repository, &prepared, mutation)
        }
    }
}

enum BoundaryAction<'a> {
    Read(&'a ResourceStage1BoundaryReadAction),
    Write(&'a ResourceStage1BoundaryWriteAction),
}

const fn boundary_draft_revision(action: &ResourceStage1BoundaryWriteAction) -> u64 {
    match action {
        ResourceStage1BoundaryWriteAction::UpsertCandidateBatch { draft_revision, .. }
        | ResourceStage1BoundaryWriteAction::RemoveCandidateBatch { draft_revision, .. }
        | ResourceStage1BoundaryWriteAction::Finalize { draft_revision } => *draft_revision,
    }
}

#[allow(clippy::result_large_err)]
fn validate_boundary_state(
    tool: yichen_contracts::ResourceStage1ToolName,
    current_revision: u64,
    session: &yichen_contracts::ResourceStage1Session,
    is_write: bool,
) -> Result<(), ResourceStage1ToolResult> {
    if session.stage != ResourceStage1SessionStage::Boundary {
        return Err(validation_failure(
            tool,
            current_revision,
            "stage_not_boundary",
            "当前会话不在资源边界阶段。",
        ));
    }
    if is_write
        && !matches!(
            session.status,
            ResourceStage1SessionStatus::Running | ResourceStage1SessionStatus::Paused
        )
    {
        return Err(validation_failure(
            tool,
            current_revision,
            "boundary_not_writable",
            "边界任务未处于可写入状态。",
        ));
    }
    Ok(())
}

#[allow(clippy::result_large_err)]
fn build_upserts(
    prepared: &super::pending_repository::PreparedToolCall,
    writer_run_id: &str,
    writer_revision: u64,
    draft_revision: u64,
    candidates: &[ResourceStage1CandidateDraft],
) -> Result<Vec<ResourceStage1PendingResource>, ResourceStage1ToolResult> {
    let local_ids = candidates
        .iter()
        .map(|candidate| {
            (
                candidate.local_key.as_str(),
                canonical_candidate_id(
                    &prepared.snapshot.session.session_id,
                    prepared.snapshot.session.generation,
                    draft_revision,
                    &candidate.local_key,
                ),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let existing = prepared
        .snapshot
        .candidates
        .iter()
        .map(|candidate| (candidate.candidate_id.as_str(), candidate))
        .collect::<BTreeMap<_, _>>();
    let mut rows = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let candidate_id = local_ids
            .get(candidate.local_key.as_str())
            .expect("candidate local map is complete")
            .clone();
        if let Some(previous) = existing.get(candidate_id.as_str())
            && previous.version_state != ResourceStage1PendingResourceVersionState::Draft
        {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "candidate_locked",
                "已锁定的边界草稿不能被模型再次改写。",
            ));
        }
        let parent_candidate_id = resolve_parent(
            prepared,
            draft_revision,
            &candidate_id,
            candidate.candidate_value.parent_candidate_ref.as_deref(),
            &local_ids,
            &existing,
        )?;
        let mut row = ResourceStage1PendingResource {
            session_id: prepared.snapshot.session.session_id.clone(),
            generation: prepared.snapshot.session.generation,
            candidate_id,
            draft_revision,
            version_state: ResourceStage1PendingResourceVersionState::Draft,
            target_kind: candidate.candidate_value.target_kind,
            parent_candidate_id,
            mechanical_label: candidate.candidate_value.mechanical_label.clone(),
            relation: candidate.candidate_value.relation,
            containing_group: candidate.candidate_value.containing_group.clone(),
            source_node_refs: candidate.candidate_value.source_node_refs.clone(),
            component_refs: candidate.candidate_value.component_refs.clone(),
            attachment_refs: candidate.candidate_value.attachment_refs.clone(),
            excluded_refs: candidate.candidate_value.excluded_refs.clone(),
            snapshot_selectors: candidate.candidate_value.snapshot_selectors.clone(),
            boundary_state: candidate.candidate_value.boundary_state,
            boundary_note: candidate.candidate_value.boundary_note.clone(),
            source_fence_sha256: prepared.snapshot.session.source_fence_sha256.clone(),
            schema_id: "resource.stage1.pending".to_owned(),
            schema_version: 1,
            writer_run_id: writer_run_id.to_owned(),
            writer_revision,
            row_sha256: String::new(),
        };
        row.row_sha256 = pending_resource_hash(&row);
        if row.validate().is_err() {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "invalid_candidate_projection",
                "资源项草稿无法写入待审核表。",
            ));
        }
        rows.push(row);
    }
    Ok(rows)
}

#[allow(clippy::result_large_err)]
fn build_removals(
    prepared: &super::pending_repository::PreparedToolCall,
    writer_run_id: &str,
    writer_revision: u64,
    draft_revision: u64,
    local_keys: &[String],
) -> Result<Vec<ResourceStage1PendingResource>, ResourceStage1ToolResult> {
    let mut rows = Vec::with_capacity(local_keys.len());
    for local_key in local_keys {
        let candidate_id = canonical_candidate_id(
            &prepared.snapshot.session.session_id,
            prepared.snapshot.session.generation,
            draft_revision,
            local_key,
        );
        let Some(previous) = prepared
            .snapshot
            .candidates
            .iter()
            .find(|candidate| candidate.candidate_id == candidate_id)
        else {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "candidate_not_found",
                "待移除的资源项草稿不存在。",
            ));
        };
        if previous.draft_revision != draft_revision
            || previous.version_state != ResourceStage1PendingResourceVersionState::Draft
        {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "candidate_locked",
                "该资源项草稿不再允许移除。",
            ));
        }
        let mut row = previous.clone();
        row.version_state = ResourceStage1PendingResourceVersionState::Superseded;
        row.writer_run_id = writer_run_id.to_owned();
        row.writer_revision = writer_revision;
        row.row_sha256 = pending_resource_hash(&row);
        rows.push(row);
    }
    Ok(rows)
}

#[allow(clippy::result_large_err)]
fn build_finalization(
    prepared: &super::pending_repository::PreparedToolCall,
    writer_run_id: &str,
    writer_revision: u64,
    draft_revision: u64,
) -> Result<Vec<ResourceStage1PendingResource>, ResourceStage1ToolResult> {
    let mut rows = prepared
        .snapshot
        .candidates
        .iter()
        .filter(|candidate| {
            candidate.draft_revision == draft_revision
                && candidate.version_state == ResourceStage1PendingResourceVersionState::Draft
        })
        .cloned()
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return Err(validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "empty_boundary_draft",
            "没有可锁定的资源项草稿。",
        ));
    }
    for row in &mut rows {
        row.version_state = ResourceStage1PendingResourceVersionState::AgentFinalized;
        row.writer_run_id = writer_run_id.to_owned();
        row.writer_revision = writer_revision;
        row.row_sha256 = pending_resource_hash(row);
    }
    Ok(rows)
}

#[allow(clippy::result_large_err)]
fn resolve_parent(
    prepared: &super::pending_repository::PreparedToolCall,
    draft_revision: u64,
    candidate_id: &str,
    parent_ref: Option<&str>,
    local_ids: &BTreeMap<&str, String>,
    existing: &BTreeMap<&str, &ResourceStage1PendingResource>,
) -> Result<Option<String>, ResourceStage1ToolResult> {
    let Some(parent_ref) = parent_ref else {
        return Ok(None);
    };
    // A prior upsert batch exposes model-facing local keys, not the opaque
    // canonical database ID. Re-derive that ID under the protected draft fence
    // before considering legacy canonical references.
    let canonical_parent_id = canonical_candidate_id(
        &prepared.snapshot.session.session_id,
        prepared.snapshot.session.generation,
        draft_revision,
        parent_ref,
    );
    let parent_candidate_id = local_ids
        .get(parent_ref)
        .cloned()
        .or_else(|| {
            existing
                .get(canonical_parent_id.as_str())
                .and_then(|candidate| {
                    (candidate.draft_revision == draft_revision
                        && candidate.version_state
                            != ResourceStage1PendingResourceVersionState::Superseded)
                        .then(|| canonical_parent_id.clone())
                })
        })
        .or_else(|| {
            existing.get(parent_ref).and_then(|candidate| {
                (candidate.draft_revision == draft_revision
                    && candidate.version_state
                        != ResourceStage1PendingResourceVersionState::Superseded)
                    .then(|| parent_ref.to_owned())
            })
        })
        .ok_or_else(|| {
            validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "untrusted_parent_candidate",
                "父级资源项必须来自当前草稿或同一受信草稿。",
            )
        })?;
    if parent_candidate_id == candidate_id {
        return Err(validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "candidate_self_parent",
            "资源项不能把自身作为父级。",
        ));
    }
    Ok(Some(parent_candidate_id))
}

/// Converts the model's bounded local key to a service-owned canonical ID.
/// The mapping is deterministic inside exactly one session generation and
/// draft revision, which makes remove/retry safe without accepting a model
/// supplied database identifier.
pub(crate) fn canonical_candidate_id(
    session_id: &str,
    generation: u64,
    draft_revision: u64,
    local_key: &str,
) -> String {
    format!(
        "candidate_{}",
        hash_value(&(
            "resource_stage1_candidate",
            session_id,
            generation,
            draft_revision,
            local_key,
        ))
    )
}

fn pending_resource_hash(row: &ResourceStage1PendingResource) -> String {
    let mut hashable = row.clone();
    hashable.row_sha256.clear();
    hash_value(&hashable)
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        ResourceStage1BoundaryState, ResourceStage1PendingResourceRelation,
        ResourceStage1PendingResourceTargetKind, ResourceStage1RunBindingStage,
        ResourceStage1RunBindingState, ResourceStage1SessionStage, ResourceStage1SessionStatus,
        ResourceStage1ToolAction, ResourceStage1ToolResultDisposition,
    };

    use super::*;
    use crate::stage1_direct::{Stage1DirectToolService, test_fixtures, test_support};

    fn candidate(local_key: &str) -> ResourceStage1CandidateDraft {
        ResourceStage1CandidateDraft {
            local_key: local_key.to_owned(),
            candidate_value: yichen_contracts::ResourceStage1CandidateValue {
                target_kind: ResourceStage1PendingResourceTargetKind::Package,
                parent_candidate_ref: None,
                mechanical_label: "Package root".to_owned(),
                relation: ResourceStage1PendingResourceRelation::Standalone,
                containing_group: None,
                source_node_refs: vec!["node_root".to_owned()],
                component_refs: Vec::new(),
                attachment_refs: Vec::new(),
                excluded_refs: Vec::new(),
                snapshot_selectors: Vec::new(),
                boundary_state: ResourceStage1BoundaryState::Ready,
                boundary_note: None,
            },
        }
    }

    #[test]
    fn boundary_write_maps_local_key_replays_and_locks_without_publication() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Boundary);
        let binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Boundary, "root_target");
        let repository = test_support::InMemoryStage1PendingRepository::new(
            session,
            vec![binding.clone()],
            None,
            Vec::new(),
        );
        let service = Stage1DirectToolService::new(&repository);
        let upsert = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::BoundaryWrite(
                ResourceStage1BoundaryWriteAction::UpsertCandidateBatch {
                    draft_revision: 1,
                    candidates: vec![candidate("root")],
                },
            ),
            1,
            "idem_boundary_upsert",
        );

        let first = service.execute(&upsert, 10).expect("in-memory write");
        assert_eq!(
            first.disposition,
            ResourceStage1ToolResultDisposition::Applied,
            "{first:?}"
        );
        assert_eq!(first.current_revision, 2);
        let row = repository.candidates().pop().expect("candidate row");
        assert_eq!(
            row.candidate_id,
            canonical_candidate_id("session_1", 1, 1, "root")
        );
        assert_eq!(
            row.version_state,
            ResourceStage1PendingResourceVersionState::Draft
        );

        let replay = service.execute(&upsert, 11).expect("idempotent replay");
        assert_eq!(
            replay.disposition,
            ResourceStage1ToolResultDisposition::Replayed
        );
        assert_eq!(replay.current_revision, 2);

        let finalize = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::BoundaryWrite(ResourceStage1BoundaryWriteAction::Finalize {
                draft_revision: 1,
            }),
            2,
            "idem_boundary_finalize",
        );
        let finalized = service.execute(&finalize, 12).expect("finalize");
        assert_eq!(
            finalized.disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        assert!(finalized.receipt.expect("receipt").agent_finalized);
        assert_eq!(
            repository.candidates()[0].version_state,
            ResourceStage1PendingResourceVersionState::AgentFinalized
        );
        assert_eq!(
            repository
                .binding(&binding.binding_id)
                .expect("binding remains durable")
                .state,
            ResourceStage1RunBindingState::AgentFinalized
        );

        let blocked = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::BoundaryWrite(
                ResourceStage1BoundaryWriteAction::UpsertCandidateBatch {
                    draft_revision: 1,
                    candidates: vec![candidate("root")],
                },
            ),
            3,
            "idem_after_finalize",
        );
        assert_eq!(
            service
                .execute(&blocked, 13)
                .expect("locked write")
                .disposition,
            ResourceStage1ToolResultDisposition::Forbidden
        );
    }

    #[test]
    fn boundary_child_can_reference_a_parent_local_key_from_an_earlier_batch() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Boundary);
        let binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Boundary, "root_target");
        let repository = test_support::InMemoryStage1PendingRepository::new(
            session,
            vec![binding.clone()],
            None,
            Vec::new(),
        );
        let service = Stage1DirectToolService::new(&repository);
        let root = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::BoundaryWrite(
                ResourceStage1BoundaryWriteAction::UpsertCandidateBatch {
                    draft_revision: 1,
                    candidates: vec![candidate("root")],
                },
            ),
            1,
            "idem_parent_batch",
        );
        assert_eq!(
            service
                .execute(&root, 10)
                .expect("write parent")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );

        let mut child = candidate("track");
        child.candidate_value.target_kind = ResourceStage1PendingResourceTargetKind::Item;
        child.candidate_value.parent_candidate_ref = Some("root".to_owned());
        child.candidate_value.relation = ResourceStage1PendingResourceRelation::Primary;
        child.candidate_value.mechanical_label = "Track".to_owned();
        let child_write = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::BoundaryWrite(
                ResourceStage1BoundaryWriteAction::UpsertCandidateBatch {
                    draft_revision: 1,
                    candidates: vec![child],
                },
            ),
            2,
            "idem_child_batch",
        );
        assert_eq!(
            service
                .execute(&child_write, 11)
                .expect("the earlier-batch local key resolves under the same draft fence")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let child_row = repository
            .candidates()
            .into_iter()
            .find(|row| row.candidate_id == canonical_candidate_id("session_1", 1, 1, "track"))
            .expect("child row persisted");
        assert_eq!(
            child_row.parent_candidate_id.as_deref(),
            Some(canonical_candidate_id("session_1", 1, 1, "root").as_str())
        );
    }

    #[test]
    fn stage1_repair_boundary_write_rejects_current_revision_used_as_draft_revision() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Boundary);
        let binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Boundary, "root_target");
        let repository = test_support::InMemoryStage1PendingRepository::new(
            session,
            vec![binding.clone()],
            None,
            Vec::new(),
        );
        let service = Stage1DirectToolService::new(&repository);
        let first = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::BoundaryWrite(
                ResourceStage1BoundaryWriteAction::UpsertCandidateBatch {
                    draft_revision: 1,
                    candidates: vec![candidate("root")],
                },
            ),
            1,
            "idem_correct_draft",
        );
        assert_eq!(
            service
                .execute(&first, 10)
                .expect("first write")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );

        let confused = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::BoundaryWrite(
                ResourceStage1BoundaryWriteAction::UpsertCandidateBatch {
                    // The previous write returned current_revision=2, but the
                    // context-owned draft revision remains 1.
                    draft_revision: 2,
                    candidates: vec![candidate("extra")],
                },
            ),
            2,
            "idem_wrong_draft",
        );
        let result = service
            .execute(&confused, 11)
            .expect("wrong draft is a model-visible validation failure");

        assert_eq!(
            result.disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        assert_eq!(result.current_revision, 2);
        assert_eq!(result.issues[0].code, "draft_revision_mismatch");
        assert_eq!(repository.candidates().len(), 1);
    }

    #[test]
    fn already_submitted_boundary_task_can_reach_a_write_checkpoint_while_paused() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Boundary);
        session.status = ResourceStage1SessionStatus::Paused;
        session.paused_from_status = Some(ResourceStage1SessionStatus::Running);
        let binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Boundary, "root_target");
        let repository = test_support::InMemoryStage1PendingRepository::new(
            session,
            vec![binding.clone()],
            None,
            Vec::new(),
        );
        let service = Stage1DirectToolService::new(&repository);
        let write = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::BoundaryWrite(
                ResourceStage1BoundaryWriteAction::UpsertCandidateBatch {
                    draft_revision: 1,
                    candidates: vec![candidate("root")],
                },
            ),
            1,
            "idem_pause_checkpoint",
        );

        assert_eq!(
            service
                .execute(&write, 10)
                .expect("active task reaches a durable checkpoint")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
    }
}
