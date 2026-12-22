use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use chrono_tz::Tz;
use postgres::{Client, IsolationLevel, Row, Transaction, fallible_iterator::FallibleIterator};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yichen_contracts::{JobCancellation, JobRecord, JobState, JobStep, JobStepState};
use yichen_jobs::{StoppedJobCancellationDisposition, cancel_job_record_after_worker_stop};

use crate::canonical::{canonical_json_bytes, canonical_sha256, sha256_bytes, sha256_parts};
use crate::model::{
    BarrierReceipt, BarrierStatus, ClaimPeriodDisposition, ClaimPeriodRequest, ClaimPeriodResult,
    FinishStepRequest, FormalBarrierKind, FormalPeriodHeadRecord, FormalPeriodHeadResult,
    FormalRunReceipt, FormalRunRecord, FormalRunStatus, FormalRunSupersessionKind,
    FormalRuntimeHealth, FormalSettingsRecord, FormalStepKind, FormalStepRecord, FormalStepStatus,
    FormalTaskKind, RecordBarrierRequest, StartStepRequest, UpsertFormalSettingsRequest, to_i32,
    to_i64, to_u32, to_u64, validate_formal_period_key, validate_identifier, validate_text,
};
use crate::organizer::{
    FormalMemoryPathZone, settle_offline_repair_organizer_plans, validate_memory_id_or_alias,
};
use crate::proposals::{
    ChannelIdentityPatchOperation, ChannelIdentitySelector, CognitionOperationKind, JournalKind,
    JournalProposal, OrganizationMembershipOperation, PersonRelationshipEdgePatchProposal,
    PersonRelationshipPatchOperation, ProposalEnvelope, ProposalMode, RelationshipProposal,
    TemporaryKnowledgeOperation, ValidatedCommitBatch,
};
use crate::source::{
    BindFormalSourceRequest, FormalMemorySourceRecord, FormalSourceBindingReceipt,
    XingshiTargetJournalBinding, current_formal_memory_source_record_from_row,
    expected_target_journal,
};

// One read-side rule for model recall and daily source selection. Keep unrelated
// system notifications and mixed-content records visible; storage is unchanged.
macro_rules! formal_memory_history_visible_sql {
    () => {
        "memory.history_generation = COALESCE((SELECT history.active_generation
          FROM yichen_xingshi.formal_memory_history_heads AS history
          WHERE history.workspace_id = memory.workspace_id), 0)"
    };
}
pub(crate) use formal_memory_history_visible_sql;

macro_rules! formal_memory_model_visible_sql {
    () => {
        formal_memory_model_visible_sql!(
            "memory.memory_type",
            "memory.body_parts_json",
            "memory.source_identity_json"
        )
    };
    ($memory_type:literal, $body:literal, $source:literal) => {
        concat!(
            "(", formal_memory_history_visible_sql!(), " AND NOT COALESCE((",
            $memory_type,
            " = 'internal.system_notification'
         AND jsonb_array_length(CASE WHEN jsonb_typeof(",
            $body,
            ") = 'array'
             THEN ",
            $body,
            " ELSE '[]'::jsonb END) = 1
         AND ",
            $body,
            " -> 0 ->> 'kind' = 'structured'
         AND ((",
            $source,
            " #>> '{source,source_proof,connector_id}' = 'beichen.runtime.lifecycle'
               AND ",
            $source,
            " #>> '{source,source_proof,adapter}' = 'beichen.runtime'
               AND ",
            $source,
            " #>> '{source,source_proof,protocol}' = 'runtime-lifecycle-v1'
               AND ",
            $body,
            " -> 0 ->> 'content_type' IN (
                   'beichen.runtime.lifecycle.waiting', 'beichen.runtime.lifecycle.cancelled',
                   'beichen.runtime.lifecycle.failed', 'beichen.runtime.lifecycle.timed_out',
                   'beichen.runtime.lifecycle.safe_boundary_checkpoint',
                   'beichen.runtime.lifecycle.safe_boundary_handoff'))
              OR (",
            $source,
            " #>> '{source,source_proof,connector_id}' = 'beichen.response_delivery'
                  AND ",
            $source,
            " #>> '{source,source_proof,adapter}' = 'beichen.runtime.outbox'
                  AND ",
            $source,
            " #>> '{source,source_proof,protocol}' = 'response-outbox-v1'
                  AND ",
            $body,
            " -> 0 ->> 'content_type' = 'beichen.response_delivery.dead_letter'))), false))"
        )
    };
}
pub(crate) use formal_memory_model_visible_sql;

pub(crate) fn next_content_revision_token(
    now_unix_ms: i64,
    current_updated_at_unix_ms: i64,
    current_revision: i64,
) -> Result<i64, XingshiFormalError> {
    if now_unix_ms <= 0 || current_updated_at_unix_ms <= 0 || current_revision <= 0 {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::StorageIntegrity,
        ));
    }
    Ok(now_unix_ms.max(
        current_updated_at_unix_ms
            .checked_add(1)
            .ok_or_else(integrity_error)?
            .max(
                current_revision
                    .checked_add(1)
                    .ok_or_else(integrity_error)?,
            ),
    ))
}
use crate::{XingshiFormalError, XingshiFormalErrorKind};

pub(crate) const YICHEN_NATIVE_INGRESS_DOMAIN: &str = "yichen_native";
pub(crate) const BEICHEN_NATIVE_STABLE_ENDPOINT: &str = "beichen-global";
const MAX_JAVASCRIPT_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
pub const FORMAL_TARGET_ARTIFACT_MAX_BYTES: u64 = 512 * 1024 * 1024;
const FORMAL_TABLE_FREEZE_DATASETS: [&str; 3] = [
    "daily_events",
    "social_organizations",
    "social_organization_memberships",
];

// `relationship_person_edges` is a rebuildable projection.  Never present an
// empty projection as an authoritative empty relationship list: a damaged or
// stale projection must be visible on the owning relationship record.
pub(crate) const RELATIONSHIP_PERSON_EDGES_CURRENT_SQL: &str = r#"
NOT EXISTS (
    SELECT 1
    FROM jsonb_array_elements(relationship.person_relationships_json) desired(value)
    LEFT JOIN yichen_xingshi.relationship_records target
      ON target.workspace_id = relationship.workspace_id
     AND target.person_id = desired.value ->> 'target_person_id'
    LEFT JOIN yichen_xingshi.relationship_person_edges edge
      ON edge.workspace_id = relationship.workspace_id
     AND edge.source_record_id = relationship.record_id
     AND edge.target_record_id = target.record_id
    WHERE jsonb_typeof(desired.value) <> 'object'
       OR target.record_id IS NULL
       OR edge.target_record_id IS NULL
       OR edge.relation_labels_json IS DISTINCT FROM (desired.value -> 'relation_labels')
       OR edge.source_refs_json IS DISTINCT FROM (desired.value -> 'source_refs')
)
AND NOT EXISTS (
    SELECT 1
    FROM yichen_xingshi.relationship_person_edges edge
    JOIN yichen_xingshi.relationship_records target
      ON target.workspace_id = edge.workspace_id
     AND target.record_id = edge.target_record_id
    WHERE edge.workspace_id = relationship.workspace_id
      AND edge.source_record_id = relationship.record_id
      AND NOT EXISTS (
          SELECT 1
          FROM jsonb_array_elements(relationship.person_relationships_json) desired(value)
          WHERE desired.value ->> 'target_person_id' = target.person_id
            AND (desired.value -> 'relation_labels') IS NOT DISTINCT FROM edge.relation_labels_json
            AND (desired.value -> 'source_refs') IS NOT DISTINCT FROM edge.source_refs_json
      )
)
"#;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitReceipt {
    pub commit_id: String,
    pub run_id: String,
    pub step_id: String,
    pub output_sha256: String,
    pub row_counts: BTreeMap<String, u64>,
    pub commit_sha256: String,
    pub committed_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormalRunSourceActivation {
    pub run_id: String,
    pub task_kind: FormalTaskKind,
    pub period_key: String,
    pub status: FormalRunStatus,
    pub manifest_sha256: String,
    pub m01_cutoff_seq: u64,
    pub organizer_input_cutoff_seq: u64,
    pub last_organizer_input_seq: Option<u64>,
    pub last_memory_id: Option<String>,
    pub last_memory_revision: Option<u64>,
    pub activated_at_unix_ms: u64,
}

#[derive(Clone, Debug)]
pub struct StagedProposalNode {
    pub run_id: String,
    pub source_manifest_sha256: String,
    pub parent_step_id: String,
    pub parent_output_sha256: String,
    pub batches: Vec<ValidatedCommitBatch>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormalExecutionLeaseFence {
    pub job_id: String,
    pub worker_id: String,
    pub step_id: String,
    pub step_kind: FormalStepKind,
    pub attempt: u32,
}

pub fn staged_proposal_aggregate_sha256(
    nodes: &[StagedProposalNode],
) -> Result<String, XingshiFormalError> {
    if nodes.is_empty() {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    let mut outputs = nodes
        .iter()
        .flat_map(|node| {
            let parent = (
                node.parent_step_id.clone(),
                node.parent_output_sha256.clone(),
                String::new(),
                String::new(),
            );
            std::iter::once(parent).chain(node.batches.iter().map(|batch| {
                (
                    node.parent_step_id.clone(),
                    node.parent_output_sha256.clone(),
                    batch.envelope().step_id.clone(),
                    batch.output_sha256().to_owned(),
                )
            }))
        })
        .collect::<Vec<_>>();
    outputs.sort();
    if outputs.windows(2).any(|window| window[0] == window[1]) {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    canonical_sha256(&outputs)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeReadRequest {
    pub workspace_id: String,
    pub query_text: String,
    pub actor_id: String,
    pub source_id: String,
    pub source_instance_id: String,
    pub fast_map_limit: u32,
    pub relationship_limit: u32,
    pub max_output_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeIdentityResolveRequest {
    pub workspace_id: String,
    pub ingress_domain: String,
    pub stable_endpoint: String,
    pub channel_account_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeIdentityResolution {
    pub account_key: String,
    pub record_id: String,
    pub person_id: String,
    pub permission_group_id: String,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_profile: Option<RuntimeRelationshipHit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeIdentityLookup {
    Resolved(RuntimeIdentityResolution),
    Unresolved,
    Conflict {
        candidate_person_ids: Vec<String>,
        revision: u64,
    },
}

impl RuntimeIdentityLookup {
    pub(crate) fn into_resolution(self) -> Result<Option<RuntimeIdentityResolution>, XingshiFormalError> {
        match self {
            Self::Resolved(resolution) => Ok(Some(resolution)),
            Self::Unresolved => Ok(None),
            Self::Conflict { .. } => Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeCognitionChunkRequest {
    pub workspace_id: String,
    pub cognition_id: String,
    pub revision: u64,
    pub byte_offset: u64,
    pub max_output_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeBusinessQueryRequest {
    pub workspace_id: String,
    pub dataset: String,
    pub query_text: Option<String>,
    /// Only legal for `social_organization_memberships`; it is an exact
    /// database predicate rather than a client-side post-filter so cursors
    /// remain stable for the organization graph view.
    #[serde(default)]
    pub organization_id: Option<String>,
    /// Exact current-conversation scope for the automatic formal-memory
    /// context page. It is deliberately not a semantic or actor filter.
    #[serde(default)]
    pub activity_scope: Option<String>,
    pub limit: u32,
    /// Zero-based logical row offset. Desktop clients use JavaScript safe
    /// integers; keeping the wire value as u64 avoids an unrelated 32-bit
    /// pagination ceiling while the validator enforces that shared bound.
    pub offset: u64,
    pub max_output_bytes: u32,
}

pub const BUSINESS_QUERY_MIN_OUTPUT_BYTES: u32 = 1_024;
pub const BUSINESS_QUERY_MAX_OUTPUT_BYTES: u32 = 40_960;

impl RuntimeBusinessQueryRequest {
    /// Pure shape and budget validation; workspace authorization still belongs
    /// to the authenticated caller and the original store.
    pub fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.workspace_id)?;
        validate_business_query_request(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeBusinessGetRequest {
    pub workspace_id: String,
    pub dataset: String,
    pub record_id: String,
    pub revision: u64,
    pub byte_offset: u64,
    pub max_output_bytes: u32,
}

/// Optional exact provenance filters for the model's explicit memory search.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryRecallSourcePath {
    pub ingress_domain: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_scope: Option<String>,
}

impl FormalMemoryRecallSourcePath {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        if !matches!(
            self.ingress_domain.as_str(),
            "external_channel" | "yichen_native" | "system_internal"
        ) || (self.activity_scope.is_some() && self.stable_endpoint.is_none())
            || [&self.stable_endpoint, &self.activity_scope]
                .into_iter()
                .flatten()
                .any(|value| {
                    value.is_empty()
                        || value != value.trim()
                        || value.chars().count() > 512
                        || value.chars().any(char::is_control)
                })
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormalRecallCursor {
    version: u8,
    workspace_id: String,
    dataset: String,
    query_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_path: Option<FormalMemoryRecallSourcePath>,
    high_watermark: u64,
    before_seq: u64,
}

impl FormalRecallCursor {
    fn parse(
        value: &str,
        request: &RuntimeBusinessQueryRequest,
        source_path: Option<&FormalMemoryRecallSourcePath>,
    ) -> Result<Self, XingshiFormalError> {
        let invalid = || {
            XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::InvalidRequest,
                "xingshi.formal_memory.invalid_recall_cursor",
            )
        };
        if value.len() > 32_768 {
            return Err(invalid());
        }
        let cursor: Self = serde_json::from_str(value).map_err(|_| invalid())?;
        if cursor.version != 1
            || cursor.workspace_id != request.workspace_id
            || cursor.dataset != request.dataset
            || cursor.query_text != request.query_text
            || cursor.source_path.as_ref() != source_path
            || cursor.high_watermark > i64::MAX as u64
            || cursor.before_seq == 0
            || cursor.before_seq > cursor.high_watermark
        {
            return Err(invalid());
        }
        Ok(cursor)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeCognitionAuditRequest {
    pub workspace_id: String,
    pub action: String,
    pub cognition_id: Option<String>,
    pub revision_id: Option<String>,
    pub origin_run_id: Option<String>,
    pub commit_id: Option<String>,
    pub audit_reason: String,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub byte_offset: Option<u64>,
    pub max_output_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeFastMapHit {
    pub cognition_id: String,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_hint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeRelationshipHit {
    pub record_id: String,
    pub person_id: String,
    pub objective_identity_attributes: BTreeMap<String, String>,
    pub channel_identity_index: BTreeMap<String, String>,
    #[serde(default)]
    pub channel_identities: crate::ChannelIdentities,
    pub objective_relationships: Vec<String>,
    pub subjective_relationships: Vec<String>,
    pub subjective_affinity: i16,
    pub knowledge_and_experiences: Vec<String>,
    pub long_term_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temporary_notes: Option<String>,
    pub person_relationships: Vec<Value>,
    pub permission_group_id: String,
    pub occurred_week: String,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationshipCandidateMatches {
    pub exact_account_record_id: Option<String>,
    pub records: Vec<RuntimeRelationshipHit>,
}

#[derive(Clone, Debug)]
pub struct FormalRelationshipAccountFreezeRequest {
    pub account_key: String,
    pub account_value: String,
    pub observed_names: Vec<String>,
    pub max_name_candidates: u32,
}

/// A host-only snapshot callback. Full relationship rows are consumed one at
/// a time rather than collecting a second PostgreSQL result vector.
#[derive(Debug)]
pub enum FormalRelationshipSnapshotEntry {
    CurrentRecord(RuntimeRelationshipHit),
    ExternalAccount {
        request_index: usize,
        matches: RelationshipCandidateMatches,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeReadProjection {
    pub fast_map_hits: Vec<RuntimeFastMapHit>,
    pub relationship_hits: Vec<RuntimeRelationshipHit>,
    pub output_bytes: u32,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeCognitionReadRequest {
    pub workspace_id: String,
    pub cognition_id: String,
    pub revision: u64,
    pub actor_id: String,
    pub source_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeCognitionRecord {
    pub cognition_id: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_hint: Option<String>,
    pub revision: u64,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
}

/// Repeatable-read snapshot used as the evidence source for one daily
/// self-reflection decision. Records are whole PostgreSQL formal-memory rows;
/// the desktop transport may batch them, but may not filter or truncate them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailySelfReflectionEvidenceSnapshot {
    pub schema_version: u32,
    pub workspace_id: String,
    pub run_id: String,
    pub target_revision: u64,
    pub evidence_week_start_unix_ms: u64,
    pub window_start_unix_ms: u64,
    pub window_end_exclusive_unix_ms: u64,
    pub records: Vec<FormalMemorySourceRecord>,
    pub supporting_records: Vec<DailySelfReflectionSupportingRecord>,
    pub source_fingerprint_sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DailySelfReflectionEvidenceKind {
    DailyEvent,
    WeeklyJournal,
    MonthlyJournal,
    YearlyJournal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailySelfReflectionSupportingRecord {
    pub evidence_kind: DailySelfReflectionEvidenceKind,
    pub record_ref: String,
    pub payload: Value,
}

pub struct PostgresXingshiFormalStore {
    client: Mutex<Client>,
}

pub const OFFLINE_REPAIR_FORMAL_CANCELLATION_REASON: &str = "xingshi.formal.cancel.offline_repair";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfflineRepairFormalSettlementRequest {
    pub workspace_id: String,
    pub requested_by: String,
    pub settled_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OfflineRepairCancelledFormalJob {
    pub run: FormalRunRecord,
    pub job: JobRecord,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OfflineRepairFormalSettlement {
    pub cancelled: Vec<OfflineRepairCancelledFormalJob>,
    pub cancelled_runs_without_jobs: Vec<FormalRunRecord>,
    pub cancelled_job_count: u64,
    pub cancelled_formal_run_count: u64,
    pub cancelled_organizer_run_count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostgresXingshiFormalClientHealth {
    Ready,
    Busy,
    PoisonRecovered,
    Closed,
}

impl PostgresXingshiFormalStore {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn get_settings(
        &self,
        workspace_id: &str,
    ) -> Result<Option<FormalSettingsRecord>, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        self.client_for_read()?
            .query_opt(
                "SELECT workspace_id, enabled, timezone_name, binding_profile_id,
                        revision, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.formal_settings WHERE workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(storage)?
            .as_ref()
            .map(row_to_settings)
            .transpose()
    }

    /// Verifies the owner-local connection without inventing a formal-memory
    /// or organizer business row. The write/readback occurs in a temporary
    /// table and the transaction is rolled back explicitly.
    pub fn verify_owner_connection_roundtrip(
        &self,
        workspace_id: &str,
        probe_nonce: u64,
    ) -> Result<(), XingshiFormalError> {
        validate_identifier(workspace_id)?;
        let probe_nonce = to_i64(probe_nonce)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let bound_workspace = transaction
            .query_opt(
                "SELECT workspace_id FROM yichen_xingshi.formal_settings
                 WHERE workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?
            .try_get::<_, String>("workspace_id")
            .map_err(|_| {
                XingshiFormalError::with_diagnostic_code(
                    XingshiFormalErrorKind::StorageIntegrity,
                    "xingshi.formal.owner_probe_row_decode_failed",
                )
            })?;
        if bound_workspace != workspace_id {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::StorageIntegrity,
                "xingshi.formal.owner_probe_workspace_mismatch",
            ));
        }
        transaction
            .batch_execute(
                "CREATE TEMP TABLE IF NOT EXISTS xingshi_owner_connection_probe (
                    workspace_id text NOT NULL,
                    probe_nonce bigint NOT NULL
                 ) ON COMMIT DROP",
            )
            .map_err(storage)?;
        transaction
            .execute(
                "INSERT INTO xingshi_owner_connection_probe (workspace_id, probe_nonce)
                 VALUES ($1, $2)",
                &[&workspace_id, &probe_nonce],
            )
            .map_err(storage)?;
        let observed = transaction
            .query_one(
                "SELECT workspace_id, probe_nonce
                 FROM xingshi_owner_connection_probe
                 WHERE workspace_id = $1 AND probe_nonce = $2",
                &[&workspace_id, &probe_nonce],
            )
            .map_err(storage)?;
        let observed_workspace = observed
            .try_get::<_, String>("workspace_id")
            .map_err(|_| integrity_error())?;
        let observed_nonce = observed
            .try_get::<_, i64>("probe_nonce")
            .map_err(|_| integrity_error())?;
        if observed_workspace != workspace_id || observed_nonce != probe_nonce {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::StorageIntegrity,
                "xingshi.formal.owner_probe_readback_mismatch",
            ));
        }
        transaction.rollback().map_err(storage)
    }

    pub fn upsert_settings(
        &self,
        request: UpsertFormalSettingsRequest,
    ) -> Result<FormalSettingsRecord, XingshiFormalError> {
        request.validate()?;
        let now = to_i64(request.now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let existing = transaction
            .query_opt(
                "SELECT workspace_id, enabled, timezone_name, binding_profile_id,
                        revision, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.formal_settings
                 WHERE workspace_id = $1 FOR UPDATE",
                &[&request.workspace_id],
            )
            .map_err(storage)?;
        if let Some(row) = existing {
            let current = row_to_settings(&row)?;
            if current.enabled == request.enabled
                && current.timezone_name == request.timezone_name
                && current.binding_profile_id == request.binding_profile_id
            {
                transaction.commit().map_err(storage)?;
                return Ok(current);
            }
            if request.expected_revision != Some(current.revision) {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            let expected = to_i64(current.revision)?;
            transaction
                .execute(
                    "UPDATE yichen_xingshi.formal_settings SET
                     enabled = $2, timezone_name = $3, binding_profile_id = $4,
                     revision = revision + 1, updated_at_unix_ms = $5
                     WHERE workspace_id = $1 AND revision = $6",
                    &[
                        &request.workspace_id,
                        &request.enabled,
                        &request.timezone_name,
                        &request.binding_profile_id,
                        &now,
                        &expected,
                    ],
                )
                .map_err(storage)?;
        } else {
            if request.expected_revision.is_some() {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_settings
                     (workspace_id, enabled, timezone_name, binding_profile_id,
                      revision, created_at_unix_ms, updated_at_unix_ms)
                     VALUES ($1, $2, $3, $4, 1, $5, $5)",
                    &[
                        &request.workspace_id,
                        &request.enabled,
                        &request.timezone_name,
                        &request.binding_profile_id,
                        &now,
                    ],
                )
                .map_err(database)?;
        }
        let row = transaction
            .query_one(
                "SELECT workspace_id, enabled, timezone_name, binding_profile_id,
                        revision, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.formal_settings WHERE workspace_id = $1",
                &[&request.workspace_id],
            )
            .map_err(storage)?;
        transaction.commit().map_err(storage)?;
        row_to_settings(&row)
    }

    pub fn runtime_health(
        &self,
        workspace_id: &str,
        observed_at_unix_ms: u64,
    ) -> Result<FormalRuntimeHealth, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        if observed_at_unix_ms == 0 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let mut client = self.client_for_read()?;
        reconcile_relationship_account_bindings(&mut client, workspace_id)?;
        let row = client
            .query_one(
                "SELECT
                     (SELECT revision FROM yichen_xingshi.formal_settings
                      WHERE workspace_id = $1) AS settings_revision,
                     count(*) FILTER (WHERE status = 'pending') AS pending_runs,
                     count(*) FILTER (WHERE status = 'running') AS running_runs,
                     count(*) FILTER (WHERE status = 'blocked') AS blocked_runs,
                     count(*) FILTER (WHERE status = 'failed') AS failed_runs,
                     min(updated_at_unix_ms) FILTER (
                         WHERE status IN ('pending', 'running', 'blocked', 'failed')
                     ) AS oldest_active_updated_at_unix_ms
                 FROM yichen_xingshi.formal_runs WHERE workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(storage)?;
        Ok(FormalRuntimeHealth {
            workspace_id: workspace_id.to_owned(),
            settings_revision: row
                .get::<_, Option<i64>>("settings_revision")
                .map(to_u64)
                .transpose()?,
            pending_runs: to_u64(row.get("pending_runs"))?,
            running_runs: to_u64(row.get("running_runs"))?,
            blocked_runs: to_u64(row.get("blocked_runs"))?,
            failed_runs: to_u64(row.get("failed_runs"))?,
            oldest_active_updated_at_unix_ms: row
                .get::<_, Option<i64>>("oldest_active_updated_at_unix_ms")
                .map(to_u64)
                .transpose()?,
            observed_at_unix_ms,
        })
    }

    pub fn freeze_daily_self_reflection_evidence(
        &self,
        workspace_id: &str,
        run_id: &str,
        target_revision: u64,
        evidence_week_start_unix_ms: u64,
        window_start_unix_ms: u64,
        window_end_exclusive_unix_ms: u64,
    ) -> Result<DailySelfReflectionEvidenceSnapshot, XingshiFormalError> {
        const MAX_RECORDS: usize = 100_000;
        const MAX_BUNDLE_BYTES: usize = 512 * 1024 * 1024;

        validate_identifier(workspace_id)?;
        validate_identifier(run_id)?;
        if target_revision == 0
            || evidence_week_start_unix_ms == 0
            || evidence_week_start_unix_ms >= window_end_exclusive_unix_ms
            || window_start_unix_ms == 0
            || window_end_exclusive_unix_ms <= window_start_unix_ms
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let mut client = self.client()?;
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .map_err(storage)?;
        let source_run = transaction
            .query_opt(
                "SELECT task_kind, window_end_exclusive_unix_ms
                 FROM yichen_xingshi.formal_runs
                 WHERE workspace_id = $1 AND run_id = $2",
                &[&workspace_id, &run_id],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        if source_run.get::<_, String>("task_kind")
            != FormalTaskKind::DailyCognitionAndTemporaryKnowledge.as_str()
            || to_u64(source_run.get("window_end_exclusive_unix_ms"))?
                != window_end_exclusive_unix_ms
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let limit = i64::try_from(MAX_RECORDS + 1).map_err(|_| integrity_error())?;
        let formal_memory_rows = transaction
            .query(
                concat!(
                    "SELECT memory.memory_id, memory.experienced_at_unix_ms,
                        memory.memory_channel_scope_id, memory.memory_kind,
                        memory.content, memory.context_json, memory.source_refs_json,
                        memory.importance, memory.is_core, memory.source_thread_id,
                        memory.source_run_id, memory.source_event_id,
                        memory.origin_m01_seq, memory.origin_m01_information_id,
                        memory.origin_m01_final_hash,
                        memory.origin_m01_journal_content_hash,
                        memory.final_standard_information_json, memory.revision,
                        memory.created_at_unix_ms, memory.updated_at_unix_ms,
                        memory.canonical_memory_id, memory.zone_schema_version,
                        memory.path_json, memory.memory_type,
                        memory.source_identity_json, memory.body_parts_json,
                        memory.relations_json, memory.memory_status,
                        memory.status_report_json, receipt.receipt_json,
                        input.organizer_input_json, revision.revision_json
                 FROM yichen_xingshi.formal_memory_records_logical AS memory
                 JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark
                   ON watermark.workspace_id = memory.workspace_id
                  AND memory.origin_m01_seq <= watermark.highest_contiguous_origin_m01_seq
                 JOIN yichen_xingshi.formal_memory_identity_registry AS identity
                   ON identity.workspace_id = memory.workspace_id
                  AND identity.canonical_memory_id = memory.canonical_memory_id
                  AND identity.identity_kind = 'current'
                 JOIN yichen_xingshi.formal_memory_source_receipts AS receipt
                   ON receipt.workspace_id = memory.workspace_id
                  AND receipt.canonical_memory_id = memory.canonical_memory_id
                 JOIN yichen_xingshi.formal_memory_revisions AS revision
                   ON revision.workspace_id = memory.workspace_id
                  AND revision.canonical_memory_id = memory.canonical_memory_id
                  AND revision.revision = memory.revision
                 JOIN yichen_xingshi.formal_memory_organizer_inputs_logical AS input
                   ON input.workspace_id = revision.workspace_id
                  AND input.canonical_memory_id = revision.canonical_memory_id
                  AND input.input_revision = revision.organizer_input_revision
                 WHERE memory.workspace_id = $1
                   AND memory.experienced_at_unix_ms >= $2
                   AND memory.experienced_at_unix_ms < $3
                   AND memory.zone_schema_version = 1
                   AND ",
                    formal_memory_model_visible_sql!(),
                    "
                 ORDER BY memory.experienced_at_unix_ms,
                          memory.canonical_memory_id
                 LIMIT $4"
                ),
                &[
                    &workspace_id,
                    &to_i64(window_start_unix_ms)?,
                    &to_i64(window_end_exclusive_unix_ms)?,
                    &limit,
                ],
            )
            .map_err(storage)?;
        if formal_memory_rows.len() > MAX_RECORDS {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let mut records = Vec::with_capacity(formal_memory_rows.len());
        let mut total_bytes = 0_usize;
        for row in &formal_memory_rows {
            let record = reflection_memory_record_from_row(row)?;
            total_bytes = total_bytes
                .checked_add(
                    serde_json::to_vec(&record)
                        .map_err(|_| integrity_error())?
                        .len(),
                )
                .ok_or_else(integrity_error)?;
            if total_bytes > MAX_BUNDLE_BYTES {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            records.push(record);
        }

        let daily_event_rows = transaction
            .query(
                "SELECT event.record_id, event.summary, event.notes, event.score,
                        event.occurred_week, event.source_refs_json,
                        event.origin_run_id, event.origin_step_id,
                        event.origin_item_index, event.revision,
                        event.created_at_unix_ms, event.updated_at_unix_ms,
                        origin.window_start_unix_ms,
                        origin.window_end_exclusive_unix_ms
                 FROM yichen_xingshi.event_records AS event
                 JOIN yichen_xingshi.formal_runs AS origin
                   ON origin.workspace_id = event.workspace_id
                  AND origin.run_id = event.origin_run_id
                 WHERE event.workspace_id = $1
                   AND origin.task_kind = 'daily_event'
                   AND origin.status IN ('completed', 'completed_noop')
                   AND origin.window_start_unix_ms >= $2
                   AND origin.window_start_unix_ms < $3
                 ORDER BY origin.window_start_unix_ms, event.record_id
                 LIMIT $4",
                &[
                    &workspace_id,
                    &to_i64(evidence_week_start_unix_ms)?,
                    &to_i64(window_end_exclusive_unix_ms)?,
                    &limit,
                ],
            )
            .map_err(storage)?;
        if formal_memory_rows
            .len()
            .saturating_add(daily_event_rows.len())
            > MAX_RECORDS
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }

        let mut supporting_records = Vec::with_capacity(daily_event_rows.len() + 3);
        for row in daily_event_rows {
            let record_id = row.get::<_, String>("record_id");
            let revision = to_u64(row.get("revision"))?;
            supporting_records.push(DailySelfReflectionSupportingRecord {
                evidence_kind: DailySelfReflectionEvidenceKind::DailyEvent,
                record_ref: format!("daily-event:{record_id}:r{revision}"),
                payload: json!({
                    "record_id": record_id,
                    "summary": row.get::<_, String>("summary"),
                    "notes": row.get::<_, Option<String>>("notes"),
                    "score": row.get::<_, Option<i16>>("score"),
                    "occurred_week": row.get::<_, String>("occurred_week"),
                    "source_refs": row.get::<_, Value>("source_refs_json"),
                    "origin_run_id": row.get::<_, Option<String>>("origin_run_id"),
                    "origin_step_id": row.get::<_, Option<String>>("origin_step_id"),
                    "origin_item_index": row.get::<_, Option<i32>>("origin_item_index"),
                    "revision": revision,
                    "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
                    "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                    "window_start_unix_ms": to_u64(row.get("window_start_unix_ms"))?,
                    "window_end_exclusive_unix_ms":
                        to_u64(row.get("window_end_exclusive_unix_ms"))?,
                }),
            });
        }
        for kind in [
            DailySelfReflectionEvidenceKind::WeeklyJournal,
            DailySelfReflectionEvidenceKind::MonthlyJournal,
            DailySelfReflectionEvidenceKind::YearlyJournal,
        ] {
            if let Some(record) = latest_reflection_journal_record(
                &mut transaction,
                workspace_id,
                window_end_exclusive_unix_ms,
                kind,
            )? {
                supporting_records.push(record);
            }
        }
        if records.len().saturating_add(supporting_records.len()) > MAX_RECORDS {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        for record in &supporting_records {
            total_bytes = total_bytes
                .checked_add(
                    serde_json::to_vec(record)
                        .map_err(|_| integrity_error())?
                        .len(),
                )
                .ok_or_else(integrity_error)?;
            if total_bytes > MAX_BUNDLE_BYTES {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
        }
        let source_fingerprint_sha256 = canonical_sha256(&json!({
            "schema_version": 2,
            "workspace_id": workspace_id,
            "run_id": run_id,
            "target_revision": target_revision,
            "evidence_week_start_unix_ms": evidence_week_start_unix_ms,
            "window_start_unix_ms": window_start_unix_ms,
            "window_end_exclusive_unix_ms": window_end_exclusive_unix_ms,
            "records": records,
            "supporting_records": supporting_records,
        }))?;
        transaction.commit().map_err(storage)?;
        Ok(DailySelfReflectionEvidenceSnapshot {
            schema_version: 2,
            workspace_id: workspace_id.to_owned(),
            run_id: run_id.to_owned(),
            target_revision,
            evidence_week_start_unix_ms,
            window_start_unix_ms,
            window_end_exclusive_unix_ms,
            records,
            supporting_records,
            source_fingerprint_sha256,
        })
    }

    pub fn claim_period(
        &self,
        mut request: ClaimPeriodRequest,
    ) -> Result<ClaimPeriodResult, XingshiFormalError> {
        request.source_selection = request
            .source_selection
            .as_ref()
            .map(|selection| {
                selection.normalized(
                    request.task_kind,
                    &request.timezone_name,
                    request.window_start_unix_ms,
                    request.window_end_exclusive_unix_ms,
                )
            })
            .transpose()?
            .flatten();
        request.validate()?;
        let source_selection = request
            .source_selection
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| integrity_error())?;
        let route = serde_json::to_string(&request.route)
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
        let start = to_i64(request.window_start_unix_ms)?;
        let end = to_i64(request.window_end_exclusive_unix_ms)?;
        let binding_version = to_i32(request.binding_version)?;
        let output_contract_version = to_i32(request.output_contract_version)?;
        let now = to_i64(request.now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        crate::organizer::organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        crate::migration_memory::assert_migration_memory_entrypoint(&mut transaction, &request.workspace_id)?;
        let settings = transaction
            .query_opt(
                "SELECT timezone_name, binding_profile_id
                 FROM yichen_xingshi.formal_settings WHERE workspace_id = $1 FOR SHARE",
                &[&request.workspace_id],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition))?;
        if settings.get::<_, String>("timezone_name") != request.timezone_name
            || settings.get::<_, String>("binding_profile_id")
                != crate::XINGSHI_FORMAL_BINDING_PROFILE_ID
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        if request.supersession_kind.is_none() && is_period_journal(request.task_kind) {
            if let Some(completed) = completed_journal_claim_owner(&mut transaction, &request)? {
                if request.trigger_kind == "manual" {
                    return Err(XingshiFormalError::with_diagnostic_code(
                        XingshiFormalErrorKind::InvalidTransition, "xingshi.manual.period_completed"));
                }
                transaction.commit().map_err(storage)?;
                return Ok(ClaimPeriodResult { disposition: ClaimPeriodDisposition::Existing,
                    run: completed, superseded_run_ids: Vec::new() });
            }
            if request.task_kind == FormalTaskKind::YearlyJournal {
                if let Some(owner) = existing_yearly_claim_owner(&mut transaction, &request)? {
                    if owner.timezone_name != request.timezone_name
                        || owner.window_start_unix_ms != request.window_start_unix_ms
                        || owner.window_end_exclusive_unix_ms != request.window_end_exclusive_unix_ms
                    {
                        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                    }
                    // Preserve an existing legacy owner's raw identity and frozen input.
                    // Failed/cancelled attempts then use the original generation policy.
                    request.period_key = owner.period_key;
                }
            }
        }
        let period_lock_key = format!(
            "xingshi-formal-period:{}:{}:{}",
            request.workspace_id,
            request.task_kind.as_str(),
            request.period_key
        );
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
                &[&period_lock_key],
            )
            .map_err(storage)?;
        let mut head = transaction
            .query_opt(
                "SELECT head_run_id
                 FROM yichen_xingshi.formal_period_heads
                 WHERE workspace_id = $1 AND task_kind = $2 AND period_key = $3
                 FOR UPDATE",
                &[
                    &request.workspace_id,
                    &request.task_kind.as_str(),
                    &request.period_key,
                ],
            )
            .map_err(storage)?
            .map(|row| row.get::<_, String>("head_run_id"))
            .map(|run_id| lock_run_record(&mut transaction, &run_id))
            .transpose()?;

        if head.is_none() {
            let restored_head = transaction
                .query_opt(
                    &format!(
                        "{RUN_SELECT}
                         WHERE workspace_id = $1 AND task_kind = $2 AND period_key = $3
                         ORDER BY generation DESC
                         LIMIT 1
                         FOR UPDATE"
                    ),
                    &[
                        &request.workspace_id,
                        &request.task_kind.as_str(),
                        &request.period_key,
                    ],
                )
                .map_err(storage)?
                .map(|row| row_to_run(&row))
                .transpose()?;
            if let Some(restored_head) = restored_head {
                transaction
                    .execute(
                        "INSERT INTO yichen_xingshi.formal_period_heads
                         (workspace_id, task_kind, period_key, head_run_id,
                          head_generation, revision, updated_at_unix_ms)
                         VALUES ($1, $2, $3, $4, $5, 1, $6)",
                        &[
                            &request.workspace_id,
                            &request.task_kind.as_str(),
                            &request.period_key,
                            &restored_head.run_id,
                            &to_i64(restored_head.generation)?,
                            &now,
                        ],
                    )
                    .map_err(database)?;
                head = Some(restored_head);
            }
        }

        enforce_ordinary_manual_claim_gate(&mut transaction, &request, head.as_ref())?;

        let Some(head) = head else {
            if request.supersession_kind.is_some() {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            if matches!(request.task_kind, FormalTaskKind::WeeklyJournal | FormalTaskKind::MonthlyJournal) {
                let first_memory_at = crate::first_formal_memory_at_unix_ms(&mut transaction, &request.workspace_id)?;
                if let Some(code) = crate::journal_initial_period_rejection(
                    request.task_kind, &request.period_key, first_memory_at, &request.timezone_name,
                    Some(request.now_unix_ms),
                )? {
                    return Err(XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::InvalidTransition, code));
                }
                if crate::journal_period_window_unix_ms(request.task_kind, &request.period_key, &request.timezone_name)?
                    != (request.window_start_unix_ms, request.window_end_exclusive_unix_ms)
                {
                    return Err(invalid_request_error());
                }
            }
            let generation = 1_i64;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_runs
                     (run_id, job_id, workspace_id, task_kind, period_key, generation,
                      supersedes_run_id, supersession_kind, trigger_kind, status,
                      timezone_name, window_start_unix_ms, window_end_exclusive_unix_ms,
                      graph_id, graph_hash, binding_version, prompt_bundle_hash,
                      output_contract_version, route_json, source_manifest_sha256,
                      source_fingerprint_sha256, error_code, revision,
                      created_at_unix_ms, updated_at_unix_ms, source_selection_json)
                     VALUES
                     ($1, $2, $3, $4, $5, $6, NULL, NULL, $7, 'pending', $8, $9,
                      $10, $11, $12, $13, $14, $15, ($16::text)::jsonb, NULL, $17,
                      NULL, 1, $18, $18, ($19::text)::jsonb)",
                    &[
                        &request.run_id,
                        &request.job_id,
                        &request.workspace_id,
                        &request.task_kind.as_str(),
                        &request.period_key,
                        &generation,
                        &request.trigger_kind,
                        &request.timezone_name,
                        &start,
                        &end,
                        &request.graph_id,
                        &request.graph_hash,
                        &binding_version,
                        &request.prompt_bundle_hash,
                        &output_contract_version,
                        &route,
                        &request.source_fingerprint_sha256,
                        &now,
                        &source_selection,
                    ],
                )
                .map_err(database)?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_period_heads
                     (workspace_id, task_kind, period_key, head_run_id,
                      head_generation, revision, updated_at_unix_ms)
                     VALUES ($1, $2, $3, $4, 1, 1, $5)",
                    &[
                        &request.workspace_id,
                        &request.task_kind.as_str(),
                        &request.period_key,
                        &request.run_id,
                        &now,
                    ],
                )
                .map_err(database)?;
            let row = transaction
                .query_one(
                    &format!("{RUN_SELECT} WHERE run_id = $1"),
                    &[&request.run_id],
                )
                .map_err(storage)?;
            let run = row_to_run(&row)?;
            transaction.commit().map_err(storage)?;
            return Ok(ClaimPeriodResult {
                disposition: ClaimPeriodDisposition::Claimed,
                run,
                superseded_run_ids: Vec::new(),
            });
        };

        ensure_same_period_window(&request, &head)?;
        if request.source_selection != head.source_selection
            && !matches!(
                head.status,
                FormalRunStatus::Completed
                    | FormalRunStatus::CompletedNoop
                    | FormalRunStatus::Blocked
                    | FormalRunStatus::Failed
                    | FormalRunStatus::Cancelled
            )
        {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        let requested_supersession = match request.supersession_kind {
            Some(kind) => {
                if request.supersedes_run_id.as_deref() != Some(head.run_id.as_str()) {
                    return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                }
                Some(kind)
            }
            // A manual run may intentionally inspect an open natural period.
            // Its completed head must not suppress the authoritative scheduled
            // closure after the period ends; that closure gets a fresh frozen
            // source bundle and supersedes the earlier manual view.
            None if request.trigger_kind == "scheduled"
                && head.trigger_kind == "manual"
                && !is_period_journal(request.task_kind)
                && matches!(
                    head.status,
                    FormalRunStatus::Completed | FormalRunStatus::CompletedNoop
                ) =>
            {
                Some(FormalRunSupersessionKind::ManualRerun)
            }
            None if request.trigger_kind == "manual"
                && matches!(
                    head.status,
                    FormalRunStatus::Completed | FormalRunStatus::CompletedNoop
                ) =>
            {
                Some(FormalRunSupersessionKind::ManualRerun)
            }
            None if request.trigger_kind == "manual"
                && head.status == FormalRunStatus::Cancelled =>
            {
                Some(FormalRunSupersessionKind::CancelledRerun)
            }
            None if request.trigger_kind == "manual"
                && matches!(
                    head.status,
                    FormalRunStatus::Blocked | FormalRunStatus::Failed
                ) =>
            {
                Some(FormalRunSupersessionKind::ManualRerun)
            }
            None if matches!(
                head.status,
                FormalRunStatus::Completed
                    | FormalRunStatus::CompletedNoop
                    | FormalRunStatus::Blocked
                    | FormalRunStatus::Failed
            ) && request.source_fingerprint_sha256.is_some()
                && request.source_fingerprint_sha256 != head.source_fingerprint_sha256 =>
            {
                Some(FormalRunSupersessionKind::LateAmendment)
            }
            None => None,
        };
        let Some(supersession_kind) = requested_supersession else {
            transaction.commit().map_err(storage)?;
            return Ok(ClaimPeriodResult {
                disposition: ClaimPeriodDisposition::Existing,
                run: head,
                superseded_run_ids: Vec::new(),
            });
        };
        match supersession_kind {
            FormalRunSupersessionKind::CancelledRerun
                if head.status != FormalRunStatus::Cancelled =>
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            FormalRunSupersessionKind::LateAmendment
                if !matches!(
                    head.status,
                    FormalRunStatus::Completed
                        | FormalRunStatus::CompletedNoop
                        | FormalRunStatus::Blocked
                        | FormalRunStatus::Failed
                ) =>
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            FormalRunSupersessionKind::ManualRerun
                if !matches!(
                    head.status,
                    FormalRunStatus::Completed
                        | FormalRunStatus::CompletedNoop
                        | FormalRunStatus::Blocked
                        | FormalRunStatus::Failed
                ) =>
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            _ => {}
        }
        if supersession_kind == FormalRunSupersessionKind::LateAmendment
            && request.source_fingerprint_sha256 == head.source_fingerprint_sha256
        {
            transaction.commit().map_err(storage)?;
            return Ok(ClaimPeriodResult {
                disposition: ClaimPeriodDisposition::Existing,
                run: head,
                superseded_run_ids: Vec::new(),
            });
        }

        let existing_descendant = match supersession_kind {
            FormalRunSupersessionKind::LateAmendment => transaction
                .query_opt(
                    &format!(
                        "{RUN_SELECT} WHERE supersedes_run_id = $1
                         AND supersession_kind = $2
                         AND source_fingerprint_sha256 = $3
                         AND status <> 'cancelled'
                         ORDER BY generation DESC LIMIT 1 FOR UPDATE"
                    ),
                    &[
                        &head.run_id,
                        &supersession_kind.as_str(),
                        &request.source_fingerprint_sha256,
                    ],
                )
                .map_err(storage)?,
            FormalRunSupersessionKind::ManualRerun => transaction
                .query_opt(
                    &format!(
                        "{RUN_SELECT} WHERE supersedes_run_id = $1
                         AND supersession_kind = $2
                         AND status <> 'cancelled'
                         ORDER BY generation DESC LIMIT 1 FOR UPDATE"
                    ),
                    &[&head.run_id, &supersession_kind.as_str()],
                )
                .map_err(storage)?,
            FormalRunSupersessionKind::CancelledRerun => transaction
                .query_opt(
                    &format!(
                        "{RUN_SELECT} WHERE supersedes_run_id = $1
                         AND supersession_kind = $2
                         AND status <> 'cancelled'
                         ORDER BY generation DESC LIMIT 1 FOR UPDATE"
                    ),
                    &[&head.run_id, &supersession_kind.as_str()],
                )
                .map_err(storage)?,
        };
        if let Some(row) = existing_descendant {
            let run = row_to_run(&row)?;
            if !matches!(
                run.status,
                FormalRunStatus::Blocked | FormalRunStatus::Failed
            ) {
                if run.source_selection != request.source_selection {
                    return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                }
                transaction.commit().map_err(storage)?;
                return Ok(ClaimPeriodResult {
                    disposition: ClaimPeriodDisposition::Existing,
                    run,
                    superseded_run_ids: Vec::new(),
                });
            }
        }

        let stale_rows = transaction
            .query(
                "SELECT run_id
                 FROM yichen_xingshi.formal_runs
                 WHERE workspace_id = $1 AND task_kind = $2 AND period_key = $3
                   AND generation > $4
                   AND status NOT IN ('completed', 'completed_noop', 'cancelled')
                 ORDER BY generation, run_id
                 FOR UPDATE",
                &[
                    &request.workspace_id,
                    &request.task_kind.as_str(),
                    &request.period_key,
                    &to_i64(head.generation)?,
                ],
            )
            .map_err(storage)?;
        let superseded_run_ids = stale_rows
            .iter()
            .map(|row| row.get::<_, String>("run_id"))
            .collect::<Vec<_>>();
        for stale_run_id in &superseded_run_ids {
            transaction
                .execute(
                    "UPDATE yichen_xingshi.formal_steps SET
                     status = 'cancelled',
                     error_code = COALESCE(error_code, 'superseded_by_new_generation'),
                     finished_at_unix_ms = COALESCE(finished_at_unix_ms, $2)
                     WHERE run_id = $1
                       AND status NOT IN ('completed', 'completed_noop', 'cancelled')",
                    &[stale_run_id, &now],
                )
                .map_err(storage)?;
            transaction
                .execute(
                    "UPDATE yichen_xingshi.formal_runs SET
                     status = 'cancelled',
                     error_code = COALESCE(error_code, 'superseded_by_new_generation'),
                     revision = revision + 1, updated_at_unix_ms = $2
                     WHERE run_id = $1
                       AND status NOT IN ('completed', 'completed_noop', 'cancelled')",
                    &[stale_run_id, &now],
                )
                .map_err(storage)?;
            // A cancelled descendant can no longer win the period-head fence,
            // so retaining its staged payload would only leave an unreachable
            // business mutation behind. Do not perform this cleanup for the
            // current head: a failed head remains manually replayable.
            discard_staged_formal_commit_payloads(&mut transaction, stale_run_id)?;
        }
        let generation = transaction
            .query_one(
                "SELECT COALESCE(MAX(generation), 0) + 1
                 FROM yichen_xingshi.formal_runs
                 WHERE workspace_id = $1 AND task_kind = $2 AND period_key = $3",
                &[
                    &request.workspace_id,
                    &request.task_kind.as_str(),
                    &request.period_key,
                ],
            )
            .map_err(storage)?
            .get::<_, i64>(0);
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.formal_runs
                 (run_id, job_id, workspace_id, task_kind, period_key, generation,
                  supersedes_run_id, supersession_kind, trigger_kind, status,
                  timezone_name, window_start_unix_ms, window_end_exclusive_unix_ms,
                  graph_id, graph_hash, binding_version, prompt_bundle_hash,
                  output_contract_version, route_json, source_manifest_sha256,
                  source_fingerprint_sha256, error_code, revision,
                  created_at_unix_ms, updated_at_unix_ms, source_selection_json)
                 VALUES
                 ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'pending', $10, $11,
                  $12, $13, $14, $15, $16, $17, ($18::text)::jsonb, NULL, $19,
                  NULL, 1, $20, $20, ($21::text)::jsonb)",
                &[
                    &request.run_id,
                    &request.job_id,
                    &request.workspace_id,
                    &request.task_kind.as_str(),
                    &request.period_key,
                    &generation,
                    &head.run_id,
                    &supersession_kind.as_str(),
                    &request.trigger_kind,
                    &request.timezone_name,
                    &start,
                    &end,
                    &request.graph_id,
                    &request.graph_hash,
                    &binding_version,
                    &request.prompt_bundle_hash,
                    &output_contract_version,
                    &route,
                    &request.source_fingerprint_sha256,
                    &now,
                    &source_selection,
                ],
            )
            .map_err(database)?;
        let row = transaction
            .query_one(
                &format!("{RUN_SELECT} WHERE run_id = $1"),
                &[&request.run_id],
            )
            .map_err(storage)?;
        let run = row_to_run(&row)?;
        transaction.commit().map_err(storage)?;
        Ok(ClaimPeriodResult {
            disposition: ClaimPeriodDisposition::Claimed,
            run,
            superseded_run_ids,
        })
    }

    pub fn get_run(&self, run_id: &str) -> Result<Option<FormalRunRecord>, XingshiFormalError> {
        validate_identifier(run_id)?;
        self.client_for_read()?
            .query_opt(&format!("{RUN_SELECT} WHERE run_id = $1"), &[&run_id])
            .map_err(storage)?
            .as_ref()
            .map(row_to_run)
            .transpose()
    }

    /// Read the immutable contribution receipts for one already-scoped run.
    ///
    /// This projection deliberately exposes only identifiers, hashes, row
    /// counts and commit time. It never returns staged payloads or business
    /// row content; callers must establish run ownership before invoking it.
    pub fn get_commit_receipts_for_run(
        &self,
        run_id: &str,
    ) -> Result<Vec<CommitReceipt>, XingshiFormalError> {
        validate_identifier(run_id)?;
        let rows = self
            .client_for_read()?
            .query(
                "SELECT commit_id, run_id, step_id, output_sha256,
                        row_counts_json::text AS row_counts_json_text,
                        commit_sha256, committed_at_unix_ms
                 FROM yichen_xingshi.commit_receipts
                 WHERE run_id = $1 ORDER BY commit_id",
                &[&run_id],
            )
            .map_err(storage)?;
        rows.into_iter()
            .map(|row| {
                Ok(CommitReceipt {
                    commit_id: row.get("commit_id"),
                    run_id: row.get("run_id"),
                    step_id: row.get("step_id"),
                    output_sha256: row.get("output_sha256"),
                    row_counts: serde_json::from_str(row.get("row_counts_json_text"))
                        .map_err(|_| integrity_error())?,
                    commit_sha256: row.get("commit_sha256"),
                    committed_at_unix_ms: to_u64(row.get("committed_at_unix_ms"))?,
                })
            })
            .collect()
    }

    /// Read the committed source-watermark activation for one scoped run.
    pub fn get_run_source_activation(
        &self,
        run_id: &str,
    ) -> Result<Option<FormalRunSourceActivation>, XingshiFormalError> {
        validate_identifier(run_id)?;
        self.client_for_read()?
            .query_opt(
                "SELECT run_id, task_kind, period_key, status, manifest_sha256,
                        m01_cutoff_seq, organizer_input_cutoff_seq,
                        last_organizer_input_seq, last_memory_id,
                        last_memory_revision, activated_at_unix_ms
                 FROM yichen_xingshi.formal_run_source_activations
                 WHERE run_id = $1",
                &[&run_id],
            )
            .map_err(storage)?
            .map(|row| {
                Ok(FormalRunSourceActivation {
                    run_id: row.get("run_id"),
                    task_kind: FormalTaskKind::parse(row.get("task_kind"))?,
                    period_key: row.get("period_key"),
                    status: FormalRunStatus::parse(row.get("status"))?,
                    manifest_sha256: row.get("manifest_sha256"),
                    m01_cutoff_seq: to_u64(row.get("m01_cutoff_seq"))?,
                    organizer_input_cutoff_seq: to_u64(row.get("organizer_input_cutoff_seq"))?,
                    last_organizer_input_seq: row
                        .get::<_, Option<i64>>("last_organizer_input_seq")
                        .map(to_u64)
                        .transpose()?,
                    last_memory_id: row.get("last_memory_id"),
                    last_memory_revision: row
                        .get::<_, Option<i64>>("last_memory_revision")
                        .map(to_u64)
                        .transpose()?,
                    activated_at_unix_ms: to_u64(row.get("activated_at_unix_ms"))?,
                })
            })
            .transpose()
    }

    pub fn get_run_by_job_id(
        &self,
        job_id: &str,
    ) -> Result<Option<FormalRunRecord>, XingshiFormalError> {
        validate_identifier(job_id)?;
        self.client_for_read()?
            .query_opt(&format!("{RUN_SELECT} WHERE job_id = $1"), &[&job_id])
            .map_err(storage)?
            .as_ref()
            .map(row_to_run)
            .transpose()
    }

    /// Terminates unfinished formal work after the owning worker has stopped.
    /// Queue JSON/scalars, formal state, and organizer settlement commit as one
    /// transaction. The caller remains responsible for cancelling any external
    /// Beichen run referenced by its checkpoint after this durable settlement.
    pub fn settle_unfinished_formal_jobs_after_offline_repair(
        &self,
        request: OfflineRepairFormalSettlementRequest,
    ) -> Result<OfflineRepairFormalSettlement, XingshiFormalError> {
        validate_identifier(&request.workspace_id)?;
        validate_identifier(&request.requested_by)?;
        if request.settled_at_unix_ms == 0 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let now = to_i64(request.settled_at_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        crate::organizer::organizer_advisory_lock(&mut transaction, &request.workspace_id)?;

        // Lock run ownership before steps and queue rows. The host must have
        // already stopped the worker, whose normal short fence locks queue first.
        let rows = transaction
            .query(
                &format!(
                    "{RUN_SELECT} WHERE workspace_id = $1
                     AND (
                         status IN ('pending', 'running', 'blocked')
                         OR EXISTS (
                             SELECT 1 FROM yichen_jobs.queue AS queued
                             WHERE queued.job_id = yichen_xingshi.formal_runs.job_id
                               AND queued.workspace_id = $1
                               AND queued.state IN ('queued', 'running', 'paused')
                         )
                     )
                     ORDER BY run_id FOR UPDATE"
                ),
                &[&request.workspace_id],
            )
            .map_err(storage)?;
        let runs = rows.iter().map(row_to_run).collect::<Result<Vec<_>, _>>()?;

        for run in &runs {
            transaction
                .query(
                    "SELECT step_id FROM yichen_xingshi.formal_steps
                     WHERE run_id = $1 ORDER BY step_id FOR UPDATE",
                    &[&run.run_id],
                )
                .map_err(storage)?;
        }

        // A nonterminal formal queue row without its one-to-one formal run is
        // corruption, not something this repair may silently call cleared.
        let orphan = transaction
            .query_opt(
                "SELECT queued.job_id
                 FROM yichen_jobs.queue AS queued
                 LEFT JOIN yichen_xingshi.formal_runs AS run
                   ON run.job_id = queued.job_id
                  AND run.workspace_id = queued.workspace_id
                 WHERE queued.workspace_id = $1
                   AND queued.state IN ('queued', 'running', 'paused')
                   AND (queued.record_json->>'job_type') LIKE 'xingshi.formal.%'
                   AND run.run_id IS NULL
                 ORDER BY queued.job_id LIMIT 1 FOR UPDATE OF queued",
                &[&request.workspace_id],
            )
            .map_err(storage)?;
        if orphan.is_some() {
            return Err(integrity_error());
        }

        let mut cancelled = Vec::new();
        let mut cancelled_runs_without_jobs = Vec::new();
        let mut cancelled_job_count = 0_u64;
        let mut cancelled_formal_run_count = 0_u64;
        let mut cancelled_run_records = Vec::new();
        let mut failed_run_records = Vec::new();

        for run in runs {
            let queue_row = transaction
                .query_opt(
                    "SELECT job_id, workspace_id, state, record_json, revision,
                            lease_owner, lease_expires_at_unix_ms, updated_at_unix_ms
                     FROM yichen_jobs.queue WHERE job_id = $1 FOR UPDATE",
                    &[&run.job_id],
                )
                .map_err(storage)?;
            let mut returned_job = None;
            let mut terminal_failed_job = None;
            let mut should_cancel_run = queue_row.is_none();
            if let Some(row) = queue_row {
                let scalar_state: String = row.get("state");
                let stored_revision = to_u64(row.get("revision"))?;
                let mut job: JobRecord = serde_json::from_value(row.get("record_json"))
                    .map_err(|_| integrity_error())?;
                job.validate().map_err(|_| integrity_error())?;
                if row.get::<_, String>("job_id") != job.job_id
                    || row.get::<_, String>("workspace_id") != request.workspace_id
                    || job.workspace_id != request.workspace_id
                    || job.job_id != run.job_id
                    || job.job_type != format!("xingshi.formal.{}", run.task_kind.as_str())
                    || job.revision != stored_revision
                    || job.updated_at_unix_ms != to_u64(row.get("updated_at_unix_ms"))?
                    || !job_record_matches_queue_scalars(
                        &job,
                        &scalar_state,
                        row.get::<_, Option<String>>("lease_owner").as_deref(),
                        row.get::<_, Option<i64>>("lease_expires_at_unix_ms"),
                    )
                {
                    return Err(integrity_error());
                }
                if job.state == JobState::Succeeded
                    && matches!(
                        run.status,
                        FormalRunStatus::Pending
                            | FormalRunStatus::Running
                            | FormalRunStatus::Blocked
                    )
                {
                    // A queue success is not sufficient evidence to invent a
                    // formal receipt or committed watermark.
                    return Err(integrity_error());
                }
                if matches!(scalar_state.as_str(), "queued" | "running" | "paused") {
                    let settled_at = request.settled_at_unix_ms.max(job.updated_at_unix_ms);
                    let disposition = cancel_job_record_after_worker_stop(
                        &mut job,
                        JobCancellation {
                            requested_by: request.requested_by.clone(),
                            requested_at_unix_ms: request.settled_at_unix_ms,
                            reason_key: Some(OFFLINE_REPAIR_FORMAL_CANCELLATION_REASON.to_owned()),
                        },
                        settled_at,
                    )
                    .map_err(|_| integrity_error())?;
                    if disposition != StoppedJobCancellationDisposition::Cancelled {
                        return Err(integrity_error());
                    }
                    let value = serde_json::to_value(&job).map_err(|_| integrity_error())?;
                    let updated = transaction
                        .execute(
                            "UPDATE yichen_jobs.queue SET
                             state = 'cancelled', record_json = $2, revision = $3,
                             available_at_unix_ms = $4, lease_owner = NULL,
                             lease_expires_at_unix_ms = NULL, updated_at_unix_ms = $4
                             WHERE job_id = $1 AND revision = $5 AND state = $6",
                            &[
                                &run.job_id,
                                &value,
                                &to_i64(job.revision)?,
                                &to_i64(job.updated_at_unix_ms)?,
                                &to_i64(stored_revision)?,
                                &scalar_state,
                            ],
                        )
                        .map_err(storage)?;
                    if updated != 1 {
                        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                    }
                    cancelled_job_count = cancelled_job_count.saturating_add(1);
                    should_cancel_run = true;
                } else if job.state == JobState::Cancelled {
                    should_cancel_run = true;
                } else if job.state == JobState::Failed {
                    terminal_failed_job = Some(job.clone());
                }
                returned_job = Some(job);
            }

            let mut returned_run = run.clone();
            if let Some(job) = terminal_failed_job.as_ref()
                && matches!(
                    run.status,
                    FormalRunStatus::Pending | FormalRunStatus::Running | FormalRunStatus::Blocked
                )
            {
                let (failed_run, error_code) = reconcile_stopped_failed_job_run(
                    &mut transaction,
                    &run,
                    job,
                    request.settled_at_unix_ms,
                )?;
                returned_run = failed_run.clone();
                failed_run_records.push((failed_run, error_code));
            }
            if should_cancel_run
                && matches!(
                    run.status,
                    FormalRunStatus::Pending | FormalRunStatus::Running | FormalRunStatus::Blocked
                )
            {
                let run_now = now.max(to_i64(run.updated_at_unix_ms)?);
                transaction
                    .execute(
                        "UPDATE yichen_xingshi.formal_steps SET
                         status = 'cancelled',
                         error_code = COALESCE(error_code, $2),
                         finished_at_unix_ms = COALESCE(finished_at_unix_ms, $3)
                         WHERE run_id = $1 AND status IN ('pending', 'running', 'blocked')",
                        &[
                            &run.run_id,
                            &OFFLINE_REPAIR_FORMAL_CANCELLATION_REASON,
                            &run_now,
                        ],
                    )
                    .map_err(storage)?;
                let updated = transaction
                    .execute(
                        "UPDATE yichen_xingshi.formal_runs SET
                         status = 'cancelled', error_code = COALESCE(error_code, $2),
                         revision = revision + 1, updated_at_unix_ms = $3
                         WHERE run_id = $1 AND revision = $4
                           AND status IN ('pending', 'running', 'blocked')",
                        &[
                            &run.run_id,
                            &OFFLINE_REPAIR_FORMAL_CANCELLATION_REASON,
                            &run_now,
                            &to_i64(run.revision)?,
                        ],
                    )
                    .map_err(storage)?;
                if updated != 1 {
                    return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                }
                discard_staged_formal_commit_payloads(&mut transaction, &run.run_id)?;
                returned_run = transaction
                    .query_one(&format!("{RUN_SELECT} WHERE run_id = $1"), &[&run.run_id])
                    .map_err(storage)
                    .and_then(|row| row_to_run(&row))?;
                cancelled_formal_run_count = cancelled_formal_run_count.saturating_add(1);
                cancelled_run_records.push(returned_run.clone());
            }
            match returned_job {
                Some(job) if should_cancel_run => cancelled.push(OfflineRepairCancelledFormalJob {
                    run: returned_run,
                    job,
                }),
                None if should_cancel_run => cancelled_runs_without_jobs.push(returned_run),
                _ => {}
            }
        }

        let cancelled_organizer_run_count = settle_offline_repair_organizer_plans(
            &mut transaction,
            &cancelled_run_records,
            OFFLINE_REPAIR_FORMAL_CANCELLATION_REASON,
            now,
        )?;
        for (run, error_code) in &failed_run_records {
            settle_offline_repair_organizer_plans(
                &mut transaction,
                std::slice::from_ref(run),
                error_code,
                now,
            )?;
        }
        transaction.commit().map_err(storage)?;
        Ok(OfflineRepairFormalSettlement {
            cancelled,
            cancelled_runs_without_jobs,
            cancelled_job_count,
            cancelled_formal_run_count,
            cancelled_organizer_run_count,
        })
    }

    /// Read the exact current owner row for one formal task period.
    ///
    /// The repeatable, read-only transaction prevents a concurrent head move
    /// from mixing one generation's head fence with another generation's run
    /// or receipt. No fallback reconstruction is performed here: a malformed
    /// owner chain is reported as storage integrity failure.
    pub fn get_period_head(
        &self,
        workspace_id: &str,
        expected_created_by: &str,
        task_kind: FormalTaskKind,
        period_key: &str,
    ) -> Result<FormalPeriodHeadResult, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        validate_identifier(expected_created_by)?;
        validate_identifier(period_key)?;
        validate_formal_period_key(task_kind, period_key)?;

        let mut client = self.client_for_read()?;
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .map_err(storage)?;
        let head = transaction
            .query_opt(
                "SELECT head_run_id, head_generation, revision, updated_at_unix_ms
                 FROM yichen_xingshi.formal_period_heads
                 WHERE workspace_id = $1 AND task_kind = $2 AND period_key = $3",
                &[&workspace_id, &task_kind.as_str(), &period_key],
            )
            .map_err(storage)?;
        let Some(head) = head else {
            transaction.commit().map_err(storage)?;
            return Ok(missing_period_head(task_kind, period_key));
        };
        let fence = FormalPeriodHeadFence {
            run_id: head.get("head_run_id"),
            generation: to_u64(head.get("head_generation"))?,
            revision: to_u64(head.get("revision"))?,
            updated_at_unix_ms: to_u64(head.get("updated_at_unix_ms"))?,
        };
        let run = transaction
            .query_opt(&format!("{RUN_SELECT} WHERE run_id = $1"), &[&fence.run_id])
            .map_err(storage)?
            .as_ref()
            .map(row_to_run)
            .transpose()?
            .ok_or_else(integrity_error)?;
        let receipt = load_run_receipt(&mut transaction, &fence.run_id)?;
        let job_row = transaction
            .query_opt(
                "SELECT job_id, workspace_id, state, record_json
                 FROM yichen_jobs.queue WHERE job_id = $1",
                &[&run.job_id],
            )
            .map_err(storage)?
            .ok_or_else(integrity_error)?;
        let job = FormalPeriodHeadJobSnapshot {
            job_id: job_row.get("job_id"),
            workspace_id: job_row.get("workspace_id"),
            state: parse_persisted_job_state(job_row.get("state"))?,
            record: serde_json::from_value(job_row.get("record_json"))
                .map_err(|_| integrity_error())?,
        };
        let result = assemble_period_head(
            FormalPeriodHeadExpectation {
                workspace_id,
                expected_created_by,
                task_kind,
                period_key,
            },
            fence,
            run,
            receipt,
            job,
        )?;
        transaction.commit().map_err(storage)?;
        Ok(result)
    }

    /// Reads one persisted run's success independently of later period heads.
    /// Completion uses the same owner and receipt checks as `get_period_head`.
    pub fn get_run_completion(
        &self,
        workspace_id: &str,
        expected_created_by: &str,
        run_id: &str,
    ) -> Result<Option<(FormalRunRecord, JobRecord, Option<FormalRunReceipt>)>, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        validate_identifier(expected_created_by)?;
        validate_identifier(run_id)?;
        let mut client = self.client_for_read()?;
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .map_err(storage)?;
        let run = transaction
            .query_opt(
                &format!("{RUN_SELECT} WHERE run_id = $1 AND workspace_id = $2"),
                &[&run_id, &workspace_id],
            )
            .map_err(storage)?
            .as_ref()
            .map(row_to_run)
            .transpose()?;
        let Some(run) = run else {
            transaction.commit().map_err(storage)?;
            return Ok(None);
        };
        let receipt = load_run_receipt(&mut transaction, run_id)?;
        let job_row = transaction
            .query_opt(
                "SELECT job_id, workspace_id, state, record_json
                 FROM yichen_jobs.queue WHERE job_id = $1",
                &[&run.job_id],
            )
            .map_err(storage)?
            .ok_or_else(integrity_error)?;
        let job = FormalPeriodHeadJobSnapshot {
            job_id: job_row.get("job_id"),
            workspace_id: job_row.get("workspace_id"),
            state: parse_persisted_job_state(job_row.get("state"))?,
            record: serde_json::from_value(job_row.get("record_json"))
                .map_err(|_| integrity_error())?,
        };
        validate_formal_run_completion(
            FormalPeriodHeadExpectation {
                workspace_id,
                expected_created_by,
                task_kind: run.task_kind,
                period_key: &run.period_key,
            },
            &run,
            receipt.as_ref(),
            &job,
        )?;
        transaction.commit().map_err(storage)?;
        Ok(Some((run, job.record, receipt)))
    }

    pub fn get_source_binding(
        &self,
        run_id: &str,
    ) -> Result<Option<FormalSourceBindingReceipt>, XingshiFormalError> {
        validate_identifier(run_id)?;
        let mut client = self.client_for_read()?;
        let run = client
            .query_opt(&format!("{RUN_SELECT} WHERE run_id = $1"), &[&run_id])
            .map_err(storage)?
            .as_ref()
            .map(row_to_run)
            .transpose()?;
        let Some(run) = run else {
            return Ok(None);
        };
        let binding = client
            .query_opt(
                "SELECT binding_id, source_kind, source_sha256,
                        receipt_json::text AS receipt_json_text
                 FROM yichen_xingshi.formal_source_bindings
                 WHERE run_id = $1",
                &[&run_id],
            )
            .map_err(storage)?;
        match (run.source_manifest_sha256.as_deref(), binding) {
            (None, None) => Ok(None),
            (Some(expected_sha256), Some(row)) => {
                let receipt: FormalSourceBindingReceipt =
                    serde_json::from_str(row.get("receipt_json_text"))
                        .map_err(|_| integrity_error())?;
                receipt.validate_stored_for_run(&run)?;
                if row.get::<_, String>("binding_id") != receipt.binding_id()
                    || row.get::<_, String>("source_kind") != receipt.source_kind()
                    || row.get::<_, String>("source_sha256") != receipt.source_sha256()
                    || expected_sha256 != receipt.source_sha256()
                    || run.source_fingerprint_sha256.as_deref()
                        != Some(receipt.source_fingerprint_sha256())
                {
                    return Err(integrity_error());
                }
                Ok(Some(receipt))
            }
            _ => Err(integrity_error()),
        }
    }

    pub fn cancel_run(
        &self,
        run_id: &str,
        reason: &str,
        now_unix_ms: u64,
    ) -> Result<FormalRunRecord, XingshiFormalError> {
        self.cancel_run_inner(run_id, reason, now_unix_ms, None)
    }

    pub fn cancel_failed_job_run(
        &self,
        run_id: &str,
        expected_job_revision: u64,
        reason: &str,
        now_unix_ms: u64,
    ) -> Result<FormalRunRecord, XingshiFormalError> {
        self.cancel_run_inner(run_id, reason, now_unix_ms, Some(expected_job_revision))
    }

    fn cancel_run_inner(
        &self,
        run_id: &str,
        reason: &str,
        now_unix_ms: u64,
        failed_job_revision: Option<u64>,
    ) -> Result<FormalRunRecord, XingshiFormalError> {
        validate_identifier(run_id)?;
        validate_identifier(reason)?;
        if now_unix_ms == 0 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let now = to_i64(now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current = lock_run_record(&mut transaction, run_id)?;
        if now_unix_ms < current.updated_at_unix_ms {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        if let Some(expected_revision) = failed_job_revision {
            // Keep the normal run -> step -> queue lock order. A retried job
            // must not lose its frozen source to an obsolete cancel request.
            transaction
                .query(
                    "SELECT step_id FROM yichen_xingshi.formal_steps WHERE run_id = $1 FOR UPDATE",
                    &[&run_id],
                )
                .map_err(storage)?;
            let row = transaction
                .query_opt(
                    "SELECT workspace_id, state, revision, lease_owner, lease_expires_at_unix_ms
                     FROM yichen_jobs.queue WHERE job_id = $1 FOR UPDATE",
                    &[&current.job_id],
                )
                .map_err(storage)?
                .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
            if row.get::<_, String>("workspace_id") != current.workspace_id
                || row.get::<_, String>("state") != "failed"
                || to_u64(row.get("revision"))? != expected_revision
                || row.get::<_, Option<String>>("lease_owner").is_some()
                || row
                    .get::<_, Option<i64>>("lease_expires_at_unix_ms")
                    .is_some()
            {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
        }
        match current.status {
            FormalRunStatus::Cancelled if current.error_code.as_deref() == Some(reason) => {
                // Also repair any legacy payload that predates terminal-stage
                // cleanup. A cancelled run is not replayable.
                discard_staged_formal_commit_payloads(&mut transaction, run_id)?;
                transaction.commit().map_err(storage)?;
                return Ok(current);
            }
            FormalRunStatus::Completed
            | FormalRunStatus::CompletedNoop
            | FormalRunStatus::Cancelled => {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            FormalRunStatus::Pending
            | FormalRunStatus::Running
            | FormalRunStatus::Blocked
            | FormalRunStatus::Failed => {}
        }
        transaction
            .execute(
                "UPDATE yichen_xingshi.formal_steps SET
                 status = 'cancelled', error_code = $2,
                 finished_at_unix_ms = COALESCE(finished_at_unix_ms, $3)
                 WHERE run_id = $1
                   AND status NOT IN ('completed', 'completed_noop', 'cancelled')",
                &[&run_id, &reason, &now],
            )
            .map_err(storage)?;
        let updated = transaction
            .execute(
                "UPDATE yichen_xingshi.formal_runs SET
                 status = 'cancelled', error_code = $2,
                 revision = revision + 1, updated_at_unix_ms = $3
                 WHERE run_id = $1
                   AND status NOT IN ('completed', 'completed_noop', 'cancelled')",
                &[&run_id, &reason, &now],
            )
            .map_err(storage)?;
        if updated != 1 {
            return Err(integrity_error());
        }
        // Cancellation is the explicit abandonment path. Keep commit receipts
        // for audit, but discard the unapplied payload in the same transaction
        // that makes this run non-replayable.
        discard_staged_formal_commit_payloads(&mut transaction, run_id)?;
        let row = transaction
            .query_one(&format!("{RUN_SELECT} WHERE run_id = $1"), &[&run_id])
            .map_err(storage)?;
        transaction.commit().map_err(storage)?;
        row_to_run(&row)
    }

    pub fn bind_formal_source(
        &self,
        request: BindFormalSourceRequest,
    ) -> Result<FormalRunRecord, XingshiFormalError> {
        self.bind_formal_source_inner(request, None)
    }

    pub fn bind_formal_source_fenced(
        &self,
        request: BindFormalSourceRequest,
        fence: &FormalExecutionLeaseFence,
    ) -> Result<FormalRunRecord, XingshiFormalError> {
        self.bind_formal_source_inner(request, Some(fence))
    }

    fn bind_formal_source_inner(
        &self,
        request: BindFormalSourceRequest,
        fence: Option<&FormalExecutionLeaseFence>,
    ) -> Result<FormalRunRecord, XingshiFormalError> {
        request.validate()?;
        let expected_revision = to_i64(request.expected_run_revision)?;
        let now = to_i64(request.now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current = lock_period_eligible_run(&mut transaction, &request.run_id)?;
        if let Some(fence) = fence {
            validate_execution_lease_fence(&mut transaction, &current, fence, now)?;
            if fence.step_kind != FormalStepKind::SourceManifest {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
        }
        request.source.validate_for_run(&current)?;
        let source_sha256 = request.source.source_sha256().to_owned();
        let source_fingerprint_sha256 = request.source.source_fingerprint_sha256().to_owned();
        if current
            .source_fingerprint_sha256
            .as_deref()
            .is_some_and(|expected| expected != source_fingerprint_sha256)
        {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        let source_kind = request.source.source_kind();
        let binding_id = request.source.binding_id().to_owned();
        let receipt_json = serde_json::to_string(&request.source)
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
        if current.source_manifest_sha256.as_deref() == Some(source_sha256.as_str()) {
            let existing = transaction
                .query_opt(
                    "SELECT binding_id, source_kind, source_sha256, receipt_json::text
                     FROM yichen_xingshi.formal_source_bindings WHERE run_id = $1",
                    &[&request.run_id],
                )
                .map_err(storage)?
                .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
            let stored: FormalSourceBindingReceipt = serde_json::from_str(existing.get(3))
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
            if existing.get::<_, String>(0) != binding_id
                || existing.get::<_, String>(1) != source_kind
                || existing.get::<_, String>(2) != source_sha256
                || stored != request.source
            {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            transaction.commit().map_err(storage)?;
            return Ok(current);
        }
        if current.source_manifest_sha256.is_some() {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        if matches!(
            current.status,
            FormalRunStatus::Completed
                | FormalRunStatus::CompletedNoop
                | FormalRunStatus::Cancelled
        ) {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        if current.revision != request.expected_run_revision {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.formal_source_bindings
                 (workspace_id, binding_id, run_id, source_kind, source_ref,
                  source_sha256, receipt_json, created_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, ($7::text)::jsonb, $8)",
                &[
                    &current.workspace_id,
                    &binding_id,
                    &request.run_id,
                    &source_kind,
                    &binding_id,
                    &source_sha256,
                    &receipt_json,
                    &now,
                ],
            )
            .map_err(database)?;
        let updated = transaction
            .execute(
                "UPDATE yichen_xingshi.formal_runs SET
                 source_manifest_sha256 = $2, revision = revision + 1,
                  source_fingerprint_sha256 =
                      COALESCE(source_fingerprint_sha256, $5),
                  updated_at_unix_ms = $3
                  WHERE run_id = $1 AND revision = $4
                    AND source_manifest_sha256 IS NULL
                    AND (
                        source_fingerprint_sha256 IS NULL
                        OR source_fingerprint_sha256 = $5
                    )",
                &[
                    &request.run_id,
                    &source_sha256,
                    &now,
                    &expected_revision,
                    &source_fingerprint_sha256,
                ],
            )
            .map_err(storage)?;
        if updated != 1 {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        let row = transaction
            .query_one(
                &format!("{RUN_SELECT} WHERE run_id = $1"),
                &[&request.run_id],
            )
            .map_err(storage)?;
        transaction.commit().map_err(storage)?;
        row_to_run(&row)
    }

    /// An older worker could die after submitting the model but before saving
    /// its ticket. Check the prior attempt before start_step_fenced replaces it.
    pub fn get_formal_step(
        &self,
        run_id: &str,
        step_id: &str,
    ) -> Result<Option<FormalStepRecord>, XingshiFormalError> {
        validate_identifier(run_id)?;
        validate_identifier(step_id)?;
        self.client_for_read()?
            .query_opt(
                &format!("{STEP_SELECT} WHERE run_id = $1 AND step_id = $2"),
                &[&run_id, &step_id],
            )
            .map_err(storage)?
            .as_ref()
            .map(row_to_step)
            .transpose()
    }

    pub fn start_step(
        &self,
        request: StartStepRequest,
    ) -> Result<FormalStepRecord, XingshiFormalError> {
        self.start_step_inner(request, None)
    }

    pub fn start_step_fenced(
        &self,
        request: StartStepRequest,
        fence: &FormalExecutionLeaseFence,
    ) -> Result<FormalStepRecord, XingshiFormalError> {
        self.start_step_inner(request, Some(fence))
    }

    fn start_step_inner(
        &self,
        request: StartStepRequest,
        fence: Option<&FormalExecutionLeaseFence>,
    ) -> Result<FormalStepRecord, XingshiFormalError> {
        request.validate()?;
        let attempt = to_i32(request.attempt)?;
        let artifacts = serde_json::to_string(&request.input_artifact_refs)
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
        let now = to_i64(request.now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let run = lock_run_record(&mut transaction, &request.run_id)?;
        if let Some(fence) = fence {
            validate_execution_lease_fence(&mut transaction, &run, fence, now)?;
            if fence.step_kind != request.step_kind || fence.attempt != request.attempt {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
        }
        let run_status = run.status;
        if matches!(
            run_status,
            FormalRunStatus::Completed
                | FormalRunStatus::CompletedNoop
                | FormalRunStatus::Cancelled
        ) {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        validate_step_kind_for_task(run.task_kind, request.step_kind)?;
        validate_step_input_gate(&mut transaction, &run, &request)?;
        let existing = transaction
            .query_opt(
                &format!("{STEP_SELECT} WHERE run_id = $1 AND step_id = $2 FOR UPDATE"),
                &[&request.run_id, &request.step_id],
            )
            .map_err(storage)?;
        if let Some(row) = existing {
            let step = row_to_step(&row)?;
            if step.input_sha256 != request.input_sha256
                || step.step_kind != request.step_kind
                || step.input_artifact_refs != request.input_artifact_refs
            {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            if matches!(
                step.status,
                FormalStepStatus::Completed | FormalStepStatus::CompletedNoop
            ) || (step.status == FormalStepStatus::Running && step.attempt == request.attempt)
            {
                transaction.commit().map_err(storage)?;
                return Ok(step);
            }
            if !matches!(
                step.status,
                FormalStepStatus::Running | FormalStepStatus::Failed | FormalStepStatus::Blocked
            ) || request.attempt <= step.attempt
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            validate_queue_attempt_fence(
                &mut transaction,
                &run,
                request.step_kind,
                request.attempt,
                now,
            )?;
            transaction
                .execute(
                    "UPDATE yichen_xingshi.formal_steps SET
                     status = 'running', attempt = $3, output_sha256 = NULL,
                     output_artifact_ref = NULL, beichen_run_id = NULL,
                     error_code = NULL, started_at_unix_ms = $4,
                     finished_at_unix_ms = NULL
                     WHERE run_id = $1 AND step_id = $2",
                    &[&request.run_id, &request.step_id, &attempt, &now],
                )
                .map_err(storage)?;
        } else {
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_steps
                     (run_id, step_id, step_kind, status, attempt, input_sha256,
                      output_sha256, input_artifact_refs_json, output_artifact_ref,
                      beichen_run_id, error_code, started_at_unix_ms,
                      finished_at_unix_ms)
                     VALUES
                     ($1, $2, $3, 'running', $4, $5, NULL,
                      ($6::text)::jsonb, NULL, NULL, NULL, $7, NULL)",
                    &[
                        &request.run_id,
                        &request.step_id,
                        &request.step_kind.as_str(),
                        &attempt,
                        &request.input_sha256,
                        &artifacts,
                        &now,
                    ],
                )
                .map_err(database)?;
        }
        refresh_run_status(&mut transaction, &request.run_id, now)?;
        let row = transaction
            .query_one(
                &format!("{STEP_SELECT} WHERE run_id = $1 AND step_id = $2"),
                &[&request.run_id, &request.step_id],
            )
            .map_err(storage)?;
        transaction.commit().map_err(storage)?;
        row_to_step(&row)
    }

    pub fn finish_step(
        &self,
        request: FinishStepRequest,
    ) -> Result<FormalStepRecord, XingshiFormalError> {
        self.finish_step_inner(request, None)
    }

    pub fn finish_step_fenced(
        &self,
        request: FinishStepRequest,
        fence: &FormalExecutionLeaseFence,
    ) -> Result<FormalStepRecord, XingshiFormalError> {
        self.finish_step_inner(request, Some(fence))
    }

    fn finish_step_inner(
        &self,
        request: FinishStepRequest,
        fence: Option<&FormalExecutionLeaseFence>,
    ) -> Result<FormalStepRecord, XingshiFormalError> {
        request.validate()?;
        let now = to_i64(request.now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let run = lock_run_record(&mut transaction, &request.run_id)?;
        let row = transaction
            .query_opt(
                &format!("{STEP_SELECT} WHERE run_id = $1 AND step_id = $2 FOR UPDATE"),
                &[&request.run_id, &request.step_id],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        let step = row_to_step(&row)?;
        if let Some(fence) = fence {
            validate_execution_lease_fence(&mut transaction, &run, fence, now)?;
            if fence.step_kind != step.step_kind || fence.attempt != request.attempt {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
        }
        if step.status.is_terminal() {
            if step.attempt == request.attempt
                && step.input_sha256 == request.input_sha256
                && step.status == request.status
                && step.output_sha256 == request.output_sha256
                && step.output_artifact_ref == request.output_artifact_ref
                && step.beichen_run_id == request.beichen_run_id
                && step.error_code == request.error_code
            {
                transaction.commit().map_err(storage)?;
                return Ok(step);
            }
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        if step.status != FormalStepStatus::Running
            || step.attempt != request.attempt
            || step.input_sha256 != request.input_sha256
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        transaction
            .execute(
                "UPDATE yichen_xingshi.formal_steps SET
                 status = $3, output_sha256 = $4, output_artifact_ref = $5,
                 beichen_run_id = $6, error_code = $7, finished_at_unix_ms = $8
                 WHERE run_id = $1 AND step_id = $2",
                &[
                    &request.run_id,
                    &request.step_id,
                    &request.status.as_str(),
                    &request.output_sha256,
                    &request.output_artifact_ref,
                    &request.beichen_run_id,
                    &request.error_code,
                    &now,
                ],
            )
            .map_err(storage)?;
        refresh_run_status(&mut transaction, &request.run_id, now)?;
        let row = transaction
            .query_one(
                &format!("{STEP_SELECT} WHERE run_id = $1 AND step_id = $2"),
                &[&request.run_id, &request.step_id],
            )
            .map_err(storage)?;
        transaction.commit().map_err(storage)?;
        row_to_step(&row)
    }

    /// Closes a stranded run from an already-terminal queue owner.
    /// The queue row is locked with the formal run, so a concurrent retry cannot
    /// be mistaken for the failed attempt. This never commits organizer output.
    pub fn reconcile_terminal_job_failure(
        &self,
        workspace_id: &str,
        run_id: &str,
        expected_job_revision: u64,
        now_unix_ms: u64,
    ) -> Result<bool, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        validate_identifier(run_id)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let run = lock_run_record(&mut transaction, run_id)?;
        if run.workspace_id != workspace_id {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        if run.status != FormalRunStatus::Running {
            return Ok(false);
        }
        // Match the normal mutation lock order: run, formal step, queue fence.
        let rows = transaction
            .query(
                &format!("{STEP_SELECT} WHERE run_id = $1 FOR UPDATE"),
                &[&run_id],
            )
            .map_err(storage)?;
        let steps = rows
            .iter()
            .map(row_to_step)
            .collect::<Result<Vec<_>, _>>()?;
        let running = steps
            .iter()
            .filter(|step| step.status == FormalStepStatus::Running)
            .collect::<Vec<_>>();
        if running.len() > 1 {
            return Ok(false);
        }
        let Some(row) = transaction
            .query_opt(
                "SELECT workspace_id, state, revision, record_json, lease_owner,
                        lease_expires_at_unix_ms
                 FROM yichen_jobs.queue WHERE job_id = $1 FOR UPDATE",
                &[&run.job_id],
            )
            .map_err(storage)?
        else {
            return Ok(false);
        };
        if row.get::<_, String>("state") != "failed"
            || to_u64(row.get("revision"))? != expected_job_revision
            || row.get::<_, Option<String>>("lease_owner").is_some()
            || row
                .get::<_, Option<i64>>("lease_expires_at_unix_ms")
                .is_some()
        {
            return Ok(false);
        }
        let job: JobRecord =
            serde_json::from_value(row.get("record_json")).map_err(|_| integrity_error())?;
        job.validate().map_err(|_| integrity_error())?;
        if row.get::<_, String>("workspace_id") != workspace_id
            || job.workspace_id != workspace_id
            || job.job_id != run.job_id
            || job.job_type != format!("xingshi.formal.{}", run.task_kind.as_str())
            || job.revision != expected_job_revision
            || job.state != JobState::Failed
        {
            return Err(integrity_error());
        }
        let now = to_i64(
            now_unix_ms
                .max(run.updated_at_unix_ms)
                .max(job.updated_at_unix_ms),
        )?;
        let Some(step) = running.first() else {
            let Some(failed) = terminal_failed_job_step(&job) else {
                return Ok(false);
            };
            if steps.iter().any(|step| step.step_id == failed.step_id) {
                return Ok(false);
            }
            let expected_job =
                crate::jobs::build_formal_job(&run, job.trace.clone(), &job.created_by)?;
            if !expected_job
                .steps
                .iter()
                .any(|step| step.step_id == failed.step_id && step.operation == failed.operation)
            {
                return Err(integrity_error());
            }
            // Source preparation can stop before start_step_fenced. The queue
            // owns that failure; do not invent a formal step or its inputs.
            touch_run(
                &mut transaction,
                run_id,
                FormalRunStatus::Failed,
                failed.error.as_ref().map(|error| error.code.as_str()),
                now,
            )?;
            transaction.commit().map_err(storage)?;
            return Ok(true);
        };
        let Some(error_code) = terminal_job_failure_for_step(&job, step) else {
            return Ok(false);
        };
        transaction
            .execute(
                "UPDATE yichen_xingshi.formal_steps
                 SET status = 'failed', error_code = $3, finished_at_unix_ms = $4
                 WHERE run_id = $1 AND step_id = $2",
                &[&run_id, &step.step_id, &error_code, &now],
            )
            .map_err(storage)?;
        refresh_run_status(&mut transaction, run_id, now)?;
        transaction.commit().map_err(storage)?;
        Ok(true)
    }

    pub fn record_barrier(
        &self,
        request: RecordBarrierRequest,
    ) -> Result<BarrierReceipt, XingshiFormalError> {
        self.record_barrier_inner(request, None)
    }

    pub fn record_barrier_fenced(
        &self,
        request: RecordBarrierRequest,
        fence: &FormalExecutionLeaseFence,
    ) -> Result<BarrierReceipt, XingshiFormalError> {
        self.record_barrier_inner(request, Some(fence))
    }

    fn record_barrier_inner(
        &self,
        request: RecordBarrierRequest,
        fence: Option<&FormalExecutionLeaseFence>,
    ) -> Result<BarrierReceipt, XingshiFormalError> {
        request.validate()?;
        let evidence_sha256 = canonical_sha256(&request.evidence)?;
        let evidence = serde_json::to_string(&request.evidence)
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
        let now = to_i64(request.now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let run = lock_run_record(&mut transaction, &request.run_id)?;
        if let Some(fence) = fence {
            validate_execution_lease_fence(&mut transaction, &run, fence, now)?;
        }
        if matches!(
            run.status,
            FormalRunStatus::Completed
                | FormalRunStatus::CompletedNoop
                | FormalRunStatus::Cancelled
        ) {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let existing = transaction
            .query_opt(
                &format!("{BARRIER_SELECT} WHERE run_id = $1 AND barrier_id = $2 FOR UPDATE"),
                &[&request.run_id, &request.barrier_id],
            )
            .map_err(storage)?;
        if let Some(row) = existing {
            let receipt = row_to_barrier(&row)?;
            if receipt.barrier_kind != request.barrier_kind {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            if receipt.status == request.status && receipt.evidence_sha256 == evidence_sha256 {
                transaction.commit().map_err(storage)?;
                return Ok(receipt);
            }
            if receipt.status != BarrierStatus::Blocked
                || request.status != BarrierStatus::Satisfied
            {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            transaction
                .execute(
                    "UPDATE yichen_xingshi.formal_barriers SET
                     status = 'satisfied', evidence_json = ($3::text)::jsonb,
                     evidence_sha256 = $4, recorded_at_unix_ms = $5
                     WHERE run_id = $1 AND barrier_id = $2 AND status = 'blocked'",
                    &[
                        &request.run_id,
                        &request.barrier_id,
                        &evidence,
                        &evidence_sha256,
                        &now,
                    ],
                )
                .map_err(storage)?;
            refresh_run_status(&mut transaction, &request.run_id, now)?;
            let row = transaction
                .query_one(
                    &format!("{BARRIER_SELECT} WHERE run_id = $1 AND barrier_id = $2"),
                    &[&request.run_id, &request.barrier_id],
                )
                .map_err(storage)?;
            transaction.commit().map_err(storage)?;
            return row_to_barrier(&row);
        }
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.formal_barriers
                 (run_id, barrier_id, barrier_kind, status, evidence_json,
                  evidence_sha256, recorded_at_unix_ms)
                 VALUES ($1, $2, $3, $4, ($5::text)::jsonb, $6, $7)",
                &[
                    &request.run_id,
                    &request.barrier_id,
                    &request.barrier_kind.as_str(),
                    &request.status.as_str(),
                    &evidence,
                    &evidence_sha256,
                    &now,
                ],
            )
            .map_err(database)?;
        refresh_run_status(&mut transaction, &request.run_id, now)?;
        let row = transaction
            .query_one(
                &format!("{BARRIER_SELECT} WHERE run_id = $1 AND barrier_id = $2"),
                &[&request.run_id, &request.barrier_id],
            )
            .map_err(storage)?;
        transaction.commit().map_err(storage)?;
        row_to_barrier(&row)
    }

    pub fn commit_staged_proposals(
        &self,
        nodes: &[StagedProposalNode],
        commit_step_id: &str,
        now_unix_ms: u64,
    ) -> Result<CommitReceipt, XingshiFormalError> {
        self.commit_staged_proposals_inner(nodes, commit_step_id, None, now_unix_ms)
    }

    pub fn commit_staged_proposals_fenced(
        &self,
        nodes: &[StagedProposalNode],
        commit_step_id: &str,
        fence: &FormalExecutionLeaseFence,
        now_unix_ms: u64,
    ) -> Result<CommitReceipt, XingshiFormalError> {
        self.commit_staged_proposals_inner(nodes, commit_step_id, Some(fence), now_unix_ms)
    }

    fn commit_staged_proposals_inner(
        &self,
        nodes: &[StagedProposalNode],
        commit_step_id: &str,
        fence: Option<&FormalExecutionLeaseFence>,
        now_unix_ms: u64,
    ) -> Result<CommitReceipt, XingshiFormalError> {
        validate_identifier(commit_step_id)?;
        if now_unix_ms == 0 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        if nodes.len() != 1 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let aggregate_sha256 = staged_proposal_aggregate_sha256(nodes)?;
        let run_id = nodes[0].run_id.clone();
        let source_sha256 = nodes[0].source_manifest_sha256.clone();
        if nodes.iter().any(|node| {
            node.run_id != run_id
                || node.source_manifest_sha256 != source_sha256
                || validate_identifier(&node.parent_step_id).is_err()
                || crate::model::validate_hash(&node.parent_output_sha256).is_err()
                || node.batches.iter().any(|batch| {
                    batch.envelope().run_id != run_id
                        || batch.envelope().source_manifest_sha256 != source_sha256
                })
        }) {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let commit_id = format!(
            "commit_{}",
            sha256_parts(&[&run_id, commit_step_id, &aggregate_sha256])
        );
        let now = to_i64(now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let fenced_run = if let Some(fence) = fence {
            let run = lock_period_eligible_run(&mut transaction, &run_id)?;
            if fence.step_kind != FormalStepKind::ContributionCommit {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            Some(run)
        } else {
            None
        };
        if let Some(receipt) = load_commit_receipt(&mut transaction, &commit_id)? {
            if receipt.run_id != run_id
                || receipt.step_id != commit_step_id
                || receipt.output_sha256 != aggregate_sha256
            {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            if let (Some(run), Some(fence)) = (fenced_run.as_ref(), fence) {
                validate_execution_lease_fence(&mut transaction, run, fence, now)?;
            }
            transaction.commit().map_err(storage)?;
            return Ok(receipt);
        }
        let run = match fenced_run {
            Some(run) => run,
            None => lock_period_eligible_run(&mut transaction, &run_id)?,
        };
        if matches!(
            run.status,
            FormalRunStatus::Completed
                | FormalRunStatus::CompletedNoop
                | FormalRunStatus::Cancelled
        ) || run.source_manifest_sha256.as_deref() != Some(source_sha256.as_str())
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let requires_cognition_epoch = nodes.iter().any(|node| {
            node.batches.iter().any(|batch| {
                let envelope = batch.envelope();
                !envelope.cognitions.is_empty() || !envelope.cognition_revisions.is_empty()
            })
        });
        let locked_cognition_epoch = if requires_cognition_epoch {
            Some(lock_workspace_cognition_epoch(
                &mut transaction,
                &run.workspace_id,
                now,
            )?)
        } else {
            None
        };
        let commit_step = transaction
            .query_opt(
                &format!("{STEP_SELECT} WHERE run_id = $1 AND step_id = $2 FOR UPDATE"),
                &[&run_id, &commit_step_id],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))
            .and_then(|row| row_to_step(&row))?;
        if commit_step.step_kind != FormalStepKind::ContributionCommit
            || commit_step.status != FormalStepStatus::Running
            || commit_step.input_sha256 != aggregate_sha256
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }

        let expected_step_kind = staged_proposal_step_kind(run.task_kind)?;
        let mut aggregate = ProposalEnvelope {
            schema_version: run.output_contract_version,
            run_id: run.run_id.clone(),
            step_id: commit_step_id.to_owned(),
            source_manifest_sha256: source_sha256.clone(),
            proposal_mode: ProposalMode::TaskBoundDirect,
            events: Vec::new(),
            cognitions: Vec::new(),
            cognition_revisions: Vec::new(),
            relationships: Vec::new(),
            temporary_knowledge: Vec::new(),
            organizations: Vec::new(),
            organization_memberships: Vec::new(),
            journals: Vec::new(),
            self_reflection: None,
        };
        let mut prepared = Vec::new();
        let mut source_binding_validation = None;
        for node in nodes {
            let step = transaction
                .query_opt(
                    &format!("{STEP_SELECT} WHERE run_id = $1 AND step_id = $2 FOR UPDATE"),
                    &[&run_id, &node.parent_step_id],
                )
                .map_err(storage)?
                .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))
                .and_then(|row| row_to_step(&row))?;
            if !matches!(
                step.status,
                FormalStepStatus::Completed | FormalStepStatus::CompletedNoop
            ) || step.output_sha256.as_deref() != Some(node.parent_output_sha256.as_str())
                || step.step_kind != expected_step_kind
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            if node.batches.is_empty() && step.status != FormalStepStatus::CompletedNoop {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            for batch in &node.batches {
                let envelope = batch.envelope();
                let source_binding = validate_source_binding(&mut transaction, &run, envelope)?;
                validate_envelope_source_refs(envelope, &source_binding.allowed_source_refs)?;
                if source_binding_validation.as_ref().is_some_and(
                    |existing: &SourceBindingValidation| {
                        existing.target_journal_binding != source_binding.target_journal_binding
                    },
                ) {
                    return Err(XingshiFormalError::new(
                        XingshiFormalErrorKind::StorageIntegrity,
                    ));
                }
                source_binding_validation = Some(source_binding);
                let has_cognition_changes =
                    !envelope.cognitions.is_empty() || !envelope.cognition_revisions.is_empty();
                if has_cognition_changes {
                    let frozen_epoch =
                        validate_direct_cognition_changes(&mut transaction, &run, &step, envelope)?;
                    if locked_cognition_epoch != Some(frozen_epoch) {
                        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                    }
                } else if step.input_sha256 != envelope.source_manifest_sha256 {
                    return Err(XingshiFormalError::new(
                        XingshiFormalErrorKind::InvalidTransition,
                    ));
                }
                if !envelope.relationships.is_empty() {
                    validate_direct_relationship_changes(&mut transaction, &run, envelope)?;
                }
                aggregate.events.extend(envelope.events.clone());
                aggregate.cognitions.extend(envelope.cognitions.clone());
                aggregate
                    .cognition_revisions
                    .extend(envelope.cognition_revisions.clone());
                aggregate
                    .relationships
                    .extend(envelope.relationships.clone());
                aggregate
                    .temporary_knowledge
                    .extend(envelope.temporary_knowledge.clone());
                aggregate
                    .organizations
                    .extend(envelope.organizations.clone());
                aggregate
                    .organization_memberships
                    .extend(envelope.organization_memberships.clone());
                aggregate.journals.extend(envelope.journals.clone());
                prepared.push(envelope.clone());
            }
        }
        if !(aggregate.events.is_empty()
            && aggregate.cognitions.is_empty()
            && aggregate.cognition_revisions.is_empty()
            && aggregate.relationships.is_empty()
            && aggregate.temporary_knowledge.is_empty()
            && aggregate.organizations.is_empty()
            && aggregate.organization_memberships.is_empty()
            && aggregate.journals.is_empty())
        {
            validate_task_envelope(&run, &aggregate)?;
            validate_cross_stage_uniqueness(&aggregate)?;
            if !matches!(
                run.task_kind,
                FormalTaskKind::DailyEvent
                    | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
                    | FormalTaskKind::DailyRelationshipAndOrganization
            ) {
                validate_target_journal_proposal(
                    &run,
                    &aggregate,
                    &source_binding_validation
                        .as_ref()
                        .ok_or_else(integrity_error)?
                        .target_journal_binding,
                )?;
            }
        }

        let mut row_counts = proposal_row_counts(&aggregate);
        row_counts.retain(|_, count| *count > 0);
        let commit_sha256 = canonical_sha256(&(
            &commit_id,
            &run_id,
            commit_step_id,
            &aggregate_sha256,
            &row_counts,
        ))?;
        let row_counts_json = serde_json::to_string(&row_counts)
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.commit_receipts
                 (commit_id, run_id, step_id, output_sha256, row_counts_json,
                  commit_sha256, committed_at_unix_ms)
                 VALUES ($1, $2, $3, $4, ($5::text)::jsonb, $6, $7)",
                &[
                    &commit_id,
                    &run_id,
                    &commit_step_id,
                    &aggregate_sha256,
                    &row_counts_json,
                    &commit_sha256,
                    &now,
                ],
            )
            .map_err(database)?;
        stage_formal_commit_payloads(
            &mut transaction,
            &run,
            &commit_id,
            &prepared,
            locked_cognition_epoch,
            now,
        )?;
        // Keep the queue row free for heartbeats during validation and staging.
        // This final shared lock fences takeover until this transaction commits.
        if let Some(fence) = fence {
            validate_execution_lease_fence(&mut transaction, &run, fence, now)?;
        }
        transaction.commit().map_err(storage)?;
        Ok(CommitReceipt {
            commit_id,
            run_id,
            step_id: commit_step_id.to_owned(),
            output_sha256: aggregate_sha256,
            row_counts,
            commit_sha256,
            committed_at_unix_ms: now_unix_ms,
        })
    }

    pub fn finalize_run(
        &self,
        run_id: &str,
        status: FormalRunStatus,
        result: Value,
        now_unix_ms: u64,
    ) -> Result<FormalRunReceipt, XingshiFormalError> {
        self.finalize_run_inner(run_id, status, result, None, now_unix_ms)
    }

    pub fn finalize_run_fenced(
        &self,
        run_id: &str,
        status: FormalRunStatus,
        result: Value,
        fence: &FormalExecutionLeaseFence,
        now_unix_ms: u64,
    ) -> Result<FormalRunReceipt, XingshiFormalError> {
        self.finalize_run_inner(run_id, status, result, Some(fence), now_unix_ms)
    }

    fn finalize_run_inner(
        &self,
        run_id: &str,
        status: FormalRunStatus,
        result: Value,
        fence: Option<&FormalExecutionLeaseFence>,
        now_unix_ms: u64,
    ) -> Result<FormalRunReceipt, XingshiFormalError> {
        validate_identifier(run_id)?;
        if !matches!(
            status,
            FormalRunStatus::Completed | FormalRunStatus::CompletedNoop
        ) || now_unix_ms == 0
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let result_sha256 = canonical_sha256(&result)?;
        let now = to_i64(now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let preview = transaction
            .query_opt(&format!("{RUN_SELECT} WHERE run_id = $1"), &[&run_id])
            .map_err(storage)?
            .as_ref()
            .map(row_to_run)
            .transpose()?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        let period_lock_key = format!(
            "xingshi-formal-period:{}:{}:{}",
            preview.workspace_id,
            preview.task_kind.as_str(),
            preview.period_key
        );
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
                &[&period_lock_key],
            )
            .map_err(storage)?;
        let period_head_run_id = transaction
            .query_opt(
                "SELECT head_run_id
                 FROM yichen_xingshi.formal_period_heads
                 WHERE workspace_id = $1 AND task_kind = $2 AND period_key = $3
                 FOR UPDATE",
                &[
                    &preview.workspace_id,
                    &preview.task_kind.as_str(),
                    &preview.period_key,
                ],
            )
            .map_err(storage)?
            .map(|row| row.get::<_, String>("head_run_id"))
            .ok_or_else(integrity_error)?;
        let run = lock_run_record(&mut transaction, run_id)?;
        if let Some(fence) = fence {
            validate_execution_lease_fence(&mut transaction, &run, fence, now)?;
            if fence.step_kind != FormalStepKind::Finalize {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
        }
        let run_status = run.status;
        if matches!(
            run_status,
            FormalRunStatus::Completed | FormalRunStatus::CompletedNoop
        ) {
            let receipt = load_run_receipt(&mut transaction, run_id)?
                .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
            if receipt.status != status || receipt.result_sha256 != result_sha256 {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            transaction.commit().map_err(storage)?;
            return Ok(receipt);
        }
        if run_status == FormalRunStatus::Cancelled {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let expected_head_run_id = match run.supersession_kind {
            Some(
                FormalRunSupersessionKind::LateAmendment
                | FormalRunSupersessionKind::ManualRerun
                | FormalRunSupersessionKind::CancelledRerun,
            ) => run
                .supersedes_run_id
                .as_deref()
                .ok_or_else(integrity_error)?,
            None => run.run_id.as_str(),
        };
        if period_head_run_id != expected_head_run_id {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        apply_staged_formal_commits(&mut transaction, &run, now)?;
        let finalize_step_id = validate_finalize_matrix(&mut transaction, &run, status)?;
        let barrier_rows = transaction
            .query(
                "SELECT barrier_id, barrier_kind, status, evidence_sha256
                 FROM yichen_xingshi.formal_barriers
                 WHERE run_id = $1 ORDER BY barrier_id",
                &[&run_id],
            )
            .map_err(storage)?;
        let mut barrier_summary = serde_json::Map::new();
        for row in barrier_rows {
            barrier_summary.insert(
                row.get::<_, String>("barrier_id"),
                json!({
                    "kind": row.get::<_, String>("barrier_kind"),
                    "status": row.get::<_, String>("status"),
                    "evidence_sha256": row.get::<_, String>("evidence_sha256"),
                }),
            );
        }
        let commit_ids = transaction
            .query(
                "SELECT commit_id FROM yichen_xingshi.commit_receipts
                 WHERE run_id = $1 ORDER BY commit_id",
                &[&run_id],
            )
            .map_err(storage)?
            .into_iter()
            .map(|row| row.get::<_, String>(0))
            .collect::<Vec<_>>();
        let barrier_summary = Value::Object(barrier_summary);
        let receipt_id = format!(
            "xreceipt_{}",
            sha256_parts(&[run_id, status.as_str(), &result_sha256])
        );
        let barrier_json = serde_json::to_string(&barrier_summary)
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
        let commit_ids_json = serde_json::to_string(&commit_ids)
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
        let result_json = serde_json::to_string(&result)
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.run_receipts
                 (receipt_id, run_id, status, barrier_summary_json, commit_ids_json,
                  result_json, result_sha256, completed_at_unix_ms)
                 VALUES
                 ($1, $2, $3, ($4::text)::jsonb, ($5::text)::jsonb,
                  ($6::text)::jsonb, $7, $8)",
                &[
                    &receipt_id,
                    &run_id,
                    &status.as_str(),
                    &barrier_json,
                    &commit_ids_json,
                    &result_json,
                    &result_sha256,
                    &now,
                ],
            )
            .map_err(database)?;
        activate_formal_source_progress(
            &mut transaction,
            &run,
            status,
            &result_json,
            &result_sha256,
            now,
        )?;
        let finalized_step = transaction
            .execute(
                "UPDATE yichen_xingshi.formal_steps SET
                 status = 'completed', output_sha256 = $3,
                 output_artifact_ref = $4, error_code = NULL,
                 finished_at_unix_ms = $5
                 WHERE run_id = $1 AND step_id = $2
                   AND step_kind = 'finalize' AND status = 'running'",
                &[
                    &run_id,
                    &finalize_step_id,
                    &result_sha256,
                    &receipt_id,
                    &now,
                ],
            )
            .map_err(storage)?;
        if finalized_step != 1 {
            return Err(integrity_error());
        }
        touch_run(&mut transaction, run_id, status, None, now)?;
        if run.supersession_kind.is_some() {
            let advanced = transaction
                .execute(
                    "UPDATE yichen_xingshi.formal_period_heads SET
                     head_run_id = $4, head_generation = $5,
                     revision = revision + 1, updated_at_unix_ms = $6
                     WHERE workspace_id = $1 AND task_kind = $2 AND period_key = $3
                       AND head_run_id = $7",
                    &[
                        &run.workspace_id,
                        &run.task_kind.as_str(),
                        &run.period_key,
                        &run.run_id,
                        &to_i64(run.generation)?,
                        &now,
                        &expected_head_run_id,
                    ],
                )
                .map_err(storage)?;
            if advanced != 1 {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            // Once the successor owns the period head, the predecessor cannot
            // successfully finalize again. Remove only its unapplied staging;
            // this remains atomic with the head advance.
            discard_staged_formal_commit_payloads(&mut transaction, expected_head_run_id)?;
            // Keep the blocked failure visible until its successor really
            // completes; only then does it become terminal history.
            transaction
                .execute(
                    "UPDATE yichen_xingshi.formal_steps AS step SET
                     status = 'cancelled',
                     error_code = COALESCE(step.error_code, 'superseded_by_new_generation'),
                     finished_at_unix_ms = COALESCE(step.finished_at_unix_ms, $2)
                     FROM yichen_xingshi.formal_runs AS superseded
                     WHERE superseded.run_id = $1
                       AND superseded.status = 'blocked'
                       AND step.run_id = superseded.run_id
                       AND step.status IN ('pending', 'running', 'blocked')",
                    &[&expected_head_run_id, &now],
                )
                .map_err(storage)?;
            transaction
                .execute(
                    "UPDATE yichen_xingshi.formal_runs SET
                     status = 'cancelled',
                     error_code = COALESCE(error_code, 'superseded_by_new_generation'),
                     revision = revision + 1,
                     updated_at_unix_ms = GREATEST(updated_at_unix_ms + 1, $2)
                     WHERE run_id = $1 AND status = 'blocked'",
                    &[&expected_head_run_id, &now],
                )
                .map_err(storage)?;
        }
        transaction.commit().map_err(storage)?;
        Ok(FormalRunReceipt {
            receipt_id,
            run_id: run_id.to_owned(),
            status,
            barrier_summary,
            commit_ids,
            result,
            result_sha256,
            completed_at_unix_ms: now_unix_ms,
        })
    }

    pub fn resolve_runtime_identity(
        &self,
        request: &RuntimeIdentityResolveRequest,
    ) -> Result<Option<RuntimeIdentityResolution>, XingshiFormalError> {
        self.lookup_runtime_identity(request)?.into_resolution()
    }

    pub fn lookup_runtime_identity(
        &self,
        request: &RuntimeIdentityResolveRequest,
    ) -> Result<RuntimeIdentityLookup, XingshiFormalError> {
        let account_keys = Self::runtime_identity_request_account_keys(request)?;
        let mut client = self.client()?;
        Self::lookup_runtime_identity_with_client(&mut *client, request, account_keys)
    }

    pub fn try_resolve_runtime_identity(
        &self,
        request: &RuntimeIdentityResolveRequest,
    ) -> Result<Option<RuntimeIdentityResolution>, XingshiFormalError> {
        let account_keys = Self::runtime_identity_request_account_keys(request)?;
        let mut client = self.client.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => {
                XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable)
            }
            std::sync::TryLockError::Poisoned(_) => integrity_error(),
        })?;
        if client.is_closed() {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::StorageUnavailable,
            ));
        }
        let mut transaction = client.transaction().map_err(storage)?;
        transaction
            .batch_execute("SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='100ms'")
            .map_err(storage)?;
        let result =
            Self::lookup_runtime_identity_with_client(&mut transaction, request, account_keys)?;
        transaction.commit().map_err(storage)?;
        result.into_resolution()
    }

    pub(crate) fn runtime_identity_request_account_keys(
        request: &RuntimeIdentityResolveRequest,
    ) -> Result<BTreeMap<String, String>, XingshiFormalError> {
        validate_identifier(&request.workspace_id)?;
        validate_runtime_identity_component(&request.ingress_domain, 128)?;
        validate_runtime_identity_component(&request.stable_endpoint, 2_048)?;
        validate_runtime_identity_component(&request.channel_account_id, 2_048)?;
        let exact_key = runtime_identity_account_key(
            &request.ingress_domain,
            &request.stable_endpoint,
            &request.channel_account_id,
        )?;
        let mut keys = BTreeMap::from([(exact_key, request.channel_account_id.clone())]);
        if let Some(account_id) = crate::channel_identities::static_qq_account_id(
            &request.ingress_domain,
            &request.stable_endpoint,
            &request.channel_account_id,
        ) {
            keys.insert(
                runtime_identity_account_key("external_channel", "qq", &account_id)?,
                account_id,
            );
        } else if request.ingress_domain == "external_channel" && request.stable_endpoint == "qq" {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest));
        }
        Ok(keys)
    }

    pub(crate) fn lookup_runtime_identity_with_client(
        client: &mut impl postgres::GenericClient,
        request: &RuntimeIdentityResolveRequest,
        account_keys: BTreeMap<String, String>,
    ) -> Result<RuntimeIdentityLookup, XingshiFormalError> {
        let mut rows = client
            .query(
                "SELECT relationship.*,
                        binding.account_key, binding.account_value,
                        CASE WHEN relationship.person_id = $3 OR relationship.record_id = $3
                            THEN to_jsonb(relationship) END AS beichen_self_row
                 FROM yichen_xingshi.relationship_account_bindings AS binding
                 JOIN yichen_xingshi.relationship_records AS relationship
                   ON relationship.workspace_id = binding.workspace_id
                  AND relationship.record_id = binding.record_id
                  AND relationship.person_id = binding.person_id
                 JOIN yichen_xingshi.relationship_person_identity_registry AS identity
                   ON identity.workspace_id = relationship.workspace_id
                  AND identity.person_id = relationship.person_id
                  AND identity.lifecycle_status = 'active'
                 WHERE binding.workspace_id = $1 AND binding.account_key = ANY($2)
                 ORDER BY relationship.record_id, binding.account_key
                 LIMIT 3",
                &[&request.workspace_id, &account_keys.keys().cloned().collect::<Vec<_>>(),
                    &crate::BEICHEN_SELF_PERSON_ID],
            )
            .map_err(storage)?;
        if rows.len() > account_keys.len() {
            return Err(integrity_error());
        }
        let mut candidates = BTreeSet::new();
        let mut revision = 1;
        for row in &rows {
            if let Some(self_row) = row.get::<_, Option<Value>>("beichen_self_row") {
                crate::self_identity::validate_current_row(
                    &request.workspace_id, row.get::<_, &str>("person_id"), &self_row,
                )?;
            }
            let key = row.get::<_, String>("account_key");
            let value = row.get::<_, String>("account_value");
            let profile = row_to_runtime_relationship(row.clone())?;
            if account_keys.get(&key) != Some(&value)
                || profile.channel_identity_index.get(&key) != Some(&value)
            {
                return Err(integrity_error());
            }
            candidates.insert(profile.person_id);
            revision = revision.max(profile.revision);
        }
        if candidates.len() > 1 {
            return Ok(RuntimeIdentityLookup::Conflict {
                candidate_person_ids: candidates.into_iter().collect(),
                revision,
            });
        }
        let Some(row) = rows.pop() else {
            return Ok(RuntimeIdentityLookup::Unresolved);
        };
        let permission_group_id = row
            .get::<_, Option<String>>("permission_group_id")
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(integrity_error)?;
        Ok(RuntimeIdentityLookup::Resolved(RuntimeIdentityResolution {
            account_key: row.get("account_key"),
            record_id: row.get("record_id"),
            person_id: row.get("person_id"),
            permission_group_id,
            revision: to_u64(row.get::<_, i64>("revision"))?,
            person_profile: Some(row_to_runtime_relationship(row)?),
        }))
    }

    pub fn read_runtime_projection(
        &self,
        request: &RuntimeReadRequest,
    ) -> Result<RuntimeReadProjection, XingshiFormalError> {
        validate_runtime_read_request(request)?;
        let lexical_terms = lexical_query_terms(&request.query_text);
        let lexical_terms_json =
            serde_json::to_string(&lexical_terms).map_err(|_| integrity_error())?;
        let fast_limit = i64::from(request.fast_map_limit) + 1;
        let mut client = self.client_for_read()?;
        let fast_rows = client
            .query(
                "SELECT cognition_id, short_summary, tags_json::text AS tags_json_text,
                        domain, action_hint, cognition_revision
                 FROM yichen_xingshi.cognition_fast_map
                 WHERE workspace_id = $1
                   AND EXISTS (
                       SELECT 1
                       FROM jsonb_array_elements_text(($2::text)::jsonb) AS query_term(value)
                       WHERE position(query_term.value in lower(short_summary)) > 0
                          OR position(query_term.value in lower(domain)) > 0
                          OR position(query_term.value in lower(action_hint)) > 0
                          OR EXISTS (
                              SELECT 1
                              FROM jsonb_array_elements_text(tags_json) AS tag(value)
                              WHERE position(query_term.value in lower(tag.value)) > 0
                          )
                   )
                 ORDER BY
                   (
                       SELECT COALESCE(sum(
                           CASE
                             WHEN lower(short_summary) = query_term.value THEN 8
                             WHEN lower(domain) = query_term.value THEN 6
                             WHEN EXISTS (
                                 SELECT 1
                                 FROM jsonb_array_elements_text(tags_json) AS tag(value)
                                 WHERE lower(tag.value) = query_term.value
                             ) THEN 5
                             WHEN position(query_term.value in lower(short_summary)) > 0 THEN 3
                             WHEN position(query_term.value in lower(domain)) > 0 THEN 2
                             WHEN position(query_term.value in lower(action_hint)) > 0 THEN 1
                             ELSE 0
                           END
                       ), 0)
                       FROM jsonb_array_elements_text(($2::text)::jsonb) AS query_term(value)
                   ) DESC,
                   cognition_id
                 LIMIT $3",
                &[&request.workspace_id, &lexical_terms_json, &fast_limit],
            )
            .map_err(storage)?;
        let mut truncated = fast_rows.len() > request.fast_map_limit as usize;
        let fast_candidates = fast_rows
            .into_iter()
            .take(request.fast_map_limit as usize)
            .map(row_to_runtime_fast_map)
            .collect::<Result<Vec<_>, _>>()?;
        let mut fast_map_hits = Vec::new();
        // The legacy wire field remains empty. Sender profiles are resolved
        // only by the exact account identity operation, never message text.
        let relationship_hits = Vec::new();
        for hit in fast_candidates {
            fast_map_hits.push(hit);
            if runtime_projection_output_bytes(&fast_map_hits, &relationship_hits)?
                > request.max_output_bytes as usize
            {
                fast_map_hits.pop();
                truncated = true;
                break;
            }
        }
        let output_bytes = runtime_projection_output_bytes(&fast_map_hits, &relationship_hits)?;
        Ok(RuntimeReadProjection {
            fast_map_hits,
            relationship_hits,
            output_bytes: u32::try_from(output_bytes).map_err(|_| integrity_error())?,
            truncated,
        })
    }

    pub fn get_relationship_by_person_id(
        &self,
        workspace_id: &str,
        person_id: &str,
    ) -> Result<Option<RuntimeRelationshipHit>, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        validate_identifier(person_id)?;
        let mut client = self.client_for_read()?;
        let mut rows = client
            .query(
                "SELECT record_id, person_id, objective_identity_attributes_json,
                        channel_identity_index_json, channel_identities_json,
                        objective_relationships_json,
                        subjective_relationships_json,
                        subjective_affinity,
                        knowledge_and_experiences_json,
                        long_term_summary, temporary_notes,
                        person_relationships_json, permission_group_id,
                        occurred_week, revision
                 FROM yichen_xingshi.relationship_records
                 WHERE workspace_id = $1 AND person_id = $2
                 ORDER BY record_id
                 LIMIT 2",
                &[&workspace_id, &person_id],
            )
            .map_err(storage)?;
        if rows.len() > 1 {
            return Err(integrity_error());
        }
        rows.pop().map(row_to_runtime_relationship).transpose()
    }

    /// Freeze formal targets in one host-only, read-only repeatable snapshot.
    /// The caller accumulates its final relationship artifact under the same
    /// byte bound as the table artifact. This is one-time O(n) preparation, not
    /// an end-to-end streaming model request.
    pub fn freeze_formal_task_targets<E>(
        &self,
        workspace_id: &str,
        task_kind: FormalTaskKind,
        external_accounts: &[FormalRelationshipAccountFreezeRequest],
        mut consume_relationship: impl FnMut(FormalRelationshipSnapshotEntry) -> Result<(), E>,
    ) -> Result<Option<Value>, E>
    where
        E: From<XingshiFormalError>,
    {
        validate_identifier(workspace_id).map_err(E::from)?;
        let datasets: &[(&str, &str)] = match task_kind {
            FormalTaskKind::DailyEvent => &[("events", "daily_events")],
            FormalTaskKind::DailyCognitionAndTemporaryKnowledge => {
                &[("temporary_knowledge", "temporary_knowledge")]
            }
            FormalTaskKind::DailyRelationshipAndOrganization => &[
                ("organizations", "social_organizations"),
                ("organization_memberships", "social_organization_memberships"),
            ],
            _ => return Ok(None),
        };
        if task_kind != FormalTaskKind::DailyRelationshipAndOrganization
            && !external_accounts.is_empty()
        {
            return Err(E::from(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            )));
        }
        let mut client = self.client_for_read().map_err(E::from)?;
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .map_err(storage)
            .map_err(E::from)?;
        let mut tables = serde_json::Map::new();
        for (collection, _) in datasets {
            tables.insert((*collection).to_owned(), json!([]));
        }
        let mut artifact_bytes = formal_target_artifact_json_size(&Value::Object(tables.clone()))
            .map_err(E::from)?;
        for (collection, dataset) in datasets {
            let rows = freeze_formal_target_table(
                &mut transaction,
                workspace_id,
                dataset,
                &mut artifact_bytes,
            )
            .map_err(E::from)?;
            tables.insert((*collection).to_owned(), Value::Array(rows));
        }
        if task_kind == FormalTaskKind::DailyRelationshipAndOrganization {
            {
                let mut rows = transaction
                    .query_raw(
                        "SELECT record_id, person_id, objective_identity_attributes_json,
                                channel_identity_index_json, channel_identities_json,
                                objective_relationships_json, subjective_relationships_json,
                                subjective_affinity, knowledge_and_experiences_json,
                                long_term_summary, temporary_notes, person_relationships_json,
                                permission_group_id, occurred_week, revision
                         FROM yichen_xingshi.relationship_records
                         WHERE workspace_id = $1 ORDER BY record_id",
                        std::iter::once(&workspace_id),
                    )
                    .map_err(storage)
                    .map_err(E::from)?;
                while let Some(row) = rows.next().map_err(storage).map_err(E::from)? {
                    consume_relationship(FormalRelationshipSnapshotEntry::CurrentRecord(
                        row_to_runtime_relationship(row).map_err(E::from)?,
                    ))?;
                }
            }
            for (request_index, account) in external_accounts.iter().enumerate() {
                let matches = relationship_candidates_for_external_account_in_snapshot(
                    &mut transaction,
                    workspace_id,
                    account,
                )
                .map_err(E::from)?;
                consume_relationship(FormalRelationshipSnapshotEntry::ExternalAccount {
                    request_index,
                    matches,
                })?;
            }
        }
        let tables = Value::Object(tables);
        if formal_target_artifact_json_size(&tables).map_err(E::from)? != artifact_bytes {
            return Err(E::from(integrity_error()));
        }
        transaction.commit().map_err(storage).map_err(E::from)?;
        Ok(Some(tables))
    }

    pub fn first_formal_memory_at_unix_ms(&self, workspace_id: &str) -> Result<Option<u64>, XingshiFormalError> {
        let mut client = self.client_for_read()?;
        crate::first_formal_memory_at_unix_ms(&mut *client, workspace_id)
    }

    pub fn relationship_candidates_for_external_account(
        &self,
        workspace_id: &str,
        account_key: &str,
        account_value: &str,
        observed_names: &[String],
        max_name_candidates: u32,
    ) -> Result<RelationshipCandidateMatches, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        validate_identifier(account_key)?;
        validate_external_identity_component(account_value)?;
        if max_name_candidates == 0 || max_name_candidates > 32 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let mut names = observed_names
            .iter()
            .map(|value| value.trim().to_lowercase())
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        if names.len() > 48 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        names.sort();
        names.dedup();
        for name in &names {
            validate_text(name, false, 2_048)?;
        }

        let mut client = self.client()?;
        let mut exact_rows = client
            .query(
                "SELECT relationship.record_id, relationship.person_id,
                        relationship.objective_identity_attributes_json,
                        relationship.channel_identity_index_json, relationship.channel_identities_json,
                        relationship.objective_relationships_json,
                        relationship.subjective_relationships_json,
                        relationship.subjective_affinity,
                        relationship.knowledge_and_experiences_json,
                        relationship.long_term_summary,
                        relationship.temporary_notes,
                        relationship.person_relationships_json,
                        relationship.permission_group_id,
                        relationship.occurred_week, relationship.revision,
                        binding.account_value
                 FROM yichen_xingshi.relationship_account_bindings AS binding
                 JOIN yichen_xingshi.relationship_records AS relationship
                   ON relationship.workspace_id = binding.workspace_id
                  AND relationship.record_id = binding.record_id
                  AND relationship.person_id = binding.person_id
                 WHERE binding.workspace_id = $1 AND binding.account_key = $2
                 ORDER BY relationship.record_id
                 LIMIT 2",
                &[&workspace_id, &account_key],
            )
            .map_err(storage)?;
        if exact_rows.len() > 1 {
            return Err(integrity_error());
        }
        if let Some(row) = exact_rows.pop() {
            if row.get::<_, String>("account_value") != account_value {
                return Err(integrity_error());
            }
            let record_id = row.get::<_, String>("record_id");
            return Ok(RelationshipCandidateMatches {
                exact_account_record_id: Some(record_id),
                records: vec![row_to_runtime_relationship(row)?],
            });
        }

        let mut transaction = client.transaction().map_err(storage)?;
        let mut embedded_rows = transaction
            .query(
                "SELECT record_id, person_id, objective_identity_attributes_json,
                        channel_identity_index_json, channel_identities_json,
                        objective_relationships_json,
                        subjective_relationships_json,
                        subjective_affinity,
                        knowledge_and_experiences_json,
                        long_term_summary, temporary_notes,
                        person_relationships_json, permission_group_id,
                        occurred_week, revision,
                        updated_at_unix_ms
                 FROM yichen_xingshi.relationship_records
                 WHERE workspace_id = $1 AND channel_identity_index_json ? $2
                 ORDER BY record_id
                 LIMIT 3
                 FOR UPDATE",
                &[&workspace_id, &account_key],
            )
            .map_err(storage)?;
        if embedded_rows.len() > 1 {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        if let Some(row) = embedded_rows.pop() {
            let record = row_to_runtime_relationship(row.clone())?;
            if record
                .channel_identity_index
                .get(account_key)
                .map(String::as_str)
                != Some(account_value)
            {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            let updated_at_unix_ms = row.get::<_, i64>("updated_at_unix_ms");
            let repaired = transaction
                .execute(
                    "INSERT INTO yichen_xingshi.relationship_account_bindings
                     (workspace_id, account_key, account_value, record_id, person_id,
                      created_at_unix_ms, updated_at_unix_ms)
                     VALUES ($1, $2, $3, $4, $5, $6, $6)
                     ON CONFLICT (workspace_id, account_key) DO UPDATE
                     SET updated_at_unix_ms = GREATEST(
                         yichen_xingshi.relationship_account_bindings.updated_at_unix_ms,
                         EXCLUDED.updated_at_unix_ms
                     )
                     WHERE yichen_xingshi.relationship_account_bindings.account_value
                               = EXCLUDED.account_value
                       AND yichen_xingshi.relationship_account_bindings.record_id
                               = EXCLUDED.record_id
                       AND yichen_xingshi.relationship_account_bindings.person_id
                               = EXCLUDED.person_id",
                    &[
                        &workspace_id,
                        &account_key,
                        &account_value,
                        &record.record_id,
                        &record.person_id,
                        &updated_at_unix_ms,
                    ],
                )
                .map_err(storage)?;
            if repaired != 1 {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            transaction.commit().map_err(storage)?;
            return Ok(RelationshipCandidateMatches {
                exact_account_record_id: Some(record.record_id.clone()),
                records: vec![record],
            });
        }
        transaction.commit().map_err(storage)?;
        if names.is_empty() {
            return Ok(RelationshipCandidateMatches {
                exact_account_record_id: None,
                records: Vec::new(),
            });
        }

        let limit = i64::from(max_name_candidates) + 1;
        let rows = client
            .query(
                "SELECT record_id, person_id, objective_identity_attributes_json,
                        channel_identity_index_json, channel_identities_json,
                        objective_relationships_json,
                        subjective_relationships_json,
                        subjective_affinity,
                        knowledge_and_experiences_json,
                        long_term_summary, temporary_notes,
                        person_relationships_json, permission_group_id,
                        occurred_week, revision
                 FROM yichen_xingshi.relationship_records
                 WHERE workspace_id = $1
                   AND objective_identity_attributes_json ->> 'real_name' IS NOT NULL
                   AND lower(objective_identity_attributes_json ->> 'real_name') = ANY($2)
                 ORDER BY record_id
                 LIMIT $3",
                &[&workspace_id, &names, &limit],
            )
            .map_err(storage)?;
        if rows.len() > max_name_candidates as usize {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        Ok(RelationshipCandidateMatches {
            exact_account_record_id: None,
            records: rows
                .into_iter()
                .map(row_to_runtime_relationship)
                .collect::<Result<Vec<_>, _>>()?,
        })
    }

    pub fn get_cognition_at_revision(
        &self,
        request: &RuntimeCognitionReadRequest,
    ) -> Result<Option<RuntimeCognitionRecord>, XingshiFormalError> {
        validate_identifier(&request.workspace_id)?;
        validate_identifier(&request.cognition_id)?;
        validate_identifier(&request.actor_id)?;
        validate_identifier(&request.source_id)?;
        if request.revision == 0 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let revision = to_i64(request.revision)?;
        let mut client = self.client_for_read()?;
        client
            .query_opt(
                "SELECT cognition_id, content, notes, score,
                        tags_json::text AS tags_json_text,
                        short_summary, domain, action_hint, revision,
                        created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.cognition_records
                 WHERE workspace_id = $1 AND cognition_id = $2 AND revision = $3",
                &[&request.workspace_id, &request.cognition_id, &revision],
            )
            .map_err(storage)?
            .map(|row| row_to_runtime_cognition(&row))
            .transpose()
    }

    pub fn get_cognition_chunk(
        &self,
        request: &RuntimeCognitionChunkRequest,
    ) -> Result<Value, XingshiFormalError> {
        validate_identifier(&request.workspace_id)?;
        validate_identifier(&request.cognition_id)?;
        validate_chunk_bounds(
            request.revision,
            request.byte_offset,
            request.max_output_bytes,
        )?;
        let record = self
            .get_cognition_at_revision(&RuntimeCognitionReadRequest {
                workspace_id: request.workspace_id.clone(),
                cognition_id: request.cognition_id.clone(),
                revision: request.revision,
                actor_id: "beichen".to_owned(),
                source_id: "xingshi.cognition.get".to_owned(),
            })?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        let mut record = serde_json::to_value(record).map_err(|_| integrity_error())?;
        publicize_content_record(&mut record)?;
        let mut response =
            chunk_canonical_value(&record, request.byte_offset, request.max_output_bytes)?;
        let object = response.as_object_mut().ok_or_else(integrity_error)?;
        object.insert(
            "cognition_id".to_owned(),
            Value::String(request.cognition_id.clone()),
        );
        object.insert("revision".to_owned(), json!(request.revision));
        Ok(response)
    }

    pub fn query_business(
        &self,
        request: &RuntimeBusinessQueryRequest,
    ) -> Result<Value, XingshiFormalError> {
        self.query_business_with_projection(request, false, false)
    }

    /// Ordinary model recall omits pure operational records before pagination.
    /// Human table views and formal-task source selection retain their data.
    pub fn query_business_for_model(
        &self,
        request: &RuntimeBusinessQueryRequest,
    ) -> Result<Value, XingshiFormalError> {
        self.query_business_with_projection(request, false, true)
    }

    /// Model recall pins the contiguous M01 admission boundary, not event time.
    /// New arrivals (including backdated memories) cannot enter an older walk.
    /// This is an insertion snapshot, not a freeze of subsequent content edits.
    pub fn query_business_for_model_with_cursor(
        &self,
        request: &RuntimeBusinessQueryRequest,
        cursor: Option<&str>,
    ) -> Result<Value, XingshiFormalError> {
        self.query_business_for_model_with_source_path(request, cursor, None)
    }

    pub fn query_business_for_model_with_source_path(
        &self,
        request: &RuntimeBusinessQueryRequest,
        cursor: Option<&str>,
        source_path: Option<&FormalMemoryRecallSourcePath>,
    ) -> Result<Value, XingshiFormalError> {
        request.validate()?;
        if !matches!(
            request.dataset.as_str(),
            "formal_memory" | "formal_memory_dialogue"
        ) {
            if cursor.is_some() || source_path.is_some() {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidRequest,
                ));
            }
            return self.query_business_for_model(request);
        }
        if request.offset != 0 {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::InvalidRequest,
                "xingshi.formal_memory.recall_requires_cursor_not_offset",
            ));
        }
        let path_filter = source_path
            .map(|path| {
                path.validate()?;
                serde_json::to_value(path).map_err(|_| integrity_error())
            })
            .transpose()?;
        let position = cursor
            .map(|value| FormalRecallCursor::parse(value, request, source_path))
            .transpose()?;
        let mut client = self.client_for_read()?;
        let current_high = client.query_opt(
            "SELECT highest_contiguous_origin_m01_seq FROM yichen_xingshi.formal_memory_m01_watermarks WHERE workspace_id = $1",
            &[&request.workspace_id],
        ).map_err(storage)?.map(|row| to_u64(row.get::<_, i64>(0))).transpose()?.unwrap_or(0);
        if position
            .as_ref()
            .is_some_and(|value| value.high_watermark > current_high)
        {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::Conflict,
                "xingshi.formal_memory.recall_snapshot_unavailable",
            ));
        }
        let high = position
            .as_ref()
            .map_or(current_high, |value| value.high_watermark);
        let before = position
            .as_ref()
            .map(|value| value.before_seq)
            .map(to_i64)
            .transpose()?;
        let query = format!(
            "SELECT * FROM ({}) AS recalled
             WHERE origin_m01_seq <= $6 AND ($7::bigint IS NULL OR origin_m01_seq < $7)
               AND ($8::jsonb IS NULL OR recalled.recall_source_path @> $8)
               AND NOT EXISTS (SELECT 1 FROM yichen_xingshi.restore_row_errors AS error
                 WHERE error.workspace_id = $1 AND error.table_name = 'formal_memory_records'
                   AND error.target_key_json ->> 'memory_id' IN (recalled.record_id, recalled.physical_memory_id))
             ORDER BY origin_m01_seq DESC LIMIT $3 OFFSET $4",
            formal_memory_listing_rows_query(&request.dataset),
        );
        // The public search term is a literal phrase, not an ILIKE pattern.
        let phrase = request.query_text.as_deref().map(|value| {
            value.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
        });
        let mut rows = client
            .query(
                &query,
                &[
                    &request.workspace_id,
                    &phrase,
                    &(i64::from(request.limit) + 1),
                    &0_i64,
                    &true,
                    &to_i64(high)?,
                    &before,
                    &path_filter,
                ],
            )
            .map_err(storage)?
            .into_iter()
            .map(|row| {
                let source_path: FormalMemoryPathZone = serde_json::from_value(
                    row.try_get("recall_source_path").map_err(storage)?,
                ).map_err(|_| integrity_error())?;
                let channel_label = format!(
                    "{} / {}", source_path.ingress_domain, source_path.stable_endpoint,
                ).chars().take(512).collect::<String>();
                Ok(json!({
                    "record_id": row.get::<_, String>("record_id"),
                    "read_dataset": "formal_memory",
                    "memory_kind": row.get::<_, String>("memory_kind"),
                    "content_preview": row.get::<_, String>("content_preview"),
                    "content_preview_truncated": row.get::<_, bool>("content_preview_truncated"),
                    "source_channel": channel_label,
                    "source_activity_scope": source_path.activity_scope,
                    "source_path": source_path,
                    "sender_label": row.get::<_, Option<String>>("sender_label"),
                    "memory_type": row.get::<_, Option<String>>("memory_type"),
                    "memory_status": row.get::<_, Option<String>>("memory_status"),
                    "importance": row.get::<_, i16>("importance"),
                    "is_core": row.get::<_, bool>("is_core"),
                    "source_thread_id": row.get::<_, Option<String>>("source_thread_id"),
                    "experienced_at_unix_ms": to_u64(row.get("experienced_at_unix_ms"))?,
                    "origin_m01_seq": to_u64(row.get::<_, i64>("origin_m01_seq"))?,
                    "revision": to_u64(row.get("revision"))?,
                    "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                }))
            })
            .collect::<Result<Vec<_>, XingshiFormalError>>()?;
        let restore_error_count = to_u64(client.query_one(
            "SELECT count(*) FROM yichen_xingshi.restore_row_errors WHERE workspace_id = $1 AND table_name = 'formal_memory_records'",
            &[&request.workspace_id],
        ).map_err(storage)?.get::<_, i64>(0))?;
        finalize_business_query_rows(&mut rows, false)?;
        bounded_formal_recall_response(request, rows, high, restore_error_count, source_path)
    }

    /// Strict desktop table page.  Unlike the model-oriented bounded query,
    /// this contract returns exact page metadata for a page-size/page-number UI
    /// and refuses to silently shrink a page when one complete record exceeds
    /// the selected byte budget.
    pub fn query_business_page(
        &self,
        request: &RuntimeBusinessQueryRequest,
    ) -> Result<Value, XingshiFormalError> {
        validate_business_query_request(request)?;
        if request.dataset == "formal_memory_context"
            || request.offset % u64::from(request.limit) != 0
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let total = {
            let mut client = self.client_for_read()?;
            count_business_logical_rows(&mut client, request)?
        };
        if total > MAX_JAVASCRIPT_SAFE_INTEGER {
            return Err(integrity_error());
        }
        if (total == 0 && request.offset != 0) || (total > 0 && request.offset >= total) {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::InvalidRequest,
                "xingshi.formal.business_page_offset_out_of_range",
            ));
        }
        let mut response = self.query_business(request)?;
        let object = response.as_object_mut().ok_or_else(integrity_error)?;
        let records = object
            .get("records")
            .and_then(Value::as_array)
            .ok_or_else(integrity_error)?;
        let expected_records = total
            .saturating_sub(request.offset)
            .min(u64::from(request.limit));
        if u64::try_from(records.len()).map_err(|_| integrity_error())? != expected_records {
            // `bounded_paged_response` never cuts a UTF-8 record. Refusing
            // this page makes the client reduce page size or open a detail
            // chunk, instead of presenting a false page boundary.
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::InvalidRequest,
                "xingshi.formal.business_page_exceeds_output_budget",
            ));
        }
        let page_count = if total == 0 {
            0
        } else {
            total
                .checked_add(u64::from(request.limit) - 1)
                .ok_or_else(integrity_error)?
                / u64::from(request.limit)
        };
        let offset = request.offset;
        let has_more = offset
            .checked_add(expected_records)
            .ok_or_else(integrity_error)?
            < total;
        let next_offset = if has_more {
            Some(
                offset
                    .checked_add(expected_records)
                    .ok_or_else(integrity_error)?,
            )
        } else {
            None
        };
        object.insert("total".to_owned(), json!(total));
        object.insert("page_count".to_owned(), json!(page_count));
        object.insert("page_size".to_owned(), json!(expected_records));
        object.insert("has_more".to_owned(), Value::Bool(has_more));
        object.insert("page_complete".to_owned(), Value::Bool(true));
        object.insert(
            "next_offset".to_owned(),
            next_offset.map_or(Value::Null, |value| json!(value)),
        );
        object.insert("truncated".to_owned(), Value::Bool(has_more));
        Ok(response)
    }

    fn query_business_with_projection(
        &self,
        request: &RuntimeBusinessQueryRequest,
        include_internal_fields: bool,
        model_recall: bool,
    ) -> Result<Value, XingshiFormalError> {
        request.validate()?;
        if include_internal_fields
            && !FORMAL_TABLE_FREEZE_DATASETS.contains(&request.dataset.as_str())
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let mut client = self.client_for_read()?;
        // Context records are intentionally complete and can be large.  Do
        // not route them through the generic restore-error union below: that
        // union reads the prefix from offset zero, which would materialize
        // every full record before the requested page.  This path selects a
        // bounded logical page in PostgreSQL, then fetches full content only
        // for the selected normal rows.
        if request.dataset == "formal_memory_context" {
            let mut rows = query_formal_memory_context_page(&mut client, request)?;
            // This host-only context dataset needs the original revision to
            // deduplicate only unedited sources already present in live history.
            // The sidecar's prompt projection omits this internal field.
            for row in &mut rows {
                let revision = row.get("revision").cloned();
                let created_at = row
                    .as_object_mut()
                    .and_then(|object| object.remove("created_at_unix_ms"));
                publicize_content_record(row)?;
                let object = row.as_object_mut().ok_or_else(integrity_error)?;
                if let Some(revision) = revision {
                    object.insert("revision".to_owned(), revision);
                }
                if let Some(created_at) = created_at {
                    object.insert("created_at_unix_ms".to_owned(), created_at);
                }
            }
            return bounded_whole_record_context_response(
                rows,
                request.limit,
                request.offset,
                request.max_output_bytes,
            );
        }
        let restore_error_table = restore_error_table_for_business_dataset(&request.dataset);
        // Restored error rows and normal rows form one logical dataset. Read
        // both from offset zero, then perform one stable union/page below;
        // applying independent offsets would skip or duplicate rows.
        let fetch_limit = if restore_error_table.is_some() {
            i64::try_from(request.offset)
                .map_err(|_| integrity_error())?
                .checked_add(i64::from(request.limit))
                .and_then(|value| value.checked_add(1))
                .ok_or_else(integrity_error)?
        } else {
            i64::from(request.limit) + 1
        };
        let offset = if restore_error_table.is_some() {
            0
        } else {
            i64::try_from(request.offset).map_err(|_| integrity_error())?
        };
        let mut rows = match request.dataset.as_str() {
            // `daily_events` is the formal organizer-facing name. Keep the
            // original `event_records` dataset for existing callers while
            // projecting the same PostgreSQL records with the same limits.
            "event_records" | "daily_events" => client
                .query(
                    "SELECT record_id, left(summary, 1024) AS summary,
                            score, occurred_week, start_memory_ref, cutoff_date,
                            experienced_start_unix_ms, experienced_end_unix_ms,
                            revision, updated_at_unix_ms
                     FROM yichen_xingshi.event_records
                     WHERE workspace_id = $1
                       AND ($2::text IS NULL OR summary ILIKE '%' || $2 || '%'
                            OR notes ILIKE '%' || $2 || '%')
                     ORDER BY record_id
                     LIMIT $3 OFFSET $4",
                    &[
                        &request.workspace_id,
                        &request.query_text,
                        &fetch_limit,
                        &offset,
                    ],
                )
                .map_err(storage)?
                .into_iter()
                .map(|row| {
                    Ok(json!({
                        "record_id": row.get::<_, String>("record_id"),
                        "summary": row.get::<_, String>("summary"),
                        "score": row.get::<_, Option<i16>>("score"),
                        "occurred_week": row.get::<_, String>("occurred_week"),
                        "start_memory_ref": row.get::<_, Option<String>>("start_memory_ref"),
                        "cutoff_date": row.get::<_, Option<String>>("cutoff_date"),
                        "experienced_start_unix_ms": row.get::<_, Option<i64>>("experienced_start_unix_ms"),
                        "experienced_end_unix_ms": row.get::<_, Option<i64>>("experienced_end_unix_ms"),
                        "revision": to_u64(row.get("revision"))?,
                        "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                    }))
                })
                .collect::<Result<Vec<_>, XingshiFormalError>>()?,
            "cognition_fast_map" => client
                .query(
                    "SELECT cognition_id, left(short_summary, 1024) AS short_summary,
                            tags_json::text AS tags_json_text, domain, action_hint,
                            cognition_revision, updated_at_unix_ms
                     FROM yichen_xingshi.cognition_fast_map
                     WHERE workspace_id = $1
                       AND ($2::text IS NULL OR short_summary ILIKE '%' || $2 || '%'
                            OR domain ILIKE '%' || $2 || '%'
                            OR action_hint ILIKE '%' || $2 || '%')
                     ORDER BY cognition_id
                     LIMIT $3 OFFSET $4",
                    &[
                        &request.workspace_id,
                        &request.query_text,
                        &fetch_limit,
                        &offset,
                    ],
                )
                .map_err(storage)?
                .into_iter()
                .map(|row| {
                    Ok(json!({
                        "cognition_id": row.get::<_, String>("cognition_id"),
                        "short_summary": row.get::<_, Option<String>>("short_summary"),
                        "tags": row
                            .get::<_, Option<String>>("tags_json_text")
                            .map(|value| parse_json(&value))
                            .transpose()?,
                        "domain": row.get::<_, Option<String>>("domain"),
                        "action_hint": row.get::<_, Option<String>>("action_hint"),
                        "revision": to_u64(row.get("cognition_revision"))?,
                        "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                    }))
                })
                .collect::<Result<Vec<_>, XingshiFormalError>>()?,
            // `cognition_fast_map` is a rebuildable retrieval projection. The
            // editable formal table is the authority below; keeping both names
            // explicit prevents a spreadsheet page from writing a projection.
            "cognition_records" => client
                .query(
                    "SELECT cognition_id, left(content, 1024) AS content,
                            left(notes, 1024) AS notes, score, tags_json,
                            left(classification_basis, 512) AS classification_basis,
                            left(short_summary, 512) AS short_summary,
                            left(domain, 256) AS domain,
                            left(action_hint, 512) AS action_hint,
                            revision, created_at_unix_ms, updated_at_unix_ms,
                            jsonb_array_length(source_refs_json)::bigint AS source_ref_count
                     FROM yichen_xingshi.cognition_records
                     WHERE workspace_id = $1
                       AND ($2::text IS NULL OR content ILIKE '%' || $2 || '%'
                            OR notes ILIKE '%' || $2 || '%'
                            OR classification_basis ILIKE '%' || $2 || '%'
                            OR short_summary ILIKE '%' || $2 || '%'
                            OR domain ILIKE '%' || $2 || '%'
                            OR action_hint ILIKE '%' || $2 || '%'
                            OR tags_json::text ILIKE '%' || $2 || '%')
                     ORDER BY cognition_id
                     LIMIT $3 OFFSET $4",
                    &[
                        &request.workspace_id,
                        &request.query_text,
                        &fetch_limit,
                        &offset,
                    ],
                )
                .map_err(storage)?
                .into_iter()
                .map(|row| {
                    Ok(json!({
                        "record_id": row.get::<_, String>("cognition_id"),
                        "content": row.get::<_, String>("content"),
                        "notes": row.get::<_, Option<String>>("notes"),
                        "score": row.get::<_, Option<i16>>("score"),
                        "tags": row.get::<_, Option<Value>>("tags_json"),
                        "classification_basis": row.get::<_, Option<String>>("classification_basis"),
                        "short_summary": row.get::<_, Option<String>>("short_summary"),
                        "domain": row.get::<_, Option<String>>("domain"),
                        "action_hint": row.get::<_, Option<String>>("action_hint"),
                        "source_ref_count": to_u64(row.get::<_, i64>("source_ref_count"))?,
                        "revision": to_u64(row.get("revision"))?,
                        "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
                        "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                    }))
                })
                .collect::<Result<Vec<_>, XingshiFormalError>>()?,
            // This is deliberately a UI listing projection.  Its preview is
            // never admissible formal-analysis input; use
            // `formal_memory_context` for complete, provenance-bound records.
            // It still must use that view's current-closure membership so a
            // legacy or incomplete physical row cannot be presented as a
            // second current memory in the UI.
            "formal_memory" | "formal_memory_dialogue" => client
                .query(
                    &formal_memory_listing_query(&request.dataset),
                    &[
                        &request.workspace_id,
                        &request.query_text,
                        &fetch_limit,
                        &offset,
                        &model_recall,
                    ],
                )
                .map_err(storage)?
                .into_iter()
                .map(|row| {
                    Ok(json!({
                        "record_id": row.get::<_, String>("record_id"),
                        "source_path_ref": row.get::<_, String>("memory_channel_scope_id"),
                        "memory_kind": row.get::<_, String>("memory_kind"),
                        "content_preview": row.get::<_, String>("content_preview"),
                        "content_preview_truncated": row.get::<_, bool>("content_preview_truncated"),
                        "source_channel": row.get::<_, Option<String>>("source_channel"),
                        "source_activity_scope": row.get::<_, Option<String>>("source_activity_scope"),
                        "sender_label": row.get::<_, Option<String>>("sender_label"),
                        "memory_type": row.get::<_, Option<String>>("memory_type"),
                        "memory_status": row.get::<_, Option<String>>("memory_status"),
                        "importance": row.get::<_, i16>("importance"),
                        "is_core": row.get::<_, bool>("is_core"),
                        "source_thread_id": row.get::<_, Option<String>>("source_thread_id"),
                        "experienced_at_unix_ms": to_u64(row.get("experienced_at_unix_ms"))?,
                        "origin_m01_seq": row
                            .get::<_, Option<i64>>("origin_m01_seq")
                            .map(to_u64)
                            .transpose()?,
                        "origin_m01_information_id": row
                            .get::<_, Option<String>>("origin_m01_information_id"),
                        "revision": to_u64(row.get("revision"))?,
                        "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                    }))
                })
                .collect::<Result<Vec<_>, XingshiFormalError>>()?,
            "temporary_knowledge" => client
                .query(
                    concat!("SELECT knowledge_id, left(content, 512) AS content,
                            left(classification_basis, 512) AS classification_basis,
                            left(notes, 512) AS notes, tags_json,
                            recorded_at_unix_ms, revision, created_at_unix_ms,
                            updated_at_unix_ms,
                            jsonb_array_length(source_refs_json)::bigint AS source_ref_count
                     FROM yichen_xingshi.temporary_knowledge_records
                     WHERE workspace_id = $1
                       AND ", crate::knowledge::live_temporary_knowledge_sql!(), "
                       AND ($2::text IS NULL
                            OR content ILIKE '%' || $2 || '%'
                            OR classification_basis ILIKE '%' || $2 || '%'
                            OR notes ILIKE '%' || $2 || '%'
                            OR tags_json::text ILIKE '%' || $2 || '%')
                     ORDER BY knowledge_id
                     LIMIT $3 OFFSET $4"),
                    &[
                        &request.workspace_id,
                        &request.query_text,
                        &fetch_limit,
                        &offset,
                    ],
                )
                .map_err(storage)?
                .into_iter()
                .map(|row| {
                    Ok(json!({
                        "record_id": row.get::<_, String>("knowledge_id"),
                        "content": row.get::<_, String>("content"),
                        "classification_basis": row.get::<_, Option<String>>("classification_basis"),
                        "notes": row.get::<_, Option<String>>("notes"),
                        "tags": row.get::<_, Option<Value>>("tags_json"),
                        "recorded_at_unix_ms": to_u64(row.get("recorded_at_unix_ms"))?,
                        "source_ref_count": to_u64(row.get::<_, i64>("source_ref_count"))?,
                        "revision": to_u64(row.get("revision"))?,
                        "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
                        "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                    }))
                })
                .collect::<Result<Vec<_>, XingshiFormalError>>()?,
            "social_organizations" => client
                .query(
                    "SELECT organization_id, organization_kind, title,
                            left(perception, 512) AS perception,
                            revision, created_at_unix_ms, updated_at_unix_ms,
                            (SELECT count(*)
                             FROM yichen_xingshi.social_organization_memberships membership
                             WHERE membership.workspace_id = organization.workspace_id
                               AND membership.organization_id = organization.organization_id
                               )
                                AS member_count
                     FROM yichen_xingshi.social_organizations organization
                     WHERE organization.workspace_id = $1
                       AND ($2::text IS NULL OR title ILIKE '%' || $2 || '%'
                            OR organization_kind ILIKE '%' || $2 || '%'
                            OR perception ILIKE '%' || $2 || '%'
                            OR member_notes ILIKE '%' || $2 || '%'
                            OR acquaintance_notes ILIKE '%' || $2 || '%'
                            OR memo ILIKE '%' || $2 || '%'
                            OR tags_json::text ILIKE '%' || $2 || '%')
                     ORDER BY organization_id
                     LIMIT $3 OFFSET $4",
                    &[
                        &request.workspace_id,
                        &request.query_text,
                        &fetch_limit,
                        &offset,
                    ],
                )
                .map_err(storage)?
                .into_iter()
                .map(|row| {
                    Ok(json!({
                        "record_id": row.get::<_, String>("organization_id"),
                        "organization_kind": row.get::<_, String>("organization_kind"),
                        "title": row.get::<_, String>("title"),
                        "perception": row.get::<_, Option<String>>("perception"),
                        "member_count": to_u64(row.get::<_, i64>("member_count"))?,
                        "revision": to_u64(row.get("revision"))?,
                        "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
                        "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                    }))
                })
                .collect::<Result<Vec<_>, XingshiFormalError>>()?,
            // A UI can query this dataset with an organization ID to obtain its
            // current members without a legacy store or unrestricted SQL.
            "social_organization_memberships" => client
                .query(
                    "SELECT membership.organization_id, organization.title AS organization_title,
                            membership.person_record_id, person.person_id,
                            person.objective_identity_attributes_json,
                            membership.relation_label,
                            left(membership.notes, 1024) AS notes,
                            membership.updated_at_unix_ms,
                            COALESCE((
                                SELECT jsonb_agg(jsonb_build_object(
                                    'organization_id', other.organization_id,
                                    'title', other_organization.title,
                                    'relation_label', other.relation_label
                                ) ORDER BY other_organization.title, other.organization_id)
                                FROM yichen_xingshi.social_organization_memberships other
                                JOIN yichen_xingshi.social_organizations other_organization
                                  ON other_organization.workspace_id = other.workspace_id
                                 AND other_organization.organization_id = other.organization_id
                                WHERE other.workspace_id = membership.workspace_id
                                  AND other.person_record_id = membership.person_record_id
                                  AND other.organization_id <> membership.organization_id
                            ), '[]'::jsonb) AS other_organizations
                     FROM yichen_xingshi.social_organization_memberships membership
                     JOIN yichen_xingshi.social_organizations organization
                       ON organization.workspace_id = membership.workspace_id
                      AND organization.organization_id = membership.organization_id
                     JOIN yichen_xingshi.relationship_records person
                       ON person.workspace_id = membership.workspace_id
                      AND person.record_id = membership.person_record_id
                     WHERE membership.workspace_id = $1
                       AND ($2::text IS NULL OR membership.organization_id = $2)
                       AND ($3::text IS NULL
                            OR membership.organization_id ILIKE '%' || $3 || '%'
                            OR organization.title ILIKE '%' || $3 || '%'
                            OR membership.person_record_id ILIKE '%' || $3 || '%'
                            OR person.person_id ILIKE '%' || $3 || '%'
                            OR person.objective_identity_attributes_json::text
                                 ILIKE '%' || $3 || '%'
                            OR membership.relation_label ILIKE '%' || $3 || '%')
                     ORDER BY membership.organization_id, membership.person_record_id
                     LIMIT $4 OFFSET $5",
                    &[
                        &request.workspace_id,
                        &request.organization_id,
                        &request.query_text,
                        &fetch_limit,
                        &offset,
                    ],
                )
                .map_err(storage)?
                .into_iter()
                .map(|row| {
                    let organization_id = row.get::<_, String>("organization_id");
                    let person_record_id = row.get::<_, String>("person_record_id");
                    Ok(json!({
                        "record_id": format!("membership:{organization_id}:{person_record_id}"),
                        "organization_id": organization_id,
                        "organization_title": row.get::<_, String>("organization_title"),
                        "person_record_id": person_record_id,
                        "person_id": row.get::<_, String>("person_id"),
                        "objective_identity_attributes": row.get::<_, Value>(
                            "objective_identity_attributes_json"
                        ),
                        "relation_label": row.get::<_, String>("relation_label"),
                        "notes": row.get::<_, Option<String>>("notes"),
                        "other_organizations": row.get::<_, Value>("other_organizations"),
                        "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                    }))
                })
                .collect::<Result<Vec<_>, XingshiFormalError>>()?,
            // Restore errors are a typed recovery projection, not a fallback
            // memory store.  They make an unrecoverable logical row visible
            // without fabricating a half-valid business record.
            "restore_row_errors" => client
                .query(
                    "SELECT table_name, target_key_sha256,
                            target_key_json, source_row_key, source_kind,
                            source_id, operation, error_code,
                            left(source_row_json::text, 4096) AS source_row_preview,
                            created_at_unix_ms, updated_at_unix_ms
                     FROM yichen_xingshi.restore_row_errors
                     WHERE workspace_id = $1
                       AND ($2::text IS NULL
                            OR table_name ILIKE '%' || $2 || '%'
                            OR source_id ILIKE '%' || $2 || '%'
                            OR error_code ILIKE '%' || $2 || '%'
                            OR target_key_json::text ILIKE '%' || $2 || '%')
                     ORDER BY updated_at_unix_ms DESC, table_name, target_key_sha256
                     LIMIT $3 OFFSET $4",
                    &[
                        &request.workspace_id,
                        &request.query_text,
                        &fetch_limit,
                        &offset,
                    ],
                )
                .map_err(storage)?
                .into_iter()
                .map(|row| {
                    Ok(json!({
                        "table_name": row.get::<_, String>("table_name"),
                        "target_key_sha256": row.get::<_, String>("target_key_sha256"),
                        "target_key": row.get::<_, Value>("target_key_json"),
                        "source_row_key": row.get::<_, String>("source_row_key"),
                        "source_kind": row.get::<_, String>("source_kind"),
                        "source_id": row.get::<_, String>("source_id"),
                        "operation": row.get::<_, String>("operation"),
                        "error_code": row.get::<_, String>("error_code"),
                        "source_row_preview": row.get::<_, String>("source_row_preview"),
                        "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
                        "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                    }))
                })
                .collect::<Result<Vec<_>, XingshiFormalError>>()?,
            "relationship_records" => {
                // The list path is intentionally a compact discovery index.
                // Full identity, notes, channel bindings, and graph edges are
                // available only through the exact-record reader below.
                let relationship_query = format!(
                    r#"SELECT relationship.record_id, relationship.person_id,
                               relationship.objective_identity_attributes_json,
                               COALESCE((
                                   SELECT jsonb_agg(value)
                                   FROM (
                                       SELECT value
                                       FROM jsonb_array_elements(
                                           relationship.objective_relationships_json
                                       ) AS item(value)
                                       ORDER BY value::text
                                       LIMIT 8
                                   ) AS limited
                               ), '[]'::jsonb) AS objective_relationships_json,
                               COALESCE((
                                   SELECT jsonb_agg(value)
                                   FROM (
                                       SELECT value
                                       FROM jsonb_array_elements(
                                           relationship.subjective_relationships_json
                                       ) AS item(value)
                                       ORDER BY value::text
                                       LIMIT 8
                                   ) AS limited
                               ), '[]'::jsonb) AS subjective_relationships_json,
                               relationship.subjective_affinity,
                               left(relationship.long_term_summary, 512)
                                   AS long_term_summary,
                               relationship.permission_group_id,
                               relationship.occurred_week, relationship.revision,
                               relationship.updated_at_unix_ms,
                               jsonb_array_length(relationship.person_relationships_json)::bigint
                                   AS outgoing_person_relationship_count,
                               (SELECT count(*)
                                FROM yichen_xingshi.social_organization_memberships membership
                                WHERE membership.workspace_id = relationship.workspace_id
                                  AND membership.person_record_id = relationship.record_id
                                  )
                                   AS organization_count,
                               ({RELATIONSHIP_PERSON_EDGES_CURRENT_SQL})
                                   AS person_relationships_projection_current
                        FROM yichen_xingshi.relationship_records relationship
                        WHERE relationship.workspace_id = $1
                          AND ($2::text IS NULL
                               OR relationship.person_id ILIKE '%' || $2 || '%'
                               OR relationship.objective_identity_attributes_json::text
                                    ILIKE '%' || $2 || '%'
                               OR relationship.objective_relationships_json::text
                                    ILIKE '%' || $2 || '%'
                               OR relationship.subjective_relationships_json::text
                                    ILIKE '%' || $2 || '%'
                               OR relationship.long_term_summary ILIKE '%' || $2 || '%'
                               OR relationship.temporary_notes ILIKE '%' || $2 || '%')
                        ORDER BY relationship.record_id
                        LIMIT $3 OFFSET $4"#
                );
                client
                    .query(
                        &relationship_query,
                        &[
                            &request.workspace_id,
                            &request.query_text,
                            &fetch_limit,
                            &offset,
                        ],
                    )
                    .map_err(storage)?
                    .into_iter()
                    .map(|row| {
                        let objective_relationships =
                            row.get::<_, Value>("objective_relationships_json");
                        let subjective_relationships =
                            row.get::<_, Value>("subjective_relationships_json");
                        let subjective_affinity = row.get::<_, i16>("subjective_affinity");
                        Ok(json!({
                            "record_id": row.get::<_, String>("record_id"),
                            "person_id": row.get::<_, String>("person_id"),
                            "objective_identity_attributes": row.get::<_, Value>(
                                "objective_identity_attributes_json"
                            ),
                            "beichen_relationship": {
                                "objective_relationships": objective_relationships,
                                "subjective_relationships": subjective_relationships,
                                "subjective_affinity": subjective_affinity,
                            },
                            "long_term_summary": row.get::<_, String>("long_term_summary"),
                            "permission_group_id": row.get::<_, String>("permission_group_id"),
                            "occurred_week": row.get::<_, String>("occurred_week"),
                            "outgoing_person_relationship_count": to_u64(
                                row.get::<_, i64>("outgoing_person_relationship_count")
                            )?,
                            "organization_count": to_u64(
                                row.get::<_, i64>("organization_count")
                            )?,
                            "person_relationships_projection_current": row.get::<_, bool>(
                                "person_relationships_projection_current"
                            ),
                            "revision": to_u64(row.get("revision"))?,
                            "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                        }))
                    })
                    .collect::<Result<Vec<_>, XingshiFormalError>>()?
            }
            "relationship_person_edges" => client
                .query(
                    "SELECT edge.source_record_id, source.person_id AS source_person_id,
                            edge.target_record_id, target.person_id AS target_person_id,
                            edge.relation_labels_json, edge.source_refs_json,
                            edge.origin_run_id, edge.origin_step_id,
                            edge.origin_item_index, edge.mutation_id, edge.revision,
                            edge.created_at_unix_ms, edge.updated_at_unix_ms
                     FROM yichen_xingshi.relationship_person_edges edge
                     JOIN yichen_xingshi.relationship_records source
                       ON source.workspace_id = edge.workspace_id
                      AND source.record_id = edge.source_record_id
                     JOIN yichen_xingshi.relationship_records target
                       ON target.workspace_id = edge.workspace_id
                      AND target.record_id = edge.target_record_id
                     WHERE edge.workspace_id = $1
                       AND ($2::text IS NULL
                            OR edge.source_record_id ILIKE '%' || $2 || '%'
                            OR edge.target_record_id ILIKE '%' || $2 || '%'
                            OR source.person_id ILIKE '%' || $2 || '%'
                            OR target.person_id ILIKE '%' || $2 || '%'
                            OR edge.relation_labels_json::text ILIKE '%' || $2 || '%')
                     ORDER BY edge.source_record_id, edge.target_record_id
                     LIMIT $3 OFFSET $4",
                    &[
                        &request.workspace_id,
                        &request.query_text,
                        &fetch_limit,
                        &offset,
                    ],
                )
                .map_err(storage)?
                .into_iter()
                .map(|row| {
                    let source_record_id = row.get::<_, String>("source_record_id");
                    let target_record_id = row.get::<_, String>("target_record_id");
                    Ok(json!({
                        "record_id": format!("relationship_edge:{source_record_id}:{target_record_id}"),
                        "source_record_id": source_record_id,
                        "source_person_id": row.get::<_, String>("source_person_id"),
                        "target_record_id": target_record_id,
                        "target_person_id": row.get::<_, String>("target_person_id"),
                        "relation_labels": row.get::<_, Value>("relation_labels_json"),
                        "source_refs": row.get::<_, Value>("source_refs_json"),
                        "origin_run_id": row.get::<_, Option<String>>("origin_run_id"),
                        "origin_step_id": row.get::<_, Option<String>>("origin_step_id"),
                        "origin_item_index": row.get::<_, Option<i32>>("origin_item_index"),
                        "mutation_id": row.get::<_, Option<String>>("mutation_id"),
                        "revision": to_u64(row.get("revision"))?,
                        "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
                        "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                    }))
                })
                .collect::<Result<Vec<_>, XingshiFormalError>>()?,
            // Deterministic account bindings are a relationship-derived index.
            // They are readable for the social graph, but deliberately absent
            // from the mutation contract because relationship records own the
            // source channel identity field.
            "relationship_account_bindings" => client
                .query(
                    "SELECT binding.account_key, binding.account_value,
                            binding.record_id, binding.person_id,
                            binding.created_at_unix_ms, binding.updated_at_unix_ms
                     FROM yichen_xingshi.relationship_account_bindings binding
                     WHERE binding.workspace_id = $1
                       AND ($2::text IS NULL
                            OR binding.account_key ILIKE '%' || $2 || '%'
                            OR binding.account_value ILIKE '%' || $2 || '%'
                            OR binding.record_id ILIKE '%' || $2 || '%'
                            OR binding.person_id ILIKE '%' || $2 || '%')
                     ORDER BY binding.account_key
                     LIMIT $3 OFFSET $4",
                    &[
                        &request.workspace_id,
                        &request.query_text,
                        &fetch_limit,
                        &offset,
                    ],
                )
                .map_err(storage)?
                .into_iter()
                .map(|row| {
                    Ok(json!({
                        "record_id": row.get::<_, String>("account_key"),
                        "account_key": row.get::<_, String>("account_key"),
                        "account_value": row.get::<_, String>("account_value"),
                        "relationship_record_id": row.get::<_, String>("record_id"),
                        "person_id": row.get::<_, String>("person_id"),
                        "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
                        "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                        "derived": true,
                    }))
                })
                .collect::<Result<Vec<_>, XingshiFormalError>>()?,
            "weekly_journals" => {
                query_journal_summaries(&mut client, "weekly", request, fetch_limit, offset)?
            }
            "monthly_journals" => {
                query_journal_summaries(&mut client, "monthly", request, fetch_limit, offset)?
            }
            "yearly_journals" => {
                query_journal_summaries(&mut client, "yearly", request, fetch_limit, offset)?
            }
            _ => {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidRequest,
                ));
            }
        };
        if let Some(table_name) = restore_error_table {
            let restore_errors = query_restore_error_projections(
                &mut client,
                request,
                table_name,
                fetch_limit,
                offset,
            )?;
            rows = page_business_restore_error_union(
                &request.dataset,
                rows,
                restore_errors,
                request.limit,
                request.offset,
            )?;
        }
        // Publish public business content before applying its byte budget.
        // RFC3339 timestamps are longer than the internal integer
        // representation, so projecting after pagination would make
        // output_bytes and truncation disagree with the actual response seen
        // by callers. The formal-table host path intentionally keeps the
        // trusted internal fields for its own byte-bounded freeze.
        if !include_internal_fields {
            for row in &mut rows {
                let capabilities = crate::business_mutation::business_row_mutation_capabilities(
                    &request.dataset, row,
                );
                row.as_object_mut().ok_or_else(integrity_error)?
                    .insert("mutation_capabilities".to_owned(), capabilities);
            }
        }
        finalize_business_query_rows(&mut rows, include_internal_fields)?;
        bounded_paged_response(
            &request.dataset,
            rows,
            request.limit,
            request.offset,
            request.max_output_bytes,
        )
    }

    /// Resolve a model/UI-facing modification timestamp back to the opaque
    /// database revision used by the existing CAS and frozen-history codec.
    /// The public timestamp is the larger of the legacy update time and the
    /// monotonic content token, so old rows remain addressable without a
    /// backfill and same-millisecond writes still have distinct identities.
    pub fn resolve_business_record_revision_at_modified_time(
        &self,
        workspace_id: &str,
        dataset: &str,
        record_id: &str,
        expected_modified_at_unix_ms: u64,
    ) -> Result<u64, XingshiFormalError> {
        let mut client = self.client_for_read()?;
        resolve_business_revision_at_modified_time(
            &mut client,
            workspace_id,
            dataset,
            record_id,
            expected_modified_at_unix_ms,
            false,
        )
    }

    pub fn get_business_chunk(
        &self,
        request: &RuntimeBusinessGetRequest,
    ) -> Result<Value, XingshiFormalError> {
        self.get_business_chunk_with_visibility(request, false)
    }

    pub fn get_business_chunk_for_model(
        &self,
        request: &RuntimeBusinessGetRequest,
    ) -> Result<Value, XingshiFormalError> {
        self.get_business_chunk_with_visibility(request, true)
    }

    fn get_business_chunk_with_visibility(
        &self,
        request: &RuntimeBusinessGetRequest,
        model_recall: bool,
    ) -> Result<Value, XingshiFormalError> {
        validate_identifier(&request.workspace_id)?;
        if request.dataset == "formal_memory" {
            validate_memory_id_or_alias(&request.record_id)?;
        } else {
            validate_identifier(&request.record_id)?;
        }
        validate_chunk_bounds(
            request.revision,
            request.byte_offset,
            request.max_output_bytes,
        )?;
        let revision = to_i64(request.revision)?;
        let mut client = self.client_for_read()?;
        // A failed restore replaces the logical row rather than silently
        // removing it. Resolve this before the normal table lookup so a
        // chunk/read caller observes the same structured error as a list
        // caller at the original record identity.
        if let Some(value) = query_restore_error_projection_for_business_record(
            &mut client,
            &request.workspace_id,
            &request.dataset,
            &request.record_id,
        )? {
            let mut response =
                chunk_canonical_value(&value, request.byte_offset, request.max_output_bytes)?;
            let object = response.as_object_mut().ok_or_else(integrity_error)?;
            object.insert("dataset".to_owned(), Value::String(request.dataset.clone()));
            object.insert(
                "record_id".to_owned(),
                Value::String(request.record_id.clone()),
            );
            object.insert("revision".to_owned(), json!(request.revision));
            if !model_recall {
                object.insert("mutation_capabilities".to_owned(),
                    crate::business_mutation::business_row_mutation_capabilities(&request.dataset, &value));
            }
            return Ok(response);
        }
        // This dataset is a complete-record context view. It deliberately
        // has no chunk endpoint because chunks could be mistaken for usable
        // prompt input; `query_business(formal_memory_context)` either emits
        // a whole record or omits it under its record-safe byte budget.
        if request.dataset == "formal_memory_context" {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let mut value = load_business_record(
            &mut client,
            &request.workspace_id,
            &request.dataset,
            &request.record_id,
            revision,
        )?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        if request.dataset == "formal_memory" {
            let canonical_id = value
                .get("record_id")
                .and_then(Value::as_str)
                .ok_or_else(integrity_error)?;
            let visible = client
                .query_opt(
                    concat!(
                        "SELECT ",
                        formal_memory_history_visible_sql!(),
                        " AND (NOT $4::boolean OR ", formal_memory_model_visible_sql!(), ")",
                        " AS visible
                         FROM yichen_xingshi.formal_memory_records_logical AS memory
                         WHERE memory.workspace_id = $1 AND memory.canonical_memory_id = $2
                           AND memory.revision = $3"
                    ),
                    &[&request.workspace_id, &canonical_id, &revision, &model_recall],
                )
                .map_err(storage)?
                .is_some_and(|row| row.get::<_, bool>("visible"));
            if !visible {
                return Err(XingshiFormalError::with_diagnostic_code(
                    XingshiFormalErrorKind::NotFound,
                    "xingshi.formal_memory.operational_record_excluded",
                ));
            }
        }
        publicize_content_record(&mut value)?;
        let mut response =
            chunk_canonical_value(&value, request.byte_offset, request.max_output_bytes)?;
        let object = response.as_object_mut().ok_or_else(integrity_error)?;
        object.insert("dataset".to_owned(), Value::String(request.dataset.clone()));
        object.insert(
            "record_id".to_owned(),
            Value::String(request.record_id.clone()),
        );
        object.insert("revision".to_owned(), json!(request.revision));
        if !model_recall {
            object.insert("mutation_capabilities".to_owned(),
                crate::business_mutation::business_row_mutation_capabilities(&request.dataset, &value));
        }
        Ok(response)
    }

    pub fn audit_cognition(
        &self,
        request: &RuntimeCognitionAuditRequest,
    ) -> Result<Value, XingshiFormalError> {
        validate_cognition_audit_request(request)?;
        let mut client = self.client_for_read()?;
        if request.action == "read" {
            let revision_id = request
                .revision_id
                .as_deref()
                .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
            let row = client
                .query_opt(
                    "SELECT revision_id, new_cognition_id,
                            new_cognition_payload_json,
                            all_old_refs_json, model_judgment, model_reasoning,
                            operations_json, origin_run_id, origin_step_id,
                            origin_item_index, commit_id, created_at_unix_ms
                     FROM yichen_xingshi.cognition_revision_ledger
                     WHERE workspace_id = $1 AND revision_id = $2",
                    &[&request.workspace_id, &revision_id],
                )
                .map_err(storage)?
                .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
            let value = json!({
                "revision_id": row.get::<_, String>("revision_id"),
                "new_cognition_id": row.get::<_, Option<String>>("new_cognition_id"),
                "new_cognition_payload": row.get::<_, Option<Value>>("new_cognition_payload_json"),
                "all_old_refs": row.get::<_, Value>("all_old_refs_json"),
                "model_judgment": row.get::<_, String>("model_judgment"),
                "model_reasoning": row.get::<_, Option<String>>("model_reasoning"),
                "operations": row.get::<_, Value>("operations_json"),
                "origin_run_id": row.get::<_, String>("origin_run_id"),
                "origin_step_id": row.get::<_, String>("origin_step_id"),
                "origin_item_index": row.get::<_, i32>("origin_item_index"),
                "commit_id": row.get::<_, String>("commit_id"),
                "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
            });
            let mut response = chunk_canonical_value(
                &value,
                request.byte_offset.unwrap_or(0),
                request.max_output_bytes,
            )?;
            let object = response.as_object_mut().ok_or_else(integrity_error)?;
            object.insert(
                "dataset".to_owned(),
                Value::String("cognition_revision_ledger".to_owned()),
            );
            object.insert(
                "revision_id".to_owned(),
                Value::String(revision_id.to_owned()),
            );
            return Ok(response);
        }

        let limit = request.limit.unwrap_or(20);
        let offset = request.offset.unwrap_or(0);
        let fetch_limit = i64::from(limit) + 1;
        let offset_i64 = i64::from(offset);
        let rows = client
            .query(
                "SELECT revision_id, new_cognition_id, origin_run_id,
                        origin_step_id, origin_item_index, commit_id,
                        created_at_unix_ms, left(model_judgment, 128) AS model_judgment,
                        left(model_reasoning, 512) AS model_reasoning_summary,
                        COALESCE((
                            SELECT jsonb_agg(kind ORDER BY kind)
                            FROM (
                                SELECT DISTINCT operation ->> 'kind' AS kind
                                FROM jsonb_array_elements(operations_json) AS operation
                                WHERE operation ? 'kind'
                            ) AS operation_kinds
                        ), '[]'::jsonb) AS operation_kinds
                 FROM yichen_xingshi.cognition_revision_ledger
                 WHERE workspace_id = $1
                   AND (
                       $2::text IS NULL
                       OR new_cognition_id = $2
                       OR EXISTS (
                           SELECT 1 FROM jsonb_array_elements(all_old_refs_json) AS old_ref
                           WHERE old_ref ->> 'cognition_id' = $2
                       )
                   )
                   AND ($3::text IS NULL OR revision_id = $3)
                   AND ($4::text IS NULL OR origin_run_id = $4)
                   AND ($5::text IS NULL OR commit_id = $5)
                 ORDER BY created_at_unix_ms DESC, revision_id
                 LIMIT $6 OFFSET $7",
                &[
                    &request.workspace_id,
                    &request.cognition_id,
                    &request.revision_id,
                    &request.origin_run_id,
                    &request.commit_id,
                    &fetch_limit,
                    &offset_i64,
                ],
            )
            .map_err(storage)?
            .into_iter()
            .map(|row| {
                Ok(json!({
                    "revision_id": row.get::<_, String>("revision_id"),
                    "new_cognition_id": row.get::<_, Option<String>>("new_cognition_id"),
                    "origin_run_id": row.get::<_, Option<String>>("origin_run_id"),
                    "origin_step_id": row.get::<_, Option<String>>("origin_step_id"),
                    "origin_item_index": row.get::<_, Option<i32>>("origin_item_index"),
                    "commit_id": row.get::<_, String>("commit_id"),
                    "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
                    "model_judgment": row.get::<_, String>("model_judgment"),
                    "model_reasoning_summary": row.get::<_, Option<String>>("model_reasoning_summary"),
                    "operation_kinds": row.get::<_, Value>("operation_kinds"),
                }))
            })
            .collect::<Result<Vec<_>, XingshiFormalError>>()?;
        bounded_paged_response(
            "cognition_revision_ledger",
            rows,
            limit,
            u64::from(offset),
            request.max_output_bytes,
        )
    }

    pub(crate) fn client(&self) -> Result<MutexGuard<'_, Client>, XingshiFormalError> {
        // A panic while holding the owner-local client lock means we cannot
        // establish which transaction-side effects completed.  Keep the
        // mutex poisoned so every Arc to this store fails closed until the
        // desktop owner replaces the whole connection.
        let client = lock_formal_client(&self.client)?;
        if client.is_closed() {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::StorageUnavailable,
                "xingshi.formal.storage_connection_closed",
            ));
        }
        Ok(client)
    }

    pub(crate) fn client_for_read(&self) -> Result<MutexGuard<'_, Client>, XingshiFormalError> {
        self.try_client()
    }

    pub(crate) fn try_client(&self) -> Result<MutexGuard<'_, Client>, XingshiFormalError> {
        let client = try_lock_formal_client(&self.client)?;
        if client.is_closed() {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::StorageUnavailable,
                "xingshi.formal.storage_connection_closed",
            ));
        }
        Ok(client)
    }

    /// Used by the owner-local desktop store registry to replace only a dead
    /// connection. A poisoned lock deliberately remains unavailable: the
    /// owner must quarantine it and replace the entire connection.
    #[must_use]
    pub fn client_health(&self) -> PostgresXingshiFormalClientHealth {
        match self.client.try_lock() {
            Ok(client) if client.is_closed() => PostgresXingshiFormalClientHealth::Closed,
            Ok(_) => PostgresXingshiFormalClientHealth::Ready,
            Err(std::sync::TryLockError::WouldBlock) => PostgresXingshiFormalClientHealth::Busy,
            Err(std::sync::TryLockError::Poisoned(_)) => PostgresXingshiFormalClientHealth::PoisonRecovered,
        }
    }
}

fn lock_formal_client<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>, XingshiFormalError> {
    mutex.lock().map_err(|_| {
        XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::StorageUnavailable,
            "xingshi.formal.storage_client_lock_poisoned",
        )
    })
}

fn try_lock_formal_client<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>, XingshiFormalError> {
    mutex.try_lock().map_err(|error| {
        XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::StorageUnavailable,
            match error {
                std::sync::TryLockError::WouldBlock => "xingshi.formal.storage_busy",
                std::sync::TryLockError::Poisoned(_) => "xingshi.formal.storage_lock_poisoned",
            },
        )
    })
}

const MANUAL_DAILY_INTERVAL_MS: u64 = 22 * 60 * 60 * 1_000;

fn formal_job_state_is_in_flight(state: JobState) -> bool {
    matches!(state, JobState::Created | JobState::Queued | JobState::Running
        | JobState::PauseRequested | JobState::Paused | JobState::CancelRequested | JobState::Interrupted)
}

fn ordinary_manual_claim_diagnostic(
    task_kind: FormalTaskKind,
    now_unix_ms: u64,
    has_other_active_period: bool,
    completed_period: bool,
    latest_completed_at_unix_ms: Option<u64>,
) -> Option<&'static str> {
    if has_other_active_period {
        return Some("xingshi.manual.in_flight");
    }
    let daily = matches!(
        task_kind,
        FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
    );
    if daily {
        if latest_completed_at_unix_ms
            .is_some_and(|time| now_unix_ms.saturating_sub(time) <= MANUAL_DAILY_INTERVAL_MS)
        {
            return Some("xingshi.manual.interval_too_short");
        }
    } else if task_kind != FormalTaskKind::MonthlyBackup && completed_period {
        return Some("xingshi.manual.period_completed");
    }
    None
}

fn is_period_journal(task_kind: FormalTaskKind) -> bool {
    matches!(task_kind, FormalTaskKind::WeeklyJournal | FormalTaskKind::MonthlyJournal | FormalTaskKind::YearlyJournal)
}

fn journal_claim_period_keys(request: &ClaimPeriodRequest) -> Result<(String, Vec<String>), XingshiFormalError> {
    if request.task_kind != FormalTaskKind::YearlyJournal {
        return Ok((request.period_key.clone(), vec![request.period_key.clone()]));
    }
    let effective = crate::source::yearly_journal_effective_period_key(&request.period_key,
        &request.timezone_name, request.window_start_unix_ms, request.window_end_exclusive_unix_ms)?;
    let year = effective.parse::<i32>().map_err(|_| invalid_request_error())?;
    Ok((effective.clone(), vec![format!("{:04}", year - 1), effective]))
}

fn completed_journal_claim_owner(
    transaction: &mut Transaction<'_>,
    request: &ClaimPeriodRequest,
) -> Result<Option<FormalRunRecord>, XingshiFormalError> {
    let (effective, keys) = journal_claim_period_keys(request)?;
    let rows = transaction.query(&format!(
        "{RUN_SELECT} WHERE workspace_id=$1 AND task_kind=$2 AND period_key=ANY($3)
         AND status IN ('completed','completed_noop') ORDER BY updated_at_unix_ms DESC, generation DESC FOR UPDATE"),
        &[&request.workspace_id, &request.task_kind.as_str(), &keys]).map_err(storage)?;
    for row in rows {
        let run = row_to_run(&row)?;
        if run.effective_period_key()? != effective { continue; }
        let proof = transaction.query_opt(
            "SELECT status, completed_at_unix_ms FROM yichen_xingshi.run_receipts WHERE run_id=$1",
            &[&run.run_id]).map_err(storage)?;
        if proof.as_ref().is_none_or(|proof| {
            proof.get::<_, String>("status") != run.status.as_str()
                || proof.get::<_, i64>("completed_at_unix_ms") <= 0
        }) {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::InvalidTransition, "xingshi.manual.completion_evidence_unavailable"));
        }
        return Ok(Some(run));
    }
    Ok(None)
}

fn existing_yearly_claim_owner(
    transaction: &mut Transaction<'_>,
    request: &ClaimPeriodRequest,
) -> Result<Option<FormalRunRecord>, XingshiFormalError> {
    let (effective, keys) = journal_claim_period_keys(request)?;
    let rows = transaction.query(&format!(
        "{RUN_SELECT} WHERE workspace_id=$1 AND task_kind='yearly_journal' AND period_key=ANY($2)
         ORDER BY period_key, generation DESC FOR UPDATE"),
        &[&request.workspace_id, &keys]).map_err(storage)?;
    let mut periods = BTreeSet::new();
    let mut owner = None;
    let mut raw_conflict = false;
    for row in rows {
        let run = row_to_run(&row)?;
        if !periods.insert(run.period_key.clone()) { continue; }
        if run.effective_period_key()? != effective {
            raw_conflict |= run.period_key == request.period_key;
            continue;
        }
        if owner.is_some() {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::Conflict, "xingshi.formal.yearly_period_conflict"));
        }
        owner = Some(run);
    }
    if owner.is_none() && raw_conflict {
        return Err(XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::Conflict, "xingshi.formal.yearly_period_conflict"));
    }
    Ok(owner)
}

fn enforce_ordinary_manual_claim_gate(
    transaction: &mut Transaction<'_>,
    request: &ClaimPeriodRequest,
    head: Option<&FormalRunRecord>,
) -> Result<(), XingshiFormalError> {
    if request.trigger_kind != "manual"
        || request.supersedes_run_id.is_some()
        || head.is_some_and(|run| {
            matches!(run.status, FormalRunStatus::Pending | FormalRunStatus::Running)
        })
    {
        return Ok(());
    }
    if request.task_kind == FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        && let Some(head) = head.filter(|run| matches!(run.status,
            FormalRunStatus::Completed | FormalRunStatus::CompletedNoop))
        && let Some(row) = transaction.query_opt(
            "SELECT workspace_id, record_json FROM yichen_jobs.queue WHERE job_id=$1 FOR SHARE",
            &[&head.job_id]).map_err(storage)?
    {
        let job: JobRecord = serde_json::from_value(row.get("record_json"))
            .map_err(|_| integrity_error())?;
        job.validate().map_err(|_| integrity_error())?;
        if row.get::<_, String>("workspace_id") != request.workspace_id
            || job.workspace_id != request.workspace_id || job.job_id != head.job_id
            || job.job_type != format!("xingshi.formal.{}", request.task_kind.as_str())
        {
            return Err(integrity_error());
        }
        if formal_job_state_is_in_flight(job.state) {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::InvalidTransition, "xingshi.manual.in_flight"));
        }
    }
    let possible_active = transaction
        .query(
            "SELECT run.status, run.job_id, queue.job_id AS persisted_job_id,
                    queue.workspace_id AS job_workspace_id,
                    queue.record_json ->> 'state' AS job_state,
                    queue.record_json ->> 'job_id' AS record_job_id,
                    queue.record_json ->> 'workspace_id' AS record_workspace_id
             FROM yichen_xingshi.formal_runs AS run
             LEFT JOIN yichen_jobs.queue AS queue ON queue.job_id = run.job_id
             WHERE run.workspace_id = $1 AND run.task_kind = $2 AND run.period_key <> $3
               AND (run.status IN ('pending', 'running')
                    OR (run.status = 'blocked' AND queue.job_id IS NULL)
                    OR queue.record_json ->> 'state' IN ('created', 'queued', 'running',
                        'pause_requested', 'paused', 'cancel_requested', 'interrupted')
                    OR (queue.job_id IS NOT NULL AND (queue.record_json ->> 'state' IS NULL
                        OR queue.record_json ->> 'state' NOT IN ('created', 'queued', 'running',
                            'pause_requested', 'paused', 'cancel_requested', 'interrupted',
                            'cancelled', 'succeeded', 'failed'))))",
            &[&request.workspace_id, &request.task_kind.as_str(), &request.period_key],
        )
        .map_err(storage)?;
    let mut other_active = false;
    for row in possible_active {
        let run_status = FormalRunStatus::parse(&row.get::<_, String>("status"))?;
        if matches!(run_status, FormalRunStatus::Pending | FormalRunStatus::Running) {
            // Claim commits before enqueue; the missing-job interval is real
            // ownership, not evidence that the period is available.
            other_active = true;
            break;
        }
        let unavailable = || XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::StorageUnavailable, "xingshi.manual.job_state_unavailable",
        );
        let state = row.get::<_, Option<String>>("job_state").ok_or_else(unavailable)?;
        if row.get::<_, Option<String>>("record_job_id").as_deref()
            != Some(row.get::<_, String>("job_id").as_str())
            || row.get::<_, Option<String>>("job_workspace_id").as_deref() != Some(request.workspace_id.as_str())
            || row.get::<_, Option<String>>("record_workspace_id").as_deref() != Some(request.workspace_id.as_str())
        {
            return Err(unavailable());
        }
        let state: JobState = serde_json::from_value(Value::String(state)).map_err(|_| unavailable())?;
        other_active |= formal_job_state_is_in_flight(state);
    }
    if other_active {
        return Err(XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::InvalidTransition, "xingshi.manual.in_flight",
        ));
    }
    let last_completion = transaction
        .query_opt(
            "SELECT run.status, receipt.status AS receipt_status, receipt.completed_at_unix_ms,
                    EXISTS (SELECT 1 FROM yichen_xingshi.formal_runs AS completed
                        JOIN yichen_xingshi.run_receipts AS proof ON proof.run_id = completed.run_id
                        WHERE completed.workspace_id = $1 AND completed.task_kind = $2
                          AND completed.period_key = $3
                          AND completed.status IN ('completed', 'completed_noop')
                          AND proof.status = completed.status) AS period_completed
             FROM yichen_xingshi.formal_runs AS run
             LEFT JOIN yichen_xingshi.run_receipts AS receipt ON receipt.run_id = run.run_id
             WHERE run.workspace_id = $1 AND run.task_kind = $2
               AND run.status IN ('completed', 'completed_noop')
             ORDER BY receipt.completed_at_unix_ms DESC NULLS FIRST, run.run_id DESC LIMIT 1",
            &[&request.workspace_id, &request.task_kind.as_str(), &request.period_key],
        )
        .map_err(storage)?;
    let (last_completed_at, completed_period) = last_completion
        .map(|row| {
            if row.get::<_, Option<String>>("receipt_status").as_deref()
                != Some(row.get::<_, String>("status").as_str())
            {
                return Err(XingshiFormalError::with_diagnostic_code(
                    XingshiFormalErrorKind::InvalidTransition,
                    "xingshi.manual.completion_evidence_unavailable",
                ));
            }
            row.get::<_, Option<i64>>("completed_at_unix_ms")
                .ok_or_else(|| XingshiFormalError::with_diagnostic_code(
                    XingshiFormalErrorKind::InvalidTransition,
                    "xingshi.manual.completion_evidence_unavailable",
                ))
                .and_then(to_u64)
                .map(|time| (Some(time), row.get::<_, bool>("period_completed")))
        })
        .transpose()?.unwrap_or((None, false));
    if let Some(code) = ordinary_manual_claim_diagnostic(
        request.task_kind, request.now_unix_ms, other_active, completed_period, last_completed_at,
    ) {
        return Err(XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::InvalidTransition, code,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod bounded_read_and_manual_claim_tests {
    use super::*;

    #[test]
    fn read_mutex_busy_is_immediate_and_not_a_poisoned_connection() {
        let mutex = Mutex::new(1);
        let guard = mutex.lock().expect("held writer");
        let busy = try_lock_formal_client(&mutex).expect_err("no read wait behind writer");
        assert_eq!(busy.kind(), XingshiFormalErrorKind::StorageUnavailable);
        assert_eq!(busy.diagnostic_code(), "xingshi.formal.storage_busy");
        drop(guard);
        assert_eq!(*try_lock_formal_client(&mutex).expect("writer released"), 1);
    }

    #[test]
    fn manual_gate_preserves_daily_interval_and_nondaily_period_policy() {
        let now = MANUAL_DAILY_INTERVAL_MS + 100;
        assert_eq!(ordinary_manual_claim_diagnostic(FormalTaskKind::DailyEvent, now, false, true, Some(100)),
            Some("xingshi.manual.interval_too_short"));
        assert_eq!(ordinary_manual_claim_diagnostic(FormalTaskKind::DailyEvent, now + 1, false, true, Some(100)), None);
        assert_eq!(ordinary_manual_claim_diagnostic(FormalTaskKind::DailyEvent, now, false, false, Some(now + 1)),
            Some("xingshi.manual.interval_too_short"));
        assert_eq!(ordinary_manual_claim_diagnostic(FormalTaskKind::WeeklyJournal, now, false, true, Some(100)),
            Some("xingshi.manual.period_completed"));
        assert_eq!(ordinary_manual_claim_diagnostic(FormalTaskKind::MonthlyBackup, now, false, true, Some(100)), None);
        assert_eq!(ordinary_manual_claim_diagnostic(FormalTaskKind::MonthlyBackup, now, true, false, None),
            Some("xingshi.manual.in_flight"));
    }

    #[test]
    fn terminal_blocked_jobs_do_not_become_permanent_in_flight_claims() {
        for state in [JobState::Created, JobState::Queued, JobState::Running,
            JobState::PauseRequested, JobState::Paused, JobState::CancelRequested, JobState::Interrupted] {
            assert!(formal_job_state_is_in_flight(state));
        }
        for state in [JobState::Failed, JobState::Cancelled, JobState::Succeeded] {
            assert!(!formal_job_state_is_in_flight(state));
        }
    }

    #[test]
    fn manual_gate_is_inside_workspace_transaction_before_generation_write() {
        let source = include_str!("store.rs");
        let method = source.split_once("    pub fn claim_period(").expect("claim method").1;
        let lock = method.find("organizer_advisory_lock(&mut transaction").expect("workspace serial fence");
        let gate = method.find("enforce_ordinary_manual_claim_gate(&mut transaction").expect("atomic gate");
        let write = method.find("INSERT INTO yichen_xingshi.formal_runs").expect("new generation write");
        assert!(lock < gate && gate < write);
    }
}

fn validate_chunk_bounds(
    revision: u64,
    byte_offset: u64,
    max_output_bytes: u32,
) -> Result<(), XingshiFormalError> {
    if revision == 0 || byte_offset > 536_870_912 || !(1_024..=32_768).contains(&max_output_bytes) {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

const FORMAL_MEMORY_CONTEXT_MIN_OUTPUT_BYTES: u32 = 262_144;
const FORMAL_MEMORY_CONTEXT_MAX_OUTPUT_BYTES: u32 = 1_048_576;

// Preview-only formal-memory list. Its membership deliberately matches the
// current closure used by the complete context view below. Restore-error rows
// are still inserted by the generic union path, so this query must not add its
// own restore-error exclusion.
const FORMAL_MEMORY_LISTING_ROWS_SQL: &str = concat!(
    "SELECT COALESCE(memory.canonical_memory_id, memory.memory_id) AS record_id, memory.memory_id AS physical_memory_id,
            memory.memory_channel_scope_id, memory.memory_kind,
            left(memory.content, 512) AS content_preview,
            char_length(memory.content) > 512 AS content_preview_truncated,
            left(NULLIF(concat_ws(' / ', NULLIF(memory.path_json ->> 'ingress_domain', ''),
                 NULLIF(memory.path_json ->> 'stable_endpoint', '')), ''), 512) AS source_channel,
            left(memory.path_json ->> 'activity_scope', 1024) AS source_activity_scope,
            memory.final_standard_information_json -> 'path' AS recall_source_path,
            left(COALESCE(NULLIF(memory.source_identity_json #>> '{actor,display_name_snapshot}', ''),
                 NULLIF(memory.source_identity_json #>> '{actor,channel_account_id}', '')), 256) AS sender_label,
            memory.memory_type, memory.memory_status,
            memory.importance, memory.is_core,
            memory.source_thread_id, memory.experienced_at_unix_ms,
            memory.revision, memory.updated_at_unix_ms,
            memory.origin_m01_seq, memory.origin_m01_information_id
     FROM yichen_xingshi.formal_memory_records_logical AS memory
     JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark
       ON watermark.workspace_id = memory.workspace_id
      AND memory.origin_m01_seq <= watermark.highest_contiguous_origin_m01_seq
     JOIN yichen_xingshi.formal_memory_identity_registry AS identity
       ON identity.workspace_id = memory.workspace_id
      AND identity.canonical_memory_id = memory.canonical_memory_id
      AND identity.identity_kind = 'current'
     JOIN yichen_xingshi.formal_memory_source_receipts AS receipt
       ON receipt.workspace_id = memory.workspace_id
      AND receipt.canonical_memory_id = memory.canonical_memory_id
     JOIN yichen_xingshi.formal_memory_revisions AS revision
       ON revision.workspace_id = memory.workspace_id
      AND revision.canonical_memory_id = memory.canonical_memory_id
      AND revision.revision = memory.revision
     JOIN yichen_xingshi.formal_memory_organizer_inputs_logical AS input
       ON input.workspace_id = revision.workspace_id
      AND input.canonical_memory_id = revision.canonical_memory_id
      AND input.input_revision = revision.organizer_input_revision
     WHERE memory.workspace_id = $1
       AND memory.zone_schema_version = 1
       AND ($2::text IS NULL OR memory.content ILIKE '%' || $2 || '%'
            OR memory.memory_kind ILIKE '%' || $2 || '%'
            OR memory.context_json::text ILIKE '%' || $2 || '%')
       AND ", formal_memory_history_visible_sql!(), "
       AND (NOT $5::boolean OR ", formal_memory_model_visible_sql!(), ")");

const FORMAL_MEMORY_DIALOGUE_ROWS_SQL: &str = include_str!("formal_memory_dialogue_rows.sql");

fn formal_memory_listing_query(dataset: &str) -> String {
    format!(
        "{} ORDER BY memory.experienced_at_unix_ms ASC, record_id ASC LIMIT $3 OFFSET $4",
        formal_memory_listing_rows_query(dataset)
    )
}

fn formal_memory_listing_rows_query(dataset: &str) -> String {
    if dataset != "formal_memory_dialogue" {
        return FORMAL_MEMORY_LISTING_ROWS_SQL.to_owned();
    }
    format!(
        "SELECT COALESCE(memory.canonical_memory_id, memory.memory_id) AS record_id, memory.memory_id AS physical_memory_id,
                memory.memory_channel_scope_id, memory.memory_kind,
                left(memory.content, 512) AS content_preview,
                char_length(memory.content) > 512 AS content_preview_truncated,
                left(NULLIF(concat_ws(' / ', NULLIF(memory.path_json ->> 'ingress_domain', ''),
                     NULLIF(memory.path_json ->> 'stable_endpoint', '')), ''), 512) AS source_channel,
                left(memory.path_json ->> 'activity_scope', 1024) AS source_activity_scope,
                memory.final_standard_information_json -> 'path' AS recall_source_path,
                left(COALESCE(NULLIF(memory.source_identity_json #>> '{{actor,display_name_snapshot}}', ''),
                     NULLIF(memory.source_identity_json #>> '{{actor,channel_account_id}}', '')), 256) AS sender_label,
                memory.memory_type, memory.memory_status,
                memory.importance, memory.is_core, memory.source_thread_id,
                memory.experienced_at_unix_ms, memory.revision, memory.updated_at_unix_ms,
                memory.origin_m01_seq, memory.origin_m01_information_id
         FROM ({FORMAL_MEMORY_DIALOGUE_ROWS_SQL}) AS memory
         WHERE {history_visible} AND (NOT $5::boolean OR {model_visible})",
        history_visible = formal_memory_history_visible_sql!(),
        model_visible = formal_memory_model_visible_sql!(),
    )
}

// The context view is intentionally a two-stage read. The first query returns
// only enough identity to form one logical page (including restore-error
// placeholders); the second query retrieves complete records for that small
// selected page. Do not add whole-record columns to the key query: a legal
// large offset must not cause PostgreSQL results to materialize every prior
// formal-memory record in the application process.
const FORMAL_MEMORY_CONTEXT_KEY_PAGE_SQL: &str = concat!(
    "SELECT memory.canonical_memory_id AS memory_id, memory.experienced_at_unix_ms
     FROM yichen_xingshi.formal_memory_records_logical AS memory
     JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark
       ON watermark.workspace_id = memory.workspace_id
      AND memory.origin_m01_seq <= watermark.highest_contiguous_origin_m01_seq
     JOIN yichen_xingshi.formal_memory_identity_registry AS identity
       ON identity.workspace_id = memory.workspace_id
      AND identity.canonical_memory_id = memory.canonical_memory_id
      AND identity.identity_kind = 'current'
     JOIN yichen_xingshi.formal_memory_source_receipts AS receipt
       ON receipt.workspace_id = memory.workspace_id
      AND receipt.canonical_memory_id = memory.canonical_memory_id
     JOIN yichen_xingshi.formal_memory_revisions AS revision
       ON revision.workspace_id = memory.workspace_id
      AND revision.canonical_memory_id = memory.canonical_memory_id
      AND revision.revision = memory.revision
     JOIN yichen_xingshi.formal_memory_organizer_inputs_logical AS input
       ON input.workspace_id = revision.workspace_id
      AND input.canonical_memory_id = revision.canonical_memory_id
      AND input.input_revision = revision.organizer_input_revision
     WHERE memory.workspace_id = $1
       AND memory.zone_schema_version = 1
       AND ($2::text IS NULL OR memory.content ILIKE '%' || $2 || '%'
            OR memory.memory_kind ILIKE '%' || $2 || '%'
            OR memory.context_json::text ILIKE '%' || $2 || '%'
            OR memory.body_parts_json::text ILIKE '%' || $2 || '%'
            OR memory.relations_json::text ILIKE '%' || $2 || '%')
       AND ($5::text IS NULL OR memory.path_json ->> 'activity_scope' = $5)
       AND ",
    formal_memory_model_visible_sql!(),
    "
       AND NOT EXISTS (
            SELECT 1
            FROM yichen_xingshi.restore_row_errors AS restore_error
            WHERE restore_error.workspace_id = memory.workspace_id
              AND restore_error.table_name = 'formal_memory_records'
              AND restore_error.target_key_json ->> 'memory_id' = memory.memory_id
       )
     ORDER BY memory.experienced_at_unix_ms DESC, memory.canonical_memory_id DESC
     LIMIT $3 OFFSET $4"
);

const FORMAL_MEMORY_CONTEXT_SELECTED_ROWS_SQL: &str = concat!(
    "SELECT memory.memory_id, memory.memory_channel_scope_id, memory.memory_kind,
            memory.content, memory.context_json, memory.source_refs_json,
            memory.importance, memory.is_core, memory.source_thread_id,
            memory.source_run_id, memory.source_event_id,
            memory.experienced_at_unix_ms, memory.revision,
            memory.created_at_unix_ms, memory.updated_at_unix_ms,
            memory.origin_m01_seq, memory.origin_m01_information_id,
            memory.origin_m01_final_hash, memory.origin_m01_journal_content_hash,
            memory.final_standard_information_json, memory.canonical_memory_id,
            memory.zone_schema_version, memory.path_json, memory.memory_type,
            memory.source_identity_json, memory.body_parts_json,
            memory.relations_json, memory.memory_status,
            memory.status_report_json
     FROM yichen_xingshi.formal_memory_records_logical AS memory
     JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark
       ON watermark.workspace_id = memory.workspace_id
      AND memory.origin_m01_seq <= watermark.highest_contiguous_origin_m01_seq
     JOIN yichen_xingshi.formal_memory_identity_registry AS identity
       ON identity.workspace_id = memory.workspace_id
      AND identity.canonical_memory_id = memory.canonical_memory_id
      AND identity.identity_kind = 'current'
     WHERE memory.workspace_id = $1
       AND memory.zone_schema_version = 1
       AND memory.canonical_memory_id = ANY($2)
       AND ", formal_memory_history_visible_sql!());

fn query_formal_memory_context_page(
    client: &mut Client,
    request: &RuntimeBusinessQueryRequest,
) -> Result<Vec<Value>, XingshiFormalError> {
    let fetch_limit = i64::try_from(request.offset)
        .map_err(|_| integrity_error())?
        .checked_add(i64::from(request.limit))
        .and_then(|value| value.checked_add(1))
        .ok_or_else(integrity_error)?;
    // This query carries just a fixed-size key and timestamp for at most
    // offset + limit + 1 rows. Complete content is fetched only below for the
    // final logical page.
    let candidates = client
        .query(
            FORMAL_MEMORY_CONTEXT_KEY_PAGE_SQL,
            &[
                &request.workspace_id,
                &request.query_text,
                &fetch_limit,
                &0_i64,
                &request.activity_scope,
            ],
        )
        .map_err(storage)?
        .into_iter()
        .map(|row| {
            Ok(json!({
                "record_id": row.get::<_, String>("memory_id"),
                "experienced_at_unix_ms": to_u64(row.get("experienced_at_unix_ms"))?,
            }))
        })
        .collect::<Result<Vec<_>, XingshiFormalError>>()?;
    let page_start = usize::try_from(request.offset).map_err(|_| integrity_error())?;
    let page_len = usize::try_from(request.limit)
        .map_err(|_| integrity_error())?
        .checked_add(1)
        .ok_or_else(integrity_error)?;
    let selected = candidates
        .into_iter()
        .skip(page_start)
        .take(page_len)
        .collect::<Vec<_>>();

    let memory_ids = selected
        .iter()
        .filter(|row| row.get("record_kind").and_then(Value::as_str) != Some("restore_error"))
        .filter_map(|row| row.get("record_id").and_then(Value::as_str))
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    if memory_ids.is_empty() {
        return Ok(selected);
    }
    let full_rows = client
        .query(
            FORMAL_MEMORY_CONTEXT_SELECTED_ROWS_SQL,
            &[&request.workspace_id, &memory_ids],
        )
        .map_err(storage)?;
    let mut full_by_id = full_rows
        .into_iter()
        .map(formal_memory_context_record_from_row)
        .collect::<Result<BTreeMap<_, _>, XingshiFormalError>>()?;
    let mut resolved = Vec::with_capacity(selected.len());
    for candidate in selected {
        if candidate.get("record_kind").and_then(Value::as_str) == Some("restore_error") {
            resolved.push(candidate);
            continue;
        }
        let memory_id = candidate
            .get("record_id")
            .and_then(Value::as_str)
            .ok_or_else(integrity_error)?;
        let record = full_by_id.remove(memory_id).ok_or_else(integrity_error)?;
        resolved.push(record);
    }
    Ok(resolved)
}

fn formal_memory_context_record_from_row(row: Row) -> Result<(String, Value), XingshiFormalError> {
    let memory_id = row.get::<_, String>("canonical_memory_id");
    let value = json!({
        "record_id": memory_id,
        "canonical_memory_id": row.get::<_, String>("canonical_memory_id"),
        "experienced_at_unix_ms": to_u64(row.get("experienced_at_unix_ms"))?,
        "origin_m01_seq": row
            .get::<_, Option<i64>>("origin_m01_seq")
            .map(to_u64)
            .transpose()?,
        "zone_schema_version": row.get::<_, i32>("zone_schema_version"),
        "path": row.get::<_, Value>("path_json"),
        "memory_type": row.get::<_, String>("memory_type"),
        "source_identity": row.get::<_, Value>("source_identity_json"),
        "body_parts": row.get::<_, Value>("body_parts_json"),
        "relations": row.get::<_, Value>("relations_json"),
        "memory_status": {
            "state": row.get::<_, String>("memory_status"),
            "objective_report": row.get::<_, Option<Value>>("status_report_json"),
        },
        "renderer_version": crate::organizer::FORMAL_MEMORY_RENDERER_VERSION,
        "projection_version": crate::organizer::FORMAL_MEMORY_PROJECTION_VERSION,
        "revision": to_u64(row.get("revision"))?,
        "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
        "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
    });
    let record_id = value
        .get("record_id")
        .and_then(Value::as_str)
        .ok_or_else(integrity_error)?
        .to_owned();
    Ok((record_id, value))
}

fn finalize_business_query_rows(
    rows: &mut [Value],
    include_internal_fields: bool,
) -> Result<(), XingshiFormalError> {
    if include_internal_fields {
        return Ok(());
    }
    for row in rows {
        publicize_content_record(row)?;
    }
    Ok(())
}

fn publicize_content_record(value: &mut Value) -> Result<(), XingshiFormalError> {
    let object = value.as_object_mut().ok_or_else(integrity_error)?;
    let revision = object
        .remove("revision")
        .or_else(|| object.remove("cognition_revision"))
        .and_then(|value| value.as_u64());
    let updated_at = object
        .remove("updated_at_unix_ms")
        .and_then(|value| value.as_u64());
    if let Some(modified_at) = revision.into_iter().chain(updated_at).max() {
        object.insert(
            "modified_at".to_owned(),
            Value::String(content_time_rfc3339(modified_at)?),
        );
    }
    let time_fields = object
        .iter()
        .filter_map(|(key, value)| {
            let base = key.strip_suffix("_unix_ms")?;
            let public_key = if base.ends_with("_at") {
                base.to_owned()
            } else {
                format!("{base}_at")
            };
            Some((key.clone(), public_key, value.as_u64(), value.is_null()))
        })
        .collect::<Vec<_>>();
    for (internal_key, public_key, unix_ms, is_null) in time_fields {
        object.remove(&internal_key);
        let public_value = if let Some(unix_ms) = unix_ms {
            Value::String(content_time_rfc3339(unix_ms)?)
        } else if is_null {
            Value::Null
        } else {
            return Err(integrity_error());
        };
        object.insert(public_key, public_value);
    }
    Ok(())
}

pub(crate) fn content_time_rfc3339(unix_ms: u64) -> Result<String, XingshiFormalError> {
    let unix_ms = i64::try_from(unix_ms).map_err(|_| integrity_error())?;
    DateTime::<Utc>::from_timestamp_millis(unix_ms)
        .map(|instant| instant.to_rfc3339_opts(SecondsFormat::Millis, true))
        .ok_or_else(integrity_error)
}

fn business_revision_table_and_key(
    dataset: &str,
    relationship_person_id: bool,
) -> Result<(&'static str, &'static str), XingshiFormalError> {
    match (dataset, relationship_person_id) {
        ("event_records" | "daily_events", false) => Ok(("event_records", "record_id")),
        ("formal_memory", false) => Ok(("formal_memory_records", "canonical_memory_id")),
        ("cognition_records", false) => Ok(("cognition_records", "cognition_id")),
        ("temporary_knowledge", false) => Ok(("temporary_knowledge_records", "knowledge_id")),
        ("relationship_records", false) => Ok(("relationship_records", "record_id")),
        ("relationship_records", true) => Ok(("relationship_records", "person_id")),
        ("social_organizations", false) => Ok(("social_organizations", "organization_id")),
        ("weekly_journals", false) => Ok(("weekly_journals", "journal_id")),
        ("monthly_journals", false) => Ok(("monthly_journals", "journal_id")),
        ("yearly_journals", false) => Ok(("yearly_journals", "journal_id")),
        _ => Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        )),
    }
}

fn resolve_business_revision_at_modified_time(
    client: &mut Client,
    workspace_id: &str,
    dataset: &str,
    target_id: &str,
    expected_modified_at_unix_ms: u64,
    relationship_person_id: bool,
) -> Result<u64, XingshiFormalError> {
    validate_identifier(workspace_id)?;
    if dataset == "formal_memory" {
        validate_memory_id_or_alias(target_id)?;
    } else {
        validate_identifier(target_id)?;
    }
    if expected_modified_at_unix_ms == 0 {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    let resolved_target_id = if dataset == "formal_memory" {
        let identities = client
            .query(
                "SELECT DISTINCT identity.canonical_memory_id,
                        identity.identity_kind, identity.physical_memory_id,
                        identity.experienced_at_unix_ms
                 FROM yichen_xingshi.formal_memory_identity_registry AS identity
                 LEFT JOIN yichen_xingshi.formal_memory_identity_aliases AS alias
                   ON alias.workspace_id = identity.workspace_id
                  AND alias.canonical_memory_id = identity.canonical_memory_id
                 WHERE identity.workspace_id = $1
                   AND (identity.canonical_memory_id = $2 OR alias.alias_id = $2)
                 ORDER BY identity.canonical_memory_id
                 LIMIT 2",
                &[&workspace_id, &target_id],
            )
            .map_err(storage)?;
        match identities.as_slice() {
            [] => {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::NotFound));
            }
            [identity] => identity.get::<_, String>("canonical_memory_id"),
            _ => return Err(integrity_error()),
        }
    } else {
        target_id.to_owned()
    };
    let (table, key_column) = business_revision_table_and_key(dataset, relationship_person_id)?;
    let row = client
        .query_opt(
            &format!(
                "SELECT revision, updated_at_unix_ms \
                 FROM yichen_xingshi.{table} \
                 WHERE workspace_id = $1 AND {key_column} = $2"
            ),
            &[&workspace_id, &resolved_target_id],
        )
        .map_err(storage)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
    let revision = to_u64(row.get::<_, i64>("revision"))?;
    let updated_at = to_u64(row.get::<_, i64>("updated_at_unix_ms"))?;
    if expected_modified_at_unix_ms != revision.max(updated_at) {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    Ok(revision)
}

fn validate_business_query_request(
    request: &RuntimeBusinessQueryRequest,
) -> Result<(), XingshiFormalError> {
    const DATASETS: [&str; 17] = [
        "event_records",
        "daily_events",
        "cognition_fast_map",
        "cognition_records",
        "relationship_records",
        "weekly_journals",
        "monthly_journals",
        "yearly_journals",
        "formal_memory",
        "formal_memory_dialogue",
        "formal_memory_context",
        "temporary_knowledge",
        "social_organizations",
        "social_organization_memberships",
        "restore_row_errors",
        "relationship_person_edges",
        "relationship_account_bindings",
    ];
    let valid_output_bound = if request.dataset == "formal_memory_context" {
        (FORMAL_MEMORY_CONTEXT_MIN_OUTPUT_BYTES..=FORMAL_MEMORY_CONTEXT_MAX_OUTPUT_BYTES)
            .contains(&request.max_output_bytes)
    } else {
        (BUSINESS_QUERY_MIN_OUTPUT_BYTES..=BUSINESS_QUERY_MAX_OUTPUT_BYTES)
            .contains(&request.max_output_bytes)
    };
    if !DATASETS.contains(&request.dataset.as_str())
        || !(1..=100).contains(&request.limit)
        || request.offset > MAX_JAVASCRIPT_SAFE_INTEGER
        || !valid_output_bound
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    if let Some(query_text) = &request.query_text {
        validate_text(query_text, true, 4_096)?;
    }
    if let Some(organization_id) = &request.organization_id {
        validate_identifier(organization_id)?;
        if request.dataset != "social_organization_memberships" {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
    }
    if let Some(activity_scope) = &request.activity_scope {
        validate_text(activity_scope, false, 2_048)?;
        if request.dataset != "formal_memory_context" {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
    }
    Ok(())
}

fn restore_error_table_for_business_dataset(dataset: &str) -> Option<&'static str> {
    match dataset {
        "event_records" | "daily_events" => Some("event_records"),
        "cognition_fast_map" => Some("cognition_fast_map"),
        "cognition_records" => Some("cognition_records"),
        "formal_memory" | "formal_memory_context" => Some("formal_memory_records"),
        "temporary_knowledge" => Some("temporary_knowledge_records"),
        "social_organizations" => Some("social_organizations"),
        "social_organization_memberships" => Some("social_organization_memberships"),
        "relationship_records" => Some("relationship_records"),
        "relationship_person_edges" => Some("relationship_person_edges"),
        "weekly_journals" => Some("weekly_journals"),
        "monthly_journals" => Some("monthly_journals"),
        "yearly_journals" => Some("yearly_journals"),
        _ => None,
    }
}

/// Counts the same logical rows that the public business list exposes. A
/// restore-error placeholder occupies its target key, so `UNION` (rather than
/// `UNION ALL`) is what preserves the list's replacement semantics.
fn count_business_logical_rows(
    client: &mut Client,
    request: &RuntimeBusinessQueryRequest,
) -> Result<u64, XingshiFormalError> {
    if request.dataset == "formal_memory_dialogue" {
        let query = format!("SELECT count(*) FROM ({FORMAL_MEMORY_DIALOGUE_ROWS_SQL}) AS dialogue");
        let row = client
            .query_one(&query, &[&request.workspace_id, &request.query_text])
            .map_err(storage)?;
        return to_u64(row.get::<_, i64>(0));
    }
    if request.dataset == "restore_row_errors" {
        let row = client
            .query_one(
                "SELECT count(*)
                 FROM yichen_xingshi.restore_row_errors
                 WHERE workspace_id = $1
                   AND ($2::text IS NULL
                        OR table_name ILIKE '%' || $2 || '%'
                        OR source_id ILIKE '%' || $2 || '%'
                        OR error_code ILIKE '%' || $2 || '%'
                        OR target_key_json::text ILIKE '%' || $2 || '%')",
                &[&request.workspace_id, &request.query_text],
            )
            .map_err(storage)?;
        return to_u64(row.get::<_, i64>(0));
    }
    let (normal_keys, requires_organization_id) = business_normal_key_query(&request.dataset)?;
    if let Some(table_name) = restore_error_table_for_business_dataset(&request.dataset) {
        let restore_key = restore_error_logical_key_sql(&request.dataset)?;
        let query = format!(
            "SELECT count(*) FROM (
                 {normal_keys}
                 UNION
                 SELECT {restore_key} AS logical_id
                 FROM yichen_xingshi.restore_row_errors
                 WHERE workspace_id = $1
                   AND table_name = $4
                   AND ($3::text IS NULL OR target_key_json ->> 'organization_id' = $3)
                   AND ($2::text IS NULL
                        OR error_code ILIKE '%' || $2 || '%'
                        OR source_id ILIKE '%' || $2 || '%'
                        OR target_key_json::text ILIKE '%' || $2 || '%')
             ) AS logical_rows"
        );
        let row = client
            .query_one(
                &query,
                &[
                    &request.workspace_id,
                    &request.query_text,
                    &request.organization_id,
                    &table_name,
                ],
            )
            .map_err(storage)?;
        return to_u64(row.get::<_, i64>(0));
    }
    let query = format!("SELECT count(*) FROM ({normal_keys}) AS logical_rows");
    let row = if requires_organization_id {
        client.query_one(
            &query,
            &[
                &request.workspace_id,
                &request.query_text,
                &request.organization_id,
            ],
        )
    } else {
        client.query_one(&query, &[&request.workspace_id, &request.query_text])
    }
    .map_err(storage)?;
    to_u64(row.get::<_, i64>(0))
}

/// Returns key-only SQL with `$1 = workspace`, `$2 = query`, and (when
/// needed) `$3 = exact organization`. Key-only pages keep count operations
/// bounded even when a visible record contains a large editable text cell.
fn business_normal_key_query(dataset: &str) -> Result<(&'static str, bool), XingshiFormalError> {
    match dataset {
        "event_records" | "daily_events" => Ok((
            "SELECT record_id AS logical_id
             FROM yichen_xingshi.event_records
             WHERE workspace_id = $1
               AND ($2::text IS NULL OR summary ILIKE '%' || $2 || '%'
                    OR notes ILIKE '%' || $2 || '%')",
            false,
        )),
        "cognition_fast_map" => Ok((
            "SELECT cognition_id AS logical_id
             FROM yichen_xingshi.cognition_fast_map
             WHERE workspace_id = $1
               AND ($2::text IS NULL OR short_summary ILIKE '%' || $2 || '%'
                    OR domain ILIKE '%' || $2 || '%'
                    OR action_hint ILIKE '%' || $2 || '%')",
            false,
        )),
        "cognition_records" => Ok((
            "SELECT cognition_id AS logical_id
             FROM yichen_xingshi.cognition_records
             WHERE workspace_id = $1
               AND ($2::text IS NULL OR content ILIKE '%' || $2 || '%'
                    OR notes ILIKE '%' || $2 || '%'
                    OR classification_basis ILIKE '%' || $2 || '%'
                    OR short_summary ILIKE '%' || $2 || '%'
                    OR domain ILIKE '%' || $2 || '%'
                    OR action_hint ILIKE '%' || $2 || '%'
                    OR tags_json::text ILIKE '%' || $2 || '%')",
            false,
        )),
        "formal_memory" => Ok((
            concat!("SELECT COALESCE(memory.canonical_memory_id, memory.memory_id) AS logical_id
             FROM yichen_xingshi.formal_memory_records_logical AS memory
             JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark
               ON watermark.workspace_id = memory.workspace_id
              AND memory.origin_m01_seq <= watermark.highest_contiguous_origin_m01_seq
             JOIN yichen_xingshi.formal_memory_identity_registry AS identity
               ON identity.workspace_id = memory.workspace_id
              AND identity.canonical_memory_id = memory.canonical_memory_id
              AND identity.identity_kind = 'current'
             JOIN yichen_xingshi.formal_memory_source_receipts AS receipt
               ON receipt.workspace_id = memory.workspace_id
              AND receipt.canonical_memory_id = memory.canonical_memory_id
             JOIN yichen_xingshi.formal_memory_revisions AS revision
               ON revision.workspace_id = memory.workspace_id
              AND revision.canonical_memory_id = memory.canonical_memory_id
              AND revision.revision = memory.revision
             JOIN yichen_xingshi.formal_memory_organizer_inputs_logical AS input
               ON input.workspace_id = revision.workspace_id
              AND input.canonical_memory_id = revision.canonical_memory_id
              AND input.input_revision = revision.organizer_input_revision
             WHERE memory.workspace_id = $1
               AND memory.zone_schema_version = 1
               AND ($2::text IS NULL OR memory.content ILIKE '%' || $2 || '%'
                    OR memory.memory_kind ILIKE '%' || $2 || '%'
                    OR memory.context_json::text ILIKE '%' || $2 || '%')
               AND ", formal_memory_history_visible_sql!()),
            false,
        )),
        "temporary_knowledge" => Ok((
            concat!("SELECT knowledge_id AS logical_id
             FROM yichen_xingshi.temporary_knowledge_records
             WHERE workspace_id = $1
               AND ", crate::knowledge::live_temporary_knowledge_sql!(), "
               AND ($2::text IS NULL OR content ILIKE '%' || $2 || '%'
                    OR classification_basis ILIKE '%' || $2 || '%'
                    OR notes ILIKE '%' || $2 || '%'
                    OR tags_json::text ILIKE '%' || $2 || '%')"),
            false,
        )),
        "social_organizations" => Ok((
            "SELECT organization_id AS logical_id
             FROM yichen_xingshi.social_organizations
             WHERE workspace_id = $1
               AND ($2::text IS NULL OR title ILIKE '%' || $2 || '%'
                    OR organization_kind ILIKE '%' || $2 || '%'
                    OR perception ILIKE '%' || $2 || '%'
                    OR member_notes ILIKE '%' || $2 || '%'
                    OR acquaintance_notes ILIKE '%' || $2 || '%'
                    OR memo ILIKE '%' || $2 || '%'
                    OR tags_json::text ILIKE '%' || $2 || '%')",
            false,
        )),
        "social_organization_memberships" => Ok((
            "SELECT 'membership:' || membership.organization_id || ':' || membership.person_record_id
                    AS logical_id
             FROM yichen_xingshi.social_organization_memberships membership
             JOIN yichen_xingshi.social_organizations organization
               ON organization.workspace_id = membership.workspace_id
              AND organization.organization_id = membership.organization_id
             JOIN yichen_xingshi.relationship_records person
               ON person.workspace_id = membership.workspace_id
              AND person.record_id = membership.person_record_id
             WHERE membership.workspace_id = $1
               AND ($3::text IS NULL OR membership.organization_id = $3)
               AND ($2::text IS NULL
                    OR membership.organization_id ILIKE '%' || $2 || '%'
                    OR organization.title ILIKE '%' || $2 || '%'
                    OR membership.person_record_id ILIKE '%' || $2 || '%'
                    OR person.person_id ILIKE '%' || $2 || '%'
                    OR person.objective_identity_attributes_json::text ILIKE '%' || $2 || '%'
                    OR membership.relation_label ILIKE '%' || $2 || '%')",
            true,
        )),
        "relationship_records" => Ok((
            "SELECT relationship.record_id AS logical_id
             FROM yichen_xingshi.relationship_records relationship
             WHERE relationship.workspace_id = $1
               AND ($2::text IS NULL
                    OR relationship.person_id ILIKE '%' || $2 || '%'
                    OR relationship.objective_identity_attributes_json::text ILIKE '%' || $2 || '%'
                    OR relationship.objective_relationships_json::text ILIKE '%' || $2 || '%'
                    OR relationship.subjective_relationships_json::text ILIKE '%' || $2 || '%'
                    OR relationship.long_term_summary ILIKE '%' || $2 || '%'
                    OR relationship.temporary_notes ILIKE '%' || $2 || '%')",
            false,
        )),
        "relationship_person_edges" => Ok((
            "SELECT 'relationship_edge:' || edge.source_record_id || ':' || edge.target_record_id
                    AS logical_id
             FROM yichen_xingshi.relationship_person_edges edge
             JOIN yichen_xingshi.relationship_records source
               ON source.workspace_id = edge.workspace_id
              AND source.record_id = edge.source_record_id
             JOIN yichen_xingshi.relationship_records target
               ON target.workspace_id = edge.workspace_id
              AND target.record_id = edge.target_record_id
             WHERE edge.workspace_id = $1
               AND ($2::text IS NULL
                    OR edge.source_record_id ILIKE '%' || $2 || '%'
                    OR edge.target_record_id ILIKE '%' || $2 || '%'
                    OR source.person_id ILIKE '%' || $2 || '%'
                    OR target.person_id ILIKE '%' || $2 || '%'
                    OR edge.relation_labels_json::text ILIKE '%' || $2 || '%')",
            false,
        )),
        "relationship_account_bindings" => Ok((
            "SELECT account_key AS logical_id
             FROM yichen_xingshi.relationship_account_bindings
             WHERE workspace_id = $1
               AND ($2::text IS NULL
                    OR account_key ILIKE '%' || $2 || '%'
                    OR account_value ILIKE '%' || $2 || '%'
                    OR record_id ILIKE '%' || $2 || '%'
                    OR person_id ILIKE '%' || $2 || '%')",
            false,
        )),
        "weekly_journals" => Ok((
            "SELECT journal_id AS logical_id FROM yichen_xingshi.weekly_journals
             WHERE workspace_id = $1
               AND ($2::text IS NULL OR title ILIKE '%' || $2 || '%'
                    OR content ILIKE '%' || $2 || '%')",
            false,
        )),
        "monthly_journals" => Ok((
            "SELECT journal_id AS logical_id FROM yichen_xingshi.monthly_journals
             WHERE workspace_id = $1
               AND ($2::text IS NULL OR title ILIKE '%' || $2 || '%'
                    OR content ILIKE '%' || $2 || '%')",
            false,
        )),
        "yearly_journals" => Ok((
            "SELECT journal_id AS logical_id FROM yichen_xingshi.yearly_journals
             WHERE workspace_id = $1
               AND ($2::text IS NULL OR title ILIKE '%' || $2 || '%'
                    OR content ILIKE '%' || $2 || '%')",
            false,
        )),
        _ => Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)),
    }
}

fn restore_error_logical_key_sql(dataset: &str) -> Result<&'static str, XingshiFormalError> {
    match dataset {
        "event_records" | "daily_events" | "relationship_records" => {
            Ok("target_key_json ->> 'record_id'")
        }
        "cognition_fast_map" | "cognition_records" => Ok("target_key_json ->> 'cognition_id'"),
        "formal_memory" => Ok("target_key_json ->> 'memory_id'"),
        "temporary_knowledge" => Ok("target_key_json ->> 'knowledge_id'"),
        "social_organizations" => Ok("target_key_json ->> 'organization_id'"),
        "social_organization_memberships" => Ok(
            "'membership:' || COALESCE(target_key_json ->> 'organization_id', '')
             || ':' || COALESCE(target_key_json ->> 'person_record_id', '')",
        ),
        "relationship_person_edges" => Ok(
            "'relationship_edge:' || COALESCE(target_key_json ->> 'source_record_id', '')
             || ':' || COALESCE(target_key_json ->> 'target_record_id', '')",
        ),
        "weekly_journals" | "monthly_journals" | "yearly_journals" => {
            Ok("target_key_json ->> 'journal_id'")
        }
        _ => Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        )),
    }
}

fn formal_target_artifact_limit_error() -> XingshiFormalError {
    XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::InvalidRequest,
        "xingshi.formal.target_artifact_bytes_exceeded",
    )
}

struct FormalTargetJsonCounter {
    bytes: u64,
    max_bytes: u64,
    exceeded: bool,
}

impl std::io::Write for FormalTargetJsonCounter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let next = self.bytes.checked_add(bytes.len() as u64);
        if next.is_none_or(|next| next > self.max_bytes) {
            self.exceeded = true;
            return Err(std::io::Error::other("formal target artifact byte limit"));
        }
        self.bytes = next.unwrap_or(self.max_bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Exact escaped UTF-8 JSON size, without allocating a second serialized copy.
pub fn formal_target_artifact_json_size(value: &Value) -> Result<u64, XingshiFormalError> {
    formal_target_artifact_json_size_with_limit(value, FORMAL_TARGET_ARTIFACT_MAX_BYTES)
}

fn formal_target_artifact_json_size_with_limit(
    value: &Value,
    max_bytes: u64,
) -> Result<u64, XingshiFormalError> {
    let mut counter = FormalTargetJsonCounter {
        bytes: 0,
        max_bytes,
        exceeded: false,
    };
    if serde_json::to_writer(&mut counter, value).is_err() {
        return Err(if counter.exceeded {
            formal_target_artifact_limit_error()
        } else {
            integrity_error()
        });
    }
    Ok(counter.bytes)
}

fn freeze_formal_target_table(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    dataset: &str,
    artifact_bytes: &mut u64,
) -> Result<Vec<Value>, XingshiFormalError> {
    let table_name = restore_error_table_for_business_dataset(dataset)
        .ok_or_else(integrity_error)?;
    let mut projections = Vec::new();
    let mut append = |value: Value| -> Result<(), XingshiFormalError> {
        let row_bytes = formal_target_artifact_json_size(&value)?;
        *artifact_bytes = artifact_bytes
            .checked_add(row_bytes)
            .and_then(|bytes| bytes.checked_add(u64::from(!projections.is_empty())))
            .filter(|bytes| *bytes <= FORMAL_TARGET_ARTIFACT_MAX_BYTES)
            .ok_or_else(formal_target_artifact_limit_error)?;
        projections.push(value);
        Ok(())
    };
    {
        let mut rows = transaction
            .query_raw(formal_target_table_query(dataset)?, std::iter::once(&workspace_id))
            .map_err(storage)?;
        while let Some(row) = rows.next().map_err(storage)? {
            append(formal_target_table_projection(dataset, row)?)?;
        }
    }
    {
        let params: [&(dyn postgres::types::ToSql + Sync); 2] = [&workspace_id, &table_name];
        let mut rows = transaction
            .query_raw(
                "SELECT target_key_sha256, target_key_json, source_row_key,
                        source_kind, source_id, operation, error_code,
                        left(source_row_json::text, 4096) AS source_row_preview,
                        created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.restore_row_errors
                 WHERE workspace_id = $1 AND table_name = $2",
                params,
            )
            .map_err(storage)?;
        while let Some(row) = rows.next().map_err(storage)? {
            append(render_restore_error_projection(
                dataset,
                row.get("target_key_json"),
                row.get("target_key_sha256"),
                row.get("source_row_key"),
                row.get("source_kind"),
                row.get("source_id"),
                row.get("operation"),
                row.get("error_code"),
                row.get("source_row_preview"),
                to_u64(row.get("created_at_unix_ms"))?,
                to_u64(row.get("updated_at_unix_ms"))?,
            ))?;
        }
    }
    projections.sort_by(|left, right| {
        business_union_sort_key(dataset, left)
            .cmp(&business_union_sort_key(dataset, right))
            .then_with(|| left.to_string().cmp(&right.to_string()))
    });
    Ok(projections)
}

fn formal_target_table_query(dataset: &str) -> Result<&'static str, XingshiFormalError> {
    match dataset {
        "daily_events" => Ok(
            "SELECT record_id, left(summary, 1024) AS summary, score, occurred_week,
                    start_memory_ref, cutoff_date, experienced_start_unix_ms,
                    experienced_end_unix_ms, revision, updated_at_unix_ms
             FROM yichen_xingshi.event_records AS event
             WHERE event.workspace_id = $1
               AND NOT EXISTS (
                   SELECT 1 FROM yichen_xingshi.restore_row_errors AS error
                   WHERE error.workspace_id = event.workspace_id
                     AND error.table_name = 'event_records'
                     AND error.target_key_json ->> 'record_id' = event.record_id
               )
             ORDER BY record_id",
        ),
        "temporary_knowledge" => Ok(
            concat!("SELECT knowledge_id, content, classification_basis, notes, tags_json,
                    source_refs_json, recorded_at_unix_ms, revision,
                    created_at_unix_ms, updated_at_unix_ms
             FROM yichen_xingshi.temporary_knowledge_records AS knowledge
             WHERE knowledge.workspace_id = $1
               AND ", crate::knowledge::live_temporary_knowledge_sql!(), "
               AND NOT EXISTS (
                   SELECT 1 FROM yichen_xingshi.restore_row_errors AS error
                   WHERE error.workspace_id = knowledge.workspace_id
                     AND error.table_name = 'temporary_knowledge_records'
                     AND error.target_key_json ->> 'knowledge_id' = knowledge.knowledge_id
               )
             ORDER BY knowledge_id"),
        ),
        "social_organizations" => Ok(
            "SELECT organization_id, organization_kind, title,
                    left(perception, 512) AS perception,
                    revision, created_at_unix_ms, updated_at_unix_ms,
                    (SELECT count(*) FROM yichen_xingshi.social_organization_memberships member
                     WHERE member.workspace_id = organization.workspace_id
                       AND member.organization_id = organization.organization_id) AS member_count
             FROM yichen_xingshi.social_organizations AS organization
             WHERE organization.workspace_id = $1
               AND NOT EXISTS (
                   SELECT 1 FROM yichen_xingshi.restore_row_errors AS error
                   WHERE error.workspace_id = organization.workspace_id
                     AND error.table_name = 'social_organizations'
                     AND error.target_key_json ->> 'organization_id' = organization.organization_id
               )
             ORDER BY organization_id",
        ),
        "social_organization_memberships" => Ok(
            "SELECT membership.organization_id, organization.title AS organization_title,
                    membership.person_record_id, person.person_id,
                    person.objective_identity_attributes_json, membership.relation_label,
                    left(membership.notes, 1024) AS notes, membership.updated_at_unix_ms,
                    COALESCE((
                        SELECT jsonb_agg(jsonb_build_object(
                            'organization_id', other.organization_id,
                            'title', other_organization.title,
                            'relation_label', other.relation_label
                        ) ORDER BY other_organization.title, other.organization_id)
                        FROM yichen_xingshi.social_organization_memberships other
                        JOIN yichen_xingshi.social_organizations other_organization
                          ON other_organization.workspace_id = other.workspace_id
                         AND other_organization.organization_id = other.organization_id
                        WHERE other.workspace_id = membership.workspace_id
                          AND other.person_record_id = membership.person_record_id
                          AND other.organization_id <> membership.organization_id
                    ), '[]'::jsonb) AS other_organizations
             FROM yichen_xingshi.social_organization_memberships membership
             JOIN yichen_xingshi.social_organizations organization
               ON organization.workspace_id = membership.workspace_id
              AND organization.organization_id = membership.organization_id
             JOIN yichen_xingshi.relationship_records person
               ON person.workspace_id = membership.workspace_id
              AND person.record_id = membership.person_record_id
             WHERE membership.workspace_id = $1
               AND NOT EXISTS (
                   SELECT 1 FROM yichen_xingshi.restore_row_errors AS error
                   WHERE error.workspace_id = membership.workspace_id
                     AND error.table_name = 'social_organization_memberships'
                     AND error.target_key_json ->> 'organization_id' = membership.organization_id
                     AND error.target_key_json ->> 'person_record_id' = membership.person_record_id
               )
             ORDER BY membership.organization_id, membership.person_record_id",
        ),
        _ => Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)),
    }
}

fn formal_target_table_projection(dataset: &str, row: Row) -> Result<Value, XingshiFormalError> {
    match dataset {
        "daily_events" => Ok(json!({
            "record_id": row.get::<_, String>("record_id"),
            "summary": row.get::<_, String>("summary"),
            "score": row.get::<_, Option<i16>>("score"),
            "occurred_week": row.get::<_, String>("occurred_week"),
            "start_memory_ref": row.get::<_, Option<String>>("start_memory_ref"),
            "cutoff_date": row.get::<_, Option<String>>("cutoff_date"),
            "experienced_start_unix_ms": row.get::<_, Option<i64>>("experienced_start_unix_ms"),
            "experienced_end_unix_ms": row.get::<_, Option<i64>>("experienced_end_unix_ms"),
            "revision": to_u64(row.get("revision"))?,
            "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
        })),
        "temporary_knowledge" => {
            let knowledge_id = row.get::<_, String>("knowledge_id");
            let revision = to_u64(row.get("revision"))?;
            let updated_at = to_u64(row.get("updated_at_unix_ms"))?;
            Ok(json!({
                "record_id": knowledge_id,
                "knowledge_id": knowledge_id,
                "content": row.get::<_, String>("content"),
                "classification_basis": row.get::<_, Option<String>>("classification_basis"),
                "notes": row.get::<_, Option<String>>("notes"),
                "tags": row.get::<_, Option<Value>>("tags_json"),
                "source_refs": row.get::<_, Value>("source_refs_json"),
                "recorded_at_unix_ms": to_u64(row.get("recorded_at_unix_ms"))?,
                "revision": revision,
                "modified_at": content_time_rfc3339(revision.max(updated_at))?,
                "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
                "updated_at_unix_ms": updated_at,
            }))
        }
        "social_organizations" => Ok(json!({
            "record_id": row.get::<_, String>("organization_id"),
            "organization_kind": row.get::<_, String>("organization_kind"),
            "title": row.get::<_, String>("title"),
            "perception": row.get::<_, Option<String>>("perception"),
            "member_count": to_u64(row.get::<_, i64>("member_count"))?,
            "revision": to_u64(row.get("revision"))?,
            "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
            "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
        })),
        "social_organization_memberships" => {
            let organization_id = row.get::<_, String>("organization_id");
            let person_record_id = row.get::<_, String>("person_record_id");
            Ok(json!({
                "record_id": format!("membership:{organization_id}:{person_record_id}"),
                "organization_id": organization_id,
                "organization_title": row.get::<_, String>("organization_title"),
                "person_record_id": person_record_id,
                "person_id": row.get::<_, String>("person_id"),
                "objective_identity_attributes": row.get::<_, Value>("objective_identity_attributes_json"),
                "relation_label": row.get::<_, String>("relation_label"),
                "notes": row.get::<_, Option<String>>("notes"),
                "other_organizations": row.get::<_, Value>("other_organizations"),
                "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
            }))
        }
        _ => Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)),
    }
}

fn relationship_candidates_for_external_account_in_snapshot(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    account: &FormalRelationshipAccountFreezeRequest,
) -> Result<RelationshipCandidateMatches, XingshiFormalError> {
    validate_identifier(&account.account_key)?;
    validate_external_identity_component(&account.account_value)?;
    if account.max_name_candidates == 0 || account.max_name_candidates > 32 {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest));
    }
    let mut names = account.observed_names.iter()
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    if names.len() > 48 {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest));
    }
    names.sort();
    names.dedup();
    for name in &names {
        validate_text(name, false, 2_048)?;
    }
    let mut exact_rows = transaction.query(
        "SELECT relationship.record_id, relationship.person_id,
                relationship.objective_identity_attributes_json,
                relationship.channel_identity_index_json, relationship.channel_identities_json,
                relationship.objective_relationships_json, relationship.subjective_relationships_json,
                relationship.subjective_affinity, relationship.knowledge_and_experiences_json,
                relationship.long_term_summary, relationship.temporary_notes,
                relationship.person_relationships_json, relationship.permission_group_id,
                relationship.occurred_week, relationship.revision, binding.account_value
         FROM yichen_xingshi.relationship_account_bindings binding
         JOIN yichen_xingshi.relationship_records relationship
           ON relationship.workspace_id = binding.workspace_id
          AND relationship.record_id = binding.record_id
          AND relationship.person_id = binding.person_id
         WHERE binding.workspace_id = $1 AND binding.account_key = $2
         ORDER BY relationship.record_id LIMIT 2",
        &[&workspace_id, &account.account_key],
    ).map_err(storage)?;
    if exact_rows.len() > 1 {
        return Err(integrity_error());
    }
    if let Some(row) = exact_rows.pop() {
        if row.get::<_, String>("account_value") != account.account_value {
            return Err(integrity_error());
        }
        return Ok(RelationshipCandidateMatches {
            exact_account_record_id: Some(row.get("record_id")),
            records: vec![row_to_runtime_relationship(row)?],
        });
    }
    // Match the ordinary lookup's conflict rules, but never lock or repair its
    // rebuildable account binding while freezing immutable formal input.
    let mut embedded_rows = transaction.query(
        "SELECT record_id, person_id, objective_identity_attributes_json,
                channel_identity_index_json, channel_identities_json,
                objective_relationships_json, subjective_relationships_json,
                subjective_affinity, knowledge_and_experiences_json,
                long_term_summary, temporary_notes, person_relationships_json,
                permission_group_id, occurred_week, revision
         FROM yichen_xingshi.relationship_records
         WHERE workspace_id = $1 AND channel_identity_index_json ? $2
         ORDER BY record_id LIMIT 3",
        &[&workspace_id, &account.account_key],
    ).map_err(storage)?;
    if embedded_rows.len() > 1 {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    if let Some(row) = embedded_rows.pop() {
        let record = row_to_runtime_relationship(row)?;
        if record.channel_identity_index.get(&account.account_key) != Some(&account.account_value) {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        return Ok(RelationshipCandidateMatches {
            exact_account_record_id: Some(record.record_id.clone()),
            records: vec![record],
        });
    }
    if names.is_empty() {
        return Ok(RelationshipCandidateMatches {
            exact_account_record_id: None,
            records: Vec::new(),
        });
    }
    let limit = i64::from(account.max_name_candidates) + 1;
    let rows = transaction.query(
        "SELECT record_id, person_id, objective_identity_attributes_json,
                channel_identity_index_json, channel_identities_json,
                objective_relationships_json, subjective_relationships_json,
                subjective_affinity, knowledge_and_experiences_json,
                long_term_summary, temporary_notes, person_relationships_json,
                permission_group_id, occurred_week, revision
         FROM yichen_xingshi.relationship_records
         WHERE workspace_id = $1
           AND objective_identity_attributes_json ->> 'real_name' IS NOT NULL
           AND lower(objective_identity_attributes_json ->> 'real_name') = ANY($2)
         ORDER BY record_id LIMIT $3",
        &[&workspace_id, &names, &limit],
    ).map_err(storage)?;
    if rows.len() > account.max_name_candidates as usize {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    Ok(RelationshipCandidateMatches {
        exact_account_record_id: None,
        records: rows.into_iter().map(row_to_runtime_relationship).collect::<Result<_, _>>()?,
    })
}

fn query_restore_error_projections(
    client: &mut Client,
    request: &RuntimeBusinessQueryRequest,
    table_name: &str,
    fetch_limit: i64,
    offset: i64,
) -> Result<Vec<Value>, XingshiFormalError> {
    let order_by = restore_error_order_by(table_name)?;
    // Membership list pages may use an exact organization filter. Restore
    // placeholders are rows in that same logical data set, so apply the
    // identical predicate before the union rather than filtering a page after
    // pagination (which would make matching error rows disappear).
    let organization_id = if table_name == "social_organization_memberships" {
        request.organization_id.as_deref()
    } else {
        None
    };
    let query = restore_error_projection_query(order_by);
    let rows = client
        .query(
            &query,
            &[
                &request.workspace_id,
                &table_name,
                &request.query_text,
                &organization_id,
                &fetch_limit,
                &offset,
            ],
        )
        .map_err(storage)?;
    let mut projections = Vec::with_capacity(rows.len());
    for row in rows {
        let target_key = row.get::<_, Value>("target_key_json");
        if !restore_error_matches_business_filter(request, &target_key) {
            continue;
        }
        let target_key_sha256 = row.get::<_, String>("target_key_sha256");
        projections.push(render_restore_error_projection(
            &request.dataset,
            target_key,
            target_key_sha256,
            row.get("source_row_key"),
            row.get("source_kind"),
            row.get("source_id"),
            row.get("operation"),
            row.get("error_code"),
            row.get("source_row_preview"),
            to_u64(row.get("created_at_unix_ms"))?,
            to_u64(row.get("updated_at_unix_ms"))?,
        ));
    }
    Ok(projections)
}

fn page_business_restore_error_union(
    dataset: &str,
    mut normal_rows: Vec<Value>,
    mut restore_errors: Vec<Value>,
    limit: u32,
    offset: u64,
) -> Result<Vec<Value>, XingshiFormalError> {
    normal_rows
        .retain(|row| !business_row_is_replaced_by_restore_error(dataset, row, &restore_errors));
    restore_errors.extend(normal_rows);
    restore_errors.sort_by(|left, right| {
        business_union_sort_key(dataset, left)
            .cmp(&business_union_sort_key(dataset, right))
            .then_with(|| left.to_string().cmp(&right.to_string()))
    });
    let page_start = usize::try_from(offset).map_err(|_| integrity_error())?;
    let page_len = usize::try_from(limit)
        .map_err(|_| integrity_error())?
        .checked_add(1)
        .ok_or_else(integrity_error)?;
    Ok(restore_errors
        .into_iter()
        .skip(page_start)
        .take(page_len)
        .collect())
}

fn restore_error_projection_query(order_by: &str) -> String {
    format!(
        "SELECT target_key_sha256, target_key_json, source_row_key,
                source_kind, source_id, operation, error_code,
                left(source_row_json::text, 4096) AS source_row_preview,
                created_at_unix_ms, updated_at_unix_ms
         FROM yichen_xingshi.restore_row_errors
         WHERE workspace_id = $1
           AND table_name = $2
           AND ($2 <> 'formal_memory_records' OR
                COALESCE(source_row_json -> 'history_generation', '0'::jsonb) =
                  to_jsonb(COALESCE((SELECT active_generation
                    FROM yichen_xingshi.formal_memory_history_heads
                    WHERE workspace_id = $1), 0::bigint)))
           AND ($4::text IS NULL OR target_key_json ->> 'organization_id' = $4)
           AND ($3::text IS NULL
                OR error_code ILIKE '%' || $3 || '%'
                OR source_id ILIKE '%' || $3 || '%'
                OR target_key_json::text ILIKE '%' || $3 || '%')
         ORDER BY {order_by}
         LIMIT $5 OFFSET $6"
    )
}

fn restore_error_matches_business_filter(
    request: &RuntimeBusinessQueryRequest,
    target_key: &Value,
) -> bool {
    if request.dataset != "social_organization_memberships" {
        return true;
    }
    let Some(organization_id) = request.organization_id.as_deref() else {
        return true;
    };
    target_key.get("organization_id").and_then(Value::as_str) == Some(organization_id)
}

fn query_restore_error_projection_for_business_record(
    client: &mut Client,
    workspace_id: &str,
    dataset: &str,
    record_id: &str,
) -> Result<Option<Value>, XingshiFormalError> {
    let Some(table_name) = restore_error_table_for_business_dataset(dataset) else {
        return Ok(None);
    };
    // The table filter means these alternative key shapes cannot collide
    // across datasets. Composite identifiers are rendered exactly as the
    // business query projection does.
    let rows = client
        .query(
            "SELECT target_key_sha256, target_key_json, source_row_key,
                    source_kind, source_id, operation, error_code,
                    left(source_row_json::text, 4096) AS source_row_preview,
                    created_at_unix_ms, updated_at_unix_ms
             FROM yichen_xingshi.restore_row_errors
             WHERE workspace_id = $1
               AND table_name = $2
               AND ($2 <> 'formal_memory_records' OR
                    COALESCE(source_row_json -> 'history_generation', '0'::jsonb) =
                      to_jsonb(COALESCE((SELECT active_generation
                        FROM yichen_xingshi.formal_memory_history_heads
                        WHERE workspace_id = $1), 0::bigint)))
               AND (
                    target_key_json ->> 'record_id' = $3
                    OR target_key_json ->> 'cognition_id' = $3
                    OR target_key_json ->> 'memory_id' = $3
                    OR target_key_json ->> 'knowledge_id' = $3
                    OR target_key_json ->> 'organization_id' = $3
                    OR target_key_json ->> 'log_id' = $3
                    OR target_key_json ->> 'journal_id' = $3
                    OR ('membership:' || COALESCE(target_key_json ->> 'organization_id', '')
                        || ':' || COALESCE(target_key_json ->> 'person_record_id', '')) = $3
                    OR ('relationship_edge:'
                        || COALESCE(target_key_json ->> 'source_record_id', '')
                        || ':' || COALESCE(target_key_json ->> 'target_record_id', '')) = $3
               )
             ORDER BY target_key_sha256
             LIMIT 2",
            &[&workspace_id, &table_name, &record_id],
        )
        .map_err(storage)?;
    let mut matches = rows
        .into_iter()
        .map(|row| -> Result<Option<Value>, XingshiFormalError> {
            let target_key = row.get::<_, Value>("target_key_json");
            let target_key_sha256 = row.get::<_, String>("target_key_sha256");
            let projection = render_restore_error_projection(
                dataset,
                target_key,
                target_key_sha256,
                row.get("source_row_key"),
                row.get("source_kind"),
                row.get("source_id"),
                row.get("operation"),
                row.get("error_code"),
                row.get("source_row_preview"),
                to_u64(row.get("created_at_unix_ms"))?,
                to_u64(row.get("updated_at_unix_ms"))?,
            );
            Ok(
                (projection.get("record_id").and_then(Value::as_str) == Some(record_id))
                    .then_some(projection),
            )
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.pop()),
        _ => Err(integrity_error()),
    }
}

fn restore_error_order_by(table_name: &str) -> Result<&'static str, XingshiFormalError> {
    // Every expression mirrors `business_union_sort_key`, so the bounded
    // database prefixes are a true prefix of the one logical union.
    match table_name {
        "formal_memory_records" => Ok(
            "lpad(COALESCE(target_key_json ->> 'experienced_at_unix_ms', ''), 20, '0'),
             COALESCE(target_key_json ->> 'memory_id', ''), target_key_sha256",
        ),
        "social_organization_memberships" => {
            Ok("COALESCE(target_key_json ->> 'organization_id', ''),
             COALESCE(target_key_json ->> 'person_record_id', ''), target_key_sha256")
        }
        "relationship_person_edges" => Ok("COALESCE(target_key_json ->> 'source_record_id', ''),
             COALESCE(target_key_json ->> 'target_record_id', ''), target_key_sha256"),
        "event_records" | "relationship_records" => {
            Ok("COALESCE(target_key_json ->> 'record_id', ''), target_key_sha256")
        }
        "cognition_fast_map" | "cognition_records" => {
            Ok("COALESCE(target_key_json ->> 'cognition_id', ''), target_key_sha256")
        }
        "temporary_knowledge_records" => {
            Ok("COALESCE(target_key_json ->> 'knowledge_id', ''), target_key_sha256")
        }
        "social_organizations" => {
            Ok("COALESCE(target_key_json ->> 'organization_id', ''), target_key_sha256")
        }
        "weekly_journals" | "monthly_journals" | "yearly_journals" => {
            Ok("COALESCE(target_key_json ->> 'journal_id', ''), target_key_sha256")
        }
        _ => Err(integrity_error()),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_restore_error_projection(
    dataset: &str,
    target_key: Value,
    target_key_sha256: String,
    source_row_key: String,
    source_kind: String,
    source_id: String,
    operation: String,
    error_code: String,
    source_row_preview: String,
    created_at_unix_ms: u64,
    updated_at_unix_ms: u64,
) -> Value {
    let record_id = business_logical_record_id(dataset, &target_key)
        .unwrap_or_else(|| format!("restore_error:{target_key_sha256}"));
    json!({
        // This record occupies the original logical key. `error_record_id`
        // is the durable recovery ledger identity for administration.
        "record_id": record_id,
        "record_kind": "restore_error",
        "error_record_id": format!("restore_error:{target_key_sha256}"),
        "restore_error": {
            "target_key": target_key,
            "target_key_sha256": target_key_sha256,
            "source_row_key": source_row_key,
            "source_kind": source_kind,
            "source_id": source_id,
            "operation": operation,
            "error_code": error_code,
            "source_row_preview": source_row_preview,
            "created_at_unix_ms": created_at_unix_ms,
            "updated_at_unix_ms": updated_at_unix_ms,
        },
    })
}

fn business_logical_record_id(dataset: &str, target: &Value) -> Option<String> {
    let target = target.as_object()?;
    let scalar = |field: &str| target.get(field)?.as_str().map(ToOwned::to_owned);
    match dataset {
        "event_records" | "daily_events" | "relationship_records" => scalar("record_id"),
        "cognition_fast_map" | "cognition_records" => scalar("cognition_id"),
        "formal_memory" | "formal_memory_context" => scalar("memory_id"),
        "temporary_knowledge" => scalar("knowledge_id"),
        "social_organizations" => scalar("organization_id"),
        "weekly_journals" | "monthly_journals" | "yearly_journals" => scalar("journal_id"),
        "social_organization_memberships" => Some(format!(
            "membership:{}:{}",
            scalar("organization_id")?,
            scalar("person_record_id")?
        )),
        "relationship_person_edges" => Some(format!(
            "relationship_edge:{}:{}",
            scalar("source_record_id")?,
            scalar("target_record_id")?
        )),
        _ => None,
    }
}

fn business_union_sort_key(dataset: &str, row: &Value) -> String {
    if let Some(target) = row
        .get("restore_error")
        .and_then(|value| value.get("target_key"))
    {
        return business_target_sort_key(dataset, target);
    }
    match dataset {
        "formal_memory" | "formal_memory_context" => format!(
            "{:020}\u{1f}{}",
            row.get("experienced_at_unix_ms")
                .and_then(Value::as_u64)
                .unwrap_or(u64::MAX),
            row.get("record_id").and_then(Value::as_str).unwrap_or(""),
        ),
        "social_organization_memberships" => format!(
            "{}\u{1f}{}",
            row.get("organization_id")
                .and_then(Value::as_str)
                .unwrap_or(""),
            row.get("person_record_id")
                .and_then(Value::as_str)
                .unwrap_or(""),
        ),
        "relationship_person_edges" => format!(
            "{}\u{1f}{}",
            row.get("source_record_id")
                .and_then(Value::as_str)
                .unwrap_or(""),
            row.get("target_record_id")
                .and_then(Value::as_str)
                .unwrap_or(""),
        ),
        "cognition_fast_map" => row
            .get("cognition_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        _ => row
            .get("record_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    }
}

fn business_target_sort_key(dataset: &str, target: &Value) -> String {
    let target = target.as_object();
    let text = |field: &str| {
        target
            .and_then(|object| object.get(field))
            .and_then(Value::as_str)
            .unwrap_or("")
    };
    match dataset {
        "formal_memory" | "formal_memory_context" => format!(
            "{:020}\u{1f}{}",
            target
                .and_then(|object| object.get("experienced_at_unix_ms"))
                .and_then(Value::as_u64)
                .unwrap_or(u64::MAX),
            text("memory_id"),
        ),
        "social_organization_memberships" => {
            format!(
                "{}\u{1f}{}",
                text("organization_id"),
                text("person_record_id")
            )
        }
        "relationship_person_edges" => {
            format!(
                "{}\u{1f}{}",
                text("source_record_id"),
                text("target_record_id")
            )
        }
        "cognition_fast_map" | "cognition_records" => text("cognition_id").to_owned(),
        "temporary_knowledge" => text("knowledge_id").to_owned(),
        "social_organizations" => text("organization_id").to_owned(),
        "weekly_journals" | "monthly_journals" | "yearly_journals" => text("journal_id").to_owned(),
        _ => text("record_id").to_owned(),
    }
}

fn business_row_is_replaced_by_restore_error(
    dataset: &str,
    row: &Value,
    restore_errors: &[Value],
) -> bool {
    restore_errors.iter().any(|error| {
        let target = error
            .get("restore_error")
            .and_then(|value| value.get("target_key"))
            .and_then(Value::as_object);
        let Some(target) = target else {
            return false;
        };
        match dataset {
            "social_organization_memberships" => {
                row.get("organization_id") == target.get("organization_id")
                    && row.get("person_record_id") == target.get("person_record_id")
            }
            "relationship_person_edges" => {
                row.get("source_record_id") == target.get("source_record_id")
                    && row.get("target_record_id") == target.get("target_record_id")
            }
            "formal_memory" | "formal_memory_context" => {
                row.get("record_id") == target.get("memory_id")
            }
            "temporary_knowledge" => row.get("record_id") == target.get("knowledge_id"),
            "social_organizations" => row.get("record_id") == target.get("organization_id"),
            "cognition_fast_map" => row.get("cognition_id") == target.get("cognition_id"),
            "cognition_records" => row.get("record_id") == target.get("cognition_id"),
            _ => {
                row.get("record_id") == target.get("record_id")
                    || row.get("record_id") == target.get("journal_id")
            }
        }
    })
}

fn validate_cognition_audit_request(
    request: &RuntimeCognitionAuditRequest,
) -> Result<(), XingshiFormalError> {
    validate_identifier(&request.workspace_id)?;
    validate_text(&request.audit_reason, false, 512)?;
    for value in [
        request.cognition_id.as_deref(),
        request.revision_id.as_deref(),
        request.origin_run_id.as_deref(),
        request.commit_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        validate_identifier(value)?;
    }
    match request.action.as_str() {
        "read"
            if request.revision_id.is_some()
                && request.cognition_id.is_none()
                && request.origin_run_id.is_none()
                && request.commit_id.is_none()
                && request.limit.is_none()
                && request.offset.is_none()
                && request.byte_offset.unwrap_or(0) <= 536_870_912
                && (1_024..=32_768).contains(&request.max_output_bytes) => {}
        "query"
            if [
                request.cognition_id.as_ref(),
                request.revision_id.as_ref(),
                request.origin_run_id.as_ref(),
                request.commit_id.as_ref(),
            ]
            .iter()
            .any(|value| value.is_some())
                && request.byte_offset.is_none()
                && (1..=50).contains(&request.limit.unwrap_or(20))
                && (1_024..=40_960).contains(&request.max_output_bytes) => {}
        _ => {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
    }
    Ok(())
}

fn query_journal_summaries(
    client: &mut Client,
    kind: &str,
    request: &RuntimeBusinessQueryRequest,
    fetch_limit: i64,
    offset: i64,
) -> Result<Vec<Value>, XingshiFormalError> {
    let query = match kind {
        "weekly" => {
            "SELECT journal_id, title, left(content, 1024) AS content,
                    week_start AS period_start, week_end AS period_end,
                    revision, updated_at_unix_ms
             FROM yichen_xingshi.weekly_journals
             WHERE workspace_id = $1
               AND ($2::text IS NULL OR title ILIKE '%' || $2 || '%'
                    OR content ILIKE '%' || $2 || '%')
             ORDER BY journal_id
             LIMIT $3 OFFSET $4"
        }
        "monthly" => {
            "SELECT journal_id, title, left(content, 1024) AS content,
                    month_start AS period_start, month_end AS period_end,
                    revision, updated_at_unix_ms
             FROM yichen_xingshi.monthly_journals
             WHERE workspace_id = $1
               AND ($2::text IS NULL OR title ILIKE '%' || $2 || '%'
                    OR content ILIKE '%' || $2 || '%')
             ORDER BY journal_id
             LIMIT $3 OFFSET $4"
        }
        "yearly" => {
            "SELECT journal_id, title, left(content, 1024) AS content,
                    year_start AS period_start, year_end AS period_end,
                    revision, updated_at_unix_ms
             FROM yichen_xingshi.yearly_journals
             WHERE workspace_id = $1
               AND ($2::text IS NULL OR title ILIKE '%' || $2 || '%'
                    OR content ILIKE '%' || $2 || '%')
             ORDER BY journal_id
             LIMIT $3 OFFSET $4"
        }
        _ => return Err(integrity_error()),
    };
    client
        .query(
            query,
            &[
                &request.workspace_id,
                &request.query_text,
                &fetch_limit,
                &offset,
            ],
        )
        .map_err(storage)?
        .into_iter()
        .map(|row| {
            Ok(json!({
                "record_id": row.get::<_, String>("journal_id"),
                "title": row.get::<_, String>("title"),
                "content": row.get::<_, String>("content"),
                "period_start": row.get::<_, String>("period_start"),
                "period_end": row.get::<_, String>("period_end"),
                "revision": to_u64(row.get("revision"))?,
                "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
            }))
        })
        .collect()
}

fn bounded_formal_recall_response(
    request: &RuntimeBusinessQueryRequest,
    rows: Vec<Value>,
    high: u64,
    restore_error_count: u64,
    source_path: Option<&FormalMemoryRecallSourcePath>,
) -> Result<Value, XingshiFormalError> {
    let mut response = bounded_paged_response(
        &request.dataset,
        rows,
        request.limit,
        0,
        request.max_output_bytes,
    )?;
    // Reserve room for the gateway's short model-facing search guidance.
    let native_budget = request.max_output_bytes.saturating_sub(256) as usize;
    loop {
        let records = response["records"].as_array().ok_or_else(integrity_error)?;
        let next = if response["truncated"] == true {
            let before_seq = records
                .last()
                .and_then(|row| row["origin_m01_seq"].as_u64())
                .ok_or_else(integrity_error)?;
            Some(
                serde_json::to_string(&FormalRecallCursor {
                    version: 1,
                    workspace_id: request.workspace_id.clone(),
                    dataset: request.dataset.clone(),
                    query_text: request.query_text.clone(),
                    source_path: source_path.cloned(),
                    high_watermark: high,
                    before_seq,
                })
                .map_err(|_| integrity_error())?,
            )
        } else {
            None
        };
        response["next_cursor"] = json!(next);
        response["next_offset"] = Value::Null;
        response["snapshot_high_watermark"] = json!(high);
        response["restore_error_count"] = json!(restore_error_count);
        if canonical_json_bytes(&response)?.len() <= native_budget {
            return Ok(response);
        }
        let records = response["records"]
            .as_array_mut()
            .ok_or_else(integrity_error)?;
        if records.len() <= 1 {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::InvalidRequest,
                "xingshi.formal.business_page_exceeds_output_budget",
            ));
        }
        records.pop();
        let output_bytes = canonical_json_bytes(&records)?.len();
        response["output_bytes"] = json!(output_bytes);
        response["truncated"] = Value::Bool(true);
    }
}

fn bounded_paged_response(
    dataset: &str,
    candidates: Vec<Value>,
    limit: u32,
    offset: u64,
    max_output_bytes: u32,
) -> Result<Value, XingshiFormalError> {
    let mut records = Vec::new();
    for candidate in candidates.iter().take(limit as usize) {
        let mut trial = records.clone();
        trial.push(candidate.clone());
        if canonical_json_bytes(&trial)?.len() > max_output_bytes as usize {
            break;
        }
        records.push(candidate.clone());
    }
    if records.is_empty() && !candidates.is_empty() {
        return Err(XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::InvalidRequest,
            "xingshi.formal.business_page_exceeds_output_budget",
        ));
    }
    let output_bytes = canonical_json_bytes(&records)?.len();
    let output_bytes = u32::try_from(output_bytes).map_err(|_| integrity_error())?;
    let truncated = records.len() < candidates.len();
    let next_offset = if truncated {
        Some(
            offset
                .checked_add(u64::try_from(records.len()).map_err(|_| integrity_error())?)
                .ok_or_else(integrity_error)?,
        )
    } else {
        None
    };
    Ok(json!({
        "dataset": dataset,
        "records": records,
        "limit": limit,
        "offset": offset,
        "next_offset": next_offset,
        "output_bytes": output_bytes,
        "truncated": truncated,
    }))
}

fn bounded_whole_record_context_response(
    candidates: Vec<Value>,
    limit: u32,
    offset: u64,
    max_output_bytes: u32,
) -> Result<Value, XingshiFormalError> {
    let scanned = candidates.len().min(limit as usize);
    let mut records = Vec::new();
    for candidate in candidates.iter().take(scanned) {
        let mut trial = records.clone();
        trial.push(candidate.clone());
        if canonical_json_bytes(&trial)?.len() <= max_output_bytes as usize {
            records.push(candidate.clone());
        }
    }
    let output_bytes =
        u32::try_from(canonical_json_bytes(&records)?.len()).map_err(|_| integrity_error())?;
    let truncated = candidates.len() > scanned;
    let next_offset = if truncated {
        Some(
            offset
                .checked_add(u64::try_from(scanned).map_err(|_| integrity_error())?)
                .ok_or_else(integrity_error)?,
        )
    } else {
        None
    };
    Ok(json!({
        "dataset": "formal_memory_context",
        "records": records,
        "limit": limit,
        "offset": offset,
        "next_offset": next_offset,
        "output_bytes": output_bytes,
        "truncated": truncated,
    }))
}

fn load_business_record(
    client: &mut Client,
    workspace_id: &str,
    dataset: &str,
    record_id: &str,
    revision: i64,
) -> Result<Option<Value>, XingshiFormalError> {
    let row = match dataset {
        "event_records" | "daily_events" => client
            .query_opt(
                "SELECT record_id, summary, notes, score, occurred_week,
                        start_memory_ref, cutoff_date,
                        experienced_start_unix_ms, experienced_end_unix_ms,
                        source_refs_json, origin_run_id, origin_step_id,
                        origin_item_index, revision, created_at_unix_ms,
                        updated_at_unix_ms
                 FROM yichen_xingshi.event_records
                 WHERE workspace_id = $1 AND record_id = $2 AND revision = $3",
                &[&workspace_id, &record_id, &revision],
            )
            .map_err(storage)?
            .map(|row| {
                json!({
                    "record_id": row.get::<_, String>("record_id"),
                    "summary": row.get::<_, String>("summary"),
                    "notes": row.get::<_, Option<String>>("notes"),
                    "score": row.get::<_, Option<i16>>("score"),
                    "occurred_week": row.get::<_, String>("occurred_week"),
                    "start_memory_ref": row.get::<_, Option<String>>("start_memory_ref"),
                    "cutoff_date": row.get::<_, Option<String>>("cutoff_date"),
                    "experienced_start_unix_ms": row.get::<_, Option<i64>>("experienced_start_unix_ms"),
                    "experienced_end_unix_ms": row.get::<_, Option<i64>>("experienced_end_unix_ms"),
                    "source_refs": row.get::<_, Value>("source_refs_json"),
                    "origin_run_id": row.get::<_, Option<String>>("origin_run_id"),
                    "origin_step_id": row.get::<_, Option<String>>("origin_step_id"),
                    "origin_item_index": row.get::<_, Option<i32>>("origin_item_index"),
                    "revision": row.get::<_, i64>("revision"),
                    "created_at_unix_ms": row.get::<_, i64>("created_at_unix_ms"),
                    "updated_at_unix_ms": row.get::<_, i64>("updated_at_unix_ms"),
                })
            }),
        "cognition_records" => client
            .query_opt(
                "SELECT cognition_id, content, notes, score, tags_json,
                        source_refs_json, classification_basis, short_summary,
                        domain, action_hint, revision, created_at_unix_ms,
                        updated_at_unix_ms
                 FROM yichen_xingshi.cognition_records
                 WHERE workspace_id = $1 AND cognition_id = $2 AND revision = $3",
                &[&workspace_id, &record_id, &revision],
            )
            .map_err(storage)?
            .map(|row| {
                json!({
                    "record_id": row.get::<_, String>("cognition_id"),
                    "content": row.get::<_, String>("content"),
                    "notes": row.get::<_, Option<String>>("notes"),
                    "score": row.get::<_, Option<i16>>("score"),
                    "tags": row.get::<_, Option<Value>>("tags_json"),
                    "source_refs": row.get::<_, Value>("source_refs_json"),
                    "classification_basis": row.get::<_, Option<String>>("classification_basis"),
                    "short_summary": row.get::<_, Option<String>>("short_summary"),
                    "domain": row.get::<_, Option<String>>("domain"),
                    "action_hint": row.get::<_, Option<String>>("action_hint"),
                    "revision": row.get::<_, i64>("revision"),
                    "created_at_unix_ms": row.get::<_, i64>("created_at_unix_ms"),
                    "updated_at_unix_ms": row.get::<_, i64>("updated_at_unix_ms"),
                })
            }),
        "formal_memory" => load_formal_memory_record(client, workspace_id, record_id, revision)?,
        "temporary_knowledge" => client
            .query_opt(
                concat!("SELECT knowledge_id, content, classification_basis, notes, tags_json,
                        source_refs_json,
                        recorded_at_unix_ms, revision, created_at_unix_ms,
                        updated_at_unix_ms
                 FROM yichen_xingshi.temporary_knowledge_records
                 WHERE workspace_id = $1 AND knowledge_id = $2 AND revision = $3
                   AND ", crate::knowledge::live_temporary_knowledge_sql!()),
                &[&workspace_id, &record_id, &revision],
            )
            .map_err(storage)?
            .map(|row| {
                json!({
                    "record_id": row.get::<_, String>("knowledge_id"),
                    "content": row.get::<_, String>("content"),
                    "classification_basis": row.get::<_, Option<String>>("classification_basis"),
                    "notes": row.get::<_, Option<String>>("notes"),
                    "tags": row.get::<_, Option<Value>>("tags_json"),
                    "source_refs": row.get::<_, Value>("source_refs_json"),
                    "recorded_at_unix_ms": row.get::<_, i64>("recorded_at_unix_ms"),
                    "revision": row.get::<_, i64>("revision"),
                    "created_at_unix_ms": row.get::<_, i64>("created_at_unix_ms"),
                    "updated_at_unix_ms": row.get::<_, i64>("updated_at_unix_ms"),
                })
            }),
        "social_organizations" => {
            load_social_organization_record(client, workspace_id, record_id, revision)?
        }
        "relationship_records" => {
            load_relationship_record(client, workspace_id, record_id, revision)?
        }
        "weekly_journals" => {
            load_journal_record(client, "weekly", workspace_id, record_id, revision)?
        }
        "monthly_journals" => {
            load_journal_record(client, "monthly", workspace_id, record_id, revision)?
        }
        "yearly_journals" => {
            load_journal_record(client, "yearly", workspace_id, record_id, revision)?
        }
        _ => {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
    };
    Ok(row)
}

fn load_formal_memory_record(
    client: &mut Client,
    workspace_id: &str,
    record_id: &str,
    revision: i64,
) -> Result<Option<Value>, XingshiFormalError> {
    // Resolve canonical IDs and explicit legacy/M01 aliases through the
    // global registry before touching the partitioned parent.  Two distinct
    // targets for one lookup key are corruption, never a reason to guess.
    let identities = client
        .query(
            "SELECT DISTINCT identity.canonical_memory_id,
                    identity.identity_kind, identity.physical_memory_id,
                    identity.experienced_at_unix_ms
             FROM yichen_xingshi.formal_memory_identity_registry AS identity
             LEFT JOIN yichen_xingshi.formal_memory_identity_aliases AS alias
               ON alias.workspace_id = identity.workspace_id
              AND alias.canonical_memory_id = identity.canonical_memory_id
             WHERE identity.workspace_id = $1
               AND (identity.canonical_memory_id = $2 OR alias.alias_id = $2)
             ORDER BY identity.canonical_memory_id
             LIMIT 2",
            &[&workspace_id, &record_id],
        )
        .map_err(storage)?;
    let identity = match identities.as_slice() {
        [] => return Ok(None),
        [identity] => identity,
        _ => return Err(integrity_error()),
    };
    let canonical_memory_id = identity.get::<_, String>("canonical_memory_id");
    let identity_kind = identity.get::<_, String>("identity_kind");
    let physical_memory_id = identity.get::<_, String>("physical_memory_id");
    let experienced_at_unix_ms = identity.get::<_, i64>("experienced_at_unix_ms");

    let rows = client
        .query(
            "SELECT memory.memory_id, memory.memory_channel_scope_id,
                    memory.experienced_at_unix_ms, memory.memory_kind,
                    memory.content, memory.context_json, memory.source_refs_json,
                    memory.importance, memory.is_core, memory.source_thread_id,
                    memory.source_run_id, memory.source_event_id, memory.revision,
                    memory.created_at_unix_ms, memory.updated_at_unix_ms,
                    memory.origin_m01_seq, memory.origin_m01_information_id,
                    memory.origin_m01_final_hash,
                    memory.origin_m01_journal_content_hash,
                    memory.final_standard_information_json,
                    memory.canonical_memory_id, memory.zone_schema_version,
                    memory.path_json, memory.memory_type,
                    memory.source_identity_json, memory.body_parts_json,
                    memory.relations_json, memory.memory_status,
                    memory.status_report_json,
                    watermark.highest_contiguous_origin_m01_seq
             FROM yichen_xingshi.formal_memory_records_logical AS memory
             LEFT JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark
               ON watermark.workspace_id = memory.workspace_id
             WHERE memory.workspace_id = $1
               AND memory.memory_id = $2
               AND memory.experienced_at_unix_ms = $3
               AND memory.revision = $4
             LIMIT 2",
            &[
                &workspace_id,
                &physical_memory_id,
                &experienced_at_unix_ms,
                &revision,
            ],
        )
        .map_err(storage)?;
    let row = match rows.as_slice() {
        [] => return Ok(None),
        [row] => row,
        _ => return Err(integrity_error()),
    };
    let origin_m01_seq = row.get::<_, Option<i64>>("origin_m01_seq");
    if identity_kind == "current" {
        let watermark = row
            .get::<_, Option<i64>>("highest_contiguous_origin_m01_seq")
            .ok_or_else(integrity_error)?;
        if origin_m01_seq.is_none_or(|sequence| sequence > watermark)
            || row
                .get::<_, Option<String>>("canonical_memory_id")
                .as_deref()
                != Some(canonical_memory_id.as_str())
            || row.get::<_, Option<i32>>("zone_schema_version") != Some(1)
        {
            return Err(integrity_error());
        }
    } else if identity_kind != "legacy" {
        return Err(integrity_error());
    }

    let mut value = json!({
        "record_id": canonical_memory_id,
        "source_path_ref": row.get::<_, String>("memory_channel_scope_id"),
        "experienced_at_unix_ms": row.get::<_, i64>("experienced_at_unix_ms"),
        "memory_kind": row.get::<_, String>("memory_kind"),
        "content": row.get::<_, String>("content"),
        "context": row.get::<_, Value>("context_json"),
        "source_refs": row.get::<_, Value>("source_refs_json"),
        "importance": row.get::<_, i16>("importance"),
        "is_core": row.get::<_, bool>("is_core"),
        "source_thread_id": row.get::<_, Option<String>>("source_thread_id"),
        "source_run_id": row.get::<_, Option<String>>("source_run_id"),
        "source_event_id": row.get::<_, Option<String>>("source_event_id"),
        "origin_m01_seq": origin_m01_seq,
        "origin_m01_information_id": row.get::<_, Option<String>>("origin_m01_information_id"),
        "origin_m01_final_hash": row.get::<_, Option<String>>("origin_m01_final_hash"),
        "origin_m01_journal_content_hash": row.get::<_, Option<String>>("origin_m01_journal_content_hash"),
        "final_standard_information": row.get::<_, Option<Value>>("final_standard_information_json"),
        "revision": row.get::<_, i64>("revision"),
        "created_at_unix_ms": row.get::<_, i64>("created_at_unix_ms"),
        "updated_at_unix_ms": row.get::<_, i64>("updated_at_unix_ms"),
    });
    if identity_kind == "current" {
        let object = value.as_object_mut().ok_or_else(integrity_error)?;
        object.insert(
            "canonical_memory_id".to_owned(),
            Value::String(row.get("canonical_memory_id")),
        );
        object.insert("zone_schema_version".to_owned(), json!(1));
        object.insert("path".to_owned(), row.get("path_json"));
        object.insert(
            "memory_type".to_owned(),
            Value::String(row.get("memory_type")),
        );
        object.insert(
            "source_identity".to_owned(),
            row.get("source_identity_json"),
        );
        object.insert("body_parts".to_owned(), row.get("body_parts_json"));
        object.insert("relations".to_owned(), row.get("relations_json"));
        object.insert(
            "memory_status".to_owned(),
            json!({
                "state": row.get::<_, String>("memory_status"),
                "objective_report": row.get::<_, Option<Value>>("status_report_json"),
            }),
        );
    }
    Ok(Some(value))
}

fn load_social_organization_record(
    client: &mut Client,
    workspace_id: &str,
    record_id: &str,
    revision: i64,
) -> Result<Option<Value>, XingshiFormalError> {
    let organization = client
        .query_opt(
            "SELECT organization_id, organization_kind, title, perception,
                    member_notes, acquaintance_notes, memo, tags_json, revision,
                    source_refs_json, created_at_unix_ms, updated_at_unix_ms
             FROM yichen_xingshi.social_organizations
             WHERE workspace_id = $1 AND organization_id = $2 AND revision = $3",
            &[&workspace_id, &record_id, &revision],
        )
        .map_err(storage)?;
    let Some(organization) = organization else {
        return Ok(None);
    };
    let memberships = client
        .query(
            "SELECT person_record_id, relation_label, notes, source_refs_json,
                    created_at_unix_ms, updated_at_unix_ms
             FROM yichen_xingshi.social_organization_memberships
             WHERE workspace_id = $1 AND organization_id = $2
             ORDER BY person_record_id",
            &[&workspace_id, &record_id],
        )
        .map_err(storage)?
        .into_iter()
        .map(|membership| {
            json!({
                "person_record_id": membership.get::<_, String>("person_record_id"),
                "relation_label": membership.get::<_, String>("relation_label"),
                "notes": membership.get::<_, Option<String>>("notes"),
                "source_refs": membership.get::<_, Value>("source_refs_json"),
                "created_at_unix_ms": membership.get::<_, i64>("created_at_unix_ms"),
                "updated_at_unix_ms": membership.get::<_, i64>("updated_at_unix_ms"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Some(json!({
        "record_id": organization.get::<_, String>("organization_id"),
        "organization_kind": organization.get::<_, String>("organization_kind"),
        "title": organization.get::<_, String>("title"),
        "perception": organization.get::<_, Option<String>>("perception"),
        "member_notes": organization.get::<_, Option<String>>("member_notes"),
        "acquaintance_notes": organization.get::<_, Option<String>>("acquaintance_notes"),
        "memo": organization.get::<_, Option<String>>("memo"),
        "tags": organization.get::<_, Option<Value>>("tags_json"),
        "source_refs": organization.get::<_, Value>("source_refs_json"),
        "memberships": memberships,
        "revision": organization.get::<_, i64>("revision"),
        "created_at_unix_ms": organization.get::<_, i64>("created_at_unix_ms"),
        "updated_at_unix_ms": organization.get::<_, i64>("updated_at_unix_ms"),
    })))
}

// The relationship list is intentionally only a discovery index.  This exact
// reader is the place where the full authoritative person row and its
// rebuildable graph projections meet, so callers can distinguish a real empty
// edge list from a missing or stale projection.
fn load_relationship_record(
    client: &mut Client,
    workspace_id: &str,
    record_id: &str,
    revision: i64,
) -> Result<Option<Value>, XingshiFormalError> {
    let relationship = client
        .query_opt(
            "SELECT record_id, person_id, occurred_week, source_refs_json,
                    origin_run_id, origin_step_id, origin_item_index, revision,
                    created_at_unix_ms, updated_at_unix_ms,
                    objective_identity_attributes_json, channel_identity_index_json, channel_identities_json,
                    objective_relationships_json, subjective_relationships_json,
                    subjective_affinity, knowledge_and_experiences_json,
                    long_term_summary, temporary_notes, person_relationships_json,
                    permission_group_id,
                    CASE WHEN person_id = $4 OR record_id = $4
                        THEN to_jsonb(relationship) END AS beichen_self_row
             FROM yichen_xingshi.relationship_records AS relationship
             WHERE workspace_id = $1 AND record_id = $2 AND revision = $3",
            &[&workspace_id, &record_id, &revision, &crate::BEICHEN_SELF_PERSON_ID],
        )
        .map_err(storage)?;
    let Some(relationship) = relationship else {
        return Ok(None);
    };
    if let Some(self_row) = relationship.get::<_, Option<Value>>("beichen_self_row") {
        crate::self_identity::validate_current_row(
            workspace_id, relationship.get::<_, &str>("person_id"), &self_row,
        )?;
    }
    let stored_record_id = relationship.get::<_, String>("record_id");
    let projection_query = format!(
        "SELECT ({RELATIONSHIP_PERSON_EDGES_CURRENT_SQL})
             AS person_relationships_projection_current
         FROM yichen_xingshi.relationship_records relationship
         WHERE relationship.workspace_id = $1 AND relationship.record_id = $2"
    );
    let projection_current = client
        .query_one(&projection_query, &[&workspace_id, &stored_record_id])
        .map_err(storage)?
        .get::<_, bool>("person_relationships_projection_current");
    let projection_edges = client
        .query(
            "SELECT edge.target_record_id, target.person_id,
                    edge.relation_labels_json, edge.source_refs_json,
                    edge.origin_run_id, edge.origin_step_id, edge.origin_item_index,
                    edge.mutation_id, edge.revision, edge.created_at_unix_ms,
                    edge.updated_at_unix_ms
             FROM yichen_xingshi.relationship_person_edges edge
             JOIN yichen_xingshi.relationship_records target
               ON target.workspace_id = edge.workspace_id
              AND target.record_id = edge.target_record_id
             WHERE edge.workspace_id = $1 AND edge.source_record_id = $2
             ORDER BY target.person_id, edge.target_record_id",
            &[&workspace_id, &stored_record_id],
        )
        .map_err(storage)?
        .into_iter()
        .map(|edge| {
            json!({
                "target_record_id": edge.get::<_, String>("target_record_id"),
                "target_person_id": edge.get::<_, String>("person_id"),
                "relation_labels": edge.get::<_, Value>("relation_labels_json"),
                "source_refs": edge.get::<_, Value>("source_refs_json"),
                "origin_run_id": edge.get::<_, Option<String>>("origin_run_id"),
                "origin_step_id": edge.get::<_, Option<String>>("origin_step_id"),
                "origin_item_index": edge.get::<_, Option<i32>>("origin_item_index"),
                "mutation_id": edge.get::<_, Option<String>>("mutation_id"),
                "revision": edge.get::<_, i64>("revision"),
                "created_at_unix_ms": edge.get::<_, i64>("created_at_unix_ms"),
                "updated_at_unix_ms": edge.get::<_, i64>("updated_at_unix_ms"),
            })
        })
        .collect::<Vec<_>>();
    let organization_memberships = client
        .query(
            "SELECT membership.organization_id, organization.title,
                    organization.organization_kind, membership.relation_label,
                    membership.notes, membership.source_refs_json,
                    membership.created_at_unix_ms, membership.updated_at_unix_ms
             FROM yichen_xingshi.social_organization_memberships membership
             JOIN yichen_xingshi.social_organizations organization
               ON organization.workspace_id = membership.workspace_id
              AND organization.organization_id = membership.organization_id
             WHERE membership.workspace_id = $1
               AND membership.person_record_id = $2
             ORDER BY organization.title, membership.organization_id",
            &[&workspace_id, &stored_record_id],
        )
        .map_err(storage)?
        .into_iter()
        .map(|membership| {
            json!({
                "organization_id": membership.get::<_, String>("organization_id"),
                "title": membership.get::<_, String>("title"),
                "organization_kind": membership.get::<_, String>("organization_kind"),
                "relation_label": membership.get::<_, String>("relation_label"),
                "notes": membership.get::<_, Option<String>>("notes"),
                "source_refs": membership.get::<_, Value>("source_refs_json"),
                "created_at_unix_ms": membership.get::<_, i64>("created_at_unix_ms"),
                "updated_at_unix_ms": membership.get::<_, i64>("updated_at_unix_ms"),
            })
        })
        .collect::<Vec<_>>();
    let organization_member_edges = client
        .query(
            "SELECT own.organization_id, organization.title AS organization_title,
                    peer.person_record_id, peer_person.person_id,
                    peer_person.objective_identity_attributes_json,
                    peer.relation_label, peer.notes, peer.updated_at_unix_ms
             FROM yichen_xingshi.social_organization_memberships own
             JOIN yichen_xingshi.social_organizations organization
               ON organization.workspace_id = own.workspace_id
              AND organization.organization_id = own.organization_id
             JOIN yichen_xingshi.social_organization_memberships peer
               ON peer.workspace_id = own.workspace_id
              AND peer.organization_id = own.organization_id
              AND peer.person_record_id <> own.person_record_id
             JOIN yichen_xingshi.relationship_records peer_person
               ON peer_person.workspace_id = peer.workspace_id
              AND peer_person.record_id = peer.person_record_id
             WHERE own.workspace_id = $1
               AND own.person_record_id = $2
             ORDER BY organization.title, own.organization_id, peer_person.person_id",
            &[&workspace_id, &stored_record_id],
        )
        .map_err(storage)?
        .into_iter()
        .map(|edge| {
            json!({
                "organization_id": edge.get::<_, String>("organization_id"),
                "organization_title": edge.get::<_, String>("organization_title"),
                "member_record_id": edge.get::<_, String>("person_record_id"),
                "member_person_id": edge.get::<_, String>("person_id"),
                "member_objective_identity_attributes": edge.get::<_, Value>(
                    "objective_identity_attributes_json"
                ),
                "relation_label": edge.get::<_, String>("relation_label"),
                "notes": edge.get::<_, Option<String>>("notes"),
                "updated_at_unix_ms": edge.get::<_, i64>("updated_at_unix_ms"),
            })
        })
        .collect::<Vec<_>>();
    let objective_relationships = relationship.get::<_, Value>("objective_relationships_json");
    let subjective_relationships = relationship.get::<_, Value>("subjective_relationships_json");
    let subjective_affinity = relationship.get::<_, i16>("subjective_affinity");
    let person_relationships = relationship.get::<_, Value>("person_relationships_json");
    Ok(Some(json!({
        "record_id": stored_record_id,
        "person_id": relationship.get::<_, String>("person_id"),
        "occurred_week": relationship.get::<_, String>("occurred_week"),
        "source_refs": relationship.get::<_, Value>("source_refs_json"),
        "objective_identity_attributes": relationship.get::<_, Value>("objective_identity_attributes_json"),
        "channel_identity_index": relationship.get::<_, Value>("channel_identity_index_json"),
        "channel_identities": relationship.get::<_, Value>("channel_identities_json"),
        "objective_relationships": objective_relationships,
        "subjective_relationships": subjective_relationships,
        "subjective_affinity": subjective_affinity,
        "knowledge_and_experiences": relationship.get::<_, Value>("knowledge_and_experiences_json"),
        "long_term_summary": relationship.get::<_, String>("long_term_summary"),
        "temporary_notes": relationship.get::<_, Option<String>>("temporary_notes"),
        "permission_group_id": relationship.get::<_, String>("permission_group_id"),
        "person_relationships": person_relationships.clone(),
        "relationship_person_edges": projection_edges,
        "person_relationships_projection_current": projection_current,
        "organizations": organization_memberships.clone(),
        "relationship_graph": {
            "beichen_edge": {
                "target_node": "beichen_core",
                "objective_relationships": objective_relationships,
                "subjective_relationships": subjective_relationships,
                "subjective_affinity": subjective_affinity,
            },
            "person_edges": person_relationships,
            "organization_memberships": organization_memberships,
            "organization_member_edges": organization_member_edges,
        },
        "origin_run_id": relationship.get::<_, Option<String>>("origin_run_id"),
        "origin_step_id": relationship.get::<_, Option<String>>("origin_step_id"),
        "origin_item_index": relationship.get::<_, Option<i32>>("origin_item_index"),
        "revision": relationship.get::<_, i64>("revision"),
        "created_at_unix_ms": relationship.get::<_, i64>("created_at_unix_ms"),
        "updated_at_unix_ms": relationship.get::<_, i64>("updated_at_unix_ms"),
    })))
}

fn load_journal_record(
    client: &mut Client,
    kind: &str,
    workspace_id: &str,
    record_id: &str,
    revision: i64,
) -> Result<Option<Value>, XingshiFormalError> {
    let query = match kind {
        "weekly" => {
            "SELECT journal_id, title, content, week_start AS period_start,
                    week_end AS period_end, NULL::text AS last_month_plan_review,
                    NULL::text AS new_month_plan, source_refs_json,
                    origin_run_id, origin_step_id, revision,
                    created_at_unix_ms, updated_at_unix_ms
             FROM yichen_xingshi.weekly_journals
             WHERE workspace_id = $1 AND journal_id = $2 AND revision = $3"
        }
        "monthly" => {
            "SELECT journal_id, title, content, month_start AS period_start,
                    month_end AS period_end, last_month_plan_review,
                    new_month_plan, source_refs_json, origin_run_id,
                    origin_step_id, revision, created_at_unix_ms,
                    updated_at_unix_ms
             FROM yichen_xingshi.monthly_journals
             WHERE workspace_id = $1 AND journal_id = $2 AND revision = $3"
        }
        "yearly" => {
            "SELECT journal_id, title, content, year_start AS period_start,
                    year_end AS period_end, NULL::text AS last_month_plan_review,
                    NULL::text AS new_month_plan, source_refs_json,
                    origin_run_id, origin_step_id, revision,
                    created_at_unix_ms, updated_at_unix_ms
             FROM yichen_xingshi.yearly_journals
             WHERE workspace_id = $1 AND journal_id = $2 AND revision = $3"
        }
        _ => return Err(integrity_error()),
    };
    client
        .query_opt(query, &[&workspace_id, &record_id, &revision])
        .map_err(storage)
        .map(|row| {
            row.map(|row| {
                json!({
                    "record_id": row.get::<_, String>("journal_id"),
                    "title": row.get::<_, String>("title"),
                    "content": row.get::<_, String>("content"),
                    "period_start": row.get::<_, String>("period_start"),
                    "period_end": row.get::<_, String>("period_end"),
                    "last_month_plan_review": row.get::<_, Option<String>>("last_month_plan_review"),
                    "new_month_plan": row.get::<_, Option<String>>("new_month_plan"),
                    "source_refs": row.get::<_, Value>("source_refs_json"),
                    "origin_run_id": row.get::<_, Option<String>>("origin_run_id"),
                    "origin_step_id": row.get::<_, Option<String>>("origin_step_id"),
                    "revision": row.get::<_, i64>("revision"),
                    "created_at_unix_ms": row.get::<_, i64>("created_at_unix_ms"),
                    "updated_at_unix_ms": row.get::<_, i64>("updated_at_unix_ms"),
                })
            })
        })
}

fn chunk_canonical_value<T: Serialize>(
    value: &T,
    byte_offset: u64,
    max_output_bytes: u32,
) -> Result<Value, XingshiFormalError> {
    let bytes = canonical_json_bytes(value)?;
    let start = usize::try_from(byte_offset).map_err(|_| invalid_request_error())?;
    if start >= bytes.len() || std::str::from_utf8(&bytes[..start]).is_err() {
        return Err(invalid_request_error());
    }
    let mut end = start
        .saturating_add(max_output_bytes as usize)
        .min(bytes.len());
    while end > start && std::str::from_utf8(&bytes[start..end]).is_err() {
        end -= 1;
    }
    if end == start {
        return Err(invalid_request_error());
    }
    let chunk = &bytes[start..end];
    let chunk_text = std::str::from_utf8(chunk)
        .map_err(|_| integrity_error())?
        .to_owned();
    Ok(json!({
        "byte_offset": byte_offset,
        "chunk_text": chunk_text,
        "chunk_bytes": chunk.len(),
        "total_bytes": bytes.len(),
        "next_offset": if end < bytes.len() { Some(end as u64) } else { None },
    }))
}

fn invalid_request_error() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)
}

fn ensure_same_period_window(
    request: &ClaimPeriodRequest,
    run: &FormalRunRecord,
) -> Result<(), XingshiFormalError> {
    if run.workspace_id != request.workspace_id
        || run.task_kind != request.task_kind
        || run.period_key != request.period_key
        || run.timezone_name != request.timezone_name
        || run.window_start_unix_ms != request.window_start_unix_ms
        || run.window_end_exclusive_unix_ms != request.window_end_exclusive_unix_ms
    {
        return Err(if request.task_kind == FormalTaskKind::YearlyJournal {
            XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::Conflict, "xingshi.formal.yearly_period_conflict")
        } else { XingshiFormalError::new(XingshiFormalErrorKind::Conflict) });
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FormalPeriodHeadFence {
    run_id: String,
    generation: u64,
    revision: u64,
    updated_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
struct FormalPeriodHeadJobSnapshot {
    job_id: String,
    workspace_id: String,
    state: JobState,
    record: JobRecord,
}

fn parse_persisted_job_state(value: &str) -> Result<JobState, XingshiFormalError> {
    match value {
        "queued" => Ok(JobState::Queued),
        "running" => Ok(JobState::Running),
        "paused" => Ok(JobState::Paused),
        "cancelled" => Ok(JobState::Cancelled),
        "succeeded" => Ok(JobState::Succeeded),
        "failed" => Ok(JobState::Failed),
        _ => Err(integrity_error()),
    }
}

fn missing_period_head(task_kind: FormalTaskKind, period_key: &str) -> FormalPeriodHeadResult {
    FormalPeriodHeadResult {
        task_kind,
        period_key: period_key.to_owned(),
        head: None,
        formal_completion_confirmed: false,
    }
}

struct FormalPeriodHeadExpectation<'a> {
    workspace_id: &'a str,
    expected_created_by: &'a str,
    task_kind: FormalTaskKind,
    period_key: &'a str,
}

fn assemble_period_head(
    expectation: FormalPeriodHeadExpectation<'_>,
    fence: FormalPeriodHeadFence,
    run: FormalRunRecord,
    receipt: Option<FormalRunReceipt>,
    job: FormalPeriodHeadJobSnapshot,
) -> Result<FormalPeriodHeadResult, XingshiFormalError> {
    if validate_identifier(&fence.run_id).is_err()
        || fence.revision == 0
        || fence.updated_at_unix_ms == 0
        || fence.run_id != run.run_id
        || fence.generation != run.generation
    {
        return Err(integrity_error());
    }
    let (receipt_id, receipt_status, completed_at_unix_ms) =
        validate_formal_run_completion(expectation, &run, receipt.as_ref(), &job)?;
    let completed = matches!(
        run.status,
        FormalRunStatus::Completed | FormalRunStatus::CompletedNoop
    );
    Ok(FormalPeriodHeadResult {
        task_kind: run.task_kind,
        period_key: run.period_key,
        head: Some(FormalPeriodHeadRecord {
            run_id: run.run_id,
            job_id: run.job_id,
            generation: run.generation,
            run_status: run.status,
            run_revision: run.revision,
            updated_at_unix_ms: fence.updated_at_unix_ms,
            head_revision: fence.revision,
            receipt_id,
            receipt_status,
            completed_at_unix_ms,
            job: job.record,
        }),
        formal_completion_confirmed: completed,
    })
}

fn validate_formal_run_completion(
    expectation: FormalPeriodHeadExpectation<'_>,
    run: &FormalRunRecord,
    receipt: Option<&FormalRunReceipt>,
    job: &FormalPeriodHeadJobSnapshot,
) -> Result<(Option<String>, Option<FormalRunStatus>, Option<u64>), XingshiFormalError> {
    let FormalPeriodHeadExpectation {
        workspace_id,
        expected_created_by,
        task_kind,
        period_key,
    } = expectation;
    if validate_identifier(&run.run_id).is_err()
        || validate_identifier(&run.job_id).is_err()
        || run.revision == 0
        || run.workspace_id != workspace_id
        || run.task_kind != task_kind
        || run.period_key != period_key
    {
        return Err(integrity_error());
    }

    job.record.validate().map_err(|_| integrity_error())?;
    if validate_identifier(&job.job_id).is_err()
        || validate_identifier(&job.workspace_id).is_err()
        || validate_identifier(&job.record.created_by).is_err()
        || job.job_id != run.job_id
        || job.workspace_id != workspace_id
        || job.record.job_id != job.job_id
        || job.record.workspace_id != job.workspace_id
        || job.record.job_type != format!("xingshi.formal.{}", task_kind.as_str())
        || job.record.created_by != expected_created_by
        || job.record.state != job.state
    {
        return Err(integrity_error());
    }

    let completed = matches!(
        run.status,
        FormalRunStatus::Completed | FormalRunStatus::CompletedNoop
    );
    let (receipt_id, receipt_status, completed_at_unix_ms) = match receipt {
        Some(receipt) => {
            if validate_identifier(&receipt.receipt_id).is_err()
                || validate_identifier(&receipt.run_id).is_err()
                || !is_lowercase_sha256(&receipt.result_sha256)
                || canonical_sha256(&receipt.result)? != receipt.result_sha256
                || receipt.run_id != run.run_id
                || receipt.status != run.status
                || !matches!(
                    receipt.status,
                    FormalRunStatus::Completed | FormalRunStatus::CompletedNoop
                )
                || receipt.completed_at_unix_ms == 0
            {
                return Err(integrity_error());
            }
            (
                Some(receipt.receipt_id.clone()),
                Some(receipt.status),
                Some(receipt.completed_at_unix_ms),
            )
        }
        None if completed => return Err(integrity_error()),
        None => (None, None, None),
    };

    Ok((receipt_id, receipt_status, completed_at_unix_ms))
}

fn is_lowercase_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

const RUN_SELECT: &str = "SELECT
    run_id, job_id, workspace_id, task_kind, period_key, generation,
    supersedes_run_id, supersession_kind, trigger_kind, status,
    timezone_name, window_start_unix_ms, window_end_exclusive_unix_ms,
    graph_id, graph_hash, binding_version, prompt_bundle_hash,
    output_contract_version, route_json::text AS route_json_text,
    source_manifest_sha256, source_fingerprint_sha256, source_selection_json, error_code, revision,
    created_at_unix_ms, updated_at_unix_ms
    FROM yichen_xingshi.formal_runs";

const STEP_SELECT: &str = "SELECT
    run_id, step_id, step_kind, status, attempt, input_sha256, output_sha256,
    input_artifact_refs_json::text AS input_artifact_refs_json_text,
    output_artifact_ref, beichen_run_id, error_code,
    started_at_unix_ms, finished_at_unix_ms
    FROM yichen_xingshi.formal_steps";

const BARRIER_SELECT: &str = "SELECT
    run_id, barrier_id, barrier_kind, status,
    evidence_json::text AS evidence_json_text, evidence_sha256,
    recorded_at_unix_ms
    FROM yichen_xingshi.formal_barriers";

fn row_to_settings(row: &Row) -> Result<FormalSettingsRecord, XingshiFormalError> {
    Ok(FormalSettingsRecord {
        workspace_id: row.get("workspace_id"),
        enabled: row.get("enabled"),
        timezone_name: row.get("timezone_name"),
        binding_profile_id: row.get("binding_profile_id"),
        revision: to_u64(row.get("revision"))?,
        created_at_unix_ms: to_u64(row.get("created_at_unix_ms"))?,
        updated_at_unix_ms: to_u64(row.get("updated_at_unix_ms"))?,
    })
}

fn row_to_run(row: &Row) -> Result<FormalRunRecord, XingshiFormalError> {
    Ok(FormalRunRecord {
        run_id: row.get("run_id"),
        job_id: row.get("job_id"),
        workspace_id: row.get("workspace_id"),
        task_kind: crate::FormalTaskKind::parse(row.get("task_kind"))?,
        period_key: row.get("period_key"),
        generation: to_u64(row.get("generation"))?,
        supersedes_run_id: row.get("supersedes_run_id"),
        supersession_kind: row
            .get::<_, Option<String>>("supersession_kind")
            .map(|value| FormalRunSupersessionKind::parse(&value))
            .transpose()?,
        trigger_kind: row.get("trigger_kind"),
        status: FormalRunStatus::parse(row.get("status"))?,
        timezone_name: row.get("timezone_name"),
        window_start_unix_ms: to_u64(row.get("window_start_unix_ms"))?,
        window_end_exclusive_unix_ms: to_u64(row.get("window_end_exclusive_unix_ms"))?,
        graph_id: row.get("graph_id"),
        graph_hash: row.get("graph_hash"),
        binding_version: to_u32(row.get("binding_version"))?,
        prompt_bundle_hash: row.get("prompt_bundle_hash"),
        output_contract_version: to_u32(row.get("output_contract_version"))?,
        route: serde_json::from_str(row.get("route_json_text"))
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?,
        source_manifest_sha256: row.get("source_manifest_sha256"),
        source_fingerprint_sha256: row.get("source_fingerprint_sha256"),
        source_selection: row
            .get::<_, Option<Value>>("source_selection_json")
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| integrity_error())?,
        error_code: row.get("error_code"),
        revision: to_u64(row.get("revision"))?,
        created_at_unix_ms: to_u64(row.get("created_at_unix_ms"))?,
        updated_at_unix_ms: to_u64(row.get("updated_at_unix_ms"))?,
    })
}

fn row_to_step(row: &Row) -> Result<FormalStepRecord, XingshiFormalError> {
    Ok(FormalStepRecord {
        run_id: row.get("run_id"),
        step_id: row.get("step_id"),
        step_kind: crate::FormalStepKind::parse(row.get("step_kind"))?,
        status: FormalStepStatus::parse(row.get("status"))?,
        attempt: to_u32(row.get("attempt"))?,
        input_sha256: row.get("input_sha256"),
        output_sha256: row.get("output_sha256"),
        input_artifact_refs: serde_json::from_str(row.get("input_artifact_refs_json_text"))
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?,
        output_artifact_ref: row.get("output_artifact_ref"),
        beichen_run_id: row.get("beichen_run_id"),
        error_code: row.get("error_code"),
        started_at_unix_ms: to_u64(row.get("started_at_unix_ms"))?,
        finished_at_unix_ms: row
            .get::<_, Option<i64>>("finished_at_unix_ms")
            .map(to_u64)
            .transpose()?,
    })
}

fn reflection_memory_record_from_row(
    row: &Row,
) -> Result<FormalMemorySourceRecord, XingshiFormalError> {
    current_formal_memory_source_record_from_row(row)
}

fn latest_reflection_journal_record(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    cutoff_unix_ms: u64,
    evidence_kind: DailySelfReflectionEvidenceKind,
) -> Result<Option<DailySelfReflectionSupportingRecord>, XingshiFormalError> {
    let (query, record_ref_prefix) = match evidence_kind {
        DailySelfReflectionEvidenceKind::WeeklyJournal => (
            "SELECT journal_id, title, content, week_start AS period_start,
                    week_end AS period_end, NULL::text AS last_month_plan_review,
                    NULL::text AS new_month_plan, source_refs_json,
                    origin_run_id, origin_step_id, revision,
                    created_at_unix_ms, updated_at_unix_ms
             FROM yichen_xingshi.weekly_journals
             WHERE workspace_id = $1 AND updated_at_unix_ms < $2
             ORDER BY week_end DESC, updated_at_unix_ms DESC, journal_id DESC
             LIMIT 1",
            "weekly-journal",
        ),
        DailySelfReflectionEvidenceKind::MonthlyJournal => (
            "SELECT journal_id, title, content, month_start AS period_start,
                    month_end AS period_end, last_month_plan_review,
                    new_month_plan, source_refs_json, origin_run_id,
                    origin_step_id, revision, created_at_unix_ms,
                    updated_at_unix_ms
             FROM yichen_xingshi.monthly_journals
             WHERE workspace_id = $1 AND updated_at_unix_ms < $2
             ORDER BY month_end DESC, updated_at_unix_ms DESC, journal_id DESC
             LIMIT 1",
            "monthly-journal",
        ),
        DailySelfReflectionEvidenceKind::YearlyJournal => (
            "SELECT journal_id, title, content, year_start AS period_start,
                    year_end AS period_end, NULL::text AS last_month_plan_review,
                    NULL::text AS new_month_plan, source_refs_json,
                    origin_run_id, origin_step_id, revision,
                    created_at_unix_ms, updated_at_unix_ms
             FROM yichen_xingshi.yearly_journals
             WHERE workspace_id = $1 AND updated_at_unix_ms < $2
             ORDER BY year_end DESC, updated_at_unix_ms DESC, journal_id DESC
             LIMIT 1",
            "yearly-journal",
        ),
        DailySelfReflectionEvidenceKind::DailyEvent => {
            return Err(integrity_error());
        }
    };
    transaction
        .query_opt(query, &[&workspace_id, &to_i64(cutoff_unix_ms)?])
        .map_err(storage)?
        .map(|row| {
            let journal_id = row.get::<_, String>("journal_id");
            let revision = to_u64(row.get("revision"))?;
            Ok(DailySelfReflectionSupportingRecord {
                evidence_kind,
                record_ref: format!("{record_ref_prefix}:{journal_id}:r{revision}"),
                payload: json!({
                    "journal_id": journal_id,
                    "title": row.get::<_, String>("title"),
                    "content": row.get::<_, String>("content"),
                    "period_start": row.get::<_, String>("period_start"),
                    "period_end": row.get::<_, String>("period_end"),
                    "last_month_plan_review":
                        row.get::<_, Option<String>>("last_month_plan_review"),
                    "new_month_plan": row.get::<_, Option<String>>("new_month_plan"),
                    "source_refs": row.get::<_, Value>("source_refs_json"),
                    "origin_run_id": row.get::<_, String>("origin_run_id"),
                    "origin_step_id": row.get::<_, String>("origin_step_id"),
                    "revision": revision,
                    "created_at_unix_ms": to_u64(row.get("created_at_unix_ms"))?,
                    "updated_at_unix_ms": to_u64(row.get("updated_at_unix_ms"))?,
                }),
            })
        })
        .transpose()
}

fn row_to_runtime_fast_map(row: Row) -> Result<RuntimeFastMapHit, XingshiFormalError> {
    Ok(RuntimeFastMapHit {
        cognition_id: row.get("cognition_id"),
        revision: to_u64(row.get("cognition_revision"))?,
        short_summary: row.get("short_summary"),
        tags: row
            .get::<_, Option<String>>("tags_json_text")
            .map(|value| serde_json::from_str(&value).map_err(|_| integrity_error()))
            .transpose()?,
        domain: row.get("domain"),
        action_hint: row.get("action_hint"),
    })
}

pub(crate) fn row_to_runtime_relationship(
    row: Row,
) -> Result<RuntimeRelationshipHit, XingshiFormalError> {
    let index: BTreeMap<String, String> =
        serde_json::from_value(row.get("channel_identity_index_json"))
            .map_err(|_| integrity_error())?;
    let channels = crate::channel_identities::hydrate_channel_identities(
        serde_json::from_value(row.get("channel_identities_json"))
            .map_err(|_| integrity_error())?,
        &index,
    );
    crate::channel_identities::validate_channel_identities(&channels, &index)
        .map_err(|_| integrity_error())?;
    Ok(RuntimeRelationshipHit {
        person_id: row.get("person_id"),
        record_id: row.get("record_id"),
        objective_identity_attributes: serde_json::from_value(
            row.get("objective_identity_attributes_json"),
        )
        .map_err(|_| integrity_error())?,
        channel_identity_index: index,
        channel_identities: channels,
        objective_relationships: serde_json::from_value(row.get("objective_relationships_json"))
            .map_err(|_| integrity_error())?,
        subjective_relationships: serde_json::from_value(row.get("subjective_relationships_json"))
            .map_err(|_| integrity_error())?,
        subjective_affinity: row.get("subjective_affinity"),
        knowledge_and_experiences: serde_json::from_value(
            row.get("knowledge_and_experiences_json"),
        )
        .map_err(|_| integrity_error())?,
        long_term_summary: row.get("long_term_summary"),
        temporary_notes: row.get("temporary_notes"),
        person_relationships: serde_json::from_value(row.get("person_relationships_json"))
            .map_err(|_| integrity_error())?,
        permission_group_id: row.get("permission_group_id"),
        occurred_week: row.get("occurred_week"),
        revision: to_u64(row.get("revision"))?,
    })
}

fn row_to_runtime_cognition(row: &Row) -> Result<RuntimeCognitionRecord, XingshiFormalError> {
    let score = row
        .get::<_, Option<i16>>("score")
        .map(|score| u8::try_from(score).map_err(|_| integrity_error()))
        .transpose()?;
    Ok(RuntimeCognitionRecord {
        cognition_id: row.get("cognition_id"),
        content: row.get("content"),
        notes: row.get("notes"),
        score,
        tags: row
            .get::<_, Option<String>>("tags_json_text")
            .map(|value| serde_json::from_str(&value).map_err(|_| integrity_error()))
            .transpose()?,
        short_summary: row.get("short_summary"),
        domain: row.get("domain"),
        action_hint: row.get("action_hint"),
        revision: to_u64(row.get("revision"))?,
        created_at_unix_ms: to_u64(row.get("created_at_unix_ms"))?,
        updated_at_unix_ms: to_u64(row.get("updated_at_unix_ms"))?,
    })
}

fn validate_runtime_read_request(request: &RuntimeReadRequest) -> Result<(), XingshiFormalError> {
    validate_identifier(&request.workspace_id)?;
    validate_source_adapter(&request.source_id)?;
    validate_external_identity_component(&request.actor_id)?;
    validate_external_identity_component(&request.source_instance_id)?;
    validate_text(&request.query_text, false, 4_096)?;
    if request.fast_map_limit == 0
        || request.fast_map_limit > 4
        || request.relationship_limit > 64
        || request.max_output_bytes < 1_024
        || request.max_output_bytes > 40_960
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn validate_source_adapter(value: &str) -> Result<(), XingshiFormalError> {
    let mut bytes = value.bytes();
    let first = bytes.next();
    if value.len() > 128
        || !first.is_some_and(|byte| byte.is_ascii_alphanumeric())
        || !bytes
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn validate_external_identity_component(value: &str) -> Result<(), XingshiFormalError> {
    if value.is_empty() || value.len() > 2_048 || value.chars().any(char::is_control) {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn validate_runtime_identity_component(
    value: &str,
    max_bytes: usize,
) -> Result<(), XingshiFormalError> {
    if value.is_empty() || value.len() > max_bytes || value.chars().any(char::is_control) {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

pub fn runtime_identity_account_key(
    ingress_domain: &str,
    stable_endpoint: &str,
    channel_account_id: &str,
) -> Result<String, XingshiFormalError> {
    validate_runtime_identity_component(ingress_domain, 128)?;
    validate_runtime_identity_component(stable_endpoint, 2_048)?;
    validate_runtime_identity_component(channel_account_id, 2_048)?;
    let digest = sha256_bytes(
        format!("{ingress_domain}\0{stable_endpoint}\0{channel_account_id}").as_bytes(),
    );
    Ok(format!("account_{}", &digest[..32]))
}

fn runtime_projection_output_bytes(
    fast_map_hits: &[RuntimeFastMapHit],
    relationship_hits: &[RuntimeRelationshipHit],
) -> Result<usize, XingshiFormalError> {
    canonical_json_bytes(&json!({
        "fast_map_hits": fast_map_hits,
        "relationship_hits": relationship_hits,
    }))
    .map(|bytes| bytes.len())
}

fn lexical_query_terms(query_text: &str) -> Vec<String> {
    const MAX_TERMS: usize = 128;

    fn collect(query_text: &str, limit: usize, from_tail: bool) -> Vec<String> {
        let characters = query_text.to_lowercase().chars().collect::<Vec<_>>();
        let mut runs = Vec::new();
        let mut start = 0;
        while start < characters.len() {
            let cjk = is_cjk(characters[start]);
            if !cjk && !characters[start].is_alphanumeric() {
                start += 1;
                continue;
            }
            let mut end = start + 1;
            while end < characters.len()
                && is_cjk(characters[end]) == cjk
                && (cjk || characters[end].is_alphanumeric())
            {
                end += 1;
            }
            runs.push((cjk, &characters[start..end]));
            start = end;
        }
        if from_tail {
            runs.reverse();
        }
        let mut terms = Vec::new();
        let mut seen = BTreeSet::new();
        let mut push_term = |value: String| {
            if !value.is_empty() && seen.insert(value.clone()) {
                terms.push(value);
            }
            terms.len() == limit
        };
        for (cjk, run) in runs {
            if !cjk {
                if run.len() >= 2 && push_term(run.iter().collect()) {
                    return terms;
                }
                continue;
            }
            if run.len() <= 16 && push_term(run.iter().collect()) {
                return terms;
            }
            if from_tail {
                // Share the tail budget between both widths, retaining the original character order.
                for end in (2..=run.len()).rev() {
                    for width in [2_usize, 3] {
                        if end >= width && push_term(run[end - width..end].iter().collect()) {
                            return terms;
                        }
                    }
                }
            } else {
                for width in [2_usize, 3] {
                    for window in run.windows(width) {
                        if push_term(window.iter().collect()) {
                            return terms;
                        }
                    }
                }
            }
        }
        terms
    }

    // Keep every legacy term and its order unless the query actually exceeds the fixed budget.
    let mut terms = collect(query_text, MAX_TERMS + 1, false);
    if terms.len() <= MAX_TERMS {
        return terms;
    }
    terms.truncate(MAX_TERMS / 2);
    let mut seen = terms.iter().cloned().collect::<BTreeSet<_>>();
    for term in collect(query_text, MAX_TERMS / 2, true).into_iter().rev() {
        if seen.insert(term.clone()) {
            terms.push(term);
        }
    }
    terms
}

fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
    )
}

fn row_to_barrier(row: &Row) -> Result<BarrierReceipt, XingshiFormalError> {
    Ok(BarrierReceipt {
        run_id: row.get("run_id"),
        barrier_id: row.get("barrier_id"),
        barrier_kind: crate::model::FormalBarrierKind::parse(row.get("barrier_kind"))?,
        status: BarrierStatus::parse(row.get("status"))?,
        evidence: serde_json::from_str(row.get("evidence_json_text"))
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?,
        evidence_sha256: row.get("evidence_sha256"),
        recorded_at_unix_ms: to_u64(row.get("recorded_at_unix_ms"))?,
    })
}

fn lock_run_record(
    transaction: &mut Transaction<'_>,
    run_id: &str,
) -> Result<FormalRunRecord, XingshiFormalError> {
    transaction
        .query_opt(
            &format!("{RUN_SELECT} WHERE run_id = $1 FOR UPDATE"),
            &[&run_id],
        )
        .map_err(storage)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))
        .and_then(|row| row_to_run(&row))
}

fn job_record_matches_queue_scalars(
    job: &JobRecord,
    scalar_state: &str,
    lease_owner: Option<&str>,
    lease_expires_at_unix_ms: Option<i64>,
) -> bool {
    let expected_scalar = match job.state {
        JobState::Created | JobState::Queued => "queued",
        JobState::Running
        | JobState::PauseRequested
        | JobState::CancelRequested
        | JobState::Interrupted => "running",
        JobState::Paused => "paused",
        JobState::Cancelled => "cancelled",
        JobState::Succeeded => "succeeded",
        JobState::Failed => "failed",
    };
    let requires_lease = matches!(
        job.state,
        JobState::Running | JobState::PauseRequested | JobState::CancelRequested
    );
    scalar_state == expected_scalar
        && lease_owner.is_some() == lease_expires_at_unix_ms.is_some()
        && (!requires_lease || lease_owner.is_some())
        && (requires_lease || lease_owner.is_none())
}

fn lock_period_eligible_run(
    transaction: &mut Transaction<'_>,
    run_id: &str,
) -> Result<FormalRunRecord, XingshiFormalError> {
    let preview = transaction
        .query_opt(&format!("{RUN_SELECT} WHERE run_id = $1"), &[&run_id])
        .map_err(storage)?
        .as_ref()
        .map(row_to_run)
        .transpose()?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
    let period_lock_key = format!(
        "xingshi-formal-period:{}:{}:{}",
        preview.workspace_id,
        preview.task_kind.as_str(),
        preview.period_key
    );
    transaction
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
            &[&period_lock_key],
        )
        .map_err(storage)?;
    let head_run_id = transaction
        .query_opt(
            "SELECT head_run_id
             FROM yichen_xingshi.formal_period_heads
             WHERE workspace_id = $1 AND task_kind = $2 AND period_key = $3
             FOR UPDATE",
            &[
                &preview.workspace_id,
                &preview.task_kind.as_str(),
                &preview.period_key,
            ],
        )
        .map_err(storage)?
        .map(|row| row.get::<_, String>("head_run_id"))
        .ok_or_else(integrity_error)?;
    let run = lock_run_record(transaction, run_id)?;
    if run.workspace_id != preview.workspace_id
        || run.task_kind != preview.task_kind
        || run.period_key != preview.period_key
    {
        return Err(integrity_error());
    }
    let eligible_against_head = head_run_id == run.run_id
        || (run.supersession_kind.is_some()
            && run.supersedes_run_id.as_deref() == Some(head_run_id.as_str()));
    if !eligible_against_head {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    let newer_non_cancelled_exists = transaction
        .query_one(
            "SELECT EXISTS (
                 SELECT 1 FROM yichen_xingshi.formal_runs
                 WHERE workspace_id = $1 AND task_kind = $2 AND period_key = $3
                   AND generation > $4 AND status <> 'cancelled'
             )",
            &[
                &run.workspace_id,
                &run.task_kind.as_str(),
                &run.period_key,
                &to_i64(run.generation)?,
            ],
        )
        .map_err(storage)?
        .get::<_, bool>(0);
    if newer_non_cancelled_exists {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    Ok(run)
}

fn validate_step_kind_for_task(
    task_kind: FormalTaskKind,
    step_kind: FormalStepKind,
) -> Result<(), XingshiFormalError> {
    let allowed = match task_kind {
        FormalTaskKind::DailyEvent => matches!(
            step_kind,
            FormalStepKind::Preflight
                | FormalStepKind::SourceManifest
                | FormalStepKind::DailyEvent
                | FormalStepKind::ContributionCommit
                | FormalStepKind::Finalize
        ),
        FormalTaskKind::DailyCognitionAndTemporaryKnowledge => matches!(
            step_kind,
            FormalStepKind::Preflight
                | FormalStepKind::SourceManifest
                | FormalStepKind::DailyCognitionAndTemporaryKnowledge
                | FormalStepKind::ContributionCommit
                | FormalStepKind::Finalize
        ),
        FormalTaskKind::DailyRelationshipAndOrganization => matches!(
            step_kind,
            FormalStepKind::Preflight
                | FormalStepKind::SourceManifest
                | FormalStepKind::DailyRelationshipAndOrganization
                | FormalStepKind::ContributionCommit
                | FormalStepKind::Finalize
        ),
        FormalTaskKind::WeeklyJournal => matches!(
            step_kind,
            FormalStepKind::Preflight
                | FormalStepKind::SourceManifest
                | FormalStepKind::WeeklyJournalWrite
                | FormalStepKind::ContributionCommit
                | FormalStepKind::Finalize
        ),
        FormalTaskKind::MonthlyJournal => matches!(
            step_kind,
            FormalStepKind::Preflight
                | FormalStepKind::SourceManifest
                | FormalStepKind::MonthlyJournalWrite
                | FormalStepKind::ContributionCommit
                | FormalStepKind::Finalize
        ),
        FormalTaskKind::YearlyJournal => matches!(
            step_kind,
            FormalStepKind::Preflight
                | FormalStepKind::SourceManifest
                | FormalStepKind::YearlyJournalWrite
                | FormalStepKind::ContributionCommit
                | FormalStepKind::Finalize
        ),
        FormalTaskKind::MonthlyBackup => matches!(
            step_kind,
            FormalStepKind::Preflight | FormalStepKind::Backup | FormalStepKind::Finalize
        ),
    };
    if !allowed {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    Ok(())
}

fn validate_execution_lease_fence(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    fence: &FormalExecutionLeaseFence,
    now_unix_ms: i64,
) -> Result<(), XingshiFormalError> {
    if fence.job_id.is_empty()
        || fence.worker_id.is_empty()
        || fence.step_id.is_empty()
        || fence.attempt == 0
        || run.job_id != fence.job_id
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    let row = transaction
        .query_opt(
            "SELECT record_json, lease_expires_at_unix_ms
             FROM yichen_jobs.queue
             WHERE job_id = $1
               AND lease_owner = $2
               AND state = 'running'
             FOR SHARE",
            &[&fence.job_id, &fence.worker_id],
        )
        .map_err(storage)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition))?;
    let database_now: i64 = transaction
        .query_one(
            "SELECT floor(extract(epoch from clock_timestamp()) * 1000)::bigint AS now_unix_ms",
            &[],
        )
        .map_err(storage)?
        .get("now_unix_ms");
    if row.get::<_, i64>("lease_expires_at_unix_ms") <= now_unix_ms.max(database_now) {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    let job = serde_json::from_value::<JobRecord>(row.get("record_json"))
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    job.validate()
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    let current_step = job
        .current_step_id
        .as_deref()
        .and_then(|step_id| job.steps.iter().find(|step| step.step_id == step_id))
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    if job.job_id != run.job_id
        || job.workspace_id != run.workspace_id
        || job.job_type != format!("xingshi.formal.{}", run.task_kind.as_str())
        || job.state != JobState::Running
        || job.current_step_id.as_deref() != Some(fence.step_id.as_str())
        || current_step.step_id != fence.step_id
        || current_step.state != JobStepState::Running
        || current_step.operation != queue_operation_for_step_kind(fence.step_kind)
        || current_step.attempt != fence.attempt
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    Ok(())
}

fn validate_queue_attempt_fence(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    step_kind: FormalStepKind,
    attempt: u32,
    now_unix_ms: i64,
) -> Result<(), XingshiFormalError> {
    let row = transaction
        .query_opt(
            "SELECT record_json
             FROM yichen_jobs.queue
             WHERE job_id = $1
               AND state = 'running'
               AND lease_expires_at_unix_ms > $2
             FOR SHARE",
            &[&run.job_id, &now_unix_ms],
        )
        .map_err(storage)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition))?;
    let job = serde_json::from_value::<JobRecord>(row.get("record_json"))
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    job.validate()
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    let current_step = job
        .current_step_id
        .as_deref()
        .and_then(|step_id| job.steps.iter().find(|step| step.step_id == step_id))
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    if job.job_id != run.job_id
        || job.workspace_id != run.workspace_id
        || job.job_type != format!("xingshi.formal.{}", run.task_kind.as_str())
        || job.state != JobState::Running
        || current_step.state != JobStepState::Running
        || current_step.operation != queue_operation_for_step_kind(step_kind)
        || current_step.attempt != attempt
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    Ok(())
}

fn reconcile_stopped_failed_job_run(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    job: &JobRecord,
    now_unix_ms: u64,
) -> Result<(FormalRunRecord, String), XingshiFormalError> {
    let failed = terminal_failed_job_step(job).ok_or_else(integrity_error)?;
    let error_code = failed
        .error
        .as_ref()
        .map(|error| error.code.clone())
        .ok_or_else(integrity_error)?;
    let rows = transaction
        .query(
            &format!("{STEP_SELECT} WHERE run_id = $1 ORDER BY step_id"),
            &[&run.run_id],
        )
        .map_err(storage)?;
    let steps = rows
        .iter()
        .map(row_to_step)
        .collect::<Result<Vec<_>, _>>()?;
    let running = steps
        .iter()
        .filter(|step| step.status == FormalStepStatus::Running)
        .collect::<Vec<_>>();
    if running.len() > 1 {
        return Err(integrity_error());
    }
    let now = to_i64(
        now_unix_ms
            .max(run.updated_at_unix_ms)
            .max(job.updated_at_unix_ms),
    )?;
    if let Some(step) = running.first() {
        let matched_code = terminal_job_failure_for_step(job, step).ok_or_else(integrity_error)?;
        transaction
            .execute(
                "UPDATE yichen_xingshi.formal_steps
                 SET status = 'failed', error_code = $3,
                     finished_at_unix_ms = COALESCE(finished_at_unix_ms, $4)
                 WHERE run_id = $1 AND step_id = $2 AND status = 'running'",
                &[&run.run_id, &step.step_id, &matched_code, &now],
            )
            .map_err(storage)?;
        refresh_run_status(transaction, &run.run_id, now)?;
    } else {
        if steps.iter().any(|step| step.step_id == failed.step_id) {
            return Err(integrity_error());
        }
        let expected = crate::jobs::build_formal_job(run, job.trace.clone(), &job.created_by)?;
        if !expected
            .steps
            .iter()
            .any(|step| step.step_id == failed.step_id && step.operation == failed.operation)
        {
            return Err(integrity_error());
        }
        touch_run(
            transaction,
            &run.run_id,
            FormalRunStatus::Failed,
            Some(&error_code),
            now,
        )?;
    }
    let failed_run = transaction
        .query_one(&format!("{RUN_SELECT} WHERE run_id = $1"), &[&run.run_id])
        .map_err(storage)
        .and_then(|row| row_to_run(&row))?;
    if failed_run.status != FormalRunStatus::Failed
        || failed_run.error_code.as_deref() != Some(error_code.as_str())
    {
        return Err(integrity_error());
    }
    Ok((failed_run, error_code))
}

fn terminal_job_failure_for_step<'a>(
    job: &'a JobRecord,
    step: &FormalStepRecord,
) -> Option<&'a str> {
    let failed_step = terminal_failed_job_step(job)?;
    if step.status != FormalStepStatus::Running
        || failed_step.step_id != step.step_id
        || failed_step.operation != queue_operation_for_step_kind(step.step_kind)
        || step.attempt == 0
        || step.attempt > failed_step.attempt
    {
        return None;
    }
    // A takeover may fail before restarting the formal step. Preserve that
    // step's actual attempt rather than inventing a lease for the reconciler.
    Some(failed_step.error.as_ref()?.code.as_str())
}

fn terminal_failed_job_step(job: &JobRecord) -> Option<&JobStep> {
    if job.state != JobState::Failed || job.current_step_id.is_some() || job.cancellation.is_some()
    {
        return None;
    }
    let job_error = job.error.as_ref()?;
    let mut failed = job
        .steps
        .iter()
        .filter(|step| step.state == JobStepState::Failed);
    let failed_step = failed.next()?;
    let error = failed_step.error.as_ref()?;
    if failed.next().is_some()
        || job
            .steps
            .iter()
            .any(|step| step.state == JobStepState::Running)
        || failed_step.attempt == 0
        || error.retryability != job_error.retryability
        || failed_step.finished_at_unix_ms.is_none()
    {
        return None;
    }
    // A queue Failed row is terminal for the formal run. Any new attempt must
    // go through the explicit retry API and therefore receives a new revision.
    Some(failed_step)
}

fn queue_operation_for_step_kind(step_kind: FormalStepKind) -> &'static str {
    match step_kind {
        FormalStepKind::Preflight => "xingshi.formal.preflight",
        FormalStepKind::SourceManifest => "xingshi.formal.source_manifest",
        FormalStepKind::DailyEvent => "xingshi.formal.daily_event",
        FormalStepKind::DailyCognitionAndTemporaryKnowledge => {
            "xingshi.formal.daily_cognition_and_temporary_knowledge"
        }
        FormalStepKind::DailyRelationshipAndOrganization => {
            "xingshi.formal.daily_relationship_and_organization"
        }
        FormalStepKind::WeeklyJournalWrite => "xingshi.formal.weekly_journal_write",
        FormalStepKind::MonthlyJournalWrite => "xingshi.formal.monthly_journal_write",
        FormalStepKind::YearlyJournalWrite => "xingshi.formal.yearly_journal_write",
        FormalStepKind::ContributionCommit => "xingshi.formal.commit",
        FormalStepKind::Backup => "xingshi.formal.backup",
        FormalStepKind::Finalize => "xingshi.formal.finalize",
    }
}

fn validate_step_input_gate(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    request: &StartStepRequest,
) -> Result<(), XingshiFormalError> {
    match request.step_kind {
        FormalStepKind::DailyCognitionAndTemporaryKnowledge => {
            let row = transaction
                .query_opt(
                    "SELECT binding_id, source_sha256
                     FROM yichen_xingshi.formal_source_bindings WHERE run_id = $1",
                    &[&run.run_id],
                )
                .map_err(storage)?
                .ok_or_else(|| {
                    XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition)
                })?;
            let binding_id: String = row.get("binding_id");
            if row.get::<_, String>("source_sha256") != request.input_sha256
                || request.input_artifact_refs != [binding_id]
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
        }
        FormalStepKind::ContributionCommit => {
            let required_node_kinds: &[&str] = match run.task_kind {
                FormalTaskKind::DailyEvent => &["daily_event"],
                FormalTaskKind::DailyCognitionAndTemporaryKnowledge => {
                    &["daily_cognition_and_temporary_knowledge"]
                }
                FormalTaskKind::DailyRelationshipAndOrganization => {
                    &["daily_relationship_and_organization"]
                }
                FormalTaskKind::WeeklyJournal => &["weekly_journal_write"],
                FormalTaskKind::MonthlyJournal => &["monthly_journal_write"],
                FormalTaskKind::YearlyJournal => &["yearly_journal_write"],
                FormalTaskKind::MonthlyBackup => &[],
            };
            let completed_count: i64 = transaction
                .query_one(
                    "SELECT count(*)
                     FROM yichen_xingshi.formal_steps
                     WHERE run_id = $1
                       AND step_kind = ANY($2)
                       AND status IN ('completed', 'completed_noop')
                       AND output_sha256 IS NOT NULL",
                    &[&run.run_id, &required_node_kinds],
                )
                .map_err(storage)?
                .get(0);
            if completed_count != required_node_kinds.len() as i64 {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
        }
        FormalStepKind::Preflight
        | FormalStepKind::SourceManifest
        | FormalStepKind::DailyEvent
        | FormalStepKind::DailyRelationshipAndOrganization
        | FormalStepKind::WeeklyJournalWrite
        | FormalStepKind::MonthlyJournalWrite
        | FormalStepKind::YearlyJournalWrite
        | FormalStepKind::Backup
        | FormalStepKind::Finalize => {}
    }
    Ok(())
}

fn activate_formal_source_progress(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    status: FormalRunStatus,
    result_json: &str,
    result_sha256: &str,
    now: i64,
) -> Result<(), XingshiFormalError> {
    let source_progress = match run.task_kind {
        FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization
        | FormalTaskKind::WeeklyJournal => {
            let row = transaction
                .query_opt(
                    "SELECT source_kind, m01_cutoff_seq, organizer_input_cutoff_seq,
                            member_count, manifest_sha256, last_organizer_input_seq,
                            last_memory_id, last_memory_revision
                     FROM yichen_xingshi.formal_run_input_manifests
                     WHERE run_id = $1 FOR UPDATE",
                    &[&run.run_id],
                )
                .map_err(storage)?
                .ok_or_else(integrity_error)?;
            let expected_kind = "organizer_inputs";
            if row.get::<_, String>("source_kind") != expected_kind {
                return Err(integrity_error());
            }
            let m01_cutoff_seq = row.get::<_, i64>("m01_cutoff_seq");
            let organizer_input_cutoff_seq = row.get::<_, i64>("organizer_input_cutoff_seq");
            let manifest_sha256: String = row.get("manifest_sha256");
            let last_organizer_input_seq: Option<i64> = row.get("last_organizer_input_seq");
            let last_memory_id: Option<String> = row.get("last_memory_id");
            let last_memory_revision: Option<i64> = row.get("last_memory_revision");
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_run_source_activations
                        (run_id, workspace_id, task_kind, period_key, status,
                         manifest_sha256, m01_cutoff_seq, organizer_input_cutoff_seq,
                         last_organizer_input_seq, last_memory_id, last_memory_revision,
                         activated_at_unix_ms)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
                    &[
                        &run.run_id,
                        &run.workspace_id,
                        &run.task_kind.as_str(),
                        &run.period_key,
                        &status.as_str(),
                        &manifest_sha256,
                        &m01_cutoff_seq,
                        &organizer_input_cutoff_seq,
                        &last_organizer_input_seq,
                        &last_memory_id,
                        &last_memory_revision,
                        &now,
                    ],
                )
                .map_err(database)?;
            if matches!(
                run.task_kind,
                FormalTaskKind::DailyEvent
                    | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
                    | FormalTaskKind::DailyRelationshipAndOrganization
                    | FormalTaskKind::WeeklyJournal
            ) {
                let consumed = transaction
                    .execute(
                        "INSERT INTO yichen_xingshi.formal_run_input_consumptions
                            (workspace_id, period_kind, organizer_input_seq, run_id, disposition,
                             consumed_at_unix_ms)
                         SELECT $4, $2, member.organizer_input_seq, $1, 'consumed', $3
                         FROM yichen_xingshi.formal_run_input_manifest_members AS member
                         WHERE member.run_id = $1",
                        &[
                            &run.run_id,
                            &run.task_kind.as_str(),
                            &now,
                            &run.workspace_id,
                        ],
                    )
                    .map_err(database)?;
                if consumed
                    != u64::try_from(row.get::<_, i64>("member_count"))
                        .map_err(|_| integrity_error())?
                {
                    return Err(integrity_error());
                }
            }
            Some((
                m01_cutoff_seq,
                organizer_input_cutoff_seq,
                manifest_sha256,
                last_organizer_input_seq,
                last_memory_id,
                last_memory_revision,
            ))
        }
        FormalTaskKind::MonthlyJournal | FormalTaskKind::YearlyJournal => {
            let manifest_sha256 = run
                .source_fingerprint_sha256
                .clone()
                .ok_or_else(integrity_error)?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_run_source_activations
                        (run_id, workspace_id, task_kind, period_key, status,
                         manifest_sha256, m01_cutoff_seq, organizer_input_cutoff_seq,
                         activated_at_unix_ms)
                     VALUES ($1, $2, $3, $4, $5, $6, 0, 0, $7)",
                    &[
                        &run.run_id,
                        &run.workspace_id,
                        &run.task_kind.as_str(),
                        &run.period_key,
                        &status.as_str(),
                        &manifest_sha256,
                        &now,
                    ],
                )
                .map_err(database)?;
            Some((0, 0, manifest_sha256, None, None, None))
        }
        FormalTaskKind::MonthlyBackup => None,
    };

    let binding = transaction
        .query_opt(
            "SELECT binding.plan_id, binding.claim_lease_id,
                    plan.task_kind, plan.period_key, plan.cutoff_end_unix_ms,
                    plan.status, plan.lease_id
             FROM yichen_xingshi.organizer_plan_run_bindings AS binding
             JOIN yichen_xingshi.organizer_plans AS plan ON plan.plan_id = binding.plan_id
             WHERE binding.run_id = $1 FOR UPDATE OF plan",
            &[&run.run_id],
        )
        .map_err(storage)?;
    let Some(binding) = binding else {
        return Ok(());
    };
    if binding.get::<_, String>("period_key") != run.period_key
        || binding.get::<_, String>("status") != "running"
        || binding.get::<_, Option<String>>("lease_id").as_deref()
            != Some(binding.get::<_, String>("claim_lease_id").as_str())
    {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    let plan_id: String = binding.get("plan_id");
    let claim_lease_id: String = binding.get("claim_lease_id");
    let organizer_task_kind: String = binding.get("task_kind");
    let organizer_receipt_id = format!(
        "xorgformal_{}",
        sha256_bytes(
            format!(
                "xingshi.organizer.formal-receipt.v1\0{plan_id}\0{claim_lease_id}\0{}",
                run.run_id
            )
            .as_bytes()
        )
    );
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.organizer_receipts
                (receipt_id, plan_id, workspace_id, claim_lease_id, task_kind,
                 period_key, status, result_json, result_sha256, completed_at_unix_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, ($8::text)::jsonb, $9, $10)",
            &[
                &organizer_receipt_id,
                &plan_id,
                &run.workspace_id,
                &claim_lease_id,
                &organizer_task_kind,
                &run.period_key,
                &status.as_str(),
                &result_json,
                &result_sha256,
                &now,
            ],
        )
        .map_err(database)?;
    let (m01_cutoff, organizer_cutoff, manifest_sha, last_seq, last_memory, last_revision) =
        source_progress
            .map(|value| {
                (
                    Some(value.0),
                    Some(value.1),
                    Some(value.2),
                    value.3,
                    value.4,
                    value.5,
                )
            })
            .unwrap_or((None, None, None, None, None, None));
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.organizer_period_progress
                (workspace_id, task_kind, period_key, cutoff_end_unix_ms, status,
                 receipt_id, updated_at_unix_ms, source_run_id, m01_cutoff_seq,
                 organizer_input_cutoff_seq, source_manifest_sha256,
                 last_organizer_input_seq, last_memory_id, last_memory_revision)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
             ON CONFLICT (workspace_id, task_kind, period_key) DO UPDATE
             SET cutoff_end_unix_ms = EXCLUDED.cutoff_end_unix_ms,
                 status = EXCLUDED.status, receipt_id = EXCLUDED.receipt_id,
                 updated_at_unix_ms = EXCLUDED.updated_at_unix_ms,
                 source_run_id = EXCLUDED.source_run_id,
                 m01_cutoff_seq = EXCLUDED.m01_cutoff_seq,
                 organizer_input_cutoff_seq = EXCLUDED.organizer_input_cutoff_seq,
                 source_manifest_sha256 = EXCLUDED.source_manifest_sha256,
                 last_organizer_input_seq = EXCLUDED.last_organizer_input_seq,
                 last_memory_id = EXCLUDED.last_memory_id,
                 last_memory_revision = EXCLUDED.last_memory_revision",
            &[
                &run.workspace_id,
                &organizer_task_kind,
                &run.period_key,
                &binding.get::<_, i64>("cutoff_end_unix_ms"),
                &status.as_str(),
                &organizer_receipt_id,
                &now,
                &run.run_id,
                &m01_cutoff,
                &organizer_cutoff,
                &manifest_sha,
                &last_seq,
                &last_memory,
                &last_revision,
            ],
        )
        .map_err(storage)?;
    transaction
        .execute(
            "UPDATE yichen_xingshi.organizer_plans
             SET status = $2, claimed_by = NULL, lease_id = NULL,
                 lease_expires_at_unix_ms = NULL, error_code = NULL,
                 updated_at_unix_ms = $3
             WHERE plan_id = $1",
            &[&plan_id, &status.as_str(), &now],
        )
        .map_err(storage)?;
    transaction
        .execute(
            "UPDATE yichen_xingshi.organizer_workspace_leases
             SET released_at_unix_ms = COALESCE(released_at_unix_ms, $3), revision = revision + 1
             WHERE workspace_id = $1 AND lease_id = $2",
            &[&run.workspace_id, &claim_lease_id, &now],
        )
        .map_err(storage)?;
    Ok(())
}

fn validate_finalize_matrix(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    requested_status: FormalRunStatus,
) -> Result<String, XingshiFormalError> {
    let step_rows = transaction
        .query(
            "SELECT step_id, step_kind, status FROM yichen_xingshi.formal_steps
             WHERE run_id = $1 ORDER BY step_kind, step_id FOR UPDATE",
            &[&run.run_id],
        )
        .map_err(storage)?;
    let mut completed_step_kinds = BTreeSet::new();
    let mut finalize_step_id = None;
    for row in step_rows {
        let step_kind = FormalStepKind::parse(row.get("step_kind"))?;
        let status = FormalStepStatus::parse(row.get("status"))?;
        if step_kind == FormalStepKind::Finalize {
            if status != FormalStepStatus::Running || finalize_step_id.is_some() {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            finalize_step_id = Some(row.get("step_id"));
            continue;
        }
        if !matches!(
            status,
            FormalStepStatus::Completed | FormalStepStatus::CompletedNoop
        ) {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        completed_step_kinds.insert(step_kind.as_str());
    }
    let required_steps = match run.task_kind {
        FormalTaskKind::DailyEvent => vec![
            FormalStepKind::Preflight,
            FormalStepKind::SourceManifest,
            FormalStepKind::DailyEvent,
            FormalStepKind::ContributionCommit,
        ],
        FormalTaskKind::DailyCognitionAndTemporaryKnowledge => vec![
            FormalStepKind::Preflight,
            FormalStepKind::SourceManifest,
            FormalStepKind::DailyCognitionAndTemporaryKnowledge,
            FormalStepKind::ContributionCommit,
        ],
        FormalTaskKind::DailyRelationshipAndOrganization => vec![
            FormalStepKind::Preflight,
            FormalStepKind::SourceManifest,
            FormalStepKind::DailyRelationshipAndOrganization,
            FormalStepKind::ContributionCommit,
        ],
        FormalTaskKind::WeeklyJournal => vec![
            FormalStepKind::Preflight,
            FormalStepKind::SourceManifest,
            FormalStepKind::WeeklyJournalWrite,
            FormalStepKind::ContributionCommit,
        ],
        FormalTaskKind::MonthlyJournal => vec![
            FormalStepKind::Preflight,
            FormalStepKind::SourceManifest,
            FormalStepKind::MonthlyJournalWrite,
            FormalStepKind::ContributionCommit,
        ],
        FormalTaskKind::YearlyJournal => vec![
            FormalStepKind::Preflight,
            FormalStepKind::SourceManifest,
            FormalStepKind::YearlyJournalWrite,
            FormalStepKind::ContributionCommit,
        ],
        FormalTaskKind::MonthlyBackup => {
            vec![FormalStepKind::Preflight, FormalStepKind::Backup]
        }
    };
    let required_step_kinds = required_steps
        .iter()
        .map(|step| step.as_str())
        .collect::<BTreeSet<_>>();
    if completed_step_kinds != required_step_kinds {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }

    let barrier_rows = transaction
        .query(
            "SELECT barrier_kind, status FROM yichen_xingshi.formal_barriers
             WHERE run_id = $1 ORDER BY barrier_kind, barrier_id FOR UPDATE",
            &[&run.run_id],
        )
        .map_err(storage)?;
    let mut satisfied_barriers = BTreeSet::new();
    for row in barrier_rows {
        let kind = FormalBarrierKind::parse(row.get("barrier_kind"))?;
        if BarrierStatus::parse(row.get("status"))? != BarrierStatus::Satisfied {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        satisfied_barriers.insert(kind.as_str());
    }
    let required_barriers = match run.task_kind {
        FormalTaskKind::DailyCognitionAndTemporaryKnowledge => vec![
            FormalBarrierKind::SourceFrozen,
            FormalBarrierKind::ProposalValidated,
            FormalBarrierKind::CommitApplied,
        ],
        FormalTaskKind::DailyEvent | FormalTaskKind::DailyRelationshipAndOrganization => vec![
            FormalBarrierKind::SourceFrozen,
            FormalBarrierKind::ProposalValidated,
            FormalBarrierKind::CommitApplied,
        ],
        FormalTaskKind::WeeklyJournal => vec![
            FormalBarrierKind::SourceFrozen,
            FormalBarrierKind::ProposalValidated,
            FormalBarrierKind::CommitApplied,
        ],
        FormalTaskKind::MonthlyJournal => vec![
            FormalBarrierKind::SourceFrozen,
            FormalBarrierKind::WeeklyRunsComplete,
            FormalBarrierKind::ProposalValidated,
            FormalBarrierKind::CommitApplied,
        ],
        FormalTaskKind::YearlyJournal => vec![
            FormalBarrierKind::SourceFrozen,
            FormalBarrierKind::DecemberMonthlyComplete,
            FormalBarrierKind::ProposalValidated,
            FormalBarrierKind::CommitApplied,
        ],
        FormalTaskKind::MonthlyBackup => vec![FormalBarrierKind::BackupVerified],
    };
    let required_barrier_kinds = required_barriers
        .iter()
        .map(|barrier| barrier.as_str())
        .collect::<BTreeSet<_>>();
    if satisfied_barriers != required_barrier_kinds {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }

    let commit_count: i64 = transaction
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.commit_receipts WHERE run_id = $1",
            &[&run.run_id],
        )
        .map_err(storage)?
        .get(0);
    let source_binding_count: i64 = transaction
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.formal_source_bindings WHERE run_id = $1",
            &[&run.run_id],
        )
        .map_err(storage)?
        .get(0);
    let source_proves_completed_noop = if requested_status == FormalRunStatus::CompletedNoop {
        let row = transaction
            .query_opt(
                "SELECT receipt_json::text AS receipt_json_text
                 FROM yichen_xingshi.formal_source_bindings
                 WHERE run_id = $1",
                &[&run.run_id],
            )
            .map_err(storage)?
            .ok_or_else(integrity_error)?;
        let source: FormalSourceBindingReceipt =
            serde_json::from_str(row.get("receipt_json_text")).map_err(|_| integrity_error())?;
        source.validate_for_run(run)?;
        source.proves_completed_noop_source()
    } else {
        false
    };
    let proposal_proves_completed_noop = if requested_status == FormalRunStatus::CompletedNoop {
        transaction
            .query_opt(
                "SELECT evidence_json
                 FROM yichen_xingshi.formal_barriers
                 WHERE run_id = $1 AND barrier_kind = 'proposal_validated'
                   AND status = 'satisfied'",
                &[&run.run_id],
            )
            .map_err(storage)?
            .is_some_and(|row| {
                proposal_validation_proves_noop(&row.get::<_, Value>("evidence_json"))
            })
    } else {
        false
    };
    match run.task_kind {
        FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization => {
            if source_binding_count != 1 {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            match requested_status {
                FormalRunStatus::Completed if commit_count == 1 => {}
                FormalRunStatus::CompletedNoop
                    if (source_proves_completed_noop || proposal_proves_completed_noop)
                        && commit_count == 0 => {}
                _ => {
                    return Err(XingshiFormalError::new(
                        XingshiFormalErrorKind::InvalidTransition,
                    ));
                }
            }
        }
        FormalTaskKind::WeeklyJournal
        | FormalTaskKind::MonthlyJournal
        | FormalTaskKind::YearlyJournal => {
            if source_binding_count != 1 {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            let (expected_table, other_tables) = match run.task_kind {
                FormalTaskKind::WeeklyJournal => {
                    ("weekly_journals", ["monthly_journals", "yearly_journals"])
                }
                FormalTaskKind::MonthlyJournal => {
                    ("monthly_journals", ["weekly_journals", "yearly_journals"])
                }
                FormalTaskKind::YearlyJournal => {
                    ("yearly_journals", ["weekly_journals", "monthly_journals"])
                }
                FormalTaskKind::DailyEvent
                | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
                | FormalTaskKind::DailyRelationshipAndOrganization
                | FormalTaskKind::MonthlyBackup => unreachable!(),
            };
            let expected_journals = count_origin_rows(transaction, expected_table, &run.run_id)?;
            let other_journals = count_origin_rows(transaction, other_tables[0], &run.run_id)?
                + count_origin_rows(transaction, other_tables[1], &run.run_id)?;
            match requested_status {
                FormalRunStatus::Completed
                    if commit_count == 1 && expected_journals == 1 && other_journals == 0 => {}
                _ => {
                    return Err(XingshiFormalError::new(
                        XingshiFormalErrorKind::InvalidTransition,
                    ));
                }
            }
        }
        FormalTaskKind::MonthlyBackup => {
            let backup_count: i64 = transaction
                .query_one(
                    "SELECT count(*) FROM yichen_xingshi.backup_receipts WHERE run_id = $1",
                    &[&run.run_id],
                )
                .map_err(storage)?
                .get(0);
            let incremental_segment_count: i64 = transaction
                .query_one(
                    "SELECT count(*)
                     FROM yichen_xingshi.incremental_backup_segments WHERE run_id = $1",
                    &[&run.run_id],
                )
                .map_err(storage)?
                .get(0);
            if requested_status != FormalRunStatus::Completed
                || !(backup_count == 1 || incremental_segment_count == 1)
                || backup_count > 1
                || incremental_segment_count > 1
                || commit_count != 0
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
        }
    }
    finalize_step_id
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition))
}

fn proposal_validation_proves_noop(evidence: &Value) -> bool {
    evidence.get("proposal_count").and_then(Value::as_u64) == Some(0)
}

fn count_origin_rows(
    transaction: &mut Transaction<'_>,
    table_name: &str,
    run_id: &str,
) -> Result<i64, XingshiFormalError> {
    let query = match table_name {
        "weekly_journals" => {
            "SELECT count(*) FROM yichen_xingshi.weekly_journals WHERE origin_run_id = $1"
        }
        "monthly_journals" => {
            "SELECT count(*) FROM yichen_xingshi.monthly_journals WHERE origin_run_id = $1"
        }
        "yearly_journals" => {
            "SELECT count(*) FROM yichen_xingshi.yearly_journals WHERE origin_run_id = $1"
        }
        _ => {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::StorageIntegrity,
            ));
        }
    };
    transaction
        .query_one(query, &[&run_id])
        .map_err(storage)
        .map(|row| row.get(0))
}

fn touch_run(
    transaction: &mut Transaction<'_>,
    run_id: &str,
    status: FormalRunStatus,
    error_code: Option<&str>,
    now: i64,
) -> Result<(), XingshiFormalError> {
    let updated = transaction
        .execute(
            "UPDATE yichen_xingshi.formal_runs SET
             status = $2, error_code = $3, revision = revision + 1,
             updated_at_unix_ms = $4
             WHERE run_id = $1",
            &[&run_id, &status.as_str(), &error_code, &now],
        )
        .map_err(storage)?;
    if updated != 1 {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::StorageIntegrity,
        ));
    }
    Ok(())
}

fn refresh_run_status(
    transaction: &mut Transaction<'_>,
    run_id: &str,
    now: i64,
) -> Result<FormalRunStatus, XingshiFormalError> {
    let counts = transaction
        .query_one(
            "SELECT
                 count(*) FILTER (WHERE status = 'cancelled') AS cancelled_steps,
                 count(*) FILTER (WHERE status = 'blocked') AS blocked_steps,
                 count(*) FILTER (WHERE status = 'failed') AS failed_steps
             FROM yichen_xingshi.formal_steps WHERE run_id = $1",
            &[&run_id],
        )
        .map_err(storage)?;
    let cancelled_steps: i64 = counts.get("cancelled_steps");
    let blocked_steps: i64 = counts.get("blocked_steps");
    let failed_steps: i64 = counts.get("failed_steps");
    let blocked_barriers: i64 = transaction
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.formal_barriers
             WHERE run_id = $1 AND status = 'blocked'",
            &[&run_id],
        )
        .map_err(storage)?
        .get(0);
    let status = if cancelled_steps != 0 {
        FormalRunStatus::Cancelled
    } else if blocked_steps != 0 || blocked_barriers != 0 {
        FormalRunStatus::Blocked
    } else if failed_steps != 0 {
        FormalRunStatus::Failed
    } else {
        FormalRunStatus::Running
    };
    let error_code = if matches!(status, FormalRunStatus::Blocked | FormalRunStatus::Failed) {
        transaction
            .query_opt(
                "SELECT error_code FROM yichen_xingshi.formal_steps
                 WHERE run_id = $1 AND status IN ('blocked', 'failed')
                   AND error_code IS NOT NULL
                 ORDER BY finished_at_unix_ms DESC NULLS LAST, step_id
                 LIMIT 1",
                &[&run_id],
            )
            .map_err(storage)?
            .and_then(|row| row.get::<_, Option<String>>(0))
    } else {
        None
    };
    touch_run(transaction, run_id, status, error_code.as_deref(), now)?;
    Ok(status)
}

fn storage(error: postgres::Error) -> XingshiFormalError {
    if let Some(error) = crate::model::formal_payload_storage_error(&error) {
        return error;
    }
    let diagnostic_code = if error.is_closed() {
        "xingshi.formal.storage_connection_closed"
    } else if error.as_db_error().is_some() {
        "xingshi.formal.storage_database_rejected"
    } else {
        "xingshi.formal.storage_transport_failed"
    };
    XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::StorageUnavailable,
        diagnostic_code,
    )
}

fn integrity_error() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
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

fn load_commit_receipt(
    transaction: &mut Transaction<'_>,
    commit_id: &str,
) -> Result<Option<CommitReceipt>, XingshiFormalError> {
    transaction
        .query_opt(
            "SELECT commit_id, run_id, step_id, output_sha256,
                    row_counts_json::text AS row_counts_json_text,
                    commit_sha256, committed_at_unix_ms
             FROM yichen_xingshi.commit_receipts WHERE commit_id = $1",
            &[&commit_id],
        )
        .map_err(storage)?
        .map(|row| {
            Ok(CommitReceipt {
                commit_id: row.get("commit_id"),
                run_id: row.get("run_id"),
                step_id: row.get("step_id"),
                output_sha256: row.get("output_sha256"),
                row_counts: serde_json::from_str(row.get("row_counts_json_text")).map_err(
                    |_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity),
                )?,
                commit_sha256: row.get("commit_sha256"),
                committed_at_unix_ms: to_u64(row.get("committed_at_unix_ms"))?,
            })
        })
        .transpose()
}

fn load_run_receipt(
    transaction: &mut Transaction<'_>,
    run_id: &str,
) -> Result<Option<FormalRunReceipt>, XingshiFormalError> {
    transaction
        .query_opt(
            "SELECT receipt_id, run_id, status,
                    barrier_summary_json::text AS barrier_summary_json_text,
                    commit_ids_json::text AS commit_ids_json_text,
                    result_json::text AS result_json_text,
                    result_sha256, completed_at_unix_ms
             FROM yichen_xingshi.run_receipts WHERE run_id = $1",
            &[&run_id],
        )
        .map_err(storage)?
        .map(|row| {
            Ok(FormalRunReceipt {
                receipt_id: row.get("receipt_id"),
                run_id: row.get("run_id"),
                status: FormalRunStatus::parse(row.get("status"))?,
                barrier_summary: parse_json(row.get("barrier_summary_json_text"))?,
                commit_ids: serde_json::from_str(row.get("commit_ids_json_text")).map_err(
                    |_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity),
                )?,
                result: parse_json(row.get("result_json_text"))?,
                result_sha256: row.get("result_sha256"),
                completed_at_unix_ms: to_u64(row.get("completed_at_unix_ms"))?,
            })
        })
        .transpose()
}

fn proposal_row_counts(envelope: &ProposalEnvelope) -> BTreeMap<String, u64> {
    [
        ("event_records", envelope.events.len()),
        ("cognition_records", envelope.cognitions.len()),
        (
            "cognition_revision_ledger",
            envelope.cognition_revisions.len(),
        ),
        // The fast map is a deterministic projection of every cognition row,
        // not a second model-authored proposal.
        ("cognition_fast_map", envelope.cognitions.len()),
        ("relationship_records", envelope.relationships.len()),
        (
            "relationship_person_edges",
            envelope
                .relationships
                .iter()
                .map(|relationship| {
                    relationship
                        .person_relationship_patches
                        .as_ref()
                        .map_or(0, Vec::len)
                })
                .sum::<usize>(),
        ),
        (
            "temporary_knowledge_records",
            envelope.temporary_knowledge.len(),
        ),
        ("social_organizations", envelope.organizations.len()),
        (
            "social_organization_memberships",
            envelope.organization_memberships.len(),
        ),
        (
            "weekly_journals",
            envelope
                .journals
                .iter()
                .filter(|journal| journal.kind == JournalKind::Weekly)
                .count(),
        ),
        (
            "monthly_journals",
            envelope
                .journals
                .iter()
                .filter(|journal| journal.kind == JournalKind::Monthly)
                .count(),
        ),
        (
            "yearly_journals",
            envelope
                .journals
                .iter()
                .filter(|journal| journal.kind == JournalKind::Yearly)
                .count(),
        ),
    ]
    .into_iter()
    .map(|(table, count)| (table.to_owned(), count as u64))
    .collect()
}

fn staged_proposal_step_kind(
    task_kind: FormalTaskKind,
) -> Result<FormalStepKind, XingshiFormalError> {
    match task_kind {
        FormalTaskKind::DailyEvent => Ok(FormalStepKind::DailyEvent),
        FormalTaskKind::DailyCognitionAndTemporaryKnowledge => {
            Ok(FormalStepKind::DailyCognitionAndTemporaryKnowledge)
        }
        FormalTaskKind::DailyRelationshipAndOrganization => {
            Ok(FormalStepKind::DailyRelationshipAndOrganization)
        }
        FormalTaskKind::WeeklyJournal => Ok(FormalStepKind::WeeklyJournalWrite),
        FormalTaskKind::MonthlyJournal => Ok(FormalStepKind::MonthlyJournalWrite),
        FormalTaskKind::YearlyJournal => Ok(FormalStepKind::YearlyJournalWrite),
        FormalTaskKind::MonthlyBackup => Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        )),
    }
}

fn validate_cross_stage_uniqueness(envelope: &ProposalEnvelope) -> Result<(), XingshiFormalError> {
    fn all_unique<'a>(values: impl Iterator<Item = &'a str>) -> bool {
        let mut seen = BTreeSet::new();
        values.into_iter().all(|value| seen.insert(value))
    }

    if !all_unique(
        envelope
            .events
            .iter()
            .filter_map(|value| value.existing_event_id.as_deref()),
    ) || !all_unique(
        envelope
            .cognitions
            .iter()
            .map(|value| value.payload.cognition_id.as_str()),
    ) || !all_unique(
        envelope
            .cognition_revisions
            .iter()
            .map(|value| value.revision_id.as_str()),
    ) || !all_unique(
        envelope
            .temporary_knowledge
            .iter()
            .map(|value| value.knowledge_id.as_str()),
    ) || !all_unique(
        envelope
            .organizations
            .iter()
            .map(|value| value.organization_id.as_str()),
    ) {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    let mut journals = BTreeSet::new();
    if envelope
        .journals
        .iter()
        .any(|journal| !journals.insert((journal.kind.table_name(), journal.journal_id.as_str())))
    {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    let mut memberships = BTreeSet::new();
    if envelope.organization_memberships.iter().any(|membership| {
        let selector = match (&membership.person_id, &membership.person_candidate_id, &membership.person_channel_identity) {
            (Some(person_id), None, None) => ("person", person_id.as_str(), ""),
            (None, Some(candidate_id), None) => ("candidate", candidate_id.as_str(), ""),
            (None, None, Some(identity)) => ("channel", identity.key.as_str(), identity.value.as_str()),
            _ => return true,
        };
        !memberships.insert((
            membership.organization_id.as_str(),
            selector,
        ))
    }) {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    Ok(())
}

fn validate_task_envelope(
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
) -> Result<(), XingshiFormalError> {
    if u64::from(run.output_contract_version) != u64::from(envelope.schema_version) {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    if envelope.proposal_mode != ProposalMode::TaskBoundDirect {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    let journal_kind = match run.task_kind {
        FormalTaskKind::DailyEvent => {
            if !envelope.cognitions.is_empty()
                || !envelope.cognition_revisions.is_empty()
                || !envelope.relationships.is_empty()
                || !envelope.temporary_knowledge.is_empty()
                || !envelope.organizations.is_empty()
                || !envelope.organization_memberships.is_empty()
                || !envelope.journals.is_empty()
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidRequest,
                ));
            }
            return Ok(());
        }
        FormalTaskKind::DailyCognitionAndTemporaryKnowledge => {
            if !envelope.events.is_empty()
                || !envelope.relationships.is_empty()
                || !envelope.organizations.is_empty()
                || !envelope.organization_memberships.is_empty()
                || !envelope.journals.is_empty()
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidRequest,
                ));
            }
            return Ok(());
        }
        FormalTaskKind::DailyRelationshipAndOrganization => {
            let occurred_week = daily_period_iso_week(&run.period_key)?;
            if !envelope.events.is_empty()
                || !envelope.cognitions.is_empty()
                || !envelope.cognition_revisions.is_empty()
                || !envelope.temporary_knowledge.is_empty()
                || !envelope.journals.is_empty()
                || envelope
                    .relationships
                    .iter()
                    .any(|relationship| relationship.occurred_week != occurred_week)
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidRequest,
                ));
            }
            return Ok(());
        }
        FormalTaskKind::WeeklyJournal => {
            if !envelope.events.is_empty()
                || !envelope.cognitions.is_empty()
                || !envelope.cognition_revisions.is_empty()
                || !envelope.relationships.is_empty()
                || !envelope.temporary_knowledge.is_empty()
                || !envelope.organizations.is_empty()
                || !envelope.organization_memberships.is_empty()
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidRequest,
                ));
            }
            JournalKind::Weekly
        }
        FormalTaskKind::MonthlyJournal => {
            if !envelope.events.is_empty()
                || !envelope.cognitions.is_empty()
                || !envelope.cognition_revisions.is_empty()
                || !envelope.relationships.is_empty()
                || !envelope.temporary_knowledge.is_empty()
                || !envelope.organizations.is_empty()
                || !envelope.organization_memberships.is_empty()
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidRequest,
                ));
            }
            JournalKind::Monthly
        }
        FormalTaskKind::YearlyJournal => {
            if !envelope.events.is_empty()
                || !envelope.cognitions.is_empty()
                || !envelope.cognition_revisions.is_empty()
                || !envelope.relationships.is_empty()
                || !envelope.temporary_knowledge.is_empty()
                || !envelope.organizations.is_empty()
                || !envelope.organization_memberships.is_empty()
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidRequest,
                ));
            }
            JournalKind::Yearly
        }
        FormalTaskKind::MonthlyBackup => {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
    };
    if envelope
        .journals
        .iter()
        .any(|journal| journal.kind != journal_kind)
        || envelope.journals.len() != 1
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

struct SourceBindingValidation {
    allowed_source_refs: BTreeSet<String>,
    target_journal_binding: XingshiTargetJournalBinding,
}

fn daily_period_iso_week(period_key: &str) -> Result<String, XingshiFormalError> {
    let day = chrono::NaiveDate::parse_from_str(period_key, "%Y-%m-%d")
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
    let week = day.iso_week();
    Ok(format!("{:04}-W{:02}", week.year(), week.week()))
}

fn validate_source_binding(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
) -> Result<SourceBindingValidation, XingshiFormalError> {
    let row = transaction
        .query_opt(
            "SELECT source_kind, source_sha256,
                    receipt_json::text AS receipt_json_text
             FROM yichen_xingshi.formal_source_bindings
             WHERE run_id = $1 FOR UPDATE",
            &[&run.run_id],
        )
        .map_err(storage)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    let source: FormalSourceBindingReceipt = serde_json::from_str(row.get("receipt_json_text"))
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    source.validate_for_run(run)?;
    if row.get::<_, String>("source_kind") != source.source_kind()
        || row.get::<_, String>("source_sha256") != source.source_sha256()
        || source.source_sha256() != envelope.source_manifest_sha256
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::StorageIntegrity,
        ));
    }
    Ok(SourceBindingValidation {
        allowed_source_refs: source.allowed_source_refs(),
        target_journal_binding: source.target_journal_binding().clone(),
    })
}

fn validate_target_journal_proposal(
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
    target: &XingshiTargetJournalBinding,
) -> Result<(), XingshiFormalError> {
    let (expected_kind, expected_id, expected_start, expected_end) =
        expected_target_journal(run.task_kind, &run.period_key)?;
    let journal = envelope
        .journals
        .first()
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
    let proposal_kind = match journal.kind {
        JournalKind::Weekly => "weekly",
        JournalKind::Monthly => "monthly",
        JournalKind::Yearly => "yearly",
    };
    if envelope.journals.len() != 1
        || proposal_kind != expected_kind
        || target.journal_id != expected_id
        || journal.journal_id != expected_id
        || journal.period_start != expected_start
        || journal.period_end != expected_end
        || journal.expected_revision != target.expected_revision
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn validate_envelope_source_refs(
    envelope: &ProposalEnvelope,
    allowed_source_refs: &BTreeSet<String>,
) -> Result<(), XingshiFormalError> {
    let source_refs = envelope
        .events
        .iter()
        .flat_map(|event| event.source_refs.iter())
        .chain(
            envelope
                .cognitions
                .iter()
                .flat_map(|cognition| cognition.source_refs.iter()),
        )
        .chain(
            envelope
                .relationships
                .iter()
                .flat_map(|relationship| relationship.source_refs.iter()),
        )
        .chain(envelope.relationships.iter().flat_map(|relationship| {
            relationship
                .person_relationships
                .iter()
                .flatten()
                .flat_map(|edge| edge.source_refs.iter())
        }))
        .chain(envelope.relationships.iter().flat_map(|relationship| {
            relationship
                .person_relationship_patches
                .iter()
                .flatten()
                .flat_map(|patch| patch.source_refs.iter().flatten())
        }))
        .chain(
            envelope
                .journals
                .iter()
                .flat_map(|journal| journal.source_refs.iter()),
        )
        .chain(
            envelope
                .temporary_knowledge
                .iter()
                .flat_map(|knowledge| knowledge.source_refs.iter()),
        )
        .chain(
            envelope
                .organizations
                .iter()
                .flat_map(|organization| organization.source_refs.iter()),
        )
        .chain(
            envelope
                .organization_memberships
                .iter()
                .flat_map(|membership| membership.source_refs.iter()),
        );
    if source_refs
        .into_iter()
        .any(|source_ref| !allowed_source_refs.contains(source_ref))
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn lock_workspace_cognition_epoch(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    now: i64,
) -> Result<u64, XingshiFormalError> {
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.cognition_workspace_epochs
             (workspace_id, current_set_epoch, updated_at_unix_ms)
             VALUES ($1, 0, $2)
             ON CONFLICT (workspace_id) DO NOTHING",
            &[&workspace_id, &now],
        )
        .map_err(database)?;
    to_u64(
        transaction
            .query_one(
                "SELECT current_set_epoch
                 FROM yichen_xingshi.cognition_workspace_epochs
                 WHERE workspace_id = $1
                 FOR UPDATE",
                &[&workspace_id],
            )
            .map_err(storage)?
            .get("current_set_epoch"),
    )
}

fn advance_workspace_cognition_epoch(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    expected_epoch: u64,
    now: i64,
) -> Result<(), XingshiFormalError> {
    let expected_epoch = to_i64(expected_epoch)?;
    let updated = transaction
        .execute(
            "UPDATE yichen_xingshi.cognition_workspace_epochs
             SET current_set_epoch = current_set_epoch + 1,
                 updated_at_unix_ms = $3
             WHERE workspace_id = $1 AND current_set_epoch = $2",
            &[&workspace_id, &expected_epoch, &now],
        )
        .map_err(database)?;
    if updated != 1 {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    Ok(())
}

fn envelope_mutates_cognition_current_set(envelope: &ProposalEnvelope) -> bool {
    !envelope.cognitions.is_empty()
        || envelope
            .cognition_revisions
            .iter()
            .flat_map(|revision| revision.operations.iter())
            .any(|operation| {
                matches!(
                    operation.kind,
                    CognitionOperationKind::Replace
                        | CognitionOperationKind::Merge
                        | CognitionOperationKind::Split
                        | CognitionOperationKind::Retire
                )
            })
}

fn validate_direct_cognition_changes(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    step: &FormalStepRecord,
    envelope: &ProposalEnvelope,
) -> Result<u64, XingshiFormalError> {
    if envelope.proposal_mode != ProposalMode::TaskBoundDirect
        || step.input_sha256 != envelope.source_manifest_sha256
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }

    let cognition_ids = direct_cognition_snapshot_ids(envelope)?;
    let cognition_ids_json = serde_json::to_string(&cognition_ids)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    let current_revisions = transaction
        .query(
            "SELECT cognition_id, revision
             FROM yichen_xingshi.cognition_records
             WHERE workspace_id = $1
               AND cognition_id IN (
                   SELECT jsonb_array_elements_text(($2::text)::jsonb)
               )
             ORDER BY cognition_id
             FOR UPDATE",
            &[&run.workspace_id, &cognition_ids_json],
        )
        .map_err(storage)?
        .into_iter()
        .map(|row| {
            Ok((
                row.get::<_, String>("cognition_id"),
                to_u64(row.get("revision"))?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>, XingshiFormalError>>()?;
    validate_direct_cognition_snapshot(envelope, &current_revisions)?;
    to_u64(
        transaction
            .query_one(
                "SELECT current_set_epoch
                 FROM yichen_xingshi.cognition_workspace_epochs
                 WHERE workspace_id = $1 FOR UPDATE",
                &[&run.workspace_id],
            )
            .map_err(storage)?
            .get("current_set_epoch"),
    )
}

fn direct_cognition_snapshot_ids(
    envelope: &ProposalEnvelope,
) -> Result<Vec<String>, XingshiFormalError> {
    let mut cognition_ids = envelope
        .cognitions
        .iter()
        .map(|cognition| cognition.payload.cognition_id.clone())
        .collect::<BTreeSet<_>>();
    for revision in &envelope.cognition_revisions {
        let declared_old_ids = revision
            .all_old_refs
            .iter()
            .map(|old| old.cognition_id.as_str())
            .collect::<BTreeSet<_>>();
        let operated_old_ids = revision
            .operations
            .iter()
            .flat_map(|operation| operation.old_cognition_ids.iter().map(String::as_str))
            .collect::<BTreeSet<_>>();
        if declared_old_ids != operated_old_ids {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        cognition_ids.extend(
            revision
                .all_old_refs
                .iter()
                .map(|old| old.cognition_id.clone()),
        );
    }
    Ok(cognition_ids.into_iter().collect())
}

fn validate_direct_cognition_snapshot(
    envelope: &ProposalEnvelope,
    current_revisions: &BTreeMap<String, u64>,
) -> Result<(), XingshiFormalError> {
    for cognition in &envelope.cognitions {
        match (
            cognition.expected_revision,
            current_revisions.get(&cognition.payload.cognition_id),
        ) {
            (None, None) => {}
            (Some(expected), Some(current)) if expected == *current => {}
            _ => return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict)),
        }
    }
    for revision in &envelope.cognition_revisions {
        for old in &revision.all_old_refs {
            if current_revisions.get(&old.cognition_id) != Some(&old.revision) {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
        }
    }
    Ok(())
}

fn validate_direct_relationship_changes(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
) -> Result<(), XingshiFormalError> {
    if envelope.proposal_mode != ProposalMode::TaskBoundDirect {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    for relationship in &envelope.relationships {
        match relationship.expected_revision {
            Some(expected_revision) => {
                let record_id = resolve_relationship_update_record(
                    transaction,
                    &run.workspace_id,
                    relationship,
                )?;
                let current_revision = transaction
                    .query_opt(
                        "SELECT revision FROM yichen_xingshi.relationship_records
                         WHERE workspace_id = $1 AND record_id = $2 FOR UPDATE",
                        &[&run.workspace_id, &record_id],
                    )
                    .map_err(storage)?
                    .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?
                    .get::<_, i64>("revision");
                if to_u64(current_revision)? != expected_revision {
                    return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                }
            }
            None => {
                let channel_identity_index = relationship
                    .channel_identity_index
                    .as_ref()
                    .ok_or_else(invalid_request_error)?;
                reject_new_native_device_bindings(channel_identity_index)?;
                for (key, value) in channel_identity_index {
                    if transaction
                        .query_opt(
                            "SELECT record_id
                             FROM yichen_xingshi.relationship_account_bindings
                             WHERE workspace_id = $1 AND account_key = $2
                               AND account_value = $3 FOR UPDATE",
                            &[&run.workspace_id, key, value],
                        )
                        .map_err(storage)?
                        .is_some()
                    {
                        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                    }
                }
            }
        }
    }
    Ok(())
}

fn stage_formal_commit_payloads(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    commit_id: &str,
    envelopes: &[ProposalEnvelope],
    expected_cognition_epoch: Option<u64>,
    now: i64,
) -> Result<(), XingshiFormalError> {
    if envelopes.iter().any(|envelope| {
        envelope.run_id != run.run_id
            || envelope.source_manifest_sha256
                != run.source_manifest_sha256.clone().unwrap_or_default()
    }) {
        return Err(integrity_error());
    }
    let envelopes_json = serde_json::to_string(envelopes).map_err(|_| integrity_error())?;
    let payload_sha256 = canonical_sha256(&envelopes)?;
    let expected_cognition_epoch = expected_cognition_epoch.map(to_i64).transpose()?;
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.formal_staged_commit_payloads
                (commit_id, run_id, workspace_id, proposal_envelopes_json,
                 payload_sha256, expected_cognition_epoch, staged_at_unix_ms)
             VALUES ($1, $2, $3, ($4::text)::jsonb, $5, $6, $7)",
            &[
                &commit_id,
                &run.run_id,
                &run.workspace_id,
                &envelopes_json,
                &payload_sha256,
                &expected_cognition_epoch,
                &now,
            ],
        )
        .map_err(database)?;
    Ok(())
}

fn discard_staged_formal_commit_payloads(
    transaction: &mut Transaction<'_>,
    run_id: &str,
) -> Result<(), XingshiFormalError> {
    transaction
        .execute(
            "DELETE FROM yichen_xingshi.formal_staged_commit_payloads WHERE run_id = $1",
            &[&run_id],
        )
        .map_err(storage)?;
    Ok(())
}

fn apply_staged_formal_commits(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    now: i64,
) -> Result<(), XingshiFormalError> {
    let rows = transaction
        .query(
            "SELECT commit_id, workspace_id, proposal_envelopes_json::text,
                    payload_sha256, expected_cognition_epoch
             FROM yichen_xingshi.formal_staged_commit_payloads
             WHERE run_id = $1
             ORDER BY staged_at_unix_ms, commit_id
             FOR UPDATE",
            &[&run.run_id],
        )
        .map_err(storage)?;
    if rows.is_empty() {
        // A completed-noop run has no staged business mutations to apply.
        return Ok(());
    }
    let mut expected_epoch = None;
    let mut mutates_cognition = false;
    let mut staged = Vec::with_capacity(rows.len());
    for row in rows {
        if row.get::<_, String>("workspace_id") != run.workspace_id {
            return Err(integrity_error());
        }
        let commit_id: String = row.get("commit_id");
        let envelopes: Vec<ProposalEnvelope> =
            serde_json::from_str(row.get("proposal_envelopes_json"))
                .map_err(|_| integrity_error())?;
        if canonical_sha256(&envelopes)? != row.get::<_, String>("payload_sha256")
            || envelopes.iter().any(|envelope| {
                envelope.run_id != run.run_id
                    || envelope.source_manifest_sha256
                        != run.source_manifest_sha256.clone().unwrap_or_default()
            })
        {
            return Err(integrity_error());
        }
        let row_epoch = row
            .get::<_, Option<i64>>("expected_cognition_epoch")
            .map(to_u64)
            .transpose()?;
        if expected_epoch.is_some() && row_epoch.is_some() && expected_epoch != row_epoch {
            return Err(integrity_error());
        }
        expected_epoch = expected_epoch.or(row_epoch);
        mutates_cognition |= envelopes.iter().any(envelope_mutates_cognition_current_set);
        staged.push((commit_id, envelopes));
    }
    if expected_epoch.is_some() || mutates_cognition {
        let expected = expected_epoch.ok_or_else(integrity_error)?;
        let locked = lock_workspace_cognition_epoch(transaction, &run.workspace_id, now)?;
        if locked != expected {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
    }
    for (commit_id, envelopes) in &staged {
        for envelope in envelopes {
            insert_events(transaction, run, envelope, now)?;
            let cognition_revisions = write_cognitions(transaction, run, envelope, commit_id, now)?;
            write_cognition_ledger(
                transaction,
                run,
                envelope,
                commit_id,
                &cognition_revisions,
                now,
            )?;
            project_cognition_fast_map(transaction, run, envelope, &cognition_revisions, now)?;
            retire_cognition_current_set(transaction, run, envelope)?;
            let relationship_candidates = write_relationships(transaction, run, envelope, now)?;
            write_temporary_knowledge(transaction, run, envelope, now)?;
            write_social_organizations(transaction, run, envelope, &relationship_candidates, now)?;
            write_journals(transaction, run, envelope, now)?;
        }
    }
    if mutates_cognition {
        advance_workspace_cognition_epoch(
            transaction,
            &run.workspace_id,
            expected_epoch.ok_or_else(integrity_error)?,
            now,
        )?;
    }
    discard_staged_formal_commit_payloads(transaction, &run.run_id)?;
    Ok(())
}

fn insert_events(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
    now: i64,
) -> Result<(), XingshiFormalError> {
    for (index, event) in envelope.events.iter().enumerate() {
        let item_index = item_index(index)?;
        let mut normalized_source_refs = event.source_refs.clone();
        normalized_source_refs.sort();
        let source_refs = json_text(&normalized_source_refs)?;
        let source = derive_event_source_metadata(transaction, run, &normalized_source_refs)?;
        let score = event.score.map(i16::from);
        if let (Some(existing_event_id), Some(expected)) =
            (event.existing_event_id.as_ref(), event.expected_revision)
        {
            let expected = to_i64(expected)?;
            let updated = transaction
                .execute(
                    "UPDATE yichen_xingshi.event_records SET
                     summary = $3, notes = COALESCE($4, notes),
                     score = COALESCE($5, score), occurred_week = $6,
                     source_refs_json = ($7::text)::jsonb,
                     origin_run_id = $8, origin_step_id = $9,
                     origin_item_index = $10,
                     revision = GREATEST($11, updated_at_unix_ms + 1, revision + 1),
                     updated_at_unix_ms = $11, start_memory_ref = $12,
                     cutoff_date = $13, experienced_start_unix_ms = $14,
                     experienced_end_unix_ms = $15
                     WHERE workspace_id = $1 AND record_id = $2 AND revision = $16",
                    &[
                        &run.workspace_id,
                        existing_event_id,
                        &event.summary,
                        &event.notes,
                        &score,
                        &source.occurred_week,
                        &source_refs,
                        &run.run_id,
                        &envelope.step_id,
                        &item_index,
                        &now,
                        &source.start_memory_ref,
                        &source.cutoff_date,
                        &source.experienced_start_unix_ms,
                        &source.experienced_end_unix_ms,
                        &expected,
                    ],
                )
                .map_err(database)?;
            if updated != 1 {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
        } else {
            let duplicate = transaction
                .query_opt(
                    "SELECT record_id
                     FROM yichen_xingshi.event_records
                     WHERE workspace_id = $1 AND summary = $2
                       AND notes IS NOT DISTINCT FROM $3
                       AND score IS NOT DISTINCT FROM $4
                       AND source_refs_json = ($5::text)::jsonb
                       AND start_memory_ref = $6 AND cutoff_date = $7
                       AND experienced_start_unix_ms = $8
                       AND experienced_end_unix_ms = $9
                     LIMIT 1",
                    &[
                        &run.workspace_id,
                        &event.summary,
                        &event.notes,
                        &score,
                        &source_refs,
                        &source.start_memory_ref,
                        &source.cutoff_date,
                        &source.experienced_start_unix_ms,
                        &source.experienced_end_unix_ms,
                    ],
                )
                .map_err(database)?;
            if duplicate.is_some() {
                continue;
            }
            let record_id = allocate_event_record_id(transaction, run, &source.id_prefix)?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.event_records
                 (workspace_id, record_id, summary, notes, score, occurred_week,
                  source_refs_json, origin_run_id, origin_step_id,
                  origin_item_index, revision, created_at_unix_ms,
                  updated_at_unix_ms, start_memory_ref, cutoff_date,
                  experienced_start_unix_ms, experienced_end_unix_ms)
                 VALUES
                 ($1, $2, $3, $4, $5, $6, ($7::text)::jsonb, $8, $9,
                  $10, $11, $11, $11, $12, $13, $14, $15)",
                    &[
                        &run.workspace_id,
                        &record_id,
                        &event.summary,
                        &event.notes,
                        &score,
                        &source.occurred_week,
                        &source_refs,
                        &run.run_id,
                        &envelope.step_id,
                        &item_index,
                        &now,
                        &source.start_memory_ref,
                        &source.cutoff_date,
                        &source.experienced_start_unix_ms,
                        &source.experienced_end_unix_ms,
                    ],
                )
                .map_err(database)?;
        }
    }
    Ok(())
}

struct EventSourceMetadata {
    start_memory_ref: String,
    cutoff_date: String,
    experienced_start_unix_ms: i64,
    experienced_end_unix_ms: i64,
    occurred_week: String,
    id_prefix: String,
}

fn derive_event_source_metadata(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    source_refs: &[String],
) -> Result<EventSourceMetadata, XingshiFormalError> {
    let timezone = run
        .timezone_name
        .parse::<Tz>()
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    let rows = transaction
        .query(
            "SELECT canonical_memory_id, experienced_at_unix_ms
             FROM yichen_xingshi.formal_memory_identity_registry
             WHERE workspace_id = $1 AND canonical_memory_id = ANY($2)",
            &[&run.workspace_id, &source_refs],
        )
        .map_err(database)?;
    if rows.len() != source_refs.len() || rows.is_empty() {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::StorageIntegrity,
        ));
    }
    let mut sources = rows
        .into_iter()
        .map(|row| {
            (
                row.get::<_, i64>("experienced_at_unix_ms"),
                row.get::<_, String>("canonical_memory_id"),
            )
        })
        .collect::<Vec<_>>();
    sources.sort();
    let (experienced_start_unix_ms, start_memory_ref) =
        sources.first().cloned().ok_or_else(integrity_error)?;
    let experienced_end_unix_ms = sources
        .iter()
        .map(|(experienced_at, _)| *experienced_at)
        .max()
        .ok_or_else(integrity_error)?;
    let cutoff_ms = run
        .window_end_exclusive_unix_ms
        .checked_sub(1)
        .ok_or_else(integrity_error)?;
    let temporal = derive_event_temporal_metadata(
        experienced_start_unix_ms,
        i64::try_from(cutoff_ms).map_err(|_| integrity_error())?,
        timezone,
    )?;
    Ok(EventSourceMetadata {
        start_memory_ref,
        cutoff_date: temporal.cutoff_date,
        experienced_start_unix_ms,
        experienced_end_unix_ms,
        occurred_week: temporal.occurred_week,
        id_prefix: temporal.id_prefix,
    })
}

struct EventTemporalMetadata {
    cutoff_date: String,
    occurred_week: String,
    id_prefix: String,
}

fn derive_event_temporal_metadata(
    experienced_start_unix_ms: i64,
    cutoff_unix_ms: i64,
    timezone: Tz,
) -> Result<EventTemporalMetadata, XingshiFormalError> {
    let start_utc = DateTime::<Utc>::from_timestamp_millis(experienced_start_unix_ms)
        .ok_or_else(integrity_error)?;
    let cutoff_utc =
        DateTime::<Utc>::from_timestamp_millis(cutoff_unix_ms).ok_or_else(integrity_error)?;
    let start_local = start_utc.with_timezone(&timezone);
    let iso_week = start_local.iso_week();
    Ok(EventTemporalMetadata {
        cutoff_date: cutoff_utc
            .with_timezone(&timezone)
            .format("%Y-%m-%d")
            .to_string(),
        occurred_week: format!("{}-W{:02}", iso_week.year(), iso_week.week()),
        id_prefix: format!(
            "E-{}-{}",
            start_local.format("%Y%m%d"),
            start_local.format("%H%M%S")
        ),
    })
}

fn allocate_event_record_id(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    id_prefix: &str,
) -> Result<String, XingshiFormalError> {
    let lock_key = format!("xingshi-event-id:{}:{}", run.workspace_id, id_prefix);
    transaction
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
            &[&lock_key],
        )
        .map_err(database)?;
    let pattern = format!("{id_prefix}-%");
    let rows = transaction
        .query(
            "SELECT record_id FROM yichen_xingshi.event_records
             WHERE workspace_id = $1 AND record_id LIKE $2",
            &[&run.workspace_id, &pattern],
        )
        .map_err(database)?;
    let record_ids = rows
        .iter()
        .map(|row| row.get::<_, String>("record_id"))
        .collect::<Vec<_>>();
    let next = next_event_ordinal(id_prefix, &record_ids)?;
    Ok(format!("{id_prefix}-{next:02}"))
}

fn next_event_ordinal(id_prefix: &str, record_ids: &[String]) -> Result<u64, XingshiFormalError> {
    record_ids
        .iter()
        .filter_map(|record_id| {
            record_id
                .strip_prefix(&format!("{id_prefix}-"))
                .and_then(|suffix| suffix.parse::<u64>().ok())
        })
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(integrity_error)
}

fn write_cognitions(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
    _commit_id: &str,
    now: i64,
) -> Result<BTreeMap<String, u64>, XingshiFormalError> {
    let mut cognition_ids = BTreeSet::new();
    for cognition in &envelope.cognitions {
        cognition_ids.insert(cognition.payload.cognition_id.clone());
    }
    for revision in &envelope.cognition_revisions {
        for old in &revision.all_old_refs {
            cognition_ids.insert(old.cognition_id.clone());
        }
    }
    let cognition_ids = cognition_ids.into_iter().collect::<Vec<_>>();
    let cognition_ids_json = serde_json::to_string(&cognition_ids)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    let current_revisions = transaction
        .query(
            "SELECT cognition_id, revision, updated_at_unix_ms
             FROM yichen_xingshi.cognition_records
             WHERE workspace_id = $1
               AND cognition_id IN (
                   SELECT jsonb_array_elements_text(($2::text)::jsonb)
               )
             ORDER BY cognition_id
             FOR UPDATE",
            &[&run.workspace_id, &cognition_ids_json],
        )
        .map_err(storage)?
        .into_iter()
        .map(|row| {
            Ok((
                row.get::<_, String>("cognition_id"),
                (
                    to_u64(row.get("revision"))?,
                    to_u64(row.get("updated_at_unix_ms"))?,
                ),
            ))
        })
        .collect::<Result<BTreeMap<_, _>, XingshiFormalError>>()?;
    for cognition in &envelope.cognitions {
        match (
            cognition.expected_revision,
            current_revisions.get(&cognition.payload.cognition_id),
        ) {
            (None, None) => {}
            (Some(expected), Some((current, _))) if expected == *current => {}
            _ => return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict)),
        }
    }
    for revision in &envelope.cognition_revisions {
        for old in &revision.all_old_refs {
            if current_revisions
                .get(&old.cognition_id)
                .map(|(revision, _)| *revision)
                != Some(old.revision)
            {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
        }
    }

    let mut new_revisions = BTreeMap::new();
    for cognition in &envelope.cognitions {
        let tags = cognition.payload.tags.as_ref().map(json_text).transpose()?;
        let source_refs = json_text(&cognition.source_refs)?;
        let score = cognition.payload.score.map(i16::from);
        let new_revision = match current_revisions.get(&cognition.payload.cognition_id) {
            Some((revision, updated_at)) => to_u64(next_content_revision_token(
                now,
                to_i64(*updated_at)?,
                to_i64(*revision)?,
            )?)?,
            None => to_u64(now)?,
        };
        if let Some(expected) = cognition.expected_revision {
            let expected = to_i64(expected)?;
            let updated = transaction
                .execute(
                    "UPDATE yichen_xingshi.cognition_records SET
                     content = $3, notes = COALESCE($4, notes),
                     score = COALESCE($5, score),
                     tags_json = COALESCE(($6::text)::jsonb, tags_json),
                     short_summary = COALESCE($7, short_summary),
                     domain = COALESCE($8, domain),
                     action_hint = COALESCE($9, action_hint),
                     source_refs_json = ($10::text)::jsonb,
                     classification_basis = COALESCE($11, classification_basis),
                     revision = $12, updated_at_unix_ms = $12
                     WHERE workspace_id = $1 AND cognition_id = $2
                       AND revision = $13",
                    &[
                        &run.workspace_id,
                        &cognition.payload.cognition_id,
                        &cognition.payload.content,
                        &cognition.payload.notes,
                        &score,
                        &tags,
                        &cognition.payload.short_summary,
                        &cognition.payload.domain,
                        &cognition.payload.action_hint,
                        &source_refs,
                        &cognition.classification_basis,
                        &to_i64(new_revision)?,
                        &expected,
                    ],
                )
                .map_err(database)?;
            if updated != 1 {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
        } else {
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.cognition_records
                     (workspace_id, cognition_id, content, notes, score, tags_json,
                      short_summary, domain, action_hint,
                      source_refs_json, classification_basis, revision,
                      created_at_unix_ms, updated_at_unix_ms)
                     VALUES ($1, $2, $3, $4, $5, ($6::text)::jsonb,
                             $7, $8, $9, ($10::text)::jsonb, $11, $12, $12, $12)",
                    &[
                        &run.workspace_id,
                        &cognition.payload.cognition_id,
                        &cognition.payload.content,
                        &cognition.payload.notes,
                        &score,
                        &tags,
                        &cognition.payload.short_summary,
                        &cognition.payload.domain,
                        &cognition.payload.action_hint,
                        &source_refs,
                        &cognition.classification_basis,
                        &now,
                    ],
                )
                .map_err(database)?;
        }
        new_revisions.insert(cognition.payload.cognition_id.clone(), new_revision);
    }
    Ok(new_revisions)
}

fn write_cognition_ledger(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
    commit_id: &str,
    new_revisions: &BTreeMap<String, u64>,
    now: i64,
) -> Result<(), XingshiFormalError> {
    for (index, revision) in envelope.cognition_revisions.iter().enumerate() {
        if let Some(new_cognition) = &revision.new_cognition {
            if !new_revisions.contains_key(&new_cognition.cognition_id) {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::StorageIntegrity,
                ));
            }
        }
        let item_index = item_index(index)?;
        let new_cognition_id = revision
            .new_cognition
            .as_ref()
            .map(|cognition| cognition.cognition_id.as_str());
        let payload = revision.new_cognition.as_ref().map(json_text).transpose()?;
        let old_refs = json_text(&revision.all_old_refs)?;
        let operations = json_text(&revision.operations)?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.cognition_revision_ledger
                 (workspace_id, revision_id, new_cognition_id,
                  new_cognition_payload_json, all_old_refs_json,
                  model_judgment, model_reasoning, operations_json,
                  origin_run_id, origin_step_id, origin_item_index, commit_id,
                  created_at_unix_ms)
                 VALUES
                 ($1, $2, $3, ($4::text)::jsonb, ($5::text)::jsonb,
                  $6, $7, ($8::text)::jsonb, $9, $10, $11, $12, $13)",
                &[
                    &run.workspace_id,
                    &revision.revision_id,
                    &new_cognition_id,
                    &payload,
                    &old_refs,
                    &revision.model_judgment,
                    &revision.model_reasoning,
                    &operations,
                    &run.run_id,
                    &envelope.step_id,
                    &item_index,
                    &commit_id,
                    &now,
                ],
            )
            .map_err(database)?;
    }
    Ok(())
}

fn project_cognition_fast_map(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
    new_revisions: &BTreeMap<String, u64>,
    _now: i64,
) -> Result<(), XingshiFormalError> {
    for cognition in &envelope.cognitions {
        let expected = new_revisions
            .get(&cognition.payload.cognition_id)
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
        let revision = to_i64(*expected)?;
        let affected = transaction
            .execute(
                "INSERT INTO yichen_xingshi.cognition_fast_map
                 (workspace_id, cognition_id, short_summary, tags_json,
                  domain, action_hint, cognition_revision, updated_at_unix_ms)
                 SELECT workspace_id, cognition_id, short_summary, tags_json,
                        domain, action_hint, revision, $4
                 FROM yichen_xingshi.cognition_records
                 WHERE workspace_id = $1 AND cognition_id = $2 AND revision = $3
                 ON CONFLICT (workspace_id, cognition_id) DO UPDATE SET
                     short_summary = EXCLUDED.short_summary,
                     tags_json = EXCLUDED.tags_json,
                     domain = EXCLUDED.domain,
                     action_hint = EXCLUDED.action_hint,
                     cognition_revision = EXCLUDED.cognition_revision,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms
                 WHERE yichen_xingshi.cognition_fast_map.cognition_revision
                       < EXCLUDED.cognition_revision",
                &[
                    &run.workspace_id,
                    &cognition.payload.cognition_id,
                    &revision,
                    &revision,
                ],
            )
            .map_err(database)?;
        if affected != 1 {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
    }
    Ok(())
}

fn retire_cognition_current_set(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
) -> Result<(), XingshiFormalError> {
    let new_ids = envelope
        .cognitions
        .iter()
        .map(|cognition| cognition.payload.cognition_id.as_str())
        .collect::<BTreeSet<_>>();
    let retired_ids = envelope
        .cognition_revisions
        .iter()
        .flat_map(|revision| revision.operations.iter())
        .filter(|operation| {
            matches!(
                operation.kind,
                CognitionOperationKind::Replace
                    | CognitionOperationKind::Merge
                    | CognitionOperationKind::Split
                    | CognitionOperationKind::Retire
            )
        })
        .flat_map(|operation| operation.old_cognition_ids.iter())
        .filter(|cognition_id| !new_ids.contains(cognition_id.as_str()))
        .cloned()
        .collect::<BTreeSet<_>>();
    for cognition_id in retired_ids {
        transaction
            .execute(
                "DELETE FROM yichen_xingshi.cognition_fast_map
                 WHERE workspace_id = $1 AND cognition_id = $2",
                &[&run.workspace_id, &cognition_id],
            )
            .map_err(storage)?;
        let deleted = transaction
            .execute(
                "DELETE FROM yichen_xingshi.cognition_records
                 WHERE workspace_id = $1 AND cognition_id = $2",
                &[&run.workspace_id, &cognition_id],
            )
            .map_err(storage)?;
        if deleted != 1 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::StorageIntegrity,
            ));
        }
    }
    Ok(())
}

fn write_relationships(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
    now: i64,
) -> Result<BTreeMap<String, String>, XingshiFormalError> {
    let mut source_record_ids = Vec::with_capacity(envelope.relationships.len());
    let mut candidates = BTreeMap::new();
    for (index, relationship) in envelope.relationships.iter().enumerate() {
        let item_index = item_index(index)?;
        let source_record_id = if let Some(expected) = relationship.expected_revision {
            update_relationship(
                transaction,
                run,
                &envelope.step_id,
                relationship,
                item_index,
                expected,
                now,
            )?
        } else {
            insert_relationship(
                transaction,
                run,
                &envelope.step_id,
                relationship,
                item_index,
                now,
            )?
        };
        if let Some(candidate_id) = relationship.candidate_id.as_ref() {
            if candidates.insert(candidate_id.clone(), source_record_id.clone()).is_some() {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
        }
        source_record_ids.push(source_record_id);
    }
    // Resolve edges only after every person record in this proposal has been
    // written, so a directed A -> B edge may target a person first created
    // later in the same typed batch.
    let mut edge_origin_ordinal = 0_usize;
    for (relationship, source_record_id) in envelope
        .relationships
        .iter()
        .zip(source_record_ids.iter())
    {
        write_relationship_person_edges(
            transaction,
            run,
            &envelope.step_id,
            relationship,
            source_record_id,
            &candidates,
            &mut edge_origin_ordinal,
            now,
        )?;
    }
    Ok(candidates)
}

fn write_relationship_person_edges(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    step_id: &str,
    relationship: &RelationshipProposal,
    source_record_id: &str,
    candidates: &BTreeMap<String, String>,
    edge_origin_ordinal: &mut usize,
    now: i64,
) -> Result<(), XingshiFormalError> {
    let clear_all = relationship.person_relationships.is_some();
    let patches = relationship
        .person_relationship_patches
        .as_deref()
        .unwrap_or(&[]);
    if !clear_all && patches.is_empty() {
        return Ok(());
    }

    if clear_all {
        transaction
            .execute(
                "DELETE FROM yichen_xingshi.relationship_person_edges
                 WHERE workspace_id = $1 AND source_record_id = $2",
                &[&run.workspace_id, &source_record_id],
            )
            .map_err(storage)?;
    }

    for patch in patches {
        let target = resolve_relationship_edge_patch_target(
            transaction,
            &run.workspace_id,
            source_record_id,
            patch,
            candidates,
        )?;
        match patch.operation {
            PersonRelationshipPatchOperation::Upsert => {
                let relation_labels =
                    json_text(patch.relation_labels.as_ref().ok_or_else(integrity_error)?)?;
                let source_refs = json_text(&patch.source_refs.as_deref().unwrap_or_default())?;
                let origin_item_index = item_index(*edge_origin_ordinal)?;
                *edge_origin_ordinal = edge_origin_ordinal.checked_add(1)
                    .ok_or_else(invalid_request_error)?;
                transaction
                    .execute(
                        "INSERT INTO yichen_xingshi.relationship_person_edges
                            (workspace_id, source_record_id, target_record_id,
                             relation_labels_json, source_refs_json, origin_run_id,
                             origin_step_id, origin_item_index, revision,
                             created_at_unix_ms, updated_at_unix_ms)
                         VALUES ($1, $2, $3, ($4::text)::jsonb, ($5::text)::jsonb,
                                 $6, $7, $8, $9, $9, $9)
                         ON CONFLICT (workspace_id, source_record_id, target_record_id)
                         DO UPDATE SET relation_labels_json = EXCLUDED.relation_labels_json,
                                       source_refs_json = EXCLUDED.source_refs_json,
                                       origin_run_id = EXCLUDED.origin_run_id,
                                       origin_step_id = EXCLUDED.origin_step_id,
                                       origin_item_index = EXCLUDED.origin_item_index,
                                       revision = GREATEST(
                                           EXCLUDED.updated_at_unix_ms,
                                           yichen_xingshi.relationship_person_edges.updated_at_unix_ms + 1,
                                           yichen_xingshi.relationship_person_edges.revision + 1
                                       ),
                                       updated_at_unix_ms = GREATEST(
                                           EXCLUDED.updated_at_unix_ms,
                                           yichen_xingshi.relationship_person_edges.updated_at_unix_ms + 1,
                                           yichen_xingshi.relationship_person_edges.revision + 1
                                       )",
                        &[
                            &run.workspace_id,
                            &source_record_id,
                            &target.record_id,
                            &relation_labels,
                            &source_refs,
                            &run.run_id,
                            &step_id,
                            &origin_item_index,
                            &now,
                        ],
                    )
                    .map_err(database)?;
            }
            PersonRelationshipPatchOperation::Remove => {
                transaction
                    .execute(
                        "DELETE FROM yichen_xingshi.relationship_person_edges
                         WHERE workspace_id = $1 AND source_record_id = $2
                           AND target_record_id = $3",
                        &[&run.workspace_id, &source_record_id, &target.record_id],
                    )
                    .map_err(storage)?;
            }
        }
    }

    let authoritative_edges = transaction
        .query(
            "SELECT target.person_id, edge.relation_labels_json,
                    edge.source_refs_json
             FROM yichen_xingshi.relationship_person_edges AS edge
             JOIN yichen_xingshi.relationship_records AS target
               ON target.workspace_id = edge.workspace_id
              AND target.record_id = edge.target_record_id
             WHERE edge.workspace_id = $1 AND edge.source_record_id = $2
             ORDER BY target.person_id",
            &[&run.workspace_id, &source_record_id],
        )
        .map_err(storage)?
        .into_iter()
        .map(|row| {
            json!({
                "target_person_id": row.get::<_, String>("person_id"),
                "relation_labels": row.get::<_, Value>("relation_labels_json"),
                "source_refs": row.get::<_, Value>("source_refs_json"),
            })
        })
        .collect::<Vec<_>>();
    let authoritative_edges = json_text(&authoritative_edges)?;
    let updated = transaction
        .execute(
            "UPDATE yichen_xingshi.relationship_records
             SET person_relationships_json = ($3::text)::jsonb
             WHERE workspace_id = $1 AND record_id = $2",
            &[&run.workspace_id, &source_record_id, &authoritative_edges],
        )
        .map_err(storage)?;
    if updated != 1 {
        return Err(integrity_error());
    }
    Ok(())
}

struct ResolvedRelationshipEdgeTarget {
    record_id: String,
}

fn resolve_relationship_edge_patch_target(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    source_record_id: &str,
    patch: &PersonRelationshipEdgePatchProposal,
    candidates: &BTreeMap<String, String>,
) -> Result<ResolvedRelationshipEdgeTarget, XingshiFormalError> {
    let target = resolve_relationship_person_selector(
        transaction, workspace_id, patch.target_person_id.as_deref(),
        patch.target_candidate_id.as_deref(), patch.target_channel_identity.as_ref(), candidates,
    )?;
    if target.record_id == source_record_id {
        return Err(invalid_request_error());
    }
    Ok(target)
}

fn resolve_relationship_person_selector(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    person_id: Option<&str>,
    candidate_id: Option<&str>,
    channel_identity: Option<&ChannelIdentitySelector>,
    candidates: &BTreeMap<String, String>,
) -> Result<ResolvedRelationshipEdgeTarget, XingshiFormalError> {
    let row = match (person_id, candidate_id, channel_identity) {
        (Some(person_id), None, None) => transaction
            .query_opt(
                "SELECT record_id, person_id FROM yichen_xingshi.relationship_records
                 WHERE workspace_id = $1 AND person_id = $2 FOR KEY SHARE",
                &[&workspace_id, &person_id],
            )
            .map_err(storage)?,
        (None, Some(candidate_id), None) => {
            let record_id = candidates.get(candidate_id).cloned()
                .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?;
            return Ok(ResolvedRelationshipEdgeTarget { record_id });
        }
        (None, None, Some(identity)) => return resolve_relationship_channel_identity(transaction, workspace_id, identity),
        _ => {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
    }
    .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?;
    let target_record_id: String = row.get("record_id");
    Ok(ResolvedRelationshipEdgeTarget {
        record_id: target_record_id,
    })
}

fn resolve_relationship_channel_identity(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    identity: &ChannelIdentitySelector,
) -> Result<ResolvedRelationshipEdgeTarget, XingshiFormalError> {
    let row = transaction
        .query_opt(
            "SELECT relationship.record_id
             FROM yichen_xingshi.relationship_account_bindings AS binding
             JOIN yichen_xingshi.relationship_records AS relationship
               ON relationship.workspace_id = binding.workspace_id
              AND relationship.record_id = binding.record_id
              AND relationship.person_id = binding.person_id
             WHERE binding.workspace_id = $1
               AND binding.account_key = $2 AND binding.account_value = $3
             FOR KEY SHARE OF relationship",
            &[&workspace_id, &identity.key, &identity.value],
        )
        .map_err(storage)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?;
    Ok(ResolvedRelationshipEdgeTarget {
        record_id: row.get("record_id"),
    })
}

fn write_temporary_knowledge(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
    now: i64,
) -> Result<(), XingshiFormalError> {
    let write_lease_id = format!("formal:{}", run.run_id);
    for knowledge in &envelope.temporary_knowledge {
        if knowledge.operation == TemporaryKnowledgeOperation::Delete {
            let expected = to_i64(knowledge.expected_revision.ok_or_else(integrity_error)?)?;
            let deleted = transaction
                .execute(
                    "DELETE FROM yichen_xingshi.temporary_knowledge_records
                     WHERE workspace_id = $1 AND knowledge_id = $2 AND revision = $3",
                    &[&run.workspace_id, &knowledge.knowledge_id, &expected],
                )
                .map_err(database)?;
            if deleted != 1 {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            continue;
        }
        let content = knowledge.content.as_deref().ok_or_else(integrity_error)?;
        let mut normalized_source_refs = knowledge.source_refs.clone();
        normalized_source_refs.sort();
        let source_refs = json_text(&normalized_source_refs)?;
        let tags = knowledge.tags.as_ref().map(json_text).transpose()?;
        if knowledge.operation == TemporaryKnowledgeOperation::Update {
            let expected = to_i64(knowledge.expected_revision.ok_or_else(integrity_error)?)?;
            let updated = transaction
                .execute(
                    "UPDATE yichen_xingshi.temporary_knowledge_records SET
                         content = $4,
                         classification_basis = COALESCE($5, classification_basis),
                         notes = COALESCE($6, notes),
                         tags_json = COALESCE(($7::text)::jsonb, tags_json),
                         source_refs_json = ($8::text)::jsonb,
                         revision = GREATEST($9, updated_at_unix_ms + 1, revision + 1),
                         updated_at_unix_ms = GREATEST($9, updated_at_unix_ms + 1, revision + 1)
                     WHERE workspace_id = $1 AND knowledge_id = $2 AND revision = $3",
                    &[
                        &run.workspace_id,
                        &knowledge.knowledge_id,
                        &expected,
                        &content,
                        &knowledge.classification_basis,
                        &knowledge.notes,
                        &tags,
                        &source_refs,
                        &now,
                    ],
                )
                .map_err(database)?;
            if updated != 1 {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            continue;
        }
        let inserted = transaction
            .execute(
                "INSERT INTO yichen_xingshi.temporary_knowledge_records
                    (workspace_id, knowledge_id, content, classification_basis, notes, tags_json,
                     source_refs_json, recorded_at_unix_ms, write_lease_id, created_at_unix_ms,
                     revision, updated_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, ($6::text)::jsonb, ($7::text)::jsonb,
                         $8, $9, $8, $8, $8)
                 ON CONFLICT (workspace_id, knowledge_id) DO NOTHING",
                &[
                    &run.workspace_id,
                    &knowledge.knowledge_id,
                    &content,
                    &knowledge.classification_basis,
                    &knowledge.notes,
                    &tags,
                    &source_refs,
                    &now,
                    &write_lease_id,
                ],
            )
            .map_err(database)?;
        if inserted != 1 {
            let unchanged = transaction
                .query_opt(
                    "SELECT knowledge_id FROM yichen_xingshi.temporary_knowledge_records
                     WHERE workspace_id = $1 AND knowledge_id = $2 AND content = $3
                       AND classification_basis IS NOT DISTINCT FROM $4
                       AND notes IS NOT DISTINCT FROM $5
                       AND tags_json IS NOT DISTINCT FROM ($6::text)::jsonb
                       AND source_refs_json @> ($7::text)::jsonb
                       AND source_refs_json <@ ($7::text)::jsonb
                     FOR UPDATE",
                    &[
                        &run.workspace_id,
                        &knowledge.knowledge_id,
                        &content,
                        &knowledge.classification_basis,
                        &knowledge.notes,
                        &tags,
                        &source_refs,
                    ],
                )
                .map_err(storage)?;
            if unchanged.is_none() {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
        }
    }
    Ok(())
}

fn write_social_organizations(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
    candidates: &BTreeMap<String, String>,
    now: i64,
) -> Result<(), XingshiFormalError> {
    for organization in &envelope.organizations {
        let existing = transaction
            .query_opt(
                "SELECT revision FROM yichen_xingshi.social_organizations
                 WHERE workspace_id = $1 AND organization_id = $2 FOR UPDATE",
                &[&run.workspace_id, &organization.organization_id],
            )
            .map_err(storage)?;
        let existing_revision = existing
            .as_ref()
            .map(|row| to_u64(row.get("revision")))
            .transpose()?;
        let tags = organization.tags.as_ref().map(json_text).transpose()?;
        let source_refs = json_text(&organization.source_refs)?;
        match (existing, organization.expected_revision) {
            (None, None) => {
                transaction
                    .execute(
                        "INSERT INTO yichen_xingshi.social_organizations
                            (workspace_id, organization_id, organization_kind, title, perception,
                             member_notes, acquaintance_notes, memo, tags_json, source_refs_json,
                             revision, created_at_unix_ms, updated_at_unix_ms)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8,
                                 ($9::text)::jsonb, ($10::text)::jsonb, $11, $11, $11)",
                        &[
                            &run.workspace_id,
                            &organization.organization_id,
                            &organization.organization_kind,
                            &organization.title,
                            &organization.perception,
                            &organization.member_notes,
                            &organization.acquaintance_notes,
                            &organization.memo,
                            &tags,
                            &source_refs,
                            &now,
                        ],
                    )
                    .map_err(database)?;
            }
            (Some(_), Some(expected)) if existing_revision == Some(expected) => {
                let changed = transaction
                    .execute(
                        "UPDATE yichen_xingshi.social_organizations SET
                            organization_kind = $3, title = $4,
                            perception = COALESCE($5, perception),
                            member_notes = COALESCE($6, member_notes),
                            acquaintance_notes = COALESCE($7, acquaintance_notes),
                            memo = COALESCE($8, memo),
                            tags_json = COALESCE(($9::text)::jsonb, tags_json),
                            source_refs_json = ($10::text)::jsonb,
                            revision = GREATEST($11, updated_at_unix_ms + 1, revision + 1),
                            updated_at_unix_ms = GREATEST(
                                $11, updated_at_unix_ms + 1, revision + 1
                            )
                         WHERE workspace_id = $1 AND organization_id = $2 AND revision = $12",
                        &[
                            &run.workspace_id,
                            &organization.organization_id,
                            &organization.organization_kind,
                            &organization.title,
                            &organization.perception,
                            &organization.member_notes,
                            &organization.acquaintance_notes,
                            &organization.memo,
                            &tags,
                            &source_refs,
                            &now,
                            &to_i64(expected)?,
                        ],
                    )
                    .map_err(database)?;
                if changed != 1 {
                    return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                }
            }
            _ => return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict)),
        }
    }
    for membership in &envelope.organization_memberships {
        let person_record_id = resolve_relationship_person_selector(
            transaction,
            &run.workspace_id,
            membership.person_id.as_deref(),
            membership.person_candidate_id.as_deref(),
            membership.person_channel_identity.as_ref(),
            candidates,
        )?
        .record_id;
        let organization_exists = transaction
            .query_one(
                "SELECT EXISTS (
                     SELECT 1 FROM yichen_xingshi.social_organizations
                     WHERE workspace_id = $1 AND organization_id = $2
                 )",
                &[&run.workspace_id, &membership.organization_id],
            )
            .map_err(storage)?
            .get::<_, bool>(0);
        if !organization_exists {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        let source_refs = json_text(&membership.source_refs)?;
        match membership.operation {
            OrganizationMembershipOperation::Upsert => {
                transaction
                    .execute(
                        "INSERT INTO yichen_xingshi.social_organization_memberships
                    (workspace_id, organization_id, person_record_id, relation_label, notes,
                     source_refs_json, created_at_unix_ms, updated_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, ($6::text)::jsonb, $7, $7)
                 ON CONFLICT (workspace_id, organization_id, person_record_id) DO UPDATE SET
                    relation_label = EXCLUDED.relation_label,
                    notes = COALESCE(
                        EXCLUDED.notes,
                        yichen_xingshi.social_organization_memberships.notes
                    ),
                    source_refs_json = EXCLUDED.source_refs_json,
                    updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                        &[
                            &run.workspace_id,
                            &membership.organization_id,
                            &person_record_id,
                            &membership
                                .relation_label
                                .as_deref()
                                .ok_or_else(invalid_request_error)?,
                            &membership.notes,
                            &source_refs,
                            &now,
                        ],
                    )
                    .map_err(database)?;
            }
            OrganizationMembershipOperation::Remove => {
                let deleted = transaction
                    .execute(
                        "DELETE FROM yichen_xingshi.social_organization_memberships
                         WHERE workspace_id = $1 AND organization_id = $2
                           AND person_record_id = $3",
                        &[
                            &run.workspace_id,
                            &membership.organization_id,
                            &person_record_id,
                        ],
                    )
                    .map_err(database)?;
                if deleted != 1 {
                    return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                }
            }
        }
    }
    Ok(())
}

fn reconcile_relationship_account_bindings(
    client: &mut Client,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    let mut transaction = client.transaction().map_err(storage)?;
    let lock_key = format!("xingshi-relationship-bindings:{workspace_id}");
    transaction
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
            &[&lock_key],
        )
        .map_err(storage)?;
    let invalid_binding = transaction
        .query_one(
            "SELECT EXISTS (
                 SELECT 1
                 FROM yichen_xingshi.relationship_account_bindings AS binding
                 JOIN yichen_xingshi.relationship_records AS relationship
                   ON relationship.workspace_id = binding.workspace_id
                  AND relationship.record_id = binding.record_id
                 WHERE binding.workspace_id = $1
                   AND (
                       binding.person_id <> relationship.person_id
                       OR relationship.channel_identity_index_json ->> binding.account_key
                              IS DISTINCT FROM binding.account_value
                   )
             )",
            &[&workspace_id],
        )
        .map_err(storage)?
        .get::<_, bool>(0);
    if invalid_binding {
        return Err(integrity_error());
    }
    let counts = transaction
        .query_one(
            "SELECT
                 COALESCE((
                     SELECT count(*)
                     FROM yichen_xingshi.relationship_records AS relationship
                     CROSS JOIN LATERAL jsonb_each_text(
                         relationship.channel_identity_index_json
                     )
                         AS account(key, value)
                     WHERE relationship.workspace_id = $1
                 ), 0)::bigint AS embedded_count,
                 (
                     SELECT count(*)
                     FROM yichen_xingshi.relationship_account_bindings
                     WHERE workspace_id = $1
                 )::bigint AS binding_count",
            &[&workspace_id],
        )
        .map_err(storage)?;
    let embedded_count = counts.get::<_, i64>("embedded_count");
    let binding_count = counts.get::<_, i64>("binding_count");
    if embedded_count != binding_count {
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.relationship_account_bindings
                 (workspace_id, account_key, account_value, record_id, person_id,
                  created_at_unix_ms, updated_at_unix_ms)
                 SELECT relationship.workspace_id, account.key, account.value,
                        relationship.record_id, relationship.person_id,
                        relationship.created_at_unix_ms, relationship.updated_at_unix_ms
                 FROM yichen_xingshi.relationship_records AS relationship
                 CROSS JOIN LATERAL jsonb_each_text(
                     relationship.channel_identity_index_json
                 )
                     AS account(key, value)
                 WHERE relationship.workspace_id = $1
                 ORDER BY account.key, relationship.record_id
                 ON CONFLICT (workspace_id, account_key) DO NOTHING",
                &[&workspace_id],
            )
            .map_err(storage)?;
        let missing_or_conflicting = transaction
            .query_one(
                "SELECT EXISTS (
                     SELECT 1
                     FROM yichen_xingshi.relationship_records AS relationship
                     CROSS JOIN LATERAL jsonb_each_text(
                         relationship.channel_identity_index_json
                     )
                         AS account(key, value)
                     LEFT JOIN yichen_xingshi.relationship_account_bindings AS binding
                       ON binding.workspace_id = relationship.workspace_id
                      AND binding.account_key = account.key
                      AND binding.account_value = account.value
                      AND binding.record_id = relationship.record_id
                      AND binding.person_id = relationship.person_id
                     WHERE relationship.workspace_id = $1
                       AND binding.account_key IS NULL
                 )",
                &[&workspace_id],
            )
            .map_err(storage)?
            .get::<_, bool>(0);
        if missing_or_conflicting {
            return Err(integrity_error());
        }
    }
    transaction.commit().map_err(storage)
}

fn insert_relationship(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    step_id: &str,
    relationship: &RelationshipProposal,
    item_index: i32,
    now: i64,
) -> Result<String, XingshiFormalError> {
    let channel_identity_index = relationship
        .channel_identity_index
        .as_ref()
        .ok_or_else(invalid_request_error)?;
    reject_new_native_device_bindings(channel_identity_index)?;
    let person_id = issue_person_id(run, relationship, item_index)?;
    let objective_identity = json_text(
        relationship
            .objective_identity_attributes
            .as_ref()
            .ok_or_else(invalid_request_error)?,
    )?;
    let channel_identity = json_text(channel_identity_index)?;
    let channel_details = crate::channel_identities::hydrate_channel_identities(
        relationship.channel_identities.clone().unwrap_or_default(),
        channel_identity_index,
    );
    crate::channel_identities::validate_channel_identities(
        &channel_details,
        channel_identity_index,
    )?;
    let channel_details_json = json_text(&channel_details)?;
    let objective_relationships = json_text(
        relationship
            .objective_relationships
            .as_ref()
            .ok_or_else(invalid_request_error)?,
    )?;
    let subjective_relationships = json_text(
        relationship
            .subjective_relationships
            .as_ref()
            .ok_or_else(invalid_request_error)?,
    )?;
    let knowledge = json_text(
        relationship
            .knowledge_and_experiences
            .as_ref()
            .ok_or_else(invalid_request_error)?,
    )?;
    let source_refs = json_text(&relationship.source_refs)?;
    let subjective_affinity = relationship
        .subjective_affinity
        .ok_or_else(invalid_request_error)?;
    let long_term_summary = relationship
        .long_term_summary
        .as_deref()
        .ok_or_else(invalid_request_error)?;
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.relationship_person_identity_registry
             (workspace_id, person_id, identity_kind, lifecycle_status, created_at_unix_ms)
             VALUES ($1, $2, 'current', 'active', $3)",
            &[&run.workspace_id, &person_id, &now],
        )
        .map_err(database)?;
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.relationship_records
             (workspace_id, record_id, person_id, occurred_week, source_refs_json,
              origin_run_id, origin_step_id, origin_item_index, revision,
              created_at_unix_ms, updated_at_unix_ms,
              objective_identity_attributes_json, channel_identity_index_json, channel_identities_json,
              objective_relationships_json, subjective_relationships_json,
              subjective_affinity, knowledge_and_experiences_json,
              long_term_summary, temporary_notes, person_relationships_json)
             VALUES
             ($1, $2, $2, $3, ($4::text)::jsonb,
              $5, $6, $7, $8, $8, $8,
              ($9::text)::jsonb, ($10::text)::jsonb, ($17::text)::jsonb,
              ($11::text)::jsonb, ($12::text)::jsonb,
              $13, ($14::text)::jsonb, $15, $16, '[]'::jsonb)",
            &[
                &run.workspace_id,
                &person_id,
                &relationship.occurred_week,
                &source_refs,
                &run.run_id,
                &step_id,
                &item_index,
                &now,
                &objective_identity,
                &channel_identity,
                &objective_relationships,
                &subjective_relationships,
                &subjective_affinity,
                &knowledge,
                &long_term_summary,
                &relationship.temporary_notes,
                &channel_details_json,
            ],
        )
        .map_err(database)?;
    bind_relationship_accounts(
        transaction,
        run,
        channel_identity_index,
        &person_id,
        &person_id,
        now,
    )?;
    Ok(person_id)
}

fn update_relationship(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    step_id: &str,
    relationship: &RelationshipProposal,
    item_index: i32,
    expected_revision: u64,
    now: i64,
) -> Result<String, XingshiFormalError> {
    let record_id =
        resolve_relationship_update_record(transaction, &run.workspace_id, relationship)?;
    let current = transaction
        .query_opt(
            "SELECT person_id, revision, channel_identity_index_json, channel_identities_json
             FROM yichen_xingshi.relationship_records
             WHERE workspace_id = $1 AND record_id = $2
             FOR UPDATE",
            &[&run.workspace_id, &record_id],
        )
        .map_err(storage)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?;
    if current.get::<_, i64>("revision") != to_i64(expected_revision)? {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    let current_person_id = current.get::<_, String>("person_id");
    crate::self_identity::require_ordinary_person(&current_person_id)?;
    crate::self_identity::require_ordinary_person(&record_id)?;
    if current_person_id
        != relationship
            .person_id
            .as_deref()
            .ok_or_else(invalid_request_error)?
    {
        return Err(integrity_error());
    }
    let mut removed_channel_identities = Vec::new();
    let final_channel_identity_index =
        if let Some(patches) = relationship.channel_identity_patches.as_ref() {
            let mut identities = serde_json::from_value::<BTreeMap<String, String>>(
                current.get("channel_identity_index_json"),
            )
            .map_err(|_| integrity_error())?;
            for patch in patches {
                let identity = &patch.channel_identity;
                if is_native_device_binding(&identity.key, &identity.value) {
                    return Err(XingshiFormalError::new(
                        XingshiFormalErrorKind::InvalidTransition,
                    ));
                }
                match patch.operation {
                    ChannelIdentityPatchOperation::Upsert => {
                        if identities
                            .get(&identity.key)
                            .is_some_and(|current_value| current_value != &identity.value)
                        {
                            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                        }
                        identities.insert(identity.key.clone(), identity.value.clone());
                    }
                    ChannelIdentityPatchOperation::Remove => {
                        if identities.get(&identity.key) != Some(&identity.value) {
                            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                        }
                        identities.remove(&identity.key);
                        removed_channel_identities.push(identity.clone());
                    }
                }
            }
            Some(identities)
        } else {
            None
        };
    let channel_identity = final_channel_identity_index
        .as_ref()
        .map(json_text)
        .transpose()?;
    let current_index: BTreeMap<String, String> =
        serde_json::from_value(current.get("channel_identity_index_json"))
            .map_err(|_| integrity_error())?;
    let final_index = final_channel_identity_index
        .as_ref()
        .unwrap_or(&current_index);
    let channel_details = if let Some(details) = relationship.channel_identities.as_ref() {
        crate::channel_identities::validate_channel_identities(details, final_index)?;
        details.clone()
    } else {
        crate::channel_identities::hydrate_channel_identities(
            serde_json::from_value(current.get("channel_identities_json"))
                .map_err(|_| integrity_error())?,
            final_index,
        )
    };
    let channel_details_json = json_text(&channel_details)?;
    let objective_identity = relationship
        .objective_identity_attributes
        .as_ref()
        .map(json_text)
        .transpose()?;
    let objective_relationships = relationship
        .objective_relationships
        .as_ref()
        .map(json_text)
        .transpose()?;
    let subjective_relationships = relationship
        .subjective_relationships
        .as_ref()
        .map(json_text)
        .transpose()?;
    let knowledge = relationship
        .knowledge_and_experiences
        .as_ref()
        .map(json_text)
        .transpose()?;
    let source_refs = json_text(&relationship.source_refs)?;
    let expected = to_i64(expected_revision)?;
    let clear_temporary_notes = relationship.clear_temporary_notes == Some(true);
    let updated = transaction
        .execute(
            "UPDATE yichen_xingshi.relationship_records SET
             objective_identity_attributes_json = COALESCE(($3::text)::jsonb,
                                                           objective_identity_attributes_json),
             objective_relationships_json = COALESCE(($4::text)::jsonb,
                                                     objective_relationships_json),
             subjective_relationships_json = COALESCE(($5::text)::jsonb,
                                                      subjective_relationships_json),
             subjective_affinity = COALESCE($6, subjective_affinity),
             knowledge_and_experiences_json = COALESCE(($7::text)::jsonb,
                                                       knowledge_and_experiences_json),
             long_term_summary = COALESCE($8, long_term_summary),
             temporary_notes = CASE WHEN $9 THEN NULL
                 ELSE COALESCE($10, temporary_notes) END,
             channel_identity_index_json = COALESCE(($18::text)::jsonb,
                                                    channel_identity_index_json),
             channel_identities_json = ($19::text)::jsonb,
             occurred_week = $11,
             source_refs_json = ($12::text)::jsonb, origin_run_id = $13,
             origin_step_id = $14, origin_item_index = $15,
             revision = GREATEST($16, updated_at_unix_ms + 1, revision + 1),
             updated_at_unix_ms = GREATEST($16, updated_at_unix_ms + 1, revision + 1)
             WHERE workspace_id = $1 AND record_id = $2 AND revision = $17",
            &[
                &run.workspace_id,
                &record_id,
                &objective_identity,
                &objective_relationships,
                &subjective_relationships,
                &relationship.subjective_affinity,
                &knowledge,
                &relationship.long_term_summary,
                &clear_temporary_notes,
                &relationship.temporary_notes,
                &relationship.occurred_week,
                &source_refs,
                &run.run_id,
                &step_id,
                &item_index,
                &now,
                &expected,
                &channel_identity,
                &channel_details_json,
            ],
        )
        .map_err(database)?;
    if updated != 1 {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    if let Some(channel_identity_index) = final_channel_identity_index.as_ref() {
        for identity in removed_channel_identities {
            let removed = transaction
                .execute(
                    "DELETE FROM yichen_xingshi.relationship_account_bindings
                     WHERE workspace_id = $1 AND account_key = $2 AND account_value = $3
                       AND record_id = $4 AND person_id = $5",
                    &[
                        &run.workspace_id,
                        &identity.key,
                        &identity.value,
                        &record_id,
                        &current_person_id,
                    ],
                )
                .map_err(database)?;
            if removed != 1 {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
        }
        bind_relationship_accounts(
            transaction,
            run,
            channel_identity_index,
            &record_id,
            &current_person_id,
            now,
        )?;
    }
    Ok(record_id)
}

fn reject_new_native_device_bindings(
    proposed: &BTreeMap<String, String>,
) -> Result<(), XingshiFormalError> {
    if proposed
        .iter()
        .any(|(key, value)| is_native_device_binding(key, value))
    {
        Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ))
    } else {
        Ok(())
    }
}

pub(crate) fn is_native_device_binding(account_key: &str, account_value: &str) -> bool {
    account_value.len() == 64
        && account_value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && runtime_identity_account_key(
            YICHEN_NATIVE_INGRESS_DOMAIN,
            BEICHEN_NATIVE_STABLE_ENDPOINT,
            account_value,
        )
        .is_ok_and(|expected| expected == account_key)
}

fn bind_relationship_accounts(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    channel_identity_index: &BTreeMap<String, String>,
    record_id: &str,
    person_id: &str,
    now: i64,
) -> Result<(), XingshiFormalError> {
    crate::self_identity::validate_account_ownership(person_id, channel_identity_index)?;
    for (account_key, account_value) in channel_identity_index {
        let affected = transaction
            .execute(
                "INSERT INTO yichen_xingshi.relationship_account_bindings
                 (workspace_id, account_key, account_value, record_id, person_id,
                  created_at_unix_ms, updated_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $6)
                 ON CONFLICT (workspace_id, account_key) DO UPDATE
                 SET updated_at_unix_ms = EXCLUDED.updated_at_unix_ms
                 WHERE yichen_xingshi.relationship_account_bindings.account_value
                         = EXCLUDED.account_value
                   AND yichen_xingshi.relationship_account_bindings.record_id
                         = EXCLUDED.record_id
                   AND yichen_xingshi.relationship_account_bindings.person_id
                         = EXCLUDED.person_id",
                &[
                    &run.workspace_id,
                    &account_key,
                    &account_value,
                    &record_id,
                    &person_id,
                    &now,
                ],
            )
            .map_err(database)?;
        if affected != 1 {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
    }
    let binding_count = transaction
        .query_one(
            "SELECT count(*)
             FROM yichen_xingshi.relationship_account_bindings
             WHERE workspace_id = $1 AND record_id = $2",
            &[&run.workspace_id, &record_id],
        )
        .map_err(storage)?
        .get::<_, i64>(0);
    if binding_count
        != i64::try_from(channel_identity_index.len()).map_err(|_| integrity_error())?
    {
        return Err(integrity_error());
    }
    let projection_is_current = transaction
        .query_one(
            "SELECT NOT EXISTS (
                 SELECT 1
                 FROM yichen_xingshi.relationship_account_bindings AS binding
                 JOIN yichen_xingshi.relationship_records AS relationship
                   ON relationship.workspace_id = binding.workspace_id
                  AND relationship.record_id = binding.record_id
                  AND relationship.person_id = binding.person_id
                 WHERE binding.workspace_id = $1 AND binding.record_id = $2
                   AND (binding.person_id <> $3
                        OR relationship.channel_identity_index_json
                             ->> binding.account_key IS DISTINCT FROM binding.account_value)
             )",
            &[&run.workspace_id, &record_id, &person_id],
        )
        .map_err(storage)?
        .get::<_, bool>(0);
    if !projection_is_current {
        return Err(integrity_error());
    }
    Ok(())
}

fn resolve_relationship_update_record(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    relationship: &RelationshipProposal,
) -> Result<String, XingshiFormalError> {
    let person_id = relationship
        .person_id
        .as_deref()
        .ok_or_else(invalid_request_error)?;
    transaction
        .query_opt(
            "SELECT record_id
             FROM yichen_xingshi.relationship_records
             WHERE workspace_id = $1 AND person_id = $2",
            &[&workspace_id, &person_id],
        )
        .map_err(storage)?
        .map(|row| row.get::<_, String>("record_id"))
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))
}

static PERSON_ID_NONCE: AtomicU64 = AtomicU64::new(0);

fn issue_person_id(
    run: &FormalRunRecord,
    relationship: &RelationshipProposal,
    item_index: i32,
) -> Result<String, XingshiFormalError> {
    let candidate_id = relationship
        .candidate_id
        .as_deref()
        .ok_or_else(invalid_request_error)?;
    issue_person_id_for_operation(&run.workspace_id, &format!("formal:{}", run.run_id), candidate_id, item_index)
}

pub(crate) fn issue_person_id_for_operation(
    workspace_id: &str,
    operation_id: &str,
    candidate_id: &str,
    item_index: i32,
) -> Result<String, XingshiFormalError> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| integrity_error())?
        .as_nanos();
    let process_id = std::process::id();
    loop {
        let nonce = PERSON_ID_NONCE.fetch_add(1, Ordering::Relaxed);
        let digest = sha256_parts(&[
            "xingshi.person-id.v1",
            workspace_id,
            operation_id,
            candidate_id,
            &item_index.to_string(),
            &nanos.to_string(),
            &process_id.to_string(),
            &nonce.to_string(),
        ]);
        let person_id = format!("PID_{}", crockford_130_bits(&digest)?);
        if !crate::self_identity::is_self_person(&person_id) {
            return Ok(person_id);
        }
    }
}

fn crockford_130_bits(hex_digest: &str) -> Result<String, XingshiFormalError> {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut bytes = Vec::with_capacity(32);
    for pair in hex_digest.as_bytes().chunks_exact(2) {
        let pair = std::str::from_utf8(pair).map_err(|_| integrity_error())?;
        bytes.push(u8::from_str_radix(pair, 16).map_err(|_| integrity_error())?);
    }
    if bytes.len() != 32 {
        return Err(integrity_error());
    }
    let mut output = String::with_capacity(26);
    let mut buffer = 0_u32;
    let mut bits = 0_u8;
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 && output.len() < 26 {
            bits -= 5;
            output.push(char::from(ALPHABET[((buffer >> bits) & 31) as usize]));
        }
        if output.len() == 26 {
            break;
        }
        buffer &= (1_u32 << bits).saturating_sub(1);
    }
    if output.len() != 26 {
        return Err(integrity_error());
    }
    Ok(output)
}

fn write_journals(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    envelope: &ProposalEnvelope,
    now: i64,
) -> Result<(), XingshiFormalError> {
    for journal in &envelope.journals {
        match journal.kind {
            JournalKind::Weekly => {
                insert_weekly_journal(transaction, run, &envelope.step_id, journal, now)?
            }
            JournalKind::Monthly => {
                insert_monthly_journal(transaction, run, &envelope.step_id, journal, now)?
            }
            JournalKind::Yearly => {
                insert_yearly_journal(transaction, run, &envelope.step_id, journal, now)?
            }
        }
    }
    Ok(())
}

fn insert_weekly_journal(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    step_id: &str,
    journal: &JournalProposal,
    now: i64,
) -> Result<(), XingshiFormalError> {
    let source_refs = json_text(&journal.source_refs)?;
    let updated = match journal.expected_revision {
        None => transaction
            .execute(
                "INSERT INTO yichen_xingshi.weekly_journals
                 (workspace_id, journal_id, title, content, week_start, week_end,
                  source_refs_json, origin_run_id, origin_step_id, revision,
                  created_at_unix_ms, updated_at_unix_ms)
                 VALUES
                 ($1, $2, $3, $4, $5, $6, ($7::text)::jsonb,
                  $8, $9, $10, $10, $10)
                 ON CONFLICT (workspace_id, journal_id) DO NOTHING",
                &[
                    &run.workspace_id,
                    &journal.journal_id,
                    &journal.title,
                    &journal.content,
                    &journal.period_start,
                    &journal.period_end,
                    &source_refs,
                    &run.run_id,
                    &step_id,
                    &now,
                ],
            )
            .map_err(database)?,
        Some(expected_revision) => {
            let expected = to_i64(expected_revision)?;
            transaction
                .execute(
                    "UPDATE yichen_xingshi.weekly_journals SET
                     title = $3, content = $4, week_start = $5, week_end = $6,
                     source_refs_json = ($7::text)::jsonb, origin_run_id = $8,
                     origin_step_id = $9,
                     revision = GREATEST($10, updated_at_unix_ms + 1, revision + 1),
                     updated_at_unix_ms = GREATEST($10, updated_at_unix_ms + 1, revision + 1)
                     WHERE workspace_id = $1 AND journal_id = $2
                       AND revision = $11",
                    &[
                        &run.workspace_id,
                        &journal.journal_id,
                        &journal.title,
                        &journal.content,
                        &journal.period_start,
                        &journal.period_end,
                        &source_refs,
                        &run.run_id,
                        &step_id,
                        &now,
                        &expected,
                    ],
                )
                .map_err(database)?
        }
    };
    if updated != 1 {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    Ok(())
}

fn insert_monthly_journal(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    step_id: &str,
    journal: &JournalProposal,
    now: i64,
) -> Result<(), XingshiFormalError> {
    let source_refs = json_text(&journal.source_refs)?;
    let updated = match journal.expected_revision {
        None => transaction
            .execute(
                "INSERT INTO yichen_xingshi.monthly_journals
                 (workspace_id, journal_id, title, content,
                  last_month_plan_review, new_month_plan, month_start, month_end,
                  source_refs_json, origin_run_id, origin_step_id, revision,
                  created_at_unix_ms, updated_at_unix_ms)
                 VALUES
                 ($1, $2, $3, $4, $5, $6, $7, $8, ($9::text)::jsonb,
                  $10, $11, $12, $12, $12)
                 ON CONFLICT (workspace_id, journal_id) DO NOTHING",
                &[
                    &run.workspace_id,
                    &journal.journal_id,
                    &journal.title,
                    &journal.content,
                    &journal.last_month_plan_review,
                    &journal.new_month_plan,
                    &journal.period_start,
                    &journal.period_end,
                    &source_refs,
                    &run.run_id,
                    &step_id,
                    &now,
                ],
            )
            .map_err(database)?,
        Some(expected_revision) => {
            let expected = to_i64(expected_revision)?;
            transaction
                .execute(
                    "UPDATE yichen_xingshi.monthly_journals SET
                     title = $3, content = $4,
                     last_month_plan_review = COALESCE($5, last_month_plan_review),
                     new_month_plan = COALESCE($6, new_month_plan),
                     month_start = $7, month_end = $8,
                     source_refs_json = ($9::text)::jsonb, origin_run_id = $10,
                     origin_step_id = $11,
                     revision = GREATEST($12, updated_at_unix_ms + 1, revision + 1),
                     updated_at_unix_ms = GREATEST($12, updated_at_unix_ms + 1, revision + 1)
                     WHERE workspace_id = $1 AND journal_id = $2
                       AND revision = $13",
                    &[
                        &run.workspace_id,
                        &journal.journal_id,
                        &journal.title,
                        &journal.content,
                        &journal.last_month_plan_review,
                        &journal.new_month_plan,
                        &journal.period_start,
                        &journal.period_end,
                        &source_refs,
                        &run.run_id,
                        &step_id,
                        &now,
                        &expected,
                    ],
                )
                .map_err(database)?
        }
    };
    if updated != 1 {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    Ok(())
}

fn insert_yearly_journal(
    transaction: &mut Transaction<'_>,
    run: &FormalRunRecord,
    step_id: &str,
    journal: &JournalProposal,
    now: i64,
) -> Result<(), XingshiFormalError> {
    let source_refs = json_text(&journal.source_refs)?;
    let updated = match journal.expected_revision {
        None => transaction
            .execute(
                "INSERT INTO yichen_xingshi.yearly_journals
                 (workspace_id, journal_id, title, content, year_start, year_end,
                  source_refs_json, origin_run_id, origin_step_id, revision,
                  created_at_unix_ms, updated_at_unix_ms)
                 VALUES
                 ($1, $2, $3, $4, $5, $6, ($7::text)::jsonb,
                  $8, $9, $10, $10, $10)
                 ON CONFLICT (workspace_id, journal_id) DO NOTHING",
                &[
                    &run.workspace_id,
                    &journal.journal_id,
                    &journal.title,
                    &journal.content,
                    &journal.period_start,
                    &journal.period_end,
                    &source_refs,
                    &run.run_id,
                    &step_id,
                    &now,
                ],
            )
            .map_err(database)?,
        Some(expected_revision) => {
            let expected = to_i64(expected_revision)?;
            transaction
                .execute(
                    "UPDATE yichen_xingshi.yearly_journals SET
                     title = $3, content = $4, year_start = $5, year_end = $6,
                     source_refs_json = ($7::text)::jsonb, origin_run_id = $8,
                     origin_step_id = $9,
                     revision = GREATEST($10, updated_at_unix_ms + 1, revision + 1),
                     updated_at_unix_ms = GREATEST($10, updated_at_unix_ms + 1, revision + 1)
                     WHERE workspace_id = $1 AND journal_id = $2
                       AND revision = $11",
                    &[
                        &run.workspace_id,
                        &journal.journal_id,
                        &journal.title,
                        &journal.content,
                        &journal.period_start,
                        &journal.period_end,
                        &source_refs,
                        &run.run_id,
                        &step_id,
                        &now,
                        &expected,
                    ],
                )
                .map_err(database)?
        }
    };
    if updated != 1 {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    Ok(())
}

fn item_index(index: usize) -> Result<i32, XingshiFormalError> {
    i32::try_from(index)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))
}

fn json_text<T: Serialize>(value: &T) -> Result<String, XingshiFormalError> {
    serde_json::to_string(value)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))
}

fn parse_json(value: &str) -> Result<Value, XingshiFormalError> {
    serde_json::from_str(value)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use yichen_contracts::{JobStepReplayPolicy, Retryability, TraceContext};

    fn direct_cognition_envelope_for_test() -> ProposalEnvelope {
        serde_json::from_value(json!({
            "schema_version": 1,
            "run_id": "run-direct-cognition",
            "step_id": "03-daily-cognition-and-temporary-knowledge",
            "source_manifest_sha256": "a".repeat(64),
            "proposal_mode": "task_bound_direct",
            "events": [],
            "cognitions": [{
                "expected_revision": 4,
                "payload": {
                    "cognition_id": "cognition-1",
                    "content": "Current durable cognition",
                    "score": 80,
                    "tags": ["planning"],
                    "short_summary": "Planning preference",
                    "domain": "planning",
                    "action_hint": "Use when planning"
                },
                "source_refs": ["source-1"],
                "classification_basis": "Confirmed durable preference"
            }],
            "cognition_revisions": [{
                "candidate_id": "direct-cognition-1",
                "revision_id": "revision-1",
                "new_cognition": {
                    "cognition_id": "cognition-1",
                    "content": "Current durable cognition",
                    "score": 80,
                    "tags": ["planning"],
                    "short_summary": "Planning preference",
                    "domain": "planning",
                    "action_hint": "Use when planning"
                },
                "all_old_refs": [{"cognition_id": "cognition-1", "revision": 4}],
                "model_judgment": "Replace the confirmed row",
                "model_reasoning": "The frozen source gives a confirmed update",
                "operations": [{
                    "operation_id": "operation-1",
                    "kind": "replace",
                    "old_cognition_ids": ["cognition-1"],
                    "note": "Replace"
                }]
            }],
            "relationships": [],
            "temporary_knowledge": [],
            "organizations": [],
            "organization_memberships": [],
            "journals": [],
            "self_reflection": null
        }))
        .expect("direct cognition fixture")
    }

    #[test]
    fn non_event_optional_refs_still_require_frozen_source_ownership() {
        let mut envelope = direct_cognition_envelope_for_test();
        envelope.cognitions[0].source_refs.clear();
        envelope.temporary_knowledge.push(serde_json::from_value(json!({
            "operation": "delete", "knowledge_id": "knowledge-1", "expected_revision": 7
        })).expect("version-bound delete without references"));
        validate_envelope_source_refs(&envelope, &BTreeSet::new()).expect("omitted sources are allowed");
        envelope.temporary_knowledge[0].source_refs = vec!["source-other-task".to_owned()];
        assert!(validate_envelope_source_refs(&envelope, &BTreeSet::from(["source-1".to_owned()])).is_err());
        envelope.temporary_knowledge[0].source_refs = vec!["source-1".to_owned()];
        validate_envelope_source_refs(&envelope, &BTreeSet::from(["source-1".to_owned()]))
            .expect("supplied source belongs to this frozen task");
    }

    fn period_head_run(status: FormalRunStatus) -> FormalRunRecord {
        FormalRunRecord {
            run_id: "run-period-head".to_owned(),
            job_id: "job-period-head".to_owned(),
            workspace_id: "workspace-period-head".to_owned(),
            task_kind: FormalTaskKind::DailyEvent,
            period_key: "2026-08-30".to_owned(),
            generation: 3,
            supersedes_run_id: None,
            supersession_kind: None,
            trigger_kind: "manual".to_owned(),
            status,
            timezone_name: "Asia/Hong_Kong".to_owned(),
            window_start_unix_ms: 1,
            window_end_exclusive_unix_ms: 2,
            graph_id: "graph".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({}),
            source_selection: None,
            source_manifest_sha256: None,
            source_fingerprint_sha256: None,
            error_code: None,
            revision: 7,
            created_at_unix_ms: 10,
            updated_at_unix_ms: 20,
        }
    }

    fn period_head_fence() -> FormalPeriodHeadFence {
        FormalPeriodHeadFence {
            run_id: "run-period-head".to_owned(),
            generation: 3,
            revision: 4,
            updated_at_unix_ms: 21,
        }
    }

    fn period_head_receipt(status: FormalRunStatus) -> FormalRunReceipt {
        let result = json!({});
        FormalRunReceipt {
            receipt_id: "receipt-period-head".to_owned(),
            run_id: "run-period-head".to_owned(),
            status,
            barrier_summary: json!({}),
            commit_ids: vec![],
            result_sha256: canonical_sha256(&result).expect("receipt result hash"),
            result,
            completed_at_unix_ms: 22,
        }
    }

    fn period_head_job(state: JobState) -> FormalPeriodHeadJobSnapshot {
        let run = period_head_run(FormalRunStatus::Pending);
        let mut record = crate::jobs::build_formal_job(
            &run,
            TraceContext::root("1".repeat(32), "2".repeat(16)).expect("trace"),
            "person-period-head",
        )
        .expect("period-head job");
        record.state = state;
        record.revision += 1;
        FormalPeriodHeadJobSnapshot {
            job_id: record.job_id.clone(),
            workspace_id: record.workspace_id.clone(),
            state,
            record,
        }
    }

    fn assemble_period_head_for_test(
        workspace_id: &str,
        task_kind: FormalTaskKind,
        period_key: &str,
        fence: FormalPeriodHeadFence,
        run: FormalRunRecord,
        receipt: Option<FormalRunReceipt>,
    ) -> Result<FormalPeriodHeadResult, XingshiFormalError> {
        assemble_period_head(
            FormalPeriodHeadExpectation {
                workspace_id,
                expected_created_by: "person-period-head",
                task_kind,
                period_key,
            },
            fence,
            run,
            receipt,
            period_head_job(JobState::Queued),
        )
    }

    #[test]
    fn missing_period_head_is_explicit_and_not_successful() {
        let result = missing_period_head(FormalTaskKind::DailyEvent, "2026-08-30");
        assert_eq!(result.task_kind, FormalTaskKind::DailyEvent);
        assert_eq!(result.period_key, "2026-08-30");
        assert_eq!(result.head, None);
        assert!(!result.formal_completion_confirmed);
    }

    #[test]
    fn manual_run_completion_and_current_head_use_identical_success_evidence() {
        for status in [
            FormalRunStatus::Pending,
            FormalRunStatus::Failed,
            FormalRunStatus::Completed,
            FormalRunStatus::CompletedNoop,
        ] {
            let run = period_head_run(status);
            let receipt = matches!(status, FormalRunStatus::Completed | FormalRunStatus::CompletedNoop)
                .then(|| period_head_receipt(status));
            let evidence = validate_formal_run_completion(
                FormalPeriodHeadExpectation {
                    workspace_id: &run.workspace_id,
                    expected_created_by: "person-period-head",
                    task_kind: run.task_kind,
                    period_key: &run.period_key,
                },
                &run,
                receipt.as_ref(),
                &period_head_job(JobState::Queued),
            ).expect("the original run owner and receipt contract");
            let head = assemble_period_head_for_test(
                &run.workspace_id, run.task_kind, &run.period_key,
                period_head_fence(), run.clone(), receipt,
            ).expect("same evidence through current-head reader");
            let projected = head.head.unwrap();
            assert_eq!(evidence, (projected.receipt_id, projected.receipt_status, projected.completed_at_unix_ms));
            assert_eq!(head.formal_completion_confirmed, evidence.1.is_some());
        }
    }

    #[test]
    fn manual_old_success_remains_valid_after_a_new_pending_or_failed_generation() {
        let previous = period_head_run(FormalRunStatus::CompletedNoop);
        let receipt = period_head_receipt(previous.status);
        let mut previous_job = period_head_job(JobState::Succeeded);
        assert_eq!(
            validate_formal_run_completion(
                FormalPeriodHeadExpectation {
                    workspace_id: &previous.workspace_id,
                    expected_created_by: "person-period-head",
                    task_kind: previous.task_kind,
                    period_key: &previous.period_key,
                },
                &previous,
                Some(&receipt),
                &previous_job,
            )
            .expect_err("a succeeded job with pending steps remains invalid")
            .kind(),
            XingshiFormalErrorKind::StorageIntegrity,
        );
        for step in &mut previous_job.record.steps {
            step.state = JobStepState::Succeeded;
            step.attempt = 1;
            step.progress = yichen_contracts::TaskProgress::new(1, Some(1), None).unwrap();
            step.started_at_unix_ms = Some(previous.created_at_unix_ms);
            step.finished_at_unix_ms = Some(receipt.completed_at_unix_ms);
        }
        let total_steps = previous_job.record.steps.len() as u64;
        previous_job.record.progress =
            yichen_contracts::TaskProgress::new(total_steps, Some(total_steps), None).unwrap();
        previous_job.record.updated_at_unix_ms = receipt.completed_at_unix_ms;
        previous_job
            .record
            .validate()
            .expect("complete succeeded job fixture");
        for next_status in [FormalRunStatus::Pending, FormalRunStatus::Failed] {
            let mut next = period_head_run(next_status);
            next.run_id = "run-next-generation".to_owned();
            next.job_id = "job-next-generation".to_owned();
            next.generation = previous.generation + 1;
            next.supersedes_run_id = Some(previous.run_id.clone());
            next.supersession_kind = Some(FormalRunSupersessionKind::ManualRerun);
            let record = crate::jobs::build_formal_job(
                &next, TraceContext::root("1".repeat(32), "2".repeat(16)).unwrap(),
                "person-period-head",
            ).unwrap();
            let next_job = FormalPeriodHeadJobSnapshot {
                job_id: record.job_id.clone(), workspace_id: record.workspace_id.clone(), state: record.state, record,
            };
            let head = assemble_period_head(
                FormalPeriodHeadExpectation {
                    workspace_id: &previous.workspace_id, expected_created_by: "person-period-head",
                    task_kind: previous.task_kind, period_key: &previous.period_key,
                },
                FormalPeriodHeadFence {
                    run_id: next.run_id.clone(), generation: next.generation, revision: 5, updated_at_unix_ms: 23,
                },
                next, None, next_job,
            ).unwrap();
            assert!(!head.formal_completion_confirmed);
            let old_success = validate_formal_run_completion(
                FormalPeriodHeadExpectation {
                    workspace_id: &previous.workspace_id, expected_created_by: "person-period-head",
                    task_kind: previous.task_kind, period_key: &previous.period_key,
                },
                &previous, Some(&receipt), &previous_job,
            ).unwrap();
            assert_eq!(old_success.2, Some(receipt.completed_at_unix_ms));
        }
    }

    #[test]
    fn manual_run_completion_store_projection_is_read_only_and_shares_head_validation() {
        let source = include_str!("store.rs");
        let method = source.split_once("    pub fn get_run_completion(").unwrap().1
            .split_once("    pub fn get_source_binding(").unwrap().0;
        assert!(method.contains(".read_only(true)"));
        assert!(method.contains("load_run_receipt"));
        assert!(method.contains("validate_formal_run_completion"));
        assert!(method.contains("FROM yichen_jobs.queue"));
        assert!(!method.contains("formal_period_heads"));
        for mutation in [".execute(", "INSERT ", "UPDATE ", "DELETE ", "FOR UPDATE"] {
            assert!(!method.contains(mutation));
        }
        let head = source.split_once("fn assemble_period_head(").unwrap().1
            .split_once("fn validate_formal_run_completion(").unwrap().0;
        assert!(head.contains("validate_formal_run_completion"));
    }

    #[test]
    fn direct_cognition_snapshot_requires_exact_old_refs_and_current_revisions() {
        let envelope = direct_cognition_envelope_for_test();
        assert_eq!(
            direct_cognition_snapshot_ids(&envelope).expect("exact old-ref set"),
            vec!["cognition-1"]
        );
        validate_direct_cognition_snapshot(
            &envelope,
            &BTreeMap::from([("cognition-1".to_owned(), 4)]),
        )
        .expect("matching cognition CAS snapshot");

        for current in [
            BTreeMap::new(),
            BTreeMap::from([("cognition-1".to_owned(), 5)]),
        ] {
            assert_eq!(
                validate_direct_cognition_snapshot(&envelope, &current)
                    .expect_err("missing or stale cognition revision")
                    .kind(),
                XingshiFormalErrorKind::Conflict
            );
        }

        let mut mismatched_refs = envelope.clone();
        mismatched_refs.cognition_revisions[0].operations[0]
            .old_cognition_ids
            .push("cognition-unbound".to_owned());
        assert_eq!(
            direct_cognition_snapshot_ids(&mismatched_refs)
                .expect_err("operation refs must equal the frozen old-ref set")
                .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );
    }

    #[test]
    fn direct_cognition_create_rejects_an_existing_identifier() {
        let mut envelope = direct_cognition_envelope_for_test();
        envelope.cognitions[0].expected_revision = None;
        envelope.cognition_revisions.clear();

        validate_direct_cognition_snapshot(&envelope, &BTreeMap::new())
            .expect("new identifier is absent");
        assert_eq!(
            validate_direct_cognition_snapshot(
                &envelope,
                &BTreeMap::from([("cognition-1".to_owned(), 4)]),
            )
            .expect_err("create cannot overwrite an existing cognition")
            .kind(),
            XingshiFormalErrorKind::Conflict
        );
    }

    #[test]
    fn period_head_store_path_is_strictly_read_only() {
        let source = include_str!("store.rs");
        let method = source
            .split_once("    pub fn get_period_head(")
            .expect("period-head store method")
            .1
            .split_once("    pub fn get_source_binding(")
            .expect("next store method")
            .0;
        assert!(method.contains(".read_only(true)"));
        assert!(method.contains("formal_period_heads"));
        assert!(method.contains("load_run_receipt"));
        assert!(method.contains("FROM yichen_jobs.queue"));
        assert!(method.contains("record_json"));
        for mutation in [".execute(", "INSERT ", "UPDATE ", "DELETE ", "FOR UPDATE"] {
            assert!(
                !method.contains(mutation),
                "period-head store path contains mutation token {mutation}"
            );
        }
    }

    #[test]
    fn stored_source_binding_reads_keep_integrity_checks_without_mutation_lifecycle_rules() {
        let source = include_str!("store.rs");
        let method = source
            .split_once("    pub fn get_source_binding(")
            .expect("persisted source reader")
            .1
            .split_once("    pub fn cancel_run(")
            .expect("next store method")
            .0;
        assert!(method.contains("receipt.validate_stored_for_run(&run)?"));
        assert!(!method.contains("receipt.validate_for_run(&run)?"));
        for check in [
            "source_manifest_sha256",
            "receipt.binding_id()",
            "receipt.source_kind()",
            "receipt.source_sha256()",
            "source_fingerprint_sha256",
            "receipt.source_fingerprint_sha256()",
        ] {
            assert!(
                method.contains(check),
                "missing frozen-source check {check}"
            );
        }
        for mutation in [".execute(", "INSERT ", "UPDATE ", "DELETE ", "FOR UPDATE"] {
            assert!(!method.contains(mutation));
        }
    }

    #[test]
    fn r21_commit_receipt_diagnostic_projection_is_read_only_and_content_free() {
        let source = include_str!("store.rs");
        let method = source
            .split_once("    pub fn get_commit_receipts_for_run(")
            .expect("commit receipt diagnostic projection")
            .1
            .split_once("    pub fn get_run_source_activation(")
            .expect("next store method")
            .0;
        assert!(method.contains("FROM yichen_xingshi.commit_receipts"));
        assert!(method.contains("row_counts_json::text AS row_counts_json_text"));
        assert!(!method.contains("result_json"));
        assert!(!method.contains("staged_formal_commit_payloads"));
        for mutation in [".execute(", "INSERT ", "UPDATE ", "DELETE ", "FOR UPDATE"] {
            assert!(
                !method.contains(mutation),
                "commit receipt projection contains mutation token {mutation}"
            );
        }
    }

    #[test]
    fn r21_run_source_activation_projection_is_read_only_and_content_free() {
        let source = include_str!("store.rs");
        let method = source
            .split_once("    pub fn get_run_source_activation(")
            .expect("source activation diagnostic projection")
            .1
            .split_once("    pub fn get_run_by_job_id(")
            .expect("next store method")
            .0;
        assert!(method.contains("FROM yichen_xingshi.formal_run_source_activations"));
        assert!(method.contains("m01_cutoff_seq"));
        assert!(method.contains("organizer_input_cutoff_seq"));
        for forbidden in [".execute(", "INSERT ", "UPDATE ", "DELETE ", "result_json"] {
            assert!(
                !method.contains(forbidden),
                "source activation projection contains mutation/content token {forbidden}"
            );
        }
    }

    #[test]
    fn period_head_requires_matching_completed_or_noop_receipt() {
        for status in [FormalRunStatus::Completed, FormalRunStatus::CompletedNoop] {
            let result = assemble_period_head_for_test(
                "workspace-period-head",
                FormalTaskKind::DailyEvent,
                "2026-08-30",
                period_head_fence(),
                period_head_run(status),
                Some(period_head_receipt(status)),
            )
            .expect("matching completion receipt");
            assert!(result.formal_completion_confirmed);
            let head = result.head.expect("period head");
            assert_eq!(head.run_status, status);
            assert_eq!(head.receipt_status, Some(status));
            assert_eq!(head.head_revision, 4);
            assert_eq!(head.run_revision, 7);
        }

        for status in [FormalRunStatus::Completed, FormalRunStatus::CompletedNoop] {
            assert!(
                assemble_period_head_for_test(
                    "workspace-period-head",
                    FormalTaskKind::DailyEvent,
                    "2026-08-30",
                    period_head_fence(),
                    period_head_run(status),
                    None,
                )
                .is_err()
            );
        }
        assert!(
            assemble_period_head_for_test(
                "workspace-period-head",
                FormalTaskKind::DailyEvent,
                "2026-08-30",
                period_head_fence(),
                period_head_run(FormalRunStatus::Completed),
                Some(period_head_receipt(FormalRunStatus::CompletedNoop)),
            )
            .is_err()
        );
    }

    #[test]
    fn incomplete_period_heads_never_report_formal_success() {
        for status in [
            FormalRunStatus::Pending,
            FormalRunStatus::Running,
            FormalRunStatus::Blocked,
            FormalRunStatus::Failed,
            FormalRunStatus::Cancelled,
        ] {
            let result = assemble_period_head_for_test(
                "workspace-period-head",
                FormalTaskKind::DailyEvent,
                "2026-08-30",
                period_head_fence(),
                period_head_run(status),
                None,
            )
            .expect("non-completed head without receipt");
            assert!(!result.formal_completion_confirmed);
            assert_eq!(result.head.expect("head").receipt_id, None);
            assert!(
                assemble_period_head_for_test(
                    "workspace-period-head",
                    FormalTaskKind::DailyEvent,
                    "2026-08-30",
                    period_head_fence(),
                    period_head_run(status),
                    Some(period_head_receipt(FormalRunStatus::Completed)),
                )
                .is_err(),
                "non-completed run accepted a completion receipt"
            );
        }
    }

    #[test]
    fn period_head_scope_and_fence_mismatches_fail_closed() {
        let verify = |workspace_id, task_kind, period_key, fence, run| {
            assemble_period_head_for_test(workspace_id, task_kind, period_key, fence, run, None)
        };
        assert!(
            verify(
                "other-workspace",
                FormalTaskKind::DailyEvent,
                "2026-08-30",
                period_head_fence(),
                period_head_run(FormalRunStatus::Pending),
            )
            .is_err()
        );
        assert!(
            verify(
                "workspace-period-head",
                FormalTaskKind::WeeklyJournal,
                "2026-W35",
                period_head_fence(),
                period_head_run(FormalRunStatus::Pending),
            )
            .is_err()
        );
        let mut wrong_generation = period_head_fence();
        wrong_generation.generation += 1;
        assert!(
            verify(
                "workspace-period-head",
                FormalTaskKind::DailyEvent,
                "2026-08-30",
                wrong_generation,
                period_head_run(FormalRunStatus::Pending),
            )
            .is_err()
        );
    }

    #[test]
    fn period_head_rejects_any_mismatched_job_owner_column_or_record_field() {
        let verify = |job| {
            assemble_period_head(
                FormalPeriodHeadExpectation {
                    workspace_id: "workspace-period-head",
                    expected_created_by: "person-period-head",
                    task_kind: FormalTaskKind::DailyEvent,
                    period_key: "2026-08-30",
                },
                period_head_fence(),
                period_head_run(FormalRunStatus::Pending),
                None,
                job,
            )
        };

        let mut persisted_job_id = period_head_job(JobState::Queued);
        persisted_job_id.job_id = "other-job".to_owned();
        assert!(verify(persisted_job_id).is_err());

        let mut persisted_workspace = period_head_job(JobState::Queued);
        persisted_workspace.workspace_id = "other-workspace".to_owned();
        assert!(verify(persisted_workspace).is_err());

        let mut record_id = period_head_job(JobState::Queued);
        record_id.record.job_id = "other-job".to_owned();
        assert!(verify(record_id).is_err());

        let mut record_type = period_head_job(JobState::Queued);
        record_type.record.job_type = "xingshi.formal.weekly_journal".to_owned();
        assert!(verify(record_type).is_err());

        let mut record_workspace = period_head_job(JobState::Queued);
        record_workspace.record.workspace_id = "other-workspace".to_owned();
        assert!(verify(record_workspace).is_err());

        let mut record_creator = period_head_job(JobState::Queued);
        record_creator.record.created_by = "other-person".to_owned();
        assert!(verify(record_creator).is_err());

        let mut record_state = period_head_job(JobState::Queued);
        record_state.state = JobState::Failed;
        assert!(verify(record_state).is_err());
    }

    #[test]
    fn period_head_receipt_requires_canonical_lowercase_result_hash() {
        let verify = |receipt| {
            assemble_period_head(
                FormalPeriodHeadExpectation {
                    workspace_id: "workspace-period-head",
                    expected_created_by: "person-period-head",
                    task_kind: FormalTaskKind::DailyEvent,
                    period_key: "2026-08-30",
                },
                period_head_fence(),
                period_head_run(FormalRunStatus::Completed),
                Some(receipt),
                period_head_job(JobState::Queued),
            )
        };

        let mut malformed = period_head_receipt(FormalRunStatus::Completed);
        malformed.result_sha256 = "not-a-sha256".to_owned();
        assert!(verify(malformed).is_err());

        let mut uppercase = period_head_receipt(FormalRunStatus::Completed);
        uppercase.result_sha256 = uppercase.result_sha256.to_ascii_uppercase();
        assert!(verify(uppercase).is_err());

        let mut mismatched = period_head_receipt(FormalRunStatus::Completed);
        mismatched.result = json!({"tampered": true});
        assert!(verify(mismatched).is_err());
    }

    #[test]
    fn content_revision_token_is_monotonic_across_legacy_and_same_millisecond_writes() {
        assert_eq!(
            next_content_revision_token(1_000, 900, 2)
                .expect("existing revision floor should be preserved"),
            1_000
        );
        assert_eq!(
            next_content_revision_token(1_000, 1_000, 2)
                .expect("same-millisecond write should advance the revision"),
            1_001
        );
        assert_eq!(
            next_content_revision_token(1_000, 900, 1_500)
                .expect("newer observed timestamp should advance the revision"),
            1_501
        );
        assert!(next_content_revision_token(0, 900, 2).is_err());
    }

    #[test]
    fn public_business_projection_is_top_level_and_budgeted_after_standard_time_conversion() {
        let opaque = json!({
            "revision": 7,
            "updated_at_unix_ms": "opaque",
            "nested_time_unix_ms": "also opaque"
        });
        let mut record = json!({
            "record_id": "event-1",
            "revision": 1,
            "created_at_unix_ms": 1_788_000_000_000_u64,
            "updated_at_unix_ms": 1_788_000_000_123_u64,
            "experienced_start_unix_ms": null,
            "context": opaque.clone()
        });
        publicize_content_record(&mut record).expect("public content projection");
        assert_eq!(record["modified_at"], "2026-08-29T10:40:00.123Z");
        assert_eq!(record["created_at"], "2026-08-29T10:40:00.000Z");
        assert!(record["experienced_start_at"].is_null());
        assert_eq!(record["context"], opaque);
        assert!(record.get("revision").is_none());
        assert!(record.get("updated_at_unix_ms").is_none());

        let expected_bytes = canonical_json_bytes(&vec![record.clone()])
            .expect("projected record bytes")
            .len() as u32;
        let response = bounded_paged_response("event_records", vec![record], 1, 0, expected_bytes)
            .expect("projected page");
        assert_eq!(response["output_bytes"], json!(expected_bytes));
        assert_eq!(
            canonical_json_bytes(response["records"].as_array().expect("records"))
                .expect("response bytes")
                .len() as u32,
            expected_bytes
        );
    }

    #[test]
    fn formal_table_freeze_projection_keeps_internal_revision_and_timestamps() {
        let raw = json!({
            "record_id": "event-1",
            "summary": "frozen event",
            "revision": 7,
            "created_at_unix_ms": 1_788_000_000_000_u64,
            "updated_at_unix_ms": 1_788_000_000_123_u64,
            "experienced_start_unix_ms": null,
        });

        let mut public = vec![raw.clone()];
        finalize_business_query_rows(&mut public, false).expect("public projection");
        assert!(public[0].get("revision").is_none());
        assert!(public[0].get("updated_at_unix_ms").is_none());
        assert_eq!(public[0]["modified_at"], "2026-08-29T10:40:00.123Z");
        assert!(public[0]["experienced_start_at"].is_null());

        let mut internal = vec![raw];
        finalize_business_query_rows(&mut internal, true).expect("formal freeze projection");
        assert_eq!(internal[0]["revision"], 7);
        assert_eq!(internal[0]["created_at_unix_ms"], 1_788_000_000_000_u64);
        assert_eq!(internal[0]["updated_at_unix_ms"], 1_788_000_000_123_u64);
        assert!(internal[0].get("modified_at").is_none());
    }

    #[test]
    fn formal_table_freeze_dataset_gate_is_limited_to_host_tables() {
        assert_eq!(
            FORMAL_TABLE_FREEZE_DATASETS,
            [
                "daily_events",
                "social_organizations",
                "social_organization_memberships",
            ]
        );
        assert!(!FORMAL_TABLE_FREEZE_DATASETS.contains(&"event_records"));
        assert!(!FORMAL_TABLE_FREEZE_DATASETS.contains(&"cognition_records"));
    }

    #[test]
    fn cognition_modified_time_resolution_uses_the_authoritative_records_table() {
        assert_eq!(
            business_revision_table_and_key("cognition_records", false).expect("cognition table"),
            ("cognition_records", "cognition_id")
        );
        assert!(business_revision_table_and_key("cognition_current", false).is_err());
    }

    #[test]
    fn terminal_job_failure_requires_the_same_unowned_failed_step() {
        let error = yichen_contracts::ErrorEnvelope::new(
            "job.interrupted_non_replayable",
            yichen_contracts::ErrorCategory::Conflict,
            "error.job.interrupted_non_replayable",
            Retryability::Manual,
            yichen_contracts::ErrorSeverity::Warning,
            "a".repeat(32),
        )
        .expect("error");
        let progress = yichen_contracts::TaskProgress::new(0, Some(1), None).expect("progress");
        let job = JobRecord {
            trace: yichen_contracts::TraceContext::root("a".repeat(32), "b".repeat(16))
                .expect("trace"),
            job_id: "job-terminal".to_owned(),
            job_type: "xingshi.formal.daily_event".to_owned(),
            workspace_id: "workspace-terminal".to_owned(),
            created_by: "person-terminal".to_owned(),
            state: JobState::Failed,
            steps: vec![yichen_contracts::JobStep {
                step_id: "03-daily-event".to_owned(),
                operation: "xingshi.formal.daily_event".to_owned(),
                state: JobStepState::Failed,
                replay_policy: yichen_contracts::JobStepReplayPolicy::Idempotent,
                checkpoint_ref: None,
                attempt: 3,
                max_attempts: 3,
                progress: progress.clone(),
                error: Some(error.clone()),
                started_at_unix_ms: Some(1),
                finished_at_unix_ms: Some(2),
            }],
            current_step_id: None,
            progress,
            cancellation: None,
            error: Some(error),
            created_at_unix_ms: 1,
            updated_at_unix_ms: 2,
            revision: 6,
        };
        let step = FormalStepRecord {
            run_id: "run-terminal".to_owned(),
            step_id: "03-daily-event".to_owned(),
            step_kind: FormalStepKind::DailyEvent,
            status: FormalStepStatus::Running,
            attempt: 1,
            input_sha256: "c".repeat(64),
            output_sha256: None,
            input_artifact_refs: vec![],
            output_artifact_ref: None,
            beichen_run_id: None,
            error_code: None,
            started_at_unix_ms: 1,
            finished_at_unix_ms: None,
        };
        job.validate().expect("valid terminal job");
        assert_eq!(
            terminal_job_failure_for_step(&job, &step),
            Some("job.interrupted_non_replayable")
        );
        let mut other = step.clone();
        other.attempt = 4;
        assert!(terminal_job_failure_for_step(&job, &other).is_none());
        other = step.clone();
        other.step_id = "different-step".to_owned();
        assert!(terminal_job_failure_for_step(&job, &other).is_none());
        other = step.clone();
        other.step_kind = FormalStepKind::SourceManifest;
        assert!(terminal_job_failure_for_step(&job, &other).is_none());
        other = step.clone();
        other.status = FormalStepStatus::Completed;
        assert!(terminal_job_failure_for_step(&job, &other).is_none());
        let mut changed = job.clone();
        changed
            .error
            .as_mut()
            .expect("failed job fixture should retain its error")
            .retryability = Retryability::Automatic;
        assert!(terminal_job_failure_for_step(&changed, &step).is_none());
        changed = job.clone();
        changed.steps[0]
            .error
            .as_mut()
            .expect("failed step fixture should retain its error")
            .retryability = Retryability::Automatic;
        assert!(terminal_job_failure_for_step(&changed, &step).is_none());
        let automatic = yichen_contracts::ErrorEnvelope::new(
            "xingshi.formal.model_output_retryable",
            yichen_contracts::ErrorCategory::TemporarilyUnavailable,
            "error.xingshi.formal.model_output_retryable",
            Retryability::Automatic,
            yichen_contracts::ErrorSeverity::Warning,
            "a".repeat(32),
        )
        .expect("automatic error");
        changed = job.clone();
        changed.error = Some(automatic.clone());
        changed.steps[0].error = Some(automatic);
        assert_eq!(
            terminal_job_failure_for_step(&changed, &step),
            Some("xingshi.formal.model_output_retryable")
        );
        changed.steps[0].attempt = 1;
        changed.steps[0].max_attempts = 3;
        assert_eq!(
            terminal_job_failure_for_step(&changed, &step),
            Some("xingshi.formal.model_output_retryable")
        );
        changed.steps[0].replay_policy = JobStepReplayPolicy::NonReplayable;
        assert_eq!(
            terminal_job_failure_for_step(&changed, &step),
            Some("xingshi.formal.model_output_retryable")
        );
        changed.steps[0].replay_policy = JobStepReplayPolicy::Idempotent;
        changed.steps[0].attempt = 100;
        changed.steps[0].max_attempts = 100;
        assert_eq!(
            terminal_job_failure_for_step(&changed, &step),
            Some("xingshi.formal.model_output_retryable")
        );
        changed = job.clone();
        changed.state = JobState::Running;
        changed.current_step_id = Some(step.step_id.clone());
        assert!(terminal_job_failure_for_step(&changed, &step).is_none());
        changed = job.clone();
        changed.steps.push(changed.steps[0].clone());
        assert!(terminal_job_failure_for_step(&changed, &step).is_none());
    }

    #[test]
    fn poisoned_store_gate_remains_closed_after_the_unwinding_owner_exits() {
        let gate = Arc::new(Mutex::new(7_u8));
        let poisoned = Arc::clone(&gate);
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.lock().expect("test gate");
            panic!("poison test gate");
        })
        .join();

        assert!(gate.is_poisoned());
        let error = lock_formal_client(&gate).expect_err("poisoned owner client must fail closed");
        assert_eq!(error.kind(), XingshiFormalErrorKind::StorageUnavailable);
        assert_eq!(
            error.diagnostic_code(),
            "xingshi.formal.storage_client_lock_poisoned"
        );
        assert!(gate.is_poisoned());
    }

    #[test]
    fn completed_noop_requires_an_explicit_zero_count_proposal_receipt() {
        assert!(proposal_validation_proves_noop(&json!({
            "aggregate_proposal_sha256": "a".repeat(64),
            "proposal_step_ids": ["03-daily-event"],
            "proposal_count": 0,
        })));
        assert!(!proposal_validation_proves_noop(&json!({})));
        assert!(!proposal_validation_proves_noop(&json!({
            "proposal_count": 1,
        })));
        assert!(!proposal_validation_proves_noop(&json!({
            "proposal_count": "0",
        })));
    }

    #[test]
    fn runtime_cognition_candidates_are_limited_to_four() {
        let mut request = RuntimeReadRequest {
            workspace_id: "workspace-test".to_owned(),
            query_text: "candidate".to_owned(),
            actor_id: "account-1".to_owned(),
            source_id: "test.adapter".to_owned(),
            source_instance_id: "instance-1".to_owned(),
            fast_map_limit: 4,
            relationship_limit: 0,
            max_output_bytes: 12_000,
        };
        validate_runtime_read_request(&request).expect("four candidates without person search");
        request.fast_map_limit = 5;
        assert!(validate_runtime_read_request(&request).is_err());
        request.fast_map_limit = 0;
        assert!(validate_runtime_read_request(&request).is_err());
    }

    #[test]
    fn runtime_identity_key_uses_only_the_frozen_m1_actor_path() {
        let first = runtime_identity_account_key("external_channel", "qq:30003", "20002")
            .expect("valid identity key");
        let replay = runtime_identity_account_key("external_channel", "qq:30003", "20002")
            .expect("stable identity key");
        let other_endpoint = runtime_identity_account_key("external_channel", "qq:40004", "20002")
            .expect("valid scoped identity key");

        assert_eq!(first, replay);
        assert_ne!(first, other_endpoint);
        assert!(first.starts_with("account_"));
        assert_eq!(first.len(), 40);
        assert!(runtime_identity_account_key("external_channel", "qq:30003", "").is_err());
    }

    #[test]
    fn static_qq_lookup_preserves_exact_keys_and_only_adds_the_platform_candidate() {
        let mut request = RuntimeIdentityResolveRequest {
            workspace_id: "workspace".to_owned(), ingress_domain: "external_channel".to_owned(),
            stable_endpoint: "qq:30003".to_owned(), channel_account_id: "20002".to_owned(),
        };
        let keys = PostgresXingshiFormalStore::runtime_identity_request_account_keys(&request).unwrap();
        assert_eq!(keys.len(), 2);
        assert!(keys.contains_key(&runtime_identity_account_key("external_channel", "qq:30003", "20002").unwrap()));
        assert!(keys.contains_key(&runtime_identity_account_key("external_channel", "qq", "20002").unwrap()));
        for endpoint in ["matrix:30003", "yichen_framework:30003"] {
            request.stable_endpoint = endpoint.to_owned();
            assert_eq!(PostgresXingshiFormalStore::runtime_identity_request_account_keys(&request).unwrap().len(), 1);
        }
        request.stable_endpoint = "qq".to_owned();
        request.channel_account_id = "not-an-account".to_owned();
        assert_eq!(PostgresXingshiFormalStore::runtime_identity_request_account_keys(&request).unwrap_err().kind(),
            XingshiFormalErrorKind::InvalidRequest);
        assert_eq!(RuntimeIdentityLookup::Conflict {
            candidate_person_ids: vec!["PID_ONE".to_owned(), "PID_TWO".to_owned()], revision: 2,
        }.into_resolution().unwrap_err().kind(), XingshiFormalErrorKind::Conflict);
    }

    #[test]
    fn relationship_edge_projection_check_rejects_missing_and_extra_edges() {
        for required in [
            "jsonb_array_elements(relationship.person_relationships_json)",
            "target.person_id = desired.value ->> 'target_person_id'",
            "edge.target_record_id IS NULL",
            "relationship_person_edges edge",
            "NOT EXISTS (",
        ] {
            assert!(
                RELATIONSHIP_PERSON_EDGES_CURRENT_SQL.contains(required),
                "missing {required}"
            );
        }
    }

    #[test]
    fn formal_target_artifact_bound_uses_complete_escaped_json_not_model_page_size() {
        let value = json!({"subjects": [{"notes": "\\\"\n\u{4e2d}".repeat(12_000)}]});
        let serialized = serde_json::to_vec(&value).expect("serialized legal large row");
        assert!(serialized.len() > 40_960);
        assert_eq!(formal_target_artifact_json_size(&value).expect("artifact size"), serialized.len() as u64);
        let exact = serialized.len() as u64;
        assert_eq!(formal_target_artifact_json_size_with_limit(&value, exact).expect("exact boundary"), exact);
        let error = formal_target_artifact_json_size_with_limit(&value, exact - 1)
            .expect_err("one byte over the artifact limit fails without truncation");
        assert_eq!(error.diagnostic_code(), "xingshi.formal.target_artifact_bytes_exceeded");
        assert_eq!(FORMAL_TARGET_ARTIFACT_MAX_BYTES, 512 * 1024 * 1024);
        let rows = json!({"events": (0..10_001).map(|index| json!({"record_id": index})).collect::<Vec<_>>()});
        assert!(formal_target_artifact_json_size(&rows).is_ok());
    }

    #[test]
    fn chinese_sentence_produces_bounded_recall_terms() {
        let terms = lexical_query_terms("最近我和小明聊了每周规划，也想改善沟通方式。");

        assert!(terms.iter().any(|term| term == "小明"));
        assert!(terms.iter().any(|term| term == "规划"));
        assert!(terms.iter().any(|term| term == "沟通"));
        assert!(terms.len() <= 128);
    }

    #[test]
    fn latin_terms_are_normalized_and_deduplicated() {
        let terms = lexical_query_terms("Planning planning REVIEW");

        assert_eq!(terms, vec!["planning", "review"]);
    }

    #[test]
    fn cognition_recall_short_terms_keep_legacy_order_and_deduplication() {
        assert_eq!(
            lexical_query_terms("Planning planning REVIEW，量子编码!"),
            vec!["planning", "review", "量子编码", "量子", "子编", "编码", "量子编", "子编码"]
        );
        assert_eq!(lexical_query_terms("a A 中 中 z!"), vec!["中"]);
        assert!(lexical_query_terms(" -- 🙂 ! ").is_empty());
        let exact = (0..128).map(|index| format!("term{index:04}")).collect::<Vec<_>>();
        assert_eq!(lexical_query_terms(&exact.join(" ")), exact);
    }

    #[test]
    fn cognition_recall_long_chinese_retains_tail_bigrams_and_trigrams() {
        let prefix = (0..1_300).map(|index| char::from_u32(0x4E00 + index).unwrap()).collect::<String>();
        let query = format!("{prefix}量子编码");
        assert!(query.len() <= 4_096);
        let terms = lexical_query_terms(&query);
        assert_eq!(terms.len(), 128);
        for term in ["量子", "编码", "量子编", "子编码"] {
            assert!(terms.iter().any(|value| value == term), "missing tail term {term}");
        }
        assert!(terms.contains(&prefix.chars().take(2).collect()));
        assert_eq!(terms.iter().collect::<BTreeSet<_>>().len(), terms.len());
        assert_eq!(lexical_query_terms(&query), terms);
    }

    #[test]
    fn cognition_recall_long_mixed_input_keeps_tail_words_without_expanding_budget() {
        let prefix = (0..300).map(|index| format!("prefix{index:04}")).collect::<Vec<_>>().join(" ");
        let query = format!("{prefix}\n真正的问题是量子编码 omega_tail");
        assert!(query.len() <= 4_096);
        let terms = lexical_query_terms(&query);
        assert_eq!(terms.len(), 128);
        for term in ["prefix0000", "量子", "编码", "omega", "tail"] {
            assert!(terms.iter().any(|value| value == term), "missing head/tail term {term}");
        }
        assert_eq!(terms.iter().collect::<BTreeSet<_>>().len(), terms.len());
    }

    #[test]
    fn cognition_recall_tail_selection_deduplicates_overlapping_head_and_tail() {
        let prefix = (0..200).map(|index| format!("term{index:04}")).collect::<Vec<_>>().join(" ");
        let query = format!("{prefix} term0000 TERM0001 量子编码 ωμέγα ΩΜΈΓΑ");
        let terms = lexical_query_terms(&query);
        assert!(terms.len() <= 128);
        assert_eq!(terms.iter().collect::<BTreeSet<_>>().len(), terms.len());
        assert_eq!(terms.iter().filter(|term| *term == "term0000").count(), 1);
        assert_eq!(terms.iter().filter(|term| *term == "ωμέγα").count(), 1);
        assert!(terms.iter().any(|term| term == "量子编码"));
        assert_eq!(terms, lexical_query_terms(&query));
    }

    #[test]
    fn person_id_suffix_is_fixed_width_crockford_base32() {
        let suffix = crockford_130_bits(&"ab".repeat(32)).expect("valid sha256 hex");
        assert_eq!(suffix.len(), 26);
        assert!(
            suffix
                .bytes()
                .all(|byte| { b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&byte) })
        );
        assert!(crockford_130_bits("not-a-sha256").is_err());
    }

    #[test]
    fn canonical_chunks_support_offsets_beyond_sixteen_mibibytes() {
        let payload = "x".repeat(17 * 1024 * 1024);
        let offset = 16 * 1024 * 1024 + 123;

        validate_chunk_bounds(1, offset as u64, 4_096).expect("offset is accepted");
        let chunk =
            chunk_canonical_value(&payload, offset as u64, 4_096).expect("chunk is readable");

        assert_eq!(chunk["byte_offset"], offset);
        assert_eq!(chunk["chunk_bytes"], 4_096);
        assert!(chunk["next_offset"].as_u64().is_some());
        assert!(chunk.get("chunk_sha256").is_none());
        assert!(chunk.get("record_sha256").is_none());
    }

    #[test]
    fn chunk_offsets_above_the_hard_record_bound_are_rejected() {
        let error = validate_chunk_bounds(1, 536_870_913, 4_096)
            .expect_err("offset above the hard record bound must fail");

        assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidRequest);
    }

    #[test]
    fn formal_business_datasets_are_explicitly_allowlisted() {
        for dataset in [
            "daily_events",
            "formal_memory",
            "temporary_knowledge",
            "social_organizations",
            "social_organization_memberships",
            "relationship_person_edges",
        ] {
            validate_business_query_request(&RuntimeBusinessQueryRequest {
                workspace_id: "workspace".to_owned(),
                dataset: dataset.to_owned(),
                query_text: None,
                organization_id: None,
                activity_scope: None,
                limit: 20,
                offset: 0,
                max_output_bytes: 4_096,
            })
            .expect("approved formal data set");
        }
        assert!(
            validate_business_query_request(&RuntimeBusinessQueryRequest {
                workspace_id: "workspace".to_owned(),
                dataset: "system_log".to_owned(),
                query_text: None,
                organization_id: None,
                activity_scope: None,
                limit: 20,
                offset: 0,
                max_output_bytes: 4_096,
            })
            .is_err()
        );
        validate_business_query_request(&RuntimeBusinessQueryRequest {
            workspace_id: "workspace".to_owned(),
            dataset: "formal_memory_context".to_owned(),
            query_text: None,
            organization_id: None,
            activity_scope: Some("conversation:native-session".to_owned()),
            limit: 20,
            offset: 0,
            max_output_bytes: FORMAL_MEMORY_CONTEXT_MIN_OUTPUT_BYTES,
        })
        .expect("whole-record formal-memory context data set");
        for max_output_bytes in [
            FORMAL_MEMORY_CONTEXT_MIN_OUTPUT_BYTES - 1,
            FORMAL_MEMORY_CONTEXT_MAX_OUTPUT_BYTES + 1,
        ] {
            let error = validate_business_query_request(&RuntimeBusinessQueryRequest {
                workspace_id: "workspace".to_owned(),
                dataset: "formal_memory_context".to_owned(),
                query_text: None,
                organization_id: None,
                activity_scope: None,
                limit: 20,
                offset: 0,
                max_output_bytes,
            })
            .expect_err("context query must preserve a record-safe output budget");
            assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidRequest);
        }
        let error = validate_business_query_request(&RuntimeBusinessQueryRequest {
            workspace_id: "workspace".to_owned(),
            dataset: "formal_memory_m01_origins".to_owned(),
            query_text: None,
            organization_id: None,
            activity_scope: None,
            limit: 20,
            offset: 0,
            max_output_bytes: 4_096,
        })
        .expect_err("internal provenance must not be exposed as a business data set");
        assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidRequest);
    }

    #[test]
    fn formal_business_page_bounds_use_the_shared_safe_integer_contract() {
        let request = RuntimeBusinessQueryRequest {
            workspace_id: "workspace".to_owned(),
            dataset: "daily_events".to_owned(),
            query_text: None,
            organization_id: None,
            activity_scope: None,
            limit: 100,
            offset: 50_000,
            max_output_bytes: 40_960,
        };
        validate_business_query_request(&request)
            .expect("valid database offsets are not capped at ten thousand");

        let mut outside_safe_integer = request;
        outside_safe_integer.offset = 9_007_199_254_740_992;
        assert!(validate_business_query_request(&outside_safe_integer).is_err());
    }

    #[test]
    fn formal_recall_bounds_complete_envelope_and_advances_only_returned_rows() {
        let mut request = RuntimeBusinessQueryRequest {
            workspace_id: "workspace".to_owned(),
            dataset: "formal_memory".to_owned(),
            query_text: Some("\"".repeat(20)),
            organization_id: None,
            activity_scope: None,
            limit: 1,
            offset: 0,
            max_output_bytes: 40_960,
        };
        let rows = (1..=3)
            .rev()
            .map(|seq| {
                json!({
                    "record_id": format!("memory-{seq}"), "origin_m01_seq": seq,
                    "content_preview": "x".repeat(700),
                })
            })
            .collect::<Vec<_>>();
        let single = bounded_formal_recall_response(&request, rows.clone(), 3, 1, None)
            .expect("one row with cursor");
        request.max_output_bytes = (canonical_json_bytes(&single)
            .expect("encoded envelope")
            .len()
            + 256) as u32;
        request.limit = 3;
        let bounded = bounded_formal_recall_response(&request, rows.clone(), 3, 1, None)
            .expect("byte bounded page");
        assert_eq!(bounded["records"].as_array().expect("records").len(), 1);
        assert_eq!(bounded["next_offset"], Value::Null);
        assert_eq!(bounded["truncated"], true);
        assert!(
            canonical_json_bytes(&bounded).expect("bytes").len() + 256
                <= request.max_output_bytes as usize
        );
        let cursor =
            FormalRecallCursor::parse(bounded["next_cursor"].as_str().expect("cursor"), &request, None)
                .expect("bound cursor");
        assert_eq!(cursor.before_seq, 3);
        request.query_text = Some("x".repeat(4096));
        request.max_output_bytes = 1024;
        assert_eq!(
            bounded_formal_recall_response(&request, rows, 3, 0, None)
                .expect_err("oversize cursor cannot truncate silently")
                .diagnostic_code(),
            "xingshi.formal.business_page_exceeds_output_budget"
        );
    }

    #[test]
    fn formal_memory_context_pages_keys_before_fetching_whole_records() {
        let key_select = FORMAL_MEMORY_CONTEXT_KEY_PAGE_SQL
            .split("FROM")
            .next()
            .expect("key select");
        assert!(key_select.contains("memory_id"));
        assert!(key_select.contains("experienced_at_unix_ms"));
        assert!(!key_select.contains("content"));
        assert!(!key_select.contains("final_standard_information_json"));
        assert!(FORMAL_MEMORY_CONTEXT_KEY_PAGE_SQL.contains("LIMIT $3 OFFSET $4"));
        assert!(
            FORMAL_MEMORY_CONTEXT_KEY_PAGE_SQL
                .contains("memory.path_json ->> 'activity_scope' = $5")
        );
        assert!(FORMAL_MEMORY_CONTEXT_SELECTED_ROWS_SQL.contains("memory_id = ANY($2)"));
    }

    #[test]
    fn formal_memory_business_count_uses_same_history_generation_as_listing() {
        let (count_keys, organization_filter) = business_normal_key_query("formal_memory").unwrap();
        assert!(!organization_filter);
        let history = formal_memory_history_visible_sql!();
        assert!(count_keys.contains(history));
        assert!(formal_memory_listing_rows_query("formal_memory").contains(history));
        assert!(count_keys.contains("memory.context_json::text ILIKE '%' || $2 || '%'"));
        assert!(!count_keys.contains("LIMIT"), "total count remains the entire filtered set");
        let request = RuntimeBusinessQueryRequest {
            workspace_id: "synthetic-validation-only".to_owned(), dataset: "formal_memory".to_owned(),
            query_text: None, organization_id: None, activity_scope: None,
            limit: 50, offset: 0, max_output_bytes: BUSINESS_QUERY_MAX_OUTPUT_BYTES,
        };
        request.validate().unwrap();
        assert!(RuntimeBusinessQueryRequest { max_output_bytes: 65_536, ..request }.validate().is_err());
    }

    #[test]
    fn formal_memory_model_filter_is_shared_and_precedes_pagination() {
        let visibility = formal_memory_model_visible_sql!();
        for sql in [
            formal_memory_listing_query("formal_memory"),
            formal_memory_listing_query("formal_memory_dialogue"),
            FORMAL_MEMORY_CONTEXT_KEY_PAGE_SQL.to_owned(),
        ] {
            assert!(
                sql.find(visibility).expect("shared visibility predicate")
                    < sql.find("LIMIT $3 OFFSET $4").expect("bounded page")
            );
        }
        assert!(formal_memory_listing_query("formal_memory").contains("NOT $5::boolean OR"));
        assert!(!FORMAL_MEMORY_CONTEXT_KEY_PAGE_SQL.contains("NOT $5::boolean OR"));
        assert!(visibility.contains("internal.system_notification"));
        assert!(visibility.contains("{source,source_proof,connector_id}"));
        assert!(visibility.contains("beichen.response_delivery.dead_letter"));
        assert!(visibility.contains("jsonb_array_length"));
        assert!(!visibility.contains("LIKE"));
    }

    #[test]
    fn formal_memory_listing_uses_current_closure_membership() {
        // A preview may omit whole-record fields, but it cannot widen the
        // membership that the formal-memory context provider treats as current.
        for clause in [
            "JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark",
            "memory.origin_m01_seq <= watermark.highest_contiguous_origin_m01_seq",
            "JOIN yichen_xingshi.formal_memory_identity_registry AS identity",
            "identity.identity_kind = 'current'",
            "JOIN yichen_xingshi.formal_memory_source_receipts AS receipt",
            "JOIN yichen_xingshi.formal_memory_revisions AS revision",
            "revision.revision = memory.revision",
            "JOIN yichen_xingshi.formal_memory_organizer_inputs_logical AS input",
            "input.input_revision = revision.organizer_input_revision",
            "memory.zone_schema_version = 1",
        ] {
            assert!(
                formal_memory_listing_query("formal_memory").contains(clause),
                "listing closure is missing {clause}"
            );
            assert!(
                FORMAL_MEMORY_CONTEXT_KEY_PAGE_SQL.contains(clause),
                "context closure is missing {clause}"
            );
        }
        assert!(formal_memory_listing_query("formal_memory").contains("LIMIT $3 OFFSET $4"));
    }

    #[test]
    fn formal_memory_listing_qualifies_memory_record_columns() {
        // `formal_memory_records` and `formal_memory_revisions` both expose a
        // `revision` column. Keep every listing expression sourced from the
        // memory table qualified so a joined schema change cannot make the
        // preview query ambiguous.
        for expression in [
            "left(memory.content, 512)",
            "memory.importance",
            "memory.is_core",
            "memory.source_thread_id",
            "memory.experienced_at_unix_ms",
            "memory.revision",
            "memory.origin_m01_seq",
            "memory.origin_m01_information_id",
            "memory.content ILIKE",
            "memory.memory_kind ILIKE",
            "memory.context_json::text ILIKE",
            "ORDER BY memory.experienced_at_unix_ms ASC",
        ] {
            assert!(
                formal_memory_listing_query("formal_memory").contains(expression),
                "formal-memory listing is missing qualified expression {expression}"
            );
        }
        let listing_query = formal_memory_listing_query("formal_memory");
        let projection = listing_query
            .split_once(" FROM yichen_xingshi.formal_memory_records_logical AS memory")
            .expect("formal-memory listing source")
            .0;
        for unqualified in [
            "left(content, 512)",
            ", importance",
            ", is_core",
            ", source_thread_id",
            ", experienced_at_unix_ms",
            ", revision",
            ", origin_m01_seq",
            ", origin_m01_information_id",
        ] {
            assert!(
                !projection.contains(unqualified),
                "formal-memory projection contains unqualified expression {unqualified}"
            );
        }
        for unqualified in [
            "OR content ILIKE",
            "OR memory_kind ILIKE",
            "OR context_json::text ILIKE",
            "ORDER BY experienced_at_unix_ms ASC",
        ] {
            assert!(
                !formal_memory_listing_query("formal_memory").contains(unqualified),
                "formal-memory listing contains unqualified expression {unqualified}"
            );
        }
    }

    #[test]
    fn membership_restore_errors_obey_the_exact_organization_filter() {
        let request = RuntimeBusinessQueryRequest {
            workspace_id: "workspace".to_owned(),
            dataset: "social_organization_memberships".to_owned(),
            query_text: None,
            organization_id: Some("organization-a".to_owned()),
            activity_scope: None,
            limit: 20,
            offset: 0,
            max_output_bytes: 4_096,
        };
        assert!(restore_error_matches_business_filter(
            &request,
            &json!({"organization_id": "organization-a", "person_record_id": "person-1"}),
        ));
        assert!(!restore_error_matches_business_filter(
            &request,
            &json!({"organization_id": "organization-b", "person_record_id": "person-1"}),
        ));

        let unfiltered = RuntimeBusinessQueryRequest {
            organization_id: None,
            ..request
        };
        assert!(restore_error_matches_business_filter(
            &unfiltered,
            &json!({"organization_id": "organization-b", "person_record_id": "person-1"}),
        ));

        let query = restore_error_projection_query("target_key_sha256");
        assert!(
            query.contains("AND ($4::text IS NULL OR target_key_json ->> 'organization_id' = $4)")
        );
        assert!(query.contains("LIMIT $5 OFFSET $6"));
    }

    #[test]
    fn restore_error_projection_occupies_the_original_formal_memory_position() {
        let error = render_restore_error_projection(
            "formal_memory",
            json!({
                "memory_id": "memory-1",
                "experienced_at_unix_ms": 42,
            }),
            "a".repeat(64),
            "row-key".to_owned(),
            "baseline".to_owned(),
            "backup-1".to_owned(),
            "insert".to_owned(),
            "restore_failed".to_owned(),
            "{}".to_owned(),
            100,
            101,
        );
        let normal = json!({
            "record_id": "memory-1",
            "experienced_at_unix_ms": 42,
        });
        assert_eq!(error["record_id"], "memory-1");
        assert!(business_row_is_replaced_by_restore_error(
            "formal_memory",
            &normal,
            std::slice::from_ref(&error),
        ));
        assert_eq!(
            business_union_sort_key("formal_memory", &error),
            business_union_sort_key("formal_memory", &normal),
        );
    }

    #[test]
    fn formal_memory_union_pagination_covers_more_than_one_hundred_rows_once() {
        const LIMIT: u32 = 50;
        let all_rows = (1_u64..=101)
            .map(|sequence| {
                json!({
                    "record_id": format!("memory-{sequence:03}"),
                    "experienced_at_unix_ms": sequence,
                })
            })
            .collect::<Vec<_>>();
        assert!(all_rows.windows(2).all(|rows| {
            business_union_sort_key("formal_memory", &rows[0])
                <= business_union_sort_key("formal_memory", &rows[1])
        }));

        let mut seen = Vec::new();
        for offset in [0_u64, 50, 100] {
            // The database path reads an ordered prefix from offset zero, so
            // the union can apply the only logical offset exactly once.
            let fetch_len =
                usize::try_from(offset + u64::from(LIMIT) + 1).expect("small page bound");
            let candidates = page_business_restore_error_union(
                "formal_memory",
                all_rows.iter().take(fetch_len).cloned().collect(),
                Vec::new(),
                LIMIT,
                offset,
            )
            .expect("formal memory union page");
            let page = bounded_paged_response("formal_memory", candidates, LIMIT, offset, 40_960)
                .expect("bounded formal memory page");
            seen.extend(
                page["records"]
                    .as_array()
                    .expect("record array")
                    .iter()
                    .map(|row| row["record_id"].as_str().expect("record id").to_owned()),
            );
        }

        let expected = (1_u64..=101)
            .map(|sequence| format!("memory-{sequence:03}"))
            .collect::<Vec<_>>();
        let mut unique = seen.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(seen, expected);
        assert_eq!(unique.len(), expected.len());
    }

    #[test]
    fn organization_membership_exact_filter_is_dataset_scoped() {
        let allowed = RuntimeBusinessQueryRequest {
            workspace_id: "workspace".to_owned(),
            dataset: "social_organization_memberships".to_owned(),
            query_text: None,
            organization_id: Some("organization-1".to_owned()),
            activity_scope: None,
            limit: 20,
            offset: 0,
            max_output_bytes: 4_096,
        };
        assert!(validate_business_query_request(&allowed).is_ok());
        let wrong_dataset = RuntimeBusinessQueryRequest {
            dataset: "social_organizations".to_owned(),
            ..allowed
        };
        assert!(validate_business_query_request(&wrong_dataset).is_err());
    }

    #[test]
    fn external_identity_components_accept_real_provider_identifiers() {
        for value in [
            "person@example.com",
            "@alice:matrix.example",
            "Slack:U0123ABC",
            "用户-甲",
        ] {
            validate_external_identity_component(value).expect("valid provider identity");
        }
        validate_source_adapter("napcat.qq.main").expect("adapter remains a narrow identifier");
        validate_external_identity_component(&format!("{}ab", "界".repeat(682)))
            .expect("exact 2048-byte external identity is valid");
    }

    #[test]
    fn external_identity_components_reject_empty_oversized_and_control_text() {
        for value in [
            String::new(),
            "x".repeat(2_049),
            "actor\0id".to_owned(),
            "actor\nid".to_owned(),
        ] {
            let error = validate_external_identity_component(&value)
                .expect_err("invalid provider identity must fail");
            assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidRequest);
        }
        for adapter in ["/source", ".source", "来源", "source/main"] {
            let error = validate_source_adapter(adapter).expect_err("invalid adapter must fail");
            assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidRequest);
        }
    }

    #[test]
    fn event_host_temporal_fields_use_workspace_local_time() {
        let start = chrono::DateTime::parse_from_rfc3339("2026-08-30T16:00:01Z")
            .expect("event start")
            .timestamp_millis();
        let cutoff = chrono::DateTime::parse_from_rfc3339("2026-08-31T15:59:59.999Z")
            .expect("event cutoff")
            .timestamp_millis();
        let temporal = derive_event_temporal_metadata(
            start,
            cutoff,
            "Asia/Hong_Kong".parse().expect("timezone"),
        )
        .expect("host event metadata");
        assert_eq!(temporal.id_prefix, "E-20260831-000001");
        assert_eq!(temporal.cutoff_date, "2026-08-31");
        assert_eq!(temporal.occurred_week, "2026-W36");
    }

    #[test]
    fn daily_relationship_period_uses_iso_week_in_persisted_record() {
        assert_eq!(
            daily_period_iso_week("2026-08-30").expect("daily relationship week"),
            "2026-W35"
        );
        assert_eq!(
            daily_period_iso_week("2026-08-31").expect("daily relationship week"),
            "2026-W36"
        );
    }

    #[test]
    fn event_same_second_ordinal_is_at_least_two_digits_and_can_grow() {
        let prefix = "E-20260831-000001";
        assert_eq!(next_event_ordinal(prefix, &[]).expect("first ordinal"), 1);
        let existing = (1..=105)
            .map(|ordinal| format!("{prefix}-{ordinal:02}"))
            .collect::<Vec<_>>();
        assert_eq!(
            next_event_ordinal(prefix, &existing).expect("growing ordinal"),
            106
        );
        assert_eq!(format!("{prefix}-{:02}", 106_u64), "E-20260831-000001-106");
    }
}
