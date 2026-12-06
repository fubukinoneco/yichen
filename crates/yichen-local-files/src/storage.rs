use crate::{FileError, LocalFileHostBinding, LocalFileSharedSourceBinding, RootBinding, hex};
use postgres::{Client, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    sync::{Condvar, Mutex},
};
use yichen_contracts::{
    LocalFileEffectFailure, LocalFileEffectReceipt, LocalFileEffectState, VerifiedTransferChunk,
};
use yichen_postgres_runtime::{MigrationDefinition, MigrationModuleId, MigrationSet};

#[cfg(feature = "worker-proof")]
mod request_admission_proof;
#[cfg(feature = "worker-proof")]
pub use request_admission_proof::RequestAdmissionCommitProof;

const SQL: &str = r#"
CREATE SCHEMA IF NOT EXISTS yichen_local_files;
CREATE TABLE IF NOT EXISTS yichen_local_files.roots (
 root_id text PRIMARY KEY, security_generation bigint NOT NULL CHECK(security_generation>0),
 binding_json jsonb NOT NULL
);
CREATE TABLE IF NOT EXISTS yichen_local_files.effects (
 actor_binding text NOT NULL, operation_id text NOT NULL, request_digest text NOT NULL,
 intent_json jsonb NOT NULL, state text NOT NULL,
 evidence_json jsonb NULL, receipt_json jsonb NULL,
 PRIMARY KEY(actor_binding,operation_id),
 CHECK(state IN ('prepared','effect_started','backup_moved','applied','rejected','reconcile_required'))
);
CREATE TABLE IF NOT EXISTS yichen_local_files.staging (
 staging_id text PRIMARY KEY, actor_binding text NOT NULL, root_id text NOT NULL,
 descriptor_json jsonb NOT NULL, staging_json jsonb NOT NULL
);
"#;

const ORDERED_SQL: &str = r#"
CREATE TABLE yichen_local_files.host_binding (
 singleton boolean PRIMARY KEY CHECK(singleton), binding_json jsonb NOT NULL
);
CREATE TABLE yichen_local_files.effect_sequence (
 singleton boolean PRIMARY KEY CHECK(singleton), next_sequence bigint NOT NULL CHECK(next_sequence>0)
);
INSERT INTO yichen_local_files.effect_sequence VALUES(true,1);
CREATE TABLE yichen_local_files.effect_queue (
 sequence bigint PRIMARY KEY CHECK(sequence>0), actor_binding text NOT NULL, operation_id text NOT NULL,
 state text NOT NULL CHECK(state IN ('queued','running','finished')),
 UNIQUE(actor_binding,operation_id),
 FOREIGN KEY(actor_binding,operation_id) REFERENCES yichen_local_files.effects(actor_binding,operation_id)
);
CREATE INDEX effect_queue_pending ON yichen_local_files.effect_queue(sequence) WHERE state<>'finished';
"#;

pub const LOCAL_FILE_EFFECT_QUEUE_LIMIT: usize = 256;

pub fn local_files_migration_set() -> Result<MigrationSet, FileError> {
    MigrationSet::new(
        MigrationModuleId::new("yichen.localfiles").map_err(|_| FileError::InvalidRequest)?,
        vec![
            MigrationDefinition::new(1, SQL).map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(2, ORDERED_SQL).map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(3, crate::entity_effects::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(4, crate::private_control::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(5, crate::directory_publication::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(6, crate::overwrite_effects::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(7, crate::receiver_preparation::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(8, crate::native_source_preparation::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(9, crate::receiver_lifecycle::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(10, crate::selected_destination_storage::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(11, crate::directory_publication::SHARING_SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(12, crate::native_transfer_request::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(13, crate::native_transfer_request::FINISH_SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(14, crate::directory_permission::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(15, crate::recycle_purge_schema::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(16, crate::overwrite_effects::SELECTED_SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(17, crate::cross_volume_move_schema::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(18, crate::navigation_shortcuts::SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(19, crate::recycle_purge_schema::PURGE_ORDER_SQL)
                .map_err(|_| FileError::InvalidRequest)?,
            MigrationDefinition::new(20, crate::entity_effects::RECYCLE_EXCLUSION_LOOKUP_SQL)
                .map_err(|_| FileError::InvalidRequest)?,
        ],
    )
    .map_err(|_| FileError::InvalidRequest)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoredIntent {
    pub actor_binding: String,
    pub operation_id: String,
    pub request_digest: String,
    pub payload: serde_json::Value,
    pub state: LocalFileEffectState,
    pub receipt: Option<LocalFileEffectReceipt>,
    pub accepted_sequence: Option<u64>,
}

#[derive(Default)]
struct EffectQueue {
    pending: BTreeSet<u64>,
    running: Option<u64>,
    healthy: bool,
}
struct HostActivation {
    binding: LocalFileHostBinding,
    #[cfg(windows)]
    _lease: std::sync::Arc<yichen_file_native::NativeDomainOwnerLease>,
}

/// Must use a separate connection from the final authorization transaction.
/// `start_effect` commits before the OS call, so a crash cannot erase its intent.
pub struct PostgresLocalFileStore {
    client: Mutex<Client>,
    effect_client: Mutex<Client>,
    host: Mutex<Option<HostActivation>>,
    queue: Mutex<EffectQueue>,
    queue_changed: Condvar,
    #[cfg(feature = "worker-proof")]
    request_admission_ack_fault: Mutex<Option<request_admission_proof::RequestAdmissionAckFault>>,
}
impl PostgresLocalFileStore {
    /// Both connections belong to the personal file module database, not A1's
    /// server database. The intent connection must not share the effect mutex.
    pub fn new(intent_client: Client, effect_client: Client) -> Self {
        Self {
            client: Mutex::new(intent_client),
            effect_client: Mutex::new(effect_client),
            host: Mutex::new(None),
            queue: Mutex::new(EffectQueue::default()),
            queue_changed: Condvar::new(),
            #[cfg(feature = "worker-proof")]
            request_admission_ack_fault: Mutex::new(None),
        }
    }
    #[cfg(windows)]
    pub(crate) fn ordered_effect_idle(&self) -> bool {
        self.queue.try_lock().is_ok_and(|queue| queue.running.is_none())
    }
    #[cfg(windows)]
    pub(crate) fn native_owner_lease(&self) -> Result<std::sync::Arc<yichen_file_native::NativeDomainOwnerLease>, FileError> {
        self.host.lock().map_err(|_| FileError::Unavailable)?.as_ref()
            .map(|active| active._lease.clone()).ok_or(FileError::Unavailable)
    }
    /// Only the Windows native provider is currently implemented. Retain the
    /// kernel lease until every Arc-held native call has really returned.
    pub(crate) fn bind_host(&self, binding: &LocalFileHostBinding) -> Result<(), FileError> {
        binding.validate()?;
        let mut active = self.host.lock().map_err(|_| FileError::Unavailable)?;
        if let Some(active) = active.as_ref() {
            return if active.binding.same_storage_owner(binding)
                && (binding.shared_server_workspace_id.is_none()
                    || self.shared_source_binding()?.workspace_id
                        == binding.shared_server_workspace_id)
            {
                Ok(())
            } else {
                Err(FileError::Conflict)
            };
        }
        #[cfg(not(windows))]
        return Err(FileError::Unavailable);
        #[cfg(windows)]
        {
            let mut client = self.client()?;
            let database: String = client
                .query_one("SELECT current_database()", &[])
                .map_err(db)?
                .get(0);
            let key = hex(&Sha256::digest(
                serde_json::to_vec(&(
                    "system.local_file_manager",
                    database,
                    &binding.owner_person_id,
                    &binding.personal_workspace_id,
                ))
                .map_err(|_| FileError::StorageIntegrity)?,
            ));
            let lease = std::sync::Arc::new(yichen_file_native::NativeDomainOwnerLease::acquire(&key)?);
            let mut tx = client.transaction().map_err(db)?;
            let value = serde_json::to_value(binding).map_err(|_| FileError::StorageIntegrity)?;
            tx.execute("INSERT INTO yichen_local_files.host_binding VALUES(true,$1) ON CONFLICT DO NOTHING", &[&value]).map_err(db)?;
            let saved: serde_json::Value = tx.query_one("SELECT binding_json FROM yichen_local_files.host_binding WHERE singleton=true FOR UPDATE", &[]).map_err(db)?.get(0);
            let saved: LocalFileHostBinding =
                serde_json::from_value(saved).map_err(|_| FileError::StorageIntegrity)?;
            if !saved.same_storage_owner(binding) {
                return Err(FileError::Conflict);
            }
            let initial_source = &saved.shared_server_workspace_id;
            let initial_version: i64 = if initial_source.is_some() { 1 } else { 0 };
            tx.execute("INSERT INTO yichen_local_files.shared_source_binding VALUES(true,$1,$2) ON CONFLICT DO NOTHING",
                &[initial_source, &initial_version]).map_err(db)?;
            let source: Option<String> = tx.query_one(
                "SELECT workspace_id FROM yichen_local_files.shared_source_binding WHERE singleton=true", &[])
                .map_err(db)?.get(0);
            if binding.shared_server_workspace_id.is_some()
                && binding.shared_server_workspace_id != source
            {
                return Err(FileError::Conflict);
            }
            // The previous native owner is no longer alive. Never replay a
            // dispatched item; unstarted items terminate without touching files.
            for row in tx.query("SELECT e.actor_binding,e.operation_id,e.state,q.sequence,e.request_digest,e.intent_json,s.staging_json,s.descriptor_json,s.preparation_state FROM yichen_local_files.effects e LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) LEFT JOIN yichen_local_files.staging s USING(actor_binding,operation_id) WHERE e.receipt_json IS NULL ORDER BY q.sequence NULLS LAST", &[]).map_err(db)? {
                let state: String = row.get(2);
                let unstarted = state == "prepared";
                if unstarted && row.get::<_, Option<i64>>(3).is_none()
                    && row.get::<_, Option<String>>(8).as_deref() == Some("bound") {
                    if let (Some(stage), Some(descriptor)) = (row.get::<_, Option<serde_json::Value>>(6), row.get::<_, Option<serde_json::Value>>(7)) {
                        let intent = StoredIntent { actor_binding: row.get(0), operation_id: row.get(1),
                            request_digest: row.get(4), payload: row.get(5), state: LocalFileEffectState::Prepared,
                            receipt: None, accepted_sequence: None };
                        // This exact local reservation may already have preceded
                        // remote acceptance. It has not entered our effect FIFO.
                        if crate::domain::persistent_download_commit_reservation(&intent, &stage, &descriptor, binding)? {
                            continue;
                        }
                    }
                }
                let receipt = LocalFileEffectReceipt {
                    operation_id: row.get(1),
                    state: if unstarted { LocalFileEffectState::Rejected } else { LocalFileEffectState::ReconcileRequired },
                    accepted_sequence: row.get::<_, Option<i64>>(3).map(sequence).transpose()?,
                    failure: if unstarted { Some(LocalFileEffectFailure::StaleReference) } else { None },
                    entry: None, recycle_id: None,
                };
                tx.execute("UPDATE yichen_local_files.effects SET state=$3,receipt_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND receipt_json IS NULL", &[&row.get::<_, String>(0), &receipt.operation_id, &state_name(receipt.state), &serde_json::to_value(&receipt).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)?;
            }
            tx.execute("UPDATE yichen_local_files.effect_queue SET state='finished' WHERE state<>'finished'", &[]).map_err(db)?;
            tx.commit().map_err(db)?;
            self.queue
                .lock()
                .map_err(|_| FileError::Unavailable)?
                .healthy = true;
            *active = Some(HostActivation {
                binding: binding.clone(),
                _lease: lease,
            });
            Ok(())
        }
    }

    pub(crate) fn shared_source_binding(&self) -> Result<LocalFileSharedSourceBinding, FileError> {
        crate::read_diagnostics::query(crate::read_diagnostics::ReadQuery::SharedSource);
        let row = self.client()?.query_one(
            "SELECT workspace_id,version FROM yichen_local_files.shared_source_binding WHERE singleton=true", &[])
            .map_err(db)?;
        let workspace_id: Option<String> = row.get(0);
        let version =
            u64::try_from(row.get::<_, i64>(1)).map_err(|_| FileError::StorageIntegrity)?;
        if workspace_id.is_some() != (version > 0) {
            return Err(FileError::StorageIntegrity);
        }
        Ok(LocalFileSharedSourceBinding {
            workspace_id,
            version,
        })
    }

    pub(crate) fn attach_shared_source(
        tx: &mut Transaction<'_>,
        workspace_id: &str,
        expected_version: u64,
    ) -> Result<LocalFileSharedSourceBinding, FileError> {
        let row = tx.query_one(
            "SELECT workspace_id,version FROM yichen_local_files.shared_source_binding WHERE singleton=true FOR UPDATE", &[])
            .map_err(db)?;
        let existing: Option<String> = row.get(0);
        let version =
            u64::try_from(row.get::<_, i64>(1)).map_err(|_| FileError::StorageIntegrity)?;
        match existing {
            Some(existing) if existing == workspace_id => Ok(LocalFileSharedSourceBinding {
                workspace_id: Some(existing),
                version,
            }),
            Some(_) => Err(FileError::Conflict),
            None if version == 0 && expected_version == 0 => {
                tx.execute("UPDATE yichen_local_files.shared_source_binding SET workspace_id=$1,version=1 WHERE singleton=true", &[&workspace_id])
                    .map_err(db)?;
                Ok(LocalFileSharedSourceBinding {
                    workspace_id: Some(workspace_id.into()),
                    version: 1,
                })
            }
            None => Err(FileError::Conflict),
        }
    }

    /// Admission has no A1 lease and no native handle. Sequence allocation and
    /// idempotent insertion commit together before the caller begins waiting.
    pub(crate) fn with_ordered_effect(
        &self,
        intent: &StoredIntent,
        effect: impl FnOnce(&StoredIntent) -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        let mut queue = self.queue.lock().map_err(|_| FileError::Unavailable)?;
        if !queue.healthy {
            return Err(if intent.accepted_sequence.is_some() {
                FileError::IntakeUncertain
            } else {
                FileError::StorageUnavailable
            });
        }
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let existing = tx.query_opt("SELECT sequence,state FROM yichen_local_files.effect_queue WHERE actor_binding=$1 AND operation_id=$2", &[&intent.actor_binding, &intent.operation_id]).map_err(db)?;
        let admitted = if let Some(row) = existing {
            let value = sequence(row.get(0))?;
            if row.get::<_, String>(1) == "finished" {
                drop(tx);
                drop(client);
                drop(queue);
                return self.stored_outcome(intent);
            }
            value
        } else {
            if queue.pending.len() >= LOCAL_FILE_EFFECT_QUEUE_LIMIT {
                let receipt = LocalFileEffectReceipt {
                    operation_id: intent.operation_id.clone(),
                    state: LocalFileEffectState::Rejected,
                    accepted_sequence: None,
                    failure: Some(LocalFileEffectFailure::LimitExceeded),
                    entry: None,
                    recycle_id: None,
                };
                tx.execute("UPDATE yichen_local_files.effects SET state='rejected',receipt_json=$3 WHERE actor_binding=$1 AND operation_id=$2 AND state='prepared' AND receipt_json IS NULL", &[&intent.actor_binding, &intent.operation_id, &serde_json::to_value(receipt).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)?;
                if tx.commit().is_err() {
                    queue.healthy = false;
                    self.queue_changed.notify_all();
                    return Err(FileError::IntakeUncertain);
                }
                return Err(FileError::LimitExceeded);
            }
            let next: i64 = tx.query_one("UPDATE yichen_local_files.effect_sequence SET next_sequence=next_sequence+1 WHERE singleton=true RETURNING next_sequence-1", &[]).map_err(db)?.get(0);
            tx.execute(
                "INSERT INTO yichen_local_files.effect_queue VALUES($1,$2,$3,'queued')",
                &[&next, &intent.actor_binding, &intent.operation_id],
            )
            .map_err(db)?;
            sequence(next)?
        };
        if tx.commit().is_err() {
            // A lost admission ACK might have persisted a sequence. Freeze
            // dispatch rather than allowing an untracked earlier item to be skipped.
            queue.healthy = false;
            self.queue_changed.notify_all();
            return Err(FileError::IntakeUncertain);
        }
        drop(client);
        queue.pending.insert(admitted);
        loop {
            if !queue.healthy {
                return Err(FileError::IntakeUncertain);
            }
            if !queue.pending.contains(&admitted) {
                drop(queue);
                return self.stored_outcome(intent);
            }
            if queue.pending.first() == Some(&admitted) && queue.running.is_none() {
                queue.running = Some(admitted);
                break;
            }
            queue = self
                .queue_changed
                .wait(queue)
                .map_err(|_| FileError::Unavailable)?;
        }
        drop(queue);
        let mut turn = EffectTurn {
            store: self,
            intent,
            sequence: admitted,
            settled: false,
        };
        let admitted_intent = self
            .load(&intent.actor_binding, &intent.operation_id)?
            .ok_or(FileError::StorageIntegrity)?;
        self.client()?.execute("UPDATE yichen_local_files.effect_queue SET state='running' WHERE sequence=$1 AND state='queued'", &[&i64::try_from(admitted).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)?;
        let result = effect(&admitted_intent);
        let settled = self.settle_ordered(intent, &result);
        turn.settled = true;
        self.release_turn(admitted, settled.is_ok());
        match settled.map_err(|_| FileError::EffectUncertain)? {
            LocalFileEffectState::ReconcileRequired => Err(FileError::EffectUncertain),
            LocalFileEffectState::Rejected => self.stored_outcome(intent),
            _ => result,
        }
    }
    /// A read-only prefix of the original persistent FIFO. Admission and the
    /// sequence counter commit together; unfinished turns bound this prefix.
    /// Host recovery finishes abandoned turns without replay and never resets
    /// the counter, so this boundary does not move backwards across restart.
    pub(crate) fn completed_effect_sequence(&self) -> Result<u64, FileError> {
        let row = self.client()?.query_one(
            "SELECT s.next_sequence,(SELECT MIN(sequence) FROM yichen_local_files.effect_queue WHERE state<>'finished') FROM yichen_local_files.effect_sequence s WHERE singleton=true",
            &[],
        ).map_err(db)?;
        completed_sequence_prefix(row.get(0), row.get(1))
    }
    fn stored_outcome(&self, intent: &StoredIntent) -> Result<LocalFileEffectReceipt, FileError> {
        let stored = self
            .load(&intent.actor_binding, &intent.operation_id)?
            .ok_or(FileError::StorageIntegrity)?;
        let receipt = stored.receipt.clone().ok_or(FileError::EffectUncertain)?;
        match receipt.state {
            LocalFileEffectState::Applied | LocalFileEffectState::Partial => Ok(receipt),
            LocalFileEffectState::Prepared if (stored.payload.get("cross_volume_file_move").is_some() || stored.payload.get("cross_volume_directory_move").is_some())
                && stored.state == receipt.state && receipt.accepted_sequence == stored.accepted_sequence
                && receipt.accepted_sequence.is_some() && receipt.failure.is_none() => {
                    self.verify_cross_volume_prepared_receipt(&stored)?;
                    Ok(receipt)
                }
            LocalFileEffectState::Rejected | LocalFileEffectState::Restored => Err(failure_error(
                receipt.failure.ok_or(FileError::StorageIntegrity)?,
            )),
            _ => Err(FileError::EffectUncertain),
        }
    }
    fn settle_ordered(
        &self,
        intent: &StoredIntent,
        result: &Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectState, FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let row = tx.query_one("SELECT e.state,e.receipt_json,q.sequence FROM yichen_local_files.effects e JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.operation_id=$2 FOR UPDATE OF e,q", &[&intent.actor_binding, &intent.operation_id]).map_err(db)?;
        let mut terminal = parse_state(row.get::<_, String>(0).as_str())?;
        if row.get::<_, Option<serde_json::Value>>(1).is_none() {
            let unstarted = row.get::<_, String>(0) == "prepared";
            let receipt = LocalFileEffectReceipt {
                operation_id: intent.operation_id.clone(),
                state: if unstarted {
                    LocalFileEffectState::Rejected
                } else {
                    LocalFileEffectState::ReconcileRequired
                },
                accepted_sequence: Some(sequence(row.get(2))?),
                failure: if unstarted {
                    Some(error_failure(
                        result
                            .as_ref()
                            .err()
                            .copied()
                            .unwrap_or(FileError::StorageIntegrity),
                    ))
                } else {
                    None
                },
                entry: None,
                recycle_id: None,
            };
            terminal = receipt.state;
            tx.execute("UPDATE yichen_local_files.effects SET state=$3,receipt_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND receipt_json IS NULL", &[&intent.actor_binding, &intent.operation_id, &state_name(receipt.state), &serde_json::to_value(receipt).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)?;
        }
        tx.execute("UPDATE yichen_local_files.effect_queue SET state='finished' WHERE actor_binding=$1 AND operation_id=$2", &[&intent.actor_binding, &intent.operation_id]).map_err(db)?;
        tx.commit().map_err(|_| FileError::EffectUncertain)?;
        Ok(terminal)
    }
    fn release_turn(&self, accepted: u64, healthy: bool) {
        let mut queue = self
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        queue.running = None;
        queue.pending.remove(&accepted);
        queue.healthy &= healthy;
        self.queue_changed.notify_all();
    }
    /// Only use after an explicit native refusal that proves no effect occurred.
    pub(crate) fn reject_native_refusal(
        &self,
        intent: &StoredIntent,
        error: FileError,
    ) -> Result<(), FileError> {
        let receipt = LocalFileEffectReceipt {
            operation_id: intent.operation_id.clone(),
            state: LocalFileEffectState::Rejected,
            accepted_sequence: intent.accepted_sequence,
            failure: Some(error_failure(error)),
            entry: None,
            recycle_id: None,
        };
        if self.client()?.execute("UPDATE yichen_local_files.effects SET state='rejected',receipt_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3 AND state IN ('prepared','effect_started') AND receipt_json IS NULL", &[&intent.actor_binding, &intent.operation_id, &intent.request_digest, &serde_json::to_value(receipt).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        Ok(())
    }
    pub fn with_effect_transaction<T>(
        &self,
        effect: impl FnOnce(&mut Transaction<'_>) -> Result<T, FileError>,
    ) -> Result<T, FileError> {
        let mut client = self
            .effect_client
            .lock()
            .map_err(|_| FileError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        let result = effect(&mut tx)?;
        // A commit error does not establish that an OS effect failed. Its
        // independently durable started intent remains queryable.
        tx.commit().map_err(|_| FileError::EffectUncertain)?;
        Ok(result)
    }
    pub(crate) fn client(&self) -> Result<std::sync::MutexGuard<'_, Client>, FileError> {
        self.client
            .lock()
            .map_err(|_| FileError::StorageUnavailable)
    }
    pub(crate) fn roots(&self) -> Result<Vec<RootBinding>, FileError> {
        crate::read_diagnostics::query(crate::read_diagnostics::ReadQuery::Roots);
        self.client()?
            .query(
                "SELECT binding_json FROM yichen_local_files.roots ORDER BY root_id",
                &[],
            )
            .map_err(db)?
            .into_iter()
            .map(|row| serde_json::from_value(row.get(0)).map_err(|_| FileError::StorageIntegrity))
            .collect()
    }

    pub(crate) fn private_control_reservations(&self) -> Result<Vec<crate::private_control::PrivateControlReservation>, FileError> {
        crate::read_diagnostics::query(crate::read_diagnostics::ReadQuery::PrivateReservations);
        self.client()?.query("SELECT binding_json FROM yichen_local_files.private_control_reservations WHERE state<>'refused'", &[])
            .map_err(db)?.into_iter().map(|row| serde_json::from_value(row.get(0)).map_err(|_| FileError::StorageIntegrity)).collect()
    }

    pub(crate) fn reserve_private_control(
        &self,
        intent: &StoredIntent,
        binding: &crate::private_control::PrivateControlReservation,
    ) -> Result<(), FileError> {
        if binding.parent.creation_time <= 0 || binding.created.is_some() {
            return Err(FileError::StorageIntegrity);
        }
        let crate::private_control::PrivateControlLocation::BoundRoot { root_id, root_generation } = &binding.location
            else { return Err(FileError::StorageIntegrity); };
        let generation = i64::try_from(*root_generation).map_err(|_| FileError::StorageIntegrity)?;
        let parent_key = format!("{}:{:016x}", crate::identity_anchor(binding.parent.identity), binding.parent.creation_time);
        let slot = String::from_utf16(&binding.name_utf16).map_err(|_| FileError::StorageIntegrity)?;
        let value = serde_json::to_value(binding).map_err(|_| FileError::StorageIntegrity)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let current: i64 = tx.query_one("SELECT security_generation FROM yichen_local_files.roots WHERE root_id=$1", &[&root_id]).map_err(db)?.get(0);
        if current != generation { return Err(FileError::StaleReference); }
        if tx.execute("INSERT INTO yichen_local_files.private_control_reservations(actor_binding,operation_id,root_id,root_generation,parent_key,slot_name,binding_json,state) VALUES($1,$2,$3,$4,$5,$6,$7,'reserved') ON CONFLICT DO NOTHING",
            &[&intent.actor_binding, &intent.operation_id, &root_id, &generation, &parent_key, &slot, &value]).map_err(db)? != 1 {
            return Err(FileError::Conflict);
        }
        if tx.execute("UPDATE yichen_local_files.effects SET state='effect_started',evidence_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3 AND state='prepared' AND receipt_json IS NULL",
            &[&intent.actor_binding, &intent.operation_id, &intent.request_digest, &value]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        tx.commit().map_err(|_| FileError::EffectUncertain)
    }

    pub(crate) fn private_control_created(
        &self,
        intent: &StoredIntent,
        reserved: &crate::private_control::PrivateControlReservation,
        created: &crate::private_control::PrivateControlReservation,
    ) -> Result<(), FileError> {
        let mut unchanged = created.clone();
        unchanged.created = None;
        if &unchanged != reserved { return Err(FileError::StorageIntegrity); }
        if created.created.is_none_or(|proof| proof.creation_time <= 0
            || proof.identity.scheme() != created.parent.identity.scheme()
            || proof.identity.volume() != created.parent.identity.volume()) {
            return Err(FileError::EffectUncertain);
        }
        let previous = serde_json::to_value(reserved).map_err(|_| FileError::StorageIntegrity)?;
        let value = serde_json::to_value(created).map_err(|_| FileError::StorageIntegrity)?;
        if self.client()?.execute("UPDATE yichen_local_files.private_control_reservations SET state='created',binding_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND state='reserved' AND binding_json=$3",
            &[&intent.actor_binding, &intent.operation_id, &previous, &value]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        Ok(())
    }

    pub(crate) fn refuse_private_control(&self, intent: &StoredIntent) -> Result<(), FileError> {
        if self.client()?.execute("UPDATE yichen_local_files.private_control_reservations SET state='refused' WHERE actor_binding=$1 AND operation_id=$2 AND state='reserved'", &[&intent.actor_binding, &intent.operation_id]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        Ok(())
    }

    pub(crate) fn bind_private_control_reservation(
        tx: &mut Transaction<'_>,
        intent: &StoredIntent,
        created: &crate::private_control::PrivateControlReservation,
    ) -> Result<(), FileError> {
        let value = serde_json::to_value(created).map_err(|_| FileError::StorageIntegrity)?;
        if tx.execute("UPDATE yichen_local_files.private_control_reservations SET state='bound' WHERE actor_binding=$1 AND operation_id=$2 AND state='created' AND binding_json=$3",
            &[&intent.actor_binding, &intent.operation_id, &value]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        Ok(())
    }
    pub(crate) fn save_root(
        tx: &mut Transaction<'_>,
        binding: &RootBinding,
        expected: Option<u64>,
    ) -> Result<(), FileError> {
        Self::save_root_with_rebind(tx, binding, expected, false)
    }
    pub(crate) fn save_root_with_rebind(
        tx: &mut Transaction<'_>,
        binding: &RootBinding,
        expected: Option<u64>,
        owner_confirmed_rebind: bool,
    ) -> Result<(), FileError> {
        root_lock(tx, &binding.root_id)?;
        let value = serde_json::to_value(binding).map_err(|_| FileError::StorageIntegrity)?;
        let generation =
            i64::try_from(binding.security_generation).map_err(|_| FileError::InvalidRequest)?;
        let changed = if let Some(expected) = expected {
            let expected = i64::try_from(expected).map_err(|_| FileError::InvalidRequest)?;
            tx.execute("UPDATE yichen_local_files.roots SET security_generation=$2,binding_json=$3 WHERE root_id=$1 AND security_generation=$4 AND ($5 OR COALESCE(binding_json->'identity_quarantine','null'::jsonb)='null'::jsonb)", &[&binding.root_id,&generation,&value,&expected,&owner_confirmed_rebind]).map_err(db)?
        } else {
            tx.execute(
                "INSERT INTO yichen_local_files.roots VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
                &[&binding.root_id, &generation, &value],
            )
            .map_err(db)?
        };
        if changed != 1 {
            return Err(FileError::Conflict);
        }
        Ok(())
    }

    /// Security observation, not a filesystem effect. Never wait for a final
    /// effect connection/turn or a row already locked by that same effect.
    pub(crate) fn quarantine_root(
        &self,
        root: &RootBinding,
        reason: crate::RootIdentityContradiction,
    ) -> Result<(), FileError> {
        let generation =
            i64::try_from(root.security_generation).map_err(|_| FileError::StorageIntegrity)?;
        let identity =
            serde_json::to_value(root.identity).map_err(|_| FileError::StorageIntegrity)?;
        let continuity =
            serde_json::to_value(&root.continuity).map_err(|_| FileError::StorageIntegrity)?;
        let marker = serde_json::to_value(crate::RootIdentityQuarantine {
            version: 1,
            security_generation: root.security_generation,
            reason,
        })
        .map_err(|_| FileError::StorageIntegrity)?;
        let mut client = self
            .client
            .try_lock()
            .map_err(|_| FileError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        tx.batch_execute("SET LOCAL lock_timeout='50ms'; SET LOCAL statement_timeout='500ms'")
            .map_err(db)?;
        let changed = tx.execute("UPDATE yichen_local_files.roots SET binding_json=jsonb_set(binding_json,'{identity_quarantine}',$5,true) WHERE root_id=$1 AND security_generation=$2 AND binding_json->'identity'=$3 AND COALESCE(binding_json->'continuity','null'::jsonb)=$4 AND COALESCE(binding_json->'identity_quarantine','null'::jsonb)='null'::jsonb",
            &[&root.root_id, &generation, &identity, &continuity, &marker]).map_err(db)?;
        if changed == 0 {
            let same_quarantined = tx.query_opt("SELECT 1 FROM yichen_local_files.roots WHERE root_id=$1 AND security_generation=$2 AND binding_json->'identity'=$3 AND COALESCE(binding_json->'continuity','null'::jsonb)=$4 AND COALESCE(binding_json->'identity_quarantine','null'::jsonb)<>'null'::jsonb",
                &[&root.root_id, &generation, &identity, &continuity]).map_err(db)?.is_some();
            if !same_quarantined {
                return Err(FileError::StaleReference);
            }
        }
        tx.commit().map_err(|_| FileError::IntakeUncertain)
    }
    pub(crate) fn load_root(
        tx: &mut Transaction<'_>,
        root_id: &str,
    ) -> Result<RootBinding, FileError> {
        let row = tx
            .query_opt(
                "SELECT binding_json FROM yichen_local_files.roots WHERE root_id=$1",
                &[&root_id],
            )
            .map_err(db)?
            .ok_or(FileError::Denied)?;
        serde_json::from_value(row.get(0)).map_err(|_| FileError::StorageIntegrity)
    }
    pub(crate) fn prepare(&self, intent: &StoredIntent) -> Result<StoredIntent, FileError> {
        {
            let mut client = self.client()?;
            let mut tx = client.transaction().map_err(db)?;
            operation_namespace_lock(&mut tx, &intent.actor_binding)?;
            Self::check_reserved_move_phase(&mut tx, intent)?;
            Self::check_retirement_intake(&mut tx, intent)?;
            if let Some(source) = crate::native_source_preparation::load_original(&mut tx,
                &intent.actor_binding, &intent.operation_id)? {
                let receiver = crate::receiver_preparation::load_original(&mut tx,
                    &intent.actor_binding, &intent.operation_id)?.ok_or(FileError::Conflict)?;
                crate::domain::check_personal_transfer_effect(intent, &receiver, &source)?;
            }
            if let Some(row) = tx.query_opt("SELECT preparation_state,staging_json,descriptor_json FROM yichen_local_files.staging WHERE actor_binding=$1 AND operation_id=$2 FOR UPDATE",
                &[&intent.actor_binding, &intent.operation_id]).map_err(db)? {
                let binding: Option<serde_json::Value> = row.get(1);
                let descriptor: Option<serde_json::Value> = row.get(2);
                if row.get::<_, Option<String>>(0).as_deref() != Some("bound")
                    || binding.as_ref() != intent.payload.get("binding")
                    || descriptor.as_ref() != intent.payload.get("descriptor") {
                    return Err(FileError::Conflict);
                }
            }
            tx.execute("INSERT INTO yichen_local_files.effects(actor_binding,operation_id,request_digest,intent_json,state) VALUES($1,$2,$3,$4,'prepared') ON CONFLICT DO NOTHING", &[&intent.actor_binding,&intent.operation_id,&intent.request_digest,&intent.payload]).map_err(db)?;
            tx.commit().map_err(|_| FileError::IntakeUncertain)?;
        }
        let stored = self
            .load(&intent.actor_binding, &intent.operation_id)?
            .ok_or(FileError::StorageIntegrity)?;
        if stored.request_digest != intent.request_digest {
            return Err(FileError::Conflict);
        }
        Ok(stored)
    }
    pub(crate) fn reject_unprepared(&self, rejected: &StoredIntent) -> Result<StoredIntent, FileError> {
        let receipt = rejected.receipt.as_ref().ok_or(FileError::StorageIntegrity)?;
        if rejected.state != LocalFileEffectState::Rejected || rejected.accepted_sequence.is_some()
            || receipt.operation_id != rejected.operation_id || receipt.state != LocalFileEffectState::Rejected
            || receipt.accepted_sequence.is_some() || receipt.failure.is_none()
            || receipt.entry.is_some() || receipt.recycle_id.is_some() { return Err(FileError::StorageIntegrity); }
        let receipt_json = serde_json::to_value(receipt).map_err(|_| FileError::StorageIntegrity)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        operation_namespace_lock(&mut tx, &rejected.actor_binding)?;
        Self::check_reserved_move_phase(&mut tx, rejected)?;
        if let Some(original) = request_admission_original(&mut tx, rejected)? { return Ok(original); }
        Self::check_retirement_intake(&mut tx, rejected)?;
        if tx.query_opt("SELECT 1 FROM yichen_local_files.native_source_preparations WHERE actor_binding=$1 AND operation_id=$2",
            &[&rejected.actor_binding, &rejected.operation_id]).map_err(db)?.is_some()
            || tx.query_opt("SELECT 1 FROM yichen_local_files.staging WHERE actor_binding=$1 AND operation_id=$2",
                &[&rejected.actor_binding, &rejected.operation_id]).map_err(db)?.is_some() {
            return Err(FileError::Conflict);
        }
        let inserted = tx.execute("INSERT INTO yichen_local_files.effects(actor_binding,operation_id,request_digest,intent_json,state,receipt_json) VALUES($1,$2,$3,$4,'rejected',$5) ON CONFLICT DO NOTHING",
            &[&rejected.actor_binding, &rejected.operation_id, &rejected.request_digest, &rejected.payload, &receipt_json]).map_err(db)?;
        if inserted == 0 {
            // A concurrent original inserter may not use the namespace lock.
            return request_admission_original(&mut tx, rejected)?.ok_or(FileError::IntakeUncertain);
        }
        if inserted != 1 { return Err(FileError::IntakeUncertain); }
        tx.commit().map_err(|_| FileError::IntakeUncertain)?;
        drop(client);
        #[cfg(feature = "worker-proof")]
        self.request_admission_after_commit_proof(rejected)?;
        Ok(rejected.clone())
    }
    pub(crate) fn load(
        &self,
        actor: &str,
        operation: &str,
    ) -> Result<Option<StoredIntent>, FileError> {
        let row = self.client()?.query_opt("SELECT e.request_digest,e.intent_json,e.state,e.receipt_json,q.sequence FROM yichen_local_files.effects e LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.operation_id=$2", &[&actor,&operation]).map_err(db)?;
        row.map(|row| {
            Ok(StoredIntent {
                actor_binding: actor.into(),
                operation_id: operation.into(),
                request_digest: row.get(0),
                payload: row.get(1),
                state: parse_state(row.get::<_, String>(2).as_str())?,
                receipt: row
                    .get::<_, Option<serde_json::Value>>(3)
                    .map(|value| {
                        serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)
                    })
                    .transpose()?,
                accepted_sequence: row.get::<_, Option<i64>>(4).map(sequence).transpose()?,
            })
        })
        .transpose()
    }
    /// Only persisted directory observations that can still mask a current
    /// loc. The partial index and byte-ordered keyset exclude other file-effect
    /// history; startup recovery may already have changed the original state.
    pub(crate) fn directory_permission_proof_page(&self, after: (&str, &str), limit: u16)
        -> Result<Vec<StoredIntent>, FileError> {
        if limit == 0 || limit > 512 { return Err(FileError::LimitExceeded); }
        self.client()?.query(r#"
SELECT e.actor_binding,e.operation_id,e.request_digest,e.intent_json,e.state,e.receipt_json,q.sequence
FROM yichen_local_files.effects e LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id)
WHERE e.intent_json ? 'directory_binding_retirement'
 AND (e.actor_binding COLLATE "C",e.operation_id COLLATE "C")>($1 COLLATE "C",$2 COLLATE "C")
 AND CASE WHEN jsonb_typeof(e.intent_json#>'{directory_binding_retirement,expected,root_id}')='string'
  AND jsonb_typeof(e.intent_json#>'{directory_binding_retirement,expected,root_generation}')='number'
  AND e.intent_json#>>'{directory_binding_retirement,expected,root_generation}' ~ '^[1-9][0-9]{0,18}$'
  AND jsonb_typeof(e.intent_json#>'{directory_binding_retirement,expected,location_json,registered_sequence}')='number'
  AND e.intent_json#>>'{directory_binding_retirement,expected,location_json,registered_sequence}' ~ '^[1-9][0-9]{0,18}$'
  AND jsonb_typeof(e.intent_json#>'{directory_binding_retirement,expected,location_json,entry,path}')='array'
  AND jsonb_typeof(e.intent_json#>'{directory_binding_retirement,through_sequence}')='number'
  AND e.intent_json#>>'{directory_binding_retirement,through_sequence}' ~ '^[1-9][0-9]{0,18}$'
 THEN CASE WHEN (e.intent_json#>>'{directory_binding_retirement,expected,root_generation}')::numeric<=9223372036854775807
  AND (e.intent_json#>>'{directory_binding_retirement,through_sequence}')::numeric<=9223372036854775807
  AND (e.intent_json#>>'{directory_binding_retirement,expected,location_json,registered_sequence}')::numeric
    BETWEEN 1 AND (e.intent_json#>>'{directory_binding_retirement,through_sequence}')::numeric
 THEN EXISTS(SELECT 1 FROM yichen_local_files.entity_anchors a JOIN yichen_local_files.roots r USING(root_id)
  WHERE a.root_generation=r.security_generation AND r.binding_json->>'source_kind'='mapped_drive'
   AND a.root_id=e.intent_json#>>'{directory_binding_retirement,expected,root_id}'
   AND to_jsonb(a.root_generation)=e.intent_json#>'{directory_binding_retirement,expected,root_generation}'
   AND a.directory AND a.permission_binding_version=1 AND a.permission_retired_at IS NULL
   AND CASE WHEN jsonb_typeof(a.location_json->'registered_sequence')='number'
    AND a.location_json->>'registered_sequence' ~ '^[1-9][0-9]{0,18}$'
    AND jsonb_typeof(e.intent_json#>'{directory_binding_retirement,through_sequence}')='number'
    AND e.intent_json#>>'{directory_binding_retirement,through_sequence}' ~ '^[1-9][0-9]{0,18}$'
    THEN (a.location_json->>'registered_sequence')::numeric <= (e.intent_json#>>'{directory_binding_retirement,through_sequence}')::numeric
    ELSE false END
   AND CASE WHEN jsonb_typeof(e.intent_json#>'{directory_binding_retirement,expected,location_json,entry,path}')='array'
    THEN (SELECT COALESCE(jsonb_agg(value ORDER BY ordinal),'[]'::jsonb)
     FROM jsonb_array_elements(a.location_json#>'{entry,path}') WITH ORDINALITY parts(value,ordinal)
     WHERE ordinal<=jsonb_array_length(e.intent_json#>'{directory_binding_retirement,expected,location_json,entry,path}'))
      =e.intent_json#>'{directory_binding_retirement,expected,location_json,entry,path}'
    ELSE false END) ELSE true END ELSE true END
ORDER BY e.actor_binding COLLATE "C",e.operation_id COLLATE "C" LIMIT $3
"#, &[&after.0, &after.1, &i64::from(limit)]).map_err(db)?.into_iter().map(|row| Ok(StoredIntent {
            actor_binding: row.get(0), operation_id: row.get(1), request_digest: row.get(2), payload: row.get(3),
            state: parse_state(row.get::<_, String>(4).as_str())?,
            receipt: row.get::<_, Option<serde_json::Value>>(5).map(|value| serde_json::from_value(value)
                .map_err(|_| FileError::StorageIntegrity)).transpose()?,
            accepted_sequence: row.get::<_, Option<i64>>(6).map(sequence).transpose()?,
        })).collect()
    }
    pub(crate) fn evidence(
        &self,
        actor: &str,
        operation: &str,
    ) -> Result<serde_json::Value, FileError> {
        self.client()?.query_opt("SELECT evidence_json FROM yichen_local_files.effects WHERE actor_binding=$1 AND operation_id=$2",&[&actor,&operation]).map_err(db)?.ok_or(FileError::StorageIntegrity)?.get::<_,Option<serde_json::Value>>(0).ok_or(FileError::StorageIntegrity)
    }
    pub(crate) fn start_effect(
        &self,
        intent: &StoredIntent,
        evidence: &serde_json::Value,
    ) -> Result<(), FileError> {
        if self.client()?.execute("UPDATE yichen_local_files.effects SET state='effect_started',evidence_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3 AND state='prepared'", &[&intent.actor_binding,&intent.operation_id,&intent.request_digest,&evidence]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        Ok(())
    }
    pub(crate) fn backup_moved(
        &self,
        intent: &StoredIntent,
        evidence: &serde_json::Value,
    ) -> Result<(), FileError> {
        if self.client()?.execute("UPDATE yichen_local_files.effects SET state='backup_moved',evidence_json=$3 WHERE actor_binding=$1 AND operation_id=$2 AND state='effect_started'", &[&intent.actor_binding,&intent.operation_id,&evidence]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        Ok(())
    }
    pub(crate) fn finish(
        tx: &mut Transaction<'_>,
        intent: &StoredIntent,
        receipt: &LocalFileEffectReceipt,
        evidence: &serde_json::Value,
    ) -> Result<(), FileError> {
        let value = serde_json::to_value(receipt).map_err(|_| FileError::StorageIntegrity)?;
        let state = state_name(receipt.state);
        if tx.execute("UPDATE yichen_local_files.effects SET state=$3,receipt_json=$4,evidence_json=$5 WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$6 AND state IN ('effect_started','backup_moved','reconcile_required')", &[&intent.actor_binding,&intent.operation_id,&state,&value,&evidence,&intent.request_digest]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        if matches!(receipt.state, LocalFileEffectState::Applied | LocalFileEffectState::Restored) {
            tx.execute("UPDATE yichen_local_files.staging SET preparation_completed=true WHERE actor_binding=$1 AND (operation_id=$2 OR ($3 AND retirement_effect_id=$2))",
                &[&intent.actor_binding, &intent.operation_id, &(receipt.state == LocalFileEffectState::Applied)]).map_err(db)?;
        }
        Ok(())
    }
    pub(crate) fn save_staging<T: Serialize>(
        &self,
        id: &str,
        actor: &str,
        root: &str,
        descriptor: &serde_json::Value,
        staging: &T,
    ) -> Result<(), FileError> {
        let value = serde_json::to_value(staging).map_err(|_| FileError::StorageIntegrity)?;
        self.client()?
            .execute(
                "INSERT INTO yichen_local_files.staging(staging_id,actor_binding,root_id,descriptor_json,staging_json) VALUES($1,$2,$3,$4,$5)",
                &[&id, &actor, &root, &descriptor, &value],
            )
            .map_err(db)?;
        Ok(())
    }
    pub(crate) fn load_staging<T: for<'a> Deserialize<'a>>(
        &self,
        id: &str,
        actor: &str,
    ) -> Result<(serde_json::Value, T), FileError> {
        let row = self.client()?.query_opt("SELECT descriptor_json,staging_json,preparation_state FROM yichen_local_files.staging WHERE staging_id=$1 AND actor_binding=$2", &[&id,&actor]).map_err(db)?.ok_or(FileError::Denied)?;
        if row.get::<_, Option<String>>(2).is_some_and(|state| state != "bound") {
            return Err(FileError::Conflict);
        }
        let descriptor = row.get::<_, Option<serde_json::Value>>(0)
            .ok_or(FileError::Conflict)?;
        let binding = row.get::<_, Option<serde_json::Value>>(1)
            .ok_or(FileError::EffectUncertain)?;
        Ok((descriptor, serde_json::from_value(binding).map_err(|_| FileError::StorageIntegrity)?))
    }
    pub(crate) fn record_staging_chunk(
        &self,
        id: &str,
        actor: &str,
        descriptor: &serde_json::Value,
        chunk: &VerifiedTransferChunk,
    ) -> Result<(), FileError> {
        let offset = i64::try_from(chunk.offset).map_err(|_| FileError::LimitExceeded)?;
        let length = i32::try_from(chunk.length).map_err(|_| FileError::LimitExceeded)?;
        let digest = staging_descriptor_digest(descriptor)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let row = tx.query_opt(
            "SELECT descriptor_json,preparation_state FROM yichen_local_files.staging WHERE staging_id=$1 AND actor_binding=$2 FOR UPDATE",
            &[&id, &actor]).map_err(db)?.ok_or(FileError::Denied)?;
        if row.get::<_, Option<String>>(1).is_some_and(|state| state != "bound") {
            return Err(FileError::Conflict);
        }
        let saved: serde_json::Value = row.get::<_, Option<serde_json::Value>>(0).ok_or(FileError::Conflict)?;
        if saved != *descriptor {
            return Err(FileError::Conflict);
        }
        if let Some(row) = tx.query_opt(
            "SELECT chunk_length,sha256,descriptor_digest FROM yichen_local_files.staging_chunks WHERE staging_id=$1 AND chunk_offset=$2",
            &[&id, &offset]).map_err(db)?
        {
            if row.get::<_, i32>(0) != length || row.get::<_, String>(1) != chunk.sha256
                || row.get::<_, String>(2) != digest { return Err(FileError::Conflict); }
        } else {
            // The domain admits at most 65536 descriptor-aligned offsets. Do not
            // recount/rewrite the growing checkpoint set for each new block.
            tx.execute("INSERT INTO yichen_local_files.staging_chunks VALUES($1,$2,$3,$4,$5)",
                &[&id, &offset, &length, &chunk.sha256, &digest]).map_err(db)?;
        }
        tx.execute("UPDATE yichen_local_files.staging SET first_disconnected_at=NULL,manually_paused=false,lifecycle_revision=lifecycle_revision+1 WHERE staging_id=$1 AND actor_binding=$2",
            &[&id, &actor]).map_err(db)?;
        tx.commit().map_err(db)
    }
    pub(crate) fn staging_chunk_page(
        &self,
        id: &str,
        actor: &str,
        descriptor: &serde_json::Value,
        after: Option<u64>,
        limit: u32,
    ) -> Result<Vec<VerifiedTransferChunk>, FileError> {
        let after = after
            .map(i64::try_from)
            .transpose()
            .map_err(|_| FileError::LimitExceeded)?;
        let digest = staging_descriptor_digest(descriptor)?;
        let mut client = self.client()?;
        let saved: serde_json::Value = client.query_opt(
            "SELECT descriptor_json FROM yichen_local_files.staging WHERE staging_id=$1 AND actor_binding=$2", &[&id,&actor])
            .map_err(db)?.ok_or(FileError::Denied)?.get(0);
        if saved != *descriptor {
            return Err(FileError::Conflict);
        }
        client.query(
            "SELECT chunk_offset,chunk_length,sha256,descriptor_digest FROM yichen_local_files.staging_chunks WHERE staging_id=$1 AND ($2::bigint IS NULL OR chunk_offset>$2) ORDER BY chunk_offset LIMIT $3",
            &[&id, &after, &i64::from(limit)]).map_err(db)?.into_iter().map(|row| {
                if row.get::<_, String>(3) != digest { return Err(FileError::StorageIntegrity); }
                Ok(VerifiedTransferChunk {
                    offset: u64::try_from(row.get::<_, i64>(0)).map_err(|_| FileError::StorageIntegrity)?,
                    length: u32::try_from(row.get::<_, i32>(1)).map_err(|_| FileError::StorageIntegrity)?,
                    sha256: row.get(2),
                })
            }).collect()
    }
}

fn staging_descriptor_digest(descriptor: &serde_json::Value) -> Result<String, FileError> {
    Ok(hex(&Sha256::digest(
        serde_json::to_vec(descriptor).map_err(|_| FileError::StorageIntegrity)?,
    )))
}

struct EffectTurn<'a> {
    store: &'a PostgresLocalFileStore,
    intent: &'a StoredIntent,
    sequence: u64,
    settled: bool,
}
impl Drop for EffectTurn<'_> {
    fn drop(&mut self) {
        if !self.settled {
            let result = self
                .store
                .settle_ordered(self.intent, &Err(FileError::EffectUncertain));
            self.store.release_turn(self.sequence, result.is_ok());
        }
    }
}
fn completed_sequence_prefix(next: i64, unfinished: Option<i64>) -> Result<u64, FileError> {
    if next <= 0 || unfinished.is_some_and(|value| value <= 0 || value >= next) {
        return Err(FileError::StorageIntegrity);
    }
    u64::try_from(unfinished.unwrap_or(next) - 1).map_err(|_| FileError::StorageIntegrity)
}
fn sequence(value: i64) -> Result<u64, FileError> {
    u64::try_from(value)
        .ok()
        .filter(|n| *n > 0)
        .ok_or(FileError::StorageIntegrity)
}
pub(crate) fn error_failure(error: FileError) -> LocalFileEffectFailure {
    match error {
        FileError::InvalidRequest => LocalFileEffectFailure::InvalidRequest,
        FileError::NotFound => LocalFileEffectFailure::NotFound,
        FileError::StaleReference | FileError::BrowseLocationChanged => LocalFileEffectFailure::StaleReference,
        FileError::Conflict => LocalFileEffectFailure::Conflict,
        FileError::Denied => LocalFileEffectFailure::Denied,
        FileError::LimitExceeded => LocalFileEffectFailure::LimitExceeded,
        _ => LocalFileEffectFailure::Unavailable,
    }
}
pub(crate) fn failure_error(failure: LocalFileEffectFailure) -> FileError {
    match failure {
        LocalFileEffectFailure::InvalidRequest => FileError::InvalidRequest,
        LocalFileEffectFailure::NotFound => FileError::NotFound,
        LocalFileEffectFailure::StaleReference => FileError::StaleReference,
        LocalFileEffectFailure::Conflict => FileError::Conflict,
        LocalFileEffectFailure::Denied => FileError::Denied,
        LocalFileEffectFailure::Unavailable => FileError::Unavailable,
        LocalFileEffectFailure::LimitExceeded => FileError::LimitExceeded,
    }
}

pub(crate) fn operation_namespace_lock(tx: &mut Transaction<'_>, actor: &str) -> Result<(), FileError> {
    // Cross-connection reservation and the finite per-actor intake preflight.
    // The original three metadata tables remain the facts, not a new registry.
    tx.query_one("SELECT pg_advisory_xact_lock(hashtextextended('yichen.local_files.intake:' || $1,0))",
        &[&actor]).map_err(db)?;
    Ok(())
}
fn request_admission_original(tx: &mut Transaction<'_>, requested: &StoredIntent)
    -> Result<Option<StoredIntent>, FileError> {
    let Some(row) = tx.query_opt("SELECT e.request_digest,e.intent_json,e.state,e.receipt_json,q.sequence FROM yichen_local_files.effects e LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.operation_id=$2 FOR UPDATE OF e",
        &[&requested.actor_binding, &requested.operation_id]).map_err(db)? else { return Ok(None); };
    let digest: String = row.get(0);
    if digest != requested.request_digest { return Err(FileError::Conflict); }
    Ok(Some(StoredIntent { actor_binding: requested.actor_binding.clone(), operation_id: requested.operation_id.clone(),
        request_digest: digest, payload: row.get(1), state: parse_state(row.get::<_, String>(2).as_str())?,
        receipt: row.get::<_, Option<serde_json::Value>>(3).map(|value| serde_json::from_value(value)
            .map_err(|_| FileError::StorageIntegrity)).transpose()?,
        accepted_sequence: row.get::<_, Option<i64>>(4).map(sequence).transpose()? }))
}
pub(crate) fn local_source_operation_lock(tx: &mut Transaction<'_>, source: &str, operation: &str)
    -> Result<(), FileError> {
    let key = serde_json::to_string(&(source, operation)).map_err(|_| FileError::StorageIntegrity)?;
    tx.query_one("SELECT pg_advisory_xact_lock(hashtextextended('yichen.local_files.source_operation:' || $1,0))",
        &[&key]).map_err(db)?;
    Ok(())
}
pub(crate) fn root_lock(tx: &mut Transaction<'_>, root: &str) -> Result<(), FileError> {
    // Cross-process serialization uses this owner namespace, after the A1 fence.
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended('yichen.local_files:' || $1,0))",
        &[&root],
    )
    .map_err(db)?;
    Ok(())
}
pub(crate) fn catalog_lock(tx: &mut Transaction<'_>) -> Result<(), FileError> {
    // Serializes root registration across different root IDs, so two aliases
    // cannot both pass the registry check while their inserts are uncommitted.
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended('yichen.local_files.catalog',0))",
        &[],
    )
    .map_err(db)?;
    Ok(())
}
fn state_name(state: LocalFileEffectState) -> &'static str {
    match state {
        LocalFileEffectState::Prepared => "prepared",
        LocalFileEffectState::EffectStarted => "effect_started",
        LocalFileEffectState::BackupMoved => "backup_moved",
        LocalFileEffectState::Applied => "applied",
        LocalFileEffectState::Partial => "partial",
        LocalFileEffectState::Restored => "restored",
        LocalFileEffectState::Rejected => "rejected",
        LocalFileEffectState::ReconcileRequired => "reconcile_required",
    }
}
fn parse_state(state: &str) -> Result<LocalFileEffectState, FileError> {
    match state {
        "prepared" => Ok(LocalFileEffectState::Prepared),
        "effect_started" => Ok(LocalFileEffectState::EffectStarted),
        "backup_moved" => Ok(LocalFileEffectState::BackupMoved),
        "applied" => Ok(LocalFileEffectState::Applied),
        "partial" => Ok(LocalFileEffectState::Partial),
        "restored" => Ok(LocalFileEffectState::Restored),
        "rejected" => Ok(LocalFileEffectState::Rejected),
        "reconcile_required" => Ok(LocalFileEffectState::ReconcileRequired),
        _ => Err(FileError::StorageIntegrity),
    }
}
pub(crate) fn db(_: postgres::Error) -> FileError {
    FileError::StorageUnavailable
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn directory_permission_observation_uses_finished_fifo_prefix_without_wait_or_restart_reset() {
        assert_eq!(completed_sequence_prefix(1, None), Ok(0));
        assert_eq!(completed_sequence_prefix(12, Some(7)), Ok(6), "an unknown earlier turn bounds even a later finished row");
        assert_eq!(completed_sequence_prefix(12, None), Ok(11), "restart finishes abandoned turns, not the persistent counter");
        assert_eq!(completed_sequence_prefix(13, Some(12)), Ok(11), "new admission cannot count as a finished registration");
        for (next, pending) in [(0, None), (12, Some(0)), (12, Some(12)), (12, Some(13))] {
            assert_eq!(completed_sequence_prefix(next, pending), Err(FileError::StorageIntegrity));
        }
    }
    #[test]
    fn owned_migration_uses_runtime_valid_module_identifier() {
        assert!(local_files_migration_set().is_ok());
    }
    #[test]
    fn nonterminal_os_states_are_never_replayable() {
        for state in [
            LocalFileEffectState::EffectStarted,
            LocalFileEffectState::BackupMoved,
            LocalFileEffectState::ReconcileRequired,
        ] {
            assert_eq!(parse_state(state_name(state)).expect("roundtrip"), state);
            assert_ne!(state, LocalFileEffectState::Prepared);
        }
    }
    #[test]
    fn known_partial_uses_original_terminal_state_without_becoming_applied() {
        assert_eq!(state_name(LocalFileEffectState::Partial), "partial");
        assert_eq!(parse_state("partial"), Ok(LocalFileEffectState::Partial));
        assert_ne!(LocalFileEffectState::Partial, LocalFileEffectState::Applied);
        assert_ne!(LocalFileEffectState::Partial, LocalFileEffectState::ReconcileRequired);
    }
}
