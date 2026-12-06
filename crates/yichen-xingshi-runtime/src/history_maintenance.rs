use serde::{Deserialize, Serialize};

use crate::model::{to_i64, validate_identifier};
use crate::organizer::organizer_advisory_lock;
use crate::{PostgresXingshiFormalStore, XingshiFormalError, XingshiFormalErrorKind};

/// User-editable Xingshi business state keeps only one week of superseded
/// bodies. Formal memory itself remains the current durable record; this
/// maintenance only removes terminal historical copies once every direct
/// organizer route has consumed them.
pub const XINGSHI_HISTORY_RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
const MAX_HISTORICAL_FORMAL_MEMORY_INPUTS_PER_PASS: i64 = 512;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiHistoryMaintenanceResult {
    pub workspace_id: String,
    pub cutoff_unix_ms: u64,
    pub cognition_revision_ledgers_deleted: u64,
    pub business_mutation_receipts_pruned: u64,
    pub formal_memory_revisions_deleted: u64,
    pub formal_memory_inputs_deleted: u64,
}

#[derive(Clone, Debug)]
struct HistoricalFormalMemoryInput {
    canonical_memory_id: String,
    revision: i64,
    organizer_input_revision: i64,
    organizer_input_sha256: String,
}

impl PostgresXingshiFormalStore {
    /// Removes only history that is no longer needed to complete an existing
    /// formal route. The transaction shares the organizer workspace lock with
    /// M01 ingest, maintenance edits, and frozen source bundles.
    pub fn maintain_expired_history(
        &self,
        workspace_id: &str,
        now_unix_ms: u64,
    ) -> Result<XingshiHistoryMaintenanceResult, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        if now_unix_ms == 0 {
            return invalid();
        }
        let cutoff_unix_ms = now_unix_ms.saturating_sub(XINGSHI_HISTORY_RETENTION_MS);
        if cutoff_unix_ms == 0 {
            return Ok(XingshiHistoryMaintenanceResult {
                workspace_id: workspace_id.to_owned(),
                cutoff_unix_ms,
                cognition_revision_ledgers_deleted: 0,
                business_mutation_receipts_pruned: 0,
                formal_memory_revisions_deleted: 0,
                formal_memory_inputs_deleted: 0,
            });
        }
        let cutoff = to_i64(cutoff_unix_ms)?;
        let now = to_i64(now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, workspace_id)?;

        // Ledger records are proposal/audit history. Failed and still-active
        // runs are deliberately retained because they can still be repaired.
        let cognition_revision_ledgers_deleted = transaction
            .execute(
                "DELETE FROM yichen_xingshi.cognition_revision_ledger AS ledger
                 USING yichen_xingshi.formal_runs AS run
                 WHERE ledger.workspace_id = $1
                   AND ledger.created_at_unix_ms < $2
                   AND run.run_id = ledger.origin_run_id
                   AND run.status IN ('completed', 'completed_noop', 'cancelled')",
                &[&workspace_id, &cutoff],
            )
            .map_err(storage)?;

        // Keep only the exact origin binding of a formally generated journal
        // deletion. New source planning must distinguish a legal later delete
        // from an unexplained missing result after its old body is pruned.
        let business_mutation_receipts_pruned = transaction
            .execute(
                "UPDATE yichen_xingshi.business_mutation_receipts
                 SET before_row_json = CASE
                         WHEN action = 'delete' AND disposition = 'deleted'
                          AND dataset IN ('weekly_journals', 'monthly_journals', 'yearly_journals')
                          AND before_row_json ->> 'origin_run_id' IS NOT NULL
                          AND before_row_json ->> 'journal_id' = record_id
                          AND before_row_json -> 'revision' = to_jsonb(before_revision)
                         THEN jsonb_build_object(
                             'history_payload_pruned', true,
                             'origin_run_id', before_row_json -> 'origin_run_id',
                             'journal_id', before_row_json -> 'journal_id',
                             'revision', before_row_json -> 'revision'
                         )
                         ELSE NULL
                     END,
                     request_json = jsonb_build_object(
                         'history_payload_pruned', true,
                         'request_sha256', request_sha256,
                         'pruned_at_unix_ms', $3::bigint
                     )
                 WHERE workspace_id = $1
                   AND created_at_unix_ms < $2
                   AND (
                       (before_row_json IS NOT NULL
                        AND before_row_json ->> 'history_payload_pruned' IS DISTINCT FROM 'true')
                       OR request_json ->> 'history_payload_pruned' IS DISTINCT FROM 'true'
                   )",
                &[&workspace_id, &cutoff, &now],
            )
            .map_err(storage)?;

        let candidates = transaction
            .query(
                "SELECT revision.canonical_memory_id, revision.revision,
                        revision.organizer_input_revision,
                        revision.organizer_input_sha256
                 FROM yichen_xingshi.formal_memory_revisions AS revision
                 JOIN yichen_xingshi.formal_memory_organizer_inputs AS input
                   ON input.workspace_id = revision.workspace_id
                  AND input.canonical_memory_id = revision.canonical_memory_id
                  AND input.input_revision = revision.organizer_input_revision
                  AND input.organizer_input_sha256 = revision.organizer_input_sha256
                 WHERE revision.workspace_id = $1
                   AND revision.created_at_unix_ms < $2
                   AND input.created_at_unix_ms < $2
                   AND NOT EXISTS (
                       SELECT 1
                       FROM yichen_xingshi.formal_memory_records AS current_memory
                       WHERE current_memory.workspace_id = revision.workspace_id
                         AND current_memory.canonical_memory_id = revision.canonical_memory_id
                         AND current_memory.revision = revision.revision
                   )
                   AND NOT EXISTS (
                       SELECT 1
                       FROM yichen_xingshi.formal_run_input_manifest_members AS member
                       JOIN yichen_xingshi.formal_runs AS run ON run.run_id = member.run_id
                       WHERE member.organizer_input_seq = input.organizer_input_seq
                         AND member.canonical_memory_id = input.canonical_memory_id
                         AND member.memory_revision = input.memory_revision
                         AND member.organizer_input_sha256 = input.organizer_input_sha256
                         AND run.status NOT IN ('completed', 'completed_noop')
                   )
                   AND (
                       SELECT count(*)
                       FROM yichen_xingshi.formal_run_input_consumptions AS consumption
                       WHERE consumption.workspace_id = input.workspace_id
                         AND consumption.organizer_input_seq = input.organizer_input_seq
                         AND consumption.period_kind IN (
                             'daily_event',
                             'daily_cognition_and_temporary_knowledge',
                             'daily_relationship_and_organization',
                             'weekly_journal'
                         )
                         AND consumption.disposition = 'consumed'
                   ) = 4
                 ORDER BY input.created_at_unix_ms, input.organizer_input_seq
                 LIMIT $3
                 FOR UPDATE OF revision, input",
                &[
                    &workspace_id,
                    &cutoff,
                    &MAX_HISTORICAL_FORMAL_MEMORY_INPUTS_PER_PASS,
                ],
            )
            .map_err(storage)?
            .into_iter()
            .map(|row| {
                Ok(HistoricalFormalMemoryInput {
                    canonical_memory_id: row
                        .try_get("canonical_memory_id")
                        .map_err(|_| integrity())?,
                    revision: row.try_get("revision").map_err(|_| integrity())?,
                    organizer_input_revision: row
                        .try_get("organizer_input_revision")
                        .map_err(|_| integrity())?,
                    organizer_input_sha256: row
                        .try_get("organizer_input_sha256")
                        .map_err(|_| integrity())?,
                })
            })
            .collect::<Result<Vec<_>, XingshiFormalError>>()?;

        let mut formal_memory_revisions_deleted = 0_u64;
        let mut formal_memory_inputs_deleted = 0_u64;
        for candidate in candidates {
            let deleted_revision = transaction
                .execute(
                    "DELETE FROM yichen_xingshi.formal_memory_revisions AS revision
                     WHERE revision.workspace_id = $1
                       AND revision.canonical_memory_id = $2
                       AND revision.revision = $3
                       AND revision.organizer_input_revision = $4
                       AND revision.organizer_input_sha256 = $5
                       AND NOT EXISTS (
                           SELECT 1
                           FROM yichen_xingshi.formal_memory_records AS current_memory
                           WHERE current_memory.workspace_id = revision.workspace_id
                             AND current_memory.canonical_memory_id = revision.canonical_memory_id
                             AND current_memory.revision = revision.revision
                       )",
                    &[
                        &workspace_id,
                        &candidate.canonical_memory_id,
                        &candidate.revision,
                        &candidate.organizer_input_revision,
                        &candidate.organizer_input_sha256,
                    ],
                )
                .map_err(storage)?;
            if deleted_revision != 1 {
                return Err(conflict());
            }
            formal_memory_revisions_deleted = formal_memory_revisions_deleted
                .checked_add(deleted_revision)
                .ok_or_else(integrity)?;

            let deleted_input = transaction
                .execute(
                    "DELETE FROM yichen_xingshi.formal_memory_organizer_inputs AS input
                     WHERE input.workspace_id = $1
                       AND input.canonical_memory_id = $2
                       AND input.input_revision = $3
                       AND input.organizer_input_sha256 = $4
                       AND NOT EXISTS (
                           SELECT 1
                           FROM yichen_xingshi.formal_memory_revisions AS revision
                           WHERE revision.workspace_id = input.workspace_id
                             AND revision.canonical_memory_id = input.canonical_memory_id
                             AND revision.organizer_input_revision = input.input_revision
                             AND revision.organizer_input_sha256 = input.organizer_input_sha256
                       )",
                    &[
                        &workspace_id,
                        &candidate.canonical_memory_id,
                        &candidate.organizer_input_revision,
                        &candidate.organizer_input_sha256,
                    ],
                )
                .map_err(storage)?;
            if deleted_input != 1 {
                return Err(conflict());
            }
            formal_memory_inputs_deleted = formal_memory_inputs_deleted
                .checked_add(deleted_input)
                .ok_or_else(integrity)?;
        }

        transaction.commit().map_err(storage)?;
        Ok(XingshiHistoryMaintenanceResult {
            workspace_id: workspace_id.to_owned(),
            cutoff_unix_ms,
            cognition_revision_ledgers_deleted,
            business_mutation_receipts_pruned,
            formal_memory_revisions_deleted,
            formal_memory_inputs_deleted,
        })
    }
}

fn invalid<T>() -> Result<T, XingshiFormalError> {
    Err(XingshiFormalError::new(
        XingshiFormalErrorKind::InvalidRequest,
    ))
}

fn conflict() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::Conflict)
}

fn integrity() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
}

fn storage(error: postgres::Error) -> XingshiFormalError {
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
