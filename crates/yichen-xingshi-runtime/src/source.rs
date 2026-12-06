use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard};

use chrono::{Datelike, LocalResult, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc, Weekday};
use chrono_tz::Tz;
use postgres::{Client, GenericClient, IsolationLevel, Row, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::batching::{MAX_SOURCE_FRAGMENT_BYTES, SourceFragment};
use crate::canonical::{canonical_sha256, sha256_parts};
use crate::model::{
    FormalRunRecord, FormalRunStatus, FormalRunSupersessionKind, FormalSourceSelection,
    FormalTaskKind, MAX_TEXT_BYTES, to_i64, to_u64, validate_hash, validate_identifier, validate_text,
};
use crate::organizer::{
    FormalMemoryInitialRevision, FormalMemoryOrganizerInput, FormalMemoryPathZone,
    FormalMemorySourceIdentityZone, FormalMemorySourceReceipt, FormalMemoryStatusState,
    FormalMemoryStatusZone, m01_boundary_at_unix_ms, organizer_advisory_lock_key,
    organizer_input_from_storage, validate_memory_id_or_alias,
};
use crate::store::{formal_memory_history_visible_sql, formal_memory_model_visible_sql};
use crate::{XingshiFormalError, XingshiFormalErrorKind};

const MAX_BATCH_RECEIPTS: usize = 100_000;
// A source reference identifies one frozen whole record. It is not one batch:
// a valid day/week can span many records across a bounded number of payloads.
const MAX_ALLOWED_SOURCE_REFS: usize = 100_000;
const MAX_BUSINESS_JOURNALS: usize = 10_000;
const MAX_JOURNAL_SOURCE_REFS: usize = 1_024;
const MAX_COMMIT_REFS: usize = 100_000;
/// Shared by the native planner and source owner. `source_run` is the current
/// completed head; a missing result is ignored only with its exact owner delete
/// receipt, never merely because the business row is absent. The small binding
/// in before_row_json survives body retention without retaining journal text.
pub const FORMAL_JOURNAL_SOURCE_DELETED_SQL: &str = "(
    source_run.status = 'completed'
    AND NOT EXISTS (
        SELECT 1 FROM yichen_xingshi.weekly_journals current_journal
        WHERE current_journal.workspace_id = source_run.workspace_id
          AND current_journal.origin_run_id = source_run.run_id
    )
    AND NOT EXISTS (
        SELECT 1 FROM yichen_xingshi.monthly_journals current_journal
        WHERE current_journal.workspace_id = source_run.workspace_id
          AND current_journal.origin_run_id = source_run.run_id
    )
    AND EXISTS (
        SELECT 1 FROM yichen_xingshi.business_mutation_receipts deletion
        WHERE deletion.workspace_id = source_run.workspace_id
          AND deletion.dataset = CASE source_run.task_kind
              WHEN 'weekly_journal' THEN 'weekly_journals'
              WHEN 'monthly_journal' THEN 'monthly_journals' END
          AND deletion.action = 'delete' AND deletion.disposition = 'deleted'
          AND deletion.before_revision > 0
          AND deletion.before_row_json ->> 'origin_run_id' = source_run.run_id
          AND deletion.before_row_json ->> 'journal_id' = deletion.record_id
          AND deletion.before_row_json -> 'revision' = to_jsonb(deletion.before_revision)
          AND deletion.result_json ->> 'mutation_id' = deletion.mutation_id
          AND deletion.result_json ->> 'record_id' = deletion.record_id
          AND deletion.result_json ->> 'dataset' = deletion.dataset
          AND deletion.result_json ->> 'action' = 'delete'
          AND deletion.result_json ->> 'disposition' = 'deleted'
          AND NOT EXISTS (
              SELECT 1 FROM yichen_xingshi.business_mutation_receipts later_mutation
              WHERE later_mutation.workspace_id = deletion.workspace_id
                AND later_mutation.dataset = deletion.dataset
                AND later_mutation.record_id = deletion.record_id
                AND later_mutation.result_revision > deletion.before_revision
          )
          AND NOT EXISTS (
              SELECT 1 FROM yichen_xingshi.row_restore_receipts restoration
              WHERE restoration.workspace_id = deletion.workspace_id
                AND restoration.table_name = deletion.dataset
                AND restoration.target_key_json ->> 'journal_id' = deletion.record_id
                AND restoration.result_disposition IN ('restored', 'row_error')
                AND restoration.restored_at_unix_ms >= deletion.created_at_unix_ms
          )
    )
)";

/// A planner can filter proved later deletions with the predicate above. The
/// freeze rechecks every selected head: unexplained loss is corruption; a
/// deletion since planning is a source conflict, not an empty successful read.
pub fn validate_current_journal_source(
    client: &mut impl GenericClient,
    workspace_id: &str,
    run_id: &str,
) -> Result<(), XingshiFormalError> {
    validate_identifier(workspace_id)?;
    validate_identifier(run_id)?;
    let row = client.query_opt(&format!(
        "SELECT source_run.status, source_run.task_kind,
                (SELECT count(*) FROM yichen_xingshi.weekly_journals journal
                 WHERE journal.workspace_id=$1 AND journal.origin_run_id=$2)
                + (SELECT count(*) FROM yichen_xingshi.monthly_journals journal
                   WHERE journal.workspace_id=$1 AND journal.origin_run_id=$2) AS journal_count,
                EXISTS(SELECT 1 FROM yichen_xingshi.weekly_journals journal
                       WHERE source_run.task_kind='weekly_journal' AND journal.workspace_id=$1
                         AND journal.origin_run_id=$2)
                OR EXISTS(SELECT 1 FROM yichen_xingshi.monthly_journals journal
                          WHERE source_run.task_kind='monthly_journal' AND journal.workspace_id=$1
                            AND journal.origin_run_id=$2)
                   AS expected_journal_present,
                {FORMAL_JOURNAL_SOURCE_DELETED_SQL} AS legally_deleted
         FROM yichen_xingshi.formal_runs source_run
         WHERE source_run.workspace_id=$1 AND source_run.run_id=$2"
    ), &[&workspace_id, &run_id]).map_err(storage)?.ok_or_else(not_found_error)?;
    if !matches!(row.get::<_, String>("task_kind").as_str(), "weekly_journal" | "monthly_journal") {
        return invalid();
    }
    let count: i64 = row.get("journal_count");
    let valid = match row.get::<_, String>("status").as_str() {
        "completed" => count == 1 && row.get::<_, bool>("expected_journal_present"),
        "completed_noop" => count == 0,
        _ => return invalid(),
    };
    if valid { return Ok(()); }
    if row.get::<_, bool>("legally_deleted") {
        return Err(XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::Conflict, "xingshi.formal.business_source_deleted_after_planning",
        ));
    }
    Err(XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::StorageIntegrity,
        "xingshi.formal.business_source_missing_without_delete",
    ))
}
const ORGANIZER_INPUT_MANIFEST_SELECTION_SQL: &str = concat!(
    "SELECT input.organizer_input_seq, input.canonical_memory_id,
            input.memory_revision, input.origin_kind, input.origin_m01_seq,
            input.organizer_input_sha256,
            input.organizer_input_json::text AS organizer_input_json,
            memory.final_standard_information_json::text AS final_standard_information_json
     FROM yichen_xingshi.formal_memory_organizer_inputs_logical AS input
     JOIN yichen_xingshi.formal_memory_identity_registry AS identity
      ON identity.workspace_id = input.workspace_id
      AND identity.canonical_memory_id = input.canonical_memory_id
     JOIN yichen_xingshi.formal_memory_records_logical AS memory
       ON memory.workspace_id = identity.workspace_id
      AND memory.experienced_at_unix_ms = identity.experienced_at_unix_ms
      AND memory.memory_id = identity.physical_memory_id
     WHERE input.workspace_id = $1
       AND input.organizer_input_seq <= $2
       AND identity.experienced_at_unix_ms >= $6
       AND identity.experienced_at_unix_ms < $7
       AND (cardinality($8::text[]) = 0 OR input.canonical_memory_id = ANY($8))
       AND ", formal_memory_history_visible_sql!(), "
       AND ($4 = 'weekly_journal' OR ",
    formal_memory_model_visible_sql!(
        "(input.organizer_input_json #>> '{zones,memory_type}')",
        "(input.organizer_input_json #> '{zones,body_parts}')",
        "(input.organizer_input_json #> '{zones,source_identity}')"
    ),
    ")
       AND (
           (input.origin_kind = 'initial' AND input.origin_m01_seq <= $3)
           OR input.origin_kind <> 'initial'
       )
       AND NOT EXISTS (
           SELECT 1
           FROM yichen_xingshi.formal_run_input_consumptions AS consumption
           WHERE consumption.workspace_id = $1
             AND consumption.period_kind = $4
             AND consumption.organizer_input_seq = input.organizer_input_seq
       )
     ORDER BY input.organizer_input_seq
     LIMIT $5"
);
const MAX_FORMAL_MEMORY_SOURCE_RECORDS: usize = 100_000;
pub const MAX_FORMAL_BATCH_STORED_BYTES: u32 = 48 * 1024;
pub const MAX_FORMAL_FRAGMENT_BYTES: u32 = MAX_SOURCE_FRAGMENT_BYTES as u32;
pub const P0_READING_VIEW_POLICY_ID: &str = "xingshi.p0.restricted_reading.v1";
pub const P0_TOOL_RATIO_TARGET_MICROS: u32 = 50_000;
pub const P0_TOOL_RATIO_HARD_LIMIT_MICROS: u32 = 100_000;

impl FormalSourceSelection {
    pub fn normalized(
        &self,
        task_kind: FormalTaskKind,
        timezone_name: &str,
        window_start: u64,
        window_end: u64,
    ) -> Result<Option<Self>, XingshiFormalError> {
        if self.source_ids.len() > MAX_ALLOWED_SOURCE_REFS {
            return invalid();
        }
        let timezone = timezone_name.parse::<Tz>().map_err(|_| invalid_error())?;
        let normalize = |text: &str| -> Result<String, XingshiFormalError> {
            let parsed = match chrono::DateTime::parse_from_rfc3339(text) {
                Ok(value) => value.with_timezone(&Utc),
                Err(_) => {
                    let local = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
                        .or_else(|_| NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f"))
                        .map_err(|_| invalid_error())?;
                    resolve_local_datetime(timezone, local)?.with_timezone(&Utc)
                }
            };
            if parsed.timestamp_millis() <= 0 {
                return invalid();
            }
            Ok(parsed.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        };
        let mut result = self.clone();
        result.start_at = self.start_at.as_deref().map(normalize).transpose()?;
        result.end_before = self.end_before.as_deref().map(normalize).transpose()?;
        for id in &result.source_ids {
            if matches!(
                task_kind,
                FormalTaskKind::WeeklyJournal
                    | FormalTaskKind::DailyEvent
                    | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
                    | FormalTaskKind::DailyRelationshipAndOrganization
            ) {
                crate::organizer::validate_canonical_memory_id(id)?;
            } else {
                validate_identifier(id)?;
            }
        }
        result.source_ids.sort();
        result.source_ids.dedup();
        result.effective_window(task_kind, window_start, window_end)?;
        Ok((result != Self::default()).then_some(result))
    }

    /// Bounds are evaluated from the persisted normalized selection, never the execution clock.
    pub fn effective_window(
        &self,
        task_kind: FormalTaskKind,
        window_start: u64,
        window_end: u64,
    ) -> Result<(u64, u64), XingshiFormalError> {
        let daily = matches!(
            task_kind,
            FormalTaskKind::DailyEvent
                | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
                | FormalTaskKind::DailyRelationshipAndOrganization
        );
        let parse = |text: &str| -> Result<u64, XingshiFormalError> {
            to_u64(
                chrono::DateTime::parse_from_rfc3339(text)
                    .map_err(|_| invalid_error())?
                    .timestamp_millis(),
            )
        };
        let start = self
            .start_at
            .as_deref()
            .map(parse)
            .transpose()?
            .unwrap_or(if daily { 0 } else { window_start });
        let end = self
            .end_before
            .as_deref()
            .map(parse)
            .transpose()?
            .unwrap_or(window_end);
        if end <= start || (!daily && (start < window_start || end > window_end)) {
            return invalid();
        }
        Ok((start, end))
    }

    pub fn matches_journal_source(
        &self,
        source_task_kind: FormalTaskKind,
        source_period_key: &str,
        timezone_name: &str,
    ) -> Result<bool, XingshiFormalError> {
        if !matches!(
            source_task_kind,
            FormalTaskKind::WeeklyJournal | FormalTaskKind::MonthlyJournal
        ) {
            return invalid();
        }
        let (_, journal_id, _, last_date) =
            expected_target_journal(source_task_kind, source_period_key)?;
        let next_date = NaiveDate::parse_from_str(&last_date, "%Y-%m-%d")
            .map_err(|_| invalid_error())?
            .succ_opt()
            .ok_or_else(invalid_error)?;
        let timezone = timezone_name.parse::<Tz>().map_err(|_| invalid_error())?;
        let covered_end = to_u64(
            resolve_local_datetime(
                timezone,
                next_date.and_hms_opt(0, 0, 0).ok_or_else(invalid_error)?,
            )?
            .timestamp_millis(),
        )? - 1;
        let bound = |value: &str| -> Result<u64, XingshiFormalError> {
            to_u64(
                chrono::DateTime::parse_from_rfc3339(value)
                    .map_err(|_| invalid_error())?
                    .timestamp_millis(),
            )
        };
        Ok(self
            .start_at
            .as_deref()
            .map(bound)
            .transpose()?
            .is_none_or(|start| covered_end >= start)
            && self
                .end_before
                .as_deref()
                .map(bound)
                .transpose()?
                .is_none_or(|end| covered_end < end)
            && (self.source_ids.is_empty() || self.source_ids.contains(&journal_id)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalPrepareHostBundle {
    pub bundle_id: String,
    pub bundle_sha256: String,
    pub frozen_bundle: HostBusinessBundleReceipt,
}

/// Current formal-memory record returned by direct runtime reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemorySourceRecord {
    pub canonical_memory_id: String,
    pub experienced_at_unix_ms: u64,
    pub source_path_ref: String,
    pub memory_kind: String,
    pub content: String,
    pub context: Value,
    pub source_refs: Vec<String>,
    pub importance: u8,
    pub is_core: bool,
    pub source_thread_id: Option<String>,
    pub source_run_id: Option<String>,
    pub source_event_id: Option<String>,
    pub origin_m01_seq: u64,
    pub origin_m01_information_id: String,
    pub origin_m01_final_hash: String,
    pub origin_m01_journal_content_hash: String,
    pub final_standard_information: Value,
    pub revision: u64,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub source_receipt: FormalMemorySourceReceipt,
    pub initial_revision: FormalMemoryInitialRevision,
    pub organizer_input: FormalMemoryOrganizerInput,
    pub zone_schema_version: u32,
    pub path: FormalMemoryPathZone,
    pub memory_type: String,
    pub source_identity: FormalMemorySourceIdentityZone,
    pub body_parts: Vec<Value>,
    pub relations: Vec<Value>,
    pub memory_status: FormalMemoryStatusZone,
}

pub(crate) fn current_formal_memory_source_record_from_row(
    row: &Row,
) -> Result<FormalMemorySourceRecord, XingshiFormalError> {
    let canonical_memory_id = row.get::<_, String>("canonical_memory_id");
    let source_refs = serde_json::from_value(row.get::<_, Value>("source_refs_json"))
        .map_err(|_| integrity_error())?;
    let source_receipt = serde_json::from_value(row.get::<_, Value>("receipt_json"))
        .map_err(|_| integrity_error())?;
    let initial_revision = serde_json::from_value(row.get::<_, Value>("revision_json"))
        .map_err(|_| integrity_error())?;
    let organizer_input = organizer_input_from_storage(
        row.get::<_, Value>("organizer_input_json"),
        row.get::<_, Value>("final_standard_information_json"),
    )?;
    let path =
        serde_json::from_value(row.get::<_, Value>("path_json")).map_err(|_| integrity_error())?;
    let source_identity = serde_json::from_value(row.get::<_, Value>("source_identity_json"))
        .map_err(|_| integrity_error())?;
    let body_parts = serde_json::from_value(row.get::<_, Value>("body_parts_json"))
        .map_err(|_| integrity_error())?;
    let relations = serde_json::from_value(row.get::<_, Value>("relations_json"))
        .map_err(|_| integrity_error())?;
    Ok(FormalMemorySourceRecord {
        canonical_memory_id,
        experienced_at_unix_ms: to_u64(row.get("experienced_at_unix_ms"))?,
        source_path_ref: row.get("memory_channel_scope_id"),
        memory_kind: row.get("memory_kind"),
        content: row.get("content"),
        context: row.get("context_json"),
        source_refs,
        importance: u8::try_from(row.get::<_, i16>("importance")).map_err(|_| integrity_error())?,
        is_core: row.get("is_core"),
        source_thread_id: row.get("source_thread_id"),
        source_run_id: row.get("source_run_id"),
        source_event_id: row.get("source_event_id"),
        origin_m01_seq: to_u64(row.get("origin_m01_seq"))?,
        origin_m01_information_id: row.get("origin_m01_information_id"),
        origin_m01_final_hash: row.get("origin_m01_final_hash"),
        origin_m01_journal_content_hash: row.get("origin_m01_journal_content_hash"),
        final_standard_information: row.get("final_standard_information_json"),
        revision: to_u64(row.get("revision"))?,
        created_at_unix_ms: to_u64(row.get("created_at_unix_ms"))?,
        updated_at_unix_ms: to_u64(row.get("updated_at_unix_ms"))?,
        source_receipt,
        initial_revision,
        organizer_input,
        zone_schema_version: u32::try_from(row.get::<_, i32>("zone_schema_version"))
            .map_err(|_| integrity_error())?,
        path,
        memory_type: row.get("memory_type"),
        source_identity,
        body_parts,
        relations,
        memory_status: FormalMemoryStatusZone {
            state: FormalMemoryStatusState::parse(row.get("memory_status"))?,
            objective_report: row.get("status_report_json"),
        },
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryBundleReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_selection: Option<FormalSourceSelection>,
    pub schema_version: u32,
    pub bundle_id: String,
    pub run_id: String,
    pub workspace_id: String,
    pub task_kind: FormalTaskKind,
    pub period_key: String,
    pub timezone_name: String,
    pub window_start_unix_ms: u64,
    pub window_end_exclusive_unix_ms: u64,
    pub source_fingerprint_sha256: String,
    pub target_journal_binding: XingshiTargetJournalBinding,
    pub organizer_input_manifest: FormalOrganizerInputManifest,
    pub bundle_sha256: String,
}

#[derive(Clone, Debug)]
pub struct AcceptedFormalMemoryBundleReceipt {
    receipt: FormalMemoryBundleReceipt,
}

impl AcceptedFormalMemoryBundleReceipt {
    #[must_use]
    pub fn receipt(&self) -> &FormalMemoryBundleReceipt {
        &self.receipt
    }

    #[must_use]
    pub fn into_receipt(self) -> FormalMemoryBundleReceipt {
        self.receipt
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalOrganizerInputManifestMember {
    pub organizer_input_seq: u64,
    pub canonical_memory_id: String,
    pub memory_revision: u64,
    pub origin_kind: String,
    pub origin_m01_seq: Option<u64>,
    pub organizer_input_sha256: String,
    pub organizer_input: FormalMemoryOrganizerInput,
    pub member_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalOrganizerInputManifest {
    pub m01_cutoff_seq: u64,
    pub organizer_input_cutoff_seq: u64,
    pub selection_rule_version: u32,
    pub members: Vec<FormalOrganizerInputManifestMember>,
    pub manifest_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalPrepareMemoryBundle {
    pub bundle_id: String,
    pub bundle_sha256: String,
    pub frozen_bundle: FormalMemoryBundleReceipt,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalPrepareRequest {
    pub schema_version: u32,
    pub run_id: String,
    pub workspace_id: String,
    pub task_kind: FormalTaskKind,
    pub period_key: String,
    pub generation: Option<u64>,
    pub supersedes_run_id: Option<String>,
    pub supersession_kind: Option<FormalRunSupersessionKind>,
    pub source_fingerprint_sha256: Option<String>,
    pub timezone_name: String,
    pub window_start_unix_ms: u64,
    pub window_end_exclusive_unix_ms: u64,
    pub graph_id: String,
    pub graph_hash: String,
    pub binding_version: u32,
    pub prompt_bundle_hash: String,
    pub output_contract_version: u32,
    pub route: Value,
    pub target_journal_binding: XingshiTargetJournalBinding,
    pub host_business_bundle: Option<FormalPrepareHostBundle>,
    pub formal_memory_source_bundle: Option<FormalPrepareMemoryBundle>,
}

#[derive(Clone, Debug)]
pub struct AcceptedFormalPrepareRequest {
    request: FormalPrepareRequest,
}

impl AcceptedFormalPrepareRequest {
    #[must_use]
    pub fn request(&self) -> &FormalPrepareRequest {
        &self.request
    }
}

impl FormalPrepareRequest {
    pub fn for_accepted_host_business_bundle(
        run: &FormalRunRecord,
        bundle: &AcceptedHostBusinessBundleReceipt,
    ) -> Result<AcceptedFormalPrepareRequest, XingshiFormalError> {
        Ok(AcceptedFormalPrepareRequest {
            request: Self::host_business_source_request(run, bundle.receipt(), true, false)?,
        })
    }

    pub fn for_host_business_bundle(
        run: &FormalRunRecord,
        bundle: &HostBusinessBundleReceipt,
    ) -> Result<Self, XingshiFormalError> {
        Self::host_business_source_request(run, bundle, true, true)
    }

    pub fn for_persisted_host_business_bundle(
        run: &FormalRunRecord,
        bundle: &HostBusinessBundleReceipt,
    ) -> Result<Self, XingshiFormalError> {
        Self::host_business_source_request(run, bundle, false, true)
    }

    fn host_business_source_request(
        run: &FormalRunRecord,
        bundle: &HostBusinessBundleReceipt,
        require_unbound: bool,
        validate_bundle: bool,
    ) -> Result<Self, XingshiFormalError> {
        if validate_bundle {
            validate_host_business_bundle(bundle)?;
        }
        validate_host_source_selection(run.source_selection.as_ref(), &run.timezone_name, bundle)?;
        validate_host_bundle_yearly_run_window(bundle, run)?;
        let memory_source_matches_run =
            bundle
                .formal_memory_source_bundle
                .as_deref()
                .is_none_or(|memory| {
                    memory.timezone_name == run.timezone_name
                        && memory.window_start_unix_ms == run.window_start_unix_ms
                        && memory.window_end_exclusive_unix_ms == run.window_end_exclusive_unix_ms
                });
        if !matches!(
            run.task_kind,
            FormalTaskKind::MonthlyJournal | FormalTaskKind::YearlyJournal
        ) || run.run_id != bundle.run_id
            || run.workspace_id != bundle.workspace_id
            || run.period_key != bundle.period_key
            || run.task_kind != bundle.task_kind
            || !memory_source_matches_run
            || matches!(
                run.status,
                FormalRunStatus::Completed
                    | FormalRunStatus::CompletedNoop
                    | FormalRunStatus::Cancelled
            )
            || (require_unbound && run.source_manifest_sha256.is_some())
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let route = frozen_model_route(&run.route)?;
        Ok(Self {
            schema_version: 1,
            run_id: run.run_id.clone(),
            workspace_id: run.workspace_id.clone(),
            task_kind: run.task_kind,
            period_key: run.period_key.clone(),
            generation: Some(run.generation),
            supersedes_run_id: run.supersedes_run_id.clone(),
            supersession_kind: run.supersession_kind,
            source_fingerprint_sha256: Some(bundle.source_fingerprint_sha256.clone()),
            timezone_name: run.timezone_name.clone(),
            window_start_unix_ms: run.window_start_unix_ms,
            window_end_exclusive_unix_ms: run.window_end_exclusive_unix_ms,
            graph_id: run.graph_id.clone(),
            graph_hash: run.graph_hash.clone(),
            binding_version: run.binding_version,
            prompt_bundle_hash: run.prompt_bundle_hash.clone(),
            output_contract_version: run.output_contract_version,
            route,
            target_journal_binding: bundle.target_journal_binding.clone(),
            host_business_bundle: Some(FormalPrepareHostBundle {
                bundle_id: bundle.bundle_id.clone(),
                bundle_sha256: bundle.bundle_sha256.clone(),
                frozen_bundle: bundle.clone(),
            }),
            formal_memory_source_bundle: None,
        })
    }

    pub fn for_formal_memory_source_bundle(
        run: &FormalRunRecord,
        bundle: &FormalMemoryBundleReceipt,
    ) -> Result<Self, XingshiFormalError> {
        Self::formal_memory_source_request(run, bundle, true, true, true)
    }

    pub fn for_accepted_formal_memory_source_bundle(
        run: &FormalRunRecord,
        bundle: &AcceptedFormalMemoryBundleReceipt,
    ) -> Result<AcceptedFormalPrepareRequest, XingshiFormalError> {
        Ok(AcceptedFormalPrepareRequest {
            request: Self::formal_memory_source_request(run, bundle.receipt(), true, false, true)?,
        })
    }

    pub fn for_persisted_formal_memory_source_bundle(
        run: &FormalRunRecord,
        bundle: &FormalMemoryBundleReceipt,
    ) -> Result<Self, XingshiFormalError> {
        Self::formal_memory_source_request(run, bundle, false, true, true)
    }

    fn formal_memory_source_request(
        run: &FormalRunRecord,
        bundle: &FormalMemoryBundleReceipt,
        require_unbound: bool,
        validate_bundle: bool,
        require_active: bool,
    ) -> Result<Self, XingshiFormalError> {
        if validate_bundle {
            validate_formal_memory_bundle(bundle)?;
        }
        if run.source_selection != bundle.source_selection {
            return invalid();
        }
        if !matches!(
            run.task_kind,
            FormalTaskKind::WeeklyJournal
                | FormalTaskKind::DailyEvent
                | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
                | FormalTaskKind::DailyRelationshipAndOrganization
        ) || run.run_id != bundle.run_id
            || run.workspace_id != bundle.workspace_id
            || run.task_kind != bundle.task_kind
            || run.period_key != bundle.period_key
            || (require_active
                && matches!(
                    run.status,
                    FormalRunStatus::Completed
                        | FormalRunStatus::CompletedNoop
                        | FormalRunStatus::Cancelled
                ))
            || (require_unbound && run.source_manifest_sha256.is_some())
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let route = frozen_model_route(&run.route)?;
        Ok(Self {
            schema_version: 1,
            run_id: run.run_id.clone(),
            workspace_id: run.workspace_id.clone(),
            task_kind: run.task_kind,
            period_key: run.period_key.clone(),
            generation: Some(run.generation),
            supersedes_run_id: run.supersedes_run_id.clone(),
            supersession_kind: run.supersession_kind,
            source_fingerprint_sha256: Some(bundle.source_fingerprint_sha256.clone()),
            timezone_name: run.timezone_name.clone(),
            window_start_unix_ms: run.window_start_unix_ms,
            window_end_exclusive_unix_ms: run.window_end_exclusive_unix_ms,
            graph_id: run.graph_id.clone(),
            graph_hash: run.graph_hash.clone(),
            binding_version: run.binding_version,
            prompt_bundle_hash: run.prompt_bundle_hash.clone(),
            output_contract_version: run.output_contract_version,
            route,
            target_journal_binding: bundle.target_journal_binding.clone(),
            host_business_bundle: None,
            formal_memory_source_bundle: Some(FormalPrepareMemoryBundle {
                bundle_id: bundle.bundle_id.clone(),
                bundle_sha256: bundle.bundle_sha256.clone(),
                frozen_bundle: bundle.clone(),
            }),
        })
    }
}

fn frozen_model_route(route: &Value) -> Result<Value, XingshiFormalError> {
    let object = route.as_object().ok_or_else(invalid_error)?;
    if object
        .get("kind")
        .is_some_and(|value| value.as_str() != Some("model"))
    {
        return invalid();
    }
    let channel_id = object
        .get("channel_id")
        .and_then(Value::as_str)
        .ok_or_else(invalid_error)?;
    let model_id = object
        .get("model_id")
        .and_then(Value::as_str)
        .ok_or_else(invalid_error)?;
    let generation = object
        .get("generation")
        .and_then(Value::as_u64)
        .filter(|value| *value > 0)
        .ok_or_else(invalid_error)?;
    validate_identifier(channel_id)?;
    validate_identifier(model_id)?;
    Ok(json!({
        "channel_id": channel_id,
        "model_id": model_id,
        "generation": generation,
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingViewTier {
    P0,
    P1,
    P2,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidecarManifestBatchReceipt {
    pub ordinal: u32,
    pub batch_ref: String,
    pub batch_sha256: String,
    pub stored_bytes: u32,
    pub record_count: u32,
    pub char_count: u32,
    pub tier: ReadingViewTier,
    pub fragments: Vec<SourceFragment>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestrictedReadingViewReceipt {
    pub schema_version: u32,
    pub projection_policy_id: String,
    pub input_ref: String,
    pub input_sha256: String,
    pub projection_ref: String,
    pub projection_sha256: String,
    pub fragment_max_bytes: u32,
    pub batches: Vec<SidecarManifestBatchReceipt>,
    pub allowed_source_refs: Vec<String>,
    pub total_chars: u64,
    pub non_tool_chars: u64,
    pub tool_chars: u64,
    pub tool_activity_present: bool,
    pub tool_chain_count: u64,
    pub suppressed_chain_count: u64,
    pub tool_record_count: u64,
    pub suppressed_tool_record_count: u64,
    pub tool_ratio_micros: u32,
    pub target_ratio_micros: u32,
    pub hard_limit_ratio_micros: u32,
    pub receipt_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidecarManifestReceipt {
    pub schema_version: u32,
    pub run_id: String,
    pub period_key: String,
    pub source_fingerprint_sha256: String,
    pub target_journal_binding: XingshiTargetJournalBinding,
    pub manifest_ref: String,
    pub manifest_sha256: String,
    pub reading_view: RestrictedReadingViewReceipt,
    pub receipt_sha256: String,
}

#[derive(Clone, Debug)]
pub struct ValidatedSidecarManifestReceipt {
    receipt: SidecarManifestReceipt,
}

impl ValidatedSidecarManifestReceipt {
    #[must_use]
    pub fn receipt(&self) -> &SidecarManifestReceipt {
        &self.receipt
    }

    #[must_use]
    pub fn into_receipt(self) -> SidecarManifestReceipt {
        self.receipt
    }
}

pub fn validate_sidecar_manifest_receipt(
    request: &FormalPrepareRequest,
    receipt: SidecarManifestReceipt,
) -> Result<ValidatedSidecarManifestReceipt, XingshiFormalError> {
    validate_sidecar_manifest_receipt_inner(request, receipt, true)
}

pub fn validate_sidecar_manifest_receipt_for_accepted_request(
    request: &AcceptedFormalPrepareRequest,
    receipt: SidecarManifestReceipt,
) -> Result<ValidatedSidecarManifestReceipt, XingshiFormalError> {
    validate_sidecar_manifest_receipt_inner(request.request(), receipt, false)
}

fn validate_sidecar_manifest_receipt_inner(
    request: &FormalPrepareRequest,
    receipt: SidecarManifestReceipt,
    validate_request_sources: bool,
) -> Result<ValidatedSidecarManifestReceipt, XingshiFormalError> {
    validate_prepare_request(request, validate_request_sources)?;
    validate_identifier(&receipt.run_id)?;
    validate_identifier(&receipt.period_key)?;
    validate_hash(&receipt.source_fingerprint_sha256)?;
    validate_identifier(&receipt.manifest_ref)?;
    validate_hash(&receipt.manifest_sha256)?;
    validate_hash(&receipt.receipt_sha256)?;
    if !matches!(
        request.task_kind,
        FormalTaskKind::WeeklyJournal
            | FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
    ) || receipt.schema_version != 1
        || receipt.run_id != request.run_id
        || receipt.period_key != request.period_key
        || request.source_fingerprint_sha256.as_deref()
            != Some(receipt.source_fingerprint_sha256.as_str())
        || receipt.target_journal_binding != request.target_journal_binding
        || request.host_business_bundle.is_some()
        || request.formal_memory_source_bundle.is_none()
    {
        return invalid();
    }
    validate_restricted_reading_view(
        &receipt.reading_view,
        &receipt.manifest_ref,
        &receipt.manifest_sha256,
    )?;
    if sidecar_manifest_receipt_sha256(&receipt)? != receipt.receipt_sha256 {
        return invalid();
    }
    Ok(ValidatedSidecarManifestReceipt { receipt })
}

pub fn validate_restricted_reading_view(
    receipt: &RestrictedReadingViewReceipt,
    expected_input_ref: &str,
    expected_input_sha256: &str,
) -> Result<(), XingshiFormalError> {
    validate_identifier(&receipt.projection_policy_id)?;
    validate_identifier(&receipt.input_ref)?;
    validate_hash(&receipt.input_sha256)?;
    validate_identifier(&receipt.projection_ref)?;
    validate_hash(&receipt.projection_sha256)?;
    validate_hash(&receipt.receipt_sha256)?;
    if receipt.schema_version != 2
        || receipt.projection_policy_id != P0_READING_VIEW_POLICY_ID
        || receipt.input_ref != expected_input_ref
        || receipt.input_sha256 != expected_input_sha256
        || receipt.fragment_max_bytes != MAX_FORMAL_FRAGMENT_BYTES
        || receipt.batches.len() > MAX_BATCH_RECEIPTS
        || receipt.allowed_source_refs.len() > MAX_ALLOWED_SOURCE_REFS
        || receipt
            .non_tool_chars
            .checked_add(receipt.tool_chars)
            .ok_or_else(invalid_error)?
            != receipt.total_chars
        || receipt.target_ratio_micros != P0_TOOL_RATIO_TARGET_MICROS
        || receipt.hard_limit_ratio_micros != P0_TOOL_RATIO_HARD_LIMIT_MICROS
        || receipt.tool_chars > receipt.total_chars
        || receipt.tool_ratio_micros > receipt.hard_limit_ratio_micros
        || receipt.suppressed_chain_count > receipt.tool_chain_count
        || receipt.suppressed_tool_record_count > receipt.tool_record_count
        || receipt.tool_activity_present
            != (receipt.tool_chars > 0
                || receipt.tool_chain_count > 0
                || receipt.tool_record_count > 0)
    {
        return invalid();
    }
    let mut allowed_source_refs = BTreeSet::new();
    for source_ref in &receipt.allowed_source_refs {
        validate_memory_id_or_alias(source_ref)?;
        if !allowed_source_refs.insert(source_ref.as_str()) {
            return invalid();
        }
    }
    if !receipt
        .allowed_source_refs
        .windows(2)
        .all(|pair| pair[0] < pair[1])
    {
        return invalid();
    }
    let computed_ratio = if receipt.total_chars == 0 {
        0
    } else {
        let scaled = receipt
            .tool_chars
            .checked_mul(1_000_000)
            .ok_or_else(invalid_error)?;
        let scaled = scaled
            .checked_div(receipt.total_chars)
            .ok_or_else(invalid_error)?;
        u32::try_from(scaled).map_err(|_| invalid_error())?
    };
    if computed_ratio != receipt.tool_ratio_micros {
        return invalid();
    }
    let mut refs = BTreeSet::new();
    let mut hashes = BTreeSet::new();
    let mut fragments_by_record = std::collections::BTreeMap::<String, Vec<&SourceFragment>>::new();
    for (index, batch) in receipt.batches.iter().enumerate() {
        validate_identifier(&batch.batch_ref)?;
        validate_hash(&batch.batch_sha256)?;
        let expected_ordinal = u32::try_from(index + 1).map_err(|_| invalid_error())?;
        if batch.ordinal != expected_ordinal
            || batch.tier != ReadingViewTier::P0
            || batch.stored_bytes == 0
            || batch.stored_bytes > MAX_FORMAL_BATCH_STORED_BYTES
            || batch.record_count == 0
            || batch.char_count == 0
            || batch.fragments.is_empty()
            || !refs.insert(batch.batch_ref.as_str())
            || !hashes.insert(batch.batch_sha256.as_str())
        {
            return invalid();
        }
        let mut record_ids = BTreeSet::new();
        let fragment_chars = batch
            .fragments
            .iter()
            .try_fold(0_usize, |total, fragment| {
                validate_source_fragment(fragment)?;
                record_ids.insert(fragment.record_id.as_str());
                fragments_by_record
                    .entry(fragment.record_id.clone())
                    .or_default()
                    .push(fragment);
                total
                    .checked_add(
                        fragment
                            .char_end_exclusive
                            .checked_sub(fragment.char_start)
                            .ok_or_else(invalid_error)?,
                    )
                    .ok_or_else(invalid_error)
            })?;
        let fragment_utf8_bytes = batch
            .fragments
            .iter()
            .try_fold(0_usize, |total, fragment| {
                total
                    .checked_add(fragment.utf8_bytes as usize)
                    .ok_or_else(invalid_error)
            })?;
        let separators = batch.fragments.len().saturating_sub(1);
        if u32::try_from(record_ids.len()).map_err(|_| invalid_error())? != batch.record_count
            || fragment_chars
                .checked_add(separators)
                .ok_or_else(invalid_error)?
                != batch.char_count as usize
            || fragment_utf8_bytes
                .checked_add(separators)
                .ok_or_else(invalid_error)?
                > batch.stored_bytes as usize
        {
            return invalid();
        }
    }
    for fragments in fragments_by_record.values_mut() {
        fragments.sort_by_key(|fragment| fragment.fragment_index);
        let expected_count = u32::try_from(fragments.len()).map_err(|_| invalid_error())?;
        let mut expected_start = 0_usize;
        for (index, fragment) in fragments.iter().enumerate() {
            if fragment.fragment_count != expected_count
                || fragment.fragment_index
                    != u32::try_from(index + 1).map_err(|_| invalid_error())?
                || fragment.char_start != expected_start
            {
                return invalid();
            }
            expected_start = fragment.char_end_exclusive;
        }
    }
    if restricted_reading_view_receipt_sha256(receipt)? != receipt.receipt_sha256 {
        return invalid();
    }
    Ok(())
}

fn validate_source_fragment(fragment: &SourceFragment) -> Result<(), XingshiFormalError> {
    validate_memory_id_or_alias(&fragment.record_id)?;
    if fragment.fragment_index == 0
        || fragment.fragment_count == 0
        || fragment.fragment_index > fragment.fragment_count
        || fragment.char_end_exclusive <= fragment.char_start
        || fragment.utf8_bytes == 0
        || fragment.utf8_bytes > MAX_FORMAL_FRAGMENT_BYTES
        || fragment
            .char_end_exclusive
            .saturating_sub(fragment.char_start)
            > fragment.utf8_bytes as usize
    {
        return invalid();
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "receipt_kind", content = "receipt", rename_all = "snake_case")]
pub enum FormalPrepareResponse {
    SidecarManifest(Box<SidecarManifestReceipt>),
    HostBusinessProjection(Box<RestrictedReadingViewReceipt>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostBusinessJournalKind {
    Weekly,
    Monthly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostBusinessJournalSnapshot {
    pub kind: HostBusinessJournalKind,
    pub journal_id: String,
    pub title: String,
    pub content: String,
    pub period_start: String,
    pub period_end: String,
    pub last_month_plan_review: Option<String>,
    pub new_month_plan: Option<String>,
    pub source_refs: Vec<String>,
    pub origin_run_id: String,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiTargetJournalSnapshot {
    pub journal_id: String,
    pub title: String,
    pub content: String,
    pub period_start: String,
    pub period_end: String,
    pub last_month_plan_review: Option<String>,
    pub new_month_plan: Option<String>,
    pub source_refs: Vec<String>,
    pub origin_run_id: String,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiTargetJournalBinding {
    pub journal_id: String,
    pub expected_revision: Option<u64>,
    pub snapshot_sha256: String,
    pub snapshot: Option<XingshiTargetJournalSnapshot>,
    pub absence_proof_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostCommitReceiptRef {
    pub commit_id: String,
    pub run_id: String,
    pub step_id: String,
    pub output_sha256: String,
    pub commit_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostRunReceiptRef {
    pub receipt_id: String,
    pub run_id: String,
    pub task_kind: FormalTaskKind,
    pub period_key: String,
    pub status: FormalRunStatus,
    pub result_sha256: String,
    pub completed_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostBusinessBundleFreezeRequest {
    pub run_id: String,
    pub source_period_keys: Vec<String>,
    #[serde(default)]
    pub source_weekly_period_keys: Vec<String>,
    #[serde(default)]
    pub source_monthly_period_keys: Vec<String>,
    pub coverage_sha256: String,
    pub trigger_run_id: Option<String>,
    pub prior_month_period_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formal_memory_source_bundle: Option<FormalMemoryBundleReceipt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostBusinessBundleReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_selection: Option<FormalSourceSelection>,
    pub schema_version: u32,
    pub bundle_id: String,
    pub run_id: String,
    pub workspace_id: String,
    pub task_kind: FormalTaskKind,
    pub period_key: String,
    pub source_fingerprint_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formal_memory_source_fingerprint_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formal_memory_source_bundle: Option<Box<FormalMemoryBundleReceipt>>,
    pub source_period_keys: Vec<String>,
    #[serde(default)]
    pub source_weekly_period_keys: Vec<String>,
    #[serde(default)]
    pub source_monthly_period_keys: Vec<String>,
    pub coverage_sha256: String,
    pub trigger_run_id: Option<String>,
    pub prior_month_period_key: Option<String>,
    pub prior_month_journal: Option<HostBusinessJournalSnapshot>,
    pub target_journal_binding: XingshiTargetJournalBinding,
    pub journals: Vec<HostBusinessJournalSnapshot>,
    pub commit_receipts: Vec<HostCommitReceiptRef>,
    pub run_receipts: Vec<HostRunReceiptRef>,
    pub bundle_sha256: String,
}

#[derive(Clone, Debug)]
pub struct AcceptedHostBusinessBundleReceipt {
    receipt: HostBusinessBundleReceipt,
}

impl AcceptedHostBusinessBundleReceipt {
    #[must_use]
    pub fn receipt(&self) -> &HostBusinessBundleReceipt {
        &self.receipt
    }

    #[must_use]
    pub fn into_receipt(self) -> HostBusinessBundleReceipt {
        self.receipt
    }
}

pub struct PostgresHostBusinessBundleService {
    client: Mutex<Client>,
}

impl PostgresHostBusinessBundleService {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn freeze_target_journal_binding(
        &self,
        run_id: &str,
    ) -> Result<XingshiTargetJournalBinding, XingshiFormalError> {
        validate_identifier(run_id)?;
        let mut client = self.client()?;
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .map_err(storage)?;
        let run = transaction
            .query_opt(
                "SELECT workspace_id, task_kind, period_key, status,
                        source_manifest_sha256
                 FROM yichen_xingshi.formal_runs
                 WHERE run_id = $1 FOR UPDATE",
                &[&run_id],
            )
            .map_err(storage)?
            .ok_or_else(not_found_error)?;
        let status = FormalRunStatus::parse(run.get("status"))?;
        if matches!(
            status,
            FormalRunStatus::Completed
                | FormalRunStatus::CompletedNoop
                | FormalRunStatus::Cancelled
        ) || run
            .get::<_, Option<String>>("source_manifest_sha256")
            .is_some()
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let workspace_id: String = run.get("workspace_id");
        let task_kind = FormalTaskKind::parse(run.get("task_kind"))?;
        let period_key: String = run.get("period_key");
        if task_kind == FormalTaskKind::MonthlyBackup {
            return invalid();
        }
        let binding = freeze_target_journal_binding_in_transaction(
            &mut transaction,
            &workspace_id,
            task_kind,
            &period_key,
        )?;
        transaction.commit().map_err(storage)?;
        Ok(binding)
    }

    pub fn freeze_target_journal_binding_for_period(
        &self,
        workspace_id: &str,
        task_kind: FormalTaskKind,
        period_key: &str,
    ) -> Result<XingshiTargetJournalBinding, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        validate_identifier(period_key)?;
        if task_kind == FormalTaskKind::MonthlyBackup {
            return invalid();
        }
        let mut client = self.client()?;
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .map_err(storage)?;
        let binding = freeze_target_journal_binding_in_transaction(
            &mut transaction,
            workspace_id,
            task_kind,
            period_key,
        )?;
        transaction.commit().map_err(storage)?;
        Ok(binding)
    }

    pub fn freeze(
        &self,
        request: HostBusinessBundleFreezeRequest,
    ) -> Result<HostBusinessBundleReceipt, XingshiFormalError> {
        self.freeze_inner(request, true)
    }

    pub fn freeze_with_accepted_memory_bundle(
        &self,
        request: HostBusinessBundleFreezeRequest,
        memory_bundle: &AcceptedFormalMemoryBundleReceipt,
    ) -> Result<AcceptedHostBusinessBundleReceipt, XingshiFormalError> {
        if request.formal_memory_source_bundle.as_ref() != Some(memory_bundle.receipt()) {
            return invalid();
        }
        self.freeze_inner(request, false)
            .map(|receipt| AcceptedHostBusinessBundleReceipt { receipt })
    }

    fn freeze_inner(
        &self,
        request: HostBusinessBundleFreezeRequest,
        validate_memory_bundle: bool,
    ) -> Result<HostBusinessBundleReceipt, XingshiFormalError> {
        validate_identifier(&request.run_id)?;
        validate_period_keys(&request.source_period_keys)?;
        validate_period_keys(&request.source_weekly_period_keys)?;
        validate_period_keys(&request.source_monthly_period_keys)?;
        validate_hash(&request.coverage_sha256)?;
        if let Some(trigger_run_id) = &request.trigger_run_id {
            validate_identifier(trigger_run_id)?;
        }
        if let Some(prior_month_period_key) = &request.prior_month_period_key {
            validate_identifier(prior_month_period_key)?;
        }
        if validate_memory_bundle && let Some(memory_bundle) = &request.formal_memory_source_bundle
        {
            validate_formal_memory_bundle(memory_bundle)?;
        }
        let mut client = self.client()?;
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .map_err(storage)?;
        let run = transaction
            .query_opt(
                "SELECT workspace_id, task_kind, period_key, status, timezone_name, trigger_kind, source_selection_json,
                        window_start_unix_ms, window_end_exclusive_unix_ms
                 FROM yichen_xingshi.formal_runs WHERE run_id = $1 FOR UPDATE",
                &[&request.run_id],
            )
            .map_err(storage)?
            .ok_or_else(not_found_error)?;
        let workspace_id: String = run.get("workspace_id");
        let task_kind = FormalTaskKind::parse(run.get("task_kind"))?;
        let period_key: String = run.get("period_key");
        let status = FormalRunStatus::parse(run.get("status"))?;
        let window_start: i64 = run.get("window_start_unix_ms");
        let window_end: i64 = run.get("window_end_exclusive_unix_ms");
        let source_selection: Option<FormalSourceSelection> = run
            .get::<_, Option<Value>>("source_selection_json")
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| integrity_error())?;
        if let Some(memory_bundle) = &request.formal_memory_source_bundle {
            if memory_bundle.run_id != request.run_id
                || memory_bundle.workspace_id != workspace_id
                || memory_bundle.task_kind != task_kind
                || memory_bundle.period_key != period_key
                || memory_bundle.window_start_unix_ms != to_u64(window_start)?
                || memory_bundle.window_end_exclusive_unix_ms != to_u64(window_end)?
            {
                return invalid();
            }
        }
        if let Some(selection) = &source_selection {
            let (source_kind, keys) = if task_kind == FormalTaskKind::MonthlyJournal {
                (FormalTaskKind::WeeklyJournal, &request.source_period_keys)
            } else {
                (
                    FormalTaskKind::MonthlyJournal,
                    &request.source_monthly_period_keys,
                )
            };
            for key in keys {
                if !selection.matches_journal_source(source_kind, key, run.get("timezone_name"))? {
                    return invalid();
                }
            }
        }
        if matches!(
            status,
            FormalRunStatus::Completed
                | FormalRunStatus::CompletedNoop
                | FormalRunStatus::Cancelled
        ) || !matches!(
            task_kind,
            FormalTaskKind::MonthlyJournal | FormalTaskKind::YearlyJournal
        ) {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let yearly_basis = if task_kind == FormalTaskKind::YearlyJournal {
            Some(yearly_journal_period_basis(
                &period_key,
                run.get("timezone_name"),
                to_u64(window_start)?,
                to_u64(window_end)?,
            )?)
        } else {
            None
        };
        let bundle_schema_version = if yearly_basis == Some(YearlyJournalPeriodBasis::TargetYear) {
            if request.formal_memory_source_bundle.as_ref().is_none_or(|bundle| bundle.schema_version != 4) {
                return invalid();
            }
            3
        } else if request.formal_memory_source_bundle.is_some() {
            2
        } else {
            1
        };
        match task_kind {
            FormalTaskKind::MonthlyJournal => {
                if request.source_period_keys.len() > 6
                    || !request.source_weekly_period_keys.is_empty()
                    || !request.source_monthly_period_keys.is_empty()
                    || request.trigger_run_id.is_some()
                {
                    return invalid();
                }
            }
            FormalTaskKind::YearlyJournal => {
                if !request.source_period_keys.is_empty()
                    || !request.source_weekly_period_keys.is_empty()
                    || !validate_yearly_source_periods(
                        &yearly_source_year_key(&period_key, bundle_schema_version == 3)?,
                        &request.source_monthly_period_keys,
                    )
                    || request.trigger_run_id.is_some()
                    || request.prior_month_period_key.is_some()
                {
                    return invalid();
                }
            }
            FormalTaskKind::WeeklyJournal
            | FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
            | FormalTaskKind::MonthlyBackup => unreachable!(),
        }
        if request.coverage_sha256
            != host_business_source_coverage_sha256_for_version(
                if bundle_schema_version == 3 { 2 } else { 1 },
                task_kind,
                &period_key,
                &request.source_period_keys,
                &request.source_weekly_period_keys,
                &request.source_monthly_period_keys,
            )?
        {
            return invalid();
        }
        let target_journal_binding = freeze_target_journal_binding_in_transaction(
            &mut transaction,
            &workspace_id,
            task_kind,
            &period_key,
        )?;
        let (mut source_run_ids, weekly_source_run_ids, monthly_source_run_ids) = match task_kind {
            FormalTaskKind::MonthlyJournal => {
                let source_runs = transaction
                    .query(
                        "SELECT source_run.run_id, source_run.period_key, source_run.status
                             FROM yichen_xingshi.formal_period_heads AS period_head
                             JOIN yichen_xingshi.formal_runs AS source_run
                               ON source_run.run_id = period_head.head_run_id
                              WHERE period_head.workspace_id = $1
                                AND period_head.task_kind = 'weekly_journal'
                                 AND source_run.status IN ('completed', 'completed_noop')
                                 AND source_run.window_end_exclusive_unix_ms > $2
                                AND source_run.window_end_exclusive_unix_ms <= $3
                                AND source_run.period_key = ANY($4)
                              ORDER BY source_run.period_key, source_run.run_id
                              FOR SHARE OF period_head, source_run",
                        &[
                            &workspace_id,
                            &window_start,
                            &window_end,
                            &request.source_period_keys,
                        ],
                    )
                    .map_err(storage)?;
                validate_frozen_source_runs(&source_runs, &request.source_period_keys)?;
                for source in &source_runs {
                    validate_current_journal_source(&mut transaction, &workspace_id, source.get("run_id"))?;
                }
                let weekly_ids = source_runs
                    .into_iter()
                    .map(|row| row.get::<_, String>("run_id"))
                    .collect::<Vec<_>>();
                (weekly_ids.clone(), weekly_ids, Vec::new())
            }
            FormalTaskKind::YearlyJournal => {
                let monthly_runs = transaction
                    .query(
                        "SELECT source_run.run_id, source_run.period_key, source_run.status
                             FROM yichen_xingshi.formal_period_heads AS period_head
                             JOIN yichen_xingshi.formal_runs AS source_run
                               ON source_run.run_id = period_head.head_run_id
                               WHERE period_head.workspace_id = $1
                                 AND period_head.task_kind = 'monthly_journal'
                                  AND source_run.status IN ('completed', 'completed_noop')
                                  AND source_run.window_start_unix_ms >= $2
                                  AND source_run.window_start_unix_ms < $3
                                  AND source_run.period_key = ANY($4)
                               ORDER BY source_run.period_key, source_run.run_id
                               FOR SHARE OF period_head, source_run",
                        &[
                            &workspace_id,
                            &window_start,
                            &window_end,
                            &request.source_monthly_period_keys,
                        ],
                    )
                    .map_err(storage)?;
                validate_frozen_source_runs(&monthly_runs, &request.source_monthly_period_keys)?;
                for source in &monthly_runs {
                    validate_current_journal_source(&mut transaction, &workspace_id, source.get("run_id"))?;
                }
                let monthly_ids = monthly_runs
                    .into_iter()
                    .map(|row| row.get::<_, String>("run_id"))
                    .collect::<Vec<_>>();
                (monthly_ids.clone(), Vec::new(), monthly_ids)
            }
            FormalTaskKind::WeeklyJournal
            | FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
            | FormalTaskKind::MonthlyBackup => unreachable!(),
        };
        source_run_ids.sort();
        if request
            .trigger_run_id
            .as_ref()
            .is_some_and(|trigger| source_run_ids.contains(trigger))
        {
            return invalid();
        }
        if let Some(trigger_run_id) = &request.trigger_run_id {
            let trigger = transaction
                .query_opt(
                    "SELECT source_run.run_id, source_run.task_kind, source_run.status,
                            source_run.window_start_unix_ms
                     FROM yichen_xingshi.formal_period_heads AS period_head
                     JOIN yichen_xingshi.formal_runs AS source_run
                       ON source_run.run_id = period_head.head_run_id
                     WHERE period_head.workspace_id = $1
                       AND period_head.task_kind = 'weekly_journal'
                       AND source_run.status IN ('completed', 'completed_noop')
                       AND source_run.window_start_unix_ms >= $2
                     ORDER BY source_run.window_start_unix_ms, source_run.run_id
                     LIMIT 1
                     FOR SHARE OF period_head, source_run",
                    &[&workspace_id, &window_end],
                )
                .map_err(storage)?
                .ok_or_else(not_found_error)?;
            if trigger.get::<_, String>("run_id") != *trigger_run_id
                || trigger.get::<_, String>("task_kind") != "weekly_journal"
                || !matches!(
                    trigger.get::<_, String>("status").as_str(),
                    "completed" | "completed_noop"
                )
                || trigger.get::<_, i64>("window_start_unix_ms") < window_end
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
        }
        let prior_month_run_id =
            if task_kind != FormalTaskKind::MonthlyJournal {
                None
            } else if let Some(prior_month_period_key) = &request.prior_month_period_key {
                let prior = transaction
                    .query_opt(
                        &format!("SELECT source_run.run_id, source_run.period_key, source_run.status
                         FROM yichen_xingshi.formal_period_heads AS period_head
                         JOIN yichen_xingshi.formal_runs AS source_run
                           ON source_run.run_id = period_head.head_run_id
                         WHERE period_head.workspace_id = $1
                           AND period_head.task_kind = 'monthly_journal'
                           AND source_run.run_id <> $2
                           AND source_run.status IN ('completed', 'completed_noop')
                           AND NOT {FORMAL_JOURNAL_SOURCE_DELETED_SQL}
                           AND source_run.window_end_exclusive_unix_ms <= $3
                         ORDER BY source_run.window_end_exclusive_unix_ms DESC,
                                  source_run.run_id
                         LIMIT 1
                         FOR SHARE OF period_head, source_run"),
                        &[&workspace_id, &request.run_id, &window_start],
                    )
                    .map_err(storage)?
                    .ok_or_else(not_found_error)?;
                if prior.get::<_, String>("period_key") != *prior_month_period_key
                    || !matches!(
                        prior.get::<_, String>("status").as_str(),
                        "completed" | "completed_noop"
                    )
                {
                    return Err(XingshiFormalError::new(
                        XingshiFormalErrorKind::InvalidTransition,
                    ));
                }
                validate_current_journal_source(&mut transaction, &workspace_id, prior.get("run_id"))?;
                Some(prior.get::<_, String>("run_id"))
            } else {
                let prior_exists = transaction
                    .query_opt(
                        &format!("SELECT 1
                     FROM yichen_xingshi.formal_period_heads AS period_head
                     JOIN yichen_xingshi.formal_runs AS source_run
                       ON source_run.run_id = period_head.head_run_id
                     WHERE period_head.workspace_id = $1
                       AND period_head.task_kind = 'monthly_journal'
                       AND source_run.run_id <> $2
                       AND source_run.status IN ('completed', 'completed_noop')
                       AND NOT {FORMAL_JOURNAL_SOURCE_DELETED_SQL}
                       AND source_run.window_end_exclusive_unix_ms <= $3
                     LIMIT 1"),
                        &[&workspace_id, &request.run_id, &window_start],
                    )
                    .map_err(storage)?
                    .is_some();
                if prior_exists {
                    return Err(XingshiFormalError::new(
                        XingshiFormalErrorKind::InvalidTransition,
                    ));
                }
                None
            };
        let mut receipt_run_ids = source_run_ids.clone();
        if let Some(prior_month_run_id) = &prior_month_run_id {
            receipt_run_ids.push(prior_month_run_id.clone());
        }
        receipt_run_ids.sort();
        receipt_run_ids.dedup();
        let weekly_source_run_ids_json =
            serde_json::to_string(&weekly_source_run_ids).map_err(|_| integrity_error())?;
        let monthly_source_run_ids_json =
            serde_json::to_string(&monthly_source_run_ids).map_err(|_| integrity_error())?;
        let receipt_run_ids_json =
            serde_json::to_string(&receipt_run_ids).map_err(|_| integrity_error())?;
        let mut journals = match task_kind {
            FormalTaskKind::MonthlyJournal => transaction
                .query(
                    "SELECT journal_id, title, content, week_start AS period_start,
                            week_end AS period_end, NULL::text AS last_month_plan_review,
                            NULL::text AS new_month_plan,
                            source_refs_json::text AS source_refs_json_text,
                            origin_run_id, revision
                     FROM yichen_xingshi.weekly_journals
                     WHERE workspace_id = $1
                       AND origin_run_id IN (
                           SELECT jsonb_array_elements_text(($2::text)::jsonb)
                       )
                     ORDER BY week_start, journal_id",
                    &[&workspace_id, &weekly_source_run_ids_json],
                )
                .map_err(storage)?
                .iter()
                .map(|row| row_to_business_journal(row, HostBusinessJournalKind::Weekly))
                .collect::<Result<Vec<_>, _>>()?,
            FormalTaskKind::YearlyJournal => transaction
                .query(
                    "SELECT journal_id, title, content, month_start AS period_start,
                                month_end AS period_end, last_month_plan_review,
                                new_month_plan,
                                source_refs_json::text AS source_refs_json_text,
                                origin_run_id, revision
                         FROM yichen_xingshi.monthly_journals
                         WHERE workspace_id = $1
                           AND origin_run_id IN (
                               SELECT jsonb_array_elements_text(($2::text)::jsonb)
                           )
                         ORDER BY month_start, journal_id",
                    &[&workspace_id, &monthly_source_run_ids_json],
                )
                .map_err(storage)?
                .iter()
                .map(|row| row_to_business_journal(row, HostBusinessJournalKind::Monthly))
                .collect::<Result<Vec<_>, _>>()?,
            FormalTaskKind::WeeklyJournal
            | FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
            | FormalTaskKind::MonthlyBackup => unreachable!(),
        };
        journals.sort_by(|left, right| {
            business_journal_kind_sort_key(left.kind)
                .cmp(&business_journal_kind_sort_key(right.kind))
                .then_with(|| left.period_start.cmp(&right.period_start))
                .then_with(|| left.journal_id.cmp(&right.journal_id))
        });
        let prior_month_journal = if let Some(prior_month_run_id) = &prior_month_run_id {
            transaction
                .query_opt(
                    "SELECT journal_id, title, content, month_start AS period_start,
                            month_end AS period_end, last_month_plan_review,
                            new_month_plan,
                            source_refs_json::text AS source_refs_json_text,
                            origin_run_id, revision
                     FROM yichen_xingshi.monthly_journals
                     WHERE workspace_id = $1 AND origin_run_id = $2",
                    &[&workspace_id, &prior_month_run_id],
                )
                .map_err(storage)?
                .as_ref()
                .map(|row| row_to_business_journal(row, HostBusinessJournalKind::Monthly))
                .transpose()?
        } else {
            None
        };
        let commit_receipts = transaction
            .query(
                "SELECT commit_id, run_id, step_id, output_sha256, commit_sha256
                 FROM yichen_xingshi.commit_receipts
                 WHERE run_id IN (
                     SELECT jsonb_array_elements_text(($1::text)::jsonb)
                 )
                 ORDER BY commit_id",
                &[&receipt_run_ids_json],
            )
            .map_err(storage)?
            .iter()
            .map(row_to_commit_ref)
            .collect::<Result<Vec<_>, _>>()?;
        let run_receipts = transaction
            .query(
                "SELECT receipt.receipt_id, receipt.run_id, formal_run.task_kind,
                        formal_run.period_key, receipt.status, receipt.result_sha256,
                        receipt.completed_at_unix_ms
                 FROM yichen_xingshi.run_receipts AS receipt
                 JOIN yichen_xingshi.formal_runs AS formal_run
                   ON formal_run.run_id = receipt.run_id
                 WHERE receipt.run_id IN (
                     SELECT jsonb_array_elements_text(($1::text)::jsonb)
                 )
                 ORDER BY receipt.run_id",
                &[&receipt_run_ids_json],
            )
            .map_err(storage)?
            .iter()
            .map(row_to_host_run_receipt)
            .collect::<Result<Vec<_>, _>>()?;
        if run_receipts.len() != receipt_run_ids.len() {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let source_fingerprint = HostBusinessSourceFingerprint {
            source_selection: source_selection.clone(),
            schema_version: bundle_schema_version,
            workspace_id: workspace_id.clone(),
            task_kind,
            period_key: period_key.clone(),
            formal_memory_source_fingerprint_sha256: request
                .formal_memory_source_bundle
                .as_ref()
                .map(|bundle| bundle.source_fingerprint_sha256.clone()),
            source_period_keys: request.source_period_keys.clone(),
            source_weekly_period_keys: request.source_weekly_period_keys.clone(),
            source_monthly_period_keys: request.source_monthly_period_keys.clone(),
            coverage_sha256: request.coverage_sha256.clone(),
            trigger_run_id: request.trigger_run_id.clone(),
            prior_month_period_key: request.prior_month_period_key.clone(),
            prior_month_journal: prior_month_journal.clone(),
            journals: journals.clone(),
            commit_receipts: commit_receipts.clone(),
            run_receipts: run_receipts.clone(),
        };
        let source_fingerprint_sha256 = canonical_sha256(&source_fingerprint)?;
        let fingerprint = HostBundleFingerprint {
            source_selection: source_selection.clone(),
            schema_version: source_fingerprint.schema_version,
            run_id: request.run_id.clone(),
            workspace_id: workspace_id.clone(),
            task_kind,
            period_key: period_key.clone(),
            source_fingerprint_sha256,
            formal_memory_source_fingerprint_sha256: request
                .formal_memory_source_bundle
                .as_ref()
                .map(|bundle| bundle.source_fingerprint_sha256.clone()),
            formal_memory_source_bundle: request.formal_memory_source_bundle.map(Box::new),
            source_period_keys: request.source_period_keys,
            source_weekly_period_keys: request.source_weekly_period_keys,
            source_monthly_period_keys: request.source_monthly_period_keys,
            coverage_sha256: request.coverage_sha256,
            trigger_run_id: request.trigger_run_id,
            prior_month_period_key: request.prior_month_period_key,
            prior_month_journal,
            target_journal_binding,
            journals,
            commit_receipts,
            run_receipts,
        };
        validate_host_bundle_fingerprint_with_options(&fingerprint, validate_memory_bundle)?;
        let bundle_sha256 = canonical_sha256(&fingerprint)?;
        let bundle_id = format!(
            "xbundle_{}",
            sha256_parts(&[&request.run_id, &period_key, &bundle_sha256])
        );
        let receipt = HostBusinessBundleReceipt {
            source_selection,
            schema_version: fingerprint.schema_version,
            bundle_id,
            run_id: fingerprint.run_id,
            workspace_id: fingerprint.workspace_id,
            task_kind: fingerprint.task_kind,
            period_key: fingerprint.period_key,
            source_fingerprint_sha256: fingerprint.source_fingerprint_sha256,
            formal_memory_source_fingerprint_sha256: fingerprint
                .formal_memory_source_fingerprint_sha256,
            formal_memory_source_bundle: fingerprint.formal_memory_source_bundle,
            source_period_keys: fingerprint.source_period_keys,
            source_weekly_period_keys: fingerprint.source_weekly_period_keys,
            source_monthly_period_keys: fingerprint.source_monthly_period_keys,
            coverage_sha256: fingerprint.coverage_sha256,
            trigger_run_id: fingerprint.trigger_run_id,
            prior_month_period_key: fingerprint.prior_month_period_key,
            prior_month_journal: fingerprint.prior_month_journal,
            target_journal_binding: fingerprint.target_journal_binding,
            journals: fingerprint.journals,
            commit_receipts: fingerprint.commit_receipts,
            run_receipts: fingerprint.run_receipts,
            bundle_sha256,
        };
        validate_host_source_selection(
            receipt.source_selection.as_ref(),
            run.get("timezone_name"),
            &receipt,
        )?;
        transaction.commit().map_err(storage)?;
        Ok(receipt)
    }

    /// Freeze the current organizer-input manifest for a period-reflection or daily run.
    pub fn freeze_formal_memory_source_bundle(
        &self,
        run_id: &str,
    ) -> Result<FormalMemoryBundleReceipt, XingshiFormalError> {
        self.freeze_formal_memory_source_bundle_inner(run_id, true)
    }

    pub fn freeze_accepted_formal_memory_source_bundle(
        &self,
        run_id: &str,
    ) -> Result<AcceptedFormalMemoryBundleReceipt, XingshiFormalError> {
        self.freeze_formal_memory_source_bundle_inner(run_id, false)
            .map(|receipt| AcceptedFormalMemoryBundleReceipt { receipt })
    }

    fn freeze_formal_memory_source_bundle_inner(
        &self,
        run_id: &str,
        validate_generated_bundle: bool,
    ) -> Result<FormalMemoryBundleReceipt, XingshiFormalError> {
        validate_identifier(run_id)?;
        let mut client = self.client()?;
        // This lookup only identifies the immutable lock namespace.  The
        // repeatable-read transaction below is intentionally started *after*
        // the session lock is held, so its first storage snapshot cannot race
        // a retention cleanup that removes an old organizer input before a
        // frozen manifest has referenced it.
        let expected_workspace_id: String = client
            .query_opt(
                "SELECT workspace_id FROM yichen_xingshi.formal_runs WHERE run_id = $1",
                &[&run_id],
            )
            .map_err(|error| source_freeze_storage(error, "source.workspace_lookup"))?
            .ok_or_else(not_found_error)?
            .get(0);
        let lock_key = organizer_advisory_lock_key(&expected_workspace_id);
        client
            .query_one(
                "SELECT pg_advisory_lock(hashtextextended($1::text, 0))",
                &[&lock_key],
            )
            .map_err(|error| source_freeze_storage(error, "source.workspace_lock"))?;
        let result = freeze_formal_memory_source_bundle_while_workspace_locked(
            &mut client,
            run_id,
            &expected_workspace_id,
            validate_generated_bundle,
        )
        .map_err(|error| error.at_diagnostic_stage("source.memory_bundle"));
        let unlock = client
            .query_one(
                "SELECT pg_advisory_unlock(hashtextextended($1::text, 0))",
                &[&lock_key],
            )
            .map_err(|error| source_freeze_storage(error, "source.workspace_unlock"))
            .and_then(|row| {
                row.try_get::<_, bool>(0)
                    .map_err(|_| integrity_error())
                    .and_then(|unlocked| unlocked.then_some(()).ok_or_else(integrity_error))
            });
        unlock?;
        result
    }

    fn client(&self) -> Result<MutexGuard<'_, Client>, XingshiFormalError> {
        self.client
            .lock()
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable))
    }
}

fn freeze_formal_memory_source_bundle_while_workspace_locked(
    client: &mut Client,
    run_id: &str,
    expected_workspace_id: &str,
    validate_generated_bundle: bool,
) -> Result<FormalMemoryBundleReceipt, XingshiFormalError> {
    crate::migration_memory::assert_migration_memory_entrypoint(client, expected_workspace_id)
        .map_err(|error| error.at_diagnostic_stage("source.migration_guard"))?;
    let mut transaction = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .start()
        .map_err(|error| source_freeze_storage(error, "source.snapshot_begin"))?;
    let run = transaction
        .query_opt(
            "SELECT workspace_id, task_kind, period_key, timezone_name,
                        window_start_unix_ms, window_end_exclusive_unix_ms,
                        status, source_manifest_sha256, source_selection_json
                 FROM yichen_xingshi.formal_runs
                 WHERE run_id = $1 FOR UPDATE",
            &[&run_id],
        )
        .map_err(|error| source_freeze_storage(error, "source.run_lock"))?
        .ok_or_else(not_found_error)?;
    let workspace_id: String = run.get("workspace_id");
    if workspace_id != expected_workspace_id {
        return Err(integrity_error());
    }
    let task_kind = FormalTaskKind::parse(run.get("task_kind"))?;
    let period_key: String = run.get("period_key");
    let timezone_name: String = run.get("timezone_name");
    let window_start_unix_ms = to_u64(run.get::<_, i64>("window_start_unix_ms"))?;
    let window_end_exclusive_unix_ms = to_u64(run.get::<_, i64>("window_end_exclusive_unix_ms"))?;
    let bundle_schema_version = if task_kind == FormalTaskKind::YearlyJournal
        && yearly_journal_period_basis(&period_key, &timezone_name,
            window_start_unix_ms, window_end_exclusive_unix_ms)? == YearlyJournalPeriodBasis::TargetYear
    {
        4
    } else {
        3
    };
    let status = FormalRunStatus::parse(run.get("status"))?;
    let source_selection: Option<FormalSourceSelection> = run
        .get::<_, Option<Value>>("source_selection_json")
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| integrity_error())?;
    if !matches!(
        task_kind,
        FormalTaskKind::WeeklyJournal
            | FormalTaskKind::MonthlyJournal
            | FormalTaskKind::YearlyJournal
            | FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
    ) || matches!(
        status,
        FormalRunStatus::Completed | FormalRunStatus::CompletedNoop | FormalRunStatus::Cancelled
    ) || run
        .get::<_, Option<String>>("source_manifest_sha256")
        .is_some()
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    // Month/year source IDs select lower-level journals. Their concrete-memory
    // view shares only the selected time bounds, never those journal IDs.
    let memory_source_selection = if matches!(
        task_kind,
        FormalTaskKind::MonthlyJournal | FormalTaskKind::YearlyJournal
    ) {
        let mut selection = source_selection.clone().unwrap_or_default();
        selection.source_ids.clear();
        selection.normalized(
            task_kind,
            &timezone_name,
            window_start_unix_ms,
            window_end_exclusive_unix_ms,
        )?
    } else {
        source_selection.clone()
    };
    let target_journal_binding = freeze_target_journal_binding_in_transaction(
        &mut transaction,
        &workspace_id,
        task_kind,
        &period_key,
    )
    .map_err(|error| error.at_diagnostic_stage("source.target_journal"))?;
    let organizer_input_manifest = match task_kind {
        FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization
        | FormalTaskKind::WeeklyJournal
        | FormalTaskKind::MonthlyJournal
        | FormalTaskKind::YearlyJournal => freeze_daily_input_manifest(
            &mut transaction,
            DailyInputManifestContext {
                run_id,
                workspace_id: &workspace_id,
                task_kind,
                period_key: &period_key,
                window_start_unix_ms,
                window_end_exclusive_unix_ms,
                source_selection: memory_source_selection.as_ref(),
            },
        )
        .map_err(|error| error.at_diagnostic_stage("source.organizer_manifest"))?,
        FormalTaskKind::MonthlyBackup => unreachable!(),
    };
    let fingerprint = FormalMemoryBundleSourceFingerprint {
        source_selection: memory_source_selection.clone(),
        schema_version: bundle_schema_version,
        workspace_id: workspace_id.clone(),
        task_kind,
        period_key: period_key.clone(),
        timezone_name: timezone_name.clone(),
        window_start_unix_ms,
        window_end_exclusive_unix_ms,
        organizer_input_manifest: organizer_input_manifest.clone(),
    };
    let source_fingerprint_sha256 = canonical_sha256(&fingerprint)?;
    let bundle_fingerprint = FormalMemoryBundleFingerprint {
        source_selection: memory_source_selection.clone(),
        schema_version: bundle_schema_version,
        run_id: run_id.to_owned(),
        workspace_id: workspace_id.clone(),
        task_kind,
        period_key: period_key.clone(),
        timezone_name: timezone_name.clone(),
        window_start_unix_ms,
        window_end_exclusive_unix_ms,
        source_fingerprint_sha256: source_fingerprint_sha256.clone(),
        target_journal_binding: target_journal_binding.clone(),
        organizer_input_manifest: organizer_input_manifest.clone(),
    };
    let bundle_sha256 = canonical_sha256(&bundle_fingerprint)?;
    let receipt = FormalMemoryBundleReceipt {
        source_selection: memory_source_selection,
        schema_version: bundle_fingerprint.schema_version,
        bundle_id: format!(
            "xmbundle_{}",
            sha256_parts(&[run_id, &period_key, &bundle_sha256])
        ),
        run_id: bundle_fingerprint.run_id,
        workspace_id: bundle_fingerprint.workspace_id,
        task_kind: bundle_fingerprint.task_kind,
        period_key: bundle_fingerprint.period_key,
        timezone_name: bundle_fingerprint.timezone_name,
        window_start_unix_ms: bundle_fingerprint.window_start_unix_ms,
        window_end_exclusive_unix_ms: bundle_fingerprint.window_end_exclusive_unix_ms,
        source_fingerprint_sha256: bundle_fingerprint.source_fingerprint_sha256,
        target_journal_binding: bundle_fingerprint.target_journal_binding,
        organizer_input_manifest: bundle_fingerprint.organizer_input_manifest,
        bundle_sha256,
    };
    if validate_generated_bundle {
        validate_formal_memory_bundle(&receipt)?;
    }
    transaction
        .commit()
        .map_err(|error| source_freeze_storage(error, "source.snapshot_commit"))?;
    Ok(receipt)
}

struct DailyInputManifestContext<'a> {
    run_id: &'a str,
    workspace_id: &'a str,
    task_kind: FormalTaskKind,
    period_key: &'a str,
    window_start_unix_ms: u64,
    window_end_exclusive_unix_ms: u64,
    source_selection: Option<&'a FormalSourceSelection>,
}

fn freeze_daily_input_manifest(
    transaction: &mut Transaction<'_>,
    context: DailyInputManifestContext<'_>,
) -> Result<FormalOrganizerInputManifest, XingshiFormalError> {
    let DailyInputManifestContext {
        run_id,
        workspace_id,
        task_kind,
        period_key,
        window_start_unix_ms,
        window_end_exclusive_unix_ms,
        source_selection,
    } = context;
    if let Some(row) = transaction
        .query_opt(
            "SELECT task_kind, period_key, source_kind, m01_cutoff_seq,
                    organizer_input_cutoff_seq, selection_rule_version,
                    member_count, manifest_sha256
             FROM yichen_xingshi.formal_run_input_manifests
             WHERE run_id = $1",
            &[&run_id],
        )
        .map_err(|error| source_freeze_storage(error, "source.manifest_lookup"))?
    {
        if FormalTaskKind::parse(row.get("task_kind"))? != task_kind
            || row.get::<_, String>("period_key") != period_key
            || row.get::<_, String>("source_kind") != "organizer_inputs"
        {
            return Err(integrity_error());
        }
        let members = load_daily_manifest_members(transaction, run_id)?;
        let manifest = FormalOrganizerInputManifest {
            m01_cutoff_seq: to_u64(row.get("m01_cutoff_seq"))?,
            organizer_input_cutoff_seq: to_u64(row.get("organizer_input_cutoff_seq"))?,
            selection_rule_version: u32::try_from(row.get::<_, i32>("selection_rule_version"))
                .map_err(|_| integrity_error())?,
            members,
            manifest_sha256: row.get("manifest_sha256"),
        };
        validate_daily_input_manifest(&manifest)?;
        if to_u64(row.get("member_count"))? != manifest.members.len() as u64 {
            return Err(integrity_error());
        }
        return Ok(manifest);
    }

    let m01_cutoff_seq = transaction
        .query_opt(
            "SELECT highest_contiguous_origin_m01_seq
             FROM yichen_xingshi.formal_memory_m01_watermarks WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(|error| source_freeze_storage(error, "source.m01_watermark"))?
        .map(|row| to_u64(row.get(0)))
        .transpose()?
        .unwrap_or(0);
    let organizer_input_cutoff_seq = transaction
        .query_opt(
            "SELECT highest_contiguous_organizer_input_seq
             FROM yichen_xingshi.formal_memory_organizer_commit_heads
             WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(|error| source_freeze_storage(error, "source.organizer_watermark"))?
        .map(|row| to_u64(row.get(0)))
        .transpose()?
        .unwrap_or(0);
    let selection = source_selection.cloned().unwrap_or_default();
    let (start, end) = selection.effective_window(
        task_kind,
        window_start_unix_ms,
        window_end_exclusive_unix_ms,
    )?;
    if !selection.source_ids.is_empty() {
        let count: i64 = transaction
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.formal_memory_identity_registry
             WHERE workspace_id=$1 AND canonical_memory_id=ANY($2)",
                &[&workspace_id, &selection.source_ids],
            )
            .map_err(|error| source_freeze_storage(error, "source.selected_ids"))?
            .get(0);
        if count as usize != selection.source_ids.len() {
            return invalid();
        }
    }
    let rows = transaction
        .query(
            ORGANIZER_INPUT_MANIFEST_SELECTION_SQL,
            &[
                &workspace_id,
                &i64::try_from(organizer_input_cutoff_seq).map_err(|_| invalid_error())?,
                &i64::try_from(m01_cutoff_seq).map_err(|_| invalid_error())?,
                &task_kind.as_str(),
                &i64::try_from(MAX_FORMAL_MEMORY_SOURCE_RECORDS + 1)
                    .map_err(|_| invalid_error())?,
                &i64::try_from(start).map_err(|_| invalid_error())?,
                &i64::try_from(end).map_err(|_| invalid_error())?,
                &selection.source_ids,
            ],
        )
        .map_err(|error| source_freeze_storage(error, "source.organizer_input_select"))?;
    if rows.len() > MAX_FORMAL_MEMORY_SOURCE_RECORDS {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    let mut members = Vec::with_capacity(rows.len());
    for row in rows {
        let stored_input =
            serde_json::from_str(row.get("organizer_input_json")).map_err(|_| integrity_error())?;
        let final_standard_information =
            serde_json::from_str(row.get("final_standard_information_json"))
                .map_err(|_| integrity_error())?;
        let organizer_input: FormalMemoryOrganizerInput =
            organizer_input_from_storage(stored_input, final_standard_information)?;
        let organizer_input_seq = to_u64(row.get("organizer_input_seq"))?;
        let canonical_memory_id: String = row.get("canonical_memory_id");
        let memory_revision = to_u64(row.get("memory_revision"))?;
        let origin_kind: String = row.get("origin_kind");
        let origin_m01_seq = row
            .get::<_, Option<i64>>("origin_m01_seq")
            .map(to_u64)
            .transpose()?;
        let organizer_input_sha256: String = row.get("organizer_input_sha256");
        let member_sha256 = organizer_input_member_sha256(
            organizer_input_seq,
            &canonical_memory_id,
            memory_revision,
            &origin_kind,
            origin_m01_seq,
            &organizer_input_sha256,
        )?;
        members.push(FormalOrganizerInputManifestMember {
            organizer_input_seq,
            canonical_memory_id,
            memory_revision,
            origin_kind,
            origin_m01_seq,
            organizer_input_sha256,
            organizer_input,
            member_sha256,
        });
    }
    let manifest_sha256 =
        organizer_input_manifest_sha256(m01_cutoff_seq, organizer_input_cutoff_seq, 1, &members)?;
    let manifest = FormalOrganizerInputManifest {
        m01_cutoff_seq,
        organizer_input_cutoff_seq,
        selection_rule_version: 1,
        members,
        manifest_sha256,
    };
    validate_daily_input_manifest(&manifest)?;
    persist_daily_input_manifest(
        transaction,
        run_id,
        workspace_id,
        task_kind,
        period_key,
        &manifest,
    )?;
    Ok(manifest)
}

fn organizer_input_member_sha256(
    organizer_input_seq: u64,
    canonical_memory_id: &str,
    memory_revision: u64,
    origin_kind: &str,
    origin_m01_seq: Option<u64>,
    organizer_input_sha256: &str,
) -> Result<String, XingshiFormalError> {
    canonical_sha256(&json!({
        "organizer_input_seq": organizer_input_seq,
        "canonical_memory_id": canonical_memory_id,
        "memory_revision": memory_revision,
        "origin_kind": origin_kind,
        "origin_m01_seq": origin_m01_seq,
        "organizer_input_sha256": organizer_input_sha256,
    }))
}

fn organizer_input_manifest_sha256(
    m01_cutoff_seq: u64,
    organizer_input_cutoff_seq: u64,
    selection_rule_version: u32,
    members: &[FormalOrganizerInputManifestMember],
) -> Result<String, XingshiFormalError> {
    canonical_sha256(&json!({
        "m01_cutoff_seq": m01_cutoff_seq,
        "organizer_input_cutoff_seq": organizer_input_cutoff_seq,
        "selection_rule_version": selection_rule_version,
        "members": members,
    }))
}

fn validate_daily_input_manifest(
    manifest: &FormalOrganizerInputManifest,
) -> Result<(), XingshiFormalError> {
    if manifest.selection_rule_version != 1
        || manifest.members.len() > MAX_FORMAL_MEMORY_SOURCE_RECORDS
        || !manifest
            .members
            .windows(2)
            .all(|pair| pair[0].organizer_input_seq < pair[1].organizer_input_seq)
    {
        return invalid();
    }
    for member in &manifest.members {
        validate_memory_id_or_alias(&member.canonical_memory_id)?;
        validate_hash(&member.organizer_input_sha256)?;
        validate_hash(&member.member_sha256)?;
        if member.organizer_input_seq == 0
            || member.memory_revision == 0
            || member.organizer_input_seq > manifest.organizer_input_cutoff_seq
            || !matches!(
                member.origin_kind.as_str(),
                "initial" | "human_revision" | "recovery" | "error_replacement"
            )
            || (member.origin_kind == "initial") != member.origin_m01_seq.is_some()
            || member
                .origin_m01_seq
                .is_some_and(|seq| seq > manifest.m01_cutoff_seq)
            || member.organizer_input.canonical_memory_id != member.canonical_memory_id
            || member.organizer_input.input_sha256 != member.organizer_input_sha256
            || canonical_sha256_without_field(&member.organizer_input, "input_sha256")?
                != member.organizer_input_sha256
            || organizer_input_member_sha256(
                member.organizer_input_seq,
                &member.canonical_memory_id,
                member.memory_revision,
                &member.origin_kind,
                member.origin_m01_seq,
                &member.organizer_input_sha256,
            )? != member.member_sha256
        {
            return invalid();
        }
    }
    if organizer_input_manifest_sha256(
        manifest.m01_cutoff_seq,
        manifest.organizer_input_cutoff_seq,
        manifest.selection_rule_version,
        &manifest.members,
    )? != manifest.manifest_sha256
    {
        return invalid();
    }
    Ok(())
}

fn persist_daily_input_manifest(
    transaction: &mut Transaction<'_>,
    run_id: &str,
    workspace_id: &str,
    task_kind: FormalTaskKind,
    period_key: &str,
    manifest: &FormalOrganizerInputManifest,
) -> Result<(), XingshiFormalError> {
    let last = manifest.members.last();
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.formal_run_input_manifests
                (run_id, workspace_id, task_kind, period_key, source_kind,
                 m01_cutoff_seq, organizer_input_cutoff_seq, selection_rule_version,
                 member_count, manifest_sha256, last_organizer_input_seq,
                 last_memory_id, last_memory_revision, created_at_unix_ms)
             VALUES ($1, $2, $3, $4, 'organizer_inputs', $5, $6, 1, $7, $8, $9, $10, $11,
                     floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint)",
            &[
                &run_id,
                &workspace_id,
                &task_kind.as_str(),
                &period_key,
                &i64::try_from(manifest.m01_cutoff_seq).map_err(|_| invalid_error())?,
                &i64::try_from(manifest.organizer_input_cutoff_seq).map_err(|_| invalid_error())?,
                &i64::try_from(manifest.members.len()).map_err(|_| invalid_error())?,
                &manifest.manifest_sha256,
                &last
                    .map(|value| i64::try_from(value.organizer_input_seq))
                    .transpose()
                    .map_err(|_| invalid_error())?,
                &last.map(|value| value.canonical_memory_id.as_str()),
                &last
                    .map(|value| i64::try_from(value.memory_revision))
                    .transpose()
                    .map_err(|_| invalid_error())?,
            ],
        )
        .map_err(|error| source_freeze_storage(error, "source.manifest_insert"))?;
    for member in &manifest.members {
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.formal_run_input_manifest_members
                    (run_id, organizer_input_seq, canonical_memory_id, memory_revision,
                     origin_kind, origin_m01_seq, organizer_input_sha256, member_sha256)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                &[
                    &run_id,
                    &i64::try_from(member.organizer_input_seq).map_err(|_| invalid_error())?,
                    &member.canonical_memory_id,
                    &i64::try_from(member.memory_revision).map_err(|_| invalid_error())?,
                    &member.origin_kind,
                    &member
                        .origin_m01_seq
                        .map(i64::try_from)
                        .transpose()
                        .map_err(|_| invalid_error())?,
                    &member.organizer_input_sha256,
                    &member.member_sha256,
                ],
            )
            .map_err(|error| source_freeze_storage(error, "source.manifest_member_insert"))?;
    }
    Ok(())
}

fn load_daily_manifest_members(
    transaction: &mut Transaction<'_>,
    run_id: &str,
) -> Result<Vec<FormalOrganizerInputManifestMember>, XingshiFormalError> {
    transaction
        .query(
            "SELECT member.organizer_input_seq, member.canonical_memory_id,
                    member.memory_revision, member.origin_kind, member.origin_m01_seq,
                    member.organizer_input_sha256, member.member_sha256,
                    input.organizer_input_json::text AS organizer_input_json,
                    memory.final_standard_information_json::text AS final_standard_information_json
             FROM yichen_xingshi.formal_run_input_manifest_members AS member
             JOIN yichen_xingshi.formal_run_input_manifests AS manifest
               ON manifest.run_id = member.run_id
             JOIN yichen_xingshi.formal_memory_organizer_inputs_logical AS input
               ON input.workspace_id = manifest.workspace_id
              AND input.organizer_input_seq = member.organizer_input_seq
              AND input.canonical_memory_id = member.canonical_memory_id
              AND input.memory_revision = member.memory_revision
              AND input.organizer_input_sha256 = member.organizer_input_sha256
             JOIN yichen_xingshi.formal_memory_identity_registry AS identity
               ON identity.workspace_id = input.workspace_id
              AND identity.canonical_memory_id = input.canonical_memory_id
             JOIN yichen_xingshi.formal_memory_records_logical AS memory
               ON memory.workspace_id = identity.workspace_id
              AND memory.experienced_at_unix_ms = identity.experienced_at_unix_ms
              AND memory.memory_id = identity.physical_memory_id
             WHERE member.run_id = $1 ORDER BY member.organizer_input_seq",
            &[&run_id],
        )
        .map_err(|error| source_freeze_storage(error, "source.manifest_member_read"))?
        .into_iter()
        .map(|row| {
            Ok(FormalOrganizerInputManifestMember {
                organizer_input_seq: to_u64(row.get("organizer_input_seq"))?,
                canonical_memory_id: row.get("canonical_memory_id"),
                memory_revision: to_u64(row.get("memory_revision"))?,
                origin_kind: row.get("origin_kind"),
                origin_m01_seq: row
                    .get::<_, Option<i64>>("origin_m01_seq")
                    .map(to_u64)
                    .transpose()?,
                organizer_input_sha256: row.get("organizer_input_sha256"),
                organizer_input: organizer_input_from_storage(
                    serde_json::from_str(row.get("organizer_input_json"))
                        .map_err(|_| integrity_error())?,
                    serde_json::from_str(row.get("final_standard_information_json"))
                        .map_err(|_| integrity_error())?,
                )?,
                member_sha256: row.get("member_sha256"),
            })
        })
        .collect()
}

pub fn target_journal_binding_sha256(
    binding: &XingshiTargetJournalBinding,
) -> Result<String, XingshiFormalError> {
    canonical_sha256(binding)
}

pub fn validate_target_journal_binding(
    binding: &XingshiTargetJournalBinding,
    workspace_id: &str,
    task_kind: FormalTaskKind,
    period_key: &str,
) -> Result<(), XingshiFormalError> {
    validate_identifier(workspace_id)?;
    let (_, expected_journal_id, expected_start, expected_end) =
        expected_target_journal(task_kind, period_key)?;
    validate_identifier(&binding.journal_id)?;
    validate_hash(&binding.snapshot_sha256)?;
    if binding.journal_id != expected_journal_id {
        return invalid();
    }
    if matches!(
        task_kind,
        FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
    ) && binding.snapshot.is_some()
    {
        return invalid();
    }
    match &binding.snapshot {
        None => {
            if binding.expected_revision.is_some()
                || binding.snapshot_sha256 != canonical_sha256(&Value::Null)?
                || binding.absence_proof_sha256.as_deref()
                    != Some(
                        target_journal_absence_proof_sha256(
                            workspace_id,
                            task_kind,
                            period_key,
                            &expected_journal_id,
                        )?
                        .as_str(),
                    )
            {
                return invalid();
            }
        }
        Some(snapshot) => {
            validate_target_journal_snapshot(snapshot, task_kind)?;
            if binding.expected_revision != Some(snapshot.revision)
                || snapshot.journal_id != expected_journal_id
                || snapshot.period_start != expected_start
                || snapshot.period_end != expected_end
                || binding.snapshot_sha256 != canonical_sha256(snapshot)?
                || binding.absence_proof_sha256.is_some()
            {
                return invalid();
            }
        }
    }
    Ok(())
}

fn freeze_target_journal_binding_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    task_kind: FormalTaskKind,
    period_key: &str,
) -> Result<XingshiTargetJournalBinding, XingshiFormalError> {
    let (_, journal_id, _, _) = expected_target_journal(task_kind, period_key)?;
    if matches!(
        task_kind,
        FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
    ) {
        let binding = XingshiTargetJournalBinding {
            journal_id: journal_id.clone(),
            expected_revision: None,
            snapshot_sha256: canonical_sha256(&Value::Null)?,
            snapshot: None,
            absence_proof_sha256: Some(target_journal_absence_proof_sha256(
                workspace_id,
                task_kind,
                period_key,
                &journal_id,
            )?),
        };
        validate_target_journal_binding(&binding, workspace_id, task_kind, period_key)?;
        return Ok(binding);
    }
    let sql = match task_kind {
        FormalTaskKind::WeeklyJournal => {
            "SELECT journal_id, title, content, week_start AS period_start,
                    week_end AS period_end, NULL::text AS last_month_plan_review,
                    NULL::text AS new_month_plan,
                    source_refs_json::text AS source_refs_json_text,
                    origin_run_id, revision
             FROM yichen_xingshi.weekly_journals
             WHERE workspace_id = $1 AND journal_id = $2
             FOR SHARE"
        }
        FormalTaskKind::MonthlyJournal => {
            "SELECT journal_id, title, content, month_start AS period_start,
                    month_end AS period_end, last_month_plan_review, new_month_plan,
                    source_refs_json::text AS source_refs_json_text,
                    origin_run_id, revision
             FROM yichen_xingshi.monthly_journals
             WHERE workspace_id = $1 AND journal_id = $2
             FOR SHARE"
        }
        FormalTaskKind::YearlyJournal => {
            "SELECT journal_id, title, content, year_start AS period_start,
                    year_end AS period_end, NULL::text AS last_month_plan_review,
                    NULL::text AS new_month_plan,
                    source_refs_json::text AS source_refs_json_text,
                    origin_run_id, revision
             FROM yichen_xingshi.yearly_journals
             WHERE workspace_id = $1 AND journal_id = $2
             FOR SHARE"
        }
        FormalTaskKind::MonthlyBackup => return invalid(),
        FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization => unreachable!(),
    };
    let snapshot = transaction
        .query_opt(sql, &[&workspace_id, &journal_id])
        .map_err(|error| source_freeze_storage(error, "source.target_journal_read"))?
        .map(|row| row_to_target_journal_snapshot(&row))
        .transpose()?;
    let binding = if let Some(snapshot) = snapshot {
        XingshiTargetJournalBinding {
            journal_id,
            expected_revision: Some(snapshot.revision),
            snapshot_sha256: canonical_sha256(&snapshot)?,
            snapshot: Some(snapshot),
            absence_proof_sha256: None,
        }
    } else {
        XingshiTargetJournalBinding {
            journal_id: journal_id.clone(),
            expected_revision: None,
            snapshot_sha256: canonical_sha256(&Value::Null)?,
            snapshot: None,
            absence_proof_sha256: Some(target_journal_absence_proof_sha256(
                workspace_id,
                task_kind,
                period_key,
                &journal_id,
            )?),
        }
    };
    validate_target_journal_binding(&binding, workspace_id, task_kind, period_key)?;
    Ok(binding)
}

fn row_to_target_journal_snapshot(
    row: &Row,
) -> Result<XingshiTargetJournalSnapshot, XingshiFormalError> {
    Ok(XingshiTargetJournalSnapshot {
        journal_id: row.get("journal_id"),
        title: row.get("title"),
        content: row.get("content"),
        period_start: row.get("period_start"),
        period_end: row.get("period_end"),
        last_month_plan_review: row.get("last_month_plan_review"),
        new_month_plan: row.get("new_month_plan"),
        source_refs: serde_json::from_str(row.get("source_refs_json_text"))
            .map_err(|_| integrity_error())?,
        origin_run_id: row.get("origin_run_id"),
        revision: to_u64(row.get("revision"))?,
    })
}

fn validate_target_journal_snapshot(
    snapshot: &XingshiTargetJournalSnapshot,
    task_kind: FormalTaskKind,
) -> Result<(), XingshiFormalError> {
    validate_identifier(&snapshot.journal_id)?;
    validate_identifier(&snapshot.period_start)?;
    validate_identifier(&snapshot.period_end)?;
    validate_identifier(&snapshot.origin_run_id)?;
    validate_text(&snapshot.title, false, 262_144)?;
    validate_text(&snapshot.content, false, MAX_TEXT_BYTES)?;
    if snapshot.revision == 0 || snapshot.source_refs.len() > MAX_JOURNAL_SOURCE_REFS {
        return invalid();
    }
    for source_ref in &snapshot.source_refs {
        validate_memory_id_or_alias(source_ref)?;
    }
    match task_kind {
        FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization => return invalid(),
        FormalTaskKind::MonthlyJournal => {
            if let Some(review) = snapshot.last_month_plan_review.as_deref() {
                validate_text(review, false, MAX_TEXT_BYTES)?;
            }
            if let Some(plan) = snapshot.new_month_plan.as_deref() {
                validate_text(plan, false, MAX_TEXT_BYTES)?;
            }
        }
        FormalTaskKind::WeeklyJournal | FormalTaskKind::YearlyJournal => {
            if snapshot.last_month_plan_review.is_some() || snapshot.new_month_plan.is_some() {
                return invalid();
            }
        }
        FormalTaskKind::MonthlyBackup => return invalid(),
    }
    Ok(())
}

pub fn target_journal_absence_proof_sha256(
    workspace_id: &str,
    task_kind: FormalTaskKind,
    period_key: &str,
    journal_id: &str,
) -> Result<String, XingshiFormalError> {
    let proof_kind = if matches!(
        task_kind,
        FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
    ) {
        "xingshi.daily_target_absent_at_freeze.v1"
    } else {
        "xingshi.journal_absent_at_freeze.v1"
    };
    canonical_sha256(&json!({
        "proof_kind": proof_kind,
        "workspace_id": workspace_id,
        "task_kind": task_kind.as_str(),
        "period_key": period_key,
        "journal_id": journal_id,
    }))
}

pub fn expected_target_journal(
    task_kind: FormalTaskKind,
    period_key: &str,
) -> Result<(&'static str, String, String, String), XingshiFormalError> {
    match task_kind {
        FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization => {
            let date =
                NaiveDate::parse_from_str(period_key, "%Y-%m-%d").map_err(|_| invalid_error())?;
            let date = date.format("%Y-%m-%d").to_string();
            Ok((
                "daily",
                format!("daily:{}:{date}", task_kind.as_str()),
                date.clone(),
                date,
            ))
        }
        FormalTaskKind::WeeklyJournal => {
            if period_key.len() != 8 {
                return invalid();
            }
            let (year, week) = period_key.split_once("-W").ok_or_else(invalid_error)?;
            let year = year.parse::<i32>().map_err(|_| invalid_error())?;
            let week = week.parse::<u32>().map_err(|_| invalid_error())?;
            let monday =
                NaiveDate::from_isoywd_opt(year, week, Weekday::Mon).ok_or_else(invalid_error)?;
            let sunday = monday
                .checked_add_days(chrono::Days::new(6))
                .ok_or_else(invalid_error)?;
            Ok((
                "weekly",
                period_key.to_owned(),
                monday.format("%Y-%m-%d").to_string(),
                sunday.format("%Y-%m-%d").to_string(),
            ))
        }
        FormalTaskKind::MonthlyJournal => {
            if period_key.len() != 7 {
                return invalid();
            }
            let (year, month) = period_key.split_once('-').ok_or_else(invalid_error)?;
            let year = year.parse::<i32>().map_err(|_| invalid_error())?;
            let month = month.parse::<u32>().map_err(|_| invalid_error())?;
            let start = NaiveDate::from_ymd_opt(year, month, 1).ok_or_else(invalid_error)?;
            let (next_year, next_month) = if month == 12 {
                (year.checked_add(1).ok_or_else(invalid_error)?, 1)
            } else {
                (year, month + 1)
            };
            let end = NaiveDate::from_ymd_opt(next_year, next_month, 1)
                .and_then(|value| value.pred_opt())
                .ok_or_else(invalid_error)?;
            Ok((
                "monthly",
                period_key.to_owned(),
                start.format("%Y-%m-%d").to_string(),
                end.format("%Y-%m-%d").to_string(),
            ))
        }
        FormalTaskKind::YearlyJournal => {
            if period_key.len() != 4
                || period_key.parse::<i32>().is_err()
                || NaiveDate::parse_from_str(&format!("{period_key}-01-01"), "%Y-%m-%d").is_err()
            {
                return invalid();
            }
            Ok((
                "yearly",
                period_key.to_owned(),
                format!("{period_key}-01-01"),
                format!("{period_key}-12-31"),
            ))
        }
        FormalTaskKind::MonthlyBackup => invalid(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct HostBusinessSourceFingerprint {
    #[serde(skip_serializing_if = "Option::is_none")]
    source_selection: Option<FormalSourceSelection>,
    schema_version: u32,
    workspace_id: String,
    task_kind: FormalTaskKind,
    period_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    formal_memory_source_fingerprint_sha256: Option<String>,
    source_period_keys: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    source_weekly_period_keys: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    source_monthly_period_keys: Vec<String>,
    coverage_sha256: String,
    trigger_run_id: Option<String>,
    prior_month_period_key: Option<String>,
    prior_month_journal: Option<HostBusinessJournalSnapshot>,
    journals: Vec<HostBusinessJournalSnapshot>,
    commit_receipts: Vec<HostCommitReceiptRef>,
    run_receipts: Vec<HostRunReceiptRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct FormalMemoryBundleSourceFingerprint {
    #[serde(skip_serializing_if = "Option::is_none")]
    source_selection: Option<FormalSourceSelection>,
    schema_version: u32,
    workspace_id: String,
    task_kind: FormalTaskKind,
    period_key: String,
    timezone_name: String,
    window_start_unix_ms: u64,
    window_end_exclusive_unix_ms: u64,
    organizer_input_manifest: FormalOrganizerInputManifest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct FormalMemoryBundleFingerprint {
    #[serde(skip_serializing_if = "Option::is_none")]
    source_selection: Option<FormalSourceSelection>,
    schema_version: u32,
    run_id: String,
    workspace_id: String,
    task_kind: FormalTaskKind,
    period_key: String,
    timezone_name: String,
    window_start_unix_ms: u64,
    window_end_exclusive_unix_ms: u64,
    source_fingerprint_sha256: String,
    target_journal_binding: XingshiTargetJournalBinding,
    organizer_input_manifest: FormalOrganizerInputManifest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct HostBundleFingerprint {
    #[serde(skip_serializing_if = "Option::is_none")]
    source_selection: Option<FormalSourceSelection>,
    schema_version: u32,
    run_id: String,
    workspace_id: String,
    task_kind: FormalTaskKind,
    period_key: String,
    source_fingerprint_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    formal_memory_source_fingerprint_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    formal_memory_source_bundle: Option<Box<FormalMemoryBundleReceipt>>,
    source_period_keys: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    source_weekly_period_keys: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    source_monthly_period_keys: Vec<String>,
    coverage_sha256: String,
    trigger_run_id: Option<String>,
    prior_month_period_key: Option<String>,
    prior_month_journal: Option<HostBusinessJournalSnapshot>,
    target_journal_binding: XingshiTargetJournalBinding,
    journals: Vec<HostBusinessJournalSnapshot>,
    commit_receipts: Vec<HostCommitReceiptRef>,
    run_receipts: Vec<HostRunReceiptRef>,
}

#[derive(Serialize)]
struct HostBusinessCoverageFingerprint<'a> {
    schema_version: u32,
    task_kind: FormalTaskKind,
    period_key: &'a str,
    source_period_keys: &'a [String],
    source_weekly_period_keys: &'a [String],
    source_monthly_period_keys: &'a [String],
}

pub fn host_business_source_coverage_sha256(
    task_kind: FormalTaskKind,
    period_key: &str,
    source_period_keys: &[String],
    source_weekly_period_keys: &[String],
    source_monthly_period_keys: &[String],
) -> Result<String, XingshiFormalError> {
    host_business_source_coverage_sha256_for_version(1, task_kind, period_key,
        source_period_keys, source_weekly_period_keys, source_monthly_period_keys)
}

pub fn host_business_source_coverage_sha256_for_version(
    schema_version: u32,
    task_kind: FormalTaskKind,
    period_key: &str,
    source_period_keys: &[String],
    source_weekly_period_keys: &[String],
    source_monthly_period_keys: &[String],
) -> Result<String, XingshiFormalError> {
    if schema_version != 1 && !(schema_version == 2 && task_kind == FormalTaskKind::YearlyJournal) {
        return invalid();
    }
    validate_identifier(period_key)?;
    validate_period_keys(source_period_keys)?;
    validate_period_keys(source_weekly_period_keys)?;
    validate_period_keys(source_monthly_period_keys)?;
    let valid_shape = match task_kind {
        FormalTaskKind::MonthlyJournal => {
            source_period_keys.len() <= 6
                && source_weekly_period_keys.is_empty()
                && source_monthly_period_keys.is_empty()
        }
        FormalTaskKind::YearlyJournal => {
            source_period_keys.is_empty()
                && source_weekly_period_keys.is_empty()
                && validate_yearly_source_periods(
                    &yearly_source_year_key(period_key, schema_version == 2)?, source_monthly_period_keys)
        }
        FormalTaskKind::WeeklyJournal
        | FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization
        | FormalTaskKind::MonthlyBackup => false,
    };
    if !valid_shape {
        return invalid();
    }
    canonical_sha256(&HostBusinessCoverageFingerprint {
        schema_version,
        task_kind,
        period_key,
        source_period_keys,
        source_weekly_period_keys,
        source_monthly_period_keys,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source_kind", content = "receipt", rename_all = "snake_case")]
pub enum FormalSourceBindingReceipt {
    FormalMemoryBundle {
        bundle: Box<FormalMemoryBundleReceipt>,
        manifest: Box<SidecarManifestReceipt>,
    },
    HostBusinessBundle {
        bundle: Box<HostBusinessBundleReceipt>,
        reading_view: Box<RestrictedReadingViewReceipt>,
    },
}

impl FormalSourceBindingReceipt {
    pub(crate) fn validate_for_run(&self, run: &FormalRunRecord) -> Result<(), XingshiFormalError> {
        self.validate_for_run_inner(run, true)
    }

    // Reading frozen evidence does not grant permission to prepare or bind a terminal run.
    pub(crate) fn validate_stored_for_run(
        &self,
        run: &FormalRunRecord,
    ) -> Result<(), XingshiFormalError> {
        self.validate_for_run_inner(run, false)
    }

    fn validate_for_run_inner(
        &self,
        run: &FormalRunRecord,
        require_active: bool,
    ) -> Result<(), XingshiFormalError> {
        match self {
            Self::FormalMemoryBundle { bundle, manifest } => {
                let request = FormalPrepareRequest::formal_memory_source_request(
                    run,
                    bundle,
                    false,
                    true,
                    require_active,
                )?;
                validate_sidecar_manifest_receipt(&request, manifest.as_ref().clone())?;
                if run
                    .source_manifest_sha256
                    .as_deref()
                    .is_some_and(|sha256| sha256 != manifest.reading_view.projection_sha256)
                    || run
                        .source_fingerprint_sha256
                        .as_deref()
                        .is_some_and(|sha256| sha256 != bundle.source_fingerprint_sha256)
                {
                    return invalid();
                }
            }
            Self::HostBusinessBundle {
                bundle,
                reading_view,
            } => {
                validate_host_business_bundle(bundle)?;
                validate_host_bundle_yearly_run_window(bundle, run)?;
                validate_host_source_selection(
                    run.source_selection.as_ref(),
                    &run.timezone_name,
                    bundle,
                )?;
                validate_restricted_reading_view(
                    reading_view,
                    &bundle.bundle_id,
                    &bundle.bundle_sha256,
                )?;
                if bundle.run_id != run.run_id
                    || bundle.workspace_id != run.workspace_id
                    || bundle.task_kind != run.task_kind
                    || bundle.period_key != run.period_key
                {
                    return invalid();
                }
            }
        }
        Ok(())
    }

    pub(crate) fn binding_id(&self) -> &str {
        match self {
            Self::FormalMemoryBundle { manifest, .. } => &manifest.reading_view.projection_ref,
            Self::HostBusinessBundle { reading_view, .. } => &reading_view.projection_ref,
        }
    }

    pub(crate) const fn source_kind(&self) -> &'static str {
        match self {
            Self::FormalMemoryBundle { .. } => "formal_memory_bundle",
            Self::HostBusinessBundle { .. } => "host_business_bundle",
        }
    }

    pub(crate) fn source_sha256(&self) -> &str {
        match self {
            Self::FormalMemoryBundle { manifest, .. } => &manifest.reading_view.projection_sha256,
            Self::HostBusinessBundle { reading_view, .. } => &reading_view.projection_sha256,
        }
    }

    pub(crate) fn allowed_source_refs(&self) -> BTreeSet<String> {
        let mut allowed = match self {
            Self::FormalMemoryBundle { manifest, .. } => p0_allowed_refs(&manifest.reading_view),
            Self::HostBusinessBundle { reading_view, .. } => p0_allowed_refs(reading_view),
        };
        if let Some(snapshot) = &self.target_journal_binding().snapshot {
            // Existing provenance survives a journal replacement, but never
            // becomes newly consumed input in this run's immutable manifest.
            allowed.extend(snapshot.source_refs.iter().cloned());
        }
        allowed
    }

    pub(crate) fn proves_completed_noop_source(&self) -> bool {
        match self {
            Self::FormalMemoryBundle { bundle, manifest } => {
                bundle.organizer_input_manifest.members.is_empty()
                    && manifest.reading_view.total_chars == 0
                    && manifest.reading_view.batches.is_empty()
                    && manifest.reading_view.allowed_source_refs.is_empty()
            }
            Self::HostBusinessBundle { bundle, .. } => match bundle.task_kind {
                FormalTaskKind::MonthlyJournal => {
                    bundle
                        .formal_memory_source_bundle
                        .as_deref()
                        .is_none_or(|memory| memory.organizer_input_manifest.members.is_empty())
                        && bundle.journals.is_empty()
                        && bundle
                            .run_receipts
                            .iter()
                            .filter(|receipt| receipt.task_kind == FormalTaskKind::WeeklyJournal)
                            .all(|receipt| receipt.status == FormalRunStatus::CompletedNoop)
                }
                FormalTaskKind::YearlyJournal => {
                    bundle
                        .formal_memory_source_bundle
                        .as_deref()
                        .is_none_or(|memory| memory.organizer_input_manifest.members.is_empty())
                        && bundle.journals.is_empty()
                        && bundle
                            .run_receipts
                            .iter()
                            .all(|receipt| receipt.status == FormalRunStatus::CompletedNoop)
                }
                FormalTaskKind::WeeklyJournal
                | FormalTaskKind::DailyEvent
                | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
                | FormalTaskKind::DailyRelationshipAndOrganization
                | FormalTaskKind::MonthlyBackup => false,
            },
        }
    }

    pub fn source_fingerprint_sha256(&self) -> &str {
        match self {
            Self::FormalMemoryBundle { bundle, .. } => &bundle.source_fingerprint_sha256,
            Self::HostBusinessBundle { bundle, .. } => &bundle.source_fingerprint_sha256,
        }
    }

    pub fn target_journal_binding(&self) -> &XingshiTargetJournalBinding {
        match self {
            Self::FormalMemoryBundle { bundle, .. } => &bundle.target_journal_binding,
            Self::HostBusinessBundle { bundle, .. } => &bundle.target_journal_binding,
        }
    }
}

fn validate_host_bundle_yearly_run_window(
    bundle: &HostBusinessBundleReceipt,
    run: &FormalRunRecord,
) -> Result<(), XingshiFormalError> {
    if run.task_kind != FormalTaskKind::YearlyJournal { return Ok(()); }
    let basis = yearly_journal_period_basis(&run.period_key, &run.timezone_name,
        run.window_start_unix_ms, run.window_end_exclusive_unix_ms)?;
    if (bundle.schema_version == 3) != (basis == YearlyJournalPeriodBasis::TargetYear)
        || bundle.formal_memory_source_bundle.as_deref().is_some_and(|memory| {
            memory.timezone_name != run.timezone_name
                || memory.window_start_unix_ms != run.window_start_unix_ms
                || memory.window_end_exclusive_unix_ms != run.window_end_exclusive_unix_ms
        })
    {
        return invalid();
    }
    Ok(())
}

fn p0_allowed_refs(receipt: &RestrictedReadingViewReceipt) -> BTreeSet<String> {
    receipt.allowed_source_refs.iter().cloned().collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindFormalSourceRequest {
    pub run_id: String,
    pub expected_run_revision: u64,
    pub source: FormalSourceBindingReceipt,
    pub now_unix_ms: u64,
}

impl BindFormalSourceRequest {
    pub(crate) fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.run_id)?;
        if self.expected_run_revision == 0 || self.now_unix_ms == 0 {
            return invalid();
        }
        Ok(())
    }
}

pub fn validate_host_business_bundle(
    receipt: &HostBusinessBundleReceipt,
) -> Result<(), XingshiFormalError> {
    validate_identifier(&receipt.bundle_id)?;
    validate_identifier(&receipt.run_id)?;
    validate_identifier(&receipt.workspace_id)?;
    validate_identifier(&receipt.period_key)?;
    validate_hash(&receipt.bundle_sha256)?;
    validate_hash(&receipt.source_fingerprint_sha256)?;
    validate_target_journal_binding(
        &receipt.target_journal_binding,
        &receipt.workspace_id,
        receipt.task_kind,
        &receipt.period_key,
    )?;
    let source_fingerprint = HostBusinessSourceFingerprint {
        source_selection: receipt.source_selection.clone(),
        schema_version: receipt.schema_version,
        workspace_id: receipt.workspace_id.clone(),
        task_kind: receipt.task_kind,
        period_key: receipt.period_key.clone(),
        formal_memory_source_fingerprint_sha256: receipt
            .formal_memory_source_fingerprint_sha256
            .clone(),
        source_period_keys: receipt.source_period_keys.clone(),
        source_weekly_period_keys: receipt.source_weekly_period_keys.clone(),
        source_monthly_period_keys: receipt.source_monthly_period_keys.clone(),
        coverage_sha256: receipt.coverage_sha256.clone(),
        trigger_run_id: receipt.trigger_run_id.clone(),
        prior_month_period_key: receipt.prior_month_period_key.clone(),
        prior_month_journal: receipt.prior_month_journal.clone(),
        journals: receipt.journals.clone(),
        commit_receipts: receipt.commit_receipts.clone(),
        run_receipts: receipt.run_receipts.clone(),
    };
    if canonical_sha256(&source_fingerprint)? != receipt.source_fingerprint_sha256 {
        return invalid();
    }
    let fingerprint = HostBundleFingerprint {
        source_selection: receipt.source_selection.clone(),
        schema_version: receipt.schema_version,
        run_id: receipt.run_id.clone(),
        workspace_id: receipt.workspace_id.clone(),
        task_kind: receipt.task_kind,
        period_key: receipt.period_key.clone(),
        source_fingerprint_sha256: receipt.source_fingerprint_sha256.clone(),
        formal_memory_source_fingerprint_sha256: receipt
            .formal_memory_source_fingerprint_sha256
            .clone(),
        formal_memory_source_bundle: receipt.formal_memory_source_bundle.clone(),
        source_period_keys: receipt.source_period_keys.clone(),
        source_weekly_period_keys: receipt.source_weekly_period_keys.clone(),
        source_monthly_period_keys: receipt.source_monthly_period_keys.clone(),
        coverage_sha256: receipt.coverage_sha256.clone(),
        trigger_run_id: receipt.trigger_run_id.clone(),
        prior_month_period_key: receipt.prior_month_period_key.clone(),
        prior_month_journal: receipt.prior_month_journal.clone(),
        target_journal_binding: receipt.target_journal_binding.clone(),
        journals: receipt.journals.clone(),
        commit_receipts: receipt.commit_receipts.clone(),
        run_receipts: receipt.run_receipts.clone(),
    };
    validate_host_bundle_fingerprint(&fingerprint)?;
    if canonical_sha256(&fingerprint)? != receipt.bundle_sha256 {
        return invalid();
    }
    let expected_bundle_id = format!(
        "xbundle_{}",
        sha256_parts(&[&receipt.run_id, &receipt.period_key, &receipt.bundle_sha256,])
    );
    if receipt.bundle_id != expected_bundle_id {
        return invalid();
    }
    Ok(())
}

fn validate_host_source_selection(
    selection: Option<&FormalSourceSelection>,
    timezone_name: &str,
    bundle: &HostBusinessBundleReceipt,
) -> Result<(), XingshiFormalError> {
    if selection != bundle.source_selection.as_ref() {
        return invalid();
    }
    let Some(selection) = selection else {
        return Ok(());
    };
    let source_kind = if bundle.task_kind == FormalTaskKind::MonthlyJournal {
        FormalTaskKind::WeeklyJournal
    } else {
        FormalTaskKind::MonthlyJournal
    };
    for source in &bundle.run_receipts {
        if source.task_kind == source_kind
            && !selection.matches_journal_source(source_kind, &source.period_key, timezone_name)?
        {
            return invalid();
        }
    }
    if selection.source_ids.iter().any(|id| {
        !bundle
            .journals
            .iter()
            .any(|journal| &journal.journal_id == id)
    }) {
        return invalid();
    }
    Ok(())
}

pub fn validate_formal_memory_bundle(
    receipt: &FormalMemoryBundleReceipt,
) -> Result<(), XingshiFormalError> {
    validate_identifier(&receipt.bundle_id)?;
    validate_identifier(&receipt.run_id)?;
    validate_identifier(&receipt.workspace_id)?;
    validate_identifier(&receipt.period_key)?;
    validate_identifier(&receipt.timezone_name)?;
    validate_hash(&receipt.source_fingerprint_sha256)?;
    validate_hash(&receipt.bundle_sha256)?;
    if !matches!(receipt.schema_version, 3 | 4)
        || (receipt.schema_version == 4 && receipt.task_kind != FormalTaskKind::YearlyJournal)
        || !matches!(
            receipt.task_kind,
            FormalTaskKind::WeeklyJournal
                | FormalTaskKind::MonthlyJournal
                | FormalTaskKind::YearlyJournal
                | FormalTaskKind::DailyEvent
                | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
                | FormalTaskKind::DailyRelationshipAndOrganization
        )
        || receipt.window_start_unix_ms == 0
        || receipt.window_end_exclusive_unix_ms <= receipt.window_start_unix_ms
    {
        return invalid();
    }
    validate_daily_input_manifest(&receipt.organizer_input_manifest)?;
    let (expected_start, expected_end) = formal_memory_window_for_schema(
        receipt.schema_version,
        receipt.task_kind,
        &receipt.period_key,
        &receipt.timezone_name,
    )?;
    if receipt.window_start_unix_ms != expected_start
        || receipt.window_end_exclusive_unix_ms != expected_end
    {
        return invalid();
    }
    validate_target_journal_binding(
        &receipt.target_journal_binding,
        &receipt.workspace_id,
        receipt.task_kind,
        &receipt.period_key,
    )?;
    let selection = receipt.source_selection.clone().unwrap_or_default();
    if selection.normalized(
        receipt.task_kind,
        &receipt.timezone_name,
        receipt.window_start_unix_ms,
        receipt.window_end_exclusive_unix_ms,
    )? != receipt.source_selection
    {
        return invalid();
    }
    let (start, end) = selection.effective_window(
        receipt.task_kind,
        receipt.window_start_unix_ms,
        receipt.window_end_exclusive_unix_ms,
    )?;
    for member in &receipt.organizer_input_manifest.members {
        let experienced_at = to_u64(m01_boundary_at_unix_ms(
            &member.organizer_input.final_standard_information,
        )?)?;
        if experienced_at >= end
            || experienced_at < start
            || (!selection.source_ids.is_empty()
                && !selection.source_ids.contains(&member.canonical_memory_id))
        {
            return invalid();
        }
    }
    let source_fingerprint = FormalMemoryBundleSourceFingerprint {
        source_selection: receipt.source_selection.clone(),
        schema_version: receipt.schema_version,
        workspace_id: receipt.workspace_id.clone(),
        task_kind: receipt.task_kind,
        period_key: receipt.period_key.clone(),
        timezone_name: receipt.timezone_name.clone(),
        window_start_unix_ms: receipt.window_start_unix_ms,
        window_end_exclusive_unix_ms: receipt.window_end_exclusive_unix_ms,
        organizer_input_manifest: receipt.organizer_input_manifest.clone(),
    };
    if canonical_sha256(&source_fingerprint)? != receipt.source_fingerprint_sha256 {
        return invalid();
    }
    let fingerprint = FormalMemoryBundleFingerprint {
        source_selection: receipt.source_selection.clone(),
        schema_version: receipt.schema_version,
        run_id: receipt.run_id.clone(),
        workspace_id: receipt.workspace_id.clone(),
        task_kind: receipt.task_kind,
        period_key: receipt.period_key.clone(),
        timezone_name: receipt.timezone_name.clone(),
        window_start_unix_ms: receipt.window_start_unix_ms,
        window_end_exclusive_unix_ms: receipt.window_end_exclusive_unix_ms,
        source_fingerprint_sha256: receipt.source_fingerprint_sha256.clone(),
        target_journal_binding: receipt.target_journal_binding.clone(),
        organizer_input_manifest: receipt.organizer_input_manifest.clone(),
    };
    if canonical_sha256(&fingerprint)? != receipt.bundle_sha256
        || receipt.bundle_id
            != format!(
                "xmbundle_{}",
                sha256_parts(&[&receipt.run_id, &receipt.period_key, &receipt.bundle_sha256])
            )
    {
        return invalid();
    }
    Ok(())
}

fn canonical_sha256_without_field<T: Serialize>(
    value: &T,
    field: &str,
) -> Result<String, XingshiFormalError> {
    let mut value = serde_json::to_value(value).map_err(|_| invalid_error())?;
    value
        .as_object_mut()
        .ok_or_else(invalid_error)?
        .remove(field)
        .ok_or_else(invalid_error)?;
    canonical_sha256(&value)
}

fn formal_memory_window_for_timezone(
    task_kind: FormalTaskKind,
    period_key: &str,
    timezone_name: &str,
) -> Result<(u64, u64), XingshiFormalError> {
    match task_kind {
        FormalTaskKind::WeeklyJournal => weekly_window_for_timezone(period_key, timezone_name),
        FormalTaskKind::MonthlyJournal => {
            let month = NaiveDate::parse_from_str(&format!("{period_key}-01"), "%Y-%m-%d")
                .map_err(|_| invalid_error())?;
            let next_month = if month.month() == 12 {
                NaiveDate::from_ymd_opt(month.year() + 1, 1, 1)
            } else {
                NaiveDate::from_ymd_opt(month.year(), month.month() + 1, 1)
            }
            .ok_or_else(invalid_error)?;
            local_date_window_for_timezone(month, next_month, timezone_name)
        }
        FormalTaskKind::YearlyJournal => {
            let year = period_key.parse::<i32>().map_err(|_| invalid_error())?;
            let start = NaiveDate::from_ymd_opt(year, 1, 1).ok_or_else(invalid_error)?;
            let end = NaiveDate::from_ymd_opt(year + 1, 1, 1).ok_or_else(invalid_error)?;
            local_date_window_for_timezone(start, end, timezone_name)
        }
        FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization => {
            let date =
                NaiveDate::parse_from_str(period_key, "%Y-%m-%d").map_err(|_| invalid_error())?;
            let next_date = date
                .checked_add_days(chrono::Days::new(1))
                .ok_or_else(invalid_error)?;
            let timezone = timezone_name.parse::<Tz>().map_err(|_| invalid_error())?;
            let start = resolve_local_datetime(
                timezone,
                date.and_hms_opt(0, 0, 0).ok_or_else(invalid_error)?,
            )?;
            let end = resolve_local_datetime(
                timezone,
                next_date.and_hms_opt(0, 0, 0).ok_or_else(invalid_error)?,
            )?;
            let start = u64::try_from(start.timestamp_millis()).map_err(|_| invalid_error())?;
            let end = u64::try_from(end.timestamp_millis()).map_err(|_| invalid_error())?;
            if end <= start {
                return invalid();
            }
            Ok((start, end))
        }
        FormalTaskKind::MonthlyBackup => invalid(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YearlyJournalPeriodBasis {
    SourceYearLegacy,
    TargetYear,
}

fn yearly_source_year_key(period_key: &str, target_year: bool) -> Result<String, XingshiFormalError> {
    crate::model::validate_formal_period_key(FormalTaskKind::YearlyJournal, period_key)?;
    let year = period_key.parse::<i32>().map_err(|_| invalid_error())?
        - if target_year { 1 } else { 0 };
    if !(1..=9999).contains(&year) { return invalid(); }
    Ok(format!("{year:04}"))
}

pub fn yearly_journal_source_window(
    period_key: &str,
    timezone_name: &str,
    basis: YearlyJournalPeriodBasis,
) -> Result<(u64, u64), XingshiFormalError> {
    let source_key = yearly_source_year_key(period_key, basis == YearlyJournalPeriodBasis::TargetYear)?;
    formal_memory_window_for_timezone(FormalTaskKind::YearlyJournal, &source_key, timezone_name)
}

pub fn yearly_journal_period_basis(
    period_key: &str,
    timezone_name: &str,
    window_start_unix_ms: u64,
    window_end_exclusive_unix_ms: u64,
) -> Result<YearlyJournalPeriodBasis, XingshiFormalError> {
    let window = (window_start_unix_ms, window_end_exclusive_unix_ms);
    for basis in [YearlyJournalPeriodBasis::SourceYearLegacy, YearlyJournalPeriodBasis::TargetYear] {
        if yearly_journal_source_window(period_key, timezone_name, basis).ok() == Some(window) {
            return Ok(basis);
        }
    }
    invalid()
}

pub fn yearly_journal_effective_period_key(
    period_key: &str,
    timezone_name: &str,
    window_start_unix_ms: u64,
    window_end_exclusive_unix_ms: u64,
) -> Result<String, XingshiFormalError> {
    let basis = yearly_journal_period_basis(period_key, timezone_name,
        window_start_unix_ms, window_end_exclusive_unix_ms)?;
    let year = period_key.parse::<i32>().map_err(|_| invalid_error())?
        + if basis == YearlyJournalPeriodBasis::SourceYearLegacy { 1 } else { 0 };
    if !(1..=9999).contains(&year) { return invalid(); }
    Ok(format!("{year:04}"))
}

pub fn yearly_journal_plan_window(
    period_key: &str,
    timezone_name: &str,
    cutoff_end_unix_ms: u64,
    due_at_unix_ms: u64,
) -> Result<(u64, u64), XingshiFormalError> {
    let timezone = timezone_name.parse::<Tz>().map_err(|_| invalid_error())?;
    for basis in [YearlyJournalPeriodBasis::SourceYearLegacy, YearlyJournalPeriodBasis::TargetYear] {
        if let Ok(window) = yearly_journal_source_window(period_key, timezone_name, basis) {
            if window.1 != cutoff_end_unix_ms { continue; }
            let end = Utc.timestamp_millis_opt(to_i64(window.1)?).single()
                .ok_or_else(invalid_error)?.with_timezone(&timezone).date_naive();
            let due = resolve_local_datetime(timezone, end.and_hms_opt(0, 30, 0).ok_or_else(invalid_error)?)?;
            if to_u64(due.timestamp_millis())? == due_at_unix_ms { return Ok(window); }
        }
    }
    invalid()
}

fn formal_memory_window_for_schema(
    schema_version: u32,
    task_kind: FormalTaskKind,
    period_key: &str,
    timezone_name: &str,
) -> Result<(u64, u64), XingshiFormalError> {
    if schema_version == 4 {
        if task_kind != FormalTaskKind::YearlyJournal { return invalid(); }
        yearly_journal_source_window(period_key, timezone_name, YearlyJournalPeriodBasis::TargetYear)
    } else {
        formal_memory_window_for_timezone(task_kind, period_key, timezone_name)
    }
}

fn local_date_window_for_timezone(
    start: NaiveDate,
    end: NaiveDate,
    timezone_name: &str,
) -> Result<(u64, u64), XingshiFormalError> {
    let timezone = timezone_name.parse::<Tz>().map_err(|_| invalid_error())?;
    let start = resolve_local_datetime(
        timezone,
        start.and_hms_opt(0, 0, 0).ok_or_else(invalid_error)?,
    )?;
    let end = resolve_local_datetime(
        timezone,
        end.and_hms_opt(0, 0, 0).ok_or_else(invalid_error)?,
    )?;
    let start = u64::try_from(start.timestamp_millis()).map_err(|_| invalid_error())?;
    let end = u64::try_from(end.timestamp_millis()).map_err(|_| invalid_error())?;
    if end <= start {
        return invalid();
    }
    Ok((start, end))
}

fn validate_host_bundle_fingerprint(
    fingerprint: &HostBundleFingerprint,
) -> Result<(), XingshiFormalError> {
    validate_host_bundle_fingerprint_with_options(fingerprint, true)
}

fn validate_host_bundle_fingerprint_with_options(
    fingerprint: &HostBundleFingerprint,
    validate_memory_bundle: bool,
) -> Result<(), XingshiFormalError> {
    validate_identifier(&fingerprint.run_id)?;
    validate_identifier(&fingerprint.workspace_id)?;
    validate_identifier(&fingerprint.period_key)?;
    validate_period_keys(&fingerprint.source_period_keys)?;
    validate_period_keys(&fingerprint.source_weekly_period_keys)?;
    validate_period_keys(&fingerprint.source_monthly_period_keys)?;
    validate_hash(&fingerprint.coverage_sha256)?;
    if let Some(trigger_run_id) = &fingerprint.trigger_run_id {
        validate_identifier(trigger_run_id)?;
    }
    if let Some(prior_month_period_key) = &fingerprint.prior_month_period_key {
        validate_identifier(prior_month_period_key)?;
    }
    if !matches!(fingerprint.schema_version, 1 | 2 | 3)
        || (fingerprint.schema_version == 3 && fingerprint.task_kind != FormalTaskKind::YearlyJournal)
        || !matches!(
            fingerprint.task_kind,
            FormalTaskKind::MonthlyJournal | FormalTaskKind::YearlyJournal
        )
        || fingerprint.journals.len() > MAX_BUSINESS_JOURNALS
        || fingerprint.commit_receipts.len() > MAX_COMMIT_REFS
        || fingerprint.run_receipts.len() > MAX_COMMIT_REFS
    {
        return invalid();
    }
    match fingerprint.schema_version {
        1 => {
            if fingerprint
                .formal_memory_source_fingerprint_sha256
                .is_some()
                || fingerprint.formal_memory_source_bundle.is_some()
            {
                return invalid();
            }
        }
        2 | 3 => {
            let memory_bundle = fingerprint
                .formal_memory_source_bundle
                .as_deref()
                .ok_or_else(invalid_error)?;
            if validate_memory_bundle {
                validate_formal_memory_bundle(memory_bundle)?;
            }
            if fingerprint
                .formal_memory_source_fingerprint_sha256
                .as_deref()
                != Some(memory_bundle.source_fingerprint_sha256.as_str())
                || memory_bundle.run_id != fingerprint.run_id
                || memory_bundle.workspace_id != fingerprint.workspace_id
                || memory_bundle.task_kind != fingerprint.task_kind
                || memory_bundle.period_key != fingerprint.period_key
                || memory_bundle.target_journal_binding != fingerprint.target_journal_binding
                || memory_bundle.schema_version != if fingerprint.schema_version == 3 { 4 } else { 3 }
            {
                return invalid();
            }
        }
        _ => unreachable!(),
    }
    if fingerprint.coverage_sha256
        != host_business_source_coverage_sha256_for_version(
            if fingerprint.schema_version == 3 { 2 } else { 1 },
            fingerprint.task_kind,
            &fingerprint.period_key,
            &fingerprint.source_period_keys,
            &fingerprint.source_weekly_period_keys,
            &fingerprint.source_monthly_period_keys,
        )?
    {
        return invalid();
    }
    let (expected_sources, allowed_journal_kinds, prior_receipt_count) = match fingerprint.task_kind
    {
        FormalTaskKind::MonthlyJournal => {
            if fingerprint.source_period_keys.len() > 6
                || !fingerprint.source_weekly_period_keys.is_empty()
                || !fingerprint.source_monthly_period_keys.is_empty()
                || fingerprint.trigger_run_id.is_some()
            {
                return invalid();
            }
            let prior_receipt_count = if fingerprint.prior_month_period_key.is_some() {
                1
            } else {
                if fingerprint.prior_month_journal.is_some() {
                    return invalid();
                }
                0
            };
            let expected_sources = fingerprint
                .source_period_keys
                .iter()
                .cloned()
                .map(|period_key| (FormalTaskKind::WeeklyJournal, period_key))
                .collect::<Vec<_>>();
            (
                expected_sources,
                vec![HostBusinessJournalKind::Weekly],
                prior_receipt_count,
            )
        }
        FormalTaskKind::YearlyJournal => {
            if !fingerprint.source_period_keys.is_empty()
                || !fingerprint.source_weekly_period_keys.is_empty()
                || !validate_yearly_source_periods(
                    &yearly_source_year_key(&fingerprint.period_key, fingerprint.schema_version == 3)?,
                    &fingerprint.source_monthly_period_keys,
                )
                || fingerprint.trigger_run_id.is_some()
                || fingerprint.prior_month_period_key.is_some()
                || fingerprint.prior_month_journal.is_some()
            {
                return invalid();
            }
            let expected_sources = fingerprint
                .source_monthly_period_keys
                .iter()
                .cloned()
                .map(|period_key| (FormalTaskKind::MonthlyJournal, period_key))
                .collect::<Vec<_>>();
            (
                expected_sources,
                vec![HostBusinessJournalKind::Monthly],
                0_usize,
            )
        }
        FormalTaskKind::WeeklyJournal
        | FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization
        | FormalTaskKind::MonthlyBackup => return invalid(),
    };
    let mut journal_ids = BTreeSet::new();
    let mut journal_origin_run_ids = BTreeSet::new();
    for journal in &fingerprint.journals {
        validate_host_business_journal(journal)?;
        if !allowed_journal_kinds.contains(&journal.kind)
            || journal.revision == 0
            || !journal_ids.insert(journal.journal_id.as_str())
            || !journal_origin_run_ids.insert(journal.origin_run_id.as_str())
        {
            return invalid();
        }
    }
    if !fingerprint.journals.windows(2).all(|values| {
        (
            business_journal_kind_sort_key(values[0].kind),
            &values[0].period_start,
            &values[0].journal_id,
        ) < (
            business_journal_kind_sort_key(values[1].kind),
            &values[1].period_start,
            &values[1].journal_id,
        )
    }) {
        return invalid();
    }
    if let Some(prior_month_journal) = &fingerprint.prior_month_journal {
        validate_host_business_journal(prior_month_journal)?;
        if prior_month_journal.kind != HostBusinessJournalKind::Monthly {
            return invalid();
        }
    }
    let expected_run_receipt_count = expected_sources
        .len()
        .checked_add(prior_receipt_count)
        .ok_or_else(invalid_error)?;
    if fingerprint.run_receipts.len() != expected_run_receipt_count
        || !fingerprint
            .run_receipts
            .windows(2)
            .all(|values| values[0].run_id < values[1].run_id)
    {
        return invalid();
    }
    let mut receipt_ids = BTreeSet::new();
    let mut run_ids = BTreeSet::new();
    for receipt in &fingerprint.run_receipts {
        validate_identifier(&receipt.receipt_id)?;
        validate_identifier(&receipt.run_id)?;
        validate_identifier(&receipt.period_key)?;
        validate_hash(&receipt.result_sha256)?;
        if !matches!(
            receipt.status,
            FormalRunStatus::Completed | FormalRunStatus::CompletedNoop
        ) || receipt.completed_at_unix_ms == 0
            || !receipt_ids.insert(receipt.receipt_id.as_str())
            || !run_ids.insert(receipt.run_id.as_str())
        {
            return invalid();
        }
    }
    if fingerprint
        .trigger_run_id
        .as_ref()
        .is_some_and(|trigger| run_ids.contains(trigger.as_str()))
    {
        return invalid();
    }
    for (expected_task_kind, source_period_key) in &expected_sources {
        let matching = fingerprint
            .run_receipts
            .iter()
            .filter(|receipt| {
                receipt.task_kind == *expected_task_kind && receipt.period_key == *source_period_key
            })
            .collect::<Vec<_>>();
        if matching.len() != 1 {
            return invalid();
        }
        let receipt = matching[0];
        let journal_count = fingerprint
            .journals
            .iter()
            .filter(|journal| journal.origin_run_id == receipt.run_id)
            .count();
        let expected_journal_kind = match expected_task_kind {
            FormalTaskKind::WeeklyJournal => HostBusinessJournalKind::Weekly,
            FormalTaskKind::MonthlyJournal => HostBusinessJournalKind::Monthly,
            FormalTaskKind::YearlyJournal
            | FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
            | FormalTaskKind::MonthlyBackup => return invalid(),
        };
        if fingerprint
            .journals
            .iter()
            .filter(|journal| journal.origin_run_id == receipt.run_id)
            .any(|journal| journal.kind != expected_journal_kind)
        {
            return invalid();
        }
        if (receipt.status == FormalRunStatus::Completed && journal_count != 1)
            || (receipt.status == FormalRunStatus::CompletedNoop && journal_count != 0)
        {
            return invalid();
        }
    }
    if let Some(prior_month_period_key) = &fingerprint.prior_month_period_key {
        let matching = fingerprint
            .run_receipts
            .iter()
            .filter(|receipt| {
                receipt.task_kind == FormalTaskKind::MonthlyJournal
                    && receipt.period_key == *prior_month_period_key
            })
            .collect::<Vec<_>>();
        if matching.len() != 1 {
            return invalid();
        }
        let receipt = matching[0];
        match (&fingerprint.prior_month_journal, receipt.status) {
            (Some(journal), FormalRunStatus::Completed)
                if journal.origin_run_id == receipt.run_id => {}
            (None, FormalRunStatus::CompletedNoop) => {}
            _ => return invalid(),
        }
    }
    if fingerprint
        .journals
        .iter()
        .any(|journal| !run_ids.contains(journal.origin_run_id.as_str()))
        || fingerprint
            .prior_month_journal
            .as_ref()
            .is_some_and(|journal| !run_ids.contains(journal.origin_run_id.as_str()))
    {
        return invalid();
    }
    let mut commit_ids = BTreeSet::new();
    let mut commits_by_run = std::collections::BTreeMap::<&str, usize>::new();
    for commit in &fingerprint.commit_receipts {
        validate_identifier(&commit.commit_id)?;
        validate_identifier(&commit.run_id)?;
        validate_identifier(&commit.step_id)?;
        validate_hash(&commit.output_sha256)?;
        validate_hash(&commit.commit_sha256)?;
        if !commit_ids.insert(commit.commit_id.as_str())
            || !run_ids.contains(commit.run_id.as_str())
        {
            return invalid();
        }
        *commits_by_run.entry(commit.run_id.as_str()).or_default() += 1;
    }
    if !fingerprint
        .commit_receipts
        .windows(2)
        .all(|values| values[0].commit_id < values[1].commit_id)
    {
        return invalid();
    }
    for receipt in &fingerprint.run_receipts {
        let count = commits_by_run
            .get(receipt.run_id.as_str())
            .copied()
            .unwrap_or(0);
        if (receipt.status == FormalRunStatus::Completed && count != 1)
            || (receipt.status == FormalRunStatus::CompletedNoop && count != 0)
        {
            return invalid();
        }
    }
    Ok(())
}

fn validate_host_business_journal(
    journal: &HostBusinessJournalSnapshot,
) -> Result<(), XingshiFormalError> {
    validate_identifier(&journal.journal_id)?;
    validate_identifier(&journal.period_start)?;
    validate_identifier(&journal.period_end)?;
    validate_identifier(&journal.origin_run_id)?;
    validate_text(&journal.title, false, 2_048)?;
    validate_text(&journal.content, false, MAX_TEXT_BYTES)?;
    if journal.revision == 0
        || journal.source_refs.len() > MAX_JOURNAL_SOURCE_REFS
        || !journal
            .source_refs
            .windows(2)
            .all(|values| values[0] < values[1])
    {
        return invalid();
    }
    for source_ref in &journal.source_refs {
        validate_memory_id_or_alias(source_ref)?;
    }
    match journal.kind {
        HostBusinessJournalKind::Weekly => {
            if journal.last_month_plan_review.is_some() || journal.new_month_plan.is_some() {
                return invalid();
            }
        }
        HostBusinessJournalKind::Monthly => {
            if let Some(review) = journal.last_month_plan_review.as_deref() {
                validate_text(review, false, MAX_TEXT_BYTES)?;
            }
            if let Some(plan) = journal.new_month_plan.as_deref() {
                validate_text(plan, false, MAX_TEXT_BYTES)?;
            }
        }
    }
    Ok(())
}

fn validate_prepare_request(
    request: &FormalPrepareRequest,
    validate_request_sources: bool,
) -> Result<(), XingshiFormalError> {
    validate_identifier(&request.run_id)?;
    validate_identifier(&request.workspace_id)?;
    validate_identifier(&request.period_key)?;
    validate_identifier(&request.timezone_name)?;
    validate_identifier(&request.graph_id)?;
    validate_hash(&request.graph_hash)?;
    validate_hash(&request.prompt_bundle_hash)?;
    if let Some(source_fingerprint_sha256) = &request.source_fingerprint_sha256 {
        validate_hash(source_fingerprint_sha256)?;
    }
    if let Some(supersedes_run_id) = &request.supersedes_run_id {
        validate_identifier(supersedes_run_id)?;
    }
    validate_target_journal_binding(
        &request.target_journal_binding,
        &request.workspace_id,
        request.task_kind,
        &request.period_key,
    )?;
    if frozen_model_route(&request.route)? != request.route {
        return invalid();
    }
    if request.schema_version != 1
        || request.window_start_unix_ms == 0
        || request.window_end_exclusive_unix_ms <= request.window_start_unix_ms
        || request.binding_version == 0
        || request.output_contract_version == 0
        || !request.route.is_object()
    {
        return invalid();
    }
    match (
        request.task_kind,
        &request.host_business_bundle,
        &request.formal_memory_source_bundle,
    ) {
        (
            FormalTaskKind::WeeklyJournal
            | FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization,
            None,
            Some(formal_memory_bundle),
        ) => {
            if request.generation.is_none() || request.source_fingerprint_sha256.is_none() {
                return invalid();
            }
            if (request.supersedes_run_id.is_none()) != (request.supersession_kind.is_none()) {
                return invalid();
            }
            validate_identifier(&formal_memory_bundle.bundle_id)?;
            validate_hash(&formal_memory_bundle.bundle_sha256)?;
            if validate_request_sources {
                validate_formal_memory_bundle(&formal_memory_bundle.frozen_bundle)?;
            }
            let frozen = &formal_memory_bundle.frozen_bundle;
            let (expected_start, expected_end) = formal_memory_window_for_timezone(
                request.task_kind,
                &request.period_key,
                &request.timezone_name,
            )?;
            if formal_memory_bundle.bundle_id != frozen.bundle_id
                || formal_memory_bundle.bundle_sha256 != frozen.bundle_sha256
                || frozen.run_id != request.run_id
                || frozen.workspace_id != request.workspace_id
                || frozen.task_kind != request.task_kind
                || frozen.period_key != request.period_key
                || frozen.timezone_name != request.timezone_name
                || frozen.window_start_unix_ms != request.window_start_unix_ms
                || frozen.window_end_exclusive_unix_ms != request.window_end_exclusive_unix_ms
                || frozen.window_start_unix_ms != expected_start
                || frozen.window_end_exclusive_unix_ms != expected_end
                || frozen.source_fingerprint_sha256
                    != request
                        .source_fingerprint_sha256
                        .as_deref()
                        .ok_or_else(invalid_error)?
                || frozen.target_journal_binding != request.target_journal_binding
            {
                return invalid();
            }
        }
        (
            FormalTaskKind::MonthlyJournal | FormalTaskKind::YearlyJournal,
            Some(host_business_bundle),
            None,
        ) => {
            if request.generation.is_none() || request.source_fingerprint_sha256.is_none() {
                return invalid();
            }
            if (request.supersedes_run_id.is_none()) != (request.supersession_kind.is_none()) {
                return invalid();
            }
            validate_identifier(&host_business_bundle.bundle_id)?;
            validate_hash(&host_business_bundle.bundle_sha256)?;
            if validate_request_sources {
                validate_host_business_bundle(&host_business_bundle.frozen_bundle)?;
            }
            if request.task_kind == FormalTaskKind::YearlyJournal {
                let bundle = &host_business_bundle.frozen_bundle;
                let expected = yearly_journal_source_window(&request.period_key, &request.timezone_name,
                    if bundle.schema_version == 3 { YearlyJournalPeriodBasis::TargetYear }
                    else { YearlyJournalPeriodBasis::SourceYearLegacy })?;
                if expected != (request.window_start_unix_ms, request.window_end_exclusive_unix_ms)
                    || bundle.formal_memory_source_bundle.as_deref().is_some_and(|memory| {
                        memory.timezone_name != request.timezone_name
                            || memory.window_start_unix_ms != request.window_start_unix_ms
                            || memory.window_end_exclusive_unix_ms != request.window_end_exclusive_unix_ms
                    })
                { return invalid(); }
            }
            if host_business_bundle.bundle_id != host_business_bundle.frozen_bundle.bundle_id
                || host_business_bundle.bundle_sha256
                    != host_business_bundle.frozen_bundle.bundle_sha256
                || host_business_bundle.frozen_bundle.run_id != request.run_id
                || host_business_bundle.frozen_bundle.workspace_id != request.workspace_id
                || host_business_bundle.frozen_bundle.task_kind != request.task_kind
                || host_business_bundle.frozen_bundle.period_key != request.period_key
                || host_business_bundle.frozen_bundle.source_fingerprint_sha256
                    != request
                        .source_fingerprint_sha256
                        .as_deref()
                        .ok_or_else(invalid_error)?
                || host_business_bundle.frozen_bundle.target_journal_binding
                    != request.target_journal_binding
            {
                return invalid();
            }
        }
        _ => return invalid(),
    }
    Ok(())
}

fn weekly_window_for_timezone(
    period_key: &str,
    timezone_name: &str,
) -> Result<(u64, u64), XingshiFormalError> {
    let (year, week) = period_key.split_once("-W").ok_or_else(invalid_error)?;
    let year = year.parse::<i32>().map_err(|_| invalid_error())?;
    let week = week.parse::<u32>().map_err(|_| invalid_error())?;
    let monday = NaiveDate::from_isoywd_opt(year, week, Weekday::Mon).ok_or_else(invalid_error)?;
    let next_monday = monday
        .checked_add_signed(chrono::Duration::days(7))
        .ok_or_else(invalid_error)?;
    let timezone = timezone_name.parse::<Tz>().map_err(|_| invalid_error())?;
    let local_start = resolve_local_datetime(
        timezone,
        monday.and_hms_opt(0, 0, 0).ok_or_else(invalid_error)?,
    )?;
    let local_end = resolve_local_datetime(
        timezone,
        next_monday.and_hms_opt(0, 0, 0).ok_or_else(invalid_error)?,
    )?;
    let start = u64::try_from(local_start.timestamp_millis()).map_err(|_| invalid_error())?;
    let end = u64::try_from(local_end.timestamp_millis()).map_err(|_| invalid_error())?;
    if end <= start {
        return invalid();
    }
    Ok((start, end))
}

pub(crate) fn resolve_local_datetime(
    timezone: Tz,
    local: NaiveDateTime,
) -> Result<chrono::DateTime<Tz>, XingshiFormalError> {
    match timezone.from_local_datetime(&local) {
        LocalResult::Single(value) => Ok(value),
        LocalResult::Ambiguous(first, second) => {
            if first.timestamp_millis() <= second.timestamp_millis() {
                Ok(first)
            } else {
                Ok(second)
            }
        }
        LocalResult::None => {
            let prior_offset = (1_i64..=48 * 60)
                .find_map(|minutes| {
                    let probe = local - chrono::Duration::minutes(minutes);
                    match timezone.from_local_datetime(&probe) {
                        LocalResult::Single(value) => Some(value.offset().fix()),
                        LocalResult::Ambiguous(first, second) => {
                            let value = if first.timestamp_millis() <= second.timestamp_millis() {
                                first
                            } else {
                                second
                            };
                            Some(value.offset().fix())
                        }
                        LocalResult::None => None,
                    }
                })
                .ok_or_else(invalid_error)?;
            let utc = local - chrono::Duration::seconds(i64::from(prior_offset.local_minus_utc()));
            Ok(Utc.from_utc_datetime(&utc).with_timezone(&timezone))
        }
    }
}

pub fn sidecar_manifest_receipt_sha256(
    receipt: &SidecarManifestReceipt,
) -> Result<String, XingshiFormalError> {
    canonical_sha256(&(
        receipt.schema_version,
        &receipt.run_id,
        &receipt.period_key,
        &receipt.source_fingerprint_sha256,
        &receipt.target_journal_binding,
        &receipt.manifest_ref,
        &receipt.manifest_sha256,
        &receipt.reading_view,
    ))
}

pub fn restricted_reading_view_receipt_sha256(
    receipt: &RestrictedReadingViewReceipt,
) -> Result<String, XingshiFormalError> {
    canonical_sha256(&json!({
        "schema_version": receipt.schema_version,
        "projection_policy_id": receipt.projection_policy_id,
        "input_ref": receipt.input_ref,
        "input_sha256": receipt.input_sha256,
        "projection_ref": receipt.projection_ref,
        "projection_sha256": receipt.projection_sha256,
        "fragment_max_bytes": receipt.fragment_max_bytes,
        "batches": receipt.batches,
        "allowed_source_refs": receipt.allowed_source_refs,
        "total_chars": receipt.total_chars,
        "non_tool_chars": receipt.non_tool_chars,
        "tool_chars": receipt.tool_chars,
        "tool_activity_present": receipt.tool_activity_present,
        "tool_chain_count": receipt.tool_chain_count,
        "suppressed_chain_count": receipt.suppressed_chain_count,
        "tool_record_count": receipt.tool_record_count,
        "suppressed_tool_record_count": receipt.suppressed_tool_record_count,
        "tool_ratio_micros": receipt.tool_ratio_micros,
        "target_ratio_micros": receipt.target_ratio_micros,
        "hard_limit_ratio_micros": receipt.hard_limit_ratio_micros,
    }))
}

fn row_to_business_journal(
    row: &Row,
    kind: HostBusinessJournalKind,
) -> Result<HostBusinessJournalSnapshot, XingshiFormalError> {
    Ok(HostBusinessJournalSnapshot {
        kind,
        journal_id: row.get("journal_id"),
        title: row.get("title"),
        content: row.get("content"),
        period_start: row.get("period_start"),
        period_end: row.get("period_end"),
        last_month_plan_review: row.get("last_month_plan_review"),
        new_month_plan: row.get("new_month_plan"),
        source_refs: serde_json::from_str(row.get("source_refs_json_text"))
            .map_err(|_| integrity_error())?,
        origin_run_id: row.get("origin_run_id"),
        revision: to_u64(row.get("revision"))?,
    })
}

fn row_to_commit_ref(row: &Row) -> Result<HostCommitReceiptRef, XingshiFormalError> {
    Ok(HostCommitReceiptRef {
        commit_id: row.get("commit_id"),
        run_id: row.get("run_id"),
        step_id: row.get("step_id"),
        output_sha256: row.get("output_sha256"),
        commit_sha256: row.get("commit_sha256"),
    })
}

fn row_to_host_run_receipt(row: &Row) -> Result<HostRunReceiptRef, XingshiFormalError> {
    Ok(HostRunReceiptRef {
        receipt_id: row.get("receipt_id"),
        run_id: row.get("run_id"),
        task_kind: FormalTaskKind::parse(row.get("task_kind"))?,
        period_key: row.get("period_key"),
        status: FormalRunStatus::parse(row.get("status"))?,
        result_sha256: row.get("result_sha256"),
        completed_at_unix_ms: to_u64(row.get("completed_at_unix_ms"))?,
    })
}

fn validate_period_keys(period_keys: &[String]) -> Result<(), XingshiFormalError> {
    if !period_keys.windows(2).all(|values| values[0] < values[1]) {
        return invalid();
    }
    for period_key in period_keys {
        validate_identifier(period_key)?;
    }
    Ok(())
}

fn validate_frozen_source_runs(
    rows: &[Row],
    expected_period_keys: &[String],
) -> Result<(), XingshiFormalError> {
    if rows.len() != expected_period_keys.len()
        || rows
            .iter()
            .zip(expected_period_keys)
            .any(|(row, expected_period_key)| {
                row.get::<_, String>("period_key") != *expected_period_key
                    || !matches!(
                        row.get::<_, String>("status").as_str(),
                        "completed" | "completed_noop"
                    )
            })
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    Ok(())
}

fn business_journal_kind_sort_key(kind: HostBusinessJournalKind) -> u8 {
    match kind {
        HostBusinessJournalKind::Monthly => 0,
        HostBusinessJournalKind::Weekly => 1,
    }
}

fn validate_yearly_source_periods(year_key: &str, period_keys: &[String]) -> bool {
    if year_key.len() != 4
        || !year_key.bytes().all(|byte| byte.is_ascii_digit())
        || period_keys.len() > 12
    {
        return false;
    }
    if period_keys.is_empty() {
        return true;
    }
    let months = period_keys
        .iter()
        .map(|period_key| {
            let (year, month) = period_key.split_once('-')?;
            if year != year_key
                || month.len() != 2
                || !month.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            let month = month.parse::<u32>().ok()?;
            (1..=12).contains(&month).then_some(month)
        })
        .collect::<Option<Vec<_>>>();
    let Some(months) = months else {
        return false;
    };
    months.windows(2).all(|pair| pair[1] > pair[0])
}

fn source_freeze_storage(error: postgres::Error, stage: &'static str) -> XingshiFormalError {
    crate::model::formal_payload_storage_error(&error)
        .unwrap_or_else(|| source_freeze_storage_classification(error.code().map(|code| code.code()), error.is_closed()))
        .at_diagnostic_stage(stage)
}

fn source_freeze_storage_classification(sqlstate: Option<&str>, connection_closed: bool) -> XingshiFormalError {
    // SQLSTATE 57014 means query cancellation, not proof of a particular timeout or cancelling actor.
    let code = match sqlstate {
        Some("57014") => "xingshi.formal.storage_query_cancelled",
        Some("55P03") => "xingshi.formal.storage_lock_unavailable",
        Some("40P01") => "xingshi.formal.storage_deadlock",
        Some("40001") => "xingshi.formal.storage_serialization_failure",
        _ if connection_closed => "xingshi.formal.storage_connection_closed",
        _ => "xingshi.formal.storage_unavailable",
    };
    XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::StorageUnavailable, code)
}

fn storage(error: postgres::Error) -> XingshiFormalError {
    crate::model::formal_payload_storage_error(&error)
        .unwrap_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable))
}

fn invalid<T>() -> Result<T, XingshiFormalError> {
    Err(invalid_error())
}

fn invalid_error() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)
}

fn integrity_error() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
}

fn not_found_error() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::NotFound)
}

#[cfg(test)]
#[path = "source_date_tests.rs"]
mod date_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_freeze_diagnostics_classify_only_safe_static_storage_facts() {
        for (sqlstate, closed, expected) in [
            (Some("57014"), false, "xingshi.formal.storage_query_cancelled"),
            (Some("55P03"), false, "xingshi.formal.storage_lock_unavailable"),
            (Some("40P01"), false, "xingshi.formal.storage_deadlock"),
            (Some("40001"), false, "xingshi.formal.storage_serialization_failure"),
            (None, true, "xingshi.formal.storage_connection_closed"),
            (Some("08006"), true, "xingshi.formal.storage_connection_closed"),
            (Some("57014"), true, "xingshi.formal.storage_query_cancelled"),
            (Some("23505"), false, "xingshi.formal.storage_unavailable"),
            (None, false, "xingshi.formal.storage_unavailable"),
            (Some("SELECT private memory or password"), false, "xingshi.formal.storage_unavailable"),
        ] {
            let error = source_freeze_storage_classification(sqlstate, closed)
                .at_diagnostic_stage("source.organizer_input_select")
                .at_diagnostic_stage("source.memory_bundle");
            assert_eq!(error.kind(), XingshiFormalErrorKind::StorageUnavailable);
            assert_eq!(error.diagnostic_code(), expected);
            assert_eq!(error.diagnostic_stage(), Some("source.organizer_input_select"));
            assert!(!format!("{error:?}").contains("private memory or password"));
            assert!(!error.to_string().contains("source.organizer_input_select"));
        }
    }

    #[test]
    fn source_freeze_diagnostics_cover_freeze_storage_without_backend_text() {
        let source = include_str!("source.rs");
        let freeze = source.split_once("    fn freeze_formal_memory_source_bundle_inner(").unwrap().1
            .split_once("pub fn target_journal_binding_sha256(").unwrap().0;
        for stage in ["workspace_lookup", "workspace_lock", "workspace_unlock", "snapshot_begin", "run_lock",
            "snapshot_commit", "manifest_lookup", "m01_watermark", "organizer_watermark", "selected_ids",
            "organizer_input_select", "manifest_insert", "manifest_member_insert", "manifest_member_read"] {
            assert!(freeze.contains(&format!("\"source.{stage}\"")), "{stage}");
        }
        let helper = source.split_once("fn source_freeze_storage(").unwrap().1.split_once("fn storage(").unwrap().0;
        for forbidden in ["error.to_string", "format!", "eprintln!", "Debug", "source()"] {
            assert!(!helper.contains(forbidden), "{forbidden}");
        }
        assert!(helper.contains("formal_payload_storage_error(&error)"));
    }

    #[test]
    fn weekly_target_journal_uses_iso_period_key_across_calendar_year_boundary() {
        let (kind, journal_id, start, end) =
            expected_target_journal(FormalTaskKind::WeeklyJournal, "2025-W01")
                .expect("cross-year weekly target");
        assert_eq!(kind, "weekly");
        assert_eq!(journal_id, "2025-W01");
        assert_eq!(start, "2024-12-30");
        assert_eq!(end, "2025-01-05");
    }

    #[test]
    fn frozen_target_journal_binding_keeps_extended_provenance_bounded() {
        let task_kind = FormalTaskKind::WeeklyJournal;
        let period_key = "2026-W30";
        let (_, journal_id, period_start, period_end) =
            expected_target_journal(task_kind, period_key).expect("target journal");
        let binding_for = |source_refs: Vec<String>| {
            let snapshot = XingshiTargetJournalSnapshot {
                journal_id: journal_id.clone(),
                title: "Current weekly journal".to_owned(),
                content: "Previously committed material.".to_owned(),
                period_start: period_start.clone(),
                period_end: period_end.clone(),
                last_month_plan_review: None,
                new_month_plan: None,
                source_refs,
                origin_run_id: "prior-run".to_owned(),
                revision: 1,
            };
            XingshiTargetJournalBinding {
                journal_id: journal_id.clone(),
                expected_revision: Some(snapshot.revision),
                snapshot_sha256: canonical_sha256(&snapshot).expect("snapshot hash"),
                snapshot: Some(snapshot),
                absence_proof_sha256: None,
            }
        };

        let refs = (0..MAX_JOURNAL_SOURCE_REFS)
            .map(|index| format!("journal-source-{index:04}"))
            .collect();
        assert!(
            validate_target_journal_binding(
                &binding_for(refs),
                "workspace-1",
                task_kind,
                period_key,
            )
            .is_ok()
        );

        let overflowing_refs = (0..=MAX_JOURNAL_SOURCE_REFS)
            .map(|index| format!("journal-source-{index:04}"))
            .collect();
        assert_eq!(
            validate_target_journal_binding(
                &binding_for(overflowing_refs),
                "workspace-1",
                task_kind,
                period_key,
            )
            .expect_err("journal provenance over the host cap")
            .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );
    }

    fn absent_target_binding(
        workspace_id: &str,
        task_kind: FormalTaskKind,
        period_key: &str,
    ) -> XingshiTargetJournalBinding {
        let (_, journal_id, _, _) = expected_target_journal(task_kind, period_key).expect("target");
        XingshiTargetJournalBinding {
            journal_id: journal_id.clone(),
            expected_revision: None,
            snapshot_sha256: canonical_sha256(&Value::Null).expect("null hash"),
            snapshot: None,
            absence_proof_sha256: Some(
                target_journal_absence_proof_sha256(
                    workspace_id,
                    task_kind,
                    period_key,
                    &journal_id,
                )
                .expect("absence hash"),
            ),
        }
    }

    fn empty_formal_memory_bundle(
        task_kind: FormalTaskKind,
        period_key: &str,
        run_id: &str,
    ) -> FormalMemoryBundleReceipt {
        empty_formal_memory_bundle_for_schema(task_kind, period_key, run_id, 3)
    }

    fn empty_formal_memory_bundle_for_schema(
        task_kind: FormalTaskKind,
        period_key: &str,
        run_id: &str,
        schema_version: u32,
    ) -> FormalMemoryBundleReceipt {
        let period_key = period_key.to_owned();
        let timezone_name = "Asia/Hong_Kong".to_owned();
        let (window_start_unix_ms, window_end_exclusive_unix_ms) =
            formal_memory_window_for_schema(schema_version, task_kind, &period_key, &timezone_name)
                .expect("period window");
        let target_journal_binding = absent_target_binding("workspace-1", task_kind, &period_key);
        let organizer_input_manifest = FormalOrganizerInputManifest {
            m01_cutoff_seq: 0,
            organizer_input_cutoff_seq: 0,
            selection_rule_version: 1,
            members: Vec::new(),
            manifest_sha256: organizer_input_manifest_sha256(0, 0, 1, &[]).expect("manifest hash"),
        };
        let source_fingerprint_sha256 = canonical_sha256(&FormalMemoryBundleSourceFingerprint {
            source_selection: None,
            schema_version,
            workspace_id: "workspace-1".to_owned(),
            task_kind,
            period_key: period_key.clone(),
            timezone_name: timezone_name.clone(),
            window_start_unix_ms,
            window_end_exclusive_unix_ms,
            organizer_input_manifest: organizer_input_manifest.clone(),
        })
        .expect("source fingerprint");
        let bundle_sha256 = canonical_sha256(&FormalMemoryBundleFingerprint {
            source_selection: None,
            schema_version,
            run_id: run_id.to_owned(),
            workspace_id: "workspace-1".to_owned(),
            task_kind,
            period_key: period_key.clone(),
            timezone_name: timezone_name.clone(),
            window_start_unix_ms,
            window_end_exclusive_unix_ms,
            source_fingerprint_sha256: source_fingerprint_sha256.clone(),
            target_journal_binding: target_journal_binding.clone(),
            organizer_input_manifest: organizer_input_manifest.clone(),
        })
        .expect("bundle fingerprint");
        FormalMemoryBundleReceipt {
            source_selection: None,
            schema_version,
            bundle_id: format!(
                "xmbundle_{}",
                sha256_parts(&[run_id, &period_key, &bundle_sha256])
            ),
            run_id: run_id.to_owned(),
            workspace_id: "workspace-1".to_owned(),
            task_kind,
            period_key,
            timezone_name,
            window_start_unix_ms,
            window_end_exclusive_unix_ms,
            source_fingerprint_sha256,
            target_journal_binding,
            organizer_input_manifest,
            bundle_sha256,
        }
    }

    fn weekly_formal_memory_bundle() -> FormalMemoryBundleReceipt {
        empty_formal_memory_bundle(FormalTaskKind::WeeklyJournal, "2026-W30", "run-1")
    }

    fn request() -> FormalPrepareRequest {
        let bundle = weekly_formal_memory_bundle();
        FormalPrepareRequest {
            schema_version: 1,
            run_id: "run-1".to_owned(),
            workspace_id: "workspace-1".to_owned(),
            task_kind: FormalTaskKind::WeeklyJournal,
            period_key: "2026-W30".to_owned(),
            generation: Some(1),
            supersedes_run_id: None,
            supersession_kind: None,
            source_fingerprint_sha256: Some(bundle.source_fingerprint_sha256.clone()),
            timezone_name: bundle.timezone_name.clone(),
            window_start_unix_ms: bundle.window_start_unix_ms,
            window_end_exclusive_unix_ms: bundle.window_end_exclusive_unix_ms,
            graph_id: "default".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: serde_json::json!({
                "channel_id": "process_openai",
                "model_id": "controlled",
                "generation": 1,
            }),
            target_journal_binding: bundle.target_journal_binding.clone(),
            host_business_bundle: None,
            formal_memory_source_bundle: Some(FormalPrepareMemoryBundle {
                bundle_id: bundle.bundle_id.clone(),
                bundle_sha256: bundle.bundle_sha256.clone(),
                frozen_bundle: bundle,
            }),
        }
    }

    #[test]
    fn current_formal_memory_prepare_rejects_timezone_mismatch() {
        let prepare = request();
        assert!(validate_prepare_request(&prepare, true).is_ok());
        let (dst_start, dst_end) =
            weekly_window_for_timezone("2026-W10", "America/New_York").expect("DST week");
        assert_eq!(dst_end - dst_start, 167 * 60 * 60 * 1_000);
        let new_york = "America/New_York".parse::<Tz>().expect("timezone");
        let nonexistent = NaiveDate::from_ymd_opt(2026, 3, 8)
            .expect("date")
            .and_hms_opt(2, 30, 0)
            .expect("time");
        assert_eq!(
            resolve_local_datetime(new_york, nonexistent)
                .expect("nonexistent local time")
                .with_timezone(&Utc)
                .naive_utc(),
            NaiveDate::from_ymd_opt(2026, 3, 8)
                .expect("date")
                .and_hms_opt(7, 30, 0)
                .expect("time")
        );
        let ambiguous = NaiveDate::from_ymd_opt(2026, 11, 1)
            .expect("date")
            .and_hms_opt(1, 30, 0)
            .expect("time");
        assert_eq!(
            resolve_local_datetime(new_york, ambiguous)
                .expect("ambiguous local time")
                .with_timezone(&Utc)
                .naive_utc(),
            NaiveDate::from_ymd_opt(2026, 11, 1)
                .expect("date")
                .and_hms_opt(5, 30, 0)
                .expect("time")
        );
        let mut mismatched_prepare = prepare.clone();
        mismatched_prepare.timezone_name = "UTC".to_owned();
        assert!(validate_prepare_request(&mismatched_prepare, true).is_err());
    }

    fn seal_bundle(mut receipt: HostBusinessBundleReceipt) -> HostBusinessBundleReceipt {
        receipt.coverage_sha256 = host_business_source_coverage_sha256_for_version(
            if receipt.schema_version == 3 { 2 } else { 1 },
            receipt.task_kind,
            &receipt.period_key,
            &receipt.source_period_keys,
            &receipt.source_weekly_period_keys,
            &receipt.source_monthly_period_keys,
        )
        .expect("coverage hash");
        let source_fingerprint = HostBusinessSourceFingerprint {
            source_selection: None,
            schema_version: receipt.schema_version,
            workspace_id: receipt.workspace_id.clone(),
            task_kind: receipt.task_kind,
            period_key: receipt.period_key.clone(),
            formal_memory_source_fingerprint_sha256: receipt
                .formal_memory_source_fingerprint_sha256
                .clone(),
            source_period_keys: receipt.source_period_keys.clone(),
            source_weekly_period_keys: receipt.source_weekly_period_keys.clone(),
            source_monthly_period_keys: receipt.source_monthly_period_keys.clone(),
            coverage_sha256: receipt.coverage_sha256.clone(),
            trigger_run_id: receipt.trigger_run_id.clone(),
            prior_month_period_key: receipt.prior_month_period_key.clone(),
            prior_month_journal: receipt.prior_month_journal.clone(),
            journals: receipt.journals.clone(),
            commit_receipts: receipt.commit_receipts.clone(),
            run_receipts: receipt.run_receipts.clone(),
        };
        receipt.source_fingerprint_sha256 =
            canonical_sha256(&source_fingerprint).expect("source fingerprint");
        let fingerprint = HostBundleFingerprint {
            source_selection: None,
            schema_version: receipt.schema_version,
            run_id: receipt.run_id.clone(),
            workspace_id: receipt.workspace_id.clone(),
            task_kind: receipt.task_kind,
            period_key: receipt.period_key.clone(),
            source_fingerprint_sha256: receipt.source_fingerprint_sha256.clone(),
            formal_memory_source_fingerprint_sha256: receipt
                .formal_memory_source_fingerprint_sha256
                .clone(),
            formal_memory_source_bundle: receipt.formal_memory_source_bundle.clone(),
            source_period_keys: receipt.source_period_keys.clone(),
            source_weekly_period_keys: receipt.source_weekly_period_keys.clone(),
            source_monthly_period_keys: receipt.source_monthly_period_keys.clone(),
            coverage_sha256: receipt.coverage_sha256.clone(),
            trigger_run_id: receipt.trigger_run_id.clone(),
            prior_month_period_key: receipt.prior_month_period_key.clone(),
            prior_month_journal: receipt.prior_month_journal.clone(),
            target_journal_binding: receipt.target_journal_binding.clone(),
            journals: receipt.journals.clone(),
            commit_receipts: receipt.commit_receipts.clone(),
            run_receipts: receipt.run_receipts.clone(),
        };
        receipt.bundle_sha256 = canonical_sha256(&fingerprint).expect("bundle hash");
        receipt.bundle_id = format!(
            "xbundle_{}",
            sha256_parts(&[&receipt.run_id, &receipt.period_key, &receipt.bundle_sha256,])
        );
        receipt
    }

    fn monthly_bundle() -> HostBusinessBundleReceipt {
        seal_bundle(HostBusinessBundleReceipt {
            source_selection: None,
            schema_version: 1,
            bundle_id: String::new(),
            run_id: "monthly-run".to_owned(),
            workspace_id: "workspace-1".to_owned(),
            task_kind: FormalTaskKind::MonthlyJournal,
            period_key: "2026-07".to_owned(),
            source_fingerprint_sha256: String::new(),
            formal_memory_source_fingerprint_sha256: None,
            formal_memory_source_bundle: None,
            source_period_keys: vec!["2026-W27".to_owned()],
            source_weekly_period_keys: vec![],
            source_monthly_period_keys: vec![],
            coverage_sha256: String::new(),
            trigger_run_id: None,
            prior_month_period_key: Some("2026-06".to_owned()),
            prior_month_journal: Some(HostBusinessJournalSnapshot {
                kind: HostBusinessJournalKind::Monthly,
                journal_id: "monthly-journal-prior".to_owned(),
                title: "June".to_owned(),
                content: "June summary".to_owned(),
                period_start: "2026-06-01".to_owned(),
                period_end: "2026-07-01".to_owned(),
                last_month_plan_review: None,
                new_month_plan: Some("July plan".to_owned()),
                source_refs: vec!["memory-prior".to_owned()],
                origin_run_id: "prior-run".to_owned(),
                revision: 1,
            }),
            target_journal_binding: absent_target_binding(
                "workspace-1",
                FormalTaskKind::MonthlyJournal,
                "2026-07",
            ),
            journals: vec![HostBusinessJournalSnapshot {
                kind: HostBusinessJournalKind::Weekly,
                journal_id: "weekly-journal-27".to_owned(),
                title: "Week 27".to_owned(),
                content: "Weekly summary".to_owned(),
                period_start: "2026-06-29".to_owned(),
                period_end: "2026-07-06".to_owned(),
                last_month_plan_review: None,
                new_month_plan: None,
                source_refs: vec!["memory-weekly".to_owned()],
                origin_run_id: "weekly-run".to_owned(),
                revision: 1,
            }],
            commit_receipts: vec![
                HostCommitReceiptRef {
                    commit_id: "commit-prior".to_owned(),
                    run_id: "prior-run".to_owned(),
                    step_id: "04-cognition-proposal".to_owned(),
                    output_sha256: "1".repeat(64),
                    commit_sha256: "2".repeat(64),
                },
                HostCommitReceiptRef {
                    commit_id: "commit-weekly".to_owned(),
                    run_id: "weekly-run".to_owned(),
                    step_id: "04-cognition-proposal".to_owned(),
                    output_sha256: "3".repeat(64),
                    commit_sha256: "4".repeat(64),
                },
            ],
            run_receipts: vec![
                HostRunReceiptRef {
                    receipt_id: "receipt-prior".to_owned(),
                    run_id: "prior-run".to_owned(),
                    task_kind: FormalTaskKind::MonthlyJournal,
                    period_key: "2026-06".to_owned(),
                    status: FormalRunStatus::Completed,
                    result_sha256: "5".repeat(64),
                    completed_at_unix_ms: 10,
                },
                HostRunReceiptRef {
                    receipt_id: "receipt-weekly".to_owned(),
                    run_id: "weekly-run".to_owned(),
                    task_kind: FormalTaskKind::WeeklyJournal,
                    period_key: "2026-W27".to_owned(),
                    status: FormalRunStatus::Completed,
                    result_sha256: "6".repeat(64),
                    completed_at_unix_ms: 11,
                },
            ],
            bundle_sha256: String::new(),
        })
    }

    #[test]
    fn period_reflection_bundle_v2_binds_the_concrete_memory_freeze() {
        let memory_bundle =
            empty_formal_memory_bundle(FormalTaskKind::MonthlyJournal, "2026-07", "monthly-run");
        let mut bundle = monthly_bundle();
        bundle.source_period_keys.clear();
        bundle.prior_month_period_key = None;
        bundle.prior_month_journal = None;
        bundle.journals.clear();
        bundle.commit_receipts.clear();
        bundle.run_receipts.clear();
        bundle.schema_version = 2;
        bundle.formal_memory_source_fingerprint_sha256 =
            Some(memory_bundle.source_fingerprint_sha256.clone());
        bundle.formal_memory_source_bundle = Some(Box::new(memory_bundle.clone()));
        bundle = seal_bundle(bundle);

        validate_host_business_bundle(&bundle)
            .expect("period reflection accepts its bound concrete-memory freeze");
        let run = FormalRunRecord {
            source_selection: None,
            run_id: bundle.run_id.clone(),
            job_id: "monthly-job".to_owned(),
            workspace_id: bundle.workspace_id.clone(),
            task_kind: bundle.task_kind,
            period_key: bundle.period_key.clone(),
            generation: 1,
            supersedes_run_id: None,
            supersession_kind: None,
            trigger_kind: "scheduled".to_owned(),
            status: FormalRunStatus::Running,
            timezone_name: memory_bundle.timezone_name.clone(),
            window_start_unix_ms: memory_bundle.window_start_unix_ms,
            window_end_exclusive_unix_ms: memory_bundle.window_end_exclusive_unix_ms,
            graph_id: "default".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({
                "kind": "model",
                "channel_id": "process_openai",
                "model_id": "controlled",
                "generation": 1,
            }),
            source_manifest_sha256: None,
            source_fingerprint_sha256: None,
            error_code: None,
            revision: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        };
        FormalPrepareRequest::for_host_business_bundle(&run, &bundle)
            .expect("scheduled reflection accepts empty upstream and memory sets");

        let mut wrong_window = run;
        wrong_window.window_end_exclusive_unix_ms -= 1;
        assert!(FormalPrepareRequest::for_host_business_bundle(&wrong_window, &bundle).is_err());

        let mut detached = bundle;
        detached.formal_memory_source_bundle = None;
        detached = seal_bundle(detached);
        assert!(validate_host_business_bundle(&detached).is_err());
    }

    #[test]
    fn monthly_source_fingerprint_omits_empty_dual_source_lanes() {
        let fingerprint = HostBusinessSourceFingerprint {
            source_selection: None,
            schema_version: 1,
            workspace_id: "workspace-1".to_owned(),
            task_kind: FormalTaskKind::MonthlyJournal,
            period_key: "2026-07".to_owned(),
            formal_memory_source_fingerprint_sha256: None,
            source_period_keys: vec!["2026-W27".to_owned()],
            source_weekly_period_keys: Vec::new(),
            source_monthly_period_keys: Vec::new(),
            coverage_sha256: "c".repeat(64),
            trigger_run_id: None,
            prior_month_period_key: None,
            prior_month_journal: None,
            journals: Vec::new(),
            commit_receipts: Vec::new(),
            run_receipts: Vec::new(),
        };
        assert_eq!(
            canonical_sha256(&fingerprint).expect("monthly source fingerprint"),
            "1dfa63479d477af283a2741e7e1dd5e7c000c9de5ed77fe5ab30ee045727a8c4"
        );
    }

    #[test]
    fn accepted_prepare_reuses_the_frozen_source_but_still_validates_sidecar_output() {
        let prepare = request();
        let accepted = AcceptedFormalPrepareRequest {
            request: prepare.clone(),
        };
        let mut reading_view = RestrictedReadingViewReceipt {
            schema_version: 2,
            projection_policy_id: P0_READING_VIEW_POLICY_ID.to_owned(),
            input_ref: "manifest-1".to_owned(),
            input_sha256: "c".repeat(64),
            projection_ref: "p0-view-1".to_owned(),
            projection_sha256: "e".repeat(64),
            fragment_max_bytes: MAX_FORMAL_FRAGMENT_BYTES,
            batches: Vec::new(),
            allowed_source_refs: Vec::new(),
            total_chars: 0,
            non_tool_chars: 0,
            tool_chars: 0,
            tool_activity_present: false,
            tool_chain_count: 0,
            suppressed_chain_count: 0,
            tool_record_count: 0,
            suppressed_tool_record_count: 0,
            tool_ratio_micros: 0,
            target_ratio_micros: P0_TOOL_RATIO_TARGET_MICROS,
            hard_limit_ratio_micros: P0_TOOL_RATIO_HARD_LIMIT_MICROS,
            receipt_sha256: String::new(),
        };
        reading_view.receipt_sha256 =
            restricted_reading_view_receipt_sha256(&reading_view).expect("view hash");
        let mut receipt = SidecarManifestReceipt {
            schema_version: 1,
            run_id: prepare.run_id.clone(),
            period_key: prepare.period_key.clone(),
            source_fingerprint_sha256: prepare
                .source_fingerprint_sha256
                .clone()
                .expect("source fingerprint"),
            target_journal_binding: prepare.target_journal_binding.clone(),
            manifest_ref: "manifest-1".to_owned(),
            manifest_sha256: "c".repeat(64),
            reading_view,
            receipt_sha256: String::new(),
        };
        receipt.receipt_sha256 = sidecar_manifest_receipt_sha256(&receipt).expect("receipt hash");
        let external = validate_sidecar_manifest_receipt(&prepare, receipt.clone())
            .expect("external validation")
            .into_receipt();
        let internal =
            validate_sidecar_manifest_receipt_for_accepted_request(&accepted, receipt.clone())
                .expect("accepted validation")
                .into_receipt();
        assert_eq!(external, internal);

        let mut tampered_prepare = prepare;
        tampered_prepare
            .formal_memory_source_bundle
            .as_mut()
            .expect("memory bundle")
            .frozen_bundle
            .organizer_input_manifest
            .manifest_sha256 = "0".repeat(64);
        assert!(validate_sidecar_manifest_receipt(&tampered_prepare, receipt.clone()).is_err());
        let accepted_tampered = AcceptedFormalPrepareRequest {
            request: tampered_prepare,
        };
        assert!(
            validate_sidecar_manifest_receipt_for_accepted_request(
                &accepted_tampered,
                receipt.clone(),
            )
            .is_ok()
        );

        receipt.manifest_sha256 = "0".repeat(64);
        assert!(
            validate_sidecar_manifest_receipt_for_accepted_request(&accepted, receipt).is_err()
        );
    }

    #[test]
    fn sidecar_manifest_receipt_requires_exact_24_kib_utf8_fragments() {
        let prepare = request();
        let mut reading_view = RestrictedReadingViewReceipt {
            schema_version: 2,
            projection_policy_id: P0_READING_VIEW_POLICY_ID.to_owned(),
            input_ref: "manifest-1".to_owned(),
            input_sha256: "c".repeat(64),
            projection_ref: "p0-view-1".to_owned(),
            projection_sha256: "e".repeat(64),
            fragment_max_bytes: MAX_FORMAL_FRAGMENT_BYTES,
            batches: vec![SidecarManifestBatchReceipt {
                ordinal: 1,
                batch_ref: "batch-1".to_owned(),
                batch_sha256: "d".repeat(64),
                stored_bytes: 1_024,
                record_count: 2,
                char_count: 10,
                tier: ReadingViewTier::P0,
                fragments: vec![
                    SourceFragment {
                        record_id: "20260720-100000000+0800-0000000001".to_owned(),
                        fragment_index: 1,
                        fragment_count: 1,
                        char_start: 0,
                        char_end_exclusive: 4,
                        utf8_bytes: 4,
                    },
                    SourceFragment {
                        record_id: "record-2".to_owned(),
                        fragment_index: 1,
                        fragment_count: 1,
                        char_start: 0,
                        char_end_exclusive: 5,
                        utf8_bytes: 5,
                    },
                ],
            }],
            allowed_source_refs: vec![
                "20260720-100000000+0800-0000000001".to_owned(),
                "memory-2".to_owned(),
            ],
            total_chars: 100_000,
            non_tool_chars: 95_000,
            tool_chars: 5_000,
            tool_activity_present: true,
            tool_chain_count: 20,
            suppressed_chain_count: 18,
            tool_record_count: 100,
            suppressed_tool_record_count: 90,
            tool_ratio_micros: 50_000,
            target_ratio_micros: P0_TOOL_RATIO_TARGET_MICROS,
            hard_limit_ratio_micros: P0_TOOL_RATIO_HARD_LIMIT_MICROS,
            receipt_sha256: String::new(),
        };
        reading_view.receipt_sha256 =
            restricted_reading_view_receipt_sha256(&reading_view).expect("view hash");
        let mut receipt = SidecarManifestReceipt {
            schema_version: 1,
            run_id: "run-1".to_owned(),
            period_key: "2026-W30".to_owned(),
            manifest_ref: "manifest-1".to_owned(),
            manifest_sha256: "c".repeat(64),
            source_fingerprint_sha256: prepare
                .source_fingerprint_sha256
                .clone()
                .expect("frozen source fingerprint"),
            target_journal_binding: prepare.target_journal_binding.clone(),
            reading_view,
            receipt_sha256: String::new(),
        };
        receipt.receipt_sha256 = sidecar_manifest_receipt_sha256(&receipt).expect("hash");
        assert!(validate_sidecar_manifest_receipt(&prepare, receipt.clone()).is_ok());

        let bundle = prepare
            .formal_memory_source_bundle
            .as_ref()
            .expect("formal memory bundle")
            .frozen_bundle
            .clone();
        let run = FormalRunRecord {
            source_selection: None,
            run_id: prepare.run_id.clone(),
            job_id: "job-1".to_owned(),
            workspace_id: prepare.workspace_id.clone(),
            task_kind: prepare.task_kind,
            period_key: prepare.period_key.clone(),
            generation: 1,
            supersedes_run_id: None,
            supersession_kind: None,
            trigger_kind: "manual".to_owned(),
            status: FormalRunStatus::Running,
            timezone_name: prepare.timezone_name.clone(),
            window_start_unix_ms: prepare.window_start_unix_ms,
            window_end_exclusive_unix_ms: prepare.window_end_exclusive_unix_ms,
            graph_id: prepare.graph_id.clone(),
            graph_hash: prepare.graph_hash.clone(),
            binding_version: prepare.binding_version,
            prompt_bundle_hash: prepare.prompt_bundle_hash.clone(),
            output_contract_version: prepare.output_contract_version,
            route: json!({
                "kind": "model",
                "channel_id": "process_openai",
                "model_id": "controlled",
                "generation": 1,
                "host_only_metadata": "not part of the frozen model route",
            }),
            source_manifest_sha256: None,
            source_fingerprint_sha256: Some(bundle.source_fingerprint_sha256.clone()),
            error_code: None,
            revision: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        };
        let source = FormalSourceBindingReceipt::FormalMemoryBundle {
            bundle: Box::new(bundle.clone()),
            manifest: Box::new(receipt.clone()),
        };
        let initial_request = FormalPrepareRequest::for_formal_memory_source_bundle(&run, &bundle)
            .expect("initial formal-memory prepare request");
        assert_eq!(initial_request, prepare);
        source
            .validate_for_run(&run)
            .expect("initial binding reuses the canonical formal-memory prepare request");

        let mut bound_run = run.clone();
        bound_run.source_manifest_sha256 = Some(source.source_sha256().to_owned());
        bound_run.source_fingerprint_sha256 = Some(source.source_fingerprint_sha256().to_owned());
        let persisted_bundle = match &source {
            FormalSourceBindingReceipt::FormalMemoryBundle { bundle, .. } => bundle.as_ref(),
            _ => unreachable!(),
        };
        let persisted_request = FormalPrepareRequest::for_persisted_formal_memory_source_bundle(
            &bound_run,
            persisted_bundle,
        )
        .expect("persisted formal-memory prepare request");
        assert_eq!(initial_request, persisted_request);
        assert!(
            FormalPrepareRequest::for_formal_memory_source_bundle(&bound_run, persisted_bundle,)
                .is_err()
        );
        source
            .validate_for_run(&bound_run)
            .expect("persisted binding validates after the run records its source hashes");

        for status in [
            FormalRunStatus::Completed,
            FormalRunStatus::CompletedNoop,
            FormalRunStatus::Cancelled,
        ] {
            let mut terminal_run = bound_run.clone();
            terminal_run.status = status;
            source
                .validate_stored_for_run(&terminal_run)
                .expect("terminal source evidence remains readable");
            let error = source
                .validate_for_run(&terminal_run)
                .expect_err("terminal source cannot be bound again");
            assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidTransition);
            assert!(
                FormalPrepareRequest::for_persisted_formal_memory_source_bundle(
                    &terminal_run,
                    persisted_bundle,
                )
                .is_err()
            );
            terminal_run.source_manifest_sha256 = None;
            assert!(
                FormalPrepareRequest::for_formal_memory_source_bundle(
                    &terminal_run,
                    persisted_bundle,
                )
                .is_err()
            );
            let accepted_bundle = AcceptedFormalMemoryBundleReceipt {
                receipt: persisted_bundle.clone(),
            };
            assert!(
                FormalPrepareRequest::for_accepted_formal_memory_source_bundle(
                    &terminal_run,
                    &accepted_bundle,
                )
                .is_err()
            );
        }

        let mut completed_run = bound_run.clone();
        completed_run.status = FormalRunStatus::Completed;
        let mut wrong_scope = completed_run.clone();
        wrong_scope.workspace_id = "another-workspace".to_owned();
        assert!(source.validate_stored_for_run(&wrong_scope).is_err());
        let mut wrong_hash = completed_run.clone();
        wrong_hash.source_manifest_sha256 = Some("f".repeat(64));
        assert!(source.validate_stored_for_run(&wrong_hash).is_err());
        wrong_hash = completed_run;
        wrong_hash.source_fingerprint_sha256 = Some("f".repeat(64));
        assert!(source.validate_stored_for_run(&wrong_hash).is_err());

        let mut wrong_bound_run = bound_run.clone();
        wrong_bound_run.source_manifest_sha256 = Some("f".repeat(64));
        assert!(source.validate_for_run(&wrong_bound_run).is_err());

        let invalid_variants = [
            {
                let mut invalid = receipt.clone();
                invalid.reading_view.tool_chars = 10_001;
                invalid.reading_view.tool_ratio_micros = 100_010;
                invalid
            },
            {
                let mut invalid = receipt.clone();
                invalid.reading_view.projection_policy_id = "xingshi.p1".to_owned();
                invalid
            },
            {
                let mut invalid = receipt.clone();
                invalid.reading_view.batches[0].tier = ReadingViewTier::P1;
                invalid
            },
            {
                let mut invalid = receipt.clone();
                invalid.reading_view.allowed_source_refs.reverse();
                invalid
            },
            {
                let mut invalid = receipt.clone();
                invalid.reading_view.batches[0].fragments[0].utf8_bytes =
                    MAX_FORMAL_FRAGMENT_BYTES + 1;
                invalid
            },
            {
                let mut invalid = receipt;
                invalid.reading_view.batches[0].char_count =
                    invalid.reading_view.batches[0].stored_bytes + 1;
                invalid
            },
        ];
        for mut invalid in invalid_variants {
            invalid.reading_view.receipt_sha256 =
                restricted_reading_view_receipt_sha256(&invalid.reading_view).expect("view hash");
            invalid.receipt_sha256 =
                sidecar_manifest_receipt_sha256(&invalid).expect("manifest hash");
            assert!(validate_sidecar_manifest_receipt(&prepare, invalid).is_err());
        }
    }

    #[test]
    fn host_prepare_embeds_and_revalidates_the_complete_frozen_bundle() {
        let bundle = monthly_bundle();
        assert!(validate_host_business_bundle(&bundle).is_ok());
        let run = FormalRunRecord {
            source_selection: None,
            run_id: bundle.run_id.clone(),
            job_id: "monthly-job".to_owned(),
            workspace_id: bundle.workspace_id.clone(),
            task_kind: bundle.task_kind,
            period_key: bundle.period_key.clone(),
            generation: 1,
            supersedes_run_id: None,
            supersession_kind: None,
            trigger_kind: "manual".to_owned(),
            status: FormalRunStatus::Running,
            timezone_name: "Asia/Hong_Kong".to_owned(),
            window_start_unix_ms: 1,
            window_end_exclusive_unix_ms: 2,
            graph_id: "default".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({
                "kind": "model",
                "channel_id": "process_openai",
                "model_id": "controlled",
                "generation": 1,
            }),
            source_manifest_sha256: None,
            source_fingerprint_sha256: None,
            error_code: None,
            revision: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        };
        let prepare =
            FormalPrepareRequest::for_host_business_bundle(&run, &bundle).expect("prepare");
        assert_eq!(
            prepare.route,
            json!({
                "channel_id": "process_openai",
                "model_id": "controlled",
                "generation": 1,
            })
        );
        let embedded = prepare
            .host_business_bundle
            .as_ref()
            .expect("embedded bundle");
        assert_eq!(embedded.bundle_id, bundle.bundle_id);
        assert_eq!(embedded.bundle_sha256, bundle.bundle_sha256);
        assert_eq!(embedded.frozen_bundle, bundle);

        let mut bound_run = run.clone();
        bound_run.source_manifest_sha256 = Some("c".repeat(64));
        bound_run.source_fingerprint_sha256 = Some(bundle.source_fingerprint_sha256.clone());
        let persisted =
            FormalPrepareRequest::for_persisted_host_business_bundle(&bound_run, &bundle)
                .expect("persisted host-business prepare request");
        assert_eq!(persisted, prepare);
    }

    #[test]
    fn host_bundle_rejects_trigger_or_missing_comparison_receipts() {
        let mut trigger_in_sources = monthly_bundle();
        trigger_in_sources.trigger_run_id = Some("weekly-run".to_owned());
        trigger_in_sources = seal_bundle(trigger_in_sources);
        assert!(validate_host_business_bundle(&trigger_in_sources).is_err());

        let mut missing_prior = monthly_bundle();
        missing_prior.run_receipts.remove(0);
        missing_prior = seal_bundle(missing_prior);
        assert!(validate_host_business_bundle(&missing_prior).is_err());
    }

    #[test]
    fn first_month_bundle_can_explicitly_bootstrap_without_a_prior_month() {
        let mut bootstrap = monthly_bundle();
        bootstrap.prior_month_period_key = None;
        bootstrap.prior_month_journal = None;
        bootstrap
            .run_receipts
            .retain(|receipt| receipt.run_id != "prior-run");
        bootstrap
            .commit_receipts
            .retain(|receipt| receipt.run_id != "prior-run");
        bootstrap = seal_bundle(bootstrap);

        assert!(validate_host_business_bundle(&bootstrap).is_ok());
    }

    #[test]
    fn first_year_can_freeze_an_empty_or_contiguous_partial_month_sequence() {
        let empty = seal_bundle(HostBusinessBundleReceipt {
            source_selection: None,
            schema_version: 1,
            bundle_id: String::new(),
            run_id: "yearly-run".to_owned(),
            workspace_id: "workspace-1".to_owned(),
            task_kind: FormalTaskKind::YearlyJournal,
            period_key: "2026".to_owned(),
            formal_memory_source_fingerprint_sha256: None,
            formal_memory_source_bundle: None,
            source_period_keys: vec![],
            source_weekly_period_keys: vec![],
            source_monthly_period_keys: vec![],
            coverage_sha256: String::new(),
            trigger_run_id: None,
            prior_month_period_key: None,
            prior_month_journal: None,
            journals: vec![],
            commit_receipts: vec![],
            run_receipts: vec![],
            source_fingerprint_sha256: String::new(),
            target_journal_binding: absent_target_binding(
                "workspace-1",
                FormalTaskKind::YearlyJournal,
                "2026",
            ),
            bundle_sha256: String::new(),
        });
        assert!(validate_host_business_bundle(&empty).is_ok());

        assert!(validate_yearly_source_periods(
            "2026",
            &[
                "2026-09".to_owned(),
                "2026-11".to_owned(),
                "2026-12".to_owned(),
            ],
        ));
    }

    #[test]
    fn yearly_bundle_rejects_weekly_sources_even_when_months_are_valid() {
        assert!(
            host_business_source_coverage_sha256(
                FormalTaskKind::YearlyJournal,
                "2026",
                &[],
                &["2026-W52".to_owned()],
                &[],
            )
            .is_err()
        );
    }

    fn yearly_period_bundle(current: bool, period_key: &str) -> HostBusinessBundleReceipt {
        let memory = empty_formal_memory_bundle_for_schema(FormalTaskKind::YearlyJournal,
            period_key, "yearly-run", if current { 4 } else { 3 });
        seal_bundle(HostBusinessBundleReceipt {
            source_selection: None, schema_version: if current { 3 } else { 2 },
            bundle_id: String::new(), run_id: memory.run_id.clone(), workspace_id: memory.workspace_id.clone(),
            task_kind: FormalTaskKind::YearlyJournal, period_key: period_key.to_owned(),
            source_fingerprint_sha256: String::new(), formal_memory_source_fingerprint_sha256: Some(memory.source_fingerprint_sha256.clone()),
            target_journal_binding: memory.target_journal_binding.clone(), formal_memory_source_bundle: Some(Box::new(memory)),
            source_period_keys: vec![], source_weekly_period_keys: vec![], source_monthly_period_keys: vec![],
            coverage_sha256: String::new(), trigger_run_id: None, prior_month_period_key: None, prior_month_journal: None,
            journals: vec![], commit_receipts: vec![], run_receipts: vec![], bundle_sha256: String::new(),
        })
    }

    fn yearly_period_prepare(bundle: &HostBusinessBundleReceipt) -> FormalPrepareRequest {
        let mut prepare = request();
        let memory = bundle.formal_memory_source_bundle.as_deref().expect("memory");
        prepare.run_id = bundle.run_id.clone();
        prepare.task_kind = bundle.task_kind;
        prepare.period_key = bundle.period_key.clone();
        prepare.source_fingerprint_sha256 = Some(bundle.source_fingerprint_sha256.clone());
        prepare.window_start_unix_ms = memory.window_start_unix_ms;
        prepare.window_end_exclusive_unix_ms = memory.window_end_exclusive_unix_ms;
        prepare.target_journal_binding = bundle.target_journal_binding.clone();
        prepare.formal_memory_source_bundle = None;
        prepare.host_business_bundle = Some(FormalPrepareHostBundle { bundle_id: bundle.bundle_id.clone(),
            bundle_sha256: bundle.bundle_sha256.clone(), frozen_bundle: bundle.clone() });
        prepare
    }

    #[test]
    fn yearly_period_current_target_and_legacy_source_year_share_an_effective_identity() {
        for timezone in ["Asia/Hong_Kong", "America/Los_Angeles", "Europe/Berlin"] {
            let current = yearly_journal_source_window("2026", timezone, YearlyJournalPeriodBasis::TargetYear).unwrap();
            let legacy = yearly_journal_source_window("2025", timezone, YearlyJournalPeriodBasis::SourceYearLegacy).unwrap();
            assert_eq!(current, legacy);
            for raw in ["2025", "2026"] {
                assert_eq!(yearly_journal_effective_period_key(raw, timezone, current.0, current.1).unwrap(), "2026");
            }
            assert!(yearly_journal_period_basis("2026", timezone, current.0 + 1, current.1).is_err());
            assert_eq!(yearly_journal_plan_window("2025", timezone, current.1, current.1 + 30 * 60_000).unwrap(), legacy);
        }
        assert_eq!(expected_target_journal(FormalTaskKind::YearlyJournal, "2026").unwrap(),
            ("yearly", "2026".to_owned(), "2026-01-01".to_owned(), "2026-12-31".to_owned()));
    }

    #[test]
    fn yearly_period_new_versions_accept_empty_sources_and_reject_downgrades() {
        let current = yearly_period_bundle(true, "2026");
        let legacy = yearly_period_bundle(false, "2026");
        for bundle in [&current, &legacy] {
            let before = serde_json::to_vec(bundle).unwrap();
            validate_host_business_bundle(bundle).unwrap();
            validate_prepare_request(&yearly_period_prepare(bundle), true).unwrap();
            assert_eq!(serde_json::to_vec(bundle).unwrap(), before);
        }
        let mut wrong = yearly_period_prepare(&current);
        wrong.window_start_unix_ms = legacy.formal_memory_source_bundle.as_ref().unwrap().window_start_unix_ms;
        wrong.window_end_exclusive_unix_ms = legacy.formal_memory_source_bundle.as_ref().unwrap().window_end_exclusive_unix_ms;
        assert!(validate_prepare_request(&wrong, true).is_err());
        let mut downgraded = current.clone();
        downgraded.schema_version = 2;
        assert!(validate_host_business_bundle(&seal_bundle(downgraded)).is_err());
        let mut missing = current;
        missing.formal_memory_source_bundle = None;
        missing.formal_memory_source_fingerprint_sha256 = None;
        assert!(validate_host_business_bundle(&seal_bundle(missing)).is_err());
    }

    #[test]
    fn yearly_period_coverage_keeps_legacy_hash_and_binds_previous_year() {
        let old = host_business_source_coverage_sha256(FormalTaskKind::YearlyJournal, "2026", &[], &[], &["2026-02".to_owned()]).unwrap();
        assert_eq!(old, canonical_sha256(&json!({"schema_version":1,"task_kind":"yearly_journal","period_key":"2026",
            "source_period_keys":[],"source_weekly_period_keys":[],"source_monthly_period_keys":["2026-02"]})).unwrap());
        assert!(host_business_source_coverage_sha256_for_version(2, FormalTaskKind::YearlyJournal, "2026", &[], &[], &["2025-02".to_owned()]).is_ok());
        assert!(host_business_source_coverage_sha256_for_version(2, FormalTaskKind::YearlyJournal, "2026", &[], &[], &["2026-02".to_owned()]).is_err());
        assert!(host_business_source_coverage_sha256_for_version(2, FormalTaskKind::MonthlyJournal, "2026-02", &[], &[], &[]).is_err());
    }

    #[test]
    #[ignore = "requires YICHEN_TEST_PYTHON; real Rust/Python receipts without a product runtime"]
    fn yearly_period_cross_language_receipts_and_proposals() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let bundles = [yearly_period_bundle(false, "2025"), yearly_period_bundle(true, "2026")];
        let prepares = bundles.iter().map(yearly_period_prepare).collect::<Vec<_>>();
        let mut child = Command::new(std::env::var_os("YICHEN_TEST_PYTHON").expect("test Python"))
            .arg(root.join("tests/fixtures/xingshi_yearly_period_bridge.py"))
            .current_dir(&root).env("PYTHONPATH", &root)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(&serde_json::to_vec(&prepares).unwrap()).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let results: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(results.len(), bundles.len());
        for (bundle, result) in bundles.iter().zip(results) {
            assert_eq!(result["bundle"], serde_json::to_value(bundle).unwrap());
            let receipt: RestrictedReadingViewReceipt = serde_json::from_value(result["receipt"].clone()).unwrap();
            validate_restricted_reading_view(&receipt, &bundle.bundle_id, &bundle.bundle_sha256).unwrap();
            let proposal: crate::ProposalEnvelope = serde_json::from_value(result["proposal"].clone()).unwrap();
            crate::validate_proposal_envelope(proposal.clone()).unwrap();
            assert_eq!(proposal.journals.len(), 1);
            let expected = expected_target_journal(bundle.task_kind, &bundle.period_key).unwrap();
            assert_eq!((&proposal.journals[0].journal_id, &proposal.journals[0].period_start, &proposal.journals[0].period_end),
                (&expected.1, &expected.2, &expected.3));
            assert!(proposal.journals[0].source_refs.is_empty());
        }
    }

    #[test]
    fn formal_batch_stored_limit_is_48_kib() {
        assert_eq!(MAX_FORMAL_BATCH_STORED_BYTES, 49_152);
    }

    #[test]
    fn organizer_input_selection_is_task_scoped_and_bounds_source_dates() {
        for required in [
            "input.organizer_input_seq <= $2",
            "input.origin_m01_seq <= $3",
            "input.origin_kind <> 'initial'",
            "consumption.period_kind = $4",
            "consumption.organizer_input_seq = input.organizer_input_seq",
            "identity.experienced_at_unix_ms >= $6",
            "identity.experienced_at_unix_ms < $7",
            "NOT EXISTS",
        ] {
            assert!(ORGANIZER_INPUT_MANIFEST_SELECTION_SQL.contains(required));
        }
        assert!(!ORGANIZER_INPUT_MANIFEST_SELECTION_SQL.contains("input.organizer_input_seq >"));
    }

    #[test]
    fn daily_source_filter_uses_immutable_input_zones_before_limit() {
        let visibility = formal_memory_model_visible_sql!(
            "(input.organizer_input_json #>> '{zones,memory_type}')",
            "(input.organizer_input_json #> '{zones,body_parts}')",
            "(input.organizer_input_json #> '{zones,source_identity}')"
        );
        assert!(
            ORGANIZER_INPUT_MANIFEST_SELECTION_SQL
                .find(visibility)
                .expect("shared predicate")
                < ORGANIZER_INPUT_MANIFEST_SELECTION_SQL
                    .find("LIMIT $5")
                    .expect("source limit")
        );
        assert!(ORGANIZER_INPUT_MANIFEST_SELECTION_SQL.contains("$4 = 'weekly_journal' OR"));
        assert!(!ORGANIZER_INPUT_MANIFEST_SELECTION_SQL.contains("memory.body_parts_json"));
    }
}
