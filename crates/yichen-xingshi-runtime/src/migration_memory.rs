use postgres::{GenericClient, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::canonical::canonical_sha256;
use crate::migration_authorization::{MigrationMemoryCandidate, VerifiedMigrationMemoryReplaceReauth};
use crate::model::{to_i64, to_u64, validate_hash, validate_identifier};
use crate::organizer::{FormalMemoryM01PageEntry, organizer_advisory_lock};
use crate::{PostgresXingshiFormalStore, XingshiFormalError, XingshiFormalErrorKind};

const MAX_SOURCE_COUNT: u64 = 100_000;
const PAGE_SIZE: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationMemoryHistoryVersion {
    pub workspace_id: String,
    pub generation: u64,
    pub maintenance_revision: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationMemorySourceBinding {
    pub source_ordinal: u64,
    pub source_entry_id: String,
    pub source_origin_m01_seq: u64,
    pub source_journal_content_hash: String,
    pub source_information_id: String,
    pub source_final_hash: String,
    pub target_information_id: String,
    pub target_final_hash: String,
    pub target_journal_content_hash: String,
}

impl MigrationMemorySourceBinding {
    pub fn validate(&self) -> Result<(), XingshiFormalError> {
        for value in [&self.source_entry_id, &self.source_information_id, &self.target_information_id] {
            if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) { return Err(invalid()); }
        }
        for value in [&self.source_journal_content_hash, &self.source_final_hash,
            &self.target_final_hash, &self.target_journal_content_hash] {
            validate_hash(value)?;
        }
        if self.source_origin_m01_seq == 0 || self.source_ordinal >= MAX_SOURCE_COUNT {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationMemoryActivationReceipt {
    pub operation_id: String,
    pub candidate_sha256: String,
    pub workspace_id: String,
    pub generation: u64,
    pub source_count: u64,
    pub completion_origin_m01_seq: u64,
    pub completion_information_id: String,
    pub completion_final_hash: String,
    pub completion_journal_content_hash: String,
    pub completion_readback_sha256: String,
    pub source_readbacks_sha256: String,
    pub activated_at_unix_ms: u64,
    pub receipt_sha256: String,
}

fn invalid() -> XingshiFormalError { XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest) }
fn storage(_: impl std::fmt::Display) -> XingshiFormalError { XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable) }
fn changed() -> XingshiFormalError { XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::Conflict, "xingshi.migration.target_changed") }
fn pending() -> XingshiFormalError { XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::Conflict, "xingshi.migration.target_pending") }

fn version<C: GenericClient>(client: &mut C, workspace: &str) -> Result<MigrationMemoryHistoryVersion, XingshiFormalError> {
    let row = client.query_opt("SELECT active_generation, maintenance_revision
        FROM yichen_xingshi.formal_memory_history_heads WHERE workspace_id=$1", &[&workspace]).map_err(storage)?;
    let (generation, maintenance_revision) = match row {
        Some(row) => (to_u64(row.get(0))?, to_u64(row.get(1))?), None => (0, 0),
    };
    let sha256 = canonical_sha256(&json!({"contract":"yichen.xingshi.migration.target-history.v2",
        "workspace_id":workspace, "scope":"active_generation_until_cutover",
        "generation":generation, "maintenance_revision":maintenance_revision}))?;
    Ok(MigrationMemoryHistoryVersion { workspace_id: workspace.to_owned(), generation, maintenance_revision, sha256 })
}

fn assert_version<C: GenericClient>(client: &mut C, candidate: &MigrationMemoryCandidate) -> Result<(), XingshiFormalError> {
    let current = version(client, &candidate.formal_workspace_id())?;
    if current.generation != candidate.expected_target_generation || current.sha256 != candidate.expected_target_history_sha256 {
        return Err(changed());
    }
    Ok(())
}

fn bounded_lock(transaction: &mut Transaction<'_>, workspace: &str) -> Result<(), XingshiFormalError> {
    transaction.batch_execute("SET LOCAL lock_timeout='2s'; SET LOCAL statement_timeout='2s'").map_err(storage)?;
    organizer_advisory_lock(transaction, workspace)
}

pub(crate) fn migration_memory_entrypoint_pending<C: GenericClient>(client: &mut C, workspace: &str) -> Result<bool, XingshiFormalError> {
    Ok(client.query_opt("SELECT 1 FROM yichen_xingshi.formal_memory_history_heads
        WHERE workspace_id=$1 AND pending_operation_id IS NOT NULL", &[&workspace]).map_err(storage)?.is_some())
}

pub(crate) fn assert_migration_memory_entrypoint<C: GenericClient>(client: &mut C, workspace: &str) -> Result<(), XingshiFormalError> {
    if migration_memory_entrypoint_pending(client, workspace)? {
        return Err(pending());
    }
    Ok(())
}

pub(crate) fn migration_generation_for_entry(transaction: &mut Transaction<'_>, workspace: &str,
    entry: &FormalMemoryM01PageEntry) -> Result<i64, XingshiFormalError> {
    let mapped = transaction.query_opt("SELECT candidate.target_generation, source.target_final_hash,
        source.target_journal_content_hash
        FROM yichen_xingshi.formal_memory_migration_sources AS source
        JOIN yichen_xingshi.formal_memory_migration_candidates AS candidate USING(workspace_id, operation_id)
        WHERE source.workspace_id=$1 AND source.target_information_id=$2", &[&workspace, &entry.information_id]).map_err(storage)?;
    if let Some(row) = mapped {
        if row.get::<_, String>(1) != entry.final_hash || row.get::<_, Option<String>>(2).as_deref() != Some(&entry.journal_content_hash) {
            return Err(changed());
        }
        return Ok(row.get(0));
    }
    let completion = transaction.query_opt("SELECT target_generation, completion_final_hash,
        completion_journal_content_hash FROM yichen_xingshi.formal_memory_migration_candidates
        WHERE workspace_id=$1 AND completion_information_id=$2", &[&workspace, &entry.information_id]).map_err(storage)?;
    if let Some(row) = completion {
        if row.get::<_, String>(1) != entry.final_hash || row.get::<_, Option<String>>(2).as_deref() != Some(&entry.journal_content_hash) {
            return Err(changed());
        }
        return Ok(row.get(0));
    }
    let head = transaction.query_opt("SELECT head.active_generation, candidate.status,
        candidate.target_generation, candidate.completion_origin_m01_seq
        FROM yichen_xingshi.formal_memory_history_heads AS head
        LEFT JOIN yichen_xingshi.formal_memory_migration_candidates AS candidate
          ON candidate.workspace_id=head.workspace_id AND candidate.operation_id=head.pending_operation_id
        WHERE head.workspace_id=$1", &[&workspace]).map_err(storage)?;
    let Some(head) = head else { return Ok(0); };
    if head.get::<_, Option<String>>(1).as_deref() == Some("handover_pending") { return Err(pending()); }
    if let Some(cutover) = head.get::<_, Option<i64>>(3) {
        if to_i64(entry.origin_m01_seq)? > cutover { return Ok(head.get(2)); }
    }
    Ok(head.get(0))
}

impl PostgresXingshiFormalStore {
    pub fn migration_memory_target_version(&self, workspace: &str) -> Result<MigrationMemoryHistoryVersion, XingshiFormalError> {
        validate_identifier(workspace)?;
        version(&mut *self.client()?, workspace)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_migration_memory(&self, candidate: &MigrationMemoryCandidate,
        reauth: &VerifiedMigrationMemoryReplaceReauth, current_scope_sha256: &str,
        current_credential_revision: u64, source_count: u64, completion: &FormalMemoryM01PageEntry,
        now_ms: u64) -> Result<u64, XingshiFormalError> {
        if candidate.database_workspace_id.is_none() { return Err(changed()); }
        let digest = candidate.sha256().map_err(|_| invalid())?;
        reauth.validate_for(candidate, current_scope_sha256, current_credential_revision, now_ms).map_err(|_| invalid())?;
        completion.validate()?;
        crate::organizer::validate_m01_memory_import(completion)?;
        if source_count > MAX_SOURCE_COUNT { return Err(invalid()); }
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(storage)?;
        bounded_lock(&mut tx, &candidate.formal_workspace_id())?;
        if let Some(row) = tx.query_opt("SELECT candidate_sha256, target_generation
            FROM yichen_xingshi.formal_memory_migration_candidates WHERE workspace_id=$1 AND operation_id=$2",
            &[&candidate.formal_workspace_id(), &candidate.operation_id]).map_err(storage)? {
            if row.get::<_, String>(0) != digest { return Err(changed()); }
            return to_u64(row.get(1));
        }
        assert_version(&mut tx, candidate)?;
        assert_migration_memory_entrypoint(&mut tx, &candidate.formal_workspace_id())?;
        let now = to_i64(now_ms)?;
        tx.execute("INSERT INTO yichen_xingshi.formal_memory_history_heads(workspace_id, updated_at_unix_ms)
            VALUES($1,$2) ON CONFLICT(workspace_id) DO NOTHING", &[&candidate.formal_workspace_id(), &now]).map_err(storage)?;
        let generation: i64 = tx.query_one("SELECT COALESCE(max(target_generation), $2)+1
            FROM yichen_xingshi.formal_memory_migration_candidates WHERE workspace_id=$1",
            &[&candidate.formal_workspace_id(), &to_i64(candidate.expected_target_generation)?]).map_err(storage)?.get(0);
        tx.execute("INSERT INTO yichen_xingshi.formal_memory_migration_candidates
            (workspace_id, operation_id, candidate_sha256, candidate_json, authorization_receipt_json,
             target_generation, expected_source_count, status, completion_information_id,
             completion_final_hash, completion_journal_content_hash, created_at_unix_ms)
            VALUES($1,$2,$3,$4,$5,$6,$7,'preparing',$8,$9,$10,$11)",
            &[&candidate.formal_workspace_id(), &candidate.operation_id, &digest,
              &serde_json::to_value(candidate).map_err(|_| invalid())?, &serde_json::to_value(reauth).map_err(|_| invalid())?,
              &generation, &to_i64(source_count)?, &completion.information_id, &completion.final_hash,
              &completion.journal_content_hash, &now]).map_err(storage)?;
        tx.commit().map_err(storage)?;
        to_u64(generation)
    }

    pub fn stage_migration_memory_sources(&self, candidate: &MigrationMemoryCandidate,
        reauth: &VerifiedMigrationMemoryReplaceReauth, current_scope_sha256: &str,
        current_credential_revision: u64, now_ms: u64,
        sources: &[MigrationMemorySourceBinding]) -> Result<(), XingshiFormalError> {
        reauth.validate_for(candidate,current_scope_sha256,current_credential_revision,now_ms).map_err(|_|invalid())?;
        if sources.is_empty() || sources.len() > PAGE_SIZE { return Err(invalid()); }
        for source in sources { source.validate()?; }
        let digest = candidate.sha256().map_err(|_| invalid())?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(storage)?;
        bounded_lock(&mut tx, &candidate.formal_workspace_id())?;
        let row = tx.query_opt("SELECT candidate_sha256, status, expected_source_count
            FROM yichen_xingshi.formal_memory_migration_candidates WHERE workspace_id=$1 AND operation_id=$2 FOR UPDATE",
            &[&candidate.formal_workspace_id(), &candidate.operation_id]).map_err(storage)?.ok_or_else(invalid)?;
        if row.get::<_, String>(0) != digest || row.get::<_, String>(1) != "preparing" { return Err(changed()); }
        for source in sources {
            if source.source_ordinal >= to_u64(row.get(2))? { return Err(invalid()); }
            let binding = canonical_sha256(source)?;
            let changed_count = tx.execute("INSERT INTO yichen_xingshi.formal_memory_migration_sources
                (workspace_id, operation_id, source_ordinal, source_entry_id, source_origin_m01_seq,
                 source_journal_content_hash, source_information_id, source_final_hash,
                 target_information_id, target_final_hash, target_journal_content_hash, binding_sha256)
                VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
                ON CONFLICT(workspace_id,operation_id,source_ordinal) DO UPDATE SET binding_sha256=EXCLUDED.binding_sha256
                WHERE yichen_xingshi.formal_memory_migration_sources.binding_sha256=EXCLUDED.binding_sha256",
                &[&candidate.formal_workspace_id(), &candidate.operation_id, &to_i64(source.source_ordinal)?,
                  &source.source_entry_id, &to_i64(source.source_origin_m01_seq)?, &source.source_journal_content_hash,
                  &source.source_information_id, &source.source_final_hash, &source.target_information_id,
                  &source.target_final_hash, &source.target_journal_content_hash, &binding]).map_err(storage)?;
            if changed_count != 1 { return Err(changed()); }
        }
        tx.commit().map_err(storage)
    }

    pub fn begin_migration_memory_handover(&self, candidate: &MigrationMemoryCandidate,
        reauth: &VerifiedMigrationMemoryReplaceReauth, current_scope_sha256: &str,
        current_credential_revision: u64, now_ms: u64) -> Result<(), XingshiFormalError> {
        reauth.validate_for(candidate,current_scope_sha256,current_credential_revision,now_ms).map_err(|_|invalid())?;
        // Hash the complete staged inventory outside the organizer lock.
        let mut client = self.client()?;
        let rows = client.query("SELECT source_ordinal, source_entry_id, source_origin_m01_seq,
            source_journal_content_hash, source_information_id, source_final_hash,
            target_information_id, target_final_hash, target_journal_content_hash
            FROM yichen_xingshi.formal_memory_migration_sources WHERE workspace_id=$1 AND operation_id=$2
            ORDER BY source_ordinal", &[&candidate.formal_workspace_id(), &candidate.operation_id]).map_err(storage)?;
        let bindings = rows.iter().map(|r| Ok(MigrationMemorySourceBinding {
            source_ordinal: to_u64(r.get(0))?, source_entry_id:r.get(1), source_origin_m01_seq:to_u64(r.get(2))?,
            source_journal_content_hash:r.get(3), source_information_id:r.get(4), source_final_hash:r.get(5),
            target_information_id:r.get(6), target_final_hash:r.get(7), target_journal_content_hash:r.get(8),
        })).collect::<Result<Vec<_>, XingshiFormalError>>()?;
        if bindings.iter().enumerate().any(|(i,s)| s.source_ordinal != i as u64)
            || canonical_sha256(&bindings)? != candidate.imported_history_sha256 { return Err(changed()); }
        let mut tx = client.transaction().map_err(storage)?;
        bounded_lock(&mut tx, &candidate.formal_workspace_id())?;
        assert_version(&mut tx, candidate)?;
        let row = tx.query_opt("SELECT candidate_sha256, status, expected_source_count FROM
            yichen_xingshi.formal_memory_migration_candidates WHERE workspace_id=$1 AND operation_id=$2 FOR UPDATE",
            &[&candidate.formal_workspace_id(),&candidate.operation_id]).map_err(storage)?.ok_or_else(invalid)?;
        if row.get::<_, String>(0) != candidate.sha256().map_err(|_|invalid())?
            || to_u64(row.get(2))? != bindings.len() as u64 { return Err(changed()); }
        if row.get::<_, String>(1) != "preparing" { return Err(pending()); }
        let now = to_i64(now_ms)?;
        let busy = tx.query_one("SELECT EXISTS(SELECT 1 FROM yichen_xingshi.formal_runs WHERE workspace_id=$1
            AND status NOT IN ('completed','completed_noop','failed','cancelled'))
            OR EXISTS(SELECT 1 FROM yichen_xingshi.organizer_workspace_leases WHERE workspace_id=$1
                AND released_at_unix_ms IS NULL AND expires_at_unix_ms>$2)
            OR EXISTS(SELECT 1 FROM yichen_xingshi.organizer_maintenance_leases WHERE workspace_id=$1
                AND released_at_unix_ms IS NULL AND expires_at_unix_ms>$2)
            OR EXISTS(SELECT 1 FROM yichen_xingshi.organizer_write_leases WHERE workspace_id=$1
                AND scope='formal_memory' AND released_at_unix_ms IS NULL AND expires_at_unix_ms>$2)
            OR EXISTS(SELECT 1 FROM yichen_xingshi.reading_increment_fences WHERE workspace_id=$1
                AND released_at_unix_ms IS NULL AND expires_at_unix_ms>$2)", &[&candidate.formal_workspace_id(),&now]).map_err(storage)?.get::<_,bool>(0);
        if busy { return Err(XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::Conflict,"xingshi.migration.target_busy")); }
        let changed_count = tx.execute("UPDATE yichen_xingshi.formal_memory_history_heads SET pending_operation_id=$2,
            updated_at_unix_ms=$3 WHERE workspace_id=$1 AND pending_operation_id IS NULL",
            &[&candidate.formal_workspace_id(),&candidate.operation_id,&now]).map_err(storage)?;
        if changed_count != 1 { return Err(pending()); }
        tx.execute("UPDATE yichen_xingshi.formal_memory_migration_candidates SET status='handover_pending'
            WHERE workspace_id=$1 AND operation_id=$2", &[&candidate.formal_workspace_id(),&candidate.operation_id]).map_err(storage)?;
        tx.commit().map_err(storage)
    }

    pub fn record_migration_memory_journal_commit(&self, candidate: &MigrationMemoryCandidate,
        completion: &FormalMemoryM01PageEntry) -> Result<(), XingshiFormalError> {
        completion.validate()?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(storage)?;
        bounded_lock(&mut tx, &candidate.formal_workspace_id())?;
        let count = tx.execute("UPDATE yichen_xingshi.formal_memory_migration_candidates
            SET status='journal_committed', completion_origin_m01_seq=$4
            WHERE workspace_id=$1 AND operation_id=$2 AND candidate_sha256=$3
              AND status IN ('handover_pending','journal_committed')
              AND completion_information_id=$5 AND completion_final_hash=$6
              AND completion_journal_content_hash=$7
              AND (completion_origin_m01_seq IS NULL OR completion_origin_m01_seq=$4)",
            &[&candidate.formal_workspace_id(),&candidate.operation_id,&candidate.sha256().map_err(|_|invalid())?,
              &to_i64(completion.origin_m01_seq)?,&completion.information_id,&completion.final_hash,&completion.journal_content_hash]).map_err(storage)?;
        if count != 1 { return Err(changed()); }
        tx.commit().map_err(storage)
    }

    /// Only the native coordinator may call this after querying the original
    /// M01 owner and proving this candidate has no committed completion. An
    /// unknown M01 result is not that proof and must leave the entrypoint pending.
    pub fn restore_migration_memory_entrypoint_before_commit(&self, candidate: &MigrationMemoryCandidate) -> Result<(), XingshiFormalError> {
        let mut client=self.client()?;
        let mut tx=client.transaction().map_err(storage)?;
        bounded_lock(&mut tx,&candidate.formal_workspace_id())?;
        let count=tx.execute("UPDATE yichen_xingshi.formal_memory_migration_candidates SET status='preparing'
            WHERE workspace_id=$1 AND operation_id=$2 AND candidate_sha256=$3
              AND status='handover_pending' AND completion_origin_m01_seq IS NULL",
            &[&candidate.formal_workspace_id(),&candidate.operation_id,&candidate.sha256().map_err(|_|invalid())?]).map_err(storage)?;
        if count != 1 { return Err(pending()); }
        tx.execute("UPDATE yichen_xingshi.formal_memory_history_heads SET pending_operation_id=NULL
            WHERE workspace_id=$1 AND pending_operation_id=$2",&[&candidate.formal_workspace_id(),&candidate.operation_id]).map_err(storage)?;
        tx.commit().map_err(storage)
    }

    pub fn migration_memory_status(&self, workspace: &str, operation: &str) -> Result<Option<Value>, XingshiFormalError> {
        validate_identifier(workspace)?;
        validate_hash(operation)?;
        Ok(self.client()?.query_opt("SELECT row_to_json(candidate) FROM yichen_xingshi.formal_memory_migration_candidates
            AS candidate WHERE workspace_id=$1 AND operation_id=$2", &[&workspace,&operation]).map_err(storage)?.map(|row|row.get(0)))
    }

    pub fn activate_migration_memory(&self, candidate: &MigrationMemoryCandidate,
        now_ms: u64) -> Result<MigrationMemoryActivationReceipt, XingshiFormalError> {
        let status=self.migration_memory_status(&candidate.formal_workspace_id(),&candidate.operation_id)?.ok_or_else(pending)?;
        if status.get("candidate_sha256").and_then(Value::as_str)!=Some(candidate.sha256().map_err(|_|invalid())?.as_str()) {
            return Err(changed());
        }
        if let Some(receipt)=status.get("activation_receipt_json").filter(|value| !value.is_null()) {
            return serde_json::from_value(receipt.clone()).map_err(|_|invalid());
        }
        let completion_id=status.get("completion_information_id").and_then(Value::as_str).ok_or_else(pending)?;
        let completion_hash=status.get("completion_final_hash").and_then(Value::as_str).ok_or_else(pending)?;
        let completion_readback=self.formal_memory_recovery_readback(&candidate.formal_workspace_id(),completion_id,completion_hash)?.ok_or_else(pending)?;
        let sources={ let mut client=self.client()?;
            client.query("SELECT target_information_id,target_final_hash FROM yichen_xingshi.formal_memory_migration_sources
                WHERE workspace_id=$1 AND operation_id=$2 ORDER BY source_ordinal",&[&candidate.formal_workspace_id(),&candidate.operation_id]).map_err(storage)? };
        let mut source_readbacks=Vec::with_capacity(sources.len());
        for row in sources {
            let readback=self.formal_memory_recovery_readback(&candidate.formal_workspace_id(),&row.get::<_,String>(0),&row.get::<_,String>(1))?.ok_or_else(pending)?;
            source_readbacks.push(readback.readback_sha256);
        }
        let source_readbacks_sha256=canonical_sha256(&source_readbacks)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(storage)?;
        bounded_lock(&mut tx, &candidate.formal_workspace_id())?;
        let row = tx.query_opt("SELECT target_generation, expected_source_count, status, completion_origin_m01_seq,
            completion_information_id, completion_final_hash, completion_journal_content_hash, activation_receipt_json
            FROM yichen_xingshi.formal_memory_migration_candidates
            WHERE workspace_id=$1 AND operation_id=$2 AND candidate_sha256=$3 FOR UPDATE",
            &[&candidate.formal_workspace_id(),&candidate.operation_id,&candidate.sha256().map_err(|_|invalid())?]).map_err(storage)?.ok_or_else(changed)?;
        if let Some(receipt) = row.get::<_,Option<Value>>(7) {
            return serde_json::from_value(receipt).map_err(|_|invalid());
        }
        if row.get::<_,String>(2) != "journal_committed" { return Err(pending()); }
        assert_version(&mut tx, candidate)?;
        let generation:i64 = row.get(0);
        let completion_seq:i64 = row.get::<_,Option<i64>>(3).ok_or_else(pending)?;
        let completion_id:String = row.get(4);
        let completion_hash:String = row.get(5);
        let journal_hash:String = row.get(6);
        let checked_count: i64 = tx.query_one("SELECT count(*) FROM yichen_xingshi.formal_memory_migration_sources AS source
            JOIN yichen_xingshi.formal_memory_m01_origins AS origin ON origin.workspace_id=source.workspace_id
                AND origin.information_id=source.target_information_id AND origin.final_hash=source.target_final_hash
                AND origin.journal_content_hash=source.target_journal_content_hash AND origin.destination_kind='formal_memory'
            JOIN yichen_xingshi.formal_memory_records AS memory ON memory.workspace_id=origin.workspace_id
                AND memory.memory_id=origin.memory_id AND memory.origin_m01_seq=origin.origin_m01_seq
                AND memory.history_generation=$3
            JOIN yichen_xingshi.formal_memory_source_receipts AS receipt ON receipt.workspace_id=memory.workspace_id
                AND receipt.canonical_memory_id=memory.canonical_memory_id AND receipt.origin_m01_seq=origin.origin_m01_seq
                AND receipt.information_id=origin.information_id AND receipt.final_hash=origin.final_hash
                AND receipt.journal_content_hash=origin.journal_content_hash
            WHERE source.workspace_id=$1 AND source.operation_id=$2 AND origin.origin_m01_seq<$4
                AND yichen_xingshi.assert_current_formal_memory_payload(memory.workspace_id, memory.canonical_memory_id)",
            &[&candidate.formal_workspace_id(),&candidate.operation_id,&generation,&completion_seq]).map_err(storage)?.get(0);
        if checked_count != row.get::<_,i64>(1) { return Err(pending()); }
        let complete = tx.query_opt("SELECT receipt.receipt_sha256 FROM yichen_xingshi.formal_memory_m01_origins AS origin
            JOIN yichen_xingshi.formal_memory_records AS memory ON memory.workspace_id=origin.workspace_id
                AND memory.memory_id=origin.memory_id AND memory.origin_m01_seq=origin.origin_m01_seq AND memory.history_generation=$5
            JOIN yichen_xingshi.formal_memory_source_receipts AS receipt ON receipt.workspace_id=memory.workspace_id
                AND receipt.canonical_memory_id=memory.canonical_memory_id
            JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark ON watermark.workspace_id=origin.workspace_id
                AND watermark.highest_contiguous_origin_m01_seq >= origin.origin_m01_seq
            WHERE origin.workspace_id=$1 AND origin.origin_m01_seq=$2 AND origin.information_id=$3
                AND origin.final_hash=$4 AND origin.journal_content_hash=$6 AND origin.destination_kind='formal_memory'
                AND yichen_xingshi.assert_current_formal_memory_payload(memory.workspace_id, memory.canonical_memory_id)",
            &[&candidate.formal_workspace_id(),&completion_seq,&completion_id,&completion_hash,&generation,&journal_hash]).map_err(storage)?.ok_or_else(pending)?;
        let mut receipt = MigrationMemoryActivationReceipt { operation_id:candidate.operation_id.clone(),
            candidate_sha256:candidate.sha256().map_err(|_|invalid())?, workspace_id:candidate.formal_workspace_id().to_owned(),
            generation:to_u64(generation)?, source_count:to_u64(checked_count)?, completion_origin_m01_seq:to_u64(completion_seq)?,
            completion_information_id:completion_id, completion_final_hash:completion_hash,
            completion_journal_content_hash:journal_hash, completion_readback_sha256:complete.get(0),
            source_readbacks_sha256, activated_at_unix_ms:now_ms, receipt_sha256:String::new() };
        if completion_readback.source_receipt_sha256 != receipt.completion_readback_sha256
            || completion_readback.origin_m01_seq != receipt.completion_origin_m01_seq
            || completion_readback.journal_content_hash != receipt.completion_journal_content_hash { return Err(changed()); }
        receipt.completion_readback_sha256=completion_readback.readback_sha256;
        receipt.receipt_sha256=canonical_sha256(&receipt)?;
        let now=to_i64(now_ms)?;
        let updated=tx.execute("UPDATE yichen_xingshi.formal_memory_history_heads SET active_generation=$3,
            pending_operation_id=NULL, updated_at_unix_ms=$4 WHERE workspace_id=$1 AND pending_operation_id=$2",
            &[&candidate.formal_workspace_id(),&candidate.operation_id,&generation,&now]).map_err(storage)?;
        if updated != 1 { return Err(pending()); }
        tx.execute("UPDATE yichen_xingshi.formal_memory_migration_candidates SET status='active',activation_receipt_json=$3
            WHERE workspace_id=$1 AND operation_id=$2", &[&candidate.formal_workspace_id(),&candidate.operation_id,&serde_json::to_value(&receipt).map_err(|_|invalid())?]).map_err(storage)?;
        tx.execute("UPDATE yichen_xingshi.formal_memory_migration_sources AS source SET target_origin_m01_seq=origin.origin_m01_seq
            FROM yichen_xingshi.formal_memory_m01_origins AS origin WHERE source.workspace_id=$1 AND source.operation_id=$2
                AND origin.workspace_id=source.workspace_id AND origin.information_id=source.target_information_id",
            &[&candidate.formal_workspace_id(),&candidate.operation_id]).map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok(receipt)
    }
}
