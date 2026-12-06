use crate::{FileError, PostgresLocalFileStore, storage::db};
use serde::{Deserialize, Serialize};

pub(crate) const SQL: &str = r#"
ALTER TABLE yichen_local_files.staging ALTER COLUMN descriptor_json DROP NOT NULL;
ALTER TABLE yichen_local_files.staging ALTER COLUMN staging_json DROP NOT NULL;
ALTER TABLE yichen_local_files.staging ADD COLUMN operation_id text NULL;
ALTER TABLE yichen_local_files.staging ADD COLUMN preparation_json jsonb NULL;
ALTER TABLE yichen_local_files.staging ADD COLUMN preparation_state text NULL
 CHECK(preparation_state IN ('preparing','prepared','bound','uncertain','retired'));
ALTER TABLE yichen_local_files.staging ADD COLUMN preparation_updated_at bigint NULL
 CHECK(preparation_updated_at>=0);
CREATE UNIQUE INDEX staging_preparation_operation
 ON yichen_local_files.staging(actor_binding,operation_id) WHERE operation_id IS NOT NULL;
ALTER TABLE yichen_local_files.staging ADD CONSTRAINT staging_preparation_shape CHECK(
 (operation_id IS NULL AND preparation_json IS NULL AND preparation_state IS NULL AND preparation_updated_at IS NULL)
 OR (operation_id IS NOT NULL AND preparation_json IS NOT NULL AND preparation_updated_at IS NOT NULL
     AND preparation_state IS NOT NULL
     AND (preparation_state NOT IN ('prepared','bound') OR staging_json IS NOT NULL)
     AND (preparation_state<>'bound' OR descriptor_json IS NOT NULL)));
"#;

pub(crate) const PREPARATION_LIMIT: i64 = 256;

/// Local receiver bookkeeping, not canonical task state or a file-effect receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadPreparationState {
    Preparing,
    Prepared,
    Bound,
    Uncertain,
    Retired,
}
impl DownloadPreparationState {
    pub(crate) fn parse(value: &str) -> Result<Self, FileError> {
        match value {
            "preparing" => Ok(Self::Preparing),
            "prepared" => Ok(Self::Prepared),
            "bound" => Ok(Self::Bound),
            "uncertain" => Ok(Self::Uncertain),
            "retired" => Ok(Self::Retired),
            _ => Err(FileError::StorageIntegrity),
        }
    }
}

pub(crate) struct StoredDownloadPreparation {
    pub staging_id: String,
    pub root_id: Option<String>,
    pub plan: serde_json::Value,
    pub binding: Option<serde_json::Value>,
    pub descriptor: Option<serde_json::Value>,
    pub state: DownloadPreparationState,
    pub updated_at: u64,
}

impl PostgresLocalFileStore {
    pub(crate) fn reserve_download_preparation(
        &self, id: &str, actor: &str, root: &str, operation: &str,
        plan: &serde_json::Value, now: u64,
    ) -> Result<(), FileError> {
        self.reserve_receiver_preparation(id, actor, Some(root), operation, plan, now, None, None)
    }

    pub(crate) fn reserve_selected_receiver_preparation(
        &self, id: &str, actor: &str, operation: &str, plan: &serde_json::Value, now: u64,
        slot: &crate::selected_destination_storage::PrivateSlotReference,
        create: Option<(&crate::storage::StoredIntent, &crate::private_control::PrivateControlReservation)>,
    ) -> Result<(), FileError> {
        if slot.actor_binding != actor || slot.operation_id == operation { return Err(FileError::Conflict); }
        self.reserve_receiver_preparation(id, actor, None, operation, plan, now, Some(slot), create)
    }

    fn reserve_receiver_preparation(
        &self, id: &str, actor: &str, root: Option<&str>, operation: &str,
        plan: &serde_json::Value, now: u64,
        slot: Option<&crate::selected_destination_storage::PrivateSlotReference>,
        create: Option<(&crate::storage::StoredIntent, &crate::private_control::PrivateControlReservation)>,
    ) -> Result<(), FileError> {
        let now = i64::try_from(now).map_err(|_| FileError::InvalidRequest)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        crate::storage::operation_namespace_lock(&mut tx, actor)?;
        // The store mutex serializes the finite reservation preflight. An old
        // operation is discoverable by lookup, never another CREATE attempt.
        if tx.query_opt("SELECT 1 FROM yichen_local_files.staging WHERE actor_binding=$1 AND (operation_id=$2 OR retirement_effect_id=$2)",
            &[&actor, &operation]).map_err(db)?.is_some()
            || tx.query_opt("SELECT 1 FROM yichen_local_files.effects WHERE actor_binding=$1 AND operation_id=$2",
                &[&actor, &operation]).map_err(db)?.is_some() {
            return Err(FileError::Conflict);
        }
        if let Some(source) = crate::native_source_preparation::load_original(&mut tx, actor, operation)? {
            crate::domain::check_personal_upload_pair(actor, operation, plan, &source)?;
        }
        if let Some(source) = plan.get("kind").filter(|kind| kind.as_str() == Some("upload"))
            .and_then(|_| plan.pointer("/source/identity/source_id")).and_then(serde_json::Value::as_str) {
            crate::storage::local_source_operation_lock(&mut tx, source, operation)?;
            if tx.query_opt("SELECT 1 FROM yichen_local_files.staging WHERE (operation_id=$2 OR descriptor_json#>>'{identity,idempotency_key}'=$2) AND (preparation_json#>>'{source,identity,source_id}'=$1 OR descriptor_json#>>'{identity,source_id}'=$1)",
                &[&source, &operation]).map_err(db)?.is_some() { return Err(FileError::Conflict); }
        }
        let live: i64 = tx.query_one("SELECT count(*) FROM yichen_local_files.staging WHERE actor_binding=$1 AND preparation_state IS NOT NULL AND NOT preparation_completed",
            &[&actor]).map_err(db)?.get(0);
        if live >= PREPARATION_LIMIT { return Err(FileError::LimitExceeded); }
        if let Some((intent, reserved)) = create {
            if slot.is_none_or(|slot| slot.actor_binding != intent.actor_binding || slot.operation_id != intent.operation_id) {
                return Err(FileError::StorageIntegrity);
            }
            Self::insert_selected_slot_intent(&mut tx, intent, reserved)?;
        }
        let kind = if slot.is_some() { "native_owner_selected_destination" } else { "bound_root" };
        let slot_actor = slot.map(|slot| slot.actor_binding.as_str());
        let slot_operation = slot.map(|slot| slot.operation_id.as_str());
        tx.execute("INSERT INTO yichen_local_files.staging(staging_id,actor_binding,root_id,operation_id,preparation_json,preparation_state,preparation_updated_at,location_kind,private_slot_actor,private_slot_operation) VALUES($1,$2,$3,$4,$5,'preparing',$6,$7,$8,$9)",
            &[&id, &actor, &root, &operation, plan, &now, &kind, &slot_actor, &slot_operation]).map_err(db)?;
        tx.commit().map_err(|_| FileError::IntakeUncertain)
    }

    pub(crate) fn complete_download_preparation<T: Serialize>(
        &self, id: &str, actor: &str, binding: &T, now: u64,
    ) -> Result<(), FileError> {
        let value = serde_json::to_value(binding).map_err(|_| FileError::StorageIntegrity)?;
        let now = i64::try_from(now).map_err(|_| FileError::InvalidRequest)?;
        if self.client()?.execute("UPDATE yichen_local_files.staging SET staging_json=$3,preparation_state='prepared',preparation_updated_at=GREATEST(preparation_updated_at,$4) WHERE staging_id=$1 AND actor_binding=$2 AND preparation_state='preparing' AND descriptor_json IS NULL",
            &[&id, &actor, &value, &now]).map_err(|_| FileError::IntakeUncertain)? != 1 {
            return Err(FileError::IntakeUncertain);
        }
        Ok(())
    }

    pub(crate) fn uncertain_download_preparation(&self, id: &str, actor: &str) {
        // Best effort only: Preparing after a lost CREATE/reply is also unknown.
        let _ = self.client().and_then(|mut client| client.execute(
            "UPDATE yichen_local_files.staging SET preparation_state='uncertain' WHERE staging_id=$1 AND actor_binding=$2 AND preparation_state='preparing'",
            &[&id, &actor]).map(|_| ()).map_err(db));
    }

    pub(crate) fn bind_download_preparation<T: Serialize>(
        &self, id: &str, actor: &str, descriptor: &serde_json::Value, binding: &T,
    ) -> Result<(), FileError> {
        let binding = serde_json::to_value(binding).map_err(|_| FileError::StorageIntegrity)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let row = tx.query_opt("SELECT preparation_state,descriptor_json,staging_json FROM yichen_local_files.staging WHERE staging_id=$1 AND actor_binding=$2 FOR UPDATE",
            &[&id, &actor]).map_err(db)?.ok_or(FileError::Denied)?;
        let state = row.get::<_, Option<String>>(0).ok_or(FileError::StorageIntegrity)?;
        if state == "bound" {
            return if row.get::<_, Option<serde_json::Value>>(1).as_ref() == Some(descriptor)
                && row.get::<_, Option<serde_json::Value>>(2).as_ref() == Some(&binding) {
                Ok(())
            } else { Err(FileError::Conflict) };
        }
        if state != "prepared" { return Err(FileError::Conflict); }
        tx.execute("UPDATE yichen_local_files.staging SET descriptor_json=$3,staging_json=$4,preparation_state='bound',lifecycle_revision=lifecycle_revision+1 WHERE staging_id=$1 AND actor_binding=$2 AND preparation_state='prepared' AND descriptor_json IS NULL",
            &[&id, &actor, descriptor, &binding]).map_err(db)?;
        tx.commit().map_err(|_| FileError::IntakeUncertain)
    }

    pub(crate) fn download_preparation(&self, actor: &str, operation: &str)
        -> Result<StoredDownloadPreparation, FileError> {
        let row = self.client()?.query_opt("SELECT staging_id,root_id,preparation_json,staging_json,descriptor_json,preparation_state,preparation_updated_at FROM yichen_local_files.staging WHERE actor_binding=$1 AND operation_id=$2",
            &[&actor, &operation]).map_err(db)?.ok_or(FileError::NotFound)?;
        decode(row)
    }
}

pub(crate) fn load_original(client: &mut impl postgres::GenericClient, actor: &str, operation: &str)
    -> Result<Option<StoredDownloadPreparation>, FileError> {
    client.query_opt("SELECT staging_id,root_id,preparation_json,staging_json,descriptor_json,preparation_state,preparation_updated_at FROM yichen_local_files.staging WHERE actor_binding=$1 AND operation_id=$2 FOR UPDATE",
        &[&actor, &operation]).map_err(db)?.map(decode).transpose()
}

fn decode(row: postgres::Row) -> Result<StoredDownloadPreparation, FileError> {
    let updated: i64 = row.get(6);
    Ok(StoredDownloadPreparation { staging_id: row.get(0), root_id: row.get(1), plan: row.get(2),
        binding: row.get(3), descriptor: row.get(4), state: DownloadPreparationState::parse(row.get(5))?,
        updated_at: u64::try_from(updated).map_err(|_| FileError::StorageIntegrity)? })
}
