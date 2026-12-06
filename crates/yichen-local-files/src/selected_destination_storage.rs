use crate::{FileError, PostgresLocalFileStore, private_control::{PrivateControlLocation,
    PrivateControlReservation}, storage::{StoredIntent, db}};
use serde::{Deserialize, Serialize};

pub(crate) const SQL: &str = r#"
ALTER TABLE yichen_local_files.private_control_reservations ALTER COLUMN root_id DROP NOT NULL;
ALTER TABLE yichen_local_files.private_control_reservations ALTER COLUMN root_generation DROP NOT NULL;
ALTER TABLE yichen_local_files.private_control_reservations ADD COLUMN location_kind text NOT NULL DEFAULT 'bound_root';
ALTER TABLE yichen_local_files.private_control_reservations ADD CONSTRAINT private_location_shape CHECK(COALESCE((
 (location_kind='bound_root' AND root_id IS NOT NULL AND root_generation IS NOT NULL AND root_generation>0 AND NOT (binding_json ? 'selected_parent'))
 OR (location_kind='native_owner_selected_parent' AND root_id IS NULL AND root_generation IS NULL
     AND NOT (binding_json ? 'root_id') AND NOT (binding_json ? 'root_generation')
     AND jsonb_typeof(binding_json->'selected_parent')='object'
     AND binding_json#>'{selected_parent,entity}'=binding_json->'parent'
     AND jsonb_typeof(binding_json#>'{selected_parent,path_utf16}')='array'
     AND jsonb_typeof(binding_json#>'{selected_parent,trusted_source_utf16}')='array'
     AND jsonb_typeof(binding_json#>'{selected_parent,continuity}')='object')),
 false));
CREATE UNIQUE INDEX selected_private_parent ON yichen_local_files.private_control_reservations(parent_key)
 WHERE location_kind='native_owner_selected_parent' AND state<>'refused';
ALTER TABLE yichen_local_files.staging ALTER COLUMN root_id DROP NOT NULL;
ALTER TABLE yichen_local_files.staging ADD COLUMN location_kind text NOT NULL DEFAULT 'bound_root';
ALTER TABLE yichen_local_files.staging ADD COLUMN private_slot_actor text NULL;
ALTER TABLE yichen_local_files.staging ADD COLUMN private_slot_operation text NULL;
ALTER TABLE yichen_local_files.staging ADD CONSTRAINT stage_private_slot_fk
 FOREIGN KEY(private_slot_actor,private_slot_operation)
 REFERENCES yichen_local_files.private_control_reservations(actor_binding,operation_id) MATCH FULL;
ALTER TABLE yichen_local_files.staging ADD CONSTRAINT stage_location_shape CHECK(COALESCE((
 (location_kind='bound_root' AND root_id IS NOT NULL AND private_slot_actor IS NULL AND private_slot_operation IS NULL
     AND NOT (COALESCE(preparation_json,'{}') ? 'selected_destination')
     AND NOT (COALESCE(staging_json,'{}') ? 'selected_destination'))
 OR (location_kind='native_owner_selected_destination' AND root_id IS NULL
     AND private_slot_actor IS NOT NULL AND private_slot_operation IS NOT NULL
     AND operation_id IS NOT NULL
     AND actor_binding=private_slot_actor AND operation_id<>private_slot_operation
     AND jsonb_typeof(preparation_json->'selected_destination')='object'
     AND jsonb_typeof(preparation_json#>'{selected_destination,parent}')='object'
     AND jsonb_typeof(preparation_json#>'{selected_destination,parent,entity}')='object'
     AND jsonb_typeof(preparation_json#>'{selected_destination,parent,continuity}')='object'
     AND jsonb_typeof(preparation_json#>'{selected_destination,parent,path_utf16}')='array'
     AND jsonb_typeof(preparation_json#>'{selected_destination,parent,trusted_source_utf16}')='array'
     AND NOT (preparation_json ?| ARRAY['kind','root','parent','target','expected_target_sha256'])
     AND preparation_json#>>'{selected_destination,slot,actor_binding}'=private_slot_actor
     AND preparation_json#>>'{selected_destination,slot,operation_id}'=private_slot_operation
     AND (staging_json IS NULL OR (NOT (staging_json ?| ARRAY['root','parent','target','expected_target_sha256'])
         AND staging_json->'selected_destination'=preparation_json->'selected_destination')))), false));
"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateSlotReference {
    pub actor_binding: String,
    pub operation_id: String,
}

pub(crate) struct StoredPrivateSlot {
    pub reference: PrivateSlotReference,
    pub binding: PrivateControlReservation,
    pub state: String,
}

impl PostgresLocalFileStore {
    pub(crate) fn selected_private_slot(&self, reference: &PrivateSlotReference) -> Result<StoredPrivateSlot, FileError> {
        let row = self.client()?.query_opt("SELECT binding_json,state FROM yichen_local_files.private_control_reservations WHERE actor_binding=$1 AND operation_id=$2",
            &[&reference.actor_binding, &reference.operation_id]).map_err(db)?.ok_or(FileError::NotFound)?;
        Ok(StoredPrivateSlot { reference: reference.clone(), binding: serde_json::from_value(row.get(0))
            .map_err(|_| FileError::StorageIntegrity)?, state: row.get(1) })
    }

    /// Bounded metadata candidates only; opening their exact stored routes is
    /// separate. Never enumerate another directory to find a slot or entity.
    pub(crate) fn selected_private_candidates(&self, actor: &str, identity: crate::StoredIdentity)
        -> Result<Vec<StoredPrivateSlot>, FileError> {
        let entity = serde_json::to_value(identity).map_err(|_| FileError::StorageIntegrity)?;
        self.client()?.query("SELECT actor_binding,operation_id,binding_json,state FROM yichen_local_files.private_control_reservations WHERE actor_binding=$1 AND state='bound' AND binding_json#>'{parent,identity,volume}'=$2 AND COALESCE(binding_json#>>'{parent,identity,scheme}','windows_file_id_128')=$3 ORDER BY operation_id LIMIT 64",
            &[&actor, &entity["volume"], &identity.scheme_name()]).map_err(db)?.into_iter().map(|row|
                Ok(StoredPrivateSlot { reference: PrivateSlotReference { actor_binding: row.get(0), operation_id: row.get(1) },
                    binding: serde_json::from_value(row.get(2)).map_err(|_| FileError::StorageIntegrity)?, state: row.get(3) })).collect()
    }

    pub(crate) fn selected_parent_slot(&self, actor: &str, parent: crate::StoredDirectoryIdentityProof)
        -> Result<Option<StoredPrivateSlot>, FileError> {
        let key = format!("{}:{:016x}", crate::identity_anchor(parent.identity), parent.creation_time);
        let row = self.client()?.query_opt("SELECT actor_binding,operation_id,binding_json,state FROM yichen_local_files.private_control_reservations WHERE location_kind='native_owner_selected_parent' AND parent_key=$1 AND state<>'refused'",
            &[&key]).map_err(db)?;
        row.map(|row| {
            if row.get::<_, String>(0) != actor { return Err(FileError::Conflict); }
            Ok(StoredPrivateSlot { reference: PrivateSlotReference { actor_binding: row.get(0), operation_id: row.get(1) },
                binding: serde_json::from_value(row.get(2)).map_err(|_| FileError::StorageIntegrity)?, state: row.get(3) })
        }).transpose()
    }

    pub(crate) fn insert_selected_slot_intent(tx: &mut postgres::Transaction<'_>, intent: &StoredIntent,
        reservation: &PrivateControlReservation) -> Result<(), FileError> {
        let PrivateControlLocation::NativeOwnerSelectedParent(proof) = &reservation.location
            else { return Err(FileError::StorageIntegrity); };
        proof.validate()?;
        if proof.entity != reservation.parent || reservation.created.is_some()
            || reservation.name_utf16.is_empty() || reservation.name_utf16.len() > 255 { return Err(FileError::StorageIntegrity); }
        for table in ["effects", "native_source_preparations"] {
            if tx.query_opt(&format!("SELECT 1 FROM yichen_local_files.{table} WHERE actor_binding=$1 AND operation_id=$2"),
                &[&intent.actor_binding, &intent.operation_id]).map_err(db)?.is_some() { return Err(FileError::Conflict); }
        }
        if tx.query_opt("SELECT 1 FROM yichen_local_files.staging WHERE actor_binding=$1 AND (operation_id=$2 OR retirement_effect_id=$2)",
            &[&intent.actor_binding, &intent.operation_id]).map_err(db)?.is_some() { return Err(FileError::Conflict); }
        tx.execute("INSERT INTO yichen_local_files.effects(actor_binding,operation_id,request_digest,intent_json,state) VALUES($1,$2,$3,$4,'prepared')",
            &[&intent.actor_binding, &intent.operation_id, &intent.request_digest, &intent.payload]).map_err(db)?;
        let parent_key = format!("{}:{:016x}", crate::identity_anchor(reservation.parent.identity), reservation.parent.creation_time);
        let name = String::from_utf16(&reservation.name_utf16).map_err(|_| FileError::StorageIntegrity)?;
        let value = serde_json::to_value(reservation).map_err(|_| FileError::StorageIntegrity)?;
        if tx.execute("INSERT INTO yichen_local_files.private_control_reservations(actor_binding,operation_id,parent_key,slot_name,binding_json,state,location_kind) VALUES($1,$2,$3,$4,$5,'reserved','native_owner_selected_parent') ON CONFLICT DO NOTHING",
            &[&intent.actor_binding, &intent.operation_id, &parent_key, &name, &value]).map_err(db)? != 1 { return Err(FileError::Conflict); }
        Ok(())
    }
}
