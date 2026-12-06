use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};

use postgres::{Client, Row};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::canonical::{canonical_json_bytes, canonical_sha256};
use crate::model::{
    FormalStepKind, to_i64, to_u64, validate_hash, validate_identifier, validate_text,
};
use crate::source::FormalSourceBindingReceipt;
use crate::{XingshiFormalError, XingshiFormalErrorKind};

const MAX_RELATED_COGNITIONS: usize = 32_768;
const MAX_TASK_BOUND_QUERY_TERMS: usize = 64;
const MAX_TASK_BOUND_QUERY_TERM_BYTES: usize = 512;
const MAX_TASK_BOUND_CANDIDATE_BYTES: usize = 32_768;
const TASK_BOUND_COGNITION_RESULT_UTF8_BUDGET: usize = 1024 * 1024;
const TASK_BOUND_COGNITION_TOO_BROAD_CODE: &str =
    "xingshi.formal.task_bound_cognition_query_too_broad";
const MAX_SEMANTIC_SCORE_MICROS: u32 = 1_000_000;
const TAG_CANDIDATE_QUERY: &str = "
    SELECT cognition_id FROM yichen_xingshi.cognition_records
    WHERE workspace_id = $1
      AND EXISTS (
          SELECT 1 FROM jsonb_array_elements_text(tags_json) AS stored(value)
          WHERE lower(stored.value) IN (
              SELECT lower(requested.value)
              FROM jsonb_array_elements_text(($2::text)::jsonb) AS requested(value)
          )
      )
    ORDER BY cognition_id
    LIMIT $3";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CognitionSemanticDirection {
    Semantic,
    ReverseSemantic,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CognitionSemanticSearchRequest {
    pub workspace_id: String,
    pub terms: Vec<String>,
    pub direction: CognitionSemanticDirection,
    pub max_hits: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CognitionSemanticHit {
    pub cognition_id: String,
    pub score_micros: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CognitionSemanticSearchError;

pub trait CognitionSemanticSearch {
    fn search(
        &self,
        request: &CognitionSemanticSearchRequest,
    ) -> Result<Vec<CognitionSemanticHit>, CognitionSemanticSearchError>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelatedCognitionSnapshot {
    pub cognition_id: String,
    pub content: String,
    pub notes: String,
    pub score: u8,
    pub tags: Vec<String>,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskBoundCognitionPrepareRequest {
    pub schema_version: u32,
    pub formal_run_id: String,
    pub formal_step_id: String,
    pub source_manifest_sha256: String,
    pub candidate_statement: String,
    pub synonym_terms: Vec<String>,
    pub near_synonym_terms: Vec<String>,
    pub antonym_or_reverse_terms: Vec<String>,
    pub tags: Vec<String>,
    #[serde(default)]
    pub source_refs: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskBoundCognitionMatchChannel {
    Tag,
    Synonym,
    NearSynonym,
    AntonymOrReverse,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskBoundCognitionChannelCounts {
    pub tag: u32,
    pub synonym: u32,
    pub near_synonym: u32,
    pub antonym_or_reverse: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskBoundCognitionCandidate {
    pub candidate_statement: String,
    pub synonym_terms: Vec<String>,
    pub near_synonym_terms: Vec<String>,
    pub antonym_or_reverse_terms: Vec<String>,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskBoundRelatedCognitionMatch {
    pub cognition: RelatedCognitionSnapshot,
    pub channels: BTreeSet<TaskBoundCognitionMatchChannel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synonym_score_micros: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub near_synonym_score_micros: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antonym_or_reverse_score_micros: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskBoundCognitionPrepareResult {
    pub schema_version: u32,
    pub candidate_digest_sha256: String,
    pub formal_run_id: String,
    pub formal_step_id: String,
    pub source_manifest_sha256: String,
    #[serde(default)]
    pub source_refs: Vec<String>,
    pub workspace_cognition_epoch: u64,
    pub candidate: TaskBoundCognitionCandidate,
    pub candidate_cognition_count: u32,
    pub channel_counts: TaskBoundCognitionChannelCounts,
    pub related_input_utf8_byte_budget: u32,
    pub retained_cognitions_utf8_bytes: u32,
    pub related_input_complete: bool,
    pub coverage_rule: RelatedInputCoverageRule,
    pub cognitions: Vec<TaskBoundRelatedCognitionMatch>,
    pub result_sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelatedInputCoverageRule {
    CompleteSortedPagesV1,
}

pub struct PostgresCognitionQueryService {
    client: Mutex<Client>,
}

impl PostgresCognitionQueryService {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    /// Resolves one cognition candidate for the autonomous daily cognition
    /// task. Results are task-bound and cached by the sidecar task state,
    /// never persisted as a query plan or related-input record.
    pub fn prepare_task_bound_cognition_workspace<S: CognitionSemanticSearch + ?Sized>(
        &self,
        workspace_id: &str,
        request: &TaskBoundCognitionPrepareRequest,
        semantic_search: &S,
        now_unix_ms: u64,
    ) -> Result<TaskBoundCognitionPrepareResult, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        validate_task_bound_cognition_request(request)?;
        if now_unix_ms == 0 {
            return invalid();
        }

        // Freeze the current set before independent semantic and tag retrieval,
        // then recheck the task binding and epoch before returning a result.
        let workspace_cognition_epoch = {
            let now = to_i64(now_unix_ms)?;
            let mut client = self.client()?;
            let mut transaction = client.transaction().map_err(storage)?;
            validate_task_bound_formal_binding(&mut transaction, workspace_id, request)?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.cognition_workspace_epochs
                     (workspace_id, current_set_epoch, updated_at_unix_ms)
                     VALUES ($1, 0, $2)
                     ON CONFLICT (workspace_id) DO NOTHING",
                    &[&workspace_id, &now],
                )
                .map_err(database)?;
            let epoch = to_u64(
                transaction
                    .query_one(
                        "SELECT current_set_epoch
                           FROM yichen_xingshi.cognition_workspace_epochs
                          WHERE workspace_id = $1 FOR UPDATE",
                        &[&workspace_id],
                    )
                    .map_err(storage)?
                    .get("current_set_epoch"),
            )?;
            transaction.commit().map_err(storage)?;
            epoch
        };

        let (synonym_hits, near_synonym_hits, antonym_or_reverse_hits) =
            search_task_bound_semantic_channels(semantic_search, workspace_id, request)?;
        let candidate = TaskBoundCognitionCandidate {
            candidate_statement: request.candidate_statement.clone(),
            synonym_terms: request.synonym_terms.clone(),
            near_synonym_terms: request.near_synonym_terms.clone(),
            antonym_or_reverse_terms: request.antonym_or_reverse_terms.clone(),
            tags: request.tags.clone(),
        };
        let candidate_digest_sha256 = canonical_sha256(&candidate)?;
        let source_refs = request.source_refs.clone();

        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        validate_task_bound_formal_binding(&mut transaction, workspace_id, request)?;
        let locked_epoch = to_u64(
            transaction
                .query_one(
                    "SELECT current_set_epoch
                       FROM yichen_xingshi.cognition_workspace_epochs
                      WHERE workspace_id = $1 FOR UPDATE",
                    &[&workspace_id],
                )
                .map_err(storage)?
                .get("current_set_epoch"),
        )?;
        if locked_epoch != workspace_cognition_epoch {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }

        let cognitions = collect_task_bound_cognitions(
            &mut transaction,
            workspace_id,
            &request.tags,
            synonym_hits,
            near_synonym_hits,
            antonym_or_reverse_hits,
        )?;
        let candidate_cognition_count =
            u32::try_from(cognitions.len()).map_err(|_| integrity_error())?;
        let channel_counts = task_bound_channel_counts(&cognitions)?;
        let retained_bytes = canonical_json_bytes(&cognitions)?.len();
        let related_input_utf8_byte_budget = u32::try_from(TASK_BOUND_COGNITION_RESULT_UTF8_BUDGET)
            .map_err(|_| integrity_error())?;
        let retained_cognitions_utf8_bytes =
            u32::try_from(retained_bytes).map_err(|_| integrity_error())?;
        let fingerprint = json!({
            "schema_version": 1,
            "candidate_digest_sha256": candidate_digest_sha256,
            "formal_run_id": request.formal_run_id,
            "formal_step_id": request.formal_step_id,
            "source_manifest_sha256": request.source_manifest_sha256,
            "source_refs": source_refs,
            "workspace_cognition_epoch": workspace_cognition_epoch,
            "candidate": candidate,
            "candidate_cognition_count": candidate_cognition_count,
            "channel_counts": channel_counts,
            "related_input_utf8_byte_budget": related_input_utf8_byte_budget,
            "retained_cognitions_utf8_bytes": retained_cognitions_utf8_bytes,
            "related_input_complete": true,
            "coverage_rule": RelatedInputCoverageRule::CompleteSortedPagesV1,
            "cognitions": cognitions,
        });
        let result_sha256 = canonical_sha256(&fingerprint)?;
        let result = TaskBoundCognitionPrepareResult {
            schema_version: 1,
            candidate_digest_sha256,
            formal_run_id: request.formal_run_id.clone(),
            formal_step_id: request.formal_step_id.clone(),
            source_manifest_sha256: request.source_manifest_sha256.clone(),
            source_refs,
            workspace_cognition_epoch,
            candidate,
            candidate_cognition_count,
            channel_counts,
            related_input_utf8_byte_budget,
            retained_cognitions_utf8_bytes,
            related_input_complete: true,
            coverage_rule: RelatedInputCoverageRule::CompleteSortedPagesV1,
            cognitions,
            result_sha256,
        };
        ensure_task_bound_result_budget(&result)?;
        transaction.commit().map_err(storage)?;
        Ok(result)
    }

    fn client(&self) -> Result<MutexGuard<'_, Client>, XingshiFormalError> {
        self.client
            .lock()
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable))
    }
}

fn validate_task_bound_formal_binding(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    request: &TaskBoundCognitionPrepareRequest,
) -> Result<(), XingshiFormalError> {
    let run = transaction
        .query_opt(
            "SELECT workspace_id, task_kind, status, source_manifest_sha256
               FROM yichen_xingshi.formal_runs
              WHERE run_id = $1 FOR UPDATE",
            &[&request.formal_run_id],
        )
        .map_err(storage)?
        .ok_or_else(not_found_error)?;
    if run.get::<_, String>("workspace_id") != workspace_id
        || run.get::<_, String>("task_kind") != "daily_cognition_and_temporary_knowledge"
        || run.get::<_, String>("status") != "running"
        || run
            .get::<_, Option<String>>("source_manifest_sha256")
            .as_deref()
            != Some(request.source_manifest_sha256.as_str())
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    let source_binding = transaction
        .query_opt(
            "SELECT source_kind, source_sha256,
                    receipt_json::text AS receipt_json_text
               FROM yichen_xingshi.formal_source_bindings
              WHERE run_id = $1 FOR UPDATE",
            &[&request.formal_run_id],
        )
        .map_err(storage)?
        .ok_or_else(integrity_error)?;
    let source_receipt: FormalSourceBindingReceipt =
        serde_json::from_str(source_binding.get("receipt_json_text"))
            .map_err(|_| integrity_error())?;
    let allowed_source_refs = source_receipt.allowed_source_refs();
    if source_binding.get::<_, String>("source_kind") != source_receipt.source_kind()
        || source_binding.get::<_, String>("source_sha256") != request.source_manifest_sha256
        || source_receipt.source_sha256() != request.source_manifest_sha256
        || request
            .source_refs
            .iter()
            .any(|source_ref| !allowed_source_refs.contains(source_ref))
    {
        return Err(integrity_error());
    }
    let step = transaction
        .query_opt(
            "SELECT step_kind, status
               FROM yichen_xingshi.formal_steps
              WHERE run_id = $1 AND step_id = $2 FOR UPDATE",
            &[&request.formal_run_id, &request.formal_step_id],
        )
        .map_err(storage)?
        .ok_or_else(not_found_error)?;
    if request.formal_step_id != "03-daily-cognition-and-temporary-knowledge"
        || step.get::<_, String>("step_kind")
            != FormalStepKind::DailyCognitionAndTemporaryKnowledge.as_str()
        || step.get::<_, String>("status") != "running"
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    Ok(())
}

fn ensure_task_bound_result_budget(
    result: &TaskBoundCognitionPrepareResult,
) -> Result<(), XingshiFormalError> {
    if canonical_json_bytes(result)?.len() > TASK_BOUND_COGNITION_RESULT_UTF8_BUDGET {
        return Err(XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::InvalidRequest,
            TASK_BOUND_COGNITION_TOO_BROAD_CODE,
        ));
    }
    Ok(())
}

fn search_semantic<S: CognitionSemanticSearch + ?Sized>(
    search: &S,
    workspace_id: &str,
    terms: &[String],
    direction: CognitionSemanticDirection,
) -> Result<Vec<CognitionSemanticHit>, XingshiFormalError> {
    let hits = search
        .search(&CognitionSemanticSearchRequest {
            workspace_id: workspace_id.to_owned(),
            terms: terms.to_vec(),
            direction,
            max_hits: (MAX_RELATED_COGNITIONS + 1) as u32,
        })
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::CognitionQueryUnavailable))?;
    if hits.len() > MAX_RELATED_COGNITIONS {
        return invalid();
    }
    Ok(hits)
}

fn search_semantic_if_present<S: CognitionSemanticSearch + ?Sized>(
    search: &S,
    workspace_id: &str,
    terms: &[String],
    direction: CognitionSemanticDirection,
) -> Result<Vec<CognitionSemanticHit>, XingshiFormalError> {
    if terms.is_empty() {
        Ok(Vec::new())
    } else {
        search_semantic(search, workspace_id, terms, direction)
    }
}

type TaskBoundSemanticHits = (
    Vec<CognitionSemanticHit>,
    Vec<CognitionSemanticHit>,
    Vec<CognitionSemanticHit>,
);

fn search_task_bound_semantic_channels<S: CognitionSemanticSearch + ?Sized>(
    search: &S,
    workspace_id: &str,
    request: &TaskBoundCognitionPrepareRequest,
) -> Result<TaskBoundSemanticHits, XingshiFormalError> {
    Ok((
        search_semantic_if_present(
            search,
            workspace_id,
            &request.synonym_terms,
            CognitionSemanticDirection::Semantic,
        )?,
        search_semantic_if_present(
            search,
            workspace_id,
            &request.near_synonym_terms,
            CognitionSemanticDirection::Semantic,
        )?,
        search_semantic_if_present(
            search,
            workspace_id,
            &request.antonym_or_reverse_terms,
            CognitionSemanticDirection::ReverseSemantic,
        )?,
    ))
}

fn validate_hit(hit: &CognitionSemanticHit) -> Result<(), XingshiFormalError> {
    validate_identifier(&hit.cognition_id)?;
    if hit.score_micros > MAX_SEMANTIC_SCORE_MICROS {
        return invalid();
    }
    Ok(())
}

fn row_to_cognition_snapshot(row: &Row) -> Result<RelatedCognitionSnapshot, XingshiFormalError> {
    let score: i16 = row.get("score");
    Ok(RelatedCognitionSnapshot {
        cognition_id: row.get("cognition_id"),
        content: row.get("content"),
        notes: row.get("notes"),
        score: u8::try_from(score).map_err(|_| integrity_error())?,
        tags: serde_json::from_str(row.get("tags_json_text")).map_err(|_| integrity_error())?,
        revision: to_u64(row.get("revision"))?,
    })
}

#[derive(Default)]
struct TaskBoundMatchEvidence {
    tag: bool,
    synonym_score_micros: Option<u32>,
    near_synonym_score_micros: Option<u32>,
    antonym_or_reverse_score_micros: Option<u32>,
}

fn insert_task_bound_semantic_hits(
    evidence: &mut BTreeMap<String, TaskBoundMatchEvidence>,
    hits: Vec<CognitionSemanticHit>,
    channel: TaskBoundCognitionMatchChannel,
) -> Result<(), XingshiFormalError> {
    if hits.len() > MAX_RELATED_COGNITIONS {
        return invalid();
    }
    let mut lane_ids = BTreeSet::new();
    for hit in hits {
        validate_hit(&hit)?;
        if !lane_ids.insert(hit.cognition_id.clone()) {
            return invalid();
        }
        let entry = evidence.entry(hit.cognition_id).or_default();
        match channel {
            TaskBoundCognitionMatchChannel::Synonym => {
                entry.synonym_score_micros = Some(hit.score_micros);
            }
            TaskBoundCognitionMatchChannel::NearSynonym => {
                entry.near_synonym_score_micros = Some(hit.score_micros);
            }
            TaskBoundCognitionMatchChannel::AntonymOrReverse => {
                entry.antonym_or_reverse_score_micros = Some(hit.score_micros);
            }
            TaskBoundCognitionMatchChannel::Tag => return invalid(),
        }
    }
    Ok(())
}

fn collect_task_bound_cognitions(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    tags: &[String],
    synonym_hits: Vec<CognitionSemanticHit>,
    near_synonym_hits: Vec<CognitionSemanticHit>,
    antonym_or_reverse_hits: Vec<CognitionSemanticHit>,
) -> Result<Vec<TaskBoundRelatedCognitionMatch>, XingshiFormalError> {
    let mut evidence = BTreeMap::new();
    insert_task_bound_semantic_hits(
        &mut evidence,
        synonym_hits,
        TaskBoundCognitionMatchChannel::Synonym,
    )?;
    insert_task_bound_semantic_hits(
        &mut evidence,
        near_synonym_hits,
        TaskBoundCognitionMatchChannel::NearSynonym,
    )?;
    insert_task_bound_semantic_hits(
        &mut evidence,
        antonym_or_reverse_hits,
        TaskBoundCognitionMatchChannel::AntonymOrReverse,
    )?;

    // The broad tag route remains independent from the three semantic routes.
    let tags_json = serde_json::to_string(tags).map_err(|_| integrity_error())?;
    let tag_limit = i64::try_from(MAX_RELATED_COGNITIONS + 1).map_err(|_| integrity_error())?;
    let tag_rows = transaction
        .query(
            TAG_CANDIDATE_QUERY,
            &[&workspace_id, &tags_json, &tag_limit],
        )
        .map_err(storage)?;
    if tag_rows.len() > MAX_RELATED_COGNITIONS {
        return invalid();
    }
    for row in tag_rows {
        let cognition_id: String = row.get("cognition_id");
        evidence.entry(cognition_id).or_default().tag = true;
    }
    if evidence.len() > MAX_RELATED_COGNITIONS {
        return invalid();
    }

    let cognition_ids = evidence.keys().cloned().collect::<Vec<_>>();
    let cognition_ids_json =
        serde_json::to_string(&cognition_ids).map_err(|_| integrity_error())?;
    let rows = transaction
        .query(
            "SELECT cognition_id, content, notes, score, tags_json::text AS tags_json_text,
                    revision
               FROM yichen_xingshi.cognition_records
              WHERE workspace_id = $1
                AND cognition_id IN (
                    SELECT jsonb_array_elements_text(($2::text)::jsonb)
                )
              ORDER BY cognition_id",
            &[&workspace_id, &cognition_ids_json],
        )
        .map_err(storage)?;
    if rows.len() != cognition_ids.len() {
        return Err(integrity_error());
    }
    rows.into_iter()
        .map(|row| {
            let cognition_id: String = row.get("cognition_id");
            let evidence = evidence.get(&cognition_id).ok_or_else(integrity_error)?;
            let mut channels = BTreeSet::new();
            if evidence.tag {
                channels.insert(TaskBoundCognitionMatchChannel::Tag);
            }
            if evidence.synonym_score_micros.is_some() {
                channels.insert(TaskBoundCognitionMatchChannel::Synonym);
            }
            if evidence.near_synonym_score_micros.is_some() {
                channels.insert(TaskBoundCognitionMatchChannel::NearSynonym);
            }
            if evidence.antonym_or_reverse_score_micros.is_some() {
                channels.insert(TaskBoundCognitionMatchChannel::AntonymOrReverse);
            }
            if channels.is_empty() {
                return Err(integrity_error());
            }
            Ok(TaskBoundRelatedCognitionMatch {
                cognition: row_to_cognition_snapshot(&row)?,
                channels,
                synonym_score_micros: evidence.synonym_score_micros,
                near_synonym_score_micros: evidence.near_synonym_score_micros,
                antonym_or_reverse_score_micros: evidence.antonym_or_reverse_score_micros,
            })
        })
        .collect()
}

fn task_bound_channel_counts(
    cognitions: &[TaskBoundRelatedCognitionMatch],
) -> Result<TaskBoundCognitionChannelCounts, XingshiFormalError> {
    let count = |channel| {
        u32::try_from(
            cognitions
                .iter()
                .filter(|value| value.channels.contains(&channel))
                .count(),
        )
        .map_err(|_| integrity_error())
    };
    Ok(TaskBoundCognitionChannelCounts {
        tag: count(TaskBoundCognitionMatchChannel::Tag)?,
        synonym: count(TaskBoundCognitionMatchChannel::Synonym)?,
        near_synonym: count(TaskBoundCognitionMatchChannel::NearSynonym)?,
        antonym_or_reverse: count(TaskBoundCognitionMatchChannel::AntonymOrReverse)?,
    })
}

fn validate_task_bound_cognition_request(
    request: &TaskBoundCognitionPrepareRequest,
) -> Result<(), XingshiFormalError> {
    validate_identifier(&request.formal_run_id)?;
    validate_identifier(&request.formal_step_id)?;
    validate_hash(&request.source_manifest_sha256)?;
    validate_text(
        &request.candidate_statement,
        false,
        MAX_TASK_BOUND_CANDIDATE_BYTES,
    )?;
    if request.schema_version != 1
        || request.formal_step_id != "03-daily-cognition-and-temporary-knowledge"
        || request.candidate_statement.trim().is_empty()
        || request.synonym_terms.is_empty()
        || request.synonym_terms.len() > MAX_TASK_BOUND_QUERY_TERMS
        || request.near_synonym_terms.is_empty()
        || request.near_synonym_terms.len() > MAX_TASK_BOUND_QUERY_TERMS
        || request.antonym_or_reverse_terms.is_empty()
        || request.antonym_or_reverse_terms.len() > MAX_TASK_BOUND_QUERY_TERMS
        || request.tags.is_empty()
        || request.tags.len() > MAX_TASK_BOUND_QUERY_TERMS
        || request.source_refs.len() > 128
    {
        return invalid();
    }
    validate_task_bound_terms(&request.synonym_terms)?;
    validate_task_bound_terms(&request.near_synonym_terms)?;
    validate_task_bound_terms(&request.antonym_or_reverse_terms)?;
    validate_task_bound_terms(&request.tags)?;
    let mut source_refs = BTreeSet::new();
    for source_ref in &request.source_refs {
        validate_text(source_ref, false, 2_048)?;
        if source_ref.trim() != source_ref || !source_refs.insert(source_ref) {
            return invalid();
        }
    }
    Ok(())
}

fn validate_task_bound_terms(values: &[String]) -> Result<(), XingshiFormalError> {
    let mut seen = BTreeSet::new();
    for value in values {
        validate_text(value, false, MAX_TASK_BOUND_QUERY_TERM_BYTES)?;
        if value.trim() != value || !seen.insert(value.to_lowercase()) {
            return invalid();
        }
    }
    Ok(())
}

fn storage(_: postgres::Error) -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable)
}

fn database(error: postgres::Error) -> XingshiFormalError {
    if error.code() == Some(&postgres::error::SqlState::UNIQUE_VIOLATION)
        || error.code() == Some(&postgres::error::SqlState::FOREIGN_KEY_VIOLATION)
        || error.code() == Some(&postgres::error::SqlState::CHECK_VIOLATION)
    {
        XingshiFormalError::new(XingshiFormalErrorKind::Conflict)
    } else {
        storage(error)
    }
}

fn invalid<T>() -> Result<T, XingshiFormalError> {
    Err(XingshiFormalError::new(
        XingshiFormalErrorKind::InvalidRequest,
    ))
}

fn integrity_error() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
}

fn not_found_error() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::NotFound)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct FixedSemanticSearch {
        hit_count: usize,
        requested_max_hits: Mutex<Vec<u32>>,
    }

    impl FixedSemanticSearch {
        fn new(hit_count: usize) -> Self {
            Self {
                hit_count,
                requested_max_hits: Mutex::new(Vec::new()),
            }
        }
    }

    impl CognitionSemanticSearch for FixedSemanticSearch {
        fn search(
            &self,
            request: &CognitionSemanticSearchRequest,
        ) -> Result<Vec<CognitionSemanticHit>, CognitionSemanticSearchError> {
            self.requested_max_hits
                .lock()
                .expect("request capture")
                .push(request.max_hits);
            Ok((0..self.hit_count)
                .map(|index| CognitionSemanticHit {
                    cognition_id: format!("cognition-{index:05}"),
                    score_micros: 500_000,
                })
                .collect())
        }
    }

    #[derive(Default)]
    struct RecordingSemanticSearch {
        requests: Mutex<Vec<CognitionSemanticSearchRequest>>,
    }

    impl CognitionSemanticSearch for RecordingSemanticSearch {
        fn search(
            &self,
            request: &CognitionSemanticSearchRequest,
        ) -> Result<Vec<CognitionSemanticHit>, CognitionSemanticSearchError> {
            self.requests
                .lock()
                .expect("request capture")
                .push(request.clone());
            Ok(Vec::new())
        }
    }

    fn task_bound_request() -> TaskBoundCognitionPrepareRequest {
        TaskBoundCognitionPrepareRequest {
            schema_version: 1,
            formal_run_id: "run-1".to_owned(),
            formal_step_id: "03-daily-cognition-and-temporary-knowledge".to_owned(),
            source_manifest_sha256: "a".repeat(64),
            candidate_statement: "Candidate statement".to_owned(),
            synonym_terms: vec!["same meaning".to_owned()],
            near_synonym_terms: vec!["near meaning".to_owned()],
            antonym_or_reverse_terms: vec!["opposite meaning".to_owned()],
            tags: vec!["tag".to_owned()],
            source_refs: vec!["memory-a".to_owned()],
        }
    }

    fn task_bound_result(content: String) -> TaskBoundCognitionPrepareResult {
        let mut channels = BTreeSet::new();
        channels.insert(TaskBoundCognitionMatchChannel::Tag);
        TaskBoundCognitionPrepareResult {
            schema_version: 1,
            candidate_digest_sha256: "a".repeat(64),
            formal_run_id: "run-1".to_owned(),
            formal_step_id: "03-daily-cognition-and-temporary-knowledge".to_owned(),
            source_manifest_sha256: "b".repeat(64),
            source_refs: vec!["memory-a".to_owned()],
            workspace_cognition_epoch: 0,
            candidate: TaskBoundCognitionCandidate {
                candidate_statement: "candidate".to_owned(),
                synonym_terms: vec!["same".to_owned()],
                near_synonym_terms: vec!["near".to_owned()],
                antonym_or_reverse_terms: vec!["opposite".to_owned()],
                tags: vec!["tag".to_owned()],
            },
            candidate_cognition_count: 1,
            channel_counts: TaskBoundCognitionChannelCounts {
                tag: 1,
                ..TaskBoundCognitionChannelCounts::default()
            },
            related_input_utf8_byte_budget: TASK_BOUND_COGNITION_RESULT_UTF8_BUDGET as u32,
            retained_cognitions_utf8_bytes: 0,
            related_input_complete: true,
            coverage_rule: RelatedInputCoverageRule::CompleteSortedPagesV1,
            cognitions: vec![TaskBoundRelatedCognitionMatch {
                cognition: RelatedCognitionSnapshot {
                    cognition_id: "cognition-1".to_owned(),
                    content,
                    notes: String::new(),
                    score: 50,
                    tags: vec!["tag".to_owned()],
                    revision: 1,
                },
                channels,
                synonym_score_micros: None,
                near_synonym_score_micros: None,
                antonym_or_reverse_score_micros: None,
            }],
            result_sha256: "c".repeat(64),
        }
    }

    #[test]
    fn task_bound_candidate_requires_four_nonempty_structural_lanes() {
        let request = task_bound_request();
        validate_task_bound_cognition_request(&request).expect("valid task-bound candidate");
        for clear in [
            |value: &mut TaskBoundCognitionPrepareRequest| value.synonym_terms.clear(),
            |value: &mut TaskBoundCognitionPrepareRequest| value.near_synonym_terms.clear(),
            |value: &mut TaskBoundCognitionPrepareRequest| value.antonym_or_reverse_terms.clear(),
            |value: &mut TaskBoundCognitionPrepareRequest| value.tags.clear(),
        ] {
            let mut invalid = request.clone();
            clear(&mut invalid);
            assert!(validate_task_bound_cognition_request(&invalid).is_err());
        }
    }

    #[test]
    fn task_bound_candidate_sources_are_optional_but_supplied_refs_remain_validated() {
        let mut wire = serde_json::to_value(task_bound_request()).unwrap();
        wire.as_object_mut().unwrap().remove("source_refs");
        let mut request: TaskBoundCognitionPrepareRequest = serde_json::from_value(wire).unwrap();
        assert!(request.source_refs.is_empty());
        validate_task_bound_cognition_request(&request).expect("candidate without sources");
        request.source_refs = vec!["memory-a".to_owned(), "memory-a".to_owned()];
        assert!(validate_task_bound_cognition_request(&request).is_err());
        request.source_refs = vec![" ".to_owned()];
        assert!(validate_task_bound_cognition_request(&request).is_err());
    }

    #[test]
    fn task_bound_routes_require_tags_and_deduplicate_each_lane_case_insensitively() {
        let request = task_bound_request();
        let mut without_tags = serde_json::to_value(&request).expect("request json");
        without_tags
            .as_object_mut()
            .expect("request object")
            .remove("tags");
        assert!(serde_json::from_value::<TaskBoundCognitionPrepareRequest>(without_tags).is_err());

        let mut synonym = request.clone();
        synonym.synonym_terms.push("SAME MEANING".to_owned());
        assert!(validate_task_bound_cognition_request(&synonym).is_err());

        let mut near_synonym = request.clone();
        near_synonym
            .near_synonym_terms
            .push("NEAR MEANING".to_owned());
        assert!(validate_task_bound_cognition_request(&near_synonym).is_err());

        let mut antonym_or_reverse = request.clone();
        antonym_or_reverse
            .antonym_or_reverse_terms
            .push("OPPOSITE MEANING".to_owned());
        assert!(validate_task_bound_cognition_request(&antonym_or_reverse).is_err());

        let mut tags = request;
        tags.tags.push("TAG".to_owned());
        assert!(validate_task_bound_cognition_request(&tags).is_err());
    }

    #[test]
    fn task_bound_semantic_lanes_deduplicate_ids_without_losing_channels() {
        let mut evidence = BTreeMap::new();
        insert_task_bound_semantic_hits(
            &mut evidence,
            vec![CognitionSemanticHit {
                cognition_id: "cognition-1".to_owned(),
                score_micros: 900_000,
            }],
            TaskBoundCognitionMatchChannel::Synonym,
        )
        .expect("synonym lane");
        insert_task_bound_semantic_hits(
            &mut evidence,
            vec![CognitionSemanticHit {
                cognition_id: "cognition-1".to_owned(),
                score_micros: 700_000,
            }],
            TaskBoundCognitionMatchChannel::NearSynonym,
        )
        .expect("near-synonym lane");
        insert_task_bound_semantic_hits(
            &mut evidence,
            vec![CognitionSemanticHit {
                cognition_id: "cognition-1".to_owned(),
                score_micros: 600_000,
            }],
            TaskBoundCognitionMatchChannel::AntonymOrReverse,
        )
        .expect("reverse lane");
        assert_eq!(evidence.len(), 1);
        let merged = evidence.get("cognition-1").expect("merged evidence");
        assert_eq!(merged.synonym_score_micros, Some(900_000));
        assert_eq!(merged.near_synonym_score_micros, Some(700_000));
        assert_eq!(merged.antonym_or_reverse_score_micros, Some(600_000));
    }

    #[test]
    fn task_bound_candidate_runs_three_separate_semantic_queries() {
        let search = RecordingSemanticSearch::default();
        search_task_bound_semantic_channels(&search, "workspace-1", &task_bound_request())
            .expect("three semantic lanes");
        let requests = search.requests.lock().expect("request capture");
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].terms, vec!["same meaning"]);
        assert_eq!(requests[0].direction, CognitionSemanticDirection::Semantic);
        assert_eq!(requests[1].terms, vec!["near meaning"]);
        assert_eq!(requests[1].direction, CognitionSemanticDirection::Semantic);
        assert_eq!(requests[2].terms, vec!["opposite meaning"]);
        assert_eq!(
            requests[2].direction,
            CognitionSemanticDirection::ReverseSemantic
        );
    }

    #[test]
    fn task_bound_tag_route_is_independent_case_insensitive_and_bounded() {
        assert!(TAG_CANDIDATE_QUERY.contains("lower(stored.value)"));
        assert!(TAG_CANDIDATE_QUERY.contains("lower(requested.value)"));
        assert!(TAG_CANDIDATE_QUERY.contains("LIMIT $3"));
    }

    #[test]
    fn task_bound_binding_is_checked_before_retrieval_and_rechecked_afterward() {
        let source = include_str!("cognition_query.rs");
        let body = source
            .split_once("pub fn prepare_task_bound_cognition_workspace")
            .expect("task-bound prepare method")
            .1
            .split_once("fn client")
            .expect("next service method")
            .0;
        let first_binding = body
            .find("validate_task_bound_formal_binding")
            .expect("initial binding validation");
        let retrieval = body
            .find("search_task_bound_semantic_channels")
            .expect("semantic retrieval");
        let second_binding = body
            .rfind("validate_task_bound_formal_binding")
            .expect("post-retrieval binding validation");
        assert!(first_binding < retrieval);
        assert!(retrieval < second_binding);
    }

    #[test]
    fn task_bound_result_budget_rejects_one_byte_over_without_truncation() {
        let empty = task_bound_result(String::new());
        let base_bytes = canonical_json_bytes(&empty)
            .expect("canonical result")
            .len();
        assert!(base_bytes < TASK_BOUND_COGNITION_RESULT_UTF8_BUDGET);

        let exact_content_bytes = TASK_BOUND_COGNITION_RESULT_UTF8_BUDGET - base_bytes;
        let exact = task_bound_result("x".repeat(exact_content_bytes));
        assert_eq!(
            canonical_json_bytes(&exact).expect("exact result").len(),
            TASK_BOUND_COGNITION_RESULT_UTF8_BUDGET
        );
        ensure_task_bound_result_budget(&exact).expect("exact budget is complete");

        let over = task_bound_result("x".repeat(exact_content_bytes + 1));
        assert_eq!(
            canonical_json_bytes(&over).expect("over result").len(),
            TASK_BOUND_COGNITION_RESULT_UTF8_BUDGET + 1
        );
        let error = ensure_task_bound_result_budget(&over).expect_err("one byte over is rejected");
        assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidRequest);
        assert_eq!(error.diagnostic_code(), TASK_BOUND_COGNITION_TOO_BROAD_CODE);
        assert_eq!(
            over.cognitions[0].cognition.content.len(),
            exact_content_bytes + 1,
            "the complete result is rejected rather than truncated"
        );
    }

    #[test]
    fn semantic_search_uses_overflow_sentinel_and_fails_closed() {
        let bounded = FixedSemanticSearch::new(1);
        let hits = search_semantic(
            &bounded,
            "workspace-1",
            &["synonym".to_owned()],
            CognitionSemanticDirection::Semantic,
        )
        .expect("bounded semantic result");
        assert_eq!(hits.len(), 1);
        assert_eq!(
            *bounded.requested_max_hits.lock().expect("bounded capture"),
            vec![(MAX_RELATED_COGNITIONS + 1) as u32]
        );

        let overflowing = FixedSemanticSearch::new(MAX_RELATED_COGNITIONS + 1);
        assert_eq!(
            search_semantic(
                &overflowing,
                "workspace-1",
                &["reverse".to_owned()],
                CognitionSemanticDirection::ReverseSemantic,
            )
            .expect_err("overflowing semantic result")
            .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );
        assert_eq!(
            *overflowing
                .requested_max_hits
                .lock()
                .expect("overflow capture"),
            vec![(MAX_RELATED_COGNITIONS + 1) as u32]
        );
    }
}
