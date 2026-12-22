use yichen_contracts::{EXTERNAL_INDEX_V2_LIST_LIMIT, ExternalIndexV2ModuleStatus};

use super::{
    PostgresExternalCollectionStore, V2_ENTRY_COLUMNS, checked_u64, db_u64, now_unix_ms,
    v2_content_fingerprint, v2_lock_module_projection, v2_row_identity, v2_row_to_entry,
    validate_module_id, validate_owner_id, validate_source_fields,
};
use crate::external_collection::EXTERNAL_COLLECTION_MAX_SOURCE_FIELDS_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalIndexV2RebuildError {
    InvalidTarget,
    StateChanged,
    SourcesMissing,
    SourcesInvalid,
    VerificationFailed,
    StorageUnavailable,
    AuthorityChanged,
    CommitUnknown,
}

use ExternalIndexV2RebuildError as Error;

impl PostgresExternalCollectionStore {
    /// A read-only observation for the native confirmation, not write authorization.
    pub fn external_index_v2_observe_error_revision(
        &self,
        owner_id: &str,
        module_id: &str,
    ) -> Result<u64, Error> {
        validate_target(owner_id, module_id)?;
        let row = self.client().map_err(|_| Error::StorageUnavailable)?
            .query_opt(
                "SELECT sync_revision FROM yichen_resource.external_index_module_state_v2 \
                 WHERE owner_id=$1 AND module_id=$2 AND status='error'",
                &[&owner_id, &module_id],
            )
            .map_err(|_| Error::StorageUnavailable)?
            .ok_or(Error::StateChanged)?;
        checked_u64(row.get(0)).map_err(|_| Error::VerificationFailed)
    }

    /// Replaces only this owner's failed projection. The caller must supply
    /// the native identity commit guard after all work except commit is done.
    pub fn external_index_v2_rebuild_failed_module<G>(
        &self,
        owner_id: &str,
        module_id: &str,
        expected_revision: u64,
        enter_commit: impl FnOnce() -> Result<G, ()>,
    ) -> Result<ExternalIndexV2ModuleStatus, Error> {
        validate_target(owner_id, module_id)?;
        let revision = db_u64(expected_revision).map_err(|_| Error::InvalidTarget)?;
        let mut client = self.client().map_err(|_| Error::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(|_| Error::StorageUnavailable)?;
        tx.batch_execute(
            "SET LOCAL lock_timeout='1500ms'; SET LOCAL statement_timeout='5s'; \
             SET LOCAL transaction_timeout='30s';",
        )
        .map_err(|_| Error::StorageUnavailable)?;
        v2_lock_module_projection(&mut tx, owner_id, module_id)
            .map_err(|_| Error::StorageUnavailable)?;
        if tx.query_opt(
            "SELECT 1 FROM yichen_resource.external_index_module_state_v2 \
             WHERE owner_id=$1 AND module_id=$2 AND status='error' AND sync_revision=$3 FOR UPDATE",
            &[&owner_id, &module_id, &revision],
        ).map_err(|_| Error::StorageUnavailable)?.is_none() {
            return Err(Error::StateChanged);
        }
        let bad_sources: bool = tx.query_one(
            "SELECT EXISTS (SELECT 1 FROM yichen_resource.external_index_quarantine_v2 \
                            WHERE owner_id=$1 AND module_id=$2) \
                 OR EXISTS (SELECT 1 FROM yichen_resource.external_index_entries_v2 e \
                            WHERE e.owner_id=$1 AND e.module_id=$2 \
                            AND (octet_length(e.source_fields_json::text) > $3 \
                              OR (e.role='item' AND (e.parent_module_id IS DISTINCT FROM e.module_id OR NOT EXISTS ( \
                                SELECT 1 FROM yichen_resource.external_index_entries_v2 p \
                                WHERE p.owner_id=e.owner_id AND p.module_id=e.module_id \
                                  AND p.module_resource_id=e.parent_module_resource_id \
                                  AND p.role='package')))))",
            &[&owner_id, &module_id, &((EXTERNAL_COLLECTION_MAX_SOURCE_FIELDS_BYTES * 4) as i32)],
        ).map_err(|_| Error::StorageUnavailable)?.get(0);
        if bad_sources {
            return Err(Error::SourcesInvalid);
        }

        tx.execute(
            "DELETE FROM yichen_resource.external_index_aggregate_v2 WHERE owner_id=$1 AND module_id=$2",
            &[&owner_id, &module_id],
        ).map_err(|_| Error::StorageUnavailable)?;
        let mut after = i64::MIN;
        let mut entry_count = 0_i64;
        let limit = i64::from(EXTERNAL_INDEX_V2_LIST_LIMIT);
        loop {
            let rows = tx.query(
                &format!("SELECT {V2_ENTRY_COLUMNS} FROM yichen_resource.external_index_entries_v2 \
                          WHERE owner_id=$1 AND module_id=$2 AND module_resource_id>$3 \
                          ORDER BY module_resource_id LIMIT $4"),
                &[&owner_id, &module_id, &after, &limit],
            ).map_err(|_| Error::StorageUnavailable)?;
            if rows.is_empty() {
                break;
            }
            let mut keys = Vec::with_capacity(rows.len());
            let mut fingerprints = Vec::with_capacity(rows.len());
            for row in &rows {
                let (_, key) = v2_row_identity(row).map_err(|_| Error::SourcesInvalid)?;
                let entry = v2_row_to_entry(row).map_err(|_| Error::SourcesInvalid)?;
                validate_source_fields(&entry.source_fields).map_err(|_| Error::SourcesInvalid)?;
                keys.push(key);
                fingerprints.push(v2_content_fingerprint(&entry));
                after = key;
            }
            // Copy the raw stored payload rather than reconstructing it from a list DTO.
            let copied: i64 = tx.query_one(
                "WITH expected AS (SELECT * FROM unnest($3::bigint[], $4::text[]) AS x(id, fingerprint)), \
                 written AS ( \
                   INSERT INTO yichen_resource.external_index_aggregate_v2 \
                     (owner_id, module_id, module_resource_id, role, module_resource_kind, remote_provider, \
                      remote_id, canonical_url, user_display_name, mechanical_name, source_fields_json, \
                      user_content_json, usage_pipeline, parent_module_id, parent_module_resource_id, \
                      remote_status, row_revision, created_at_unix_ms, updated_at_unix_ms, content_fingerprint) \
                   SELECT e.owner_id, e.module_id, e.module_resource_id, e.role, e.module_resource_kind, \
                          e.remote_provider, e.remote_id, e.canonical_url, e.user_display_name, e.mechanical_name, \
                          e.source_fields_json, e.user_content_json, e.usage_pipeline, e.parent_module_id, \
                          e.parent_module_resource_id, e.remote_status, e.row_revision, e.created_at_unix_ms, \
                          e.updated_at_unix_ms, x.fingerprint \
                   FROM yichen_resource.external_index_entries_v2 e JOIN expected x ON e.module_resource_id=x.id \
                   WHERE e.owner_id=$1 AND e.module_id=$2 RETURNING module_resource_id, content_fingerprint \
                 ) SELECT count(*) FROM written w JOIN expected x ON w.module_resource_id=x.id \
                   AND w.content_fingerprint=x.fingerprint",
                &[&owner_id, &module_id, &keys, &fingerprints],
            ).map_err(|_| Error::StorageUnavailable)?.get(0);
            if copied != keys.len() as i64 {
                return Err(Error::VerificationFailed);
            }
            entry_count += copied;
            if copied < limit {
                break;
            }
        }
        if entry_count == 0 {
            return Err(Error::SourcesMissing);
        }

        // Both relations have the same stored payload columns; the aggregate
        // adds a fingerprint. Verify values as well as membership and count.
        let verified: bool = tx.query_one(
            "SELECT (SELECT count(*) FROM yichen_resource.external_index_aggregate_v2 \
                     WHERE owner_id=$1 AND module_id=$2)=$3 \
                AND (SELECT count(*) FROM yichen_resource.external_index_entries_v2 e \
                     JOIN yichen_resource.external_index_aggregate_v2 a \
                       USING (owner_id, module_id, module_resource_id) \
                     WHERE e.owner_id=$1 AND e.module_id=$2 \
                       AND to_jsonb(e) = (to_jsonb(a) - 'content_fingerprint'))=$3 \
                AND (SELECT count(*) FROM yichen_resource.external_index_entries_v2 \
                     WHERE owner_id=$1 AND module_id=$2)=$3 \
                AND NOT EXISTS (SELECT 1 FROM yichen_resource.external_index_quarantine_v2 \
                                WHERE owner_id=$1 AND module_id=$2)",
            &[&owner_id, &module_id, &entry_count],
        ).map_err(|_| Error::StorageUnavailable)?.get(0);
        if !verified {
            return Err(Error::VerificationFailed);
        }
        let now = now_unix_ms().map_err(|_| Error::StorageUnavailable)?;
        let next_revision = revision.checked_add(1).ok_or(Error::VerificationFailed)?;
        if tx.execute(
            "UPDATE yichen_resource.external_index_module_state_v2 \
               SET status='healthy', error_code=NULL, error_message=NULL, \
                   last_aggregate_sync_at_unix_ms=$4, updated_at_unix_ms=$4, sync_revision=$5 \
             WHERE owner_id=$1 AND module_id=$2 AND status='error' AND sync_revision=$3",
            &[&owner_id, &module_id, &revision, &db_u64(now).map_err(|_| Error::StorageUnavailable)?, &next_revision],
        ).map_err(|_| Error::StorageUnavailable)? != 1 {
            return Err(Error::StateChanged);
        }
        let _admission = enter_commit().map_err(|()| Error::AuthorityChanged)?;
        tx.commit().map_err(|_| Error::CommitUnknown)?;
        Ok(ExternalIndexV2ModuleStatus {
            module_id: module_id.to_owned(),
            status: "healthy".to_owned(),
            error_code: None,
            error_message: None,
            entry_count: entry_count as u64,
            last_aggregate_sync_at_unix_ms: Some(now),
        })
    }
}

fn validate_target(owner_id: &str, module_id: &str) -> Result<(), Error> {
    validate_owner_id(owner_id).map_err(|_| Error::InvalidTarget)?;
    validate_module_id(module_id).map_err(|_| Error::InvalidTarget)
}
