//! Fixed C-stage independent verification tool service.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use yichen_contracts::{
    ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineUnknownPolicy,
    ResourceStage1FactFieldVerificationInput, ResourceStage1PendingFactField,
    ResourceStage1PendingFactTarget, ResourceStage1ResearchStatus, ResourceStage1SessionStage,
    ResourceStage1SessionStatus, ResourceStage1ToolAction, ResourceStage1ToolReadPage,
    ResourceStage1ToolResult, ResourceStage1TrustedToolCall, ResourceStage1VerificationReadAction,
    ResourceStage1VerificationState, ResourceStage1VerificationStatus,
    ResourceStage1VerificationVerdict, ResourceStage1VerificationWriteAction,
};

use super::pending_repository::{
    PrepareToolCallOutcome, Stage1PendingMutation, Stage1PendingMutationBody,
    Stage1PendingRepository, Stage1ReadCoverageAdvance, Stage1ReadCoverageStream,
    commit_with_receipt, hash_value, next_revision, prepare_tool_call, read_result, receipt,
    revision_conflict, validation_failure, validation_failure_with_field_value_paths,
    validation_failure_with_repair,
};
use crate::pipeline_field_io::validate_stage1_field_value;
use crate::stage1_direct::policy::Stage1FrozenFieldCatalog;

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
        ResourceStage1ToolAction::VerificationRead(action) => VerificationAction::Read(action),
        ResourceStage1ToolAction::VerificationWrite(action) => VerificationAction::Write(action),
        _ => unreachable!("dispatcher sends only C-stage actions"),
    };
    let target = match validate_verification_context(
        prepared.tool,
        prepared.snapshot.current_revision,
        &prepared.snapshot,
        matches!(&action, VerificationAction::Write(_)),
    ) {
        Ok(target) => target,
        Err(result) => return Ok(result),
    };
    match action {
        VerificationAction::Read(action) => {
            read_verification_action(repository, &prepared, target, action)
        }
        VerificationAction::Write(action) => {
            if call.request.base_revision != prepared.snapshot.current_revision {
                return Ok(revision_conflict(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "stale_revision",
                ));
            }
            let next = match next_revision(prepared.tool, prepared.snapshot.current_revision) {
                Ok(next) => next,
                Err(result) => return Ok(result),
            };
            let result = build_verification_write(
                &prepared,
                target,
                action,
                &call.context.public_run_id,
                next,
            );
            let (target, fields, written_row_count, agent_finalized) = match result {
                Ok(result) => result,
                Err(result) => return Ok(result),
            };
            let receipt = receipt(
                &prepared.request_sha256,
                next,
                written_row_count,
                agent_finalized,
            );
            let mutation = Stage1PendingMutation {
                context: call.context.clone(),
                expected_revision: prepared.snapshot.current_revision,
                request_sha256: prepared.request_sha256.clone(),
                receipt,
                body: Stage1PendingMutationBody::Verification { target, fields },
            };
            // This locks C's independent verification result only.  Review
            // decisions and official index/publication writes stay outside
            // every model tool path.
            commit_with_receipt(repository, &prepared, mutation)
        }
    }
}

enum VerificationAction<'a> {
    Read(&'a ResourceStage1VerificationReadAction),
    Write(&'a ResourceStage1VerificationWriteAction),
}

#[allow(clippy::result_large_err)]
fn validate_verification_context(
    tool: yichen_contracts::ResourceStage1ToolName,
    current_revision: u64,
    snapshot: &super::pending_repository::Stage1PendingToolSnapshot,
    is_write: bool,
) -> Result<&ResourceStage1PendingFactTarget, ResourceStage1ToolResult> {
    let catalog = Stage1FrozenFieldCatalog::from_session(&snapshot.session).map_err(|_| {
        validation_failure(
            tool,
            current_revision,
            "invalid_frozen_field_policy",
            "本批次冻结字段适用性不可用。",
        )
    })?;
    if !matches!(
        snapshot.session.stage,
        ResourceStage1SessionStage::Research | ResourceStage1SessionStage::Verification
    ) {
        return Err(validation_failure(
            tool,
            current_revision,
            "stage_not_verification",
            "当前会话不接受事实核查。",
        ));
    }
    if is_write
        && !matches!(
            snapshot.session.status,
            ResourceStage1SessionStatus::Running | ResourceStage1SessionStatus::Paused
        )
    {
        return Err(validation_failure(
            tool,
            current_revision,
            "verification_not_writable",
            "事实核查任务未处于可写入状态。",
        ));
    }
    let Some(target) = snapshot.target.as_ref() else {
        return Err(super::pending_repository::not_found(tool, current_revision));
    };
    if target.session_id != snapshot.session.session_id
        || target.generation != snapshot.session.generation
        || target.target_id != snapshot.binding.target_id
        || target.validate().is_err()
    {
        return Err(validation_failure(
            tool,
            current_revision,
            "invalid_pending_target",
            "待审核资源项不属于当前会话。",
        ));
    }
    if catalog.fields_for_target(target).is_err() {
        return Err(validation_failure(
            tool,
            current_revision,
            "invalid_target_classification",
            "当前资源的分类不属于冻结的目标分类合同。",
        ));
    }
    if is_write
        && (target.research_status != ResourceStage1ResearchStatus::Confirmed
            || target.verification_status != ResourceStage1VerificationStatus::Running)
    {
        return Err(validation_failure(
            tool,
            current_revision,
            "verification_target_not_ready",
            "事实索引尚未经受信执行器确认，不能开始核查。",
        ));
    }
    Ok(target)
}

fn read_verification_action<R>(
    repository: &R,
    prepared: &super::pending_repository::PreparedToolCall,
    target: &ResourceStage1PendingFactTarget,
    action: &ResourceStage1VerificationReadAction,
) -> Result<ResourceStage1ToolResult, R::Error>
where
    R: Stage1PendingRepository,
{
    let catalog = Stage1FrozenFieldCatalog::from_session(&prepared.snapshot.session)
        .expect("verification context validates the frozen field policy");
    let classifications = catalog.classification_definitions_for_target(target.target_kind);
    match action {
        ResourceStage1VerificationReadAction::Context => Ok(read_result(
            prepared.tool,
            prepared.snapshot.current_revision,
            ResourceStage1ToolReadPage {
                entries: vec![json!({
                    "target": target,
                    "fields": applicable_field_contracts(&prepared.snapshot.session, target),
                    "classification_definitions": classifications,
                })],
                next_cursor: None,
                complete: true,
            },
        )),
        ResourceStage1VerificationReadAction::ReadFieldPage { cursor, page_size } => covered_page(
            repository,
            prepared,
            Stage1ReadCoverageStream::Fields,
            cursor.as_deref(),
            *page_size,
            relevant_fields(&prepared.snapshot.fields, &catalog, target),
        ),
        ResourceStage1VerificationReadAction::ReadClassificationPage { cursor, page_size } => {
            covered_page(
                repository,
                prepared,
                Stage1ReadCoverageStream::Classification,
                cursor.as_deref(),
                *page_size,
                classifications
                    .iter()
                    .map(|value| serde_json::to_value(value).expect("classification serializes"))
                    .collect(),
            )
        }
    }
}

type VerificationWrite = (
    ResourceStage1PendingFactTarget,
    Vec<ResourceStage1PendingFactField>,
    u64,
    bool,
);

#[allow(clippy::result_large_err)]
fn build_verification_write(
    prepared: &super::pending_repository::PreparedToolCall,
    target: &ResourceStage1PendingFactTarget,
    action: &ResourceStage1VerificationWriteAction,
    writer_run_id: &str,
    next_revision: u64,
) -> Result<VerificationWrite, ResourceStage1ToolResult> {
    let mut next_target = target.clone();
    next_target.row_revision = next_revision;
    next_target.writer_verification_run_id = Some(writer_run_id.to_owned());
    match action {
        ResourceStage1VerificationWriteAction::UpsertIdentityVerification {
            state,
            suggested_identity,
            sources,
            note,
        } => {
            if *state == ResourceStage1VerificationState::Confirmed
                && suggested_identity.is_some()
                && suggested_identity != &target.identity_candidate
            {
                return Err(validation_failure_with_repair(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "confirmed_identity_suggestion_mismatch",
                    "确认身份时 suggested_identity 必须为 null 或与研究候选完全一致。",
                    "action.suggested_identity",
                    "identity",
                    Value::Null,
                    "use_null_for_confirmed_identity",
                ));
            }
            next_target.identity_verification = Some(*state);
            next_target.identity_verification_candidate = suggested_identity.clone();
            next_target.identity_verification_sources = sources.clone();
            next_target.identity_verification_note = note.clone();
            validate_target_projection(prepared, &next_target)?;
            Ok((next_target, Vec::new(), 1, false))
        }
        ResourceStage1VerificationWriteAction::UpsertClassificationVerification {
            state,
            suggested_classification_id,
            sources,
            note,
        } => {
            let catalog = frozen_catalog(prepared)?;
            if let Some(classification_id) = suggested_classification_id
                && !catalog.classification_is_allowed(target.target_kind, classification_id)
            {
                return Err(validation_failure(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "unknown_classification",
                    "建议分类必须来自本批次冻结的分类管道。",
                ));
            }
            next_target.classification_verification = Some(*state);
            next_target.classification_verification_id = suggested_classification_id.clone();
            next_target.classification_verification_sources = sources.clone();
            next_target.classification_verification_note = note.clone();
            validate_target_projection(prepared, &next_target)?;
            Ok((next_target, Vec::new(), 1, false))
        }
        ResourceStage1VerificationWriteAction::UpsertFieldVerifications { fields } => {
            let rows = update_verification_fields(prepared, target, fields)?;
            validate_target_projection(prepared, &next_target)?;
            Ok((next_target, rows.clone(), rows.len() as u64 + 1, false))
        }
        ResourceStage1VerificationWriteAction::Finalize {
            verification_verdict,
        } => {
            if !prepared.snapshot.read_coverage.classification_complete
                || !prepared.snapshot.read_coverage.field_complete
            {
                return Err(validation_failure(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "verification_read_incomplete",
                    "必须按顺序读取完当前资源的冻结分类和全部适用事实字段后才能锁定核查任务。",
                ));
            }
            ensure_complete_verification(prepared, target, *verification_verdict)?;
            let revision_sha256 = hash_value(&(
                "resource_stage1_verification_finalize",
                &prepared.request_sha256,
                &next_target,
                &prepared.snapshot.fields,
            ));
            next_target.verification_verdict = Some(*verification_verdict);
            next_target.verification_revision_sha256 = Some(revision_sha256);
            next_target.verification_status = ResourceStage1VerificationStatus::AgentFinalized;
            validate_target_projection(prepared, &next_target)?;
            Ok((next_target, Vec::new(), 1, true))
        }
    }
}

#[allow(clippy::result_large_err)]
fn update_verification_fields(
    prepared: &super::pending_repository::PreparedToolCall,
    target: &ResourceStage1PendingFactTarget,
    inputs: &[ResourceStage1FactFieldVerificationInput],
) -> Result<Vec<ResourceStage1PendingFactField>, ResourceStage1ToolResult> {
    let catalog = frozen_catalog(prepared)?;
    let applicable = applicable_field_ids(&catalog, target).map_err(|_| {
        validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "invalid_frozen_field_policy",
            "本批次冻结字段适用性不可用。",
        )
    })?;
    let mut rows = Vec::with_capacity(inputs.len());
    for input in inputs {
        if !applicable.contains(input.field_id.as_str()) {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "field_not_applicable",
                "字段不适用于当前资源项。",
            ));
        }
        let Some(previous) = prepared
            .snapshot
            .fields
            .iter()
            .find(|field| field.field_id == input.field_id)
        else {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "field_row_missing",
                "待审核字段尚未由受信服务创建。",
            ));
        };
        let Some(contract) = catalog.field(&input.field_id).map(|frozen| &frozen.field) else {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "field_contract_missing",
                "当前资源项缺少冻结字段合同。",
            ));
        };
        if let Some(value) = &input.verified_value
            && let Err(paths) = validate_stage1_field_value(value, contract)
        {
            return Err(validation_failure_with_field_value_paths(
                prepared.tool,
                prepared.snapshot.current_revision,
                "核查值不符合冻结合同；请按路径补齐或修正，无法可靠核查时将字段标记为 needs_review 并令 verified_value 为 null。",
                "verified_value",
                &input.field_id,
                paths,
                "match_frozen_field_contract_or_mark_needs_review",
            ));
        }
        if previous.session_id != prepared.snapshot.session.session_id
            || previous.generation != prepared.snapshot.session.generation
            || previous.target_id != target.target_id
        {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "field_owner_mismatch",
                "待审核字段不属于当前资源项。",
            ));
        }
        if input.state == ResourceStage1VerificationState::Confirmed {
            let Some(candidate_value) = previous.candidate_value.as_ref() else {
                return Err(validation_failure(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "confirmed_field_candidate_missing",
                    "没有研究候选值的字段不能标记为确认。",
                ));
            };
            if input.verified_value.as_ref() != Some(candidate_value) {
                return Err(validation_failure(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "confirmed_field_value_mismatch",
                    "确认字段必须把研究候选值原样回填为核查值。",
                ));
            }
        }
        let evidence_free_needs_review = input.state
            == ResourceStage1VerificationState::NeedsReview
            && input.verified_value.is_none()
            && input.sources.is_empty();
        let has_verification_result = input.state != ResourceStage1VerificationState::Pending
            || input.verified_value.is_some()
            || !input.issues.is_empty();
        if has_verification_result
            && input.sources.is_empty()
            && contract.evidence_requirement == ResourceIndexPipelineEvidenceRequirement::Required
        {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "verification_sources_required",
                "冻结字段合同要求核查结论至少提供一个来源。",
            ));
        }
        if evidence_free_needs_review
            && contract.unknown_policy == ResourceIndexPipelineUnknownPolicy::Forbidden
        {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "evidence_free_needs_review_forbidden",
                "冻结字段合同不允许无核查值且无来源的待审核结论。",
            ));
        }
        let mut row = previous.clone();
        row.verification_state = input.state;
        row.verified_value = input.verified_value.clone();
        row.verification_sources = input.sources.clone();
        row.verification_issues = input.issues.clone();
        row.verification_note = input.note.clone();
        row.verification_revision_sha256 = Some(hash_value(&(
            "resource_stage1_field_verification",
            &prepared.request_sha256,
            input,
        )));
        row.row_revision = row.row_revision.checked_add(1).ok_or_else(|| {
            validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "field_revision_overflow",
                "字段版本号无法继续递增。",
            )
        })?;
        if row.validate().is_err() {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "invalid_verification_field",
                "核查字段不符合冻结的数据结构。",
            ));
        }
        rows.push(row);
    }
    Ok(rows)
}

#[allow(clippy::result_large_err)]
fn ensure_complete_verification(
    prepared: &super::pending_repository::PreparedToolCall,
    target: &ResourceStage1PendingFactTarget,
    requested_verdict: ResourceStage1VerificationVerdict,
) -> Result<(), ResourceStage1ToolResult> {
    if matches!(
        target.identity_verification,
        None | Some(ResourceStage1VerificationState::Pending)
    ) || matches!(
        target.classification_verification,
        None | Some(ResourceStage1VerificationState::Pending)
    ) {
        return Err(validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "target_verification_incomplete",
            "身份和分类均需形成独立核查结论后才能锁定。",
        ));
    }
    let catalog = frozen_catalog(prepared)?;
    let expected = applicable_field_ids(&catalog, target).map_err(|_| {
        validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "invalid_frozen_field_policy",
            "本批次冻结字段适用性不可用。",
        )
    })?;
    let actual = prepared
        .snapshot
        .fields
        .iter()
        .filter(|field| {
            field.session_id == prepared.snapshot.session.session_id
                && field.generation == prepared.snapshot.session.generation
                && field.target_id == target.target_id
        })
        .map(|field| (field.field_id.as_str(), field))
        .collect::<std::collections::BTreeMap<_, _>>();
    if actual.len() != expected.len()
        || !expected.iter().all(|field_id| {
            actual.get(field_id).is_some_and(|field| {
                field.verification_revision_sha256.is_some()
                    && field.verification_state
                        != yichen_contracts::ResourceStage1VerificationState::Pending
            })
        })
    {
        return Err(validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "field_projection_incomplete",
            "所有适用字段都需由当前核查任务明确写入后才能锁定。",
        ));
    }
    if target.identity_verification == Some(ResourceStage1VerificationState::Confirmed)
        && target.identity_verification_candidate.is_some()
        && target.identity_verification_candidate != target.identity_candidate
    {
        return Err(validation_failure_with_repair(
            prepared.tool,
            prepared.snapshot.current_revision,
            "confirmed_identity_suggestion_mismatch",
            "确认身份的既有建议与研究候选不一致；请重新写入 confirmed，并将 suggested_identity 设为 null。",
            "action.suggested_identity",
            "identity",
            Value::Null,
            "use_null_for_confirmed_identity",
        ));
    }
    let required = required_verification_outcome(target, actual.values().copied());
    if requested_verdict != required.verdict {
        return Err(validation_failure_with_repair(
            prepared.tool,
            prepared.snapshot.current_revision,
            "verification_verdict_mismatch",
            "verification_verdict 与当前核查投影不一致。",
            "action.verification_verdict",
            &required.blocking_component,
            serde_json::to_value(required.verdict).expect("verification verdict serializes"),
            "use_required_verification_verdict",
        ));
    }
    Ok(())
}

struct RequiredVerificationOutcome {
    verdict: ResourceStage1VerificationVerdict,
    blocking_component: String,
}

fn required_verification_outcome<'a>(
    target: &ResourceStage1PendingFactTarget,
    fields: impl Iterator<Item = &'a ResourceStage1PendingFactField>,
) -> RequiredVerificationOutcome {
    if target.identity_verification == Some(ResourceStage1VerificationState::Reject) {
        return RequiredVerificationOutcome {
            verdict: ResourceStage1VerificationVerdict::Reject,
            blocking_component: "identity".to_owned(),
        };
    }
    if target.classification_verification == Some(ResourceStage1VerificationState::Reject) {
        return RequiredVerificationOutcome {
            verdict: ResourceStage1VerificationVerdict::Reject,
            blocking_component: "classification".to_owned(),
        };
    }
    let mut needs_review_component =
        if target.identity_verification == Some(ResourceStage1VerificationState::NeedsReview) {
            Some("identity".to_owned())
        } else if target.classification_verification
            == Some(ResourceStage1VerificationState::NeedsReview)
            || (target.classification_verification_id.is_some()
                && target.classification_verification_id != target.classification_id)
        {
            Some("classification".to_owned())
        } else {
            None
        };
    for field in fields {
        if field.verification_state == ResourceStage1VerificationState::Reject {
            return RequiredVerificationOutcome {
                verdict: ResourceStage1VerificationVerdict::Reject,
                blocking_component: format!("field.{}", field.field_id),
            };
        }
        if field.verification_state == ResourceStage1VerificationState::NeedsReview
            || !field.verification_issues.is_empty()
            || field.verified_value != field.candidate_value
        {
            needs_review_component.get_or_insert_with(|| format!("field.{}", field.field_id));
        }
    }
    if let Some(blocking_component) = needs_review_component {
        RequiredVerificationOutcome {
            verdict: ResourceStage1VerificationVerdict::NeedsReview,
            blocking_component,
        }
    } else {
        RequiredVerificationOutcome {
            verdict: ResourceStage1VerificationVerdict::Confirmed,
            blocking_component: "verification_verdict".to_owned(),
        }
    }
}

#[allow(clippy::result_large_err)]
fn validate_target_projection(
    prepared: &super::pending_repository::PreparedToolCall,
    target: &ResourceStage1PendingFactTarget,
) -> Result<(), ResourceStage1ToolResult> {
    target.validate().map_err(|_| {
        validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "invalid_target_projection",
            "资源项核查状态不符合待审核表结构。",
        )
    })
}

fn applicable_field_ids<'a>(
    catalog: &'a Stage1FrozenFieldCatalog,
    target: &ResourceStage1PendingFactTarget,
) -> Result<BTreeSet<&'a str>, super::Stage1DirectError> {
    catalog.fields_for_target(target).map(|fields| {
        fields
            .into_iter()
            .map(|field| field.field.field_id.as_str())
            .collect()
    })
}

fn applicable_field_contracts(
    session: &yichen_contracts::ResourceStage1Session,
    target: &ResourceStage1PendingFactTarget,
) -> Vec<Value> {
    Stage1FrozenFieldCatalog::from_session(session)
        .and_then(|catalog| {
            catalog.fields_for_target(target).map(|fields| {
                fields
                    .into_iter()
                    .map(|field| {
                        serde_json::to_value(&field.field).expect("field contract serializes")
                    })
                    .collect()
            })
        })
        .unwrap_or_default()
}

#[allow(clippy::result_large_err)]
fn frozen_catalog(
    prepared: &super::pending_repository::PreparedToolCall,
) -> Result<Stage1FrozenFieldCatalog, ResourceStage1ToolResult> {
    Stage1FrozenFieldCatalog::from_session(&prepared.snapshot.session).map_err(|_| {
        validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "invalid_frozen_field_policy",
            "本批次冻结字段适用性不可用。",
        )
    })
}

fn relevant_fields(
    fields: &[ResourceStage1PendingFactField],
    catalog: &Stage1FrozenFieldCatalog,
    target: &ResourceStage1PendingFactTarget,
) -> Vec<Value> {
    let applicable = catalog
        .fields_for_target(target)
        .map(|fields| {
            fields
                .into_iter()
                .map(|field| field.field.field_id.as_str())
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    let mut entries = fields
        .iter()
        .filter(|field| {
            field.session_id == target.session_id
                && field.generation == target.generation
                && field.target_id == target.target_id
                && applicable.contains(field.field_id.as_str())
        })
        .map(|field| {
            let contract = catalog
                .field(&field.field_id)
                .expect("applicable field has a frozen contract");
            json!({
                "contract": contract.field,
                "pending": field,
            })
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| {
        left.pointer("/pending/field_id")
            .and_then(Value::as_str)
            .cmp(&right.pointer("/pending/field_id").and_then(Value::as_str))
    });
    entries
}

fn covered_page<R>(
    repository: &R,
    prepared: &super::pending_repository::PreparedToolCall,
    stream: Stage1ReadCoverageStream,
    cursor: Option<&str>,
    page_size: u16,
    entries: Vec<Value>,
) -> Result<ResourceStage1ToolResult, R::Error>
where
    R: Stage1PendingRepository,
{
    let total_entries = entries.len() as u64;
    let page = match page_values(entries, cursor, page_size) {
        Ok(page) => page,
        Err(result) => return Ok(result),
    };
    match repository.advance_read_coverage(
        &prepared.context,
        prepared.snapshot.current_revision,
        stream,
        cursor,
        page_size,
        total_entries,
    )? {
        Stage1ReadCoverageAdvance::Advanced(_) | Stage1ReadCoverageAdvance::Replayed(_) => Ok(
            read_result(prepared.tool, prepared.snapshot.current_revision, page),
        ),
        Stage1ReadCoverageAdvance::RevisionConflict { current_revision } => Ok(revision_conflict(
            prepared.tool,
            current_revision,
            "stale_read_revision",
        )),
        Stage1ReadCoverageAdvance::OutOfOrder { expected_offset } => Ok(validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "read_cursor_out_of_order",
            &format!("必须从服务器要求的偏移量 {expected_offset} 继续顺序读取。"),
        )),
    }
}

#[allow(clippy::result_large_err)]
fn page_values(
    entries: Vec<Value>,
    cursor: Option<&str>,
    page_size: u16,
) -> Result<ResourceStage1ToolReadPage, ResourceStage1ToolResult> {
    let start = cursor
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|_| {
            validation_failure(
                yichen_contracts::ResourceStage1ToolName::VerificationRead,
                0,
                "invalid_cursor",
                "分页游标无效。",
            )
        })?
        .unwrap_or(0);
    if start > entries.len() {
        return Err(validation_failure(
            yichen_contracts::ResourceStage1ToolName::VerificationRead,
            0,
            "invalid_cursor",
            "分页游标超出可读取范围。",
        ));
    }
    let end = start
        .saturating_add(usize::from(page_size))
        .min(entries.len());
    Ok(ResourceStage1ToolReadPage {
        entries: entries[start..end].to_vec(),
        next_cursor: (end < entries.len()).then(|| end.to_string()),
        complete: end == entries.len(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineUnknownPolicy,
        ResourceStage1ClassificationState, ResourceStage1FactCompleteness,
        ResourceStage1FactFieldResearchInput, ResourceStage1FactFieldVerificationInput,
        ResourceStage1FactReadAction, ResourceStage1FactSource, ResourceStage1FactSourceKind,
        ResourceStage1FactState, ResourceStage1FactWriteAction, ResourceStage1IdentityInputState,
        ResourceStage1PendingResourceTargetKind, ResourceStage1ResearchStatus,
        ResourceStage1RunBindingStage, ResourceStage1SessionStage, ResourceStage1ToolAction,
        ResourceStage1ToolResultDisposition, ResourceStage1VerificationIssue,
        ResourceStage1VerificationReadAction, ResourceStage1VerificationState,
        ResourceStage1VerificationStatus, ResourceStage1VerificationVerdict,
    };

    use super::*;
    use crate::stage1_direct::{Stage1DirectToolService, test_fixtures, test_support};

    fn source() -> ResourceStage1FactSource {
        ResourceStage1FactSource {
            kind: ResourceStage1FactSourceKind::Official,
            locator: "https://example.test/title".to_owned(),
            title: "Official title".to_owned(),
            support_summary: "Confirms the title.".to_owned(),
        }
    }

    fn verification_target() -> ResourceStage1PendingFactTarget {
        let mut target = test_fixtures::target(
            ResourceStage1ResearchStatus::Confirmed,
            ResourceStage1VerificationStatus::Running,
        );
        target.identity_research_revision_sha256 = Some(test_fixtures::digest('1'));
        target.classification_research_revision_sha256 = Some(test_fixtures::digest('2'));
        target
    }

    fn technical_profile_fixture(
        stage: ResourceStage1SessionStage,
    ) -> (
        yichen_contracts::ResourceStage1Session,
        ResourceStage1PendingFactField,
    ) {
        let mut contract = crate::pipeline::resource_index_pipeline_catalog()
            .compiled_plans
            .into_iter()
            .find(|plan| plan.pipeline_id == "resource.index_pipeline.video_av")
            .expect("video pipeline")
            .steps
            .into_iter()
            .flat_map(|step| step.fields)
            .find(|field| field.field.field_id == "video.technical_profile")
            .expect("video technical profile field")
            .field;
        contract.scope = yichen_contracts::ResourceIndexPipelineFieldScope::ResourcePackage;

        let mut session = test_fixtures::session(stage);
        session.field_catalog = vec![contract.clone()];
        session.field_catalog_sha256 = hash_value(&session.field_catalog);
        session.itemization_policy["field_applicability"]["root_plan"]["field_ids"] =
            json!(["video.technical_profile"]);
        session.itemization_policy_sha256 = hash_value(&session.itemization_policy);

        let mut field = test_fixtures::field();
        field.field_id = contract.field_id.clone();
        field.field_contract_sha256 = hash_value(&contract);
        (session, field)
    }

    fn read_research_inputs(
        service: &Stage1DirectToolService<'_, test_support::InMemoryStage1PendingRepository>,
        binding: &yichen_contracts::ResourceStage1RunBinding,
        include_fields: bool,
        id_prefix: &str,
    ) {
        let classification = test_fixtures::trusted_call(
            binding,
            ResourceStage1ToolAction::FactRead(
                ResourceStage1FactReadAction::ReadClassificationPage {
                    cursor: None,
                    page_size: 128,
                },
            ),
            1,
            &format!("{id_prefix}_classification"),
        );
        assert!(
            service
                .execute(&classification, 5)
                .expect("classification page")
                .read_page
                .expect("classification page payload")
                .complete
        );
        if include_fields {
            let fields = test_fixtures::trusted_call(
                binding,
                ResourceStage1ToolAction::FactRead(ResourceStage1FactReadAction::ReadFieldPage {
                    cursor: None,
                    page_size: 128,
                }),
                1,
                &format!("{id_prefix}_fields"),
            );
            assert!(
                service
                    .execute(&fields, 6)
                    .expect("field page")
                    .read_page
                    .expect("field page payload")
                    .complete
            );
        }
    }

    fn read_verification_inputs(
        service: &Stage1DirectToolService<'_, test_support::InMemoryStage1PendingRepository>,
        binding: &yichen_contracts::ResourceStage1RunBinding,
        id_prefix: &str,
    ) {
        let classification = test_fixtures::trusted_call(
            binding,
            ResourceStage1ToolAction::VerificationRead(
                ResourceStage1VerificationReadAction::ReadClassificationPage {
                    cursor: None,
                    page_size: 128,
                },
            ),
            1,
            &format!("{id_prefix}_classification"),
        );
        assert!(
            service
                .execute(&classification, 7)
                .expect("verification classification page")
                .read_page
                .expect("classification page payload")
                .complete
        );
        let fields = test_fixtures::trusted_call(
            binding,
            ResourceStage1ToolAction::VerificationRead(
                ResourceStage1VerificationReadAction::ReadFieldPage {
                    cursor: None,
                    page_size: 128,
                },
            ),
            1,
            &format!("{id_prefix}_fields"),
        );
        assert!(
            service
                .execute(&fields, 8)
                .expect("verification field page")
                .read_page
                .expect("field page payload")
                .complete
        );
    }

    #[test]
    fn stage1_repair_confirmed_identity_rejects_a_changed_suggestion_before_mutation() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Verification);
        let binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Verification, "target_1");
        let mut target = verification_target();
        let research_candidate = json!({
            "display_name": "Example",
            "kind": "album",
            "notes": "research-owned note"
        });
        target.identity_candidate = Some(research_candidate.clone());
        let repository = test_support::InMemoryStage1PendingRepository::new(
            session,
            vec![binding.clone()],
            Some(target),
            vec![test_fixtures::field()],
        );
        let service = Stage1DirectToolService::new(&repository);
        let changed = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertIdentityVerification {
                    state: ResourceStage1VerificationState::Confirmed,
                    suggested_identity: Some(json!({
                        "display_name": "Example",
                        "kind": "album"
                    })),
                    sources: vec![source()],
                    note: Some("confirmed".to_owned()),
                },
            ),
            1,
            "idem_identity_changed",
        );

        let result = service
            .execute(&changed, 10)
            .expect("changed confirmed identity is a model-visible validation failure");
        assert_eq!(
            result.disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        assert_eq!(result.current_revision, 1);
        assert_eq!(
            result.issues[0].code,
            "confirmed_identity_suggestion_mismatch"
        );
        assert_eq!(
            result.issues[0].path.as_deref(),
            Some("action.suggested_identity")
        );
        assert_eq!(
            result.issues[0].blocking_component.as_deref(),
            Some("identity")
        );
        assert_eq!(result.issues[0].expected_value, Some(Value::Null));
        assert_eq!(
            result.issues[0].repair_hint_code.as_deref(),
            Some("use_null_for_confirmed_identity")
        );
        assert!(
            repository
                .target("target_1")
                .expect("target remains")
                .identity_verification
                .is_none()
        );

        let exact = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertIdentityVerification {
                    state: ResourceStage1VerificationState::Confirmed,
                    suggested_identity: Some(research_candidate),
                    sources: vec![source()],
                    note: Some("legacy exact echo".to_owned()),
                },
            ),
            1,
            "idem_identity_exact",
        );
        assert_eq!(
            service
                .execute(&exact, 11)
                .expect("exact legacy echo")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let canonical_null = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertIdentityVerification {
                    state: ResourceStage1VerificationState::Confirmed,
                    suggested_identity: None,
                    sources: vec![source()],
                    note: Some("canonical null".to_owned()),
                },
            ),
            2,
            "idem_identity_null",
        );
        assert_eq!(
            service
                .execute(&canonical_null, 12)
                .expect("null is the canonical confirmed shape")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
    }

    #[test]
    fn stage1_repair_finalize_requires_legacy_identity_mismatch_to_be_rewritten() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Verification);
        let binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Verification, "target_1");
        let mut target = verification_target();
        target.identity_candidate = Some(json!({
            "display_name": "Example",
            "kind": "album",
            "notes": "research-owned note"
        }));
        target.identity_verification = Some(ResourceStage1VerificationState::Confirmed);
        target.identity_verification_candidate = Some(json!({
            "display_name": "Example",
            "kind": "album"
        }));
        target.identity_verification_sources = vec![source()];
        target.classification_verification = Some(ResourceStage1VerificationState::Confirmed);
        target.classification_verification_sources = vec![source()];
        let mut field = test_fixtures::field();
        field.research_state = ResourceStage1FactState::Known;
        field.candidate_value = Some(json!("Example title"));
        field.candidate_sources = vec![source()];
        field.research_revision_sha256 = Some(test_fixtures::digest('3'));
        field.verification_state = ResourceStage1VerificationState::Confirmed;
        field.verified_value = field.candidate_value.clone();
        field.verification_sources = vec![source()];
        field.verification_revision_sha256 = Some(test_fixtures::digest('4'));
        let repository = test_support::InMemoryStage1PendingRepository::new(
            session,
            vec![binding.clone()],
            Some(target),
            vec![field],
        );
        let service = Stage1DirectToolService::new(&repository);
        read_verification_inputs(&service, &binding, "legacy_identity_mismatch");
        let finalize = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::Finalize {
                    verification_verdict: ResourceStage1VerificationVerdict::NeedsReview,
                },
            ),
            1,
            "idem_legacy_identity_finalize",
        );

        let result = service
            .execute(&finalize, 13)
            .expect("legacy mismatch gets a precise correction");
        assert_eq!(
            result.disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        assert_eq!(result.current_revision, 1);
        assert_eq!(
            result.issues[0].code,
            "confirmed_identity_suggestion_mismatch"
        );
        assert_eq!(
            result.issues[0].blocking_component.as_deref(),
            Some("identity")
        );
        assert_eq!(result.issues[0].expected_value, Some(Value::Null));
        assert_eq!(
            result.issues[0].repair_hint_code.as_deref(),
            Some("use_null_for_confirmed_identity")
        );
        assert_eq!(
            repository
                .target("target_1")
                .expect("target remains")
                .verification_status,
            ResourceStage1VerificationStatus::Running
        );

        let repair = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertIdentityVerification {
                    state: ResourceStage1VerificationState::Confirmed,
                    suggested_identity: None,
                    sources: vec![source()],
                    note: Some("canonical confirmed identity".to_owned()),
                },
            ),
            1,
            "idem_legacy_identity_repair",
        );
        assert_eq!(
            service
                .execute(&repair, 14)
                .expect("identity repair")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let finalize = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::Finalize {
                    verification_verdict: ResourceStage1VerificationVerdict::Confirmed,
                },
            ),
            2,
            "idem_legacy_identity_finalize_after_repair",
        );
        assert!(
            service
                .execute(&finalize, 15)
                .expect("finalize after identity repair")
                .receipt
                .expect("finalize receipt")
                .agent_finalized
        );
    }

    #[test]
    fn stage1_finalize_rejects_pending_identity_or_classification() {
        for (identity_state, classification_state, case) in [
            (
                ResourceStage1VerificationState::Pending,
                ResourceStage1VerificationState::Confirmed,
                "pending_identity",
            ),
            (
                ResourceStage1VerificationState::Confirmed,
                ResourceStage1VerificationState::Pending,
                "pending_classification",
            ),
        ] {
            let session = test_fixtures::session(ResourceStage1SessionStage::Verification);
            let binding =
                test_fixtures::binding(ResourceStage1RunBindingStage::Verification, "target_1");
            let mut target = verification_target();
            target.identity_verification = Some(identity_state);
            target.identity_verification_sources =
                if identity_state == ResourceStage1VerificationState::Confirmed {
                    vec![source()]
                } else {
                    Vec::new()
                };
            target.classification_verification = Some(classification_state);
            target.classification_verification_sources =
                if classification_state == ResourceStage1VerificationState::Confirmed {
                    vec![source()]
                } else {
                    Vec::new()
                };
            let mut field = test_fixtures::field();
            field.research_state = ResourceStage1FactState::Known;
            field.candidate_value = Some(json!("Example title"));
            field.candidate_sources = vec![source()];
            field.research_revision_sha256 = Some(test_fixtures::digest('3'));
            field.verification_state = ResourceStage1VerificationState::Confirmed;
            field.verified_value = field.candidate_value.clone();
            field.verification_sources = vec![source()];
            field.verification_revision_sha256 = Some(test_fixtures::digest('4'));
            let repository = test_support::InMemoryStage1PendingRepository::new(
                session,
                vec![binding.clone()],
                Some(target),
                vec![field],
            );
            let service = Stage1DirectToolService::new(&repository);
            read_verification_inputs(&service, &binding, case);
            let finalize = test_fixtures::trusted_call(
                &binding,
                ResourceStage1ToolAction::VerificationWrite(
                    ResourceStage1VerificationWriteAction::Finalize {
                        verification_verdict: ResourceStage1VerificationVerdict::Confirmed,
                    },
                ),
                1,
                &format!("idem_{case}_finalize"),
            );

            let result = service
                .execute(&finalize, 20)
                .expect("pending target component is a validation result");
            assert_eq!(
                result.disposition,
                ResourceStage1ToolResultDisposition::ValidationFailed
            );
            assert_eq!(result.issues[0].code, "target_verification_incomplete");
            assert!(result.receipt.is_none());
            assert_eq!(
                repository
                    .target("target_1")
                    .expect("target remains")
                    .verification_status,
                ResourceStage1VerificationStatus::Running
            );
        }
    }

    #[test]
    fn direct_fact_tools_reject_values_outside_the_frozen_field_contract() {
        let research_binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        let research_repository = test_support::InMemoryStage1PendingRepository::new(
            test_fixtures::session(ResourceStage1SessionStage::Research),
            vec![research_binding.clone()],
            Some(test_fixtures::target(
                ResourceStage1ResearchStatus::Running,
                ResourceStage1VerificationStatus::NotStarted,
            )),
            vec![test_fixtures::field()],
        );
        let research_call = test_fixtures::trusted_call(
            &research_binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::UpsertFields {
                fields: vec![ResourceStage1FactFieldResearchInput {
                    field_id: "title".to_owned(),
                    state: ResourceStage1FactState::Known,
                    candidate_value: Some(json!(42)),
                    candidate_sources: vec![source()],
                    completeness: ResourceStage1FactCompleteness::Complete,
                    research_note: None,
                }],
            }),
            1,
            "idem_invalid_b_value",
        );
        assert_eq!(
            Stage1DirectToolService::new(&research_repository)
                .execute(&research_call, 10)
                .expect("invalid B value is rejected")
                .disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );

        let verification_binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Verification, "target_1");
        let verification_repository = test_support::InMemoryStage1PendingRepository::new(
            test_fixtures::session(ResourceStage1SessionStage::Verification),
            vec![verification_binding.clone()],
            Some(test_fixtures::target(
                ResourceStage1ResearchStatus::Confirmed,
                ResourceStage1VerificationStatus::Running,
            )),
            vec![test_fixtures::field()],
        );
        let verification_call = test_fixtures::trusted_call(
            &verification_binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertFieldVerifications {
                    fields: vec![ResourceStage1FactFieldVerificationInput {
                        field_id: "title".to_owned(),
                        state: ResourceStage1VerificationState::NeedsReview,
                        verified_value: Some(json!(42)),
                        sources: vec![source()],
                        issues: Vec::new(),
                        note: None,
                    }],
                },
            ),
            1,
            "idem_invalid_c_value",
        );
        assert_eq!(
            Stage1DirectToolService::new(&verification_repository)
                .execute(&verification_call, 10)
                .expect("invalid C value is rejected")
                .disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
    }

    #[test]
    fn legacy_technical_profile_is_rejected_without_becoming_a_stage1_fact() {
        let invalid_profile = json!({
            "completeness": "unknown",
            "detected_formats": ["mp4"]
        });
        let research_binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        let (research_session, research_field) =
            technical_profile_fixture(ResourceStage1SessionStage::Research);
        let research_repository = test_support::InMemoryStage1PendingRepository::new(
            research_session,
            vec![research_binding.clone()],
            Some(test_fixtures::target(
                ResourceStage1ResearchStatus::Running,
                ResourceStage1VerificationStatus::NotStarted,
            )),
            vec![research_field],
        );
        let research_call = test_fixtures::trusted_call(
            &research_binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::UpsertFields {
                fields: vec![ResourceStage1FactFieldResearchInput {
                    field_id: "video.technical_profile".to_owned(),
                    state: ResourceStage1FactState::Known,
                    candidate_value: Some(invalid_profile.clone()),
                    candidate_sources: vec![source()],
                    completeness: ResourceStage1FactCompleteness::Unknown,
                    research_note: None,
                }],
            }),
            1,
            "idem_invalid_nested_b_value",
        );
        let research_result = Stage1DirectToolService::new(&research_repository)
            .execute(&research_call, 10)
            .expect("invalid B value is rejected");
        assert_eq!(
            research_result.disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        assert_eq!(research_result.issues.len(), 1);
        assert_eq!(research_result.issues[0].path, None);

        let verification_binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Verification, "target_1");
        let (verification_session, verification_field) =
            technical_profile_fixture(ResourceStage1SessionStage::Verification);
        let verification_repository = test_support::InMemoryStage1PendingRepository::new(
            verification_session,
            vec![verification_binding.clone()],
            Some(verification_target()),
            vec![verification_field],
        );
        let verification_call = test_fixtures::trusted_call(
            &verification_binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertFieldVerifications {
                    fields: vec![ResourceStage1FactFieldVerificationInput {
                        field_id: "video.technical_profile".to_owned(),
                        state: ResourceStage1VerificationState::NeedsReview,
                        verified_value: Some(invalid_profile),
                        sources: Vec::new(),
                        issues: vec![ResourceStage1VerificationIssue {
                            code: "invalid_local_fact".to_owned(),
                            message: "The local technical profile is incomplete.".to_owned(),
                        }],
                        note: None,
                    }],
                },
            ),
            1,
            "idem_invalid_nested_c_value",
        );
        let verification_result = Stage1DirectToolService::new(&verification_repository)
            .execute(&verification_call, 10)
            .expect("invalid C value is rejected");
        assert_eq!(
            verification_result.disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        assert_eq!(verification_result.issues.len(), 1);
        assert_eq!(verification_result.issues[0].path, None);
        assert_eq!(verification_result.issues[0].expected_value, None);
        assert_eq!(verification_result.issues[0].repair_hint_code, None);
    }

    #[test]
    fn evidence_free_needs_review_obeys_the_frozen_field_policy() {
        let binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Verification, "target_1");
        let input = ResourceStage1FactFieldVerificationInput {
            field_id: "title".to_owned(),
            state: ResourceStage1VerificationState::NeedsReview,
            verified_value: None,
            sources: Vec::new(),
            issues: vec![ResourceStage1VerificationIssue {
                code: "not_found".to_owned(),
                message: "No supportable value was found.".to_owned(),
            }],
            note: None,
        };

        let required_repository = test_support::InMemoryStage1PendingRepository::new(
            test_fixtures::session(ResourceStage1SessionStage::Verification),
            vec![binding.clone()],
            Some(verification_target()),
            vec![test_fixtures::field()],
        );
        let required_call = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertFieldVerifications {
                    fields: vec![input.clone()],
                },
            ),
            1,
            "idem_evidence_required",
        );
        let rejected = Stage1DirectToolService::new(&required_repository)
            .execute(&required_call, 10)
            .expect("required evidence rejects an empty source list");
        assert_eq!(
            rejected.disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        assert_eq!(rejected.issues[0].code, "verification_sources_required");

        let mut optional_session = test_fixtures::session(ResourceStage1SessionStage::Verification);
        optional_session.field_catalog[0].evidence_requirement =
            ResourceIndexPipelineEvidenceRequirement::Optional;
        optional_session.field_catalog_sha256 = hash_value(&optional_session.field_catalog);
        let mut optional_field = test_fixtures::field();
        optional_field.field_contract_sha256 = hash_value(&optional_session.field_catalog[0]);
        let optional_repository = test_support::InMemoryStage1PendingRepository::new(
            optional_session,
            vec![binding.clone()],
            Some(verification_target()),
            vec![optional_field],
        );
        let optional_call = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertFieldVerifications {
                    fields: vec![input.clone()],
                },
            ),
            1,
            "idem_evidence_optional",
        );
        assert_eq!(
            Stage1DirectToolService::new(&optional_repository)
                .execute(&optional_call, 10)
                .expect("optional evidence permits an explained unknown")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );

        let mut forbidden_session =
            test_fixtures::session(ResourceStage1SessionStage::Verification);
        forbidden_session.field_catalog[0].evidence_requirement =
            ResourceIndexPipelineEvidenceRequirement::Optional;
        forbidden_session.field_catalog[0].unknown_policy =
            ResourceIndexPipelineUnknownPolicy::Forbidden;
        forbidden_session.field_catalog[0].minimum_values = 1;
        forbidden_session.field_catalog_sha256 = hash_value(&forbidden_session.field_catalog);
        let mut forbidden_field = test_fixtures::field();
        forbidden_field.field_contract_sha256 = hash_value(&forbidden_session.field_catalog[0]);
        let forbidden_repository = test_support::InMemoryStage1PendingRepository::new(
            forbidden_session,
            vec![binding.clone()],
            Some(verification_target()),
            vec![forbidden_field],
        );
        let forbidden_call = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertFieldVerifications {
                    fields: vec![input],
                },
            ),
            1,
            "idem_unknown_forbidden",
        );
        let rejected = Stage1DirectToolService::new(&forbidden_repository)
            .execute(&forbidden_call, 10)
            .expect("a forbidden unknown remains closed");
        assert_eq!(
            rejected.disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        assert_eq!(
            rejected.issues[0].code,
            "evidence_free_needs_review_forbidden"
        );
    }

    #[test]
    fn confirmed_field_must_copy_the_existing_candidate_value() {
        let binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Verification, "target_1");
        let confirmed_input = |verified_value| ResourceStage1FactFieldVerificationInput {
            field_id: "title".to_owned(),
            state: ResourceStage1VerificationState::Confirmed,
            verified_value,
            sources: vec![source()],
            issues: Vec::new(),
            note: None,
        };

        let missing_repository = test_support::InMemoryStage1PendingRepository::new(
            test_fixtures::session(ResourceStage1SessionStage::Verification),
            vec![binding.clone()],
            Some(verification_target()),
            vec![test_fixtures::field()],
        );
        let missing_call = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertFieldVerifications {
                    fields: vec![confirmed_input(Some(json!("Invented")))],
                },
            ),
            1,
            "idem_confirmed_candidate_missing",
        );
        let missing = Stage1DirectToolService::new(&missing_repository)
            .execute(&missing_call, 10)
            .expect("a missing candidate is rejected before finalize");
        assert_eq!(missing.issues[0].code, "confirmed_field_candidate_missing");

        let candidate_field = || {
            let mut field = test_fixtures::field();
            field.research_state = ResourceStage1FactState::Known;
            field.candidate_value = Some(json!("Research title"));
            field
        };
        let mismatch_repository = test_support::InMemoryStage1PendingRepository::new(
            test_fixtures::session(ResourceStage1SessionStage::Verification),
            vec![binding.clone()],
            Some(verification_target()),
            vec![candidate_field()],
        );
        let mismatch_call = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertFieldVerifications {
                    fields: vec![confirmed_input(Some(json!("Different title")))],
                },
            ),
            1,
            "idem_confirmed_value_mismatch",
        );
        let mismatch = Stage1DirectToolService::new(&mismatch_repository)
            .execute(&mismatch_call, 10)
            .expect("a changed value cannot be confirmed");
        assert_eq!(mismatch.issues[0].code, "confirmed_field_value_mismatch");

        let mut matching_session = test_fixtures::session(ResourceStage1SessionStage::Verification);
        matching_session.field_catalog[0].evidence_requirement =
            ResourceIndexPipelineEvidenceRequirement::Optional;
        matching_session.field_catalog_sha256 = hash_value(&matching_session.field_catalog);
        let mut matching_field = candidate_field();
        matching_field.field_contract_sha256 = hash_value(&matching_session.field_catalog[0]);
        let matching_repository = test_support::InMemoryStage1PendingRepository::new(
            matching_session,
            vec![binding.clone()],
            Some(verification_target()),
            vec![matching_field],
        );
        let mut matching_input = confirmed_input(Some(json!("Research title")));
        matching_input.sources.clear();
        let matching_call = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertFieldVerifications {
                    fields: vec![matching_input],
                },
            ),
            1,
            "idem_confirmed_value_matches",
        );
        assert_eq!(
            Stage1DirectToolService::new(&matching_repository)
                .execute(&matching_call, 10)
                .expect("the exact candidate may be confirmed")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
    }

    #[test]
    fn item_fields_are_materialized_before_classification_and_remain_unified() {
        let pipeline = crate::pipeline::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("built-in snapshot");
        let plan = pipeline.item_plans.first().expect("item classification");
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.field_catalog =
            crate::stage1_direct::stage1_direct_pipeline_field_catalog(&pipeline, &[])
                .expect("field catalog");
        session.field_catalog_sha256 = hash_value(&session.field_catalog);
        session.itemization_policy =
            crate::stage1_direct::stage1_direct_frozen_session_policy(&pipeline, &[])
                .expect("frozen policy");
        session.itemization_policy_sha256 = hash_value(&session.itemization_policy);
        session.classification_definitions = pipeline.classification_definitions.clone();
        let catalog = Stage1FrozenFieldCatalog::from_session(&session).expect("frozen catalog");
        let expected_ids = catalog
            .fields_for_classification(
                ResourceStage1PendingResourceTargetKind::Item,
                &plan.classification_id,
            )
            .expect("plan fields")
            .into_iter()
            .map(|field| field.field.field_id.clone())
            .collect::<BTreeSet<_>>();
        assert!(!expected_ids.is_empty());

        let binding = test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        let mut target = test_fixtures::target(
            ResourceStage1ResearchStatus::Running,
            ResourceStage1VerificationStatus::NotStarted,
        );
        target.target_kind = ResourceStage1PendingResourceTargetKind::Item;
        target.classification_state = ResourceStage1ClassificationState::Unresolved;
        target.classification_id = Some(plan.classification_id.clone());
        let precreated_fields = catalog
            .fields_for_target(&target)
            .expect("unified fields exist before final classification")
            .iter()
            .map(|field| {
                let mut pending = test_fixtures::field();
                pending.field_id = field.field.field_id.clone();
                pending.field_contract_sha256 = hash_value(&field.field);
                pending
            })
            .collect::<Vec<_>>();
        let submitted_fields = catalog
            .fields_for_target(&target)
            .expect("same unified fields remain applicable")
            .into_iter()
            .map(|field| {
                if field.field.field_id == "identity.original_title" {
                    ResourceStage1FactFieldResearchInput {
                        field_id: field.field.field_id.clone(),
                        state: ResourceStage1FactState::Known,
                        candidate_value: Some(json!("Example")),
                        candidate_sources: vec![source()],
                        completeness: ResourceStage1FactCompleteness::Complete,
                        research_note: None,
                    }
                } else {
                    ResourceStage1FactFieldResearchInput {
                        field_id: field.field.field_id.clone(),
                        state: ResourceStage1FactState::Unresolved,
                        candidate_value: None,
                        candidate_sources: Vec::new(),
                        completeness: ResourceStage1FactCompleteness::Unknown,
                        research_note: None,
                    }
                }
            })
            .collect::<Vec<_>>();
        let repository = test_support::InMemoryStage1PendingRepository::new(
            session,
            vec![binding.clone()],
            Some(target),
            precreated_fields,
        );
        let service = Stage1DirectToolService::new(&repository);
        let classification = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::FactWrite(
                ResourceStage1FactWriteAction::UpsertClassification {
                    state: ResourceStage1ClassificationState::Known,
                    classification_id: Some(plan.classification_id.clone()),
                },
            ),
            1,
            "idem_item_classification",
        );
        let classification_result = service
            .execute(&classification, 8)
            .expect("classification reuses precreated unified fields");
        assert_eq!(
            classification_result.disposition,
            ResourceStage1ToolResultDisposition::Applied,
            "{classification_result:#?}"
        );
        assert_eq!(
            classification_result
                .receipt
                .expect("classification receipt")
                .written_row_count,
            1,
            "classification changes only the target row"
        );
        for field_id in &expected_ids {
            assert_eq!(
                repository
                    .field("target_1", field_id)
                    .expect("precreated unified field remains")
                    .row_revision,
                1
            );
        }
        let submit = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::SubmitFactRow {
                identity_state: ResourceStage1IdentityInputState::Confirmed,
                identity_candidate: Some(json!({"original_title": "Example"})),
                fields: submitted_fields,
                classification_state: ResourceStage1ClassificationState::Known,
                classification_id: Some(plan.classification_id.clone()),
            }),
            2,
            "idem_item_fact_row",
        );
        let submit_result = service.execute(&submit, 9).expect("fact row write");
        assert_eq!(
            submit_result.disposition,
            ResourceStage1ToolResultDisposition::Applied,
            "{submit_result:#?}"
        );
        for field_id in &expected_ids {
            assert!(repository.field("target_1", field_id).is_some());
        }
        let submitted_target = repository.target("target_1").expect("submitted target");
        assert_eq!(
            submitted_target.classification_id.as_deref(),
            Some(plan.classification_id.as_str())
        );
        assert_eq!(
            submitted_target.research_status,
            ResourceStage1ResearchStatus::AgentFinalized
        );
    }

    #[test]
    fn uncertain_classification_submission_retains_its_legal_candidate() {
        let pipeline = crate::pipeline::resource_index_pipeline_batch_snapshot(
            yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("built-in snapshot");
        let plan = pipeline.item_plans.first().expect("item classification");
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.field_catalog =
            crate::stage1_direct::stage1_direct_pipeline_field_catalog(&pipeline, &[])
                .expect("unified field catalog");
        session.field_catalog_sha256 = hash_value(&session.field_catalog);
        session.itemization_policy =
            crate::stage1_direct::stage1_direct_frozen_session_policy(&pipeline, &[])
                .expect("frozen policy");
        session.itemization_policy_sha256 = hash_value(&session.itemization_policy);
        session.classification_definitions = pipeline.classification_definitions.clone();
        let catalog = Stage1FrozenFieldCatalog::from_session(&session).expect("frozen catalog");
        let binding = test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        let mut target = test_fixtures::target(
            ResourceStage1ResearchStatus::Running,
            ResourceStage1VerificationStatus::NotStarted,
        );
        target.target_kind = ResourceStage1PendingResourceTargetKind::Item;
        target.classification_state = ResourceStage1ClassificationState::Unresolved;
        target.classification_id = Some(plan.classification_id.clone());
        let applicable = catalog
            .fields_for_target(&target)
            .expect("unified fields exist before final classification");
        let pending_fields = applicable
            .iter()
            .map(|field| {
                let mut pending = test_fixtures::field();
                pending.field_id = field.field.field_id.clone();
                pending.field_contract_sha256 = hash_value(&field.field);
                pending
            })
            .collect::<Vec<_>>();
        let submitted_fields = applicable
            .into_iter()
            .map(|field| ResourceStage1FactFieldResearchInput {
                field_id: field.field.field_id.clone(),
                state: if field.field.field_id == "identity.original_title" {
                    ResourceStage1FactState::Known
                } else {
                    ResourceStage1FactState::Unresolved
                },
                candidate_value: (field.field.field_id == "identity.original_title")
                    .then(|| json!("Example")),
                candidate_sources: (field.field.field_id == "identity.original_title")
                    .then(source)
                    .into_iter()
                    .collect(),
                completeness: if field.field.field_id == "identity.original_title" {
                    ResourceStage1FactCompleteness::Complete
                } else {
                    ResourceStage1FactCompleteness::Unknown
                },
                research_note: None,
            })
            .collect::<Vec<_>>();
        let repository = test_support::InMemoryStage1PendingRepository::new(
            session,
            vec![binding.clone()],
            Some(target),
            pending_fields,
        );
        let service = Stage1DirectToolService::new(&repository);
        let submit = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::SubmitFactRow {
                identity_state: ResourceStage1IdentityInputState::Confirmed,
                identity_candidate: Some(json!({"original_title": "Example"})),
                fields: submitted_fields,
                classification_state: ResourceStage1ClassificationState::Conflict,
                classification_id: Some(plan.classification_id.clone()),
            }),
            1,
            "idem_uncertain_classification",
        );
        let result = service
            .execute(&submit, 9)
            .expect("uncertain fact row write");
        assert_eq!(
            result.disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let submitted = repository.target("target_1").expect("submitted target");
        assert_eq!(
            submitted.classification_state,
            ResourceStage1ClassificationState::Conflict
        );
        assert_eq!(
            submitted.classification_id.as_deref(),
            Some(plan.classification_id.as_str())
        );
        assert_eq!(
            submitted.research_status,
            ResourceStage1ResearchStatus::AgentFinalized
        );
    }

    #[test]
    fn stage1_repair_research_to_verification_handoff_preserves_separate_b_and_c_columns() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Research);
        let research_binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        let verification_binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Verification, "target_1");
        let repository = test_support::InMemoryStage1PendingRepository::new(
            session,
            vec![research_binding.clone(), verification_binding.clone()],
            Some(test_fixtures::target(
                ResourceStage1ResearchStatus::Running,
                ResourceStage1VerificationStatus::NotStarted,
            )),
            vec![test_fixtures::field()],
        );
        let service = Stage1DirectToolService::new(&repository);

        let premature_c = test_fixtures::trusted_call(
            &verification_binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertIdentityVerification {
                    state: ResourceStage1VerificationState::Confirmed,
                    suggested_identity: None,
                    sources: vec![source()],
                    note: Some("too early".to_owned()),
                },
            ),
            1,
            "idem_c_early",
        );
        assert_eq!(
            service
                .execute(&premature_c, 10)
                .expect("early C rejected")
                .disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        read_research_inputs(&service, &research_binding, true, "handoff_b");

        let research_write = test_fixtures::trusted_call(
            &research_binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::UpsertFields {
                fields: vec![ResourceStage1FactFieldResearchInput {
                    field_id: "title".to_owned(),
                    state: ResourceStage1FactState::Known,
                    candidate_value: Some(json!("Research title")),
                    candidate_sources: vec![source()],
                    completeness: ResourceStage1FactCompleteness::Complete,
                    research_note: Some("B result".to_owned()),
                }],
            }),
            1,
            "idem_b_fields",
        );
        let research_result = service.execute(&research_write, 11).expect("B fields");
        assert_eq!(
            research_result.disposition,
            ResourceStage1ToolResultDisposition::Applied,
            "{research_result:?}"
        );
        let replay = service.execute(&research_write, 12).expect("B replay");
        assert_eq!(
            replay.disposition,
            ResourceStage1ToolResultDisposition::Replayed
        );
        assert_eq!(
            repository
                .field("target_1", "title")
                .expect("field")
                .candidate_value,
            Some(json!("Research title"))
        );

        let incomplete_research_finalize = test_fixtures::trusted_call(
            &research_binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::Finalize),
            2,
            "idem_b_incomplete",
        );
        assert_eq!(
            service
                .execute(&incomplete_research_finalize, 13)
                .expect("B finalize requires explicit identity and classification")
                .disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );

        let research_identity = test_fixtures::trusted_call(
            &research_binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::UpsertIdentity {
                state: ResourceStage1IdentityInputState::Confirmed,
                identity_candidate: Some(json!({"canonical_name": "Example"})),
            }),
            2,
            "idem_b_identity",
        );
        assert_eq!(
            service
                .execute(&research_identity, 14)
                .expect("B identity")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let research_classification = test_fixtures::trusted_call(
            &research_binding,
            ResourceStage1ToolAction::FactWrite(
                ResourceStage1FactWriteAction::UpsertClassification {
                    state: ResourceStage1ClassificationState::Known,
                    classification_id: Some("resource.package".to_owned()),
                },
            ),
            3,
            "idem_b_classification",
        );
        assert_eq!(
            service
                .execute(&research_classification, 15)
                .expect("B classification")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let research_finalize = test_fixtures::trusted_call(
            &research_binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::Finalize),
            4,
            "idem_b_finalize",
        );
        assert!(
            service
                .execute(&research_finalize, 16)
                .expect("B finalize")
                .receipt
                .expect("receipt")
                .agent_finalized
        );
        let mut confirmed = repository.target("target_1").expect("target");
        assert_eq!(
            confirmed.research_status,
            ResourceStage1ResearchStatus::AgentFinalized
        );
        // This simulates the trusted executor's separate terminal-success
        // confirmation; model tool code cannot perform this transition.
        confirmed.research_status = ResourceStage1ResearchStatus::Confirmed;
        confirmed.verification_status = ResourceStage1VerificationStatus::Running;
        repository.replace_target(confirmed);
        let missing_reads = test_fixtures::trusted_call(
            &verification_binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::Finalize {
                    verification_verdict: ResourceStage1VerificationVerdict::Confirmed,
                },
            ),
            5,
            "idem_c_no_read_coverage",
        );
        let missing_reads = service
            .execute(&missing_reads, 16)
            .expect("C coverage gate");
        assert_eq!(
            missing_reads.disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        assert_eq!(missing_reads.issues[0].code, "verification_read_incomplete");
        read_verification_inputs(&service, &verification_binding, "handoff_c");

        let identity = test_fixtures::trusted_call(
            &verification_binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertIdentityVerification {
                    state: ResourceStage1VerificationState::Confirmed,
                    suggested_identity: None,
                    sources: vec![source()],
                    note: Some("C identity".to_owned()),
                },
            ),
            5,
            "idem_c_identity",
        );
        assert_eq!(
            service
                .execute(&identity, 17)
                .expect("C identity")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let classification = test_fixtures::trusted_call(
            &verification_binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertClassificationVerification {
                    state: ResourceStage1VerificationState::Confirmed,
                    suggested_classification_id: None,
                    sources: vec![source()],
                    note: Some("C classification".to_owned()),
                },
            ),
            6,
            "idem_c_classification",
        );
        assert_eq!(
            service
                .execute(&classification, 18)
                .expect("C classification")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let incomplete_verification_finalize = test_fixtures::trusted_call(
            &verification_binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::Finalize {
                    verification_verdict: ResourceStage1VerificationVerdict::Confirmed,
                },
            ),
            7,
            "idem_c_incomplete",
        );
        assert_eq!(
            service
                .execute(&incomplete_verification_finalize, 19)
                .expect("C finalize requires every field marker")
                .disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        let field = test_fixtures::trusted_call(
            &verification_binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::UpsertFieldVerifications {
                    fields: vec![ResourceStage1FactFieldVerificationInput {
                        field_id: "title".to_owned(),
                        state: ResourceStage1VerificationState::NeedsReview,
                        verified_value: Some(json!("Verified title")),
                        sources: vec![source()],
                        issues: vec![ResourceStage1VerificationIssue {
                            code: "source_gap".to_owned(),
                            message: "Only one direct source was available.".to_owned(),
                        }],
                        note: Some("C field".to_owned()),
                    }],
                },
            ),
            7,
            "idem_c_field",
        );
        assert_eq!(
            service.execute(&field, 20).expect("C field").disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let finalize = test_fixtures::trusted_call(
            &verification_binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::Finalize {
                    verification_verdict: ResourceStage1VerificationVerdict::Confirmed,
                },
            ),
            8,
            "idem_c_finalize",
        );
        let mismatch = service
            .execute(&finalize, 21)
            .expect("a corrected value cannot be globally confirmed");
        assert_eq!(
            mismatch.disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        assert_eq!(mismatch.current_revision, 8);
        assert_eq!(mismatch.issues[0].code, "verification_verdict_mismatch");
        assert_eq!(
            mismatch.issues[0].path.as_deref(),
            Some("action.verification_verdict")
        );
        assert_eq!(
            mismatch.issues[0].blocking_component.as_deref(),
            Some("field.title")
        );
        assert_eq!(
            mismatch.issues[0].expected_value,
            Some(json!("needs_review"))
        );
        assert_eq!(
            mismatch.issues[0].repair_hint_code.as_deref(),
            Some("use_required_verification_verdict")
        );
        let finalize = test_fixtures::trusted_call(
            &verification_binding,
            ResourceStage1ToolAction::VerificationWrite(
                ResourceStage1VerificationWriteAction::Finalize {
                    verification_verdict: ResourceStage1VerificationVerdict::NeedsReview,
                },
            ),
            8,
            "idem_c_finalize_needs_review",
        );
        let finalized = service.execute(&finalize, 22).expect("C finalize");
        assert!(finalized.receipt.expect("C receipt").agent_finalized);

        let target = repository.target("target_1").expect("C target");
        assert_eq!(
            target.identity_verification,
            Some(ResourceStage1VerificationState::Confirmed)
        );
        assert_eq!(
            target.identity_verification_note.as_deref(),
            Some("C identity")
        );
        assert_eq!(
            target.classification_verification,
            Some(ResourceStage1VerificationState::Confirmed)
        );
        assert_eq!(
            target.review_state,
            yichen_contracts::ResourceStage1ReviewState::NotReady
        );
        let field = repository.field("target_1", "title").expect("C field");
        assert_eq!(field.candidate_value, Some(json!("Research title")));
        assert_eq!(field.verified_value, Some(json!("Verified title")));
    }

    #[test]
    fn research_finalize_requires_explicit_identity_classification_and_every_field() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Research);
        let binding = test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        let repository = test_support::InMemoryStage1PendingRepository::new(
            session,
            vec![binding.clone()],
            Some(test_fixtures::target(
                ResourceStage1ResearchStatus::Running,
                ResourceStage1VerificationStatus::NotStarted,
            )),
            vec![test_fixtures::field()],
        );
        let service = Stage1DirectToolService::new(&repository);
        let finalize = |base_revision, idempotency_key| {
            test_fixtures::trusted_call(
                &binding,
                ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::Finalize),
                base_revision,
                idempotency_key,
            )
        };
        assert_eq!(
            service
                .execute(&finalize(1, "idem_empty"), 30)
                .expect("empty B result is rejected")
                .disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );

        let identity = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::UpsertIdentity {
                state: ResourceStage1IdentityInputState::Confirmed,
                identity_candidate: Some(json!({"canonical_name": "Example"})),
            }),
            1,
            "idem_identity_only",
        );
        assert_eq!(
            service
                .execute(&identity, 31)
                .expect("identity")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        assert_eq!(
            service
                .execute(&finalize(2, "idem_no_classification_or_field"), 32)
                .expect("missing classification and field are rejected")
                .disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );

        let classification = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::FactWrite(
                ResourceStage1FactWriteAction::UpsertClassification {
                    state: ResourceStage1ClassificationState::Known,
                    classification_id: Some("resource.package".to_owned()),
                },
            ),
            2,
            "idem_classification_only",
        );
        assert_eq!(
            service
                .execute(&classification, 33)
                .expect("classification")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        assert_eq!(
            service
                .execute(&finalize(3, "idem_no_field"), 34)
                .expect("missing field is rejected")
                .disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );

        let field = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::UpsertFields {
                fields: vec![ResourceStage1FactFieldResearchInput {
                    field_id: "title".to_owned(),
                    state: ResourceStage1FactState::Known,
                    candidate_value: Some(json!("Research title")),
                    candidate_sources: vec![source()],
                    completeness: ResourceStage1FactCompleteness::Complete,
                    research_note: None,
                }],
            }),
            3,
            "idem_field",
        );
        assert_eq!(
            service.execute(&field, 35).expect("field").disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let missing_reads = service
            .execute(&finalize(4, "idem_no_read_coverage"), 36)
            .expect("unobserved inputs are rejected");
        assert_eq!(
            missing_reads.disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        assert_eq!(
            missing_reads.issues[0].code,
            "classification_read_incomplete"
        );
        read_research_inputs(&service, &binding, true, "complete_b");
        assert!(
            service
                .execute(&finalize(4, "idem_complete"), 37)
                .expect("complete B result locks")
                .receipt
                .expect("receipt")
                .agent_finalized
        );
    }

    #[test]
    fn unresolved_identity_finalizes_without_fabricating_classification_or_fields() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Research);
        let binding = test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        let repository = test_support::InMemoryStage1PendingRepository::new(
            session,
            vec![binding.clone()],
            Some(test_fixtures::target(
                ResourceStage1ResearchStatus::Running,
                ResourceStage1VerificationStatus::NotStarted,
            )),
            vec![test_fixtures::field()],
        );
        let service = Stage1DirectToolService::new(&repository);
        read_research_inputs(&service, &binding, false, "identity_exception_b");
        let identity = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::UpsertIdentity {
                state: ResourceStage1IdentityInputState::Unresolved,
                identity_candidate: None,
            }),
            1,
            "idem_identity_unresolved",
        );
        assert_eq!(
            service
                .execute(&identity, 40)
                .expect("identity")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let finalize = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::Finalize),
            2,
            "idem_identity_exception_finalize",
        );
        assert!(
            service
                .execute(&finalize, 41)
                .expect("identity exception finalizes")
                .receipt
                .expect("receipt")
                .agent_finalized
        );
        let target = repository.target("target_1").expect("target");
        assert_eq!(
            target.research_status,
            ResourceStage1ResearchStatus::IdentityException
        );
        assert!(target.classification_research_revision_sha256.is_none());
        assert!(
            repository
                .field("target_1", "title")
                .expect("precreated package field")
                .research_revision_sha256
                .is_none()
        );
    }

    #[test]
    fn legacy_finalize_still_requires_locked_classification() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Research);
        let binding = test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        let mut target = test_fixtures::target(
            ResourceStage1ResearchStatus::Running,
            ResourceStage1VerificationStatus::NotStarted,
        );
        target.target_kind = ResourceStage1PendingResourceTargetKind::Item;
        target.classification_state = ResourceStage1ClassificationState::Unresolved;
        target.classification_id = Some("resource.document".to_owned());
        let repository = test_support::InMemoryStage1PendingRepository::new(
            session,
            vec![binding.clone()],
            Some(target),
            vec![test_fixtures::field()],
        );
        let service = Stage1DirectToolService::new(&repository);
        read_research_inputs(&service, &binding, true, "unlocked_classification");
        let identity = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::UpsertIdentity {
                state: ResourceStage1IdentityInputState::Confirmed,
                identity_candidate: Some(json!({"canonical_name": "Example"})),
            }),
            1,
            "idem_unlocked_identity",
        );
        assert_eq!(
            service
                .execute(&identity, 50)
                .expect("identity")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let classification = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::FactWrite(
                ResourceStage1FactWriteAction::UpsertClassification {
                    state: ResourceStage1ClassificationState::Unresolved,
                    classification_id: Some("resource.document".to_owned()),
                },
            ),
            2,
            "idem_unlocked_classification",
        );
        assert_eq!(
            service
                .execute(&classification, 51)
                .expect("unresolved classification")
                .disposition,
            ResourceStage1ToolResultDisposition::Applied
        );
        let finalize = test_fixtures::trusted_call(
            &binding,
            ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::Finalize),
            3,
            "idem_unlocked_finalize",
        );
        let result = service.execute(&finalize, 52).expect("finalize result");
        assert_eq!(
            result.disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        assert_eq!(result.issues[0].code, "classification_not_locked");
    }
}
