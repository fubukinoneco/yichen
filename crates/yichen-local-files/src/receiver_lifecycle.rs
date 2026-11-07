use crate::{FileError, PostgresLocalFileStore, receiver_preparation::{DownloadPreparationState,
    StoredDownloadPreparation}, storage::{StoredIntent, db, operation_namespace_lock}};
use serde_json::Value;

pub(crate) const SQL: &str = r#"
ALTER TABLE yichen_local_files.staging
 ADD COLUMN first_disconnected_at bigint NULL CHECK(first_disconnected_at>0),
 ADD COLUMN manually_paused boolean NOT NULL DEFAULT false,
 ADD COLUMN lifecycle_revision bigint NOT NULL DEFAULT 1 CHECK(lifecycle_revision>0),
 ADD COLUMN preparation_completed boolean NOT NULL DEFAULT false,
 ADD COLUMN retirement_effect_id text NULL,
 ADD COLUMN retirement_intent_json jsonb NULL,
 ADD COLUMN retired_at bigint NULL CHECK(retired_at>=0);
CREATE UNIQUE INDEX staging_retirement_operation
 ON yichen_local_files.staging(actor_binding,retirement_effect_id) WHERE retirement_effect_id IS NOT NULL;
CREATE UNIQUE INDEX staging_upload_source_operation
 ON yichen_local_files.staging((preparation_json#>>'{source,identity,source_id}'),operation_id)
 WHERE preparation_json->>'kind'='upload';
UPDATE yichen_local_files.staging s SET preparation_completed=true
 WHERE EXISTS(SELECT 1 FROM yichen_local_files.effects e WHERE e.actor_binding=s.actor_binding
  AND e.operation_id=s.operation_id AND e.state IN ('applied','restored') AND e.receipt_json IS NOT NULL);
CREATE INDEX staging_live_preparation ON yichen_local_files.staging(actor_binding)
 WHERE preparation_state IS NOT NULL AND NOT preparation_completed;
ALTER TABLE yichen_local_files.staging ADD CONSTRAINT staging_retirement_shape CHECK(
 (retirement_effect_id IS NULL AND retirement_intent_json IS NULL AND retired_at IS NULL)
 OR (retirement_effect_id IS NOT NULL AND retirement_intent_json IS NOT NULL
  AND jsonb_typeof(retirement_intent_json)='object' AND retired_at IS NOT NULL
  AND preparation_state='retired' AND operation_id IS NOT NULL AND staging_json IS NOT NULL));
"#;

pub(crate) struct StoredReceiverLifecycle {
    pub actor_binding: String,
    pub original_operation: String,
    pub preparation: StoredDownloadPreparation,
    pub disconnected_at: Option<u64>,
    pub manually_paused: bool,
    pub revision: u64,
    pub completed: bool,
    pub retirement_effect: Option<String>,
    pub retirement_intent: Option<Value>,
}

#[derive(Clone, Copy)]
pub(crate) enum ConnectionUpdate {
    Disconnected,
    Recovering,
    ManuallyPaused,
    HostExpired { first: u64 },
    Cancelled,
}

impl PostgresLocalFileStore {
    pub(crate) fn receiver_lifecycle(&self, staging: &str, operation: &str)
        -> Result<StoredReceiverLifecycle, FileError> {
        let row = self.client()?.query_opt(&format!("{SELECT} WHERE staging_id=$1 AND operation_id=$2"),
            &[&staging, &operation]).map_err(db)?.ok_or(FileError::NotFound)?;
        decode(row)
    }

    /// Invoked only by the trusted single-purpose lifecycle authority callback.
    /// No native IO, FIFO or reverse task/A1 callback occurs in this transaction.
    pub(crate) fn receiver_connection_decision(&self, expected: &StoredReceiverLifecycle,
        update: ConnectionUpdate, now: u64, retire: Option<(&str, &Value)>)
        -> Result<StoredReceiverLifecycle, FileError> {
        let stamp = i64::try_from(now).map_err(|_| FileError::InvalidRequest)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        operation_namespace_lock(&mut tx, &expected.actor_binding)?;
        let current = decode(tx.query_opt(&format!("{SELECT} WHERE staging_id=$1 AND operation_id=$2 FOR UPDATE"),
            &[&expected.preparation.staging_id, &expected.original_operation]).map_err(db)?
            .ok_or(FileError::NotFound)?)?;
        if current.actor_binding != expected.actor_binding || current.revision != expected.revision
            || current.preparation.binding != expected.preparation.binding
            || current.preparation.descriptor != expected.preparation.descriptor {
            return Err(FileError::Conflict);
        }
        if current.preparation.state == DownloadPreparationState::Retired { return Err(FileError::Conflict); }
        if !matches!(current.preparation.state, DownloadPreparationState::Prepared | DownloadPreparationState::Bound)
            || current.preparation.binding.is_none() { return Err(FileError::EffectUncertain); }
        if current.completed { return Err(FileError::Conflict); }
        if now < current.preparation.updated_at { return Err(FileError::Conflict); }
        // Local Rejected does not prove that a previously requested remote
        // commit was unaccepted. Keep exact download reservations in every
        // state; upload's terminal no-effect rejection remains eligible.
        let original_effect = tx.query_opt("SELECT request_digest,intent_json,state,receipt_json FROM yichen_local_files.effects WHERE actor_binding=$1 AND operation_id=$2",
            &[&current.actor_binding, &current.original_operation]).map_err(db)?;
        if matches!(update, ConnectionUpdate::Cancelled) && (retire.is_none() || original_effect.is_some()) {
            return Err(FileError::Conflict);
        }
        if let Some(row) = original_effect {
            if row.get::<_, String>(2) != "rejected" || row.get::<_, Option<Value>>(3).is_none() {
                return Err(FileError::Conflict);
            }
            #[cfg(windows)]
            if let (Some(stage), Some(descriptor)) = (&current.preparation.binding, &current.preparation.descriptor) {
                let host: crate::LocalFileHostBinding = serde_json::from_value(tx.query_one(
                    "SELECT binding_json FROM yichen_local_files.host_binding WHERE singleton=true", &[]).map_err(db)?.get(0))
                    .map_err(|_| FileError::StorageIntegrity)?;
                let intent = StoredIntent { actor_binding: current.actor_binding.clone(), operation_id: current.original_operation.clone(),
                    request_digest: row.get(0), payload: row.get(1), state: yichen_contracts::LocalFileEffectState::Rejected,
                    receipt: None, accepted_sequence: None };
                if crate::domain::persistent_download_commit_reservation(&intent, stage, descriptor, &host)? {
                    return Err(FileError::Conflict);
                }
            }
        }
        let (first, paused) = connection_flags(current.disconnected_at, current.manually_paused, update, now)?;
        let first = first.map(i64::try_from).transpose().map_err(|_| FileError::InvalidRequest)?;
        let next = i64::try_from(current.revision.checked_add(1).ok_or(FileError::LimitExceeded)?)
            .map_err(|_| FileError::LimitExceeded)?;
        if let Some((effect, payload)) = retire {
            if tx.query_opt("SELECT 1 FROM yichen_local_files.effects WHERE actor_binding=$1 AND operation_id=$2",
                &[&current.actor_binding, &effect]).map_err(db)?.is_some()
                || tx.query_opt("SELECT 1 FROM yichen_local_files.native_source_preparations WHERE actor_binding=$1 AND operation_id=$2",
                    &[&current.actor_binding, &effect]).map_err(db)?.is_some()
                || tx.query_opt("SELECT 1 FROM yichen_local_files.staging WHERE actor_binding=$1 AND (operation_id=$2 OR retirement_effect_id=$2)",
                    &[&current.actor_binding, &effect]).map_err(db)?.is_some() {
                return Err(FileError::Conflict);
            }
            tx.execute("UPDATE yichen_local_files.staging SET preparation_state='retired',retirement_effect_id=$3,retirement_intent_json=$4,retired_at=$5,first_disconnected_at=$6,manually_paused=$7,lifecycle_revision=$8,preparation_updated_at=GREATEST(preparation_updated_at,$5) WHERE staging_id=$1 AND actor_binding=$2",
                &[&current.preparation.staging_id, &current.actor_binding, &effect, payload, &stamp, &first, &paused, &next]).map_err(db)?;
        } else {
            tx.execute("UPDATE yichen_local_files.staging SET first_disconnected_at=$3,manually_paused=$4,lifecycle_revision=$5,preparation_updated_at=GREATEST(preparation_updated_at,$6) WHERE staging_id=$1 AND actor_binding=$2",
                &[&current.preparation.staging_id, &current.actor_binding, &first, &paused, &next, &stamp]).map_err(db)?;
        }
        let updated = decode(tx.query_one(&format!("{SELECT} WHERE staging_id=$1"), &[&current.preparation.staging_id]).map_err(db)?)?;
        tx.commit().map_err(|_| FileError::IntakeUncertain)?;
        Ok(updated)
    }

    pub(crate) fn require_live_receiver(&self, staging: &str, actor: &str) -> Result<(), FileError> {
        let state: Option<String> = self.client()?.query_opt(
            "SELECT preparation_state FROM yichen_local_files.staging WHERE staging_id=$1 AND actor_binding=$2",
            &[&staging, &actor]).map_err(db)?.ok_or(FileError::Denied)?.get(0);
        match state.as_deref() {
            Some("prepared" | "bound") => Ok(()),
            Some("retired") => Err(FileError::Conflict),
            _ => Err(FileError::EffectUncertain),
        }
    }

    /// The original stage's reserved ID is not a general operation alias.
    pub(crate) fn check_retirement_intake(tx: &mut postgres::Transaction<'_>, intent: &StoredIntent)
        -> Result<(), FileError> {
        if let Some(row) = tx.query_opt("SELECT preparation_state,retirement_intent_json FROM yichen_local_files.staging WHERE actor_binding=$1 AND retirement_effect_id=$2 FOR UPDATE",
            &[&intent.actor_binding, &intent.operation_id]).map_err(db)? {
            if row.get::<_, Option<String>>(0).as_deref() != Some("retired")
                || row.get::<_, Option<Value>>(1).as_ref() != Some(&intent.payload) {
                return Err(FileError::Conflict);
            }
        } else if intent.payload.get("receiver_retirement").is_some() {
            return Err(FileError::Conflict);
        }
        Ok(())
    }
}

fn connection_flags(first: Option<u64>, paused: bool, update: ConnectionUpdate, now: u64)
    -> Result<(Option<u64>, bool), FileError> {
    Ok(match update {
        ConnectionUpdate::Disconnected if now > 0 => (first.or(Some(now)), false),
        ConnectionUpdate::Recovering => (first, false),
        ConnectionUpdate::ManuallyPaused => (None, true),
        ConnectionUpdate::HostExpired { first } if first > 0 && first <= now => (Some(first), false),
        ConnectionUpdate::Cancelled => (first, paused),
        _ => return Err(FileError::InvalidRequest),
    })
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    #[test]
    fn cancelled_receiver_never_fabricates_or_clears_a_disconnect_or_manual_pause() {
        for first in [None, Some(17)] {
            for paused in [false, true] {
                assert_eq!(connection_flags(first, paused, ConnectionUpdate::Cancelled, 20), Ok((first, paused)));
            }
        }
    }
}

const SELECT: &str = "SELECT actor_binding,operation_id,staging_id,root_id,preparation_json,staging_json,descriptor_json,preparation_state,preparation_updated_at,first_disconnected_at,manually_paused,lifecycle_revision,retirement_effect_id,retirement_intent_json,preparation_completed FROM yichen_local_files.staging";

fn decode(row: postgres::Row) -> Result<StoredReceiverLifecycle, FileError> {
    let state: Option<String> = row.get(7);
    Ok(StoredReceiverLifecycle {
        actor_binding: row.get(0), original_operation: row.get::<_, Option<String>>(1)
            .ok_or(FileError::Conflict)?,
        preparation: StoredDownloadPreparation {
            staging_id: row.get(2), root_id: row.get(3), plan: row.get::<_, Option<Value>>(4)
                .ok_or(FileError::Conflict)?, binding: row.get(5), descriptor: row.get(6),
            state: DownloadPreparationState::parse(state.as_deref().ok_or(FileError::Conflict)?)?,
            updated_at: u64::try_from(row.get::<_, Option<i64>>(8).ok_or(FileError::StorageIntegrity)?)
                .map_err(|_| FileError::StorageIntegrity)?,
        },
        disconnected_at: row.get::<_, Option<i64>>(9).map(u64::try_from).transpose()
            .map_err(|_| FileError::StorageIntegrity)?, manually_paused: row.get(10),
        revision: u64::try_from(row.get::<_, i64>(11)).map_err(|_| FileError::StorageIntegrity)?,
        completed: row.get(14),
        retirement_effect: row.get(12), retirement_intent: row.get(13),
    })
}
