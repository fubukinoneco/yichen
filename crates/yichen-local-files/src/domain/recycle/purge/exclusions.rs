use super::*;
use crate::storage::db;

fn entity_exclusion(identity: StoredIdentity, birth: i64) -> Result<PrivateControlExclusion, FileError> {
    if birth <= 0 || match identity {
        StoredIdentity::WindowsFileId128 { volume, file_id } => volume == 0 || file_id == [0; 16],
        StoredIdentity::WindowsFileIndex64 { volume, file_index } => volume == 0 || file_index == 0,
    } {
        return Err(FileError::StorageIntegrity);
    }
    Ok(PrivateControlExclusion { parent: identity, parent_birth: Some(birth), name_utf16: vec![],
        identity: Some(identity), entity_birth: Some(birth) })
}

impl PostgresLocalFileStore {
    pub(in crate::domain) fn directory_purge_exclusions(&self) -> Result<Vec<PrivateControlExclusion>, FileError> {
        let mut client = self.client()?;
        let mut exclusions = Vec::new();
        for row in client.query("SELECT d.manifest_json,d.manifest_digest FROM yichen_local_files.directory_effects d JOIN yichen_local_files.effects e USING(actor_binding,operation_id) WHERE d.manifest_json->>'kind'='directory_recycle_purge' AND d.phase IN ('planning','committing') AND e.state IN ('effect_started','reconcile_required')", &[]).map_err(db)? {
            let plan = storage::decode_purge(row.get(0), row.get::<_, &str>(1))?;
            let created = private_proofs(&plan.private, &plan.source)?;
            exclusions.push(PrivateControlExclusion { parent: created.identity, parent_birth: Some(created.creation_time),
                name_utf16: plan.recycle_id.encode_utf16().collect(), identity: Some(plan.source.snapshot.identity),
                entity_birth: Some(plan.source.snapshot.creation_time) });
            exclusions.push(entity_exclusion(plan.source.snapshot.identity, plan.source.snapshot.creation_time)?);
        }
        // Slots alone are insufficient after an external Windows rename. Keep
        // both originally registered and manifested identities fail-closed.
        for row in client.query(r#"SELECT i.item_json FROM yichen_local_files.directory_effect_items i
 JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id)
 JOIN yichen_local_files.effects e USING(actor_binding,operation_id)
 LEFT JOIN yichen_local_files.entity_anchors a ON a.anchor_id=i.item_json->>'anchor_id'
 WHERE d.manifest_json->>'kind'='directory_recycle_purge' AND
 ((d.phase IN ('planning','committing') AND e.state IN ('effect_started','reconcile_required')) OR
  (d.phase='applied' AND e.state='applied' AND i.phase='reconcile_required'
   AND i.evidence_json->'metadata_only'='true'::jsonb AND a.state='quarantined'
   AND a.binding_json=i.item_json->'binding_json'))"#, &[]).map_err(db)? {
            let value: Value = row.get(0);
            let snapshot = if value["kind"] == "purge_entry" {
                value["snapshot"].clone()
            } else {
                let binding = super::super::storage::decode_anchor_item_identity(&value)?;
                exclusions.push(entity_exclusion(binding.identity, binding.creation_time)?);
                continue;
            };
            let snapshot: StoredSnapshot = serde_json::from_value(snapshot).map_err(|_| FileError::StorageIntegrity)?;
            exclusions.push(entity_exclusion(snapshot.identity, snapshot.creation_time)?);
        }
        Ok(exclusions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn purge_entity_guard_survives_slot_escape_and_rejects_unknown_birth() {
        let identity = StoredIdentity::WindowsFileId128 { volume: 3, file_id: [7; 16] };
        let exclusion = entity_exclusion(identity, 41).unwrap();
        assert_eq!(exclusion.identity, Some(identity));
        assert_eq!(exclusion.entity_birth, Some(41));
        assert_eq!(exclusion.parent, identity);
        assert_eq!(exclusion.parent_birth, Some(41));
        assert!(exclusion.name_utf16.is_empty());
        assert!(matches!(entity_exclusion(identity, 0), Err(FileError::StorageIntegrity)));
    }
}
