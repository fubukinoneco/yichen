use super::*;
use crate::directory_publication::DirectoryPublication;
use crate::storage::db;

// These are registered metadata dependencies, not an enumeration of contents.
const DEPENDENTS: &str = "a.root_id=$1 AND a.root_generation=$2 AND a.state IN ('active','moving','quarantined') AND (a.physical_key=$3 OR EXISTS(SELECT 1 FROM jsonb_array_elements(CASE WHEN a.directory THEN a.location_json#>'{entry,path}' ELSE a.location_json->'path' END) p WHERE p->'identity'=$4 AND p->'creation_time'=$5))";

pub(super) fn decode_plan(value: Value, digest: &str) -> Result<DirectoryMovePlan, FileError> {
    if hex(&Sha256::digest(serde_json::to_vec(&value).map_err(|_| FileError::StorageIntegrity)?)) != digest {
        return Err(FileError::StorageIntegrity);
    }
    let plan: DirectoryMovePlan = serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)?;
    if plan.version != 2 || plan.kind != "directory_move_set" || plan.item_count <= 0 || plan.item_count > i64::from(i32::MAX)
        || plan.source_anchor.len() != 64 || !plan.source_anchor.bytes().all(|byte| byte.is_ascii_hexdigit())
        || plan.source.snapshot.creation_time <= 0 || plan.source_parent.snapshot.creation_time <= 0
        || plan.parent.snapshot.creation_time <= 0 || !plan.source_parent.snapshot.directory
        || plan.source_parent.root_id != plan.source.root_id || plan.source_parent.generation != plan.source.generation
        || plan.source_parent.path != plan.source.path[..plan.source.path.len().saturating_sub(1)]
        || plan.source.path.last().is_none_or(|part| part.identity != plan.source.snapshot.identity
            || part.creation_time != Some(plan.source.snapshot.creation_time))
        || [&plan.source_parent, &plan.parent].into_iter().any(|entry| entry.path.last().is_some_and(|part|
            part.identity != entry.snapshot.identity || part.creation_time != Some(entry.snapshot.creation_time)))
        || plan.source_parent.snapshot.identity.scheme() != plan.source.snapshot.identity.scheme()
        || plan.source_parent.snapshot.identity.volume() != plan.source.snapshot.identity.volume()
        || validate_destination(&plan.source, &plan.parent).is_err()
        || validate_new_name(&plan.new_name).is_err() {
        return Err(FileError::StorageIntegrity);
    }
    Ok(plan)
}

impl PostgresLocalFileStore {
    pub(super) fn start_directory_move_set(&self, intent: &StoredIntent, root: &RootBinding,
        source: &BoundEntry, source_parent: &BoundEntry, parent: &BoundEntry, new_name: &str)
        -> Result<DirectoryMovePlan, FileError> {
        validate_destination(source, parent)?;
        let generation = i64::try_from(root.security_generation).map_err(|_| FileError::StorageIntegrity)?;
        let key = publications::physical_key(source.path.last().ok_or(FileError::Denied)?)
            .ok_or(FileError::Unavailable)?;
        let identity = json!(source.snapshot.identity);
        let birth = json!(source.snapshot.creation_time);
        let sequence = i64::try_from(intent.accepted_sequence.ok_or(FileError::StorageIntegrity)?)
            .map_err(|_| FileError::StorageIntegrity)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let source_row = tx.query_opt("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE root_id=$1 AND root_generation=$2 AND physical_key=$3 AND state IN ('active','moving','quarantined') FOR UPDATE",
            &[&root.root_id, &generation, &key]).map_err(db)?;
        let source_anchor = if let Some(row) = source_row {
            let value: Value = row.get(0);
            if value["state"] != "active" || value["directory"] != true
                || value["binding_json"]["identity"] != identity || value["binding_json"]["creation_time"] != birth {
                return Err(FileError::Conflict);
            }
            if value["location_revision"].as_i64().filter(|revision| *revision > 0)
                .and_then(|revision| revision.checked_add(1)).is_none() { return Err(FileError::LimitExceeded); }
            value["anchor_id"].as_str().ok_or(FileError::StorageIntegrity)?.to_owned()
        } else {
            let publication = DirectoryPublication { anchor_id: token()?, root_id: root.root_id.clone(),
                root_generation: root.security_generation, physical_key: key.clone(),
                binding_json: json!({"version":1,"identity":source.snapshot.identity,"creation_time":source.snapshot.creation_time}),
                directory: true, location_revision: 1,
                location_json: serde_json::to_value(publications::DirectoryLocation { version: 1, entry: source.clone(),
                    display_name: "Directory".into(), registered_sequence: None }).map_err(|_| FileError::StorageIntegrity)?,
                state: "active".into(), published: false, publication_epoch: 0, sharing_stopped: false,
                sharing_revision: 1, pending_catalog_actor: None, pending_catalog_operation: None,
                permission_binding_version: 0, permission_path_key: None, permission_retired_at: None };
            Self::register_directory(&mut tx, &publication)?;
            publication.anchor_id
        };
        let counts = tx.query_one(&format!("SELECT count(*),bool_and(a.state='active' AND a.pending_catalog_actor IS NULL AND a.pending_catalog_operation IS NULL),COALESCE(bool_or(a.directory AND a.permission_binding_version=1 AND a.permission_retired_at IS NULL),false) FROM yichen_local_files.entity_anchors a WHERE {DEPENDENTS}"),
            &[&root.root_id, &generation, &key, &identity, &birth]).map_err(db)?;
        let count: i64 = counts.get(0);
        if count <= 0 || counts.get::<_, Option<bool>>(1) != Some(true) { return Err(FileError::Conflict); }
        // The existing item ordinal is an integer storage representation, not
        // a 256-directory business quota or a content/tree preparation budget.
        if count > i64::from(i32::MAX) { return Err(FileError::LimitExceeded); }
        let plan = DirectoryMovePlan { version: 2, kind: "directory_move_set".into(), source: source.clone(),
            source_parent: source_parent.clone(), parent: parent.clone(), new_name: new_name.into(),
            source_anchor, item_count: count, catalog_pending: counts.get(2) };
        let manifest = serde_json::to_value(&plan).map_err(|_| FileError::StorageIntegrity)?;
        let digest = hex(&Sha256::digest(serde_json::to_vec(&manifest).map_err(|_| FileError::StorageIntegrity)?));
        tx.execute("INSERT INTO yichen_local_files.directory_effects VALUES($1,$2,$3,$4,'committing')",
            &[&intent.actor_binding, &intent.operation_id, &digest, &manifest]).map_err(db)?;
        let inserted = tx.execute(&format!("INSERT INTO yichen_local_files.directory_effect_items(actor_binding,operation_id,ordinal,item_json,phase,phase_operation_id,accepted_sequence,evidence_json) SELECT $6,$7,(row_number() OVER(ORDER BY a.anchor_id)-1)::integer,to_jsonb(a),'source_started',$7||'.location.'||a.anchor_id,$8,jsonb_build_object('metadata_only',true) FROM yichen_local_files.entity_anchors a WHERE {DEPENDENTS}"),
            &[&root.root_id, &generation, &key, &identity, &birth, &intent.actor_binding, &intent.operation_id, &sequence]).map_err(db)?;
        if inserted != count as u64 { return Err(FileError::Conflict); }
        let moved = tx.execute("UPDATE yichen_local_files.entity_anchors a SET state='moving' FROM yichen_local_files.directory_effect_items i WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.phase='source_started' AND a.anchor_id=i.item_json->>'anchor_id' AND to_jsonb(a)=i.item_json",
            &[&intent.actor_binding, &intent.operation_id]).map_err(db)?;
        if moved != inserted { return Err(FileError::Conflict); }
        if tx.execute("UPDATE yichen_local_files.effects SET state='effect_started',evidence_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3 AND state='prepared'",
            &[&intent.actor_binding, &intent.operation_id, &intent.request_digest, &manifest]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        tx.commit().map_err(|_| FileError::EffectUncertain)?;
        Ok(plan)
    }

    pub(super) fn finish_directory_move_set(tx: &mut Transaction<'_>, intent: &StoredIntent,
        plan: &DirectoryMovePlan, actual: Option<StoredSnapshot>, now: u64) -> Result<(), FileError> {
        let applied = actual.is_some();
        let retired_at = i64::try_from(now).map_err(|_| FileError::StorageIntegrity)?;
        let restored = tx.execute("UPDATE yichen_local_files.entity_anchors a SET state='active',permission_retired_at=CASE WHEN $3 AND a.directory AND a.permission_binding_version=1 THEN COALESCE(a.permission_retired_at,$4) ELSE a.permission_retired_at END FROM yichen_local_files.directory_effect_items i WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.phase='source_started' AND a.anchor_id=i.item_json->>'anchor_id' AND to_jsonb(a)=jsonb_set(i.item_json,'{state}','\"moving\"'::jsonb)",
            &[&intent.actor_binding, &intent.operation_id, &applied, &retired_at]).map_err(db)?;
        if restored != plan.item_count as u64 { return Err(FileError::EffectUncertain); }
        if let Some(snapshot) = actual {
            let row = tx.query_one("SELECT i.item_json,to_jsonb(a) FROM yichen_local_files.directory_effect_items i JOIN yichen_local_files.entity_anchors a ON a.anchor_id=i.item_json->>'anchor_id' WHERE i.actor_binding=$1 AND i.operation_id=$2 AND a.anchor_id=$3",
                &[&intent.actor_binding, &intent.operation_id, &plan.source_anchor]).map_err(db)?;
            let before: Value = row.get(0); let current: Value = row.get(1);
            let mut location = before["location_json"].clone();
            location["entry"] = serde_json::to_value(moved_entry(plan, snapshot)).map_err(|_| FileError::StorageIntegrity)?;
            let revision = before["location_revision"].as_i64().and_then(|value| value.checked_add(1))
                .ok_or(FileError::LimitExceeded)?;
            let path_key = if before["permission_binding_version"] == 1 {
                Some(directory_binding::path_key(&moved_entry(plan, snapshot).path)?)
            } else { before["permission_path_key"].as_str().map(str::to_owned) };
            if tx.execute("UPDATE yichen_local_files.entity_anchors a SET location_json=$2,location_revision=$3,permission_path_key=$4 WHERE anchor_id=$1 AND to_jsonb(a)=$5",
                &[&plan.source_anchor, &location, &revision, &path_key, &current]).map_err(db)? != 1 {
                return Err(FileError::EffectUncertain);
            }
        }
        let item_phase = if applied { "destination_applied" } else { "refused" };
        if tx.execute("UPDATE yichen_local_files.directory_effect_items SET phase=$3 WHERE actor_binding=$1 AND operation_id=$2 AND phase='source_started'",
            &[&intent.actor_binding, &intent.operation_id, &item_phase]).map_err(db)? != plan.item_count as u64 {
            return Err(FileError::EffectUncertain);
        }
        let phase = if !applied { "ready" } else if plan.catalog_pending { "partial" } else { "applied" };
        if tx.execute("UPDATE yichen_local_files.directory_effects SET phase=$3 WHERE actor_binding=$1 AND operation_id=$2 AND phase='committing'",
            &[&intent.actor_binding, &intent.operation_id, &phase]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        Ok(())
    }

    pub(super) fn directory_move_plan(&self, actor: &str, operation: &str)
        -> Result<Option<(DirectoryMovePlan, String)>, FileError> {
        self.client()?.query_opt("SELECT manifest_json,manifest_digest,phase FROM yichen_local_files.directory_effects WHERE actor_binding=$1 AND operation_id=$2 AND manifest_json->>'kind'='directory_move_set'",
            &[&actor, &operation]).map_err(db)?.map(|row| {
                Ok((decode_plan(row.get(0), row.get::<_, &str>(1))?, row.get(2)))
            }).transpose()
    }

    pub(super) fn ack_directory_move_catalog(&self, intent: &StoredIntent, plan: &DirectoryMovePlan) -> Result<(), FileError> {
        let manifest = serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?;
        let receipt = serde_json::to_value(intent.receipt.as_ref().ok_or(FileError::StorageIntegrity)?).map_err(|_| FileError::StorageIntegrity)?;
        if self.client()?.execute("UPDATE yichen_local_files.directory_effects d SET phase='applied' WHERE d.actor_binding=$1 AND d.operation_id=$2 AND d.phase IN ('partial','applied') AND d.manifest_json=$3 AND EXISTS(SELECT 1 FROM yichen_local_files.effects e WHERE e.actor_binding=d.actor_binding AND e.operation_id=d.operation_id AND e.state='applied' AND e.request_digest=$4 AND e.receipt_json=$5)",
            &[&intent.actor_binding, &intent.operation_id, &manifest, &intent.request_digest, &receipt]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        Ok(())
    }

    pub(super) fn pending_directory_move_exclusions(&self) -> Result<Vec<PrivateControlExclusion>, FileError> {
        let mut client = self.client()?;
        let rows = client.query("SELECT manifest_json,manifest_digest FROM yichen_local_files.directory_effects WHERE phase='committing' AND manifest_json->>'kind'='directory_move_set'", &[]).map_err(db)?;
        let mut exclusions = Vec::with_capacity(rows.len().saturating_mul(2));
        for row in rows {
            let plan = decode_plan(row.get(0), row.get::<_, &str>(1))?;
            let source_name = plan.source.path.last().ok_or(FileError::StorageIntegrity)?.name.clone();
            for (parent, name) in [(plan.source_parent.snapshot, source_name),
                (plan.parent.snapshot, plan.new_name.encode_utf16().collect())] {
                exclusions.push(PrivateControlExclusion { parent: parent.identity, parent_birth: Some(parent.creation_time),
                    name_utf16: name, identity: Some(plan.source.snapshot.identity), entity_birth: Some(plan.source.snapshot.creation_time) });
            }
        }
        // Exact registered descendants also remain isolated if Windows moves
        // one away from the source directory after an uncertain dispatch.
        for row in client.query("SELECT i.item_json->'binding_json' FROM yichen_local_files.directory_effect_items i JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) WHERE d.phase='committing' AND d.manifest_json->>'kind'='directory_move_set' AND i.phase='source_started'", &[]).map_err(db)? {
            #[derive(Deserialize)]
            struct Binding { identity: StoredIdentity, creation_time: i64 }
            let binding: Binding = serde_json::from_value(row.get(0)).map_err(|_| FileError::StorageIntegrity)?;
            if binding.creation_time <= 0 { return Err(FileError::StorageIntegrity); }
            exclusions.push(PrivateControlExclusion { parent: binding.identity, parent_birth: Some(binding.creation_time),
                name_utf16: vec![], identity: Some(binding.identity), entity_birth: Some(binding.creation_time) });
        }
        Ok(exclusions)
    }
}
