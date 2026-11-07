use crate::{FileError, PostgresLocalFileStore, RootBinding, StoredSnapshot, private_control::PrivateControlExclusion};
use crate::storage::{StoredIntent, db};
use crate::private_control::StoredSelectedParent;
use crate::selected_destination_storage::PrivateSlotReference;
use serde::Deserialize;
use serde_json::{Value, json};
use yichen_contracts::{LocalFileEffectReceipt, LocalFileEffectState};

pub(crate) const SQL: &str = r#"
ALTER TABLE yichen_local_files.effects DROP CONSTRAINT effects_state_check;
ALTER TABLE yichen_local_files.effects ADD CHECK(state IN
 ('prepared','effect_started','backup_moved','applied','restored','rejected','reconcile_required'));
ALTER TABLE yichen_local_files.overwrite_effects DROP CONSTRAINT overwrite_effects_phase_check;
ALTER TABLE yichen_local_files.overwrite_effects ADD CHECK(phase IN
 ('preparing','backup_verified','write_started','restore_started','restored','applied','rejected','reconcile_required'));
ALTER TABLE yichen_local_files.overwrite_effects ADD COLUMN backup_bytes bigint NOT NULL DEFAULT 0 CHECK(backup_bytes>=0);
ALTER TABLE yichen_local_files.overwrite_effects ADD COLUMN backup_retired boolean NOT NULL DEFAULT false;
CREATE INDEX overwrite_live_backup ON yichen_local_files.overwrite_effects(actor_binding,operation_id) WHERE NOT backup_retired;
"#;

pub(crate) const SELECTED_SQL: &str = r#"
ALTER TABLE yichen_local_files.overwrite_effects ALTER COLUMN target_anchor DROP NOT NULL;
ALTER TABLE yichen_local_files.overwrite_effects ADD COLUMN selected_target_json jsonb NULL;
ALTER TABLE yichen_local_files.overwrite_effects ADD COLUMN selected_quarantined boolean NOT NULL DEFAULT false;
ALTER TABLE yichen_local_files.overwrite_effects ADD CONSTRAINT overwrite_target_shape
 CHECK(COALESCE((target_anchor IS NOT NULL AND selected_target_json IS NULL AND NOT selected_quarantined)
  OR (target_anchor IS NULL AND jsonb_typeof(selected_target_json)='object'
   AND jsonb_typeof(selected_target_json->'parent')='object'
   AND jsonb_typeof(selected_target_json->'slot')='object'
   AND jsonb_typeof(selected_target_json->'target')='object'
   AND jsonb_typeof(selected_target_json#>'{target,snapshot}')='object'
   AND (selected_target_json#>>'{target,sha256}') ~ '^[0-9a-f]{64}$'), false));
"#;

const BACKUP_BYTE_LIMIT: u64 = 64 * 1024 * 1024 * 1024;
const BACKUP_COUNT_LIMIT: i64 = 128;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectedOverwriteLocation {
    parent: StoredSelectedParent,
    slot: PrivateSlotReference,
    target: SelectedOverwriteTarget,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RootContinuityEvidence, RootRemoteProtocolObservation, RootWindowsProvider,
        StoredDirectoryIdentityProof, StoredIdentity};

    fn proof() -> (Value, StoredSnapshot) {
        let identity = StoredIdentity::WindowsFileId128 { volume: 7, file_id: [1; 16] };
        let entity = StoredDirectoryIdentityProof { identity, creation_time: 11 };
        let parent = StoredSelectedParent {
            path_utf16: r"I:\selected".encode_utf16().collect(),
            trusted_source_utf16: r"I:\".encode_utf16().collect(), entity,
            continuity: RootContinuityEvidence {
                version: 1, scheme: identity.scheme_name().into(),
                provider: RootWindowsProvider::LocalKernelVolume,
                filesystem_name_utf16: "NTFS".encode_utf16().collect(),
                volume_serial: 7, volume_observation: None, directories: vec![entity],
                remote_protocol: RootRemoteProtocolObservation::Unavailable { windows_error: 50 },
                session_encryption: None,
            },
        };
        let snapshot = StoredSnapshot {
            identity: StoredIdentity::WindowsFileId128 { volume: 7, file_id: [2; 16] },
            directory: false, length: 17, creation_time: 13, last_write_time: 19,
            change_time: 23, attributes: 0x20,
        };
        (json!({"parent":parent,"slot":{"actor_binding":"owner","operation_id":"private-slot"},
            "target":{"name_utf16":"original.bin".encode_utf16().collect::<Vec<_>>(),
                "snapshot":snapshot,"sha256":"a".repeat(64)}}), snapshot)
    }

    #[test]
    fn selected_overwrite_storage_requires_the_complete_paired_target() {
        let (proof, snapshot) = proof();
        assert_eq!(selected_target(proof.clone(), "owner", Some("overwrite")).unwrap(), snapshot);
        for field in ["name_utf16", "snapshot", "sha256"] {
            let mut broken = proof.clone();
            broken["target"].as_object_mut().unwrap().remove(field);
            assert!(matches!(selected_target(broken, "owner", Some("overwrite")), Err(FileError::StorageIntegrity)));
        }
        let mut create_new = proof;
        create_new.as_object_mut().unwrap().remove("target");
        assert!(matches!(selected_target(create_new, "owner", Some("overwrite")), Err(FileError::StorageIntegrity)));
    }

    #[test]
    fn selected_overwrite_storage_rejects_foreign_slots_and_invalid_physical_facts() {
        let (proof, _) = proof();
        assert!(matches!(selected_target(proof.clone(), "other", Some("overwrite")), Err(FileError::StorageIntegrity)));
        assert!(matches!(selected_target(proof.clone(), "owner", Some("private-slot")), Err(FileError::StorageIntegrity)));
        for (field, value) in [
            ("creation_time", json!(0)), ("directory", json!(true)),
            ("attributes", json!(0x400)),
            ("identity", json!({"volume":8,"file_id":vec![2u8;16]})),
        ] {
            let mut broken = proof.clone();
            broken["target"]["snapshot"][field] = value;
            assert!(matches!(selected_target(broken, "owner", Some("overwrite")), Err(FileError::StorageIntegrity)));
        }
        let mut broken = proof;
        broken["target"]["sha256"] = json!("A".repeat(64));
        assert!(matches!(selected_target(broken, "owner", Some("overwrite")), Err(FileError::StorageIntegrity)));
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectedOverwriteTarget {
    name_utf16: Vec<u16>,
    snapshot: StoredSnapshot,
    sha256: String,
}

fn selected_target(value: Value, actor: &str, operation: Option<&str>) -> Result<StoredSnapshot, FileError> {
    let proof: SelectedOverwriteLocation = serde_json::from_value(value)
        .map_err(|_| FileError::StorageIntegrity)?;
    proof.parent.validate()?;
    let name = String::from_utf16(&proof.target.name_utf16).map_err(|_| FileError::StorageIntegrity)?;
    yichen_file_native::validate_new_name(&name).map_err(|_| FileError::StorageIntegrity)?;
    let target = proof.target.snapshot;
    let nonzero = match target.identity {
        crate::StoredIdentity::WindowsFileId128 { file_id, .. } => file_id.iter().any(|byte| *byte != 0),
        crate::StoredIdentity::WindowsFileIndex64 { file_index, .. } => file_index != 0,
    };
    if proof.slot.actor_binding != actor || proof.slot.operation_id.is_empty()
        || proof.slot.operation_id.len() > 128 || operation == Some(proof.slot.operation_id.as_str())
        || target.directory || target.creation_time <= 0 || !nonzero
        || target.identity.volume() != proof.parent.entity.identity.volume()
        || target.identity.scheme() != proof.parent.entity.identity.scheme()
        || target.attributes & (0x10 | 0x400) != 0
        || proof.target.sha256.len() != 64
        || !proof.target.sha256.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return Err(FileError::StorageIntegrity);
    }
    Ok(target)
}

fn check_backup_budget(tx: &mut postgres::Transaction<'_>, bytes: u64) -> Result<(), FileError> {
    // Admission is serialized by the original FIFO; retained backups are not
    // evicted or reassigned to admit a new overwrite.
    let budget = tx.query_one("SELECT count(*),COALESCE(sum(backup_bytes),0)::bigint FROM yichen_local_files.overwrite_effects WHERE NOT backup_retired", &[]).map_err(db)?;
    let used: i64 = budget.get(1);
    if budget.get::<_, i64>(0) >= BACKUP_COUNT_LIMIT || used < 0
        || (used as u64).checked_add(bytes).is_none_or(|total| total > BACKUP_BYTE_LIMIT) {
        return Err(FileError::LimitExceeded);
    }
    Ok(())
}

impl PostgresLocalFileStore {
    pub(crate) fn reserve_overwrite(&self, intent: &StoredIntent, root: &RootBinding,
        physical: &str, target: StoredSnapshot, location: &Value, backup: &Value)
        -> Result<String, FileError> {
        let bytes = i64::try_from(target.length).map_err(|_| FileError::LimitExceeded)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let existing = tx.query_opt("SELECT 1 FROM yichen_local_files.overwrite_effects WHERE actor_binding=$1 AND operation_id=$2",
            &[&intent.actor_binding, &intent.operation_id]).map_err(db)?;
        if existing.is_some() { return Err(FileError::EffectUncertain); }
        check_backup_budget(&mut tx, target.length)?;
        let generation = i64::try_from(root.security_generation).map_err(|_| FileError::StorageIntegrity)?;
        let anchor = if let Some(row) = tx.query_opt("SELECT anchor_id,state,directory FROM yichen_local_files.entity_anchors WHERE root_id=$1 AND root_generation=$2 AND physical_key=$3 AND state IN ('active','moving','quarantined') FOR UPDATE",
            &[&root.root_id, &generation, &physical]).map_err(db)? {
            if row.get::<_, String>(1) != "active" || row.get::<_, bool>(2) { return Err(FileError::Conflict); }
            row.get::<_, String>(0)
        } else {
            let anchor = crate::token()?;
            let binding = json!({"identity":target.identity,"creation_time":target.creation_time});
            tx.execute("INSERT INTO yichen_local_files.entity_anchors(anchor_id,root_id,root_generation,physical_key,binding_json,directory,location_revision,location_json,state) VALUES($1,$2,$3,$4,$5,false,1,$6,'active')",
                &[&anchor, &root.root_id, &generation, &physical, &binding, location]).map_err(db)?;
            anchor
        };
        tx.execute("INSERT INTO yichen_local_files.overwrite_effects(actor_binding,operation_id,target_anchor,backup_json,phase,evidence_json,backup_bytes) VALUES($1,$2,$3,$4,'preparing',$5,$6)",
            &[&intent.actor_binding, &intent.operation_id, &anchor, backup, &json!({"original":target}), &bytes]).map_err(db)?;
        tx.commit().map_err(|_| FileError::IntakeUncertain)?;
        Ok(anchor)
    }

    pub(crate) fn reserve_selected_overwrite(&self, intent: &StoredIntent, target: &StoredSnapshot,
        selected_destination: &Value, backup: &Value) -> Result<(), FileError> {
        if selected_target(selected_destination.clone(), &intent.actor_binding, Some(&intent.operation_id))? != *target {
            return Err(FileError::StorageIntegrity);
        }
        let bytes = i64::try_from(target.length).map_err(|_| FileError::LimitExceeded)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        if tx.query_opt("SELECT 1 FROM yichen_local_files.overwrite_effects WHERE actor_binding=$1 AND operation_id=$2",
            &[&intent.actor_binding, &intent.operation_id]).map_err(db)?.is_some() {
            return Err(FileError::EffectUncertain);
        }
        check_backup_budget(&mut tx, target.length)?;
        tx.execute("INSERT INTO yichen_local_files.overwrite_effects(actor_binding,operation_id,target_anchor,selected_target_json,backup_json,phase,evidence_json,backup_bytes) VALUES($1,$2,NULL,$3,$4,'preparing',$5,$6)",
            &[&intent.actor_binding, &intent.operation_id, selected_destination, backup,
              &json!({"original":target}), &bytes]).map_err(db)?;
        tx.commit().map_err(|_| FileError::IntakeUncertain)
    }

    pub(crate) fn overwrite_checkpoint(&self, intent: &StoredIntent, phase: &str, evidence: &Value,
        quarantine: bool) -> Result<(), FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let row = tx.query_opt("UPDATE yichen_local_files.overwrite_effects SET phase=$3,evidence_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND phase NOT IN ('applied','restored','rejected') RETURNING target_anchor,selected_target_json",
            &[&intent.actor_binding, &intent.operation_id, &phase, evidence]).map_err(db)?.ok_or(FileError::EffectUncertain)?;
        match (row.get::<_, Option<String>>(0), row.get::<_, Option<Value>>(1)) {
            (Some(anchor), None) => if quarantine {
                tx.execute("INSERT INTO yichen_local_files.entity_quarantines VALUES($1,$2,$3,$4) ON CONFLICT(anchor_id,actor_binding,operation_id) DO UPDATE SET evidence_json=EXCLUDED.evidence_json",
                    &[&anchor, &intent.actor_binding, &intent.operation_id, evidence]).map_err(db)?;
                tx.execute("UPDATE yichen_local_files.entity_anchors SET state='quarantined' WHERE anchor_id=$1", &[&anchor]).map_err(db)?;
            },
            (None, Some(proof)) => {
                selected_target(proof, &intent.actor_binding, Some(&intent.operation_id))?;
                if quarantine {
                    tx.execute("UPDATE yichen_local_files.overwrite_effects SET selected_quarantined=true WHERE actor_binding=$1 AND operation_id=$2",
                        &[&intent.actor_binding, &intent.operation_id]).map_err(db)?;
                }
            }
            _ => return Err(FileError::StorageIntegrity),
        }
        tx.commit().map_err(|_| FileError::EffectUncertain)
    }

    pub(crate) fn overwrite_terminal(&self, intent: &StoredIntent, receipt: &LocalFileEffectReceipt,
        evidence: &Value) -> Result<(), FileError> {
        let phase = match receipt.state { LocalFileEffectState::Applied => "applied",
            LocalFileEffectState::Restored => "restored", LocalFileEffectState::Rejected => "rejected",
            _ => return Err(FileError::StorageIntegrity) };
        self.with_effect_transaction(|tx| {
            let row = tx.query_opt("UPDATE yichen_local_files.overwrite_effects SET phase=$3,evidence_json=$4,selected_quarantined=false WHERE actor_binding=$1 AND operation_id=$2 RETURNING target_anchor,selected_target_json",
                &[&intent.actor_binding, &intent.operation_id, &phase, evidence]).map_err(db)?.ok_or(FileError::StorageIntegrity)?;
            let anchor = match (row.get::<_, Option<String>>(0), row.get::<_, Option<Value>>(1)) {
                (Some(anchor), None) => Some(anchor),
                (None, Some(proof)) => {
                    selected_target(proof, &intent.actor_binding, Some(&intent.operation_id))?;
                    None
                }
                _ => return Err(FileError::StorageIntegrity),
            };
            PostgresLocalFileStore::finish(tx, intent, receipt, evidence)?;
            if let Some(anchor) = anchor {
                tx.execute("DELETE FROM yichen_local_files.entity_quarantines WHERE anchor_id=$1 AND actor_binding=$2 AND operation_id=$3",
                    &[&anchor, &intent.actor_binding, &intent.operation_id]).map_err(db)?;
                tx.execute("UPDATE yichen_local_files.entity_anchors SET state='active' WHERE anchor_id=$1 AND NOT EXISTS(SELECT 1 FROM yichen_local_files.entity_quarantines WHERE anchor_id=$1)", &[&anchor]).map_err(db)?;
            }
            Ok(())
        })
    }

    pub(crate) fn retire_overwrite_reservation(&self, intent: &StoredIntent) -> Result<(), FileError> {
        self.client()?.execute("UPDATE yichen_local_files.overwrite_effects SET backup_retired=true WHERE actor_binding=$1 AND operation_id=$2 AND phase IN ('applied','restored','rejected')",
            &[&intent.actor_binding, &intent.operation_id]).map_err(db)?;
        Ok(())
    }

    // A finite, indexed quarantine set, loaded together for the request's
    // existing private-entity exclusions. Never one query per listed child.
    pub(crate) fn overwrite_exclusions(&self) -> Result<Vec<PrivateControlExclusion>, FileError> {
        crate::read_diagnostics::query(crate::read_diagnostics::ReadQuery::EntityQuarantines);
        self.client()?.query("SELECT DISTINCT a.binding_json,NULL::jsonb AS selected_target,NULL::text AS actor_binding FROM yichen_local_files.entity_quarantines q JOIN yichen_local_files.entity_anchors a USING(anchor_id)
            UNION ALL SELECT NULL::jsonb,selected_target_json,actor_binding FROM yichen_local_files.overwrite_effects WHERE selected_quarantined", &[]).map_err(db)?
            .into_iter().map(|row| {
                #[derive(serde::Deserialize)]
                struct Binding { identity: crate::StoredIdentity, creation_time: i64 }
                let binding = match (row.get::<_, Option<Value>>(0), row.get::<_, Option<Value>>(1)) {
                    (Some(value), None) => serde_json::from_value::<Binding>(value)
                        .map_err(|_| FileError::StorageIntegrity)?,
                    (None, Some(proof)) => {
                        let actor: String = row.get::<_, Option<String>>(2).ok_or(FileError::StorageIntegrity)?;
                        let snapshot = selected_target(proof, &actor, None)?;
                        Binding { identity: snapshot.identity, creation_time: snapshot.creation_time }
                    }
                    _ => return Err(FileError::StorageIntegrity),
                };
                Ok(PrivateControlExclusion { parent: binding.identity, parent_birth: Some(binding.creation_time),
                    name_utf16: Vec::new(), identity: Some(binding.identity), entity_birth: Some(binding.creation_time) })
            }).collect()
    }
}
