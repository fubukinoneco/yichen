//! Fixed B-stage fact-research tool service.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use yichen_contracts::{
    ResourceStage1ClassificationState, ResourceStage1FactFieldResearchInput,
    ResourceStage1FactReadAction, ResourceStage1FactWriteAction, ResourceStage1IdentityInputState,
    ResourceStage1IdentityState, ResourceStage1PendingFactField, ResourceStage1PendingFactTarget,
    ResourceStage1ResearchStatus, ResourceStage1ReviewKind, ResourceStage1SessionStage,
    ResourceStage1SessionStatus, ResourceStage1ToolAction, ResourceStage1ToolReadPage,
    ResourceStage1ToolResult, ResourceStage1TrustedToolCall, ResourceStage1VerificationStatus,
};

use super::pending_repository::{
    PrepareToolCallOutcome, Stage1PendingMutation, Stage1PendingMutationBody,
    Stage1PendingRepository, Stage1ReadCoverageAdvance, Stage1ReadCoverageStream,
    commit_with_receipt, hash_value, next_revision, prepare_tool_call, read_result, receipt,
    revision_conflict, validation_failure, validation_failure_with_field_value_paths,
};
use crate::pipeline_field_io::validate_stage1_field_value;
use crate::stage1_direct::policy::Stage1FrozenFieldCatalog;

const STAGE1_FIELD_VALUE_REPAIR_INSTRUCTION: &str = "请修正对应 cells.value。没有可靠值时写 dirty=2、value=\"暂无\"，source 使用当前工具 schema 的唯一缺失来源字符串。";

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
        ResourceStage1ToolAction::FactRead(action) => FactAction::Read(action),
        ResourceStage1ToolAction::FactWrite(action) => FactAction::Write(action),
        _ => unreachable!("dispatcher sends only B-stage actions"),
    };
    let target = match validate_fact_context(
        prepared.tool,
        prepared.snapshot.current_revision,
        &prepared.snapshot,
        matches!(&action, FactAction::Write(_)),
    ) {
        Ok(target) => target,
        Err(result) => return Ok(result),
    };
    match action {
        FactAction::Read(action) => read_fact_action(repository, &prepared, target, action),
        FactAction::Write(action) => {
            if !matches!(action, ResourceStage1FactWriteAction::SubmitFactRow { .. })
                && call.request.base_revision != prepared.snapshot.current_revision
            {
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
            let result =
                build_fact_write(&prepared, target, action, &call.context.public_run_id, next);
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
                body: Stage1PendingMutationBody::Fact { target, fields },
            };
            // This only freezes B-stage pending rows.  It does not confirm the
            // run or publish any record; the executor performs that handoff.
            commit_with_receipt(repository, &prepared, mutation)
        }
    }
}

enum FactAction<'a> {
    Read(&'a ResourceStage1FactReadAction),
    Write(&'a ResourceStage1FactWriteAction),
}

#[allow(clippy::result_large_err)]
fn validate_fact_context(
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
    if snapshot.session.stage != ResourceStage1SessionStage::Research {
        return Err(validation_failure(
            tool,
            current_revision,
            "stage_not_research",
            "当前会话不在事实索引阶段。",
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
            "research_not_writable",
            "事实索引任务未处于可写入状态。",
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
    if is_write && target.research_status != ResourceStage1ResearchStatus::Running {
        return Err(validation_failure(
            tool,
            current_revision,
            "research_target_locked",
            "该资源项的事实索引已锁定或尚未开始。",
        ));
    }
    Ok(target)
}

fn read_fact_action<R>(
    repository: &R,
    prepared: &super::pending_repository::PreparedToolCall,
    target: &ResourceStage1PendingFactTarget,
    action: &ResourceStage1FactReadAction,
) -> Result<ResourceStage1ToolResult, R::Error>
where
    R: Stage1PendingRepository,
{
    let catalog = Stage1FrozenFieldCatalog::from_session(&prepared.snapshot.session)
        .expect("fact context validates the frozen field policy");
    let classifications = catalog.classification_definitions_for_target(target.target_kind);
    match action {
        ResourceStage1FactReadAction::Context => Ok(read_result(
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
        ResourceStage1FactReadAction::ReadFieldPage { cursor, page_size } => {
            let entries = relevant_fields(&prepared.snapshot.fields, &catalog, target);
            covered_page(
                repository,
                prepared,
                Stage1ReadCoverageStream::Fields,
                cursor.as_deref(),
                *page_size,
                entries,
            )
        }
        ResourceStage1FactReadAction::ReadClassificationPage { cursor, page_size } => covered_page(
            repository,
            prepared,
            Stage1ReadCoverageStream::Classification,
            cursor.as_deref(),
            *page_size,
            classifications
                .iter()
                .map(|value| serde_json::to_value(value).expect("classification serializes"))
                .collect(),
        ),
    }
}

#[allow(clippy::result_large_err)]
fn build_fact_write(
    prepared: &super::pending_repository::PreparedToolCall,
    target: &ResourceStage1PendingFactTarget,
    action: &ResourceStage1FactWriteAction,
    writer_run_id: &str,
    next_revision: u64,
) -> Result<
    (
        ResourceStage1PendingFactTarget,
        Vec<ResourceStage1PendingFactField>,
        u64,
        bool,
    ),
    ResourceStage1ToolResult,
> {
    let mut next_target = target.clone();
    next_target.row_revision = next_revision;
    next_target.writer_research_run_id = Some(writer_run_id.to_owned());
    match action {
        ResourceStage1FactWriteAction::SubmitFactRow {
            identity_state,
            identity_candidate,
            fields,
            classification_state,
            classification_id,
        } => build_submitted_fact_row(
            prepared,
            target,
            next_target,
            *identity_state,
            identity_candidate,
            fields,
            *classification_state,
            classification_id.as_deref(),
        ),
        ResourceStage1FactWriteAction::UpsertIdentity {
            state,
            identity_candidate,
        } => {
            next_target.identity_state = match state {
                ResourceStage1IdentityInputState::Confirmed => {
                    ResourceStage1IdentityState::Confirmed
                }
                ResourceStage1IdentityInputState::Unresolved => {
                    ResourceStage1IdentityState::Unresolved
                }
                ResourceStage1IdentityInputState::Conflict => ResourceStage1IdentityState::Conflict,
            };
            next_target.identity_candidate = identity_candidate.clone();
            next_target.identity_research_revision_sha256 = Some(hash_value(&(
                "resource_stage1_identity_research",
                &prepared.request_sha256,
                state,
                identity_candidate,
            )));
            validate_target_projection(prepared, &next_target)?;
            Ok((next_target, Vec::new(), 1, false))
        }
        ResourceStage1FactWriteAction::UpsertClassification {
            state,
            classification_id,
        } => {
            let catalog = frozen_catalog(prepared)?;
            if let Some(classification_id) = classification_id
                && !catalog.classification_is_allowed(target.target_kind, classification_id)
            {
                return Err(validation_failure(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "unknown_classification",
                    "分类必须来自本批次冻结的分类管道。",
                ));
            }
            if target.classification_state == ResourceStage1ClassificationState::Known
                && (target.classification_state != *state
                    || target.classification_id.as_deref() != classification_id.as_deref())
            {
                return Err(validation_failure(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "classification_contract_locked",
                    "分类已锁定字段合同；不同分类必须进入核查和人工审核，不能在原任务中换表。",
                ));
            }
            next_target.classification_state = *state;
            next_target.classification_id = classification_id.clone();
            next_target.classification_research_revision_sha256 = Some(hash_value(&(
                "resource_stage1_classification_research",
                &prepared.request_sha256,
                state,
                classification_id,
            )));
            validate_target_projection(prepared, &next_target)?;
            let rows = materialize_locked_classification_fields(prepared, &next_target)?;
            let written_row_count = rows.len() as u64 + 1;
            Ok((next_target, rows, written_row_count, false))
        }
        ResourceStage1FactWriteAction::UpsertFields { fields } => {
            let rows = update_research_fields(prepared, target, fields)?;
            validate_target_projection(prepared, &next_target)?;
            Ok((next_target, rows.clone(), rows.len() as u64 + 1, false))
        }
        ResourceStage1FactWriteAction::Finalize => {
            if target.identity_research_revision_sha256.is_none() {
                return Err(validation_failure(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "identity_research_incomplete",
                    "身份必须由当前事实任务明确写入后才能锁定。",
                ));
            }
            if !prepared.snapshot.read_coverage.classification_complete {
                return Err(validation_failure(
                    prepared.tool,
                    prepared.snapshot.current_revision,
                    "classification_read_incomplete",
                    "必须按顺序读取完当前资源的冻结分类列表后才能锁定事实任务。",
                ));
            }
            if target.identity_state == ResourceStage1IdentityState::Confirmed {
                if !prepared.snapshot.read_coverage.field_complete {
                    return Err(validation_failure(
                        prepared.tool,
                        prepared.snapshot.current_revision,
                        "field_read_incomplete",
                        "必须在分类锁定后按顺序读取完全部适用字段再锁定事实任务。",
                    ));
                }
                ensure_complete_field_projection(prepared, target)?;
            }
            let revision_sha256 = hash_value(&(
                "resource_stage1_research_finalize",
                &prepared.request_sha256,
                &next_target,
                &prepared.snapshot.fields,
            ));
            next_target.research_revision_sha256 = Some(revision_sha256);
            match next_target.identity_state {
                ResourceStage1IdentityState::Confirmed => {
                    next_target.research_status = ResourceStage1ResearchStatus::AgentFinalized;
                    next_target.review_kind = ResourceStage1ReviewKind::Normal;
                }
                ResourceStage1IdentityState::Unresolved | ResourceStage1IdentityState::Conflict => {
                    next_target.research_status = ResourceStage1ResearchStatus::IdentityException;
                    // B may close C's gate for an identity exception, but it
                    // never writes any C verification value or issue column.
                    next_target.verification_status =
                        ResourceStage1VerificationStatus::NotApplicable;
                    next_target.review_kind = ResourceStage1ReviewKind::IdentityException;
                }
            }
            validate_target_projection(prepared, &next_target)?;
            Ok((next_target, Vec::new(), 1, true))
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::result_large_err)]
fn build_submitted_fact_row(
    prepared: &super::pending_repository::PreparedToolCall,
    current: &ResourceStage1PendingFactTarget,
    mut next: ResourceStage1PendingFactTarget,
    identity_state: ResourceStage1IdentityInputState,
    identity_candidate: &Option<Value>,
    inputs: &[ResourceStage1FactFieldResearchInput],
    classification_state: ResourceStage1ClassificationState,
    classification_id: Option<&str>,
) -> Result<
    (
        ResourceStage1PendingFactTarget,
        Vec<ResourceStage1PendingFactField>,
        u64,
        bool,
    ),
    ResourceStage1ToolResult,
> {
    let catalog = frozen_catalog(prepared)?;
    if classification_id
        .is_some_and(|id| !catalog.classification_is_allowed(current.target_kind, id))
    {
        return Err(validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "unknown_classification",
            "分类必须来自当前动态分类管道。",
        ));
    }

    let original_title = inputs
        .iter()
        .find(|input| input.field_id == "identity.original_title");
    let derived_identity = original_title
        .and_then(|input| input.candidate_value.as_ref())
        .map(|title| serde_json::json!({"original_title": title}));
    // `identity_candidate` is a hidden compatibility wrapper used by the
    // existing publication key. The reviewed field is the single truth.
    let normalized_identity_candidate = derived_identity.or_else(|| identity_candidate.clone());
    next.identity_state = match identity_state {
        ResourceStage1IdentityInputState::Confirmed => ResourceStage1IdentityState::Confirmed,
        ResourceStage1IdentityInputState::Unresolved => ResourceStage1IdentityState::Unresolved,
        ResourceStage1IdentityInputState::Conflict => ResourceStage1IdentityState::Conflict,
    };
    next.identity_candidate = normalized_identity_candidate.clone();
    next.identity_research_revision_sha256 = Some(hash_value(&(
        "resource_stage1_identity_research",
        &prepared.request_sha256,
        identity_state,
        &normalized_identity_candidate,
    )));
    next.classification_state = classification_state;
    next.classification_id = classification_id.map(str::to_owned);
    next.classification_research_revision_sha256 = Some(hash_value(&(
        "resource_stage1_classification_research",
        &prepared.request_sha256,
        classification_state,
        classification_id,
    )));

    let applicable = catalog.fields_for_target(&next).map_err(|_| {
        validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "invalid_frozen_field_policy",
            "本批次统一事实字段不可用。",
        )
    })?;
    let expected = applicable
        .iter()
        .map(|frozen| frozen.field.field_id.as_str())
        .collect::<BTreeSet<_>>();
    let actual = inputs
        .iter()
        .map(|input| input.field_id.as_str())
        .collect::<BTreeSet<_>>();
    if expected != actual || inputs.len() != actual.len() {
        return Err(validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "fact_row_field_coverage_incomplete",
            "请一次提交当前事实表的全部字段，每个字段恰好一次。",
        ));
    }

    let mut previous_by_id = prepared
        .snapshot
        .fields
        .iter()
        .map(|field| (field.field_id.as_str(), field))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut rows = Vec::with_capacity(inputs.len());
    for input in inputs {
        let Some(contract) = catalog.field(&input.field_id).map(|frozen| &frozen.field) else {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "field_contract_missing",
                "当前资源项缺少统一事实字段合同。",
            ));
        };
        if let Some(value) = &input.candidate_value
            && let Err(paths) = validate_stage1_field_value(value, contract)
        {
            return Err(validation_failure_with_field_value_paths(
                prepared.tool,
                prepared.snapshot.current_revision,
                &format!("字段值不符合字段定义；{STAGE1_FIELD_VALUE_REPAIR_INSTRUCTION}"),
                &stage1_model_cell_value_path(&input.field_id),
                &input.field_id,
                paths,
                "match_current_cell_contract_or_use_missing_sentinel",
            ));
        }
        let Some(previous) = previous_by_id.remove(input.field_id.as_str()) else {
            return Err(validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "field_row_missing",
                "待审核字段尚未由宿主建立。",
            ));
        };
        let mut row = previous.clone();
        row.research_state = input.state;
        row.candidate_value = input.candidate_value.clone();
        row.candidate_sources.clone_from(&input.candidate_sources);
        row.completeness = input.completeness;
        row.research_note.clone_from(&input.research_note);
        row.research_revision_sha256 = Some(hash_value(&(
            "resource_stage1_field_research",
            &prepared.request_sha256,
            input,
        )));
        row.row_revision = row.row_revision.checked_add(1).ok_or_else(|| {
            validation_failure(
                prepared.tool,
                prepared.snapshot.current_revision,
                "revision_overflow",
                "字段版本号无法继续递增。",
            )
        })?;
        rows.push(row);
    }

    next.research_revision_sha256 = Some(hash_value(&(
        "resource_stage1_research_finalize",
        &prepared.request_sha256,
        &next,
        &rows,
    )));
    // Uncertainty is review metadata, not a second workflow branch. A legal
    // candidate row always reaches the same simple review table.
    next.research_status = ResourceStage1ResearchStatus::AgentFinalized;
    next.review_kind = ResourceStage1ReviewKind::Normal;
    validate_target_projection(prepared, &next)?;
    let written = rows.len() as u64 + 1;
    Ok((next, rows, written, true))
}

#[allow(clippy::result_large_err)]
fn update_research_fields(
    prepared: &super::pending_repository::PreparedToolCall,
    target: &ResourceStage1PendingFactTarget,
    inputs: &[ResourceStage1FactFieldResearchInput],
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
        if let Some(value) = &input.candidate_value
            && let Err(paths) = validate_stage1_field_value(value, contract)
        {
            return Err(validation_failure_with_field_value_paths(
                prepared.tool,
                prepared.snapshot.current_revision,
                &format!("字段值不符合冻结合同；{STAGE1_FIELD_VALUE_REPAIR_INSTRUCTION}"),
                &stage1_model_cell_value_path(&input.field_id),
                &input.field_id,
                paths,
                "match_current_cell_contract_or_use_missing_sentinel",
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
        let mut row = previous.clone();
        row.research_state = input.state;
        row.candidate_value = input.candidate_value.clone();
        row.candidate_sources = input.candidate_sources.clone();
        row.completeness = input.completeness;
        row.research_note = input.research_note.clone();
        row.research_revision_sha256 = Some(hash_value(&(
            "resource_stage1_field_research",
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
                "invalid_research_field",
                "事实字段不符合冻结的数据结构。",
            ));
        }
        rows.push(row);
    }
    Ok(rows)
}

#[allow(clippy::result_large_err)]
fn ensure_complete_field_projection(
    prepared: &super::pending_repository::PreparedToolCall,
    target: &ResourceStage1PendingFactTarget,
) -> Result<(), ResourceStage1ToolResult> {
    if target.classification_state != ResourceStage1ClassificationState::Known
        || target.classification_id.is_none()
    {
        return Err(validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "classification_not_locked",
            "身份已确认的资源必须先从冻结分类列表锁定一个明确分类。",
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
    if target.classification_research_revision_sha256.is_none() {
        return Err(validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "target_research_incomplete",
            "已确认身份的资源必须由当前事实任务明确写入分类后才能锁定。",
        ));
    }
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
            actual
                .get(field_id)
                .is_some_and(|field| field.research_revision_sha256.is_some())
        })
    {
        return Err(validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "field_projection_incomplete",
            "所有适用字段都需由当前事实任务明确写入后才能锁定。",
        ));
    }
    Ok(())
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
            "资源项事实状态不符合待审核表结构。",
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

#[allow(clippy::result_large_err)]
fn materialize_locked_classification_fields(
    prepared: &super::pending_repository::PreparedToolCall,
    next: &ResourceStage1PendingFactTarget,
) -> Result<Vec<ResourceStage1PendingFactField>, ResourceStage1ToolResult> {
    let catalog = frozen_catalog(prepared)?;
    let expected = catalog.fields_for_target(next).map_err(|_| {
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
        .map(|field| {
            (
                field.field_id.as_str(),
                field.field_contract_sha256.as_str(),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    if actual.len() != prepared.snapshot.fields.len()
        || actual.len() != expected.len()
        || expected.iter().any(|frozen| {
            actual
                .get(frozen.field.field_id.as_str())
                .is_none_or(|digest| *digest != hash_value(&frozen.field))
        })
    {
        return Err(validation_failure(
            prepared.tool,
            prepared.snapshot.current_revision,
            "classification_field_contract_conflict",
            "分类写入必须复用 A 阶段交接时建立的完整统一字段行。",
        ));
    }
    Ok(Vec::new())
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

fn stage1_model_cell_value_path(field_id: &str) -> String {
    format!("cells[field_id={field_id}].value")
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
                yichen_contracts::ResourceStage1ToolName::FactRead,
                0,
                "invalid_cursor",
                "分页游标无效。",
            )
        })?
        .unwrap_or(0);
    if start > entries.len() {
        return Err(validation_failure(
            yichen_contracts::ResourceStage1ToolName::FactRead,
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
    use super::*;

    #[test]
    fn field_value_repair_uses_the_current_model_cell_contract() {
        assert_eq!(
            stage1_model_cell_value_path("identity.original_title"),
            "cells[field_id=identity.original_title].value"
        );
        assert!(STAGE1_FIELD_VALUE_REPAIR_INSTRUCTION.contains("dirty=2"));
        assert!(STAGE1_FIELD_VALUE_REPAIR_INSTRUCTION.contains("value=\"暂无\""));
        assert!(STAGE1_FIELD_VALUE_REPAIR_INSTRUCTION.contains("当前工具 schema"));
        assert!(!STAGE1_FIELD_VALUE_REPAIR_INSTRUCTION.contains("candidate_value"));
        assert!(!STAGE1_FIELD_VALUE_REPAIR_INSTRUCTION.contains("unresolved"));
        assert!(!STAGE1_FIELD_VALUE_REPAIR_INSTRUCTION.contains("null"));
    }
}
